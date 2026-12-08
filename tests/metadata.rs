//! ICC colour-profile preservation and EXIF/GPS stripping round-trip tests.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use image::codecs::jpeg::JpegEncoder;
use image::{ColorType, ImageEncoder, RgbImage};
use laravel_image::{Format, Image};

/// A small, recognizable synthetic ICC profile (the codec treats it as opaque bytes).
fn synthetic_icc() -> Vec<u8> {
    let mut profile = b"SFICC\x00\x00\x00\x04".to_vec();
    profile.extend((0u8..=127).cycle().take(600));
    profile
}

fn rgb_jpeg_with_icc(icc: &[u8]) -> Vec<u8> {
    let width = 96u32;
    let height = 64u32;
    let img = RgbImage::from_fn(width, height, |x, y| {
        image::Rgb([
            u8::try_from((x * 5) % 256).unwrap(),
            u8::try_from((y * 7) % 256).unwrap(),
            128,
        ])
    });
    let mut out = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut out, 90);
    encoder
        .set_icc_profile(icc.to_vec())
        .expect("icc profile accepted");
    encoder
        .write_image(img.as_raw(), width, height, ColorType::Rgb8.into())
        .expect("encode source jpeg");
    out
}

#[test]
fn icc_profile_survives_resize_round_trip_and_can_be_stripped() {
    let icc = synthetic_icc();
    let source = rgb_jpeg_with_icc(&icc);

    let image = Image::from_bytes(&source).expect("decode source jpeg");
    assert_eq!(
        image.icc_profile(),
        Some(icc.as_slice()),
        "source ICC profile should be captured on decode"
    );

    let resized = Image::from_bytes(&source)
        .expect("decode")
        .resize(48, 32)
        .quality(85);
    let encoded = resized.to_bytes().expect("encode resized jpeg");
    assert!(
        contains_subslice(&encoded, &icc),
        "resized JPEG output should still carry the ICC profile"
    );

    let stripped = resized
        .encode_with_icc(Format::Jpeg, 85, false)
        .expect("encode without ICC");
    assert!(
        !contains_subslice(&stripped, &icc),
        "icc=strip (keep_icc=false) should drop the profile"
    );
    // The APP2 ICC marker must also be gone entirely.
    assert!(
        !contains_subslice(&stripped, b"ICC_PROFILE"),
        "no APP2 ICC_PROFILE segment should remain when stripping"
    );
}

/// Injects an APP1 EXIF segment carrying a `GPSInfo` (0x8825) pointer into a JPEG.
fn jpeg_with_exif_gps(jpeg: &[u8]) -> Vec<u8> {
    // Minimal big-endian TIFF with one IFD0 entry: GPSInfo IFD pointer (LONG, count 1, value 0).
    let mut tiff = Vec::new();
    tiff.extend_from_slice(b"MM");
    tiff.extend_from_slice(&42u16.to_be_bytes());
    tiff.extend_from_slice(&8u32.to_be_bytes());
    tiff.extend_from_slice(&1u16.to_be_bytes());
    tiff.extend_from_slice(&0x8825u16.to_be_bytes()); // GPSInfoIFDPointer
    tiff.extend_from_slice(&4u16.to_be_bytes()); // LONG
    tiff.extend_from_slice(&1u32.to_be_bytes());
    tiff.extend_from_slice(&0u32.to_be_bytes());
    tiff.extend_from_slice(&0u32.to_be_bytes());

    let mut payload = b"Exif\x00\x00".to_vec();
    payload.extend_from_slice(&tiff);

    let mut out = Vec::new();
    out.extend_from_slice(&jpeg[..2]);
    out.extend_from_slice(&[0xFF, 0xE1]);
    out.extend_from_slice(&u16::try_from(payload.len() + 2).unwrap().to_be_bytes());
    out.extend_from_slice(&payload);
    out.extend_from_slice(&jpeg[2..]);
    out
}

#[test]
fn exif_gps_is_stripped_from_output() {
    let plain = Image::create_with_color(64, 48, laravel_image::Color::rgb(20, 90, 160))
        .to_jpg()
        .quality(90)
        .to_bytes()
        .expect("encode plain jpeg");
    let with_gps = jpeg_with_exif_gps(&plain);
    assert!(
        contains_subslice(&with_gps, b"Exif\x00\x00"),
        "fixture should contain an EXIF segment"
    );

    let output = Image::from_bytes(&with_gps)
        .expect("decode jpeg with EXIF")
        .resize(32, 24)
        .to_bytes()
        .expect("re-encode jpeg");
    assert!(
        !contains_subslice(&output, b"Exif\x00\x00"),
        "EXIF (and therefore GPS) must not be written to output"
    );
    assert!(
        !contains_subslice(&output, b"GPS"),
        "no GPS metadata should survive re-encoding"
    );
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}
