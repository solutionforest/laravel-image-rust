//! Reproducible micro-benchmark for the fluent pipeline of `solutionforest-laravel-image`.
//!
//! Run with:
//!
//! ```sh
//! cargo run --release --example bench
//! ```
//!
//! The benchmark synthesises a deterministic 3000x2000 photo-like source, encodes it to a
//! high-quality JPEG once, then measures real decode -> transform -> encode pipelines that match
//! what the signed `/img` route executes for a cache miss.

#![allow(
    clippy::print_stdout,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::similar_names,
    clippy::items_after_statements,
    clippy::unreadable_literal,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]

use std::hint::black_box;
use std::time::Instant;

use image::{ImageEncoder, Rgba, RgbaImage};
use laravel_image::{Filter, Format, Image, Position};

const SOURCE_W: u32 = 3000;
const SOURCE_H: u32 = 2000;

fn synthetic_rgba() -> RgbaImage {
    let mut canvas = RgbaImage::new(SOURCE_W, SOURCE_H);
    let mut state: u32 = 0x1234_5678;
    for y in 0..SOURCE_H {
        for x in 0..SOURCE_W {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let noise = (state >> 24) as u8 & 0x1f;
            let r = ((x * 255 / SOURCE_W) as u8).saturating_add(noise);
            let g = ((y * 255 / SOURCE_H) as u8).saturating_add(noise / 2);
            let b = (((x + y) * 255 / (SOURCE_W + SOURCE_H)) as u8).saturating_add(noise);
            canvas.put_pixel(x, y, Rgba([r, g, b, 255]));
        }
    }
    canvas
}

fn synthetic_source() -> Vec<u8> {
    Image::from_rgba(synthetic_rgba(), Format::Jpeg)
        .to_jpg()
        .quality(90)
        .to_bytes()
        .expect("encode synthetic source")
}

/// A small recognizable ICC profile; the codec treats it as opaque bytes.
fn synthetic_icc() -> Vec<u8> {
    let mut profile = b"SFICC\x00\x00\x00\x04".to_vec();
    profile.extend((0u8..=127).cycle().take(600));
    profile
}

/// Re-encodes the synthetic canvas as a JPEG carrying an ICC profile, to exercise the
/// AHL-702 colour-profile path (read on decode, re-embedded on encode).
fn jpeg_with_icc(rgba: &RgbaImage, icc: Vec<u8>) -> Vec<u8> {
    let rgb = image::DynamicImage::ImageRgba8(rgba.clone()).to_rgb8();
    let mut out = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 90);
    encoder.set_icc_profile(icc).expect("icc profile accepted");
    encoder.encode_image(&rgb).expect("encode jpeg with icc");
    out
}

fn measure<F>(name: &str, iterations: u32, mut run: F) -> f64
where
    F: FnMut(),
{
    for _ in 0..3 {
        run();
    }
    let start = Instant::now();
    for _ in 0..iterations {
        run();
    }
    let elapsed = start.elapsed();
    let per_op_ms = elapsed.as_secs_f64() * 1000.0 / f64::from(iterations);
    let ops_per_sec = 1000.0 / per_op_ms;
    println!("{name:<34} {iterations:>5} {per_op_ms:>10.2} {ops_per_sec:>12.1}");
    per_op_ms
}

/// Same-language baseline: the plain `image` crate (`imageops::resize` + JPEG encode) doing the
/// same cover-crop-to-400x400 and JPEG q82 work as the crate under test.
fn image_crate_cover_jpeg(source: &[u8], dst: u32, quality: u8) -> Vec<u8> {
    let decoded = image::load_from_memory(source).unwrap().to_rgba8();
    let (src_w, src_h) = decoded.dimensions();

    let scale = f64::max(
        f64::from(dst) / f64::from(src_w),
        f64::from(dst) / f64::from(src_h),
    );
    let scaled_w = ((f64::from(src_w) * scale).round() as u32).max(dst);
    let scaled_h = ((f64::from(src_h) * scale).round() as u32).max(dst);

    let resized = image::imageops::resize(
        &decoded,
        scaled_w,
        scaled_h,
        image::imageops::FilterType::Lanczos3,
    );
    let x = (scaled_w - dst) / 2;
    let y = (scaled_h - dst) / 2;
    let cropped = image::imageops::crop_imm(&resized, x, y, dst, dst).to_image();

    let mut out = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality);
    encoder.encode_image(&cropped).unwrap();
    out
}

fn main() {
    let source = synthetic_source();
    let source_mb = source.len() as f64 / (1024.0 * 1024.0);
    println!(
        "Source: {SOURCE_W}x{SOURCE_H} JPEG, {source_mb:.2} MiB ({} bytes)",
        source.len()
    );
    println!(
        "{:<34} {:>5} {:>10} {:>12}",
        "scenario", "iters", "ms/op", "ops/sec"
    );

    measure("decode only", 40, || {
        let image = Image::from_bytes(black_box(&source)).unwrap();
        black_box(image.dimensions());
    });

    let ours_jpeg_ms = measure("cover 400x400 -> JPEG q82", 30, || {
        let bytes = Image::from_bytes(black_box(&source))
            .unwrap()
            .cover(400, 400)
            .to_jpg()
            .quality(82)
            .to_bytes()
            .unwrap();
        black_box(bytes.len());
    });

    // Route-shaped cold path: the signed /img route knows the target size before decoding and
    // passes it as a hint so the JPEG decoder can shrink-on-load.
    let hinted_jpeg_ms = measure("cover 400x400 -> JPEG q82 (hinted)", 40, || {
        let bytes =
            Image::from_bytes_with_limit_and_hint(black_box(&source), u64::MAX, Some((400, 400)))
                .unwrap()
                .cover(400, 400)
                .to_jpg()
                .quality(82)
                .to_bytes()
                .unwrap();
        black_box(bytes.len());
    });

    measure("cover 400x400 -> WebP q82", 20, || {
        let bytes = Image::from_bytes(black_box(&source))
            .unwrap()
            .cover(400, 400)
            .to_webp()
            .quality(82)
            .to_bytes()
            .unwrap();
        black_box(bytes.len());
    });

    // AHL-702 colour-profile path: same route-shaped cover, but the source carries an ICC
    // profile that must be read on decode and re-embedded in the JPEG output.
    let icc_source = jpeg_with_icc(&synthetic_rgba(), synthetic_icc());
    measure("cover 400x400 -> JPEG q82 (ICC)", 40, || {
        let bytes = Image::from_bytes_with_limit_and_hint(
            black_box(&icc_source),
            u64::MAX,
            Some((400, 400)),
        )
        .unwrap()
        .cover(400, 400)
        .to_jpg()
        .quality(82)
        .to_bytes()
        .unwrap();
        black_box(bytes.len());
    });

    measure("cover 400x400 -> AVIF q82", 5, || {
        let bytes =
            Image::from_bytes_with_limit_and_hint(black_box(&source), u64::MAX, Some((400, 400)))
                .unwrap()
                .cover(400, 400)
                .to_avif()
                .quality(82)
                .to_bytes()
                .unwrap();
        black_box(bytes.len());
    });

    measure("cover 400x400 + sharpen/contrast", 15, || {
        let bytes = Image::from_bytes(black_box(&source))
            .unwrap()
            .cover_at(400, 400, Position::focal(0.5, 0.3))
            .sharpen(15)
            .contrast(10)
            .filter(Filter::Warm)
            .to_webp()
            .quality(82)
            .to_bytes()
            .unwrap();
        black_box(bytes.len());
    });

    measure("thumbnail 200x200 -> WebP q80", 40, || {
        let bytes = Image::from_bytes(black_box(&source))
            .unwrap()
            .cover(200, 200)
            .to_webp()
            .quality(80)
            .to_bytes()
            .unwrap();
        black_box(bytes.len());
    });

    #[cfg(feature = "vips")]
    bench_vips(&source);

    println!();
    println!("Same-language comparison (decode + cover 400x400 -> JPEG q82):");
    let baseline_ms = measure("plain image crate (imageops)", 30, || {
        black_box(image_crate_cover_jpeg(&source, 400, 82).len());
    });
    println!(
        "this crate {ours_jpeg_ms:.2} ms vs image crate {baseline_ms:.2} ms -> {:.2}x faster",
        baseline_ms / ours_jpeg_ms
    );
    println!(
        "this crate hinted (shrink-on-load) {hinted_jpeg_ms:.2} ms -> {:.2}x faster than image crate",
        baseline_ms / hinted_jpeg_ms
    );
}

/// Optional libvips driver rows (`cargo run --release --example bench --features vips`).
#[cfg(feature = "vips")]
fn bench_vips(source: &[u8]) {
    use std::sync::Arc;

    use laravel_image::{Image as VipsImageSource, ImageDriver, VipsDriver};

    let driver: Arc<dyn ImageDriver> = VipsDriver::shared().expect("initialise libvips");
    println!();
    println!("libvips driver (IMAGE_DRIVER=vips, features = [\"vips\"]):");

    measure("vips decode only", 40, || {
        let image = VipsImageSource::from_bytes_with_limit_and_hint_and_driver(
            black_box(source),
            u64::MAX,
            None,
            Arc::clone(&driver),
        )
        .expect("vips decode");
        black_box(image.dimensions());
    });

    measure("vips cover 400x400 -> JPEG q82", 40, || {
        let bytes = VipsImageSource::from_bytes_with_limit_and_hint_and_driver(
            black_box(source),
            u64::MAX,
            Some((400, 400)),
            Arc::clone(&driver),
        )
        .expect("vips decode")
        .cover(400, 400)
        .to_jpg()
        .quality(82)
        .to_bytes()
        .expect("vips jpeg");
        black_box(bytes.len());
    });

    measure("vips cover 400x400 -> WebP q82", 20, || {
        let bytes = VipsImageSource::from_bytes_with_limit_and_hint_and_driver(
            black_box(source),
            u64::MAX,
            Some((400, 400)),
            Arc::clone(&driver),
        )
        .expect("vips decode")
        .cover(400, 400)
        .to_webp()
        .quality(82)
        .to_bytes()
        .expect("vips webp");
        black_box(bytes.len());
    });

    measure("vips cover 400x400 -> AVIF q82", 5, || {
        let bytes = VipsImageSource::from_bytes_with_limit_and_hint_and_driver(
            black_box(source),
            u64::MAX,
            Some((400, 400)),
            Arc::clone(&driver),
        )
        .expect("vips decode")
        .cover(400, 400)
        .to_avif()
        .quality(82)
        .to_bytes()
        .expect("vips avif");
        black_box(bytes.len());
    });
}
