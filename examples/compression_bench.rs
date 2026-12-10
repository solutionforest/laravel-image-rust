//! Reproducible compression benchmark for the README table.
//!
//! The corpus is generated deterministically (no third-party images), so the benchmark is
//! reproducible and licence-clean. It reports the encoded size in KB and the perceptual quality
//! of the decoded output against the source:
//!
//! - Rust scores with **SSIMULACRA2** (`fast-ssim2`), the same metric `q=auto*` uses.
//! - Quality is measured after compositing the source and the output onto white, so formats that
//!   cannot carry alpha (JPEG) are compared fairly against formats that can.
//!
//! Run with:
//!
//! ```sh
//! cargo run --release --example compression_bench --features "webp-lossy vips"
//! ```
//!
//! `webp-lossy` makes the WebP rows (and the `q=auto*` rows) lossy. `vips` is only used to decode
//! the AVIF output for scoring, because the pure `image` crate cannot decode AVIF; the AVIF row is
//! printed as `n/a` without it. Encoding stays on the default pure driver.

#![allow(
    clippy::print_stdout,
    clippy::too_many_lines,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::unreadable_literal,
    clippy::imprecise_flops,
    clippy::suboptimal_flops,
    clippy::items_after_statements
)]

use fast_ssim2::{PixelFormat, PixelView, compute_ssimulacra2};
use image::{Rgba, RgbaImage};
use laravel_image::{AutoQuality, Format, Image};
#[cfg(feature = "vips")]
use laravel_image::{ImageDriver, VipsDriver};

const PHOTO_W: u32 = 3000;
const PHOTO_H: u32 = 2000;
const SCREEN_W: u32 = 1440;
const SCREEN_H: u32 = 900;
const ICON_SIZE: u32 = 512;

/// A 6 MP photo-like image: smooth sky/ground gradient, a soft sun, a low-frequency landscape, and
/// multi-scale detail (summed sinusoids) so lossless PNG behaves like a real photograph while the
/// lossy codecs still reproduce the detail faithfully.
fn photo() -> RgbaImage {
    let mut canvas = RgbaImage::new(PHOTO_W, PHOTO_H);
    for y in 0..PHOTO_H {
        let fy = y as f32 / PHOTO_H as f32;
        for x in 0..PHOTO_W {
            let fx = x as f32 / PHOTO_W as f32;
            let dx = fx - 0.68;
            let dy = fy - 0.28;
            let sun = (1.0 - (dx * dx + dy * dy).sqrt() * 3.2).max(0.0);
            let hills = if fy > 0.62 {
                ((fx * 26.0).sin() * 0.5 + 0.5) * (fy - 0.62) * 2.4
            } else {
                0.0
            };
            let texture = (fx * 37.0).sin() * (fy * 41.0).cos() * 9.0
                + (fx * 160.0).sin() * (fy * 140.0).cos() * 5.0
                + (fx * 520.0).sin() * 3.0
                + (fy * 610.0).cos() * 3.0;
            let r =
                (30.0 + 110.0 * fy + 190.0 * sun + 60.0 * hills + texture).clamp(0.0, 255.0) as u8;
            let g =
                (70.0 + 90.0 * fy + 150.0 * sun + 90.0 * hills + texture).clamp(0.0, 255.0) as u8;
            let b = (150.0 - 70.0 * fy + 90.0 * sun + 40.0 * hills + texture * 0.8)
                .clamp(0.0, 255.0) as u8;
            canvas.put_pixel(x, y, Rgba([r, g, b, 255]));
        }
    }
    canvas
}

/// A 1440x900 UI screenshot: header, sidebar, rows of text-like bars, and coloured buttons.
fn screenshot() -> RgbaImage {
    let mut canvas = RgbaImage::from_pixel(SCREEN_W, SCREEN_H, Rgba([250, 250, 252, 255]));
    fill_rect(&mut canvas, 0, 0, SCREEN_W, 64, Rgba([32, 78, 160, 255]));
    fill_rect(
        &mut canvas,
        0,
        64,
        220,
        SCREEN_H - 64,
        Rgba([238, 240, 245, 255]),
    );
    fill_rect(
        &mut canvas,
        220,
        64,
        1,
        SCREEN_H - 64,
        Rgba([210, 214, 222, 255]),
    );
    for row in 0..12 {
        let y = 96 + row * 44;
        fill_rect(
            &mut canvas,
            24,
            y,
            172,
            18,
            Rgba([120 + row as u8 * 4, 128, 150, 255]),
        );
    }
    for card in 0..6 {
        let y = 100 + card * 120;
        fill_rect(&mut canvas, 256, y, 260, 22, Rgba([40, 44, 52, 255]));
        for line in 0..3 {
            let ly = y + 40 + line * 20;
            fill_rect(
                &mut canvas,
                256,
                ly,
                900 - line * 120,
                12,
                Rgba([90, 96, 108, 255]),
            );
        }
        let button = if card % 2 == 0 {
            Rgba([52, 132, 228, 255])
        } else {
            Rgba([46, 168, 112, 255])
        };
        fill_rect(&mut canvas, 256, y + 100, 120, 16, button);
    }
    canvas
}

/// A 512x512 transparent icon: a soft drop shadow under a gradient disc.
fn icon() -> RgbaImage {
    let mut canvas = RgbaImage::new(ICON_SIZE, ICON_SIZE);
    let centre = ICON_SIZE as f32 / 2.0;
    let radius = 180.0;
    for y in 0..ICON_SIZE {
        let fy = y as f32 + 0.5;
        for x in 0..ICON_SIZE {
            let fx = x as f32 + 0.5;
            let shadow_d = ((fx - centre - 18.0).powi(2) + (fy - centre - 22.0).powi(2)).sqrt();
            let shadow_alpha = ((radius + 26.0 - shadow_d) / 26.0).clamp(0.0, 1.0) * 90.0;
            let mut color = Rgba([0, 0, 0, shadow_alpha as u8]);
            let d = ((fx - centre).powi(2) + (fy - centre).powi(2)).sqrt();
            if d <= radius {
                let cov = (radius - d + 1.0).clamp(0.0, 1.0);
                let t = fy / ICON_SIZE as f32;
                color = Rgba([
                    (40.0 + 180.0 * t) as u8,
                    (120.0 + 60.0 * (1.0 - t)) as u8,
                    (230.0 - 100.0 * t) as u8,
                    (cov * 255.0) as u8,
                ]);
            }
            canvas.put_pixel(x, y, color);
        }
    }
    canvas
}

fn fill_rect(canvas: &mut RgbaImage, x: u32, y: u32, w: u32, h: u32, color: Rgba<u8>) {
    let (cw, ch) = canvas.dimensions();
    for py in y..(y + h).min(ch) {
        for px in x..(x + w).min(cw) {
            canvas.put_pixel(px, py, color);
        }
    }
}

/// Alpha-composites `image` onto an opaque white background.
fn composite_white(image: &RgbaImage) -> RgbaImage {
    let mut out = RgbaImage::new(image.width(), image.height());
    for (dst, src) in out.pixels_mut().zip(image.pixels()) {
        let a = u16::from(src[3]);
        let inv = 255 - a;
        let blend =
            |channel: u8| -> u8 { ((u16::from(channel) * a + 255 * inv + 127) / 255) as u8 };
        *dst = Rgba([blend(src[0]), blend(src[1]), blend(src[2]), 255]);
    }
    out
}

/// Decodes an encoded output for scoring. The pure `image` crate cannot decode AVIF, so the
/// optional libvips driver is used for that case when the `vips` feature is enabled.
fn decode_for_score(encoded: &[u8]) -> Option<RgbaImage> {
    if let Ok(decoded) = image::load_from_memory(encoded) {
        return Some(decoded.to_rgba8());
    }
    #[cfg(feature = "vips")]
    {
        if let Ok(driver) = VipsDriver::shared()
            && let Ok(decoded) = driver.decode(encoded, u64::MAX)
        {
            return Some(decoded.rgba);
        }
    }
    None
}

/// SSIMULACRA2 of the decoded `encoded` bytes against `source`; `NaN` when it cannot be scored.
fn score(source: &RgbaImage, encoded: &[u8]) -> f64 {
    let Some(decoded) = decode_for_score(encoded) else {
        return f64::NAN;
    };
    if decoded.dimensions() != source.dimensions() {
        return f64::NAN;
    }
    let source = composite_white(source);
    let decoded = composite_white(&decoded);
    let (w, h) = source.dimensions();
    let Ok(src_view) = PixelView::new(
        source.as_raw(),
        w,
        h,
        w as usize * 4,
        PixelFormat::RGBA8_SRGB,
    ) else {
        return f64::NAN;
    };
    let Ok(out_view) = PixelView::new(
        decoded.as_raw(),
        w,
        h,
        w as usize * 4,
        PixelFormat::RGBA8_SRGB,
    ) else {
        return f64::NAN;
    };
    compute_ssimulacra2(&src_view, &out_view).unwrap_or(f64::NAN)
}

fn emit(image: &str, variant: &str, source: &RgbaImage, bytes: &[u8]) {
    let kb = bytes.len() as f64 / 1024.0;
    let quality = score(source, bytes);
    if quality.is_finite() {
        println!("| {image} | {variant} | {kb:.1} | {quality:.1} |");
    } else {
        println!("| {image} | {variant} | {kb:.1} | n/a |");
    }
}

fn main() {
    if !cfg!(feature = "webp-lossy") {
        println!(
            "note: built without `webp-lossy`; the WebP and q=auto* rows are lossless. Re-run with \
             `--features \"webp-lossy vips\"`."
        );
    }
    if !cfg!(feature = "vips") {
        println!(
            "note: built without `vips`; the AVIF quality is n/a because the pure image crate \
             cannot decode AVIF. Add the `vips` feature to score it."
        );
    }
    println!("| Image | Variant | Size (KB) | SSIMULACRA2 |");
    println!("| --- | --- | ---: | ---: |");

    let corpus: [(&str, RgbaImage); 3] = [
        ("6 MP photo", photo()),
        ("UI screenshot", screenshot()),
        ("transparent icon", icon()),
    ];

    for (name, rgba) in corpus {
        let image = Image::from_rgba(rgba.clone(), Format::Png);

        let lossless = image.encode(Format::Png, 100).expect("lossless png");
        emit(name, "PNG lossless", &rgba, &lossless);

        let png80 = image.encode(Format::Png, 80).expect("png q80");
        emit(name, "PNG q=80", &rgba, &png80);

        for (format, label) in [
            (Format::Jpeg, "JPEG q=85"),
            (Format::Webp, "WebP q=85"),
            (Format::Avif, "AVIF q=85"),
        ] {
            let bytes = image.encode(format, 85).expect("fixed quality encode");
            emit(name, label, &rgba, &bytes);
        }

        for (auto, label) in [
            (AutoQuality::Eco, "WebP q=auto:eco"),
            (AutoQuality::Standard, "WebP q=auto"),
            (AutoQuality::Best, "WebP q=auto:best"),
        ] {
            let bytes = image
                .encode_auto(Format::Webp, auto, true)
                .expect("auto quality encode");
            emit(name, label, &rgba, &bytes);
        }
    }
}
