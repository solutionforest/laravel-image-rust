//! Unit & integration tests for the TinyPNG/Cloudflare parity features:
//! `q=auto*`, MIT palette PNG, `pos=smart`, `trim`, `Cache-Tag` headers, and `ThumbHash`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::suboptimal_flops)]

use image::{Rgba, RgbaImage};
use laravel::http::IntoResponse;
use laravel_image::{AutoQuality, Format, Image, ImageResponse, Position};

fn noise_image(width: u32, height: u32) -> RgbaImage {
    let mut img = RgbaImage::new(width, height);
    let mut seed: u32 = 0x1234_5678;
    for y in 0..height {
        for x in 0..width {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let r = (seed >> 16) as u8;
            let g = (seed >> 8) as u8;
            let b = seed as u8;
            // Right half transparent to exercise palette alpha.
            let a = if x < width / 2 { 255 } else { 0 };
            img.put_pixel(x, y, Rgba([r, g, b, a]));
        }
    }
    img
}

#[test]
fn auto_quality_produces_decodable_output_for_every_tier() {
    let image = Image::from_rgba(noise_image(96, 96), Format::Png);
    for tier in [AutoQuality::Eco, AutoQuality::Standard, AutoQuality::Best] {
        let encoded = image.encode_auto(Format::Jpeg, tier, true).unwrap();
        assert!(!encoded.is_empty(), "{tier:?} produced no bytes");
        let decoded = image::load_from_memory_with_format(&encoded, image::ImageFormat::Jpeg)
            .expect("auto-quality JPEG must decode");
        assert_eq!(decoded.width(), 96);
        assert_eq!(decoded.height(), 96);
    }
}

#[test]
fn quantized_png_is_smaller_and_preserves_transparency() {
    let source = noise_image(128, 128);
    let image = Image::from_rgba(source, Format::Png);
    let lossless = image.encode(Format::Png, 100).unwrap();
    let quantized = image.encode(Format::Png, 80).unwrap();
    assert!(
        quantized.len() < lossless.len(),
        "quantized PNG ({} B) should beat lossless ({} B)",
        quantized.len(),
        lossless.len()
    );
    let decoded = image::load_from_memory_with_format(&quantized, image::ImageFormat::Png)
        .expect("quantized PNG must decode");
    assert_eq!(decoded.width(), 128);
    let decoded = decoded.to_rgba8();
    assert_eq!(decoded.get_pixel(10, 10).0[3], 255);
    assert_eq!(decoded.get_pixel(120, 10).0[3], 0);
}

#[test]
fn smart_cover_and_trim_change_geometry() {
    let image = Image::create_with_color(80, 80, laravel_image::Color::rgb(255, 255, 255));
    let cropped = image.cover_at(40, 40, Position::Smart);
    assert_eq!((cropped.width(), cropped.height()), (40, 40));

    // White canvas with a black 20x20 square in the middle: trimming should reduce to ~20x20.
    let mut canvas = RgbaImage::from_pixel(100, 100, Rgba([255, 255, 255, 255]));
    for y in 40..60 {
        for x in 40..60 {
            canvas.put_pixel(x, y, Rgba([0, 0, 0, 255]));
        }
    }
    let trimmed = Image::from_rgba(canvas, Format::Png).trim(10);
    assert!(
        trimmed.width() <= 22 && trimmed.height() <= 22,
        "trim left {}x{}",
        trimmed.width(),
        trimmed.height()
    );
}

#[test]
fn thumbhash_round_trips_to_a_png_data_uri() {
    let image = Image::from_rgba(noise_image(64, 64), Format::Png);
    let hash = image.thumbhash();
    assert!(hash.len() >= 5);
    assert!(hash.len() <= 40, "ThumbHash too large: {}", hash.len());
    assert!(image.thumbhash_base64().len() >= 4);
    let uri = image.thumbhash_data_uri().unwrap();
    assert!(uri.starts_with("data:image/png;base64,"));
}

#[test]
fn cache_tags_emit_on_image_response() {
    let response = ImageResponse::new(vec![1, 2, 3], Format::Png)
        .with_cache_tags(Some("img,img:deadbeef"))
        .into_response();
    assert_eq!(
        response.headers().get("cache-tag").unwrap(),
        "img,img:deadbeef"
    );
    assert_eq!(
        response.headers().get("surrogate-key").unwrap(),
        "img,img:deadbeef"
    );
}

/// Smooth value noise in `-0.5..0.5` with the given cell size.
fn value_noise(mut seed: u32, width: u32, height: u32, cell: u32) -> Vec<f64> {
    let (gw, gh) = (width / cell + 2, height / cell + 2);
    let grid: Vec<f64> = (0..gw * gh)
        .map(|_| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            f64::from((seed >> 16) & 0xffff) / 65_535.0 - 0.5
        })
        .collect();
    let mut out = Vec::with_capacity((width * height) as usize);
    for y in 0..height {
        for x in 0..width {
            let (gx, gy) = (
                f64::from(x) / f64::from(cell),
                f64::from(y) / f64::from(cell),
            );
            let (ix, iy) = (gx as u32, gy as u32);
            let (mut tx, mut ty) = (gx - f64::from(ix), gy - f64::from(iy));
            tx = tx * tx * (3.0 - 2.0 * tx);
            ty = ty * ty * (3.0 - 2.0 * ty);
            let at = |x: u32, y: u32| grid[(y * gw + x) as usize];
            let a = at(ix, iy) * (1.0 - tx) + at(ix + 1, iy) * tx;
            let b = at(ix, iy + 1) * (1.0 - tx) + at(ix + 1, iy + 1) * tx;
            out.push(a * (1.0 - ty) + b * ty);
        }
    }
    out
}

/// A deterministic image with a natural 1/f-style spectrum and a hard edge.
fn photo_like(width: u32, height: u32) -> RgbaImage {
    let channels: Vec<Vec<f64>> = (0..3_u32)
        .map(|c| {
            let mut acc = vec![0.0; (width * height) as usize];
            let (mut amp, mut cell, mut octave) = (160.0, 128, 0_u32);
            while cell >= 1 {
                let noise = value_noise(c * 97 + octave * 13 + 1, width, height, cell);
                for (slot, n) in acc.iter_mut().zip(noise) {
                    *slot += n * amp;
                }
                amp *= 0.55;
                cell /= 2;
                octave += 1;
            }
            acc
        })
        .collect();
    let clamp = |v: f64| v.clamp(0.0, 255.0) as u8;
    RgbaImage::from_fn(width, height, |x, y| {
        let i = (y * width + x) as usize;
        let (dx, dy) = (
            i64::from(x) - i64::from(width / 3),
            i64::from(y) - i64::from(height / 2),
        );
        let edge = if dx * dx + dy * dy < i64::from(height / 4).pow(2) {
            50.0
        } else {
            0.0
        };
        Rgba([
            clamp(128.0 + channels[0][i] + edge),
            clamp(120.0 + channels[1][i] - edge),
            clamp(100.0 + channels[2][i]),
            255,
        ])
    })
}

#[test]
fn auto_quality_tiers_are_ordered_and_beat_fixed_q85() {
    let image = Image::from_rgba(photo_like(512, 384), Format::Jpeg);
    let fixed = image.encode(Format::Jpeg, 85).unwrap().len();
    let eco = image
        .encode_auto(Format::Jpeg, AutoQuality::Eco, true)
        .unwrap()
        .len();
    let standard = image
        .encode_auto(Format::Jpeg, AutoQuality::Standard, true)
        .unwrap()
        .len();
    let best = image
        .encode_auto(Format::Jpeg, AutoQuality::Best, true)
        .unwrap()
        .len();
    eprintln!("eco={eco} auto={standard} best={best} q85={fixed}");
    assert!(
        eco <= standard && standard <= best,
        "tiers out of order: eco={eco} auto={standard} best={best}"
    );
    assert!(
        eco < best,
        "eco and best must differ: eco={eco} best={best}"
    );
    assert!(
        standard < fixed,
        "q=auto ({standard} B) must beat fixed q=85 ({fixed} B)"
    );
}

#[test]
fn png_stays_lossless_until_quality_is_set() {
    let is_indexed = |bytes: &[u8]| {
        let decoder = png::Decoder::new(std::io::Cursor::new(bytes.to_vec()));
        let reader = decoder.read_info().unwrap();
        reader.info().color_type == png::ColorType::Indexed
    };
    let source = photo_like(64, 64);
    let by_default = Image::from_rgba(source.clone(), Format::Png)
        .to_bytes()
        .unwrap();
    assert!(
        !is_indexed(&by_default),
        "PNG without an explicit quality must stay lossless"
    );
    let explicit = Image::from_rgba(source, Format::Png)
        .quality(80)
        .to_bytes()
        .unwrap();
    assert!(
        is_indexed(&explicit),
        "PNG with quality(80) must be palette-quantized"
    );
}

/// A 256×256 UI icon: anti-aliased gradient disc with a soft drop shadow on a
/// transparent background, plus a flat toolbar strip.
fn ui_icon() -> RgbaImage {
    RgbaImage::from_fn(256, 256, |x, y| {
        let (fx, fy) = (f64::from(x) + 0.5, f64::from(y) + 0.5);
        let mut px = [0_u8; 4];
        let shadow = (fx - 134.0).hypot(fy - 136.0) - 96.0;
        if shadow < 12.0 {
            px[3] = (((12.0 - shadow) / 12.0).clamp(0.0, 1.0) * 90.0) as u8;
        }
        let disc = (fx - 128.0).hypot(fy - 128.0) - 96.0;
        if disc < 1.0 {
            let coverage = (1.0 - disc).clamp(0.0, 1.0);
            let t = fy / 256.0;
            px = [
                (40.0 + 180.0 * t) as u8,
                (120.0 + 60.0 * (1.0 - t)) as u8,
                (230.0 - 100.0 * t) as u8,
                (coverage * 255.0 + (1.0 - coverage) * f64::from(px[3])) as u8,
            ];
        }
        if (200..224).contains(&y) && (32..224).contains(&x) {
            px = [245, 245, 250, 255];
        }
        Rgba(px)
    })
}

#[test]
fn quantized_png_halves_a_ui_icon_and_keeps_transparency() {
    let image = Image::from_rgba(ui_icon(), Format::Png);
    let lossless = image.encode(Format::Png, 100).unwrap();
    let quantized = image.encode(Format::Png, 80).unwrap();
    assert!(
        quantized.len() * 2 <= lossless.len(),
        "q=80 PNG ({} B) must be at most half of lossless ({} B)",
        quantized.len(),
        lossless.len()
    );
    let decoded = image::load_from_memory_with_format(&quantized, image::ImageFormat::Png)
        .unwrap()
        .to_rgba8();
    assert_eq!(decoded.get_pixel(2, 2).0[3], 0);
    assert_eq!(decoded.get_pixel(128, 128).0[3], 255);
}
