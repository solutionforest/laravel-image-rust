//! Image adjustments, convolution filters (blur, sharpen), and named color presets.

use std::fmt;
use std::str::FromStr;

use image::{Rgba, RgbaImage};
use rayon::prelude::*;

use crate::Error;

/// Named built-in image filters usable both fluently and via the dynamic URL `filter=` parameter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Filter {
    /// Rec.709 perceptual grayscale.
    Grayscale,
    /// Classic warm sepia tone.
    Sepia,
    /// Color inversion (preserves alpha).
    Invert,
    /// Subtle warm color temperature lift.
    Warm,
    /// Subtle cool blue color temperature shift.
    Cool,
    /// Boosted saturation and crisp contrast.
    Vivid,
    /// Muted highlights with gentle sepia warmth and lower contrast.
    Vintage,
    /// High-contrast monochrome film look.
    Noir,
}

impl Filter {
    /// Canonical lowercase name used in URLs.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Grayscale => "grayscale",
            Self::Sepia => "sepia",
            Self::Invert => "invert",
            Self::Warm => "warm",
            Self::Cool => "cool",
            Self::Vivid => "vivid",
            Self::Vintage => "vintage",
            Self::Noir => "noir",
        }
    }
}

impl FromStr for Filter {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "grayscale" | "greyscale" => Ok(Self::Grayscale),
            "sepia" => Ok(Self::Sepia),
            "invert" | "negative" => Ok(Self::Invert),
            "warm" => Ok(Self::Warm),
            "cool" => Ok(Self::Cool),
            "vivid" => Ok(Self::Vivid),
            "vintage" => Ok(Self::Vintage),
            "noir" => Ok(Self::Noir),
            other => Err(Error::InvalidParameter(format!(
                "unknown filter `{other}`: expected grayscale, sepia, invert, warm, cool, vivid, vintage, or noir"
            ))),
        }
    }
}

impl fmt::Display for Filter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Applies a named [`Filter`] preset in place.
pub(crate) fn apply_filter(img: &mut RgbaImage, filter: Filter) {
    match filter {
        Filter::Grayscale => grayscale(img),
        Filter::Sepia => sepia(img),
        Filter::Invert => invert(img),
        Filter::Warm => {
            colorize(img, 14, 5, -10);
            contrast(img, 5);
        }
        Filter::Cool => {
            colorize(img, -10, 2, 16);
            contrast(img, 4);
        }
        Filter::Vivid => {
            saturation(img, 32);
            contrast(img, 14);
        }
        Filter::Vintage => {
            apply_sepia_mix(img, 0.45);
            contrast(img, -10);
            brightness(img, 5);
        }
        Filter::Noir => {
            grayscale(img);
            contrast(img, 28);
            brightness(img, -4);
        }
    }
}

/// Converts the image to Rec.709 grayscale, preserving alpha.
pub(crate) fn grayscale(img: &mut RgbaImage) {
    img.as_mut().par_chunks_exact_mut(4).for_each(|px| {
        let luma = 0.0722_f32
            .mul_add(
                f32::from(px[2]),
                0.7152_f32.mul_add(f32::from(px[1]), 0.2126 * f32::from(px[0])),
            )
            .round()
            .clamp(0.0, 255.0) as u8;
        px[0] = luma;
        px[1] = luma;
        px[2] = luma;
    });
}

/// Applies a classic sepia tone, preserving alpha.
pub(crate) fn sepia(img: &mut RgbaImage) {
    apply_sepia_mix(img, 1.0);
}

fn apply_sepia_mix(img: &mut RgbaImage, strength: f32) {
    let inv = 1.0 - strength;
    img.as_mut().par_chunks_exact_mut(4).for_each(|px| {
        let r = f32::from(px[0]);
        let g = f32::from(px[1]);
        let b = f32::from(px[2]);
        let sr = 0.189_f32
            .mul_add(b, 0.769_f32.mul_add(g, 0.393 * r))
            .min(255.0);
        let sg = 0.168_f32
            .mul_add(b, 0.686_f32.mul_add(g, 0.349 * r))
            .min(255.0);
        let sb = 0.131_f32
            .mul_add(b, 0.534_f32.mul_add(g, 0.272 * r))
            .min(255.0);
        px[0] = sr.mul_add(strength, r * inv).round().clamp(0.0, 255.0) as u8;
        px[1] = sg.mul_add(strength, g * inv).round().clamp(0.0, 255.0) as u8;
        px[2] = sb.mul_add(strength, b * inv).round().clamp(0.0, 255.0) as u8;
    });
}

/// Inverts RGB channels while preserving alpha.
pub(crate) fn invert(img: &mut RgbaImage) {
    img.as_mut().par_chunks_exact_mut(4).for_each(|px| {
        px[0] = 255 - px[0];
        px[1] = 255 - px[1];
        px[2] = 255 - px[2];
    });
}

/// Builds the per-channel LUT for a brightness adjustment (`None` when identity).
fn brightness_map(amount: i8) -> Option<[u8; 256]> {
    let clamped = i32::from(amount.clamp(-100, 100));
    if clamped == 0 {
        return None;
    }
    let delta = (f32::from(clamped as i16) * 2.55).round() as i32;
    Some(std::array::from_fn(|i| {
        (i as i32 + delta).clamp(0, 255) as u8
    }))
}

/// Builds the per-channel LUT for a contrast adjustment (`None` when identity).
fn contrast_map(amount: i8) -> Option<[u8; 256]> {
    let clamped = f32::from(amount.clamp(-100, 100));
    if clamped == 0.0 {
        return None;
    }
    let factor = ((100.0 + clamped) / 100.0).powi(2);
    Some(std::array::from_fn(|i| {
        let v = ((i as f32 / 255.0) - 0.5).mul_add(factor, 0.5) * 255.0;
        v.round().clamp(0.0, 255.0) as u8
    }))
}

/// Builds the per-channel LUT for a gamma adjustment (`None` when identity).
fn gamma_map(value: f32) -> Option<[u8; 256]> {
    let g = value.clamp(0.1, 10.0);
    if (g - 1.0).abs() < 1e-4 {
        return None;
    }
    let inv = 1.0 / g;
    Some(std::array::from_fn(|i| {
        let v = (i as f32 / 255.0).powf(inv) * 255.0;
        v.round().clamp(0.0, 255.0) as u8
    }))
}

/// Composes brightness, contrast, and gamma (in that order) into one LUT so the pipeline makes a
/// single pass over the pixels instead of three. Returns `None` when all three are identity.
pub(crate) fn combined_adjustment_lut(
    brightness: Option<i8>,
    contrast: Option<i8>,
    gamma: Option<f32>,
) -> Option<[u8; 256]> {
    let bright = brightness.and_then(brightness_map);
    let contrast = contrast.and_then(contrast_map);
    let gamma = gamma.and_then(gamma_map);
    if bright.is_none() && contrast.is_none() && gamma.is_none() {
        return None;
    }
    Some(std::array::from_fn(|i| {
        let mut v = i as u8;
        if let Some(lut) = &bright {
            v = lut[usize::from(v)];
        }
        if let Some(lut) = &contrast {
            v = lut[usize::from(v)];
        }
        if let Some(lut) = &gamma {
            v = lut[usize::from(v)];
        }
        v
    }))
}

/// Adjusts brightness by `-100..=100`.
pub(crate) fn brightness(img: &mut RgbaImage, amount: i8) {
    if let Some(lut) = brightness_map(amount) {
        apply_rgb_lut(img, &lut);
    }
}

/// Adjusts contrast by `-100..=100`.
pub(crate) fn contrast(img: &mut RgbaImage, amount: i8) {
    if let Some(lut) = contrast_map(amount) {
        apply_rgb_lut(img, &lut);
    }
}

/// Applies gamma correction (`0.1..=10.0`, where `1.0` is identity).
pub(crate) fn gamma(img: &mut RgbaImage, value: f32) {
    if let Some(lut) = gamma_map(value) {
        apply_rgb_lut(img, &lut);
    }
}

/// Adjusts color saturation by `-100..=100` (`-100` is fully desaturated).
pub(crate) fn saturation(img: &mut RgbaImage, amount: i8) {
    let clamped = f32::from(amount.clamp(-100, 100));
    if clamped == 0.0 {
        return;
    }
    let factor = 1.0 + clamped / 100.0;
    img.as_mut().par_chunks_exact_mut(4).for_each(|px| {
        let r = f32::from(px[0]);
        let g = f32::from(px[1]);
        let b = f32::from(px[2]);
        let luma = 0.0722_f32.mul_add(b, 0.7152_f32.mul_add(g, 0.2126 * r));
        px[0] = (r - luma).mul_add(factor, luma).round().clamp(0.0, 255.0) as u8;
        px[1] = (g - luma).mul_add(factor, luma).round().clamp(0.0, 255.0) as u8;
        px[2] = (b - luma).mul_add(factor, luma).round().clamp(0.0, 255.0) as u8;
    });
}

/// Shifts individual RGB channels by `-100..=100` each.
pub(crate) fn colorize(img: &mut RgbaImage, red: i8, green: i8, blue: i8) {
    let dr = (f32::from(red.clamp(-100, 100)) * 2.55).round() as i32;
    let dg = (f32::from(green.clamp(-100, 100)) * 2.55).round() as i32;
    let db = (f32::from(blue.clamp(-100, 100)) * 2.55).round() as i32;
    if dr == 0 && dg == 0 && db == 0 {
        return;
    }
    img.as_mut().par_chunks_exact_mut(4).for_each(|px| {
        px[0] = (i32::from(px[0]) + dr).clamp(0, 255) as u8;
        px[1] = (i32::from(px[1]) + dg).clamp(0, 255) as u8;
        px[2] = (i32::from(px[2]) + db).clamp(0, 255) as u8;
    });
}

/// Applies Gaussian blur (`0..=100`, where `0` is a no-op).
pub(crate) fn blur(img: &mut RgbaImage, amount: u8) {
    let clamped = amount.min(100);
    if clamped == 0 {
        return;
    }
    // Map Laravel/Intervention 1..100 scale to a practical Gaussian sigma (0.3..15.0).
    let sigma = (f32::from(clamped) * 0.15).max(0.3);
    *img = gaussian_blur_rgba(img, sigma);
}

/// Sharpens the image using an unsharp mask (`0..=100`, where `0` is a no-op).
pub(crate) fn sharpen(img: &mut RgbaImage, amount: u8) {
    let clamped = amount.min(100);
    if clamped == 0 {
        return;
    }
    let sigma = 1.0_f32;
    let strength = f32::from(clamped) / 25.0; // 0.04..4.0
    let blurred = gaussian_blur_rgba(img, sigma);
    let blurred_raw = blurred.as_raw();
    img.as_mut()
        .par_chunks_exact_mut(4)
        .zip(blurred_raw.par_chunks_exact(4))
        .for_each(|(orig, blur_px)| {
            for c in 0..3 {
                let o = f32::from(orig[c]);
                let b = f32::from(blur_px[c]);
                orig[c] = (o - b).mul_add(strength, o).round().clamp(0.0, 255.0) as u8;
            }
        });
}

/// Applies a mosaic pixelation effect with block size `1..=100`.
pub(crate) fn pixelate(img: &mut RgbaImage, size: u8) {
    let block = u32::from(size.min(100));
    if block <= 1 {
        return;
    }
    let (width, height) = img.dimensions();
    let mut row = 0;
    while row < height {
        let y_end = (row + block).min(height);
        let mut col = 0;
        while col < width {
            let x_end = (col + block).min(width);
            let mut sum = [0u64; 4];
            let mut count = 0u64;
            for py in row..y_end {
                for px in col..x_end {
                    let Rgba(pixel) = *img.get_pixel(px, py);
                    for i in 0..4 {
                        sum[i] += u64::from(pixel[i]);
                    }
                    count += 1;
                }
            }
            let avg = Rgba([
                (sum[0] / count) as u8,
                (sum[1] / count) as u8,
                (sum[2] / count) as u8,
                (sum[3] / count) as u8,
            ]);
            for py in row..y_end {
                for px in col..x_end {
                    img.put_pixel(px, py, avg);
                }
            }
            col += block;
        }
        row += block;
    }
}

pub(crate) fn apply_rgb_lut(img: &mut RgbaImage, lut: &[u8; 256]) {
    img.as_mut().par_chunks_exact_mut(4).for_each(|px| {
        px[0] = lut[usize::from(px[0])];
        px[1] = lut[usize::from(px[1])];
        px[2] = lut[usize::from(px[2])];
    });
}

/// Fast separable Gaussian blur over RGBA pixels.
fn gaussian_blur_rgba(img: &RgbaImage, sigma: f32) -> RgbaImage {
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return img.clone();
    }

    let radius = (sigma * 3.0).ceil() as isize;
    let kernel_len = (radius * 2 + 1) as usize;
    let mut kernel = Vec::with_capacity(kernel_len);
    let mut sum = 0.0_f32;
    let denom = 2.0 * sigma * sigma;
    for i in -radius..=radius {
        let v = (-(i as f32 * i as f32) / denom).exp();
        kernel.push(v);
        sum += v;
    }
    for v in &mut kernel {
        *v /= sum;
    }

    let w_usize = w as usize;
    let h_usize = h as usize;
    let src = img.as_raw();

    // Horizontal pass
    let mut horiz = vec![0.0_f32; w_usize * h_usize * 4];
    horiz
        .par_chunks_exact_mut(w_usize * 4)
        .enumerate()
        .for_each(|(y, row_out)| {
            let row_offset = y * w_usize * 4;
            for x in 0..w_usize {
                let mut acc = [0.0_f32; 4];
                for (ki, &weight) in kernel.iter().enumerate() {
                    let sx =
                        (x as isize + ki as isize - radius).clamp(0, w_usize as isize - 1) as usize;
                    let idx = row_offset + sx * 4;
                    acc[0] = f32::from(src[idx]).mul_add(weight, acc[0]);
                    acc[1] = f32::from(src[idx + 1]).mul_add(weight, acc[1]);
                    acc[2] = f32::from(src[idx + 2]).mul_add(weight, acc[2]);
                    acc[3] = f32::from(src[idx + 3]).mul_add(weight, acc[3]);
                }
                let out_idx = x * 4;
                row_out[out_idx..out_idx + 4].copy_from_slice(&acc);
            }
        });

    // Vertical pass
    let mut out = vec![0u8; w_usize * h_usize * 4];
    out.par_chunks_exact_mut(w_usize * 4)
        .enumerate()
        .for_each(|(y, row_out)| {
            for x in 0..w_usize {
                let mut acc = [0.0_f32; 4];
                for (ki, &weight) in kernel.iter().enumerate() {
                    let sy =
                        (y as isize + ki as isize - radius).clamp(0, h_usize as isize - 1) as usize;
                    let idx = (sy * w_usize + x) * 4;
                    acc[0] = horiz[idx].mul_add(weight, acc[0]);
                    acc[1] = horiz[idx + 1].mul_add(weight, acc[1]);
                    acc[2] = horiz[idx + 2].mul_add(weight, acc[2]);
                    acc[3] = horiz[idx + 3].mul_add(weight, acc[3]);
                }
                let out_idx = x * 4;
                row_out[out_idx] = acc[0].round().clamp(0.0, 255.0) as u8;
                row_out[out_idx + 1] = acc[1].round().clamp(0.0, 255.0) as u8;
                row_out[out_idx + 2] = acc[2].round().clamp(0.0, 255.0) as u8;
                row_out[out_idx + 3] = acc[3].round().clamp(0.0, 255.0) as u8;
            }
        });

    RgbaImage::from_raw(w, h, out).unwrap_or_else(|| img.clone())
}
