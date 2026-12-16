//! Image formats, MIME types, file extensions, and HTTP `Accept` content negotiation.

use std::fmt;
use std::str::FromStr;

use image::ImageFormat;

use crate::Error;
use crate::icc::SourceIcc;

/// Supported raster image formats.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Format {
    /// JPEG (`image/jpeg`, `.jpg`).
    Jpeg,
    /// PNG (`image/png`, `.png`).
    Png,
    /// WebP (`image/webp`, `.webp`).
    Webp,
    /// AVIF (`image/avif`, `.avif`).
    Avif,
    /// GIF (`image/gif`, `.gif`).
    Gif,
    /// BMP (`image/bmp`, `.bmp`).
    Bmp,
    /// TIFF (`image/tiff`, `.tiff`).
    Tiff,
}

impl Format {
    /// Canonical lowercase format name used in URLs and extensions.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Jpeg => "jpg",
            Self::Png => "png",
            Self::Webp => "webp",
            Self::Avif => "avif",
            Self::Gif => "gif",
            Self::Bmp => "bmp",
            Self::Tiff => "tiff",
        }
    }

    /// Standard file extension without a leading dot.
    #[must_use]
    pub const fn extension(self) -> &'static str {
        self.as_str()
    }

    /// Standard HTTP `Content-Type` MIME type.
    #[must_use]
    pub const fn mime_type(self) -> &'static str {
        match self {
            Self::Jpeg => "image/jpeg",
            Self::Png => "image/png",
            Self::Webp => "image/webp",
            Self::Avif => "image/avif",
            Self::Gif => "image/gif",
            Self::Bmp => "image/bmp",
            Self::Tiff => "image/tiff",
        }
    }

    /// Infers a format from a file path or extension.
    #[must_use]
    pub fn from_path(path: &str) -> Option<Self> {
        let ext = path.rsplit('.').next()?;
        ext.parse().ok()
    }

    /// Converts from `image::ImageFormat`.
    pub(crate) fn from_image_format(format: ImageFormat) -> Result<Self, Error> {
        match format {
            ImageFormat::Jpeg => Ok(Self::Jpeg),
            ImageFormat::Png => Ok(Self::Png),
            ImageFormat::WebP => Ok(Self::Webp),
            ImageFormat::Avif => Ok(Self::Avif),
            ImageFormat::Gif => Ok(Self::Gif),
            ImageFormat::Bmp => Ok(Self::Bmp),
            ImageFormat::Tiff => Ok(Self::Tiff),
            other => Err(Error::UnsupportedFormat(format!("{other:?}"))),
        }
    }

    /// Picks the best modern output format from an HTTP `Accept` header, falling back to `fallback`.
    ///
    /// Prefers AVIF when accepted with a non-zero quality weight, then WebP, otherwise `fallback`.
    #[must_use]
    pub fn negotiate_accept(accept: Option<&str>, fallback: Self) -> Self {
        let Some(header) = accept else {
            return fallback;
        };

        let mut accepts_avif = false;
        let mut accepts_webp = false;

        for entry in header.split(',') {
            let mut parts = entry.split(';');
            let media = parts.next().map(str::trim).unwrap_or_default();
            let zero_q = parts.any(|param| {
                let param = param.trim();
                param
                    .strip_prefix("q=")
                    .or_else(|| param.strip_prefix("Q="))
                    .and_then(|q| q.trim().parse::<f32>().ok())
                    .is_some_and(|q| q <= 0.0)
            });
            if zero_q {
                continue;
            }
            if media.eq_ignore_ascii_case("image/avif") {
                accepts_avif = true;
            } else if media.eq_ignore_ascii_case("image/webp") {
                accepts_webp = true;
            }
        }

        if accepts_avif {
            Self::Avif
        } else if accepts_webp {
            Self::Webp
        } else {
            fallback
        }
    }

    /// Negotiates like [`Format::negotiate_accept`], then avoids AVIF when the source carries a
    /// non-sRGB ICC profile and profiles are being kept (the AVIF encoders cannot embed ICC).
    ///
    /// AVIF sources with a non-sRGB profile fall back to WebP when the client accepts it,
    /// otherwise to `fallback` (never AVIF, which would keep dropping the profile).
    #[must_use]
    pub fn negotiate_accept_with_icc(
        accept: Option<&str>,
        fallback: Self,
        source_icc: SourceIcc,
        keep_icc: bool,
    ) -> Self {
        Self::negotiate_accept(accept, fallback)
            .apply_icc_fallback(accept, fallback, source_icc, keep_icc)
    }

    /// Applies the ICC-safety fallback to an already resolved format.
    #[must_use]
    pub(crate) fn apply_icc_fallback(
        self,
        accept: Option<&str>,
        fallback: Self,
        source_icc: SourceIcc,
        keep_icc: bool,
    ) -> Self {
        if self != Self::Avif || !keep_icc || source_icc != SourceIcc::NonSrgb {
            return self;
        }
        if accepts_media(accept, "image/webp") {
            Self::Webp
        } else if fallback != Self::Avif {
            fallback
        } else {
            Self::Webp
        }
    }
}

/// Returns whether `mime` appears in an `Accept` header with a non-zero quality weight.
fn accepts_media(accept: Option<&str>, mime: &str) -> bool {
    let Some(header) = accept else {
        return false;
    };
    header.split(',').any(|entry| {
        let mut parts = entry.split(';');
        let media = parts.next().map(str::trim).unwrap_or_default();
        if !media.eq_ignore_ascii_case(mime) {
            return false;
        }
        !parts.any(|param| {
            let param = param.trim();
            param
                .strip_prefix("q=")
                .or_else(|| param.strip_prefix("Q="))
                .and_then(|q| q.trim().parse::<f32>().ok())
                .is_some_and(|q| q <= 0.0)
        })
    })
}

impl FromStr for Format {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "jpg" | "jpeg" | "jpe" | "jfif" => Ok(Self::Jpeg),
            "png" => Ok(Self::Png),
            "webp" => Ok(Self::Webp),
            "avif" => Ok(Self::Avif),
            "gif" => Ok(Self::Gif),
            "bmp" => Ok(Self::Bmp),
            "tif" | "tiff" => Ok(Self::Tiff),
            other => Err(Error::InvalidParameter(format!(
                "format must be jpg, png, webp, avif, gif, bmp, or tiff, not `{other}`"
            ))),
        }
    }
}

impl fmt::Display for Format {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Output format choice for dynamic URL transforms (`fm=...`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OutputFormat {
    /// Automatically negotiate best format from the client's `Accept` header (`fm=auto`).
    Auto,
    /// A fixed image format.
    Fixed(Format),
}

impl OutputFormat {
    /// Resolves to a concrete [`Format`] given an optional `Accept` header and fallback format.
    #[must_use]
    pub fn resolve(self, accept: Option<&str>, fallback: Format) -> Format {
        match self {
            Self::Auto => Format::negotiate_accept(accept, fallback),
            Self::Fixed(fmt) => fmt,
        }
    }
}

impl From<Format> for OutputFormat {
    fn from(format: Format) -> Self {
        Self::Fixed(format)
    }
}

impl FromStr for OutputFormat {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.trim().eq_ignore_ascii_case("auto") {
            Ok(Self::Auto)
        } else {
            s.parse::<Format>().map(Self::Fixed)
        }
    }
}

impl fmt::Display for OutputFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Auto => f.write_str("auto"),
            Self::Fixed(fmt) => fmt.fmt(f),
        }
    }
}
