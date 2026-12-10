//! Conformance tests: one shared table run against both the pure and the libvips driver.
//!
//! These tests only exist when the crate is built with `--features vips`; the pure driver is the
//! reference implementation. Pixels need not match byte for byte (different codecs), so every
//! comparison requires PSNR >= 35 dB, as specified in AHL-707.
#![cfg(feature = "vips")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::Cursor;
use std::sync::Arc;

use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, ImageDecoder, ImageEncoder, ImageReader, RgbaImage};
use laravel::Application;
use laravel::storage::{self, Bytes};
use laravel::testing::prelude::*;
use laravel_image::{
    Color, DriverKind, Fit, Format, Image, ImageConfig, ImageDriver, ImageServiceProvider,
    Position, PureRustDriver, Transform, VipsDriver,
};

const MIN_PSNR: f64 = 35.0;
const TEST_KEY: &str = "base64:solutionforest-test-key-32-bytes";

fn drivers() -> (Arc<dyn ImageDriver>, Arc<dyn ImageDriver>) {
    let pure: Arc<dyn ImageDriver> = Arc::new(PureRustDriver);
    let vips: Arc<dyn ImageDriver> = VipsDriver::shared().expect("libvips available");
    (pure, vips)
}

fn gradient(width: u32, height: u32) -> RgbaImage {
    let mut state: u32 = 0x9e37_79b9;
    RgbaImage::from_fn(width, height, |x, y| {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let noise = (state >> 25).to_le_bytes()[0];
        let r = ((x * 255 / width) as u8).saturating_add(noise & 0x1f);
        let g = ((y * 255 / height) as u8).saturating_add(noise & 0x0f);
        let b = (((x + y) * 255 / (width + height)) as u8).saturating_add(noise & 0x1f);
        image::Rgba([r, g, b, 255])
    })
}

fn psnr(expected: &RgbaImage, actual: &RgbaImage) -> f64 {
    assert_eq!(
        expected.dimensions(),
        actual.dimensions(),
        "dimension mismatch"
    );
    let mut squared = 0.0_f64;
    for (a, b) in expected.pixels().zip(actual.pixels()) {
        for channel in 0..3 {
            let delta = f64::from(a[channel]) - f64::from(b[channel]);
            squared = delta.mul_add(delta, squared);
        }
    }
    let mse = squared / (f64::from(expected.width() * expected.height()) * 3.0);
    if mse == 0.0 {
        f64::INFINITY
    } else {
        10.0 * (255.0_f64 * 255.0 / mse).log10()
    }
}

fn decode_rgba(bytes: &[u8]) -> RgbaImage {
    image::load_from_memory(bytes)
        .expect("decode output")
        .to_rgba8()
}

fn raw_icc(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut decoder = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?
        .into_decoder()
        .ok()?;
    decoder.icc_profile().ok().flatten()
}

/// A solid-black border around a clearly different inner gradient, for trim conformance.
fn bordered_rgba(width: u32, height: u32, border: u32) -> RgbaImage {
    let mut img = RgbaImage::from_pixel(width, height, image::Rgba([0, 0, 0, 255]));
    let inner_w = width - border * 2;
    let inner_h = height - border * 2;
    for y in border..height - border {
        for x in border..width - border {
            let r = u8::try_from((x - border) * 255 / inner_w.max(1)).unwrap_or(255);
            let g = u8::try_from((y - border) * 255 / inner_h.max(1)).unwrap_or(255);
            img.put_pixel(x, y, image::Rgba([r.max(60), g.max(60), 200, 255]));
        }
    }
    img
}

/// Encodes a reference PNG through the pure driver.
fn source_png(rgba: &RgbaImage) -> Vec<u8> {
    PureRustDriver
        .encode(rgba, Format::Png, 100)
        .expect("encode source png")
}

/// Encodes a reference JPEG through the pure driver.
fn source_jpeg(rgba: &RgbaImage) -> Vec<u8> {
    PureRustDriver
        .encode(rgba, Format::Jpeg, 90)
        .expect("encode source jpeg")
}

fn jpeg_with_icc(rgba: &RgbaImage, icc: &[u8]) -> Vec<u8> {
    let rgb = DynamicImage::ImageRgba8(rgba.clone()).to_rgb8();
    let mut out = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut out, 90);
    encoder.set_icc_profile(icc.to_vec()).expect("icc accepted");
    encoder.encode_image(&rgb).expect("encode jpeg with icc");
    out
}

/// Injects a minimal big-endian TIFF APP1 segment carrying only the EXIF Orientation tag.
fn inject_exif_orientation(jpeg: &[u8], orient: u16) -> Vec<u8> {
    let mut tiff = Vec::new();
    tiff.extend_from_slice(b"MM");
    tiff.extend_from_slice(&42u16.to_be_bytes());
    tiff.extend_from_slice(&8u32.to_be_bytes());
    tiff.extend_from_slice(&1u16.to_be_bytes());
    tiff.extend_from_slice(&0x0112u16.to_be_bytes());
    tiff.extend_from_slice(&3u16.to_be_bytes());
    tiff.extend_from_slice(&1u32.to_be_bytes());
    tiff.extend_from_slice(&orient.to_be_bytes());
    tiff.extend_from_slice(&0u16.to_be_bytes());
    tiff.extend_from_slice(&0u32.to_be_bytes());

    let mut payload = Vec::new();
    payload.extend_from_slice(b"Exif\x00\x00");
    payload.extend_from_slice(&tiff);

    let mut out = Vec::new();
    out.extend_from_slice(&jpeg[..2]);
    out.extend_from_slice(&[0xFF, 0xE1]);
    out.extend_from_slice(&u16::try_from(payload.len() + 2).unwrap().to_be_bytes());
    out.extend_from_slice(&payload);
    out.extend_from_slice(&jpeg[2..]);
    out
}

/// Injects a minimal APP1 EXIF segment carrying a `GPSInfo` pointer (so "GPS" appears in the bytes).
fn jpeg_with_exif_gps(jpeg: &[u8]) -> Vec<u8> {
    let mut tiff = Vec::new();
    tiff.extend_from_slice(b"MM");
    tiff.extend_from_slice(&42u16.to_be_bytes());
    tiff.extend_from_slice(&8u32.to_be_bytes());
    tiff.extend_from_slice(&1u16.to_be_bytes());
    tiff.extend_from_slice(&0x8825u16.to_be_bytes());
    tiff.extend_from_slice(&4u16.to_be_bytes());
    tiff.extend_from_slice(&1u32.to_be_bytes());
    tiff.extend_from_slice(&0u32.to_be_bytes());
    tiff.extend_from_slice(&0u32.to_be_bytes());

    let mut payload = Vec::new();
    payload.extend_from_slice(b"Exif\x00\x00");
    payload.extend_from_slice(&tiff);

    let mut out = Vec::new();
    out.extend_from_slice(&jpeg[..2]);
    out.extend_from_slice(&[0xFF, 0xE1]);
    out.extend_from_slice(&u16::try_from(payload.len() + 2).unwrap().to_be_bytes());
    out.extend_from_slice(&payload);
    out.extend_from_slice(&jpeg[2..]);
    out
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

#[test]
fn dimensions_match_the_pure_driver() {
    let (pure, vips) = drivers();
    let rgba = gradient(320, 240);
    for (format, bytes) in [
        (Format::Png, source_png(&rgba)),
        (Format::Jpeg, source_jpeg(&rgba)),
        (
            Format::Webp,
            pure.encode(&rgba, Format::Webp, 90).expect("webp"),
        ),
    ] {
        assert_eq!(
            vips.dimensions(&bytes).expect("vips dims"),
            pure.dimensions(&bytes).expect("pure dims"),
            "dimensions for {format}"
        );
    }
}

#[test]
fn decode_matches_the_pure_driver() {
    let (pure, vips) = drivers();
    let rgba = gradient(320, 240);
    for (format, bytes) in [
        (Format::Png, source_png(&rgba)),
        (Format::Jpeg, source_jpeg(&rgba)),
        (
            Format::Webp,
            pure.encode(&rgba, Format::Webp, 90).expect("webp"),
        ),
    ] {
        let expected = pure.decode(&bytes, u64::MAX).expect("pure decode");
        let actual = vips.decode(&bytes, u64::MAX).expect("vips decode");
        assert_eq!(actual.format, format);
        let score = psnr(&expected.rgba, &actual.rgba);
        assert!(score >= MIN_PSNR, "decode {format} PSNR {score:.2}");
    }
}

#[test]
fn pixel_limit_is_enforced_before_decoding() {
    let (_pure, vips) = drivers();
    let bytes = source_png(&gradient(200, 100));
    let error = vips.decode(&bytes, 1_000).expect_err("third least");
    assert!(
        matches!(
            error,
            laravel_image::Error::TooLarge {
                width: 200,
                height: 100,
                max_pixels: 1_000
            }
        ),
        "unexpected error: {error:?}"
    );
}

#[test]
fn exif_orientation_one_to_eight_is_applied() {
    let (pure, vips) = drivers();
    let jpeg = source_jpeg(&gradient(80, 40));
    for orient in 1..=8u16 {
        let bytes = inject_exif_orientation(&jpeg, orient);
        let expected = pure.decode(&bytes, u64::MAX).expect("pure decode");
        let actual = vips.decode(&bytes, u64::MAX).expect("vips decode");
        assert_eq!(
            actual.rgba.dimensions(),
            expected.rgba.dimensions(),
            "orientation {orient}"
        );
        let score = psnr(&expected.rgba, &actual.rgba);
        assert!(score >= MIN_PSNR, "orientation {orient} PSNR {score:.2}");
    }
}

#[test]
fn encode_roundtrips_match_the_pure_driver() {
    let (pure, vips) = drivers();
    let rgba = gradient(256, 192);
    // The pure `image` crate decodes JPEG/PNG/WebP but not AVIF, so AVIF is checked separately.
    for format in [Format::Jpeg, Format::Png, Format::Webp] {
        let expected = decode_rgba(&pure.encode(&rgba, format, 80).expect("pure encode"));
        let encoded = vips.encode(&rgba, format, 80).expect("vips encode");
        let actual = decode_rgba(&encoded);
        let score = psnr(&expected, &actual);
        assert!(
            score >= MIN_PSNR,
            "encode {format} PSNR {score:.2} (expected >= {MIN_PSNR})"
        );
    }
}

#[test]
fn avif_encode_via_libheif_roundtrips_through_libvips() {
    let (_pure, vips) = drivers();
    let rgba = gradient(256, 192);
    let encoded = vips.encode(&rgba, Format::Avif, 80).expect("avif encode");
    // libheif writes an ISO-BMFF container; verify the signature and that libvips can decode it.
    assert!(
        contains(&encoded[..encoded.len().min(32)], b"ftyp"),
        "AVIF box"
    );
    let decoded = vips.decode(&encoded, u64::MAX).expect("avif decode");
    let score = psnr(&rgba, &decoded.rgba);
    assert!(score >= 30.0, "AVIF roundtrip PSNR {score:.2}");
}

#[test]
fn icc_profiles_are_kept_or_stripped_and_metadata_removed() {
    let (_pure, vips) = drivers();
    let icc = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/DisplayP3.icc"
    ))
    .expect("read fixture");
    let source = jpeg_with_exif_gps(&jpeg_with_icc(&gradient(160, 120), &icc));

    let decoded = vips.decode(&source, u64::MAX).expect("decode with icc");
    assert_eq!(
        decoded.icc_profile.as_deref(),
        Some(icc.as_slice()),
        "source ICC captured"
    );

    for format in [Format::Jpeg, Format::Png, Format::Webp] {
        let kept = vips
            .encode_with_icc(&decoded.rgba, format, 82, Some(&icc))
            .expect("encode with icc");
        assert_eq!(
            raw_icc(&kept).as_deref(),
            Some(icc.as_slice()),
            "ICC must survive {format}"
        );
        assert!(
            !contains(&kept, b"Exif\x00\x00"),
            "EXIF stripped for {format}"
        );
        assert!(!contains(&kept, b"GPS"), "GPS stripped for {format}");

        let stripped = vips
            .encode_with_icc(&decoded.rgba, format, 82, None)
            .expect("encode without icc");
        assert!(
            raw_icc(&stripped).is_none(),
            "icc=strip must drop the profile for {format}"
        );
    }
}

#[test]
fn animated_webp_first_frame_matches_the_pure_driver() {
    let (pure, vips) = drivers();
    let bytes = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/animated.webp"
    ))
    .expect("read animated webp");
    let expected = pure.decode(&bytes, u64::MAX).expect("pure decode");
    let actual = vips.decode(&bytes, u64::MAX).expect("vips decode");
    assert_eq!(actual.rgba.dimensions(), expected.rgba.dimensions());
    let score = psnr(&expected.rgba, &actual.rgba);
    assert!(score >= MIN_PSNR, "animated first frame PSNR {score:.2}");
}

#[test]
fn non_srgb_negotiation_prefers_webp_over_avif() {
    // Shared negotiation rule (driver independent): a non-sRGB profile must not pick AVIF.
    let format = Format::negotiate_accept_with_icc(
        Some("image/avif,image/webp"),
        Format::Jpeg,
        laravel_image::SourceIcc::NonSrgb,
        true,
    );
    assert_eq!(format, Format::Webp);
    let format = Format::negotiate_accept_with_icc(
        Some("image/avif,image/webp"),
        Format::Jpeg,
        laravel_image::SourceIcc::NonSrgb,
        false,
    );
    assert_eq!(format, Format::Avif);
}

#[test]
fn vips_driver_serves_the_signed_route_end_to_end() {
    let app = Application::configure()
        .with_providers(|providers| {
            providers.add(ImageServiceProvider);
        })
        .with_config(|config, _| {
            config.app.key = Some(TEST_KEY.to_owned());
            let image = config.section_mut::<ImageConfig>();
            image.max_dimension = 1000;
            image.max_pixels = 1_000_000;
            image.driver = DriverKind::Vips;
        })
        .create();

    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    runtime.block_on(async {
        app.boot().await.expect("boot app with vips driver");
        let signed = app
            .scope(async || {
                let _fake = storage::fake("local");
                let seed = Image::create_with_color(400, 200, Color::rgb(50, 110, 210))
                    .to_png()
                    .to_bytes()
                    .expect("seed png");
                storage::disk("local")
                    .expect("local disk")
                    .put("photos/hero.png", Bytes::from(seed))
                    .await
                    .expect("put seed");
                let transform = Transform::new()
                    .width(120)
                    .height(120)
                    .fit(Fit::Cover)
                    .format(Format::Jpeg);
                laravel_image::url("photos/hero.png", &transform).expect("signed url")
            })
            .await;

        let response = app.get(&signed).await;
        response.assert_ok();
        assert_eq!(response.header("content-type"), Some("image/jpeg"));
        let etag = response.header("etag").expect("etag").to_owned();
        let cache_key = etag.trim_start_matches("W/").trim_matches('"').to_owned();
        let cache_file = format!(".image-cache/photos/hero.png/{cache_key}.jpg");
        app.scope(async || {
            let bytes = storage::disk("local")
                .expect("local disk")
                .get(&cache_file)
                .await
                .expect("read derivative");
            let decoded = Image::from_bytes(&bytes).expect("decode derivative with pure driver");
            assert_eq!(decoded.dimensions(), (120, 120));
        })
        .await;
    });
}

#[test]
fn jpeg_shrink_hint_matches_pure_and_respects_exif_orientation() {
    let (pure, vips) = drivers();
    let jpeg = source_jpeg(&gradient(800, 400));
    let rotated = inject_exif_orientation(&jpeg, 6);
    let target = Some((200, 100));

    let expected = pure
        .decode_with_hint(&rotated, u64::MAX, target)
        .expect("pure hinted decode");
    let actual = vips
        .decode_with_hint(&rotated, u64::MAX, target)
        .expect("vips hinted decode");

    assert_eq!(actual.rgba.dimensions(), expected.rgba.dimensions());
    assert!(
        actual.rgba.height() > actual.rgba.width(),
        "orientation 6 must swap axes"
    );
    let score = psnr(&expected.rgba, &actual.rgba);
    assert!(score >= MIN_PSNR, "hinted oriented PSNR {score:.2}");
}

#[test]
fn smart_crop_and_trim_use_libvips_and_keep_the_url_geometry() {
    let (pure, vips) = drivers();

    // pos=smart: both drivers produce exactly the requested cover geometry.
    let source = source_png(&gradient(320, 240));
    let pure_img = Image::from_bytes_with_limit_and_hint_and_driver(
        &source,
        u64::MAX,
        None,
        Arc::clone(&pure),
    )
    .expect("pure decode");
    let vips_img = Image::from_bytes_with_limit_and_hint_and_driver(
        &source,
        u64::MAX,
        None,
        Arc::clone(&vips),
    )
    .expect("vips decode");
    let pure_cover = pure_img.cover_at(200, 160, Position::Smart);
    let vips_cover = vips_img.cover_at(200, 160, Position::Smart);
    assert_eq!(pure_cover.dimensions(), (200, 160), "pure smart cover");
    assert_eq!(vips_cover.dimensions(), (200, 160), "vips smart cover");

    // trim: a 20 px solid border is removed by both drivers, leaving the inner content box.
    let bordered = source_png(&bordered_rgba(200, 160, 20));
    let pure_img = Image::from_bytes_with_limit_and_hint_and_driver(
        &bordered,
        u64::MAX,
        None,
        Arc::clone(&pure),
    )
    .expect("pure decode");
    let vips_img = Image::from_bytes_with_limit_and_hint_and_driver(
        &bordered,
        u64::MAX,
        None,
        Arc::clone(&vips),
    )
    .expect("vips decode");
    let pure_trim = pure_img.trim(10);
    let vips_trim = vips_img.trim(10);
    assert_eq!(pure_trim.dimensions(), (160, 120), "pure trim");
    assert_eq!(
        vips_trim.dimensions(),
        pure_trim.dimensions(),
        "libvips find_trim must match the pure trim geometry"
    );

    // Letterbox bars (border on one axis only) must still be trimmed by both drivers.
    let mut letterbox = RgbaImage::from_pixel(200, 200, image::Rgba([0, 0, 0, 255]));
    image::imageops::replace(&mut letterbox, &bordered_rgba(200, 160, 0), 0, 20);
    let letterbox = source_png(&letterbox);
    for (name, driver) in [("pure", &pure), ("vips", &vips)] {
        let img = Image::from_bytes_with_limit_and_hint_and_driver(
            &letterbox,
            u64::MAX,
            None,
            Arc::clone(driver),
        )
        .expect("decode");
        assert_eq!(
            img.trim(10).dimensions(),
            (200, 160),
            "{name} letterbox trim"
        );
    }
}

#[test]
fn cmyk_profile_is_dropped_by_both_drivers() {
    let source = include_bytes!("fixtures/cmyk.jpg");
    let (pure, vips) = drivers();

    let cases: [(&str, &Arc<dyn ImageDriver>); 2] = [("pure", &pure), ("vips", &vips)];
    for (name, driver) in cases {
        let decoded = driver
            .decode(source, 10_000_000)
            .unwrap_or_else(|error| panic!("{name} decode CMYK JPEG: {error}"));
        assert_eq!(decoded.rgba.dimensions(), (64, 48));
        assert!(
            decoded.icc_profile.is_none(),
            "{name} driver must drop the CMYK ICC profile on decode"
        );

        for format in [Format::Jpeg, Format::Png, Format::Webp] {
            let out = driver
                .encode_with_icc(&decoded.rgba, format, 85, decoded.icc_profile.as_deref())
                .expect("encode RGB pixels");
            assert!(
                raw_icc(&out).is_none(),
                "{name} {format:?} output must not embed an ICC profile"
            );
            let pixels = decode_rgba(&out);
            assert!(
                psnr(&decoded.rgba, &pixels) >= MIN_PSNR,
                "{name} {format:?} output should keep the RGB pixels intact"
            );
        }
    }
}
