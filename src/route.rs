//! Signed dynamic HTTP route (`GET /img/{*path}`), caching, singleflight, and `ImageResponse`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::UNIX_EPOCH;

use laravel::axum::body::Body;
use laravel::http::{IntoResponse, Request, Response, StatusCode, header};
use laravel::routing::Params;
use laravel::storage::{self, Bytes, Disk, InvalidPath, NotFound, TooLarge};
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard, Semaphore};

use crate::format::{Format, OutputFormat};
use crate::image::{Image, hex_prefix};
use crate::transform::{Transform, normalize_path, sign, verify};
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

/// `GET /img/{*path}` — dynamic on-the-fly signed image transformation route.
///
/// Verifies HMAC-SHA256 signature, validates dimension/pixel limits, resolves `fm=auto` via
/// `Accept`, serves cached derivatives with weak `ETag` + `304 Not Modified`, deduplicates
/// concurrent cache misses (singleflight), and bounds CPU concurrency to available cores.
///
/// # Errors
///
/// Returns status-mapped [`Error`] (`400`, `403`, `404`, `422`) or storage errors.
pub async fn show(Params(raw_path): Params<String>, request: Request) -> laravel::Result<Response> {
    let config = laravel::config().section::<ImageConfig>().clone();
    let path = normalize_path(&raw_path)?.to_owned();

    let (transform, signature) = Transform::parse(request.uri().query().unwrap_or(""))?;
    let key = signing_key(&config)?;
    if !signature
        .as_deref()
        .is_some_and(|sig| verify(&key, &path, &transform, sig))
    {
        return Err(Error::InvalidSignature.into());
    }
    transform.validate(&config)?;

    let accept = request
        .headers()
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok());
    let vary_accept = matches!(transform.output_format(), Some(OutputFormat::Auto));
    let output_format = transform.resolve_format(&path, accept, config.format);
    let output_quality = transform.output_quality().unwrap_or(config.quality);

    let source = resolve_disk(config.source_disk.as_deref())?;
    let metadata = source.metadata(&path).await.map_err(map_storage_error)?;
    if metadata.size > MAX_SOURCE_BYTES {
        return Err(Error::FileTooLarge {
            max_size: MAX_SOURCE_BYTES,
        }
        .into());
    }
    let modified = metadata
        .last_modified
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());

    let key_hash = cache_hash(
        &path,
        metadata.size,
        modified,
        &transform,
        output_format,
        output_quality,
    );
    let etag_value = format!("W/\"{key_hash}\"");

    if if_none_match_hit(request.headers().get(header::IF_NONE_MATCH), &etag_value) {
        return Ok(not_modified_response(&etag_value, &config, vary_accept));
    }

    let cache = resolve_disk(config.cache_disk.as_deref())?;
    let cache_root = config.cache_path.trim_matches('/');
    let cache_file = format!(
        "{cache_root}/{path}/{key_hash}.{}",
        output_format.extension()
    );

    if let Ok(cached) = cache.get(&cache_file).await {
        return Ok(cached_response(
            cached,
            output_format,
            &key_hash,
            &config,
            vary_accept,
        ));
    }

    let _flight_guard = acquire_flight(&cache_file).await;
    if let Ok(cached) = cache.get(&cache_file).await {
        return Ok(cached_response(
            cached,
            output_format,
            &key_hash,
            &config,
            vary_accept,
        ));
    }

    let _permit = cpu_semaphore()
        .acquire()
        .await
        .map_err(|_| Error::Encode("image worker semaphore closed".to_owned()))?;

    let raw_bytes = source.get(&path).await.map_err(map_storage_error)?;
    let max_pixels = config.max_pixels;
    let transform_clone = transform.clone();

    let encoded = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, Error> {
        let image = Image::from_bytes_with_limit(&raw_bytes, max_pixels)?;
        let processed = transform_clone.apply_with_limit(image, max_pixels)?;
        processed.encode(output_format, output_quality)
    })
    .await
    .map_err(|e| Error::Encode(format!("image worker panicked: {e}")))??;

    let bytes = Bytes::from(encoded);
    let _ = cache.put(&cache_file, bytes.clone()).await;

    Ok(cached_response(
        bytes,
        output_format,
        &key_hash,
        &config,
        vary_accept,
    ))
}

fn cached_response(
    bytes: Bytes,
    format: Format,
    key_hash: &str,
    config: &ImageConfig,
    vary_accept: bool,
) -> Response {
    ImageResponse::from_bytes(bytes, format)
        .with_weak_etag(key_hash)
        .max_age(config.max_age)
        .private(config.private)
        .vary_accept(vary_accept)
        .into_response()
}

fn not_modified_response(etag: &str, config: &ImageConfig, vary_accept: bool) -> Response {
    let mut builder = laravel::axum::http::Response::builder()
        .status(StatusCode::NOT_MODIFIED)
        .header(header::ETAG, etag)
        .header(
            header::CACHE_CONTROL,
            cache_control(config.max_age, config.private),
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
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(path.as_bytes());
    hasher.update(b"\0");
    hasher.update(size.to_le_bytes());
    hasher.update(modified.to_le_bytes());
    hasher.update(transform.query().as_bytes());
    hasher.update(b"\0");
    hasher.update(format.as_str().as_bytes());
    hasher.update([quality]);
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
