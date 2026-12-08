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
use crate::image::{Image, hex_prefix};
use crate::memcache;
use crate::transform::{AnimationMode, Transform, normalize_path, sign, valid_preset_name, verify};
use crate::{Error, ImageConfig};

/// Maximum source file size read by the dynamic HTTP route (64 MiB).
const MAX_SOURCE_BYTES: u64 = 64 * 1024 * 1024;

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

    /// Sets a weak `ETag` based on a deterministic cache key.
    #[must_use]
    pub fn with_weak_etag(mut self, key: &str) -> Self {
        self.etag = Some(format!("W/\"{key}\""));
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
        if self.vary_accept {
            builder = builder.header(header::VARY, "Accept");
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
pub async fn show(Params(raw_path): Params<String>, request: Request) -> laravel::Result<Response> {
    let config = laravel::config().section::<ImageConfig>().clone();
    let path = normalize_path(&raw_path)?.to_owned();

    let presets = config.preset_map()?;
    let (transform, signature) = Transform::parse_with_presets(
        request.uri().query().unwrap_or(""),
        &presets,
        config.presets_only,
    )?;
    let key = signing_key(&config)?;
    if !signature
        .as_deref()
        .is_some_and(|sig| verify(&key, &path, &transform, sig))
    {
        return Err(Error::InvalidSignature.into());
    }
    transform.validate(&config)?;
    let max_age = effective_max_age(&config, &transform)?;

    let accept = request
        .headers()
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok());
    let vary_accept = matches!(transform.output_format(), Some(OutputFormat::Auto));
    let output_format = transform.resolve_format(&path, accept, config.format);
    let output_quality = transform.output_quality().unwrap_or(config.quality);

    let source = resolve_disk(config.source_disk.as_deref())?;
    let mem_limit = config.memory_cache_bytes;
    let (source_size, modified) = source_metadata(mem_limit, &source, &path).await?;
    if source_size > MAX_SOURCE_BYTES {
        return Err(Error::FileTooLarge {
            max_size: MAX_SOURCE_BYTES,
        }
        .into());
    }

    let strip_icc = transform.effective_strip_icc(config.strip_icc);
    let key_hash = cache_hash(
        &path,
        source_size,
        modified,
        &transform,
        output_format,
        output_quality,
        strip_icc,
    );
    let etag_value = format!("W/\"{key_hash}\"");

    if if_none_match_hit(request.headers().get(header::IF_NONE_MATCH), &etag_value) {
        return Ok(not_modified_response(
            &etag_value,
            &config,
            max_age,
            vary_accept,
        ));
    }

    let cache = resolve_disk(config.cache_disk.as_deref())?;
    let cache_root = config.cache_path.trim_matches('/');
    let cache_file = format!(
        "{cache_root}/{path}/{key_hash}.{}",
        output_format.extension()
    );

    let response_meta = ResponseMeta {
        format: output_format,
        key_hash: &key_hash,
        config: &config,
        max_age,
        vary_accept,
    };
    if let Some(response) = cached_derivative(&cache, mem_limit, &cache_file, &response_meta).await
    {
        return Ok(response);
    }

    let _flight_guard = acquire_flight(&cache_file).await;
    if let Some(response) = cached_derivative(&cache, mem_limit, &cache_file, &response_meta).await
    {
        return Ok(response);
    }

    // Fetch the source first: I/O should not hold a CPU permit.
    let raw_bytes = source.get(&path).await.map_err(map_storage_error)?;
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

    // A negotiated/defaulted format can resolve to a different effective format for animation.
    // Recompute the cache key/file so the bytes are stored and labelled under the real format.
    let serve_hash = if serve_format == output_format {
        key_hash.clone()
    } else {
        cache_hash(
            &path,
            source_size,
            modified,
            &transform,
            serve_format,
            output_quality,
            strip_icc,
        )
    };
    let serve_file = if serve_format == output_format {
        cache_file.clone()
    } else {
        format!(
            "{cache_root}/{path}/{serve_hash}.{}",
            serve_format.extension()
        )
    };
    if serve_hash != key_hash {
        let meta = ResponseMeta {
            format: serve_format,
            key_hash: &serve_hash,
            config: &config,
            max_age,
            vary_accept,
        };
        if let Some(response) = cached_derivative(&cache, mem_limit, &serve_file, &meta).await {
            return Ok(response);
        }
    }

    if job == Job::Passthrough {
        // Strip EXIF/XMP (always) and ICC (when requested) from WebP; GIF has neither in practice.
        let bytes = if animation.format == Format::Webp {
            Bytes::from(
                crate::animation::sanitize_webp(&raw_bytes, strip_icc).ok_or_else(|| {
                    Error::Decode(
                        "malformed animated WebP container; refusing to pass through unsanitised metadata"
                            .to_owned(),
                    )
                })?,
            )
        } else {
            raw_bytes
        };
        memcache::put(mem_limit, &serve_file, bytes.clone());
        let _ = cache.put(&serve_file, bytes.clone()).await;
        return Ok(cached_response(
            bytes,
            serve_format,
            &serve_hash,
            &config,
            max_age,
            vary_accept,
        ));
    }

    // Take the CPU permit only around decode/transform/encode.
    let _permit = cpu_semaphore()
        .acquire()
        .await
        .map_err(|_| Error::Encode("image worker semaphore closed".to_owned()))?;

    let transform_clone = transform.clone();
    let decode_target = transform.decode_target();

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
                let image =
                    Image::from_bytes_with_limit_and_hint(&raw_bytes, max_pixels, decode_target)?;
                let processed = transform_clone.apply_with_limit(image, max_pixels)?;
                processed.encode_with_icc(serve_format, output_quality, !strip_icc)
            }
        }
    })
    .await
    .map_err(|e| Error::Encode(format!("image worker panicked: {e}")))??;

    let bytes = Bytes::from(encoded);
    memcache::put(mem_limit, &serve_file, bytes.clone());
    let _ = cache.put(&serve_file, bytes.clone()).await;

    Ok(cached_response(
        bytes,
        serve_format,
        &serve_hash,
        &config,
        max_age,
        vary_accept,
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

fn cached_response(
    bytes: Bytes,
    format: Format,
    key_hash: &str,
    config: &ImageConfig,
    max_age: u32,
    vary_accept: bool,
) -> Response {
    ImageResponse::from_bytes(bytes, format)
        .with_weak_etag(key_hash)
        .max_age(max_age)
        .private(config.private)
        .vary_accept(vary_accept)
        .into_response()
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

fn not_modified_response(
    etag: &str,
    config: &ImageConfig,
    max_age: u32,
    vary_accept: bool,
) -> Response {
    let mut builder = laravel::axum::http::Response::builder()
        .status(StatusCode::NOT_MODIFIED)
        .header(header::ETAG, etag)
        .header(
            header::CACHE_CONTROL,
            cache_control(max_age, config.private),
        );
    if vary_accept {
        builder = builder.header(header::VARY, "Accept");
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

/// Response headers shared by every derivative served for one request.
struct ResponseMeta<'a> {
    format: Format,
    key_hash: &'a str,
    config: &'a ImageConfig,
    max_age: u32,
    vary_accept: bool,
}

impl ResponseMeta<'_> {
    fn respond(&self, bytes: Bytes) -> Response {
        cached_response(
            bytes,
            self.format,
            self.key_hash,
            self.config,
            self.max_age,
            self.vary_accept,
        )
    }
}

async fn cached_derivative(
    cache: &Disk,
    mem_limit: u64,
    cache_file: &str,
    meta: &ResponseMeta<'_>,
) -> Option<Response> {
    if let Some(cached) = memcache::get(mem_limit, cache_file) {
        return Some(meta.respond(cached));
    }
    if let Ok(cached) = cache.get(cache_file).await {
        memcache::put(mem_limit, cache_file, cached.clone());
        return Some(meta.respond(cached));
    }
    None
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

fn cache_hash(
    path: &str,
    size: u64,
    modified: u64,
    transform: &Transform,
    format: Format,
    quality: u8,
    strip_icc: bool,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(path.as_bytes());
    hasher.update(b"\0");
    hasher.update(size.to_le_bytes());
    hasher.update(modified.to_le_bytes());
    hasher.update(transform.cache_query().as_bytes());
    hasher.update(b"\0");
    hasher.update(format.as_str().as_bytes());
    hasher.update([quality]);
    hasher.update([u8::from(strip_icc)]);
    hex_prefix(&hasher.finalize()[..16])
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
