//! Dynamic image manipulation library for [Laravel Rust](https://laravel.com/rust).
//!
//! Provides two composable layers:
//! 1. **Fluent manipulation API** (`Image`): crop, resize, scale, cover, contain (including
//!    dominant-color fill), rotate, flip, sharpen, contrast, brightness, gamma, saturation, blur,
//!    pixelate, colorize, named presets (`warm`, `cool`, `vivid`, `vintage`, `noir`, `grayscale`,
//!    `sepia`, `invert`), watermarks, EXIF auto-orient, pluggable drivers, and custom
//!    transformations.
//! 2. **Signed on-the-fly HTTP engine** (`ImageServiceProvider` + `GET /img/{*path}`): canonical
//!    HMAC-SHA256 signed URLs shared identically with `solutionforest/laravel-image-go`, disk
//!    caching, weak `ETag` / `304`, `fm=auto` (`Accept` AVIF/WebP negotiation), singleflight,
//!    concurrency limiting, decompression-bomb protection, and `laravel image:clear`.
//!
//! # Quick Example
//!
//! ```
//! use laravel_image::{Background, Color, Filter, Image, Position};
//!
//! let bytes = Image::create_with_color(200, 100, Color::rgb(40, 120, 200))
//!     .cover_at(80, 80, Position::focal(0.5, 0.3))
//!     .sharpen(15)
//!     .contrast(10)
//!     .filter(Filter::Warm)
//!     .to_webp()
//!     .quality(82)
//!     .to_bytes()?;
//! assert!(!bytes.is_empty());
//! # Ok::<(), laravel_image::Error>(())
//! ```

// The default build (no `vips` feature) forbids `unsafe` entirely. The optional `vips` module
// contains the only `unsafe` in the crate (two reviewed FFI calls), so the crate lint is a
// `deny` that the module locally relaxes; `forbid` is restored whenever `vips` is off.
#![cfg_attr(not(feature = "vips"), forbid(unsafe_code))]

mod addon;
mod animation;
mod color;
mod command;
mod driver;
mod filters;
mod format;
mod icc;
mod image;
mod memcache;
mod metadata;
mod metrics;
mod quality;
mod quantize;
mod remote;
mod route;
mod sharedcache;
mod transform;
#[cfg(feature = "vips")]
mod vips;

use std::collections::HashMap;
use std::fmt;

use laravel::config::{Config, Env, Section};
use laravel::container::{Container, Registrar};
use laravel::context::Context;
use laravel::errors::Status;
use laravel::foundation::ServiceProvider;

pub use crate::addon::{ImageAddon, register_addon, registered_addons, unregister_addon};
pub use crate::color::{Background, Color, dominant_color};
pub use crate::command::{clear, warm};
pub use crate::driver::{DecodedImage, DriverKind, ImageDriver, PureRustDriver, Transformation};
pub use crate::filters::Filter;
pub use crate::format::{Format, OutputFormat};
pub use crate::icc::SourceIcc;
pub use crate::image::{CropRect, DEFAULT_MAX_PIXELS, DEFAULT_QUALITY, Flip, Image, Position};
pub use crate::metrics::{ImageMetrics, metrics, reset_metrics};
pub use crate::quality::AutoQuality;
pub use crate::remote::RemoteSource;
pub use crate::route::{
    ImageResponse, preset_url, show, signed_preset_url, signed_url, signed_url_until, srcset,
    srcset_dpr, url, url_until,
};
pub use crate::transform::{
    AnimationMode, Fit, MetadataMode, Transform, Trim, normalize_path, sign, verify,
};
#[cfg(feature = "vips")]
pub use crate::vips::VipsDriver;

/// Configuration section loaded from `IMAGE_*` environment variables or `with_config`.
#[derive(Clone, PartialEq, Eq, Section)]
#[allow(clippy::struct_excessive_bools)]
pub struct ImageConfig {
    /// Maximum source or output pixel count (`width * height`).
    #[env("IMAGE_MAX_PIXELS", default = 40_000_000)]
    pub max_pixels: u64,
    /// Maximum requested width or height in pixels after `dpr`.
    #[env("IMAGE_MAX_DIMENSION", default = 4000)]
    pub max_dimension: u32,
    /// Default lossy encoding quality (`1..=100`) when URL omits `q`.
    #[env("IMAGE_QUALITY", default = 80)]
    pub quality: u8,
    /// Default output format when URL omits `fm` (`None` falls back to path extension, then JPEG).
    #[env("IMAGE_FORMAT")]
    pub format: Option<Format>,
    /// HMAC-SHA256 signing key (`None` falls back to `APP_KEY`).
    #[env("IMAGE_SIGN_KEY")]
    pub sign_key: Option<String>,
    /// Source storage disk (`None` uses default disk).
    #[env("IMAGE_SOURCE_DISK")]
    pub source_disk: Option<String>,
    /// Cache storage disk (`None` uses default disk).
    #[env("IMAGE_CACHE_DISK")]
    pub cache_disk: Option<String>,
    /// Directory inside cache disk where transformed derivatives are stored.
    #[env("IMAGE_CACHE_PATH", default = ".image-cache")]
    pub cache_path: String,
    /// `Cache-Control` `max-age` in seconds.
    #[env("IMAGE_MAX_AGE", default = 31_536_000)]
    pub max_age: u32,
    /// Emit `Cache-Control: private` (for authenticated image routes).
    #[env("IMAGE_PRIVATE", default = false)]
    pub private: bool,
    /// Route prefix for dynamic image serving (set empty string to disable automatic registration).
    #[env("IMAGE_ROUTE", default = "/img")]
    pub route: String,
    /// Named URL presets used via `p=<name>` (`IMAGE_PRESETS`, `name=query` pairs separated by `;`).
    #[env("IMAGE_PRESETS", separator = ";")]
    pub presets: Vec<String>,
    /// Reject any non-preset visual parameter (`IMAGE_PRESETS_ONLY`, default false).
    #[env("IMAGE_PRESETS_ONLY", default = false)]
    pub presets_only: bool,
    /// Byte budget for the optional in-memory derivative LRU (`0` = disabled).
    #[env("IMAGE_MEMORY_CACHE_BYTES", default = 0)]
    pub memory_cache_bytes: u64,
    /// Name of a `laravel-rust` cache store (for example `redis`) used as a shared tier between
    /// memory and the cache disk (`IMAGE_CACHE_STORE`, unset = disabled).
    #[env("IMAGE_CACHE_STORE")]
    pub cache_store: Option<String>,
    /// Largest encoded derivative stored in the shared cache store, in bytes
    /// (`IMAGE_CACHE_STORE_MAX_BYTES`, default 262144).
    #[env("IMAGE_CACHE_STORE_MAX_BYTES", default = 262_144)]
    pub cache_store_max_bytes: u64,
    /// Time-to-live of shared cache store entries in seconds (`IMAGE_CACHE_STORE_TTL`, default 86400).
    #[env("IMAGE_CACHE_STORE_TTL", default = 86_400)]
    pub cache_store_ttl: u32,
    /// Strip the ICC colour profile from output by default (`IMAGE_STRIP_ICC`, default false).
    #[env("IMAGE_STRIP_ICC", default = false)]
    pub strip_icc: bool,
    /// Maximum number of frames decoded when resizing an animated source
    /// (`IMAGE_MAX_FRAMES`, default 200).
    #[env("IMAGE_MAX_FRAMES", default = 200)]
    pub max_frames: u32,
    /// Active image driver (`IMAGE_DRIVER`, `pure` | `vips`, default `pure`).
    ///
    /// `vips` is only available when the crate is built with the `vips` feature; selecting it in a
    /// build without the feature fails at boot rather than silently using the pure driver.
    #[env("IMAGE_DRIVER", default = DriverKind::Pure)]
    pub driver: DriverKind,
    /// Emit deterministic CDN purge tags (`Cache-Tag` and `Surrogate-Key`) on responses
    /// (`IMAGE_CACHE_TAGS`, default false). The tag is `img,img:<sha256-prefix-of-path>`.
    #[env("IMAGE_CACHE_TAGS", default = false)]
    pub cache_tags: bool,
    /// Responsive width breakpoints used by `w=auto` (`IMAGE_AUTO_WIDTHS`, comma separated).
    #[env("IMAGE_AUTO_WIDTHS", separator = ",")]
    pub auto_widths: Vec<String>,
    /// Allowlisted hosts for signed `remote=` source URLs (`IMAGE_REMOTE_HOSTS`, comma separated).
    #[env("IMAGE_REMOTE_HOSTS", separator = ",")]
    pub remote_hosts: Vec<String>,
}

impl fmt::Debug for ImageConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImageConfig")
            .field("max_pixels", &self.max_pixels)
            .field("max_dimension", &self.max_dimension)
            .field("quality", &self.quality)
            .field("format", &self.format)
            .field("sign_key", &self.sign_key.as_ref().map(|_| "[redacted]"))
            .field("source_disk", &self.source_disk)
            .field("cache_disk", &self.cache_disk)
            .field("cache_path", &self.cache_path)
            .field("max_age", &self.max_age)
            .field("private", &self.private)
            .field("route", &self.route)
            .field("presets", &self.presets)
            .field("presets_only", &self.presets_only)
            .field("memory_cache_bytes", &self.memory_cache_bytes)
            .field("cache_store", &self.cache_store)
            .field("cache_store_max_bytes", &self.cache_store_max_bytes)
            .field("cache_store_ttl", &self.cache_store_ttl)
            .field("strip_icc", &self.strip_icc)
            .field("max_frames", &self.max_frames)
            .field("driver", &self.driver)
            .field("cache_tags", &self.cache_tags)
            .field("auto_widths", &self.auto_widths)
            .field("remote_hosts", &self.remote_hosts)
            .finish()
    }
}

impl ImageConfig {
    /// Validates configuration invariants at application boot.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidConfig`] when any limit, quality, route, or cache path is unsafe.
    pub fn validate(&self) -> Result<(), Error> {
        if self.max_pixels == 0 {
            return Err(Error::InvalidConfig(
                "IMAGE_MAX_PIXELS must be greater than 0",
            ));
        }
        if self.max_dimension == 0 {
            return Err(Error::InvalidConfig(
                "IMAGE_MAX_DIMENSION must be greater than 0",
            ));
        }
        if self.max_frames == 0 {
            return Err(Error::InvalidConfig(
                "IMAGE_MAX_FRAMES must be greater than 0",
            ));
        }
        if !(1..=100).contains(&self.quality) {
            return Err(Error::InvalidConfig(
                "IMAGE_QUALITY must be between 1 and 100",
            ));
        }
        if self.driver == DriverKind::Vips && !cfg!(feature = "vips") {
            return Err(Error::InvalidConfig(
                "IMAGE_DRIVER=vips requires rebuilding with `--features vips`",
            ));
        }
        if !self.route.is_empty() && !self.route.starts_with('/') {
            return Err(Error::InvalidConfig(
                "IMAGE_ROUTE must start with `/` or be empty",
            ));
        }
        let cache_path = self.cache_path.trim_matches('/');
        if cache_path.is_empty()
            || cache_path.contains('\\')
            || cache_path
                .split('/')
                .any(|part| matches!(part, "" | "." | ".."))
        {
            return Err(Error::InvalidConfig(
                "IMAGE_CACHE_PATH must be a non-empty relative directory below the disk root",
            ));
        }
        for raw in &self.auto_widths {
            let raw = raw.trim();
            if raw.is_empty() {
                continue;
            }
            let width: u32 = raw.parse().map_err(|_| {
                Error::InvalidConfig("IMAGE_AUTO_WIDTHS values must be positive integers")
            })?;
            if width == 0 || width > self.max_dimension {
                return Err(Error::InvalidConfig(
                    "IMAGE_AUTO_WIDTHS values must be between 1 and IMAGE_MAX_DIMENSION",
                ));
            }
        }
        let presets = self.preset_map()?;
        for name in presets.keys() {
            Transform::parse_with_presets(&format!("p={name}"), &presets, false).map_err(|_| {
                Error::InvalidConfig(
                    "each IMAGE_PRESETS value must only use known visual parameters (no `p`, `s`, `exp`, or duplicates)",
                )
            })?;
        }
        Ok(())
    }

    /// Builds the configured [`ImageDriver`] (initialising libvips once when `vips` is selected).
    ///
    /// The driver is cheap to clone (an `Arc`); callers should build it once per request or once
    /// per application and reuse it for the whole decode/encode pipeline.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidConfig`] when `vips` is selected without the feature, or
    /// [`Error::DriverUnavailable`] when libvips fails to initialise (missing or older than 8.15).
    pub fn resolve_driver(&self) -> Result<std::sync::Arc<dyn ImageDriver>, Error> {
        self.driver.build()
    }

    /// Parses `IMAGE_PRESETS` entries (`name=query` pairs) into a `name -> query` map.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidConfig`] when an entry is not a `name=query` pair, a name is not
    /// `[A-Za-z0-9_.-]+`, or a name is repeated.
    pub fn preset_map(&self) -> Result<HashMap<String, String>, Error> {
        let mut map = HashMap::new();
        for entry in &self.presets {
            let entry = entry.trim();
            if entry.is_empty() {
                continue;
            }
            let Some((name, query)) = entry.split_once('=') else {
                return Err(Error::InvalidConfig(
                    "IMAGE_PRESETS entries must be `name=query` pairs",
                ));
            };
            let name = name.trim();
            if !transform::valid_preset_name(name) {
                return Err(Error::InvalidConfig(
                    "IMAGE_PRESETS names must match `[A-Za-z0-9_.-]+`",
                ));
            }
            if map
                .insert(name.to_owned(), query.trim().to_owned())
                .is_some()
            {
                return Err(Error::InvalidConfig("IMAGE_PRESETS names must be unique"));
            }
        }
        Ok(map)
    }
}

/// Errors returned by image manipulation, URL parsing, signature verification, and configuration.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error, Status)]
#[non_exhaustive]
pub enum Error {
    /// Source or output dimensions exceed the pixel limit.
    #[error("image dimensions {width}x{height} exceed limit of {max_pixels} pixels")]
    #[status(422)]
    TooLarge {
        /// Width in pixels.
        width: u32,
        /// Height in pixels.
        height: u32,
        /// Configured pixel limit.
        max_pixels: u64,
    },
    /// Source file byte size exceeds the maximum allowed by the route.
    #[error("source image exceeds maximum size of {max_size} bytes")]
    #[status(422)]
    FileTooLarge {
        /// Maximum file size in bytes.
        max_size: u64,
    },
    /// Animated source has more frames than the configured limit.
    #[error("animated image has {frames} frames, exceeding limit of {max_frames}")]
    #[status(422)]
    TooManyFrames {
        /// Number of frames encountered.
        frames: u32,
        /// Configured frame limit.
        max_frames: u32,
    },
    /// Format is not supported by the active driver.
    #[error("unsupported image format: {0}")]
    #[status(422)]
    UnsupportedFormat(String),
    /// Image bytes could not be decoded.
    #[error("failed to decode image: {0}")]
    #[status(422)]
    Decode(String),
    /// Image could not be encoded.
    #[error("failed to encode image: {0}")]
    #[status(500)]
    Encode(String),
    /// Local I/O error.
    #[error("image I/O error: {0}")]
    #[status(500)]
    Io(String),
    /// Source image was not found on storage.
    #[error("image not found")]
    #[status(404)]
    NotFound,
    /// Query parameter is unknown, duplicate, malformed, or out of range.
    #[error("invalid image parameter: {0}")]
    #[status(400)]
    InvalidParameter(String),
    /// Signed URL signature is missing or invalid.
    #[error("invalid or missing image URL signature")]
    #[status(403)]
    InvalidSignature,
    /// Signed URL `exp` unix timestamp has passed.
    #[error("image URL has expired")]
    #[status(403)]
    Expired,
    /// Remote source fetch failed or was rejected by the SSRF policy.
    #[error("remote image source error: {0}")]
    #[status(400)]
    RemoteSource(String),
    /// Invalid [`ImageConfig`].
    #[error("invalid image config: {0}")]
    #[status(500)]
    InvalidConfig(&'static str),
    /// The selected image driver could not be initialised (for example libvips is missing or older
    /// than the required 8.15).
    #[error("image driver unavailable: {0}")]
    #[status(500)]
    DriverUnavailable(String),
}

/// Laravel Rust service provider registering [`ImageConfig`], `image:clear`, and `GET /img/{*path}`.
#[derive(Clone, Copy, Debug, Default)]
pub struct ImageServiceProvider;

impl ServiceProvider for ImageServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        config.discover(env!("CARGO_CRATE_NAME"), env);
    }

    fn register(&self, app: &mut Registrar) {
        app.discover(env!("CARGO_CRATE_NAME"));

        let prefix = app
            .config()
            .section::<ImageConfig>()
            .route
            .trim_end_matches('/')
            .to_owned();
        if prefix.is_empty() {
            return;
        }

        app.routing().routes(move |route| {
            route.get(&format!("{prefix}/{{*path}}"), show);
        });
    }

    async fn boot(&self, app: &Container) -> laravel::Result<()> {
        let config = app.config().section::<ImageConfig>();
        config.validate()?;
        // Fail fast at boot: initialising libvips here (and checking its version) means a
        // misconfigured `IMAGE_DRIVER=vips` never surfaces as a per-request 500.
        let _driver = config.resolve_driver()?;
        let has_key = config
            .sign_key
            .as_deref()
            .or_else(|| app.config().app.key.as_deref())
            .is_some_and(|k| !k.is_empty());
        if !config.route.is_empty() && !has_key {
            return Err(
                Error::InvalidConfig("set IMAGE_SIGN_KEY or APP_KEY to sign image URLs").into(),
            );
        }
        Ok(())
    }
}

pub(crate) fn max_pixels() -> u64 {
    Context::current()
        .and_then(|_| laravel::config().get::<ImageConfig>().map(|c| c.max_pixels))
        .unwrap_or(DEFAULT_MAX_PIXELS)
}

/// Builds the driver configured in the active Laravel application, if any.
///
/// Used by the fluent `from_storage` / `from_url` entry points so they honour `IMAGE_DRIVER`. When
/// there is no application context (for example a plain unit test) this falls back to the pure
/// driver, matching the previous behaviour.
pub(crate) fn configured_driver() -> Result<std::sync::Arc<dyn ImageDriver>, Error> {
    if Context::current().is_some()
        && let Some(config) = laravel::config().get::<ImageConfig>()
    {
        return config.resolve_driver();
    }
    Ok(std::sync::Arc::new(PureRustDriver))
}
