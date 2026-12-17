use image::{GrayImage, RgbaImage};
use laravel_image::{Color, Error, Transformation};

#[derive(Debug, Default, Clone, Copy)]
pub(super) struct Options {
    threshold: Option<u8>,
    binary: Option<bool>,
    background: Option<Color>,
}

impl Options {
    pub(super) fn parse(options: &str) -> Result<Self, Error> {
        let mut parsed = Self::default();
        if options.is_empty() {
            return Ok(parsed);
        }
        for item in options.split(',') {
            let invalid = || {
                Error::InvalidParameter("invalid or duplicate rmbg option; expected threshold=0..255, binary=true|false or bg=RRGGBB".to_owned())
            };
            let (key, value) = item.split_once('=').ok_or_else(invalid)?;
            match key {
                "threshold" if parsed.threshold.is_none() => {
                    parsed.threshold = Some(value.parse().map_err(|_| invalid())?);
                }
                "binary" if parsed.binary.is_none() => {
                    parsed.binary = Some(value.parse().map_err(|_| invalid())?);
                }
                "bg" if parsed.background.is_none()
                    && value.len() == 6
                    && value.bytes().all(|b| b.is_ascii_hexdigit()) =>
                {
                    parsed.background = Some(Color::from_hex(value)?);
                }
                _ => return Err(invalid()),
            }
        }
        Ok(parsed)
    }

    fn alpha(self, mask: u8, source: u8) -> u8 {
        if self.binary == Some(true) {
            return if mask > self.threshold.unwrap_or(128) {
                source
            } else {
                0
            };
        }
        let threshold = self.threshold.unwrap_or(0);
        let range = u16::from(255 - threshold).max(1);
        let numerator = u16::from(source) * u16::from(mask.saturating_sub(threshold));
        ((numerator + range / 2) / range) as u8
    }
}

#[derive(Debug)]
pub(super) struct Cutout {
    pub(super) options: Options,
    pub(super) mask: GrayImage,
}

impl Transformation for Cutout {
    fn apply(&self, image: &mut RgbaImage) -> Result<(), Error> {
        for (pixel, mask) in image.pixels_mut().zip(self.mask.pixels()) {
            let alpha = self.options.alpha(mask[0], pixel[3]);
            if let Some(bg) = self.options.background {
                let a = u16::from(alpha);
                for (channel, back) in pixel.0.iter_mut().zip([bg.r, bg.g, bg.b]) {
                    *channel =
                        ((u16::from(*channel) * a + u16::from(back) * (255 - a) + 127) / 255) as u8;
                }
                pixel[3] = 255;
            } else {
                pixel[3] = alpha;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;
    use laravel_image::{Format, Image};

    #[test]
    fn rejects_bad_options_before_inference() {
        for invalid in [
            "bg=ff00",
            "bg=☃☃",
            "bg=zzzzzz",
            "threshold=256",
            "threshold=-1",
            "binary=1",
            "binary=false,binary=true",
            "threshold=0,threshold=1",
            "bg=ffffff,bg=000000",
            "binary=true,",
            "outline=2",
            "bg",
        ] {
            assert!(
                matches!(Options::parse(invalid), Err(Error::InvalidParameter(_))),
                "{invalid}"
            );
        }
    }

    #[test]
    fn threshold_rescales_soft_mask_and_binary_preserves_source_alpha() {
        let soft = Options::parse("threshold=55").unwrap();
        assert_eq!(soft.alpha(55, 255), 0);
        assert_eq!(soft.alpha(155, 128), 64);
        assert_eq!(soft.alpha(255, 128), 128);
        assert_eq!(Options::parse("threshold=255").unwrap().alpha(255, 255), 0);
        let binary = Options::parse("binary=true").unwrap();
        assert_eq!(binary.alpha(128, 255), 0);
        assert_eq!(binary.alpha(129, 128), 128);
        assert_eq!(
            Options::parse("binary=true,threshold=0")
                .unwrap()
                .alpha(1, 200),
            200
        );
    }

    #[test]
    fn cutout_preserves_format_and_blends_only_when_requested() {
        let apply = |options| {
            let rgba = RgbaImage::from_pixel(3, 1, Rgba([255, 0, 0, 128]));
            Image::from_rgba(rgba, Format::Webp)
                .transform(&Cutout {
                    mask: GrayImage::from_raw(3, 1, vec![0, 128, 255]).unwrap(),
                    options: Options::parse(options).unwrap(),
                })
                .unwrap()
        };
        let transparent = apply("");
        assert_eq!(transparent.format(), Format::Webp);
        assert_eq!(transparent.dimensions(), (3, 1));
        assert_eq!(
            transparent.rgba().as_raw(),
            &[255, 0, 0, 0, 255, 0, 0, 64, 255, 0, 0, 128]
        );
        let opaque = apply("bg=0000FF");
        assert_eq!(
            opaque.rgba().as_raw(),
            &[0, 0, 255, 255, 64, 0, 191, 255, 128, 0, 127, 255]
        );
    }
}
