//! Signed dynamic HTTP route (`GET /img/{*path}`), caching, singleflight, and `ImageResponse`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use laravel::axum::body::Body;
use laravel::http::{IntoResponse, Request, Response, StatusCode, header};
use laravel::routing::Params;
use laravel::storage::{self, Bytes, Disk, InvalidPath, NotFound, TooLarge};
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard, Semaphore};

use crate::format::{Format, OutputFormat};
use crate::icc::SourceIcc;
use crate::image::{Image, hex_prefix};
use crate::memcache;
use crate::metrics;
use crate::sharedcache;
use crate::transform::{
    AnimationMode, MetadataMode, Transform, normalize_path, sign, valid_preset_name, verify,
};
use crate::{Error, ImageConfig};

/// Maximum source file size read by the dynamic HTTP route (64 MiB).
pub(crate) const MAX_SOURCE_BYTES: u64 = 64 * 1024 * 1024;

/// An encoded image HTTP response with `Content-Type`, `Content-Length`, `ETag`, `Cache-Control`,
/// `Vary`, and `X-Content-Type-Options: nosniff`.
#[derive(Clone, Debug)]
pub struct ImageResponse {
    bytes: Bytes,
    format: Format,
    etag: Option<String>,
    max_age: Option<u32>,
    private: bool,
    vary_accept: bool,
    vary_hints: bool,
    cache_tags: Option<String>,
}

impl ImageResponse {
    /// Creates a new image response from encoded bytes and format.
    #[must_use]
    pub fn new(bytes: Vec<u8>, format: Format) -> Self {
        Self::from_bytes(Bytes::from(bytes), format)
    }

    const fn from_bytes(bytes: Bytes, format: Format) -> Self {
        Self {
            bytes,
            format,
            etag: None,
            max_age: None,
            private: false,
            vary_accept: false,
            vary_hints: false,
            cache_tags: None,
        }
    }

    /// Sets `Cache-Control` max-age in seconds.
    #[must_use]
    pub const fn max_age(mut self, seconds: u32) -> Self {
        self.max_age = Some(seconds);
        self
    }

    /// Marks the response `Cache-Control: private` (for authenticated routes).
    #[must_use]
    pub const fn private(mut self, private: bool) -> Self {
        self.private = private;
        self
    }

    /// Adds `Vary: Accept` (used when `fm=auto` negotiates format from the `Accept` header).
    #[must_use]
    pub const fn vary_accept(mut self, vary: bool) -> Self {
        self.vary_accept = vary;
        self
    }

    /// Adds client-hint headers to `Vary` (used when `w=auto` negotiates a responsive width).
    #[must_use]
    pub const fn vary_hints(mut self, vary: bool) -> Self {
        self.vary_hints = vary;
        self
    }

    /// Sets a weak `ETag` based on a deterministic cache key.
    #[must_use]
    pub fn with_weak_etag(mut self, key: &str) -> Self {
        self.etag = Some(format!("W/\"{key}\""));
        self
    }

    /// Emits deterministic CDN purge headers (`Cache-Tag` and `Surrogate-Key`) when present.
    #[must_use]
    pub fn with_cache_tags(mut self, tags: Option<&str>) -> Self {
        self.cache_tags = tags.map(ToOwned::to_owned);
        self
    }

    /// Returns the encoded image bytes.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Returns the image format.
    #[must_use]
    pub const fn format(&self) -> Format {
        self.format
    }
}

impl IntoResponse for ImageResponse {
    fn into_response(self) -> Response {
        let etag = self
            .etag
            .unwrap_or_else(|| format!("\"{}\"", hex_prefix(&Sha256::digest(&self.bytes)[..16])));
        let mut builder = laravel::axum::http::Response::builder()
            .header(header::CONTENT_TYPE, self.format.mime_type())
            .header(header::CONTENT_LENGTH, self.bytes.len())
            .header(header::ETAG, etag)
            .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff");
        if let Some(seconds) = self.max_age {
            builder = builder.header(header::CACHE_CONTROL, cache_control(seconds, self.private));
        }
        let vary_value = match (self.vary_accept, self.vary_hints) {
            (true, true) => {
                Some("Accept, Sec-CH-Width, Width, Sec-CH-Viewport-Width, Viewport-Width")
            }
            (true, false) => Some("Accept"),
            (false, true) => Some("Sec-CH-Width, Width, Sec-CH-Viewport-Width, Viewport-Width"),
            (false, false) => None,
        };
        if let Some(vary) = vary_value {
            builder = builder.header(header::VARY, vary);
        }
        if let Some(tags) = &self.cache_tags {
            let name = laravel::axum::http::HeaderName::from_static("cache-tag");
            let surrogate = laravel::axum::http::HeaderName::from_static("surrogate-key");
            builder = builder
                .header(name, tags.clone())
                .header(surrogate, tags.clone());
        }
        let body = Body::from(self.bytes);
        Response::from_http(
            builder
                .body(body)
                .unwrap_or_else(|_| laravel::axum::http::Response::new(Body::empty())),
        )
    }
}

/// Builds a signed URL using the running Laravel application's [`ImageConfig`].
///
/// # Errors
///
/// Returns [`Error::InvalidParameter`] for unsafe paths or [`Error::InvalidConfig`] when no signing
/// key is configured.
pub fn url(path: &str, transform: &Transform) -> laravel::Result<String> {
    let config = laravel::config().section::<ImageConfig>().clone();
    let key = signing_key(&config)?;
    Ok(signed_url(&config.route, &key, path, transform)?)
}

/// Builds a signed URL bound to a unix expiry using the running Laravel application's
/// [`ImageConfig`].
///
/// # Errors
///
/// Returns [`Error::InvalidParameter`] for unsafe paths or [`Error::InvalidConfig`] when no signing
/// key is configured.
pub fn url_until(path: &str, transform: &Transform, expires_at: u64) -> laravel::Result<String> {
    let config = laravel::config().section::<ImageConfig>().clone();
    let key = signing_key(&config)?;
    Ok(signed_url_until(
        &config.route,
        &key,
        path,
        transform,
        expires_at,
    )?)
}

/// Builds a signed `p=<preset>` URL using the running application's configured presets.
///
/// # Errors
///
/// Returns [`Error::InvalidParameter`] for an unknown preset or unsafe path, or
/// [`Error::InvalidConfig`] when no signing key is configured.
pub fn preset_url(path: &str, preset: &str, overrides: &Transform) -> laravel::Result<String> {
    let config = laravel::config().section::<ImageConfig>().clone();
    let key = signing_key(&config)?;
    let presets = config.preset_map()?;
    Ok(signed_preset_url(
        &config.route,
        &key,
        path,
        preset,
        &presets,
        overrides,
    )?)
}

/// Builds a signed URL explicitly without needing an active application context.
///
/// # Errors
///
/// Returns [`Error::InvalidParameter`] if `path` is invalid.
pub fn signed_url(
    route_prefix: &str,
    key: &str,
    path: &str,
    transform: &Transform,
) -> Result<String, Error> {
    let norm = normalize_path(path)?;
    let prefix = route_prefix.trim_end_matches('/');
    let query = transform.query();
    let sig = sign(key, norm, transform);
    if query.is_empty() {
        Ok(format!("{prefix}/{norm}?s={sig}"))
    } else {
        Ok(format!("{prefix}/{norm}?{query}&s={sig}"))
    }
}

/// Builds a signed URL bound to a unix expiry (`exp`).
///
/// # Errors
///
/// Returns [`Error::InvalidParameter`] if `path` is invalid.
pub fn signed_url_until(
    route_prefix: &str,
    key: &str,
    path: &str,
    transform: &Transform,
    expires_at: u64,
) -> Result<String, Error> {
    let expiring = transform.clone().expires_at(expires_at);
    signed_url(route_prefix, key, path, &expiring)
}

/// Builds a `p=<preset>` signed URL whose signature covers the expanded preset plus any overrides,
/// so it matches the equivalent explicit URL exactly.
///
/// # Errors
///
/// Returns [`Error::InvalidParameter`] for an unknown preset, an invalid path, or an invalid override.
pub fn signed_preset_url<S: std::hash::BuildHasher>(
    route_prefix: &str,
    key: &str,
    path: &str,
    preset: &str,
    presets: &HashMap<String, String, S>,
    overrides: &Transform,
) -> Result<String, Error> {
    let norm = normalize_path(path)?;
    if !valid_preset_name(preset) || !presets.contains_key(preset) {
        return Err(Error::InvalidParameter(format!(
            "unknown preset `{preset}`"
        )));
    }
    let overrides_query = overrides.query();
    let raw_query = if overrides_query.is_empty() {
        format!("p={preset}")
    } else {
        format!("p={preset}&{overrides_query}")
    };
    let (expanded, _) = Transform::parse_with_presets(&raw_query, presets, false)?;
    let prefix = route_prefix.trim_end_matches('/');
    let sig = sign(key, norm, &expanded);
    Ok(format!("{prefix}/{norm}?{raw_query}&s={sig}"))
}

/// Builds a signed width-descriptor `srcset` string, defaulting to 320, 640, 960, and 1280.
///
/// # Errors
///
/// Returns [`Error::InvalidParameter`] for a zero width or an invalid path.
pub fn srcset(
    route_prefix: &str,
    key: &str,
    path: &str,
    transform: &Transform,
    widths: &[u32],
) -> Result<String, Error> {
    const DEFAULT_WIDTHS: [u32; 4] = [320, 640, 960, 1280];
    let widths = if widths.is_empty() {
        &DEFAULT_WIDTHS[..]
    } else {
        widths
    };
    let mut parts = Vec::with_capacity(widths.len());
    for &width in widths {
        if width == 0 {
            return Err(Error::InvalidParameter(
                "srcset widths must be positive".to_owned(),
            ));
        }
        let url = signed_url(route_prefix, key, path, &transform.clone().width(width))?;
        parts.push(format!("{url} {width}w"));
    }
    Ok(parts.join(", "))
}

/// Builds a signed DPR-descriptor `srcset` string, defaulting to 1x, 2x, and 3x.
///
/// # Errors
///
/// Returns [`Error::InvalidParameter`] for a DPR outside `1..=4` or an invalid path.
pub fn srcset_dpr(
    route_prefix: &str,
    key: &str,
    path: &str,
    transform: &Transform,
    dprs: &[u8],
) -> Result<String, Error> {
    const DEFAULT_DPRS: [u8; 3] = [1, 2, 3];
    let dprs = if dprs.is_empty() {
        &DEFAULT_DPRS[..]
    } else {
        dprs
    };
    let mut parts = Vec::with_capacity(dprs.len());
    for &dpr in dprs {
        if !(1..=4).contains(&dpr) {
            return Err(Error::InvalidParameter(
                "srcset dprs must be between 1 and 4".to_owned(),
            ));
        }
        let url = signed_url(route_prefix, key, path, &transform.clone().dpr(dpr))?;
        parts.push(format!("{url} {dpr}x"));
    }
    Ok(parts.join(", "))
}

/// `GET /img/{*path}` — dynamic on-the-fly signed image transformation route.
///
/// Verifies HMAC-SHA256 signature, validates dimension/pixel limits, resolves `fm=auto` via
/// `Accept`, serves cached derivatives with weak `ETag` + `304 Not Modified`, deduplicates
/// concurrent cache misses (singleflight), and bounds CPU concurrency to available cores.
///
/// # Errors
///
/// Returns status-mapped [`Error`] (`400`, `403`, `404`, `422`) or storage errors.
#[allow(clippy::too_many_lines)]
pub async fn show(params: Params<String>, request: Request) -> laravel::Result<Response> {
    metrics::record_request();
    let result = show_inner(params, request).await;
    if result.is_err() {
        metrics::record_error();
    }
    result
}

#[allow(clippy::too_many_lines)]
async fn show_inner(
    Params(raw_path): Params<String>,
    request: Request,
) -> laravel::Result<Response> {
    let config = laravel::config().section::<ImageConfig>().clone();
    let path = normalize_path(&raw_path)?.to_owned();

    let presets = config.preset_map()?;
    let (transform, signature) = Transform::parse_with_presets(
        request.uri().query().unwrap_or(""),
        &presets,
        config.presets_only,
    )?;
    let keys = verification_keys(&config)?;
    if !signature
        .as_deref()
        .is_some_and(|sig| keys.iter().any(|key| verify(key, &path, &transform, sig)))
    {
        return Err(Error::InvalidSignature.into());
    }
    transform.validate(&config)?;
    let auto_width_requested = transform.is_auto_width();
    let transform = if auto_width_requested {
        let width = resolve_auto_width(&request, &config)?;
        transform.with_resolved_width(width)
    } else {
        transform
    };
    if let Some((addon_name, _)) = transform.addon_spec()
        && !crate::addon::has_addon(addon_name)
    {
        return Err(Error::InvalidParameter(format!("unknown addon `{addon_name}`")).into());
    }
    let vary_hints = auto_width_requested;
    let max_age = effective_max_age(&config, &transform)?;

    let accept = request
        .headers()
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok());
    let vary_accept = matches!(transform.output_format(), Some(OutputFormat::Auto));
    let output_format = transform.resolve_format(&path, accept, config.format);
    let output_quality = transform.output_quality().unwrap_or(config.quality);
    let explicit_quality = transform.output_quality().is_some();
    let auto_quality = transform.auto_quality_mode();
    let quality_key = auto_quality.map_or_else(
        || output_quality.to_string(),
        |auto| auto.as_str().to_owned(),
    );
    let cache_tags = config.cache_tags.then(|| cache_tag_value(&path));

    let remote_url = transform.remote_url().map(ToOwned::to_owned);
    if remote_url.is_some() && config.remote_hosts.is_empty() {
        return Err(Error::InvalidParameter(
            "remote sources are disabled; configure IMAGE_REMOTE_HOSTS".to_owned(),
        )
        .into());
    }

    let source = resolve_disk(config.source_disk.as_deref())?;
    let mem_limit = config.memory_cache_bytes;
    let (source_size, modified) = if remote_url.is_some() {
        (0, 0)
    } else {
        let (size, modified) = source_metadata(mem_limit, &source, &path).await?;
        if size > MAX_SOURCE_BYTES {
            return Err(Error::FileTooLarge {
                max_size: MAX_SOURCE_BYTES,
            }
            .into());
        }
        (size, modified)
    };

    let overlay_asset = transform
        .overlay_asset()
        .map(|(p, o, pos, x, y)| (p.to_owned(), o, pos, x, y));
    let overlay_version = if let Some((overlay_path, ..)) = &overlay_asset {
        let (overlay_size, overlay_modified) =
            source_metadata(mem_limit, &source, overlay_path).await?;
        if overlay_size > MAX_SOURCE_BYTES {
            return Err(Error::FileTooLarge {
                max_size: MAX_SOURCE_BYTES,
            }
            .into());
        }
        overlay_size.wrapping_mul(1_000_003) ^ overlay_modified
    } else {
        0
    };

    let strip_icc = transform.effective_strip_icc(config.strip_icc);
    let key_hash = cache_hash(
        &path,
        (source_size, modified, overlay_version),
        &transform,
        output_format,
        &quality_key,
        strip_icc,
    );
    let cache = resolve_disk(config.cache_disk.as_deref())?;
    let cache_root = config.cache_path.trim_matches('/');

    // A derivative alias maps the negotiated key to a different served format/hash (animated and
    // ICC fallbacks). Resolve it BEFORE the conditional and cache checks so warm requests get a
    // 304 or the cached derivative without fetching the source again.
    let alias_path = alias_file(cache_root, &path, &key_hash);
    let serve_ctx = ServeContext {
        cache_root,
        path: &path,
        config: &config,
        max_age,
        vary_accept,
        vary_hints,
        cache_tags: cache_tags.clone(),
    };
    let mut served = load_alias(&cache, &config, &alias_path)
        .await
        .unwrap_or_else(|| Alias {
            format: output_format,
            hash: key_hash.clone(),
        });
    let mut etag_value = format!("W/\"{}\"", served.hash);

    if if_none_match_hit(request.headers().get(header::IF_NONE_MATCH), &etag_value) {
        return Ok(not_modified_response(
            &etag_value,
            &config,
            max_age,
            vary_accept,
            vary_hints,
            cache_tags.as_deref(),
        ));
    }
    if let Some(response) = serve_from_cache(&cache, &serve_ctx, &served).await {
        return Ok(response);
    }

    metrics::record_cache_miss();
    let _flight_guard = acquire_flight(&key_hash).await;
    // A concurrent winner may have written the alias and derivative while we waited.
    if let Some(alias) = load_alias(&cache, &config, &alias_path).await
        && alias.hash != served.hash
    {
        served = alias;
        etag_value = format!("W/\"{}\"", served.hash);
        if if_none_match_hit(request.headers().get(header::IF_NONE_MATCH), &etag_value) {
            return Ok(not_modified_response(
                &etag_value,
                &config,
                max_age,
                vary_accept,
                vary_hints,
                cache_tags.as_deref(),
            ));
        }
    }
    if let Some(response) = serve_from_cache(&cache, &serve_ctx, &served).await {
        return Ok(response);
    }

    // Fetch the source first: I/O should not hold a CPU permit.
    let raw_bytes = if let Some(remote_url) = &remote_url {
        let options = crate::remote::RemoteSource {
            allowed_hosts: config.remote_hosts.clone(),
            max_bytes: MAX_SOURCE_BYTES,
            ..crate::remote::RemoteSource::default()
        };
        Bytes::from(crate::remote::fetch(remote_url, &options).await?)
    } else {
        source.get(&path).await.map_err(map_storage_error)?
    };
    let animation = crate::animation::detect(&raw_bytes);
    let animation_mode = transform.animation_mode();
    let max_pixels = config.max_pixels;
    let max_frames = config.max_frames;

    // Decide the effective output format and processing path before touching pixels.
    let mut serve_format = output_format;
    let mut job = Job::Normal;
    if animation.animated {
        if transform.is_identity() {
            // Metadata is filtered below; the animated container (and its frames) is preserved.
            serve_format = animation.format;
            job = Job::Passthrough;
        } else if animation_mode == AnimationMode::Auto {
            // Negotiated (`fm=auto`) or defaulted formats fall back to GIF so animated images
            // never break; only an explicit non-animatable `fm=` is a client error.
            serve_format = match (animation.format, transform.explicit_format()) {
                (Format::Gif | Format::Webp, Some(Format::Gif) | None) => Format::Gif,
                (src, Some(other)) => {
                    return Err(Error::UnsupportedFormat(format!(
                        "animated {src} cannot be encoded as {other}; add anim=first to flatten it"
                    ))
                    .into());
                }
                (src, None) => {
                    return Err(Error::UnsupportedFormat(format!(
                        "animated {src} is not supported; add anim=first to flatten it"
                    ))
                    .into());
                }
            };
            job = match animation.format {
                Format::Gif => Job::GifFrames,
                Format::Webp => Job::WebpToGif,
                src => {
                    return Err(Error::UnsupportedFormat(format!(
                        "animated {src} is not supported; add anim=first to flatten it"
                    ))
                    .into());
                }
            };
        }
    }

    // Reject over-budget animated sources before allocating per-frame buffers. Pass-through is
    // exempt because it never decodes.
    if matches!(job, Job::GifFrames | Job::WebpToGif) {
        if animation.frames > max_frames {
            return Err(Error::TooManyFrames {
                frames: animation.frames,
                max_frames,
            }
            .into());
        }
        if animation.width > 0 && animation.height > 0 {
            let total = u64::from(animation.width)
                .saturating_mul(u64::from(animation.height))
                .saturating_mul(u64::from(animation.frames));
            if total > max_pixels {
                return Err(Error::TooLarge {
                    width: animation.width,
                    height: animation.height,
                    max_pixels,
                }
                .into());
            }
        }
    }

    // ICC fallback: a negotiated/defaulted AVIF cannot carry a non-sRGB colour profile, so serve
    // WebP (the next accepted format) instead. An explicit `fm=avif` is honoured as before.
    let negotiated_auto = matches!(transform.output_format(), None | Some(OutputFormat::Auto));
    if job == Job::Normal
        && serve_format == Format::Avif
        && !strip_icc
        && negotiated_auto
        && crate::icc::source_icc(&raw_bytes) == SourceIcc::NonSrgb
    {
        let fallback = config
            .format
            .or_else(|| Format::from_path(&path))
            .unwrap_or(Format::Jpeg);
        serve_format = Format::Avif.apply_icc_fallback(accept, fallback, SourceIcc::NonSrgb, true);
    }

    // A negotiated/defaulted format can resolve to a different effective format (animation or ICC
    // fallback). Recompute the cache key/file so the bytes are stored and labelled under the real
    // format, and record the alias on the negotiated key so warm requests skip the source fetch.
    let serve_hash = if serve_format == output_format {
        key_hash.clone()
    } else {
        cache_hash(
            &path,
            (source_size, modified, overlay_version),
            &transform,
            serve_format,
            &quality_key,
            strip_icc,
        )
    };
    let serve_file = format!(
        "{cache_root}/{path}/{serve_hash}.{}",
        serve_format.extension()
    );
    let served_alias = Alias {
        format: serve_format,
        hash: serve_hash.clone(),
    };
    if serve_hash != key_hash
        && let Some(response) = serve_from_cache(&cache, &serve_ctx, &served_alias).await
    {
        store_alias(&cache, &config, &alias_path, &served_alias).await;
        return Ok(response);
    }

    if job == Job::Passthrough {
        // Strip EXIF/XMP with the container sanitisers; fail closed on malformed containers.
        let bytes = match animation.format {
            Format::Webp => Bytes::from(
                crate::animation::sanitize_webp(&raw_bytes, strip_icc).ok_or_else(|| {
                    Error::Decode(
                        "malformed animated WebP container; refusing to pass through unsanitised metadata"
                            .to_owned(),
                    )
                })?,
            ),
            Format::Gif => Bytes::from(crate::animation::sanitize_gif(&raw_bytes).ok_or_else(
                || {
                    Error::Decode(
                        "malformed GIF container; refusing to pass through unsanitised metadata"
                            .to_owned(),
                    )
                },
            )?),
            _ => raw_bytes,
        };
        if serve_hash != key_hash {
            store_alias(&cache, &config, &alias_path, &served_alias).await;
        }
        memcache::put(mem_limit, &serve_file, bytes.clone());
        sharedcache::put(&config, &serve_file, &bytes).await;
        let _ = cache.put(&serve_file, bytes.clone()).await;
        return Ok(cached_response(
            bytes,
            serve_format,
            &serve_hash,
            &config,
            max_age,
            vary_accept,
            vary_hints,
            cache_tags.as_deref(),
        ));
    }

    // Take the CPU permit only around decode/transform/encode.
    let _permit = cpu_semaphore()
        .acquire()
        .await
        .map_err(|_| Error::Encode("image worker semaphore closed".to_owned()))?;

    let transform_clone = transform.clone();
    let decode_target = transform.decode_target();
    if matches!(job, Job::GifFrames | Job::WebpToGif) && overlay_asset.is_some() {
        return Err(Error::UnsupportedFormat(
            "overlay is not supported on animated images; add anim=first to flatten it".to_owned(),
        )
        .into());
    }
    if matches!(job, Job::GifFrames | Job::WebpToGif) && transform.addon_spec().is_some() {
        return Err(Error::UnsupportedFormat(
            "addons are not supported on animated images; add anim=first to flatten it".to_owned(),
        )
        .into());
    }
    let progressive = transform.is_progressive();
    let metadata_mode = transform.metadata_mode();
    if progressive
        && (!matches!(serve_format, Format::Jpeg | Format::Png)
            || !matches!(job, Job::Normal | Job::Passthrough))
    {
        return Err(Error::UnsupportedFormat(
            "progressive applies to static JPEG/PNG output only".to_owned(),
        )
        .into());
    }
    let overlay_bytes = if let Some((overlay_path, ..)) = &overlay_asset {
        Some(source.get(overlay_path).await.map_err(map_storage_error)?)
    } else {
        None
    };
    // Build (or fetch the cached) driver once per request; `IMAGE_DRIVER` selects pure vs libvips.
    let driver = config.resolve_driver()?;

    let encoded = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, Error> {
        match job {
            Job::GifFrames => crate::animation::transform_gif(
                &raw_bytes,
                &transform_clone,
                max_pixels,
                max_frames,
            ),
            Job::WebpToGif => crate::animation::transform_webp_to_gif(
                &raw_bytes,
                &transform_clone,
                max_pixels,
                max_frames,
            ),
            Job::Normal | Job::Passthrough => {
                let image = Image::from_bytes_with_limit_and_hint_and_driver(
                    &raw_bytes,
                    max_pixels,
                    decode_target,
                    Arc::clone(&driver),
                )?;
                let mut processed = transform_clone.apply_with_limit(image, max_pixels)?;
                if let (Some((_, opacity, position, x, y)), Some(overlay_raw)) =
                    (&overlay_asset, overlay_bytes.as_ref())
                {
                    let overlay_image = Image::from_bytes_with_limit_and_hint_and_driver(
                        overlay_raw,
                        max_pixels,
                        None,
                        driver,
                    )?;
                    processed = processed.place(&overlay_image, *position, *x, *y, *opacity);
                }
                if let Some((addon_name, addon_options)) = transform_clone.addon_spec() {
                    let addon = crate::addon::get_addon(addon_name).ok_or_else(|| {
                        Error::InvalidParameter(format!("unknown addon `{addon_name}`"))
                    })?;
                    processed = addon.apply(processed, addon_options)?;
                }
                let encoded = match auto_quality {
                    Some(auto) => processed.encode_auto_with_options(
                        serve_format,
                        auto,
                        !strip_icc,
                        progressive,
                    ),
                    // PNG is palette-quantized only when the URL asks for it (q=1..99 or
                    // q=auto*); the configured default quality never makes PNG lossy.
                    None if serve_format == Format::Png && !explicit_quality => {
                        processed.encode_with_options(serve_format, 100, !strip_icc, progressive)
                    }
                    None => processed.encode_with_options(
                        serve_format,
                        output_quality,
                        !strip_icc,
                        progressive,
                    ),
                }?;
                if metadata_mode == MetadataMode::Strip {
                    Ok(encoded)
                } else {
                    crate::metadata::splice(&raw_bytes, encoded, serve_format, metadata_mode)
                }
            }
        }
    })
    .await
    .map_err(|e| Error::Encode(format!("image worker panicked: {e}")))??;

    metrics::record_transform();
    let bytes = Bytes::from(encoded);
    if serve_hash != key_hash {
        store_alias(&cache, &config, &alias_path, &served_alias).await;
    }
    memcache::put(mem_limit, &serve_file, bytes.clone());
    sharedcache::put(&config, &serve_file, &bytes).await;
    let _ = cache.put(&serve_file, bytes.clone()).await;

    Ok(cached_response(
        bytes,
        serve_format,
        &serve_hash,
        &config,
        max_age,
        vary_accept,
        vary_hints,
        cache_tags.as_deref(),
    ))
}

/// Work performed for one request after the source header has been inspected.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Job {
    /// No pixel work; metadata-filtered animated bytes are served verbatim.
    Passthrough,
    /// Frame-by-frame animated GIF resize.
    GifFrames,
    /// Animated WebP decoded and re-encoded as animated GIF.
    WebpToGif,
    /// Normal single-image decode/transform/encode.
    Normal,
}

#[allow(clippy::too_many_arguments)]
fn cached_response(
    bytes: Bytes,
    format: Format,
    key_hash: &str,
    config: &ImageConfig,
    max_age: u32,
    vary_accept: bool,
    vary_hints: bool,
    cache_tags: Option<&str>,
) -> Response {
    metrics::record_bytes(bytes.len());
    ImageResponse::from_bytes(bytes, format)
        .with_weak_etag(key_hash)
        .max_age(max_age)
        .private(config.private)
        .vary_accept(vary_accept)
        .vary_hints(vary_hints)
        .with_cache_tags(cache_tags)
        .into_response()
}

fn resolve_auto_width(request: &Request, config: &ImageConfig) -> Result<u32, Error> {
    let mut breakpoints: Vec<u32> = Vec::new();
    for raw in &config.auto_widths {
        let raw = raw.trim();
        if raw.is_empty() {
            continue;
        }
        let width: u32 = raw.parse().map_err(|_| {
            Error::InvalidParameter("IMAGE_AUTO_WIDTHS values must be positive integers".to_owned())
        })?;
        if width == 0 || width > config.max_dimension {
            return Err(Error::InvalidParameter(
                "IMAGE_AUTO_WIDTHS values must be between 1 and IMAGE_MAX_DIMENSION".to_owned(),
            ));
        }
        breakpoints.push(width);
    }
    if breakpoints.is_empty() {
        breakpoints = vec![320, 640, 960, 1280]
            .into_iter()
            .filter(|&width| width <= config.max_dimension)
            .collect();
    }
    if breakpoints.is_empty() {
        breakpoints.push(config.max_dimension);
    }
    breakpoints.sort_unstable();
    breakpoints.dedup();
    let hint = [
        "sec-ch-width",
        "width",
        "sec-ch-viewport-width",
        "viewport-width",
    ]
    .into_iter()
    .find_map(|name| {
        request
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .and_then(|text| text.trim().parse::<u32>().ok())
            .filter(|&width| width > 0)
    });
    let max_breakpoint = breakpoints.last().copied().unwrap_or(config.max_dimension);
    let selected = hint.map_or(max_breakpoint, |width| {
        breakpoints
            .iter()
            .copied()
            .find(|&candidate| candidate >= width)
            .unwrap_or(max_breakpoint)
    });
    Ok(selected.min(config.max_dimension))
}

fn effective_max_age(config: &ImageConfig, transform: &Transform) -> Result<u32, Error> {
    let Some(exp) = transform.expiry() else {
        return Ok(config.max_age);
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    if now >= exp {
        return Err(Error::Expired);
    }
    let capped = (exp - now).min(u64::from(config.max_age));
    Ok(u32::try_from(capped).unwrap_or(config.max_age))
}

#[allow(clippy::too_many_arguments)]
fn not_modified_response(
    etag: &str,
    config: &ImageConfig,
    max_age: u32,
    vary_accept: bool,
    vary_hints: bool,
    cache_tags: Option<&str>,
) -> Response {
    let mut builder = laravel::axum::http::Response::builder()
        .status(StatusCode::NOT_MODIFIED)
        .header(header::ETAG, etag)
        .header(
            header::CACHE_CONTROL,
            cache_control(max_age, config.private),
        );
    let vary_value = match (vary_accept, vary_hints) {
        (true, true) => Some("Accept, Sec-CH-Width, Width, Sec-CH-Viewport-Width, Viewport-Width"),
        (true, false) => Some("Accept"),
        (false, true) => Some("Sec-CH-Width, Width, Sec-CH-Viewport-Width, Viewport-Width"),
        (false, false) => None,
    };
    if let Some(vary) = vary_value {
        builder = builder.header(header::VARY, vary);
    }
    if let Some(tags) = cache_tags {
        let name = laravel::axum::http::HeaderName::from_static("cache-tag");
        let surrogate = laravel::axum::http::HeaderName::from_static("surrogate-key");
        builder = builder
            .header(name, tags.to_owned())
            .header(surrogate, tags.to_owned());
    }
    Response::from_http(
        builder
            .body(Body::empty())
            .unwrap_or_else(|_| laravel::axum::http::Response::new(Body::empty())),
    )
}

async fn source_metadata(mem_limit: u64, source: &Disk, path: &str) -> laravel::Result<(u64, u64)> {
    if let Some(cached) = memcache::get_meta(mem_limit, path) {
        return Ok(cached);
    }
    let metadata = source.metadata(path).await.map_err(map_storage_error)?;
    let modified = metadata
        .last_modified
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    memcache::put_meta(mem_limit, path, metadata.size, modified);
    Ok((metadata.size, modified))
}

/// A derivative alias: the format and hash actually served for a negotiated key, written when the
/// served format differs from the negotiated one (animated and ICC fallbacks).
#[derive(Clone, Debug)]
struct Alias {
    format: Format,
    hash: String,
}

/// Borrowed request-scoped values needed to build a derivative response.
struct ServeContext<'a> {
    cache_root: &'a str,
    path: &'a str,
    config: &'a ImageConfig,
    max_age: u32,
    vary_accept: bool,
    vary_hints: bool,
    cache_tags: Option<String>,
}

/// Path of the alias file stored beside a derivative for a negotiated `key_hash`.
fn alias_file(cache_root: &str, path: &str, key_hash: &str) -> String {
    format!("{cache_root}/{path}/{key_hash}.alias")
}

/// Encodes an alias as one ASCII line: `<format> <hash>\n`.
fn encode_alias(alias: &Alias) -> Bytes {
    Bytes::from(format!("{} {}\n", alias.format.as_str(), alias.hash))
}

/// Parses an alias line, rejecting anything that is not a known format plus a hex hash.
fn parse_alias(bytes: &[u8]) -> Option<Alias> {
    let text = std::str::from_utf8(bytes).ok()?.trim();
    let (format, hash) = text.split_once(' ')?;
    let format = format.parse::<Format>().ok()?;
    if hash.is_empty() || hash.len() > 128 || !hash.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    Some(Alias {
        format,
        hash: hash.to_owned(),
    })
}

/// Loads an alias from memory, the shared cache store, then the derivative cache disk.
async fn load_alias(cache: &Disk, config: &ImageConfig, alias_path: &str) -> Option<Alias> {
    let mem_limit = config.memory_cache_bytes;
    if let Some(bytes) = memcache::get(mem_limit, alias_path)
        && let Some(alias) = parse_alias(&bytes)
    {
        return Some(alias);
    }
    if let Some(bytes) = sharedcache::get(config, alias_path).await
        && let Some(alias) = parse_alias(&bytes)
    {
        memcache::put(mem_limit, alias_path, bytes);
        return Some(alias);
    }
    if let Ok(bytes) = cache.get(alias_path).await
        && let Some(alias) = parse_alias(&bytes)
    {
        sharedcache::put(config, alias_path, &bytes).await;
        memcache::put(mem_limit, alias_path, bytes);
        return Some(alias);
    }
    None
}

/// Persists an alias beside the derivative, best-effort on the disk but always in memory.
async fn store_alias(cache: &Disk, config: &ImageConfig, alias_path: &str, alias: &Alias) {
    let bytes = encode_alias(alias);
    memcache::put(config.memory_cache_bytes, alias_path, bytes.clone());
    sharedcache::put(config, alias_path, &bytes).await;
    let _ = cache.put(alias_path, bytes).await;
}

/// Serves a cached derivative for `alias` from memory, the shared store or disk, if present.
async fn serve_from_cache(cache: &Disk, ctx: &ServeContext<'_>, alias: &Alias) -> Option<Response> {
    let mem_limit = ctx.config.memory_cache_bytes;
    let cache_file = format!(
        "{}/{}/{}.{}",
        ctx.cache_root,
        ctx.path,
        alias.hash,
        alias.format.extension()
    );
    let cached = if let Some(cached) = memcache::get(mem_limit, &cache_file) {
        cached
    } else if let Some(cached) = sharedcache::get(ctx.config, &cache_file).await {
        memcache::put(mem_limit, &cache_file, cached.clone());
        cached
    } else if let Ok(cached) = cache.get(&cache_file).await {
        sharedcache::put(ctx.config, &cache_file, &cached).await;
        memcache::put(mem_limit, &cache_file, cached.clone());
        cached
    } else {
        return None;
    };
    metrics::record_cache_hit();
    Some(cached_response(
        cached,
        alias.format,
        &alias.hash,
        ctx.config,
        ctx.max_age,
        ctx.vary_accept,
        ctx.vary_hints,
        ctx.cache_tags.as_deref(),
    ))
}

pub(crate) fn resolve_disk(name: Option<&str>) -> laravel::Result<Disk> {
    match name {
        Some(disk) if !disk.is_empty() => Ok(storage::disk(disk)?),
        _ => {
            let default_disk = laravel::config().filesystems.default.clone();
            Ok(storage::disk(&default_disk)?)
        }
    }
}

fn signing_key(config: &ImageConfig) -> Result<String, Error> {
    config
        .sign_key
        .clone()
        .or_else(|| laravel::config().app.key.clone())
        .filter(|k| !k.is_empty())
        .ok_or(Error::InvalidConfig(
            "set IMAGE_SIGN_KEY or APP_KEY to sign image URLs",
        ))
}

/// Keys that may verify an incoming `s=` signature: the current signing key plus the framework's
/// previous `APP_KEY` values, so links signed before a key rotation keep working. New URLs are
/// always signed with the current key only (see [`signing_key`]).
///
/// A separate `IMAGE_SIGN_KEY` signs and verifies in its own keyspace, so `APP_PREVIOUS_KEYS`
/// does not apply to it.
fn verification_keys(config: &ImageConfig) -> Result<Vec<String>, Error> {
    if let Some(key) = config.sign_key.clone().filter(|k| !k.is_empty()) {
        return Ok(vec![key]);
    }

    let app = &laravel::config().app;
    let mut keys: Vec<String> = app
        .key
        .clone()
        .filter(|k| !k.is_empty())
        .into_iter()
        .collect();
    keys.extend(app.previous_keys.iter().filter(|k| !k.is_empty()).cloned());
    if keys.is_empty() {
        return Err(Error::InvalidConfig(
            "set IMAGE_SIGN_KEY or APP_KEY to sign image URLs",
        ));
    }
    Ok(keys)
}

fn cache_hash(
    path: &str,
    metadata: (u64, u64, u64),
    transform: &Transform,
    format: Format,
    quality_key: &str,
    strip_icc: bool,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(path.as_bytes());
    hasher.update(b"\0");
    hasher.update(metadata.0.to_le_bytes());
    hasher.update(metadata.1.to_le_bytes());
    hasher.update(metadata.2.to_le_bytes());
    hasher.update(transform.cache_query().as_bytes());
    hasher.update(b"\0");
    hasher.update(format.as_str().as_bytes());
    hasher.update(quality_key.as_bytes());
    hasher.update([u8::from(strip_icc)]);
    hex_prefix(&hasher.finalize()[..16])
}

/// Builds the deterministic CDN purge tag for a source path: `img,img:<sha256-prefix>`.
fn cache_tag_value(path: &str) -> String {
    let digest = Sha256::digest(path.as_bytes());
    format!("img,img:{}", hex_prefix(&digest[..8]))
}

fn cache_control(seconds: u32, private: bool) -> String {
    if private {
        format!("private, max-age={seconds}")
    } else {
        format!("public, max-age={seconds}, immutable")
    }
}

fn if_none_match_hit(header: Option<&laravel::http::HeaderValue>, etag: &str) -> bool {
    let Some(raw) = header.and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let normalized = etag.trim_start_matches("W/");
    raw.split(',').any(|candidate| {
        let c = candidate.trim();
        c == "*" || c == etag || c.trim_start_matches("W/") == normalized
    })
}

fn map_storage_error(err: laravel::Error) -> laravel::Error {
    if err.downcast_ref::<NotFound>().is_some() || err.downcast_ref::<InvalidPath>().is_some() {
        return Error::NotFound.into();
    }
    if err.downcast_ref::<TooLarge>().is_some() {
        return Error::FileTooLarge {
            max_size: MAX_SOURCE_BYTES,
        }
        .into();
    }
    err
}

fn cpu_semaphore() -> &'static Semaphore {
    static SEM: OnceLock<Semaphore> = OnceLock::new();
    SEM.get_or_init(|| {
        let permits = std::thread::available_parallelism().map_or(4, std::num::NonZeroUsize::get);
        Semaphore::new(permits)
    })
}

async fn acquire_flight(key: &str) -> OwnedMutexGuard<()> {
    static FLIGHTS: OnceLock<Mutex<HashMap<String, Arc<AsyncMutex<()>>>>> = OnceLock::new();
    let map = FLIGHTS.get_or_init(|| Mutex::new(HashMap::new()));
    let lock = {
        let mut guard = map
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Periodically prune uncontended entries so the map stays bounded.
        if guard.len() > 2048 {
            guard.retain(|_, v| Arc::strong_count(v) > 1);
        }
        Arc::clone(
            guard
                .entry(key.to_owned())
                .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
        )
    };
    lock.lock_owned().await
}
