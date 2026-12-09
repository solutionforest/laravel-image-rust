//! ICC colour-profile preservation and EXIF/GPS stripping round-trip tests.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use image::codecs::jpeg::JpegEncoder;
use image::{ColorType, ImageEncoder, RgbImage};
use laravel_image::{Format, Image};

/// A small, recognizable synthetic ICC profile (the codec treats it as opaque bytes).
fn synthetic_icc() -> Vec<u8> {
    let mut profile = b"SFICC\x00\x00\x00\x04".to_vec();
    profile.extend((0u8..=127).cycle().take(600));
    // Valid ICC header data colour space signature: pixels are decoded to RGB, so the profile
    // must describe RGB data to be kept.
    profile[16..20].copy_from_slice(b"RGB ");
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

/// Parses the ICC `desc` tag (`mluc` or ASCII `desc`) into a human-readable profile description.
fn icc_description(icc: &[u8]) -> String {
    if icc.len() < 132 {
        return String::new();
    }
    let count = u32::from_be_bytes(icc[128..132].try_into().unwrap()) as usize;
    for i in 0..count {
        let entry = 132 + i * 12;
        if entry + 12 > icc.len() {
            break;
        }
        if &icc[entry..entry + 4] != b"desc" {
            continue;
        }
        let offset = u32::from_be_bytes(icc[entry + 4..entry + 8].try_into().unwrap()) as usize;
        let size = u32::from_be_bytes(icc[entry + 8..entry + 12].try_into().unwrap()) as usize;
        let end = offset.saturating_add(size).min(icc.len());
        if offset >= end {
            return String::new();
        }
        let tag = &icc[offset..end];
        if tag.len() >= 28 && &tag[0..4] == b"mluc" {
            let length = u32::from_be_bytes(tag[20..24].try_into().unwrap()) as usize;
            let string_offset = u32::from_be_bytes(tag[24..28].try_into().unwrap()) as usize;
            let text_end = string_offset.saturating_add(length).min(tag.len());
            if string_offset < text_end {
                let utf16: Vec<u16> = tag[string_offset..text_end]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| u16::from_be_bytes(*c))
                    .collect();
                return String::from_utf16_lossy(&utf16);
            }
        } else if tag.len() >= 12 && &tag[0..4] == b"desc" {
            let length = u32::from_be_bytes(tag[8..12].try_into().unwrap()) as usize;
            let text_end = 12_usize.saturating_add(length).min(tag.len());
            return String::from_utf8_lossy(&tag[12..text_end])
                .trim_end_matches('\0')
                .to_owned();
        }
    }
    String::new()
}

#[test]
fn display_p3_and_adobe_rgb_profiles_round_trip_with_description() {
    let cases: [(&[u8], &str); 2] = [
        (include_bytes!("fixtures/DisplayP3.icc"), "Display P3"),
        (include_bytes!("fixtures/AdobeRGB1998.icc"), "Adobe RGB"),
    ];
    for (icc, expected) in cases {
        let description = icc_description(icc);
        assert!(
            description.contains(expected),
            "fixture description {description:?} should contain {expected:?}"
        );

        let source = Image::create_with_color(64, 48, laravel_image::Color::rgb(210, 140, 60))
            .with_icc_profile(Some(icc.to_vec()))
            .to_jpg()
            .quality(90)
            .to_bytes()
            .expect("encode JPEG with profile");
        let decoded = Image::from_bytes(&source).expect("decode JPEG with profile");
        assert_eq!(decoded.icc_profile(), Some(icc));

        let output = decoded
            .resize(32, 24)
            .to_jpg()
            .quality(85)
            .to_bytes()
            .expect("re-encode resized JPEG");
        let round_tripped = Image::from_bytes(&output).expect("decode round-tripped JPEG");
        let profile = round_tripped.icc_profile().expect("ICC survives resize");
        assert_eq!(profile, icc);
        assert!(
            icc_description(profile).contains(expected),
            "{expected} description should survive the round-trip"
        );
    }
}

/// PSNR between two RGBA buffers of equal dimensions (30 dB is a generous lossy-codec tolerance).
fn psnr(expected: &image::RgbaImage, actual: &image::RgbaImage) -> f64 {
    assert_eq!(expected.dimensions(), actual.dimensions());
    let mut squared = 0.0_f64;
    for (a, b) in expected.pixels().zip(actual.pixels()) {
        for channel in 0..3 {
            let delta = f64::from(a[channel]) - f64::from(b[channel]);
            squared = delta.mul_add(delta, squared);
        }
    }
    let pixels = f64::from(expected.width() * expected.height()) * 3.0;
    let mse = squared / pixels;
    if mse == 0.0 {
        f64::INFINITY
    } else {
        10.0 * (255.0_f64 * 255.0 / mse).log10()
    }
}

#[test]
fn cmyk_icc_profile_is_dropped_on_decode_and_reencode() {
    let source = include_bytes!("fixtures/cmyk.jpg");

    let decoded = Image::from_bytes(source).expect("decode CMYK JPEG");
    assert_eq!(decoded.format(), Format::Jpeg);
    assert!(
        decoded.icc_profile().is_none(),
        "the CMYK ICC profile must be dropped when pixels are decoded to RGB"
    );

    let reference = image::load_from_memory(
        &decoded
            .clone()
            .resize(32, 24)
            .encode(Format::Png, 100)
            .unwrap(),
    )
    .expect("decode reference PNG")
    .to_rgba8();
    let first = reference.get_pixel(0, 0);
    assert!(
        reference.pixels().any(|pixel| pixel != first),
        "decoded CMYK pixels should keep their structure"
    );

    let cases: [(Format, &[u8]); 3] = [
        (Format::Jpeg, b"ICC_PROFILE"),
        (Format::Png, b"iCCP"),
        (Format::Webp, b"ICCP"),
    ];
    for (format, marker) in cases {
        let out = decoded
            .clone()
            .resize(32, 24)
            .encode(format, 85)
            .expect("re-encode CMYK source");
        assert!(
            !contains_subslice(&out, marker),
            "{format:?} output must not carry an ICC profile"
        );
        let pixels = image::load_from_memory(&out)
            .expect("decode re-encoded output")
            .to_rgba8();
        assert_eq!(pixels.dimensions(), (32, 24));
        assert!(
            psnr(&reference, &pixels) >= 30.0,
            "{format:?} output should keep the RGB pixels intact"
        );
    }
}
