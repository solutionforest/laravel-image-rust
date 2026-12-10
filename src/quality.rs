//! Perceptual auto-quality selection (`q=auto`, `q=auto:eco`, `q=auto:best`).
//!
//! A bounded binary search encodes the image a handful of times and keeps the
//! smallest quality whose decoded output still meets a SSIMULACRA2 target
//! against the source pixels. The search runs only on a cache miss, so the cost
//! is paid once per derivative.

use std::fmt;
use std::str::FromStr;

use fast_ssim2::{PixelFormat, PixelView, compute_ssimulacra2};
use image::RgbaImage;

use crate::Error;
use crate::format::Format;

/// Perceptual quality tier requested through the `q=auto*` URL parameter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AutoQuality {
    /// `q=auto:eco` — smallest output, target SSIMULACRA2 ≥ 70.
    Eco,
    /// `q=auto` — balanced output, target SSIMULACRA2 ≥ 80.
    Standard,
    /// `q=auto:best` — highest fidelity, target SSIMULACRA2 ≥ 88.
    Best,
}

impl AutoQuality {
    /// Canonical `q` value for this tier (`auto`, `auto:eco`, or `auto:best`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Eco => "auto:eco",
            Self::Standard => "auto",
            Self::Best => "auto:best",
        }
    }

    /// Target SSIMULACRA2 score for this tier.
    #[must_use]
    pub const fn target(self) -> f64 {
        match self {
            Self::Eco => 70.0,
            Self::Standard => 80.0,
            Self::Best => 88.0,
        }
    }
}

impl FromStr for AutoQuality {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Standard),
            "auto:eco" => Ok(Self::Eco),
            "auto:best" => Ok(Self::Best),
            other => Err(Error::InvalidParameter(format!(
                "q must be between 1 and 100, or auto/auto:eco/auto:best, not `{other}`"
            ))),
        }
    }
}

impl fmt::Display for AutoQuality {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Number of encode probes the auto-quality search performs.
const MAX_PROBES: u8 = 4;

/// Lowest and highest quality the search will try.
const MIN_PROBE_QUALITY: u8 = 10;
const MAX_PROBE_QUALITY: u8 = 92;

/// Runs the bounded binary search and returns the encoded bytes of the smallest
/// quality meeting `target`. When no probe reaches it, the highest-quality probe
/// is returned so a demanding tier never degrades to the lowest quality.
///
/// `encode` is called at most [`MAX_PROBES`] times. Failed probe decodes are
/// treated as a score of zero so the search keeps making progress.
pub(crate) fn search<F>(source: &RgbaImage, target: f64, mut encode: F) -> Result<Vec<u8>, Error>
where
    F: FnMut(u8) -> Result<Vec<u8>, Error>,
{
    let mut low = u32::from(MIN_PROBE_QUALITY);
    let mut high = u32::from(MAX_PROBE_QUALITY);
    let mut best: Option<Vec<u8>> = None;
    let mut fallback: Option<(u8, Vec<u8>)> = None;

    for _ in 0..MAX_PROBES {
        if low > high {
            break;
        }
        let mid = u8::try_from(low.midpoint(high)).unwrap_or(MAX_PROBE_QUALITY);
        let bytes = encode(mid)?;
        if probe_score(source, &bytes) >= target {
            best = Some(bytes);
            high = u32::from(mid).saturating_sub(1);
        } else {
            if fallback.as_ref().is_none_or(|(quality, _)| mid > *quality) {
                fallback = Some((mid, bytes));
            }
            low = u32::from(mid) + 1;
        }
    }

    best.or_else(|| fallback.map(|(_, bytes)| bytes))
        .ok_or_else(|| Error::Encode("auto-quality search produced no encode".to_owned()))
}

/// Computes the SSIMULACRA2 score of `encoded` against `source`, returning `0.0`
/// when the probe cannot be decoded.
fn probe_score(source: &RgbaImage, encoded: &[u8]) -> f64 {
    let Ok(decoded) = image::load_from_memory(encoded) else {
        return 0.0;
    };
    let probe = decoded.to_rgba8();
    if probe.dimensions() != source.dimensions() {
        return 0.0;
    }
    let (w, h) = source.dimensions();
    let Ok(src_view) = PixelView::new(
        source.as_raw(),
        w,
        h,
        source.width() as usize * 4,
        PixelFormat::RGBA8_SRGB,
    ) else {
        return 0.0;
    };
    let Ok(probe_view) = PixelView::new(
        probe.as_raw(),
        w,
        h,
        probe.width() as usize * 4,
        PixelFormat::RGBA8_SRGB,
    ) else {
        return 0.0;
    };
    compute_ssimulacra2(&src_view, &probe_view).unwrap_or(0.0)
}

/// Whether `format` is a lossy format the perceptual search can target.
#[must_use]
pub(crate) const fn supports_search(format: Format) -> bool {
    matches!(format, Format::Jpeg | Format::Webp | Format::Avif)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unreachable_target_returns_the_highest_probe() {
        let source = RgbaImage::new(8, 8);
        let mut probes = Vec::new();
        let bytes = search(&source, 101.0, |quality| {
            probes.push(quality);
            Ok(vec![quality])
        })
        .unwrap();
        let highest = probes.iter().copied().max().unwrap();
        assert_eq!(bytes, vec![highest], "probes: {probes:?}");
    }
}
