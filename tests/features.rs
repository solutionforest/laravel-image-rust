//! Unit & integration tests for the TinyPNG/Cloudflare parity features:
//! `q=auto*`, MIT palette PNG, `pos=smart`, `trim`, `Cache-Tag` headers, and `ThumbHash`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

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
