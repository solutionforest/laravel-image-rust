//! NCHW preprocessing and first-output mask normalization from rmbg-rs.

use fast_image_resize::Resizer;
use image::{GrayImage, RgbaImage};
use laravel_image::Error;
use ort::session::Session;
use ort::value::{Tensor, TensorElementType};

use crate::unavailable;

#[derive(Clone, Copy, Debug)]
pub(super) enum Preset {
    U2Net,
    IsNet,
    IsNetAnime,
    BiRefNet,
}

impl Preset {
    pub(super) fn parse(name: &str) -> Result<Self, Error> {
        match name {
            "u2net" => Ok(Self::U2Net),
            "isnet" => Ok(Self::IsNet),
            "isnet_anime" => Ok(Self::IsNetAnime),
            "birefnet" => Ok(Self::BiRefNet),
            _ => Err(Error::InvalidConfig("unknown RMBG_PRESET")),
        }
    }

    const fn size(self) -> u32 {
        if matches!(self, Self::U2Net) {
            320
        } else {
            1024
        }
    }

    pub(super) fn check(self, session: &Session) -> Result<(), Error> {
        let n = i64::from(self.size());
        let [input] = session.inputs() else {
            return Err(Error::InvalidConfig("rmbg model requires one input"));
        };
        if input.dtype().tensor_type() != Some(TensorElementType::Float32)
            || !input.dtype().tensor_shape().is_some_and(|shape| {
                shape.len() == 4
                    && shape
                        .iter()
                        .zip([1, 3, n, n])
                        .all(|(&d, expected)| d == -1 || d == expected)
            })
        {
            return Err(Error::InvalidConfig(
                "rmbg model input must match the preset's float32 NCHW shape",
            ));
        }
        if session
            .outputs()
            .first()
            .and_then(|o| o.dtype().tensor_type())
            != Some(TensorElementType::Float32)
        {
            return Err(Error::InvalidConfig(
                "rmbg model must output a float32 mask",
            ));
        }
        Ok(())
    }

    pub(super) fn predict(
        self,
        session: &mut Session,
        image: &RgbaImage,
    ) -> Result<GrayImage, Error> {
        let size = self.size();
        let mut scaled = RgbaImage::new(size, size);
        Resizer::new()
            .resize(image, &mut scaled, None)
            .map_err(unavailable)?;
        let n = size as usize;
        let tensor =
            Tensor::from_array(([1, 3, n, n], self.planes(&scaled))).map_err(unavailable)?;
        let outputs = session.run(ort::inputs![tensor]).map_err(unavailable)?;
        let output = outputs
            .values()
            .next()
            .ok_or(Error::InvalidConfig("missing rmbg output"))?;
        let (shape, scores) = output.try_extract_tensor::<f32>().map_err(unavailable)?;
        self.normalize(shape, scores)
    }

    fn planes(self, image: &RgbaImage) -> Vec<f32> {
        let (mean, std) = match self {
            Self::IsNet => ([0.5; 3], [1.0; 3]),
            _ => ([0.485, 0.456, 0.406], [0.229, 0.224, 0.225]),
        };
        let brightest = image
            .pixels()
            .flat_map(|p| &p.0[..3])
            .copied()
            .max()
            .unwrap_or(0)
            .max(1);
        let plane = image.pixels().len();
        let mut input = vec![0.0; plane * 3];
        for (i, pixel) in image.pixels().enumerate() {
            for c in 0..3 {
                input[c * plane + i] =
                    (f32::from(pixel[c]) / f32::from(brightest) - mean[c]) / std[c];
            }
        }
        input
    }

    fn normalize(self, shape: &[i64], scores: &[f32]) -> Result<GrayImage, Error> {
        let invalid =
            Error::InvalidConfig("expected a single rmbg mask [1,1,H,W], [1,H,W] or [H,W]");
        let ([1, 1, h, w] | [1, h, w] | [h, w]) = *shape else {
            return Err(invalid);
        };
        if h <= 0
            || w <= 0
            || h > i64::from(u32::MAX)
            || w > i64::from(u32::MAX)
            || h.checked_mul(w) != Some(scores.len() as i64)
        {
            return Err(invalid);
        }
        let mut values = scores.to_vec();
        let mut min = f32::MAX;
        let mut max = f32::MIN;
        for value in &mut values {
            if !value.is_finite() {
                return Err(unavailable("non-finite mask value"));
            }
            if matches!(self, Self::BiRefNet) {
                *value = 1.0 / (1.0 + (-*value).exp());
            }
            min = min.min(*value);
            max = max.max(*value);
        }
        let span = (max - min).max(1e-6);
        let bytes = values
            .into_iter()
            .map(|v| ((v - min) / span * 255.0).round() as u8)
            .collect();
        GrayImage::from_raw(w as u32, h as u32, bytes).ok_or(invalid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    #[test]
    fn planes_are_rgb_normalized_without_alpha() {
        let mut pixels = RgbaImage::new(2, 1);
        pixels.put_pixel(0, 0, Rgba([100, 0, 50, 255]));
        pixels.put_pixel(1, 0, Rgba([0, 50, 100, 255]));
        assert_eq!(
            Preset::IsNet.planes(&pixels),
            [0.5, -0.5, -0.5, 0.0, 0.0, 0.5]
        );
        assert!(
            Preset::U2Net
                .planes(&RgbaImage::new(1, 1))
                .iter()
                .all(|v| v.is_finite())
        );
        assert!(Preset::parse("unknown").is_err());
    }

    #[test]
    fn rescales_probabilities_and_applies_sigmoid_to_logits() {
        let scores = [0.0, 1.0, 2.0];
        let linear = Preset::IsNet.normalize(&[1, 1, 1, 3], &scores).unwrap();
        assert_eq!(linear.as_raw(), &[0, 128, 255]);
        let sigmoid = Preset::BiRefNet.normalize(&[1, 1, 3], &scores).unwrap();
        assert_eq!(sigmoid.as_raw(), &[0, 155, 255]);
        let flat = Preset::U2Net.normalize(&[1, 2], &[0.3, 0.3]).unwrap();
        assert_eq!(flat.as_raw(), &[0, 0]);
    }

    #[test]
    fn rejects_malformed_model_output() {
        for shape in [
            &[1, 2, 1, 1][..],
            &[0, 1],
            &[1],
            &[1, 2],
            &[-1, -1],
            &[i64::MAX, 2],
        ] {
            assert!(Preset::U2Net.normalize(shape, &[1.0]).is_err());
        }
        assert!(Preset::U2Net.normalize(&[1, 1], &[f32::NAN]).is_err());
    }
}
