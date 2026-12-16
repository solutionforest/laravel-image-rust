//! Fluent image manipulation API with Laravel PHP 13 parity and rich filters.

use std::fmt;
use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use fast_image_resize::images::{Image as FirImage, ImageRef as FirImageRef};
use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};
use image::{Rgba, RgbaImage};
use laravel::storage::{self, Bytes};
use sha2::{Digest, Sha256};

use crate::color::{Background, Color, dominant_color};
use crate::driver::{ImageDriver, PureRustDriver, Transformation};
use crate::filters::{self, Filter};
use crate::format::Format;
use crate::remote::RemoteSource;
use crate::route::ImageResponse;
use crate::{Error, max_pixels};

/// Default maximum decoded or output pixel count (40 megapixels).
pub const DEFAULT_MAX_PIXELS: u64 = 40_000_000;

/// Default lossy output quality (`1..=100`).
pub const DEFAULT_QUALITY: u8 = 80;

/// Anchor or focal point for cropping (`cover`), positioning (`contain`), and watermarking (`place`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Position {
    /// Center of the image (`50%, 50%`).
    #[default]
    Center,
    /// Top center (`50%, 0%`).
    Top,
    /// Bottom center (`50%, 100%`).
    Bottom,
    /// Middle left (`0%, 50%`).
    Left,
    /// Middle right (`100%, 50%`).
    Right,
    /// Top-left corner (`0%, 0%`).
    TopLeft,
    /// Top-right corner (`100%, 0%`).
    TopRight,
    /// Bottom-left corner (`0%, 100%`).
    BottomLeft,
    /// Bottom-right corner (`100%, 100%`).
    BottomRight,
    /// Custom focal point in percentage hundredths (`x: 0..=100`, `y: 0..=100`).
    Focal {
        /// Horizontal focal coordinate (`0` = left, `100` = right).
        x: u8,
        /// Vertical focal coordinate (`0` = top, `100` = bottom).
        y: u8,
    },
    /// Content-aware saliency focal point (`pos=smart`), resolved at crop time.
    Smart,
    /// Face-aware focal point (`pos=face`), resolved by the driver or the in-tree heuristic.
    Face,
}

impl Position {
    /// Creates a focal position from normalized `0.0..=1.0` coordinates.
    #[must_use]
    pub fn focal(x: f32, y: f32) -> Self {
        Self::Focal {
            x: (x.clamp(0.0, 1.0) * 100.0).round() as u8,
            y: (y.clamp(0.0, 1.0) * 100.0).round() as u8,
        }
    }

    /// Returns normalized `(fx, fy)` ratios in `0.0..=1.0`.
    #[must_use]
    pub fn ratios(self) -> (f64, f64) {
        match self {
            Self::Center | Self::Smart | Self::Face => (0.5, 0.5),
            Self::Top => (0.5, 0.0),
            Self::Bottom => (0.5, 1.0),
            Self::Left => (0.0, 0.5),
            Self::Right => (1.0, 0.5),
            Self::TopLeft => (0.0, 0.0),
            Self::TopRight => (1.0, 0.0),
            Self::BottomLeft => (0.0, 1.0),
            Self::BottomRight => (1.0, 1.0),
            Self::Focal { x, y } => (f64::from(x.min(100)) / 100.0, f64::from(y.min(100)) / 100.0),
        }
    }
}

impl FromStr for Position {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let trimmed = s.trim();
        match trimmed.to_ascii_lowercase().as_str() {
            "center" => Ok(Self::Center),
            "top" => Ok(Self::Top),
            "bottom" => Ok(Self::Bottom),
            "left" => Ok(Self::Left),
            "right" => Ok(Self::Right),
            "top-left" => Ok(Self::TopLeft),
            "top-right" => Ok(Self::TopRight),
            "bottom-left" => Ok(Self::BottomLeft),
            "bottom-right" => Ok(Self::BottomRight),
            "smart" => Ok(Self::Smart),
            "face" => Ok(Self::Face),
            _ => {
                let Some((xs, ys)) = trimmed.split_once(',') else {
                    return Err(Error::InvalidParameter(format!(
                        "invalid position `{s}`: expected center/top/bottom/left/right/top-left/top-right/bottom-left/bottom-right/smart or `fx,fy`"
                    )));
                };
                let fx: f32 = xs.trim().parse().map_err(|_| {
                    Error::InvalidParameter(format!("invalid focal x `{xs}` in `{s}`"))
                })?;
                let fy: f32 = ys.trim().parse().map_err(|_| {
                    Error::InvalidParameter(format!("invalid focal y `{ys}` in `{s}`"))
                })?;
                if !(0.0..=1.0).contains(&fx) || !(0.0..=1.0).contains(&fy) {
                    return Err(Error::InvalidParameter(format!(
                        "focal coordinates in `{s}` must be between 0.0 and 1.0"
                    )));
                }
                Ok(Self::focal(fx, fy))
            }
        }
    }
}

impl fmt::Display for Position {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Center => f.write_str("center"),
            Self::Top => f.write_str("top"),
            Self::Bottom => f.write_str("bottom"),
            Self::Left => f.write_str("left"),
            Self::Right => f.write_str("right"),
            Self::TopLeft => f.write_str("top-left"),
            Self::TopRight => f.write_str("top-right"),
            Self::BottomLeft => f.write_str("bottom-left"),
            Self::BottomRight => f.write_str("bottom-right"),
            Self::Smart => f.write_str("smart"),
            Self::Face => f.write_str("face"),
            Self::Focal { x, y } => {
                write!(
                    f,
                    "{:.2},{:.2}",
                    f64::from(x.min(100)) / 100.0,
                    f64::from(y.min(100)) / 100.0
                )
            }
        }
    }
}

/// Flip direction(s).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Flip {
    /// Mirror left-to-right (`h`).
    Horizontal,
    /// Mirror top-to-bottom (`v`).
    Vertical,
    /// Mirror both horizontally and vertically (`hv`).
    Both,
}

impl Flip {
    /// Canonical query string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Horizontal => "h",
            Self::Vertical => "v",
            Self::Both => "hv",
        }
    }
}

impl FromStr for Flip {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "h" | "horizontal" => Ok(Self::Horizontal),
            "v" | "vertical" => Ok(Self::Vertical),
            "hv" | "vh" | "both" => Ok(Self::Both),
            other => Err(Error::InvalidParameter(format!(
                "flip must be h, v, or hv, not `{other}`"
            ))),
        }
    }
}

impl fmt::Display for Flip {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Explicit pixel crop rectangle (`crop=w,h,x,y`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CropRect {
    /// Crop width in pixels (`> 0`).
    pub width: u32,
    /// Crop height in pixels (`> 0`).
    pub height: u32,
    /// Left offset in pixels.
    pub x: u32,
    /// Top offset in pixels.
    pub y: u32,
}

impl FromStr for CropRect {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let parts: Vec<&str> = s.split(',').collect();
        if parts.len() != 4 {
            return Err(Error::InvalidParameter(format!(
                "crop must be `w,h,x,y`, not `{s}`"
            )));
        }
        let parse_u32 = |v: &str| {
            v.trim().parse::<u32>().map_err(|_| {
                Error::InvalidParameter(format!("invalid crop integer `{v}` in `{s}`"))
            })
        };
        let width = parse_u32(parts[0])?;
        let height = parse_u32(parts[1])?;
        let x = parse_u32(parts[2])?;
        let y = parse_u32(parts[3])?;
        if width == 0 || height == 0 {
            return Err(Error::InvalidParameter(
                "crop width and height must be greater than 0".to_owned(),
            ));
        }
        Ok(Self {
            width,
            height,
            x,
            y,
        })
    }
}

impl fmt::Display for CropRect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{},{},{},{}", self.width, self.height, self.x, self.y)
    }
}

/// A fluent, chainable raster image with Laravel PHP 13 parity, SIMD resizing, and rich filters.
#[derive(Clone)]
pub struct Image {
    rgba: RgbaImage,
    format: Format,
    quality: u8,
    /// Whether `quality`/`optimize` was called; PNG output stays lossless until then.
    quality_set: bool,
    driver: Arc<dyn ImageDriver>,
    /// ICC colour profile carried from the source, preserved through transforms by default.
    icc_profile: Option<Vec<u8>>,
}

impl fmt::Debug for Image {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Image")
            .field("width", &self.rgba.width())
            .field("height", &self.rgba.height())
            .field("format", &self.format)
            .field("quality", &self.quality)
            .field("quality_set", &self.quality_set)
            .field("driver", &self.driver)
            .field(
                "icc_profile_bytes",
                &self.icc_profile.as_ref().map_or(0, Vec::len),
            )
            .finish()
    }
}

impl Image {
    /// Creates a blank transparent RGBA image of `width` x `height` (defaults to PNG encoding).
    #[must_use]
    pub fn create(width: u32, height: u32) -> Self {
        Self::create_with_color(width, height, Color::TRANSPARENT)
    }

    /// Creates a solid-color RGBA image of `width` x `height`.
    #[must_use]
    pub fn create_with_color(width: u32, height: u32, color: Color) -> Self {
        let w = width.max(1);
        let h = height.max(1);
        Self {
            rgba: RgbaImage::from_pixel(w, h, color.to_rgba()),
            format: Format::Png,
            quality: DEFAULT_QUALITY,
            quality_set: false,
            driver: Arc::new(PureRustDriver),
            icc_profile: None,
        }
    }

    /// Creates an [`Image`] directly from an existing `image::RgbaImage`.
    #[must_use]
    pub fn from_rgba(rgba: RgbaImage, format: Format) -> Self {
        Self {
            rgba,
            format,
            quality: DEFAULT_QUALITY,
            quality_set: false,
            driver: Arc::new(PureRustDriver),
            icc_profile: None,
        }
    }

    /// Decodes an image from raw bytes using the application's configured pixel limit.
    ///
    /// # Errors
    ///
    /// Returns [`Error::TooLarge`], [`Error::UnsupportedFormat`], or [`Error::Decode`].
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Error> {
        Self::from_bytes_with_limit(bytes, max_pixels())
    }

    /// Alias for [`Image::from_bytes`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::TooLarge`], [`Error::UnsupportedFormat`], or [`Error::Decode`].
    pub fn read(bytes: &[u8]) -> Result<Self, Error> {
        Self::from_bytes(bytes)
    }

    /// Decodes an image from raw bytes enforcing an explicit `max_pixels` limit.
    ///
    /// # Errors
    ///
    /// Returns [`Error::TooLarge`], [`Error::UnsupportedFormat`], or [`Error::Decode`].
    pub fn from_bytes_with_limit(bytes: &[u8], limit: u64) -> Result<Self, Error> {
        Self::from_bytes_with_driver(bytes, limit, Arc::new(PureRustDriver))
    }

    /// Decodes an image from raw bytes, hinting the size its pixels will be resized to.
    ///
    /// When the target is known in advance, drivers can shrink-on-load: a 6 MP JPEG can be
    /// decoded directly at 1/2, 1/4, or 1/8 resolution, skipping most of the decode cost. The
    /// hint is advisory only; output geometry is still controlled by the fluent operations.
    ///
    /// # Errors
    ///
    /// Returns [`Error::TooLarge`], [`Error::UnsupportedFormat`], or [`Error::Decode`].
    pub fn from_bytes_with_limit_and_hint(
        bytes: &[u8],
        limit: u64,
        target: Option<(u32, u32)>,
    ) -> Result<Self, Error> {
        Self::from_bytes_with_limit_and_hint_and_driver(
            bytes,
            limit,
            target,
            Arc::new(PureRustDriver),
        )
    }

    /// Decodes an image from raw bytes using `driver`, hinting the size its pixels will be resized
    /// to.
    ///
    /// This is [`Image::from_bytes_with_limit_and_hint`] with an explicit driver, used by the
    /// signed route (`IMAGE_DRIVER`) and the fluent storage/URL helpers so the selected driver
    /// (pure or libvips) reaches the whole pipeline.
    ///
    /// # Errors
    ///
    /// Returns [`Error::TooLarge`], [`Error::UnsupportedFormat`], or [`Error::Decode`].
    pub fn from_bytes_with_limit_and_hint_and_driver(
        bytes: &[u8],
        limit: u64,
        target: Option<(u32, u32)>,
        driver: Arc<dyn ImageDriver>,
    ) -> Result<Self, Error> {
        let decoded = driver.decode_with_hint(bytes, limit, target)?;
        Ok(Self {
            rgba: decoded.rgba,
            format: decoded.format,
            quality: DEFAULT_QUALITY,
            quality_set: false,
            driver,
            icc_profile: decoded.icc_profile,
        })
    }

    /// Decodes an image from raw bytes using a custom [`ImageDriver`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::TooLarge`], [`Error::UnsupportedFormat`], or [`Error::Decode`].
    pub fn from_bytes_with_driver(
        bytes: &[u8],
        limit: u64,
        driver: Arc<dyn ImageDriver>,
    ) -> Result<Self, Error> {
        let decoded = driver.decode(bytes, limit)?;
        Ok(Self {
            rgba: decoded.rgba,
            format: decoded.format,
            quality: DEFAULT_QUALITY,
            quality_set: false,
            driver,
            icc_profile: decoded.icc_profile,
        })
    }

    /// Decodes an image from a Base64 string or `data:image/...;base64,...` URI.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Decode`] if the Base64 or image payload is invalid.
    pub fn from_base64(encoded: &str) -> Result<Self, Error> {
        let trimmed = encoded.trim();
        let payload = if let Some((_, b64)) = trimmed.split_once(";base64,") {
            b64.trim()
        } else {
            trimmed
        };
        let bytes = BASE64_STANDARD
            .decode(payload)
            .map_err(|e| Error::Decode(format!("invalid base64: {e}")))?;
        Self::from_bytes(&bytes)
    }

    /// Reads and decodes an image from a local filesystem path.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] or decode errors.
    pub fn from_path(path: impl AsRef<Path>) -> Result<Self, Error> {
        let bytes = std::fs::read(path.as_ref()).map_err(|e| Error::Io(e.to_string()))?;
        Self::from_bytes(&bytes)
    }

    /// Reads and decodes an image from a Laravel storage disk (defaults to the app's default disk).
    ///
    /// # Errors
    ///
    /// Returns storage or decode errors.
    pub async fn from_storage(path: &str, disk: Option<&str>) -> laravel::Result<Self> {
        let disk_handle = crate::route::resolve_disk(disk)?;
        let bytes = disk_handle
            .get_with_limit(path, crate::route::MAX_SOURCE_BYTES)
            .await?;
        Ok(Self::from_bytes_with_driver(
            &bytes,
            max_pixels(),
            crate::configured_driver()?,
        )?)
    }

    /// Decodes an image from a Laravel HTTP upload (Laravel PHP `Image::fromUpload` parity).
    ///
    /// The upload is read fully into memory, capped at the same 64 MiB source limit the signed
    /// route uses.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] when the upload cannot be read, [`Error::FileTooLarge`] when it
    /// exceeds the source limit, or decode errors from [`Image::from_bytes`].
    pub async fn from_upload(upload: &laravel::http::UploadedFile) -> Result<Self, Error> {
        let too_large = Error::FileTooLarge {
            max_size: crate::route::MAX_SOURCE_BYTES,
        };
        // Reject on the recorded size before reading the temp file into memory.
        if upload.size() > crate::route::MAX_SOURCE_BYTES {
            return Err(too_large);
        }
        let bytes = upload.bytes().await.map_err(|e| Error::Io(e.to_string()))?;
        if bytes.len() as u64 > crate::route::MAX_SOURCE_BYTES {
            return Err(too_large);
        }
        Self::from_bytes_with_driver(&bytes, max_pixels(), crate::configured_driver()?)
    }

    /// Fetches and decodes an image from a remote URL with the default SSRF policy.
    ///
    /// This is the fluent API (Laravel PHP `Image::fromUrl` parity); the signed HTTP route never
    /// fetches remote sources in v1. Defaults are HTTPS-only, no host allowlist, 32 MiB cap, a 10s
    /// timeout, and at most 3 redirects.
    ///
    /// # Errors
    ///
    /// Returns [`Error::RemoteSource`] when the URL is invalid, blocked by the SSRF policy (for
    /// example loopback, private, link-local, or cloud-metadata addresses), or the fetch fails,
    /// and decode errors from [`Image::from_bytes`].
    pub async fn from_url(url: &str) -> Result<Self, Error> {
        Self::from_url_with(url, &RemoteSource::default()).await
    }

    /// Fetches and decodes an image from a remote URL with a custom [`RemoteSource`] policy.
    ///
    /// # Errors
    ///
    /// Same as [`Image::from_url`].
    pub async fn from_url_with(url: &str, options: &RemoteSource) -> Result<Self, Error> {
        let bytes = crate::remote::fetch(url, options).await?;
        Self::from_bytes_with_driver(&bytes, max_pixels(), crate::configured_driver()?)
    }

    /// Replaces the encoding driver used by this image (similar to Laravel's `->using('vips')`).
    #[must_use]
    pub fn with_driver(mut self, driver: Arc<dyn ImageDriver>) -> Self {
        self.driver = driver;
        self
    }

    /// Width in pixels.
    #[must_use]
    pub fn width(&self) -> u32 {
        self.rgba.width()
    }

    /// Height in pixels.
    #[must_use]
    pub fn height(&self) -> u32 {
        self.rgba.height()
    }

    /// `(width, height)` in pixels.
    #[must_use]
    pub fn dimensions(&self) -> (u32, u32) {
        self.rgba.dimensions()
    }

    /// Current output format (initialized from the decoded source format).
    #[must_use]
    pub const fn format(&self) -> Format {
        self.format
    }

    /// Current output MIME type (e.g., `image/webp`).
    #[must_use]
    pub const fn mime_type(&self) -> &'static str {
        self.format.mime_type()
    }

    /// Current output file extension without leading dot (e.g., `webp`).
    #[must_use]
    pub const fn extension(&self) -> &'static str {
        self.format.extension()
    }

    /// Returns the image's dominant (average) color.
    #[must_use]
    pub fn dominant_color(&self) -> Color {
        dominant_color(&self.rgba)
    }

    /// Borrows the underlying RGBA pixel buffer.
    #[must_use]
    pub const fn rgba(&self) -> &RgbaImage {
        &self.rgba
    }

    /// Returns the source ICC colour profile, if one was present.
    #[must_use]
    pub fn icc_profile(&self) -> Option<&[u8]> {
        self.icc_profile.as_deref()
    }

    /// Replaces the ICC colour profile carried by this image.
    #[must_use]
    pub fn with_icc_profile(mut self, icc: Option<Vec<u8>>) -> Self {
        self.icc_profile = icc;
        self
    }

    /// Mutably borrows the underlying RGBA pixel buffer (crate-internal for fused passes).
    pub(crate) const fn rgba_mut(&mut self) -> &mut RgbaImage {
        &mut self.rgba
    }

    // -------------------------------------------------------------------------
    // Geometry operations (SIMD Lanczos3 via fast_image_resize)
    // -------------------------------------------------------------------------

    /// Resizes the image to exact dimensions (may change aspect ratio).
    #[must_use]
    pub fn resize(mut self, width: u32, height: u32) -> Self {
        let w = width.max(1);
        let h = height.max(1);
        if (w, h) != self.dimensions() {
            self.rgba = resize_rgba(&self.rgba, w, h);
        }
        self
    }

    /// Proportionally scales the image to fit inside `width` and/or `height` (may upscale).
    #[must_use]
    pub fn scale(self, width: Option<u32>, height: Option<u32>) -> Self {
        let (target_w, target_h) = scaled_size(self.width(), self.height(), width, height, true);
        self.resize(target_w, target_h)
    }

    /// Proportionally scales the image down to fit inside `width` and/or `height` (never upscales).
    #[must_use]
    pub fn scale_down(self, width: Option<u32>, height: Option<u32>) -> Self {
        let (target_w, target_h) = scaled_size(self.width(), self.height(), width, height, false);
        self.resize(target_w, target_h)
    }

    /// Resizes and crops to fill `width` x `height` completely, centered.
    #[must_use]
    pub fn cover(self, width: u32, height: u32) -> Self {
        self.cover_at(width, height, Position::Center)
    }

    /// Resizes and crops to fill `width` x `height` completely, anchored at `position` or focal point.
    #[must_use]
    pub fn cover_at(mut self, width: u32, height: u32, position: Position) -> Self {
        let dst_w = width.max(1);
        let dst_h = height.max(1);
        let (src_w, src_h) = self.dimensions();

        let scale_x = f64::from(dst_w) / f64::from(src_w);
        let scale_y = f64::from(dst_h) / f64::from(src_h);
        let scale = scale_x.max(scale_y);

        let scaled_w = ((f64::from(src_w) * scale).round() as u32).max(dst_w);
        let scaled_h = ((f64::from(src_h) * scale).round() as u32).max(dst_h);

        let resized = if (scaled_w, scaled_h) == (src_w, src_h) {
            self.rgba
        } else {
            resize_rgba(&self.rgba, scaled_w, scaled_h)
        };

        // `pos=smart` uses the driver's native smart-crop when it has one (libvips attention);
        // otherwise it falls back to the shared in-tree saliency focal point below.
        if position == Position::Smart
            && let Some(cropped) = self.driver.smart_crop(&resized, dst_w, dst_h)
        {
            self.rgba = cropped;
            return self;
        }

        let (fx, fy) = if position == Position::Smart {
            smart_focal(&resized)
        } else if position == Position::Face {
            self.driver
                .face_focal(&resized)
                .or_else(|| face_focal(&resized))
                .unwrap_or_else(|| smart_focal(&resized))
        } else {
            position.ratios()
        };
        let x = ((f64::from(scaled_w - dst_w) * fx).round() as u32).min(scaled_w - dst_w);
        let y = ((f64::from(scaled_h - dst_h) * fy).round() as u32).min(scaled_h - dst_h);

        self.rgba = crop_rgba(&resized, dst_w, dst_h, x, y);
        self
    }

    /// Resizes proportionally to fit within `width` x `height`, padding empty space with `background`.
    #[must_use]
    pub fn contain(self, width: u32, height: u32, background: Background) -> Self {
        self.contain_at(width, height, Position::Center, background)
    }

    /// Like [`Image::contain`], placing the fitted image according to `position`.
    #[must_use]
    pub fn contain_at(
        mut self,
        width: u32,
        height: u32,
        position: Position,
        background: Background,
    ) -> Self {
        let dst_w = width.max(1);
        let dst_h = height.max(1);
        let bg = background.resolve(&self.rgba);
        let (fit_w, fit_h) =
            scaled_size(self.width(), self.height(), Some(dst_w), Some(dst_h), true);
        let resized = if (fit_w, fit_h) == self.dimensions() {
            self.rgba
        } else {
            resize_rgba(&self.rgba, fit_w, fit_h)
        };

        let mut canvas = RgbaImage::from_pixel(dst_w, dst_h, bg.to_rgba());
        let (fx, fy) = position.ratios();
        let ox = ((f64::from(dst_w - fit_w) * fx).round() as u32).min(dst_w - fit_w);
        let oy = ((f64::from(dst_h - fit_h) * fy).round() as u32).min(dst_h - fit_h);

        blit_alpha(&mut canvas, &resized, i64::from(ox), i64::from(oy), 100);
        self.rgba = canvas;
        self
    }

    /// Crops a rectangle of `width` x `height` starting at `(x, y)` (clamped to image bounds).
    #[must_use]
    pub fn crop(mut self, width: u32, height: u32, x: u32, y: u32) -> Self {
        let (src_w, src_h) = self.dimensions();
        let cx = x.min(src_w.saturating_sub(1));
        let cy = y.min(src_h.saturating_sub(1));
        let cw = width.max(1).min(src_w - cx);
        let ch = height.max(1).min(src_h - cy);
        self.rgba = crop_rgba(&self.rgba, cw, ch, cx, cy);
        self
    }

    /// Trims a uniform border (solid colour or transparency) around the edges.
    ///
    /// `tolerance` (`1..=100`) scales the per-channel difference allowed between a
    /// border pixel and the sampled edge colour. A fully uniform image is left
    /// unchanged so a 1×1 transparent icon never collapses to nothing.
    #[must_use]
    pub fn trim(mut self, tolerance: u8) -> Self {
        // Drivers with a native trim (libvips `find_trim`) handle it themselves; the pure driver
        // keeps the shared in-tree edge scanner.
        let trimmed = self
            .driver
            .trim(&self.rgba, tolerance)
            .unwrap_or_else(|| trim_rgba(&self.rgba, tolerance));
        self.rgba = trimmed;
        self
    }

    // -------------------------------------------------------------------------
    // Orientation, rotation, flipping, adjustments & filters
    // -------------------------------------------------------------------------

    /// Ensures EXIF orientation has been applied (already applied automatically on decode).
    #[must_use]
    pub const fn orient(self) -> Self {
        self
    }

    /// Rotates clockwise by `degrees`, filling newly exposed corners with `background`.
    #[must_use]
    pub fn rotate(mut self, degrees: i16, background: Background) -> Self {
        let deg = degrees.rem_euclid(360);
        match deg {
            0 => self,
            90 => {
                self.rgba = image::imageops::rotate90(&self.rgba);
                self
            }
            180 => {
                self.rgba = image::imageops::rotate180(&self.rgba);
                self
            }
            270 => {
                self.rgba = image::imageops::rotate270(&self.rgba);
                self
            }
            _ => {
                let bg = background.resolve(&self.rgba);
                self.rgba = rotate_arbitrary(&self.rgba, f64::from(deg), bg);
                self
            }
        }
    }

    /// Mirrors the image horizontally.
    #[must_use]
    pub fn flip_horizontal(mut self) -> Self {
        image::imageops::flip_horizontal_in_place(&mut self.rgba);
        self
    }

    /// Mirrors the image vertically.
    #[must_use]
    pub fn flip_vertical(mut self) -> Self {
        image::imageops::flip_vertical_in_place(&mut self.rgba);
        self
    }

    /// Mirrors according to [`Flip`].
    #[must_use]
    pub fn flip(self, direction: Flip) -> Self {
        match direction {
            Flip::Horizontal => self.flip_horizontal(),
            Flip::Vertical => self.flip_vertical(),
            Flip::Both => self.flip_horizontal().flip_vertical(),
        }
    }

    /// Expands the canvas around the image with a solid `color` fill (`pad` / `border`).
    #[must_use]
    pub fn pad(mut self, top: u32, right: u32, bottom: u32, left: u32, color: Color) -> Self {
        if top == 0 && right == 0 && bottom == 0 && left == 0 {
            return self;
        }
        let (w, h) = self.rgba.dimensions();
        let Some(new_w) = w.checked_add(left).and_then(|v| v.checked_add(right)) else {
            return self;
        };
        let Some(new_h) = h.checked_add(top).and_then(|v| v.checked_add(bottom)) else {
            return self;
        };
        let mut canvas = RgbaImage::from_pixel(new_w, new_h, color.to_rgba());
        let src = self.rgba.as_raw();
        let dst = canvas.as_mut();
        let row_bytes = (w as usize) * 4;
        for y in 0..h {
            let src_off = (y as usize) * row_bytes;
            let dst_off = (((y + top) as usize) * (new_w as usize) + (left as usize)) * 4;
            dst[dst_off..dst_off + row_bytes].copy_from_slice(&src[src_off..src_off + row_bytes]);
        }
        self.rgba = canvas;
        self
    }

    /// Rounds the output corners to `radius` pixels using an antialiased alpha mask (`radius`).
    #[must_use]
    pub fn round_corners(mut self, radius: u32) -> Self {
        let (w, h) = self.rgba.dimensions();
        if radius == 0 || w < 2 || h < 2 {
            return self;
        }
        let limit = w.min(h) / 2;
        let r = radius.min(limit);
        let rf = r as f32;
        let raw = self.rgba.as_mut();
        for y in 0..h {
            let dy = if y < r {
                rf - (y as f32 + 0.5)
            } else if y >= h - r {
                (y as f32 + 0.5) - (h - r) as f32
            } else {
                0.0
            };
            for x in 0..w {
                let dx = if x < r {
                    rf - (x as f32 + 0.5)
                } else if x >= w - r {
                    (x as f32 + 0.5) - (w - r) as f32
                } else {
                    0.0
                };
                if dx <= 0.0 || dy <= 0.0 {
                    continue;
                }
                let dist = dx.hypot(dy);
                if dist >= rf + 0.5 {
                    let off = ((y as usize) * (w as usize) + (x as usize)) * 4;
                    raw[off + 3] = 0;
                } else if dist > rf - 0.5 {
                    let coverage = (rf - dist + 0.5).clamp(0.0, 1.0);
                    let off = ((y as usize) * (w as usize) + (x as usize)) * 4;
                    let alpha = f32::from(raw[off + 3]) * coverage;
                    raw[off + 3] = alpha.round() as u8;
                }
            }
        }
        self
    }

    /// Sharpens the image (`0..=100`).
    #[must_use]
    pub fn sharpen(mut self, amount: u8) -> Self {
        filters::sharpen(&mut self.rgba, amount);
        self
    }

    /// Adjusts contrast (`-100..=100`).
    #[must_use]
    pub fn contrast(mut self, amount: i8) -> Self {
        filters::contrast(&mut self.rgba, amount);
        self
    }

    /// Adjusts brightness (`-100..=100`).
    #[must_use]
    pub fn brightness(mut self, amount: i8) -> Self {
        filters::brightness(&mut self.rgba, amount);
        self
    }

    /// Applies gamma correction (`0.1..=10.0`).
    #[must_use]
    pub fn gamma(mut self, value: f32) -> Self {
        filters::gamma(&mut self.rgba, value);
        self
    }

    /// Adjusts saturation (`-100..=100`).
    #[must_use]
    pub fn saturation(mut self, amount: i8) -> Self {
        filters::saturation(&mut self.rgba, amount);
        self
    }

    /// Applies Gaussian blur (`0..=100`).
    #[must_use]
    pub fn blur(mut self, amount: u8) -> Self {
        filters::blur(&mut self.rgba, amount);
        self
    }

    /// Converts to grayscale.
    #[must_use]
    pub fn grayscale(mut self) -> Self {
        filters::grayscale(&mut self.rgba);
        self
    }

    /// Alias for [`Image::grayscale`].
    #[must_use]
    pub fn greyscale(self) -> Self {
        self.grayscale()
    }

    /// Applies sepia tone.
    #[must_use]
    pub fn sepia(mut self) -> Self {
        filters::sepia(&mut self.rgba);
        self
    }

    /// Inverts RGB colors.
    #[must_use]
    pub fn invert(mut self) -> Self {
        filters::invert(&mut self.rgba);
        self
    }

    /// Pixelates the image with block size `1..=100`.
    #[must_use]
    pub fn pixelate(mut self, size: u8) -> Self {
        filters::pixelate(&mut self.rgba, size);
        self
    }

    /// Shifts RGB channels by `-100..=100` each.
    #[must_use]
    pub fn colorize(mut self, red: i8, green: i8, blue: i8) -> Self {
        filters::colorize(&mut self.rgba, red, green, blue);
        self
    }

    /// Applies a named [`Filter`] preset (`Warm`, `Cool`, `Vivid`, `Vintage`, `Noir`, etc.).
    #[must_use]
    pub fn filter(mut self, filter: Filter) -> Self {
        filters::apply_filter(&mut self.rgba, filter);
        self
    }

    /// Overlays another image (e.g., watermark/logo) at `position` with `(x_offset, y_offset)` and
    /// `opacity` (`0..=100`).
    #[must_use]
    pub fn place(
        mut self,
        overlay: &Self,
        position: Position,
        x_offset: i32,
        y_offset: i32,
        opacity: u8,
    ) -> Self {
        let (bw, bh) = self.dimensions();
        let (ow, oh) = overlay.dimensions();
        let (fx, fy) = position.ratios();
        let base_x = ((f64::from(bw) - f64::from(ow)) * fx).round() as i64;
        let base_y = ((f64::from(bh) - f64::from(oh)) * fy).round() as i64;
        let (dx, dy) = match position {
            Position::Right | Position::TopRight | Position::BottomRight => {
                (-i64::from(x_offset), i64::from(y_offset))
            }
            _ => (i64::from(x_offset), i64::from(y_offset)),
        };
        let dy = match position {
            Position::Bottom | Position::BottomLeft | Position::BottomRight => -i64::from(y_offset),
            _ => dy,
        };
        blit_alpha(
            &mut self.rgba,
            &overlay.rgba,
            base_x + dx,
            base_y + dy,
            opacity.min(100),
        );
        self
    }

    /// Conditionally applies `f` when `condition` is true (Laravel `Conditionable::when`).
    #[must_use]
    pub fn when<F>(self, condition: bool, f: F) -> Self
    where
        F: FnOnce(Self) -> Self,
    {
        if condition { f(self) } else { self }
    }

    /// Conditionally applies `f` when `condition` is false (Laravel `Conditionable::unless`).
    #[must_use]
    pub fn unless<F>(self, condition: bool, f: F) -> Self
    where
        F: FnOnce(Self) -> Self,
    {
        if condition { self } else { f(self) }
    }

    /// Runs a custom [`Transformation`] on the pixel buffer.
    ///
    /// # Errors
    ///
    /// Propagates any [`Error`] returned by the transformation.
    pub fn transform(mut self, transformation: &dyn Transformation) -> Result<Self, Error> {
        transformation.apply(&mut self.rgba)?;
        Ok(self)
    }

    // -------------------------------------------------------------------------
    // Encoding & outputs (Laravel PHP 13 parity)
    // -------------------------------------------------------------------------

    /// Sets the target output format to WebP.
    #[must_use]
    pub const fn to_webp(mut self) -> Self {
        self.format = Format::Webp;
        self
    }

    /// Sets the target output format to JPEG.
    #[must_use]
    pub const fn to_jpg(mut self) -> Self {
        self.format = Format::Jpeg;
        self
    }

    /// Alias for [`Image::to_jpg`].
    #[must_use]
    pub const fn to_jpeg(self) -> Self {
        self.to_jpg()
    }

    /// Sets the target output format to PNG.
    #[must_use]
    pub const fn to_png(mut self) -> Self {
        self.format = Format::Png;
        self
    }

    /// Sets the target output format to GIF.
    #[must_use]
    pub const fn to_gif(mut self) -> Self {
        self.format = Format::Gif;
        self
    }

    /// Sets the target output format to AVIF.
    #[must_use]
    pub const fn to_avif(mut self) -> Self {
        self.format = Format::Avif;
        self
    }

    /// Sets the target output format to BMP.
    #[must_use]
    pub const fn to_bmp(mut self) -> Self {
        self.format = Format::Bmp;
        self
    }

    /// Sets the target output format to TIFF.
    #[must_use]
    pub const fn to_tiff(mut self) -> Self {
        self.format = Format::Tiff;
        self
    }

    /// Sets the target output quality (`1..=100`, clamped).
    #[must_use]
    pub fn quality(mut self, quality: u8) -> Self {
        self.quality = quality.clamp(1, 100);
        self.quality_set = true;
        self
    }

    /// Quality used by `to_bytes`/`save`/`store*` for `format`. PNG stays lossless
    /// (quality 100) unless [`Image::quality`] or [`Image::optimize`] was called, so the
    /// default quality never turns an existing PNG pipeline into a lossy palette PNG.
    const fn quality_for(&self, format: Format) -> u8 {
        if matches!(format, Format::Png) && !self.quality_set {
            100
        } else {
            self.quality
        }
    }

    /// Shortcut to select output `format` and `quality` (Laravel `optimize`).
    #[must_use]
    pub fn optimize(mut self, format: Format, quality: u8) -> Self {
        self.format = format;
        self.quality = quality.clamp(1, 100);
        self.quality_set = true;
        self
    }

    /// Encodes the image using an explicit `format` and `quality`, preserving the ICC profile.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Encode`] if encoding fails.
    pub fn encode(&self, format: Format, quality: u8) -> Result<Vec<u8>, Error> {
        self.encode_with_icc(format, quality, true)
    }

    /// Encodes the image with a fixed format, quality and progressive flag.
    ///
    /// # Errors
    ///
    /// Returns [`Error::UnsupportedFormat`] or [`Error::Encode`].
    pub fn encode_with_icc_progressive(
        &self,
        format: Format,
        quality: u8,
        keep_icc: bool,
        progressive: bool,
    ) -> Result<Vec<u8>, Error> {
        self.encode_with_options(format, quality, keep_icc, progressive)
    }

    /// Encodes the image using an explicit `format` and `quality`.
    ///
    /// When `keep_icc` is false the source ICC profile is dropped (the `icc=strip` /
    /// `IMAGE_STRIP_ICC` behaviour). EXIF/GPS metadata is never written, because encoding always
    /// starts from the decoded pixel buffer.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Encode`] if encoding fails.
    pub fn encode_with_icc(
        &self,
        format: Format,
        quality: u8,
        keep_icc: bool,
    ) -> Result<Vec<u8>, Error> {
        let icc = if keep_icc {
            self.icc_profile.as_deref()
        } else {
            None
        };
        // Lossy PNG (q < 100) uses the in-tree perceptual palette quantizer for TinyPNG-class
        // savings, independent of the active driver. Images carrying a colour profile stay
        // lossless so the ICC chunk is never dropped.
        if format == Format::Png && quality < 100 && icc.is_none() {
            return crate::quantize::encode_indexed_png(
                &self.rgba,
                crate::quantize::palette_size(quality),
            );
        }
        self.driver
            .encode_with_icc(&self.rgba, format, quality, icc)
    }

    /// Encodes with optional progressive/interlaced output. Progressive is supported for JPEG
    /// and PNG by drivers that expose it (libvips); the pure driver returns an explicit error.
    ///
    /// # Errors
    ///
    /// Returns [`Error::UnsupportedFormat`] or [`Error::Encode`].
    pub fn encode_with_options(
        &self,
        format: Format,
        quality: u8,
        keep_icc: bool,
        progressive: bool,
    ) -> Result<Vec<u8>, Error> {
        if !progressive {
            return self.encode_with_icc(format, quality, keep_icc);
        }
        if !matches!(format, Format::Jpeg | Format::Png) {
            return Err(Error::UnsupportedFormat(
                "progressive applies to JPEG and PNG output only".to_owned(),
            ));
        }
        let icc = if keep_icc {
            self.icc_profile.as_deref()
        } else {
            None
        };
        if format == Format::Png && quality < 100 && icc.is_none() {
            return Err(Error::UnsupportedFormat(
                "interlaced PNG requires lossless output (q=100 or no q)".to_owned(),
            ));
        }
        self.driver
            .encode_progressive(&self.rgba, format, quality, icc)
    }

    /// Encodes at a perceptual auto-quality tier with optional progressive/interlaced output.
    ///
    /// # Errors
    ///
    /// Returns [`Error::UnsupportedFormat`] or [`Error::Encode`].
    pub fn encode_auto_with_options(
        &self,
        format: Format,
        auto: crate::quality::AutoQuality,
        keep_icc: bool,
        progressive: bool,
    ) -> Result<Vec<u8>, Error> {
        if !progressive || !crate::quality::supports_search(format) {
            let quality = if crate::quality::supports_search(format) {
                return self.encode_auto(format, auto, keep_icc);
            } else {
                match auto {
                    crate::quality::AutoQuality::Eco => 55,
                    crate::quality::AutoQuality::Standard => 78,
                    crate::quality::AutoQuality::Best => 92,
                }
            };
            return self.encode_with_options(format, quality, keep_icc, progressive);
        }
        let icc = if keep_icc {
            self.icc_profile.as_deref()
        } else {
            None
        };
        crate::quality::search(&self.rgba, auto.target(), |quality| {
            self.driver
                .encode_progressive(&self.rgba, format, quality, icc)
        })
    }

    /// Encodes the image at a perceptual auto-quality tier (`q=auto*`).
    ///
    /// For lossy formats (JPEG, WebP, AVIF) a bounded binary search picks the
    /// smallest quality meeting the tier's SSIMULACRA2 target. PNG is lossless
    /// by nature, so the tier selects a palette size before quantization instead.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Encode`] if encoding fails.
    pub fn encode_auto(
        &self,
        format: Format,
        auto: crate::quality::AutoQuality,
        keep_icc: bool,
    ) -> Result<Vec<u8>, Error> {
        if !crate::quality::supports_search(format) {
            let quality = match auto {
                crate::quality::AutoQuality::Eco => 55,
                crate::quality::AutoQuality::Standard => 78,
                crate::quality::AutoQuality::Best => 92,
            };
            return self.encode_with_icc(format, quality, keep_icc);
        }
        let icc = if keep_icc {
            self.icc_profile.as_deref()
        } else {
            None
        };
        crate::quality::search(&self.rgba, auto.target(), |quality| {
            self.driver
                .encode_with_icc(&self.rgba, format, quality, icc)
        })
    }

    /// Encodes the image using its currently selected format and quality.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Encode`] if encoding fails.
    pub fn to_bytes(&self) -> Result<Vec<u8>, Error> {
        self.encode(self.format, self.quality_for(self.format))
    }

    /// Encodes the image as a Base64 string.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Encode`] if encoding fails.
    pub fn to_base64(&self) -> Result<String, Error> {
        Ok(BASE64_STANDARD.encode(self.to_bytes()?))
    }

    /// Encodes the image as a `data:<mime>;base64,...` URI.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Encode`] if encoding fails.
    pub fn to_data_uri(&self) -> Result<String, Error> {
        Ok(format!(
            "data:{};base64,{}",
            self.format.mime_type(),
            self.to_base64()?
        ))
    }

    /// Encodes a compact (~25 byte) `ThumbHash` placeholder for this image.
    ///
    /// The image is first scaled to fit within 100×100 (`ThumbHash`'s useful
    /// resolution) before the DCT-based hash is computed.
    #[must_use]
    pub fn thumbhash(&self) -> Vec<u8> {
        let (w, h) = scaled_size(self.width(), self.height(), Some(100), Some(100), false);
        let small = if (w, h) == self.dimensions() {
            self.rgba.clone()
        } else {
            resize_rgba(&self.rgba, w, h)
        };
        thumbhash::rgba_to_thumb_hash(
            small.width() as usize,
            small.height() as usize,
            small.as_raw(),
        )
    }

    /// Base64 encoding of [`Image::thumbhash`], suitable for inline embedding.
    #[must_use]
    pub fn thumbhash_base64(&self) -> String {
        BASE64_STANDARD.encode(self.thumbhash())
    }

    /// Decodes the `ThumbHash` back into a blurred `data:image/png;base64,...` URI
    /// usable directly in an `<img>` `src` placeholder.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Encode`] if the placeholder PNG cannot be produced.
    pub fn thumbhash_data_uri(&self) -> Result<String, Error> {
        let hash = self.thumbhash();
        let (w, h, rgba) = thumbhash::thumb_hash_to_rgba(&hash)
            .map_err(|()| Error::Encode("invalid ThumbHash".to_owned()))?;
        let (width, height) = (u32::try_from(w).unwrap_or(1), u32::try_from(h).unwrap_or(1));
        let image = RgbaImage::from_raw(width, height, rgba)
            .ok_or_else(|| Error::Encode("invalid ThumbHash pixel buffer".to_owned()))?;
        let placeholder = Self::from_rgba(image, Format::Png);
        let encoded = placeholder.encode(Format::Png, 100)?;
        Ok(format!(
            "data:image/png;base64,{}",
            BASE64_STANDARD.encode(encoded)
        ))
    }

    /// Encodes the image into an Axum/Laravel [`ImageResponse`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Encode`] if encoding fails.
    pub fn into_response(&self) -> Result<ImageResponse, Error> {
        Ok(ImageResponse::new(self.to_bytes()?, self.format))
    }

    /// Writes the encoded image to a local filesystem path (infers format from path extension when recognized).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Encode`] or [`Error::Io`].
    pub fn save(&self, path: impl AsRef<Path>) -> Result<(), Error> {
        let path_ref = path.as_ref();
        let format = path_ref
            .to_str()
            .and_then(Format::from_path)
            .unwrap_or(self.format);
        let bytes = self.encode(format, self.quality_for(format))?;
        std::fs::write(path_ref, bytes).map_err(|e| Error::Io(e.to_string()))
    }

    /// Stores the encoded image on a Laravel storage disk with a content-hashed filename, returning its path.
    ///
    /// # Errors
    ///
    /// Returns encoding or storage errors.
    pub async fn store(&self, directory: &str, disk: Option<&str>) -> laravel::Result<String> {
        let bytes = self.to_bytes()?;
        let hash = hex_prefix(&Sha256::digest(&bytes)[..16]);
        let name = format!("{hash}.{}", self.format.extension());
        let full_path = join_storage_path(directory, &name);
        let handle = crate::route::resolve_disk(disk)?;
        handle.put(&full_path, Bytes::from(bytes)).await?;
        Ok(full_path)
    }

    /// Stores the encoded image on a Laravel storage disk under an explicit filename, returning its path.
    ///
    /// # Errors
    ///
    /// Returns encoding or storage errors.
    pub async fn store_as(
        &self,
        directory: &str,
        name: &str,
        disk: Option<&str>,
    ) -> laravel::Result<String> {
        let format = Format::from_path(name).unwrap_or(self.format);
        let bytes = self.encode(format, self.quality_for(format))?;
        let full_path = join_storage_path(directory, name);
        let handle = crate::route::resolve_disk(disk)?;
        handle.put(&full_path, Bytes::from(bytes)).await?;
        Ok(full_path)
    }

    /// Stores the encoded image on a Laravel storage disk (defaults to `"public"` when `disk` is `None`).
    ///
    /// # Errors
    ///
    /// Returns encoding or storage errors.
    pub async fn store_publicly(
        &self,
        directory: &str,
        disk: Option<&str>,
    ) -> laravel::Result<String> {
        let bytes = self.to_bytes()?;
        let hash = hex_prefix(&Sha256::digest(&bytes)[..16]);
        let name = format!("{hash}.{}", self.format.extension());
        let full_path = join_storage_path(directory, &name);
        let handle = storage::disk(disk.unwrap_or("public"))?;
        handle.put(&full_path, Bytes::from(bytes)).await?;
        Ok(full_path)
    }

    /// Stores the encoded image under an explicit filename on a public disk (defaults to `"public"`).
    ///
    /// # Errors
    ///
    /// Returns encoding or storage errors.
    pub async fn store_publicly_as(
        &self,
        directory: &str,
        name: &str,
        disk: Option<&str>,
    ) -> laravel::Result<String> {
        let format = Format::from_path(name).unwrap_or(self.format);
        let bytes = self.encode(format, self.quality_for(format))?;
        let full_path = join_storage_path(directory, name);
        let handle = storage::disk(disk.unwrap_or("public"))?;
        handle.put(&full_path, Bytes::from(bytes)).await?;
        Ok(full_path)
    }
}

/// Computes target `(width, height)` preserving aspect ratio.
pub(crate) fn scaled_size(
    src_w: u32,
    src_h: u32,
    max_w: Option<u32>,
    max_h: Option<u32>,
    allow_upscale: bool,
) -> (u32, u32) {
    let ratio = match (max_w, max_h) {
        (Some(w), Some(h)) => {
            (f64::from(w) / f64::from(src_w)).min(f64::from(h) / f64::from(src_h))
        }
        (Some(w), None) => f64::from(w) / f64::from(src_w),
        (None, Some(h)) => f64::from(h) / f64::from(src_h),
        (None, None) => return (src_w, src_h),
    };
    let ratio = if allow_upscale { ratio } else { ratio.min(1.0) };
    let dst_w = ((f64::from(src_w) * ratio).round() as u32).max(1);
    let dst_h = ((f64::from(src_h) * ratio).round() as u32).max(1);
    (dst_w, dst_h)
}

pub(crate) fn resize_rgba(src: &RgbaImage, dst_w: u32, dst_h: u32) -> RgbaImage {
    let (src_w, src_h) = src.dimensions();
    let Ok(src_view) = FirImageRef::new(src_w, src_h, src.as_raw(), PixelType::U8x4) else {
        return src.clone();
    };
    let mut dst_view = FirImage::new(dst_w, dst_h, PixelType::U8x4);
    let mut resizer = Resizer::new();
    let opts = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3));
    if resizer.resize(&src_view, &mut dst_view, &opts).is_err() {
        return image::imageops::resize(src, dst_w, dst_h, image::imageops::FilterType::Lanczos3);
    }
    RgbaImage::from_raw(dst_w, dst_h, dst_view.into_vec()).unwrap_or_else(|| {
        image::imageops::resize(src, dst_w, dst_h, image::imageops::FilterType::Lanczos3)
    })
}

fn crop_rgba(src: &RgbaImage, width: u32, height: u32, x: u32, y: u32) -> RgbaImage {
    let mut out = RgbaImage::new(width, height);
    for dy in 0..height {
        for dx in 0..width {
            out.put_pixel(dx, dy, *src.get_pixel(x + dx, y + dy));
        }
    }
    out
}

fn blit_alpha(base: &mut RgbaImage, overlay: &RgbaImage, ox: i64, oy: i64, opacity: u8) {
    let (bw, bh) = base.dimensions();
    let (ow, oh) = overlay.dimensions();
    let op = f32::from(opacity) / 100.0;
    if op <= 0.0 {
        return;
    }

    for y in 0..oh {
        let dy = oy + i64::from(y);
        if dy < 0 || dy >= i64::from(bh) {
            continue;
        }
        for x in 0..ow {
            let dx = ox + i64::from(x);
            if dx < 0 || dx >= i64::from(bw) {
                continue;
            }
            let Rgba([sr, sg, sb, sa]) = *overlay.get_pixel(x, y);
            let alpha = (f32::from(sa) / 255.0) * op;
            if alpha <= 0.0 {
                continue;
            }
            let dst = base.get_pixel_mut(dx as u32, dy as u32);
            let Rgba([dr, dg, db, da]) = *dst;
            let dst_a = f32::from(da) / 255.0;
            let out_a = dst_a.mul_add(1.0 - alpha, alpha);
            if out_a <= 0.0 {
                *dst = Rgba([0, 0, 0, 0]);
                continue;
            }
            let blend = |s: u8, d: u8| -> u8 {
                ((f32::from(d) * dst_a).mul_add(1.0 - alpha, f32::from(s) * alpha) / out_a)
                    .round()
                    .clamp(0.0, 255.0) as u8
            };
            *dst = Rgba([
                blend(sr, dr),
                blend(sg, dg),
                blend(sb, db),
                (out_a * 255.0).round().clamp(0.0, 255.0) as u8,
            ]);
        }
    }
}

fn rotate_arbitrary(src: &RgbaImage, degrees: f64, bg: Color) -> RgbaImage {
    let (sw, sh) = src.dimensions();
    let rad = degrees.to_radians();
    let cos = rad.cos();
    let sin = rad.sin();

    let new_w = (f64::from(sh)
        .mul_add(sin.abs(), f64::from(sw) * cos.abs())
        .ceil() as u32)
        .max(1);
    let new_h = (f64::from(sh)
        .mul_add(cos.abs(), f64::from(sw) * sin.abs())
        .ceil() as u32)
        .max(1);

    let scx = (f64::from(sw) - 1.0) / 2.0;
    let scy = (f64::from(sh) - 1.0) / 2.0;
    let dcx = (f64::from(new_w) - 1.0) / 2.0;
    let dcy = (f64::from(new_h) - 1.0) / 2.0;

    let bg_px = bg.to_rgba();
    let mut out = RgbaImage::from_pixel(new_w, new_h, bg_px);

    for dy in 0..new_h {
        let ry = f64::from(dy) - dcy;
        for dx in 0..new_w {
            let rx = f64::from(dx) - dcx;
            // Inverse rotation (clockwise screen coords)
            let sx = ry.mul_add(sin, rx * cos) + scx;
            let sy = ry.mul_add(cos, -rx * sin) + scy;
            if sx >= 0.0 && sy >= 0.0 && sx <= f64::from(sw - 1) && sy <= f64::from(sh - 1) {
                out.put_pixel(dx, dy, sample_bilinear(src, sx, sy));
            }
        }
    }
    out
}

fn sample_bilinear(src: &RgbaImage, x: f64, y: f64) -> Rgba<u8> {
    let (w, h) = src.dimensions();
    let x0 = (x.floor() as u32).min(w - 1);
    let y0 = (y.floor() as u32).min(h - 1);
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let tx = x - f64::from(x0);
    let ty = y - f64::from(y0);

    let p00 = src.get_pixel(x0, y0).0;
    let p10 = src.get_pixel(x1, y0).0;
    let p01 = src.get_pixel(x0, y1).0;
    let p11 = src.get_pixel(x1, y1).0;

    let mut px = [0u8; 4];
    for c in 0..4 {
        let top = f64::from(p10[c]).mul_add(tx, f64::from(p00[c]) * (1.0 - tx));
        let bot = f64::from(p11[c]).mul_add(tx, f64::from(p01[c]) * (1.0 - tx));
        px[c] = bot.mul_add(ty, top * (1.0 - ty)).round().clamp(0.0, 255.0) as u8;
    }
    Rgba(px)
}

fn join_storage_path(dir: &str, name: &str) -> String {
    let dir = dir.trim_matches('/');
    let name = name.trim_start_matches('/');
    if dir.is_empty() {
        name.to_owned()
    } else {
        format!("{dir}/{name}")
    }
}

/// Maximum per-channel difference allowed while scanning a uniform border.
fn trim_threshold(tolerance: u8) -> u8 {
    let scaled = u16::from(tolerance.min(100)) * 255 / 100;
    u8::try_from(scaled).unwrap_or(100)
}

fn pixel_matches(px: Rgba<u8>, reference: Rgba<u8>, threshold: u8) -> bool {
    px.0.iter()
        .zip(reference.0.iter())
        .all(|(a, b)| a.abs_diff(*b) <= threshold)
}

fn row_matches(src: &RgbaImage, y: u32, reference: Rgba<u8>, threshold: u8) -> bool {
    (0..src.width()).all(|x| pixel_matches(*src.get_pixel(x, y), reference, threshold))
}

fn column_matches(
    src: &RgbaImage,
    x: u32,
    top: u32,
    bottom: u32,
    reference: Rgba<u8>,
    threshold: u8,
) -> bool {
    (top..=bottom).all(|y| pixel_matches(*src.get_pixel(x, y), reference, threshold))
}

/// Trims a uniform border around `src`; a fully uniform image is returned unchanged.
fn trim_rgba(src: &RgbaImage, tolerance: u8) -> RgbaImage {
    let (width, height) = src.dimensions();
    if width == 0 || height == 0 {
        return src.clone();
    }
    let reference = *src.get_pixel(0, 0);
    let threshold = trim_threshold(tolerance);

    let mut top = 0_u32;
    while top < height && row_matches(src, top, reference, threshold) {
        top += 1;
    }
    if top == height {
        return src.clone();
    }
    let mut bottom = height - 1;
    while bottom > top && row_matches(src, bottom, reference, threshold) {
        bottom -= 1;
    }
    let mut left = 0_u32;
    while left < width && column_matches(src, left, top, bottom, reference, threshold) {
        left += 1;
    }
    let mut right = width - 1;
    while right > left && column_matches(src, right, top, bottom, reference, threshold) {
        right -= 1;
    }
    crop_rgba(src, right - left + 1, bottom - top + 1, left, top)
}

/// Estimates a saliency focal point from edge energy and a mild centre bias.
#[allow(clippy::suboptimal_flops)]
fn face_focal(img: &RgbaImage) -> Option<(f64, f64)> {
    let (width, height) = img.dimensions();
    if width < 3 || height < 3 {
        return None;
    }
    let grid_w = width.min(48);
    let grid_h = height.min(48);
    let total = f64::from(grid_w) * f64::from(grid_h);
    let mut sum_x = 0.0_f64;
    let mut sum_y = 0.0_f64;
    let mut count = 0.0_f64;
    for gy in 0..grid_h {
        let sy = (gy * height / grid_h).min(height - 1);
        for gx in 0..grid_w {
            let sx = (gx * width / grid_w).min(width - 1);
            let [r, g, b, a] = img.get_pixel(sx, sy).0;
            if a < 128 {
                continue;
            }
            let (rf, gf, bf) = (f64::from(r), f64::from(g), f64::from(b));
            let cb = 128.0 - 0.168_736 * rf - 0.331_264 * gf + 0.5 * bf;
            let cr = 128.0 + 0.5 * rf - 0.418_688 * gf - 0.081_312 * bf;
            if r > 60 && (77.0..=127.0).contains(&cb) && (133.0..=173.0).contains(&cr) {
                sum_x += (f64::from(gx) + 0.5) / f64::from(grid_w);
                sum_y += (f64::from(gy) + 0.5) / f64::from(grid_h);
                count += 1.0;
            }
        }
    }
    if count <= 0.0 || count / total < 0.005 {
        return None;
    }
    Some((
        (sum_x / count).clamp(0.0, 1.0),
        (sum_y / count).clamp(0.0, 1.0),
    ))
}

fn smart_focal(img: &RgbaImage) -> (f64, f64) {
    let (width, height) = img.dimensions();
    if width < 3 || height < 3 {
        return (0.5, 0.5);
    }
    let grid_w = width.min(48);
    let grid_h = height.min(48);
    let mut luma = vec![0.0_f32; grid_w as usize * grid_h as usize];
    for gy in 0..grid_h {
        let sy = (gy * height / grid_h).min(height - 1);
        for gx in 0..grid_w {
            let sx = (gx * width / grid_w).min(width - 1);
            let px = img.get_pixel(sx, sy).0;
            let alpha = f32::from(px[3]) / 255.0;
            let value = f32::from(px[0]).mul_add(
                0.299,
                f32::from(px[1]).mul_add(0.587, f32::from(px[2]) * 0.114),
            );
            luma[gy as usize * grid_w as usize + gx as usize] = value * alpha;
        }
    }

    let at = |x: u32, y: u32| -> f32 { luma[y as usize * grid_w as usize + x as usize] };
    let mut sum_x = 0.0_f64;
    let mut sum_y = 0.0_f64;
    let mut sum_weight = 0.0_f64;
    for gy in 1..grid_h.saturating_sub(1) {
        let nx = f64::from(gy) / f64::from(grid_h);
        for gx in 1..grid_w.saturating_sub(1) {
            let gx0 = at(gx - 1, gy - 1).mul_add(-1.0, at(gx + 1, gy - 1))
                + at(gx - 1, gy).mul_add(-2.0, at(gx + 1, gy) * 2.0)
                + at(gx - 1, gy + 1).mul_add(-1.0, at(gx + 1, gy + 1));
            let gy0 = at(gx - 1, gy - 1).mul_add(-1.0, at(gx - 1, gy + 1))
                + at(gx, gy - 1).mul_add(-2.0, at(gx, gy + 1) * 2.0)
                + at(gx + 1, gy - 1).mul_add(-1.0, at(gx + 1, gy + 1));
            let energy = gx0.hypot(gy0);
            let nx_f = f64::from(gx) / f64::from(grid_w);
            let center_bias = 0.3_f64.mul_add(-((nx_f - 0.5).hypot(nx - 0.5) * 2.0).min(1.0), 1.0);
            let weight = f64::from(energy) * center_bias;
            if weight > 0.0 {
                sum_x = nx_f.mul_add(weight, sum_x);
                sum_y = nx.mul_add(weight, sum_y);
                sum_weight += weight;
            }
        }
    }
    if sum_weight <= f64::EPSILON {
        return (0.5, 0.5);
    }
    (
        (sum_x / sum_weight).clamp(0.0, 1.0),
        (sum_y / sum_weight).clamp(0.0, 1.0),
    )
}

pub(crate) fn hex_prefix(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}
