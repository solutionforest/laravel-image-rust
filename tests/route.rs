//! End-to-end tests for the Laravel Rust signed dynamic image route (`GET /img/{*path}`),
//! storage helpers, caching, singleflight, `ETag`/304, `fm=auto`, and `image:clear`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::io::Cursor;
use std::time::{SystemTime, UNIX_EPOCH};

use image::codecs::gif::{GifDecoder, GifEncoder, Repeat};
use image::codecs::jpeg::JpegEncoder;
use image::{AnimationDecoder, ColorType, Delay, Frame, ImageEncoder, Rgb, RgbImage, RgbaImage};
use laravel::Application;
use laravel::http::IntoResponse;
use laravel::storage::{self, Bytes};
use laravel::testing::prelude::*;
use laravel_image::{
    Color, Filter, Fit, Format, Image, ImageConfig, ImageServiceProvider, Transform, sign,
    signed_preset_url, signed_url, signed_url_until, srcset, srcset_dpr, url,
};

const TEST_KEY: &str = "base64:solutionforest-test-key-32-bytes";

fn thumb_presets() -> HashMap<String, String> {
    HashMap::from([(
        "thumb".to_owned(),
        "w=120&h=120&fit=cover&fm=png".to_owned(),
    )])
}

async fn test_app(private: bool) -> Application {
    test_app_with(private, false).await
}

async fn test_app_with(private: bool, presets_only: bool) -> Application {
    let app = Application::configure()
        .with_providers(|providers| {
            providers.add(ImageServiceProvider);
        })
        .with_config(move |config, _| {
            config.app.key = Some(TEST_KEY.to_owned());
            let img = config.section_mut::<ImageConfig>();
            img.max_dimension = 1000;
            img.max_pixels = 1_000_000;
            img.private = private;
            img.presets = vec!["thumb=w=120&h=120&fit=cover&fm=png".to_owned()];
            img.presets_only = presets_only;
        })
        .create();
    app.boot().await.expect("boot app");
    app
}

async fn test_app_with_memory_cache(bytes: u64) -> Application {
    let app = Application::configure()
        .with_providers(|providers| {
            providers.add(ImageServiceProvider);
        })
        .with_config(move |config, _| {
            config.app.key = Some(TEST_KEY.to_owned());
            let img = config.section_mut::<ImageConfig>();
            img.max_dimension = 1000;
            img.max_pixels = 1_000_000;
            img.memory_cache_bytes = bytes;
        })
        .create();
    app.boot().await.expect("boot app");
    app
}

#[tokio::test]
async fn serves_signed_dynamic_transforms_with_filters_caching_etag_and_clear() {
    let app = test_app(false).await;

    let (_fake, signed, auto_signed) = app
        .scope(async || {
            let fake = storage::fake("local");
            let png = Image::create_with_color(400, 200, Color::rgb(50, 110, 210))
                .to_png()
                .to_bytes()
                .expect("encode seed png");
            storage::disk("local")
                .expect("local disk")
                .put("photos/hero.png", Bytes::from(png))
                .await
                .expect("put seed image");

            let t1 = Transform::new()
                .width(120)
                .height(120)
                .fit(Fit::Cover)
                .sharpen(15)
                .contrast(10)
                .filter(Filter::Warm)
                .format(Format::Png);

            let t2 = Transform::new().width(80).auto_format();

            (
                fake,
                url("photos/hero.png", &t1).expect("url 1"),
                url("photos/hero.png", &t2).expect("url 2"),
            )
        })
        .await;

    // 1. Valid signed request transforms on the fly and caches derivative.
    let res = app.get(&signed).await;
    res.assert_ok();
    assert_eq!(res.header("content-type"), Some("image/png"));
    assert_eq!(res.header("x-content-type-options"), Some("nosniff"));
    assert!(
        res.header("cache-control")
            .is_some_and(|v| v.contains("public") && v.contains("immutable"))
    );
    let etag = res.header("etag").expect("etag present").to_owned();

    // 2. Second request hits disk cache and returns the same ETag.
    let res_cached = app.get(&signed).await;
    res_cached.assert_ok();
    assert_eq!(res_cached.header("etag"), Some(etag.as_str()));

    // Verify cached derivative exists and decodes to 120x120 PNG.
    let cache_key = etag.trim_start_matches("W/").trim_matches('"').to_owned();
    let cache_file = format!(".image-cache/photos/hero.png/{cache_key}.png");
    app.scope(async || {
        let disk = storage::disk("local").expect("local disk");
        let cached_bytes = disk.get(&cache_file).await.expect("read cached derivative");
        let decoded = Image::from_bytes(&cached_bytes).expect("decode cached derivative");
        assert_eq!(decoded.dimensions(), (120, 120));
    })
    .await;

    // 3. Conditional GET with matching weak ETag, strong ETag, and `*` returns 304.
    app.get(&signed)
        .header("if-none-match", &etag)
        .await
        .assert_status(304);
    app.get(&signed)
        .header("if-none-match", "*")
        .await
        .assert_status(304);

    // 4. fm=auto negotiates WebP and emits Vary: Accept.
    let res_webp = app
        .get(&auto_signed)
        .header("accept", "image/webp,image/png,*/*")
        .await;
    res_webp.assert_ok();
    assert_eq!(res_webp.header("content-type"), Some("image/webp"));
    assert_eq!(res_webp.header("vary"), Some("Accept"));

    // 5. Concurrent singleflight requests on an uncached transform all succeed cleanly.
    let sf_url = app
        .scope(async || {
            url(
                "photos/hero.png",
                &Transform::new()
                    .width(64)
                    .height(64)
                    .fit(Fit::Contain)
                    .format(Format::Png),
            )
            .expect("sf url")
        })
        .await;
    let (r1, r2, r3) = tokio::join!(app.get(&sf_url), app.get(&sf_url), app.get(&sf_url));
    r1.assert_ok();
    r2.assert_ok();
    r3.assert_ok();

    // 6. Tampered or missing signature -> 403.
    let tampered = format!("{signed}0");
    app.get(&tampered).await.assert_status(403);
    app.get("/img/photos/hero.png?w=100")
        .await
        .assert_status(403);

    // 7. Unknown parameter or exceeding max_dimension -> 400.
    app.get("/img/photos/hero.png?foo=bar&s=00000000000000000000000000000000")
        .await
        .assert_status(400);
    let oversized_dim = app
        .scope(async || url("photos/hero.png", &Transform::new().width(1500)).expect("url"))
        .await;
    app.get(&oversized_dim).await.assert_status(400);

    // 8. Missing source image with valid signature -> 404.
    let missing = app
        .scope(async || url("photos/missing.png", &Transform::new().width(50)).expect("url"))
        .await;
    app.get(&missing).await.assert_status(404);

    // 9. `image:clear` CLI command removes cached derivatives for a specific path and globally.
    app.command("image:clear photos/hero.png")
        .await
        .assert_successful();
    app.scope(async || {
        let disk = storage::disk("local").expect("local disk");
        assert!(disk.get(&cache_file).await.is_err());
    })
    .await;

    app.command("image:clear").await.assert_successful();
}

#[tokio::test]
async fn storage_helpers_and_private_cache_control_work_end_to_end() {
    let app = test_app(true).await;

    let (_local, _public, signed) = app
        .scope(async || {
            let local = storage::fake("local");
            let public = storage::fake("public");

            let img = Image::create_with_color(60, 40, Color::rgb(20, 180, 90)).to_png();
            let stored_hash = img.store("uploads", None).await.expect("store");
            assert!(
                stored_hash.starts_with("uploads/")
                    && std::path::Path::new(&stored_hash)
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
            );

            let stored_as = img
                .store_as("uploads", "avatar.jpg", None)
                .await
                .expect("store_as");
            assert_eq!(stored_as, "uploads/avatar.jpg");

            let pub_hash = img
                .store_publicly("avatars", None)
                .await
                .expect("store_publicly");
            assert!(pub_hash.starts_with("avatars/"));

            let pub_as = img
                .store_publicly_as("avatars", "hero.webp", None)
                .await
                .expect("store_publicly_as");
            assert_eq!(pub_as, "avatars/hero.webp");

            // Load back from storage & verify ImageResponse headers.
            let loaded = Image::from_storage(&stored_hash, None)
                .await
                .expect("from_storage");
            assert_eq!(loaded.dimensions(), (60, 40));

            let resp = loaded
                .into_response()
                .expect("into_response")
                .max_age(600)
                .private(true)
                .vary_accept(true);
            assert_eq!(resp.format(), Format::Png);
            assert!(resp.bytes().len() > 8);
            let _http_resp = resp.into_response();

            let signed = url(&stored_hash, &Transform::new().width(30)).expect("signed url");
            (local, public, signed)
        })
        .await;

    let res = app.get(&signed).await;
    res.assert_ok();
    assert_eq!(
        res.header("cache-control"),
        Some("private, max-age=31536000")
    );
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn expiry_presets_cache_equivalence_presets_only_and_srcset() {
    let app = test_app(false).await;
    let key = TEST_KEY;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let base = Transform::new()
        .width(120)
        .height(120)
        .fit(Fit::Cover)
        .format(Format::Png);

    let (expired, valid_exp, tampered, preset_url, explicit_url) = app
        .scope(async || {
            let _fake = storage::fake("local");
            let png = Image::create_with_color(400, 200, Color::rgb(90, 40, 200))
                .to_png()
                .to_bytes()
                .expect("seed png");
            storage::disk("local")
                .expect("local disk")
                .put("photos/hero.png", Bytes::from(png))
                .await
                .expect("put seed");

            let expired =
                signed_url_until("/img", key, "photos/hero.png", &base, now - 60).expect("expired");
            let valid =
                signed_url_until("/img", key, "photos/hero.png", &base, now + 3600).expect("valid");
            let tampered = valid.replace(
                &format!("exp={}", now + 3600),
                &format!("exp={}", now + 7200),
            );
            assert_ne!(tampered, valid);
            let preset_url = signed_preset_url(
                "/img",
                key,
                "photos/hero.png",
                "thumb",
                &thumb_presets(),
                &Transform::new(),
            )
            .expect("preset url");
            let explicit_url = url("photos/hero.png", &base).expect("explicit url");
            (expired, valid, tampered, preset_url, explicit_url)
        })
        .await;

    // Expired -> 403.
    app.get(&expired).await.assert_status(403);
    // Tampered exp (signature no longer matches) -> 403.
    app.get(&tampered).await.assert_status(403);

    // Valid expiring URL serves and caps Cache-Control at the remaining lifetime.
    let valid_res = app.get(&valid_exp).await;
    valid_res.assert_ok();
    let cache_control = valid_res.header("cache-control").expect("cache-control");
    let max_age: u64 = cache_control
        .split("max-age=")
        .nth(1)
        .and_then(|rest| rest.split(',').next())
        .and_then(|value| value.parse().ok())
        .expect("max-age value");
    assert!(max_age <= 3600, "max-age {max_age} must not run past exp");

    // Preset URL and the equivalent explicit URL hit the same derivative cache file.
    let preset_res = app.get(&preset_url).await;
    preset_res.assert_ok();
    let explicit_res = app.get(&explicit_url).await;
    explicit_res.assert_ok();
    assert_eq!(
        preset_res.header("etag"),
        explicit_res.header("etag"),
        "preset and explicit URLs must share a cache entry"
    );
    let cache_key = preset_res
        .header("etag")
        .expect("etag")
        .trim_start_matches("W/")
        .trim_matches('"')
        .to_owned();
    app.scope(async || {
        let disk = storage::disk("local").expect("local disk");
        disk.get(&format!(".image-cache/photos/hero.png/{cache_key}.png"))
            .await
            .expect("preset-populated cache file");
    })
    .await;

    // Unknown preset -> 400 before signature verification matters.
    app.get("/img/photos/hero.png?p=nope&s=00000000000000000000000000000000")
        .await
        .assert_status(400);

    // srcset helpers produce signed descriptors.
    let widths = srcset("/img", key, "photos/hero.png", &base, &[100, 200]).expect("srcset");
    assert!(widths.contains(" 100w") && widths.contains(" 200w"));
    let dprs = srcset_dpr("/img", key, "photos/hero.png", &base, &[]).expect("srcset dpr");
    assert!(dprs.contains(" 1x") && dprs.contains(" 3x"));

    // Presets-only mode accepts a preset but rejects raw visual parameters -> 400.
    let strict = test_app_with(false, true).await;
    let strict_preset = signed_preset_url(
        "/img",
        key,
        "photos/hero.png",
        "thumb",
        &thumb_presets(),
        &Transform::new(),
    )
    .expect("strict preset url");
    strict
        .scope(async || {
            let _fake = storage::fake("local");
            let png = Image::create_with_color(400, 200, Color::rgb(90, 40, 200))
                .to_png()
                .to_bytes()
                .expect("seed png");
            storage::disk("local")
                .expect("local disk")
                .put("photos/hero.png", Bytes::from(png))
                .await
                .expect("put seed");
        })
        .await;
    strict.get(&strict_preset).await.assert_ok();
    strict
        .get("/img/photos/hero.png?p=thumb&w=300&s=00000000000000000000000000000000")
        .await
        .assert_status(400);
    strict
        .get("/img/photos/hero.png?w=300&s=00000000000000000000000000000000")
        .await
        .assert_status(400);
}

// ---------------------------------------------------------------------------
// Animated GIF handling (AHL-702): passthrough, frame-preserving resize, caps
// ---------------------------------------------------------------------------

/// Encodes `frames` full-canvas RGBA frames with a fixed 100 ms delay into a looping GIF.
fn animated_gif(frames: u32, width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut encoder = GifEncoder::new(&mut out);
        encoder.set_repeat(Repeat::Infinite).expect("set repeat");
        let items: Vec<Frame> = (0..frames)
            .map(|i| {
                let buffer = RgbaImage::from_fn(width, height, |x, y| {
                    image::Rgba([
                        u8::try_from((x + i * 11) % 256).unwrap(),
                        u8::try_from((y * 3) % 256).unwrap(),
                        u8::try_from((i * 20) % 256).unwrap(),
                        255,
                    ])
                });
                Frame::from_parts(buffer, 0, 0, Delay::from_numer_denom_ms(100, 1))
            })
            .collect();
        encoder.encode_frames(items).expect("encode frames");
    }
    out
}

async fn test_app_with_limits(max_pixels: u64, max_frames: u32) -> Application {
    let app = Application::configure()
        .with_providers(|providers| {
            providers.add(ImageServiceProvider);
        })
        .with_config(move |config, _| {
            config.app.key = Some(TEST_KEY.to_owned());
            let img = config.section_mut::<ImageConfig>();
            img.max_dimension = 1000;
            img.max_pixels = max_pixels;
            img.max_frames = max_frames;
        })
        .create();
    app.boot().await.expect("boot app");
    app
}

async fn cached_derivative(app: &Application, source: &str, etag: &str, ext: &str) -> Vec<u8> {
    let key = etag.trim_start_matches("W/").trim_matches('"').to_owned();
    let file = format!(".image-cache/{source}/{key}.{ext}");
    app.scope(async move || {
        storage::disk("local")
            .expect("local disk")
            .get(&file)
            .await
            .expect("cached derivative")
            .to_vec()
    })
    .await
}

#[tokio::test]
async fn animated_gif_passthrough_resize_first_frame_and_caps() {
    let gif = animated_gif(10, 40, 20);
    let app = test_app(false).await;
    let (identity, resized, first) = app
        .scope(async || {
            let _fake = storage::fake("local");
            storage::disk("local")
                .expect("local disk")
                .put("anim/sticker.gif", Bytes::from(gif.clone()))
                .await
                .expect("put animated gif");
            (
                url("anim/sticker.gif", &Transform::new()).expect("identity url"),
                url(
                    "anim/sticker.gif",
                    &Transform::new().width(20).format(Format::Gif),
                )
                .expect("resize url"),
                url(
                    "anim/sticker.gif",
                    &Transform::new()
                        .width(20)
                        .format(Format::Gif)
                        .animation(laravel_image::AnimationMode::First),
                )
                .expect("anim=first url"),
            )
        })
        .await;

    // Identity request is served verbatim so the animation is never broken.
    let res = app.get(&identity).await;
    res.assert_ok();
    assert_eq!(res.header("content-type"), Some("image/gif"));
    let etag = res.header("etag").expect("etag").to_owned();
    assert_eq!(
        cached_derivative(&app, "anim/sticker.gif", &etag, "gif").await,
        gif
    );

    // Frame-preserving resize keeps all 10 frames, delays, and the new width.
    let res = app.get(&resized).await;
    res.assert_ok();
    let etag = res.header("etag").expect("etag").to_owned();
    let bytes = cached_derivative(&app, "anim/sticker.gif", &etag, "gif").await;
    let frames = GifDecoder::new(Cursor::new(bytes))
        .expect("decode resized gif")
        .into_frames()
        .collect_frames()
        .expect("collect frames");
    assert_eq!(frames.len(), 10, "frame count preserved");
    assert_eq!(frames[0].buffer().width(), 20, "frame resized");
    assert_eq!(
        frames[0].delay().numer_denom_ms(),
        (100, 1),
        "delay preserved"
    );

    // anim=first explicitly flattens to a single frame.
    let res = app.get(&first).await;
    res.assert_ok();
    let etag = res.header("etag").expect("etag").to_owned();
    let bytes = cached_derivative(&app, "anim/sticker.gif", &etag, "gif").await;
    let frames = GifDecoder::new(Cursor::new(bytes))
        .expect("decode flat gif")
        .into_frames()
        .collect_frames()
        .expect("collect frames");
    assert_eq!(frames.len(), 1, "anim=first flattens to the first frame");
}

#[tokio::test]
async fn animated_gif_frame_and_pixel_caps_return_422() {
    let gif = animated_gif(10, 40, 20);

    // Frame-count cap: 10 frames > 3 allowed.
    let app = test_app_with_limits(1_000_000, 3).await;
    let url_over_frames = app
        .scope(async || {
            let _fake = storage::fake("local");
            storage::disk("local")
                .expect("local disk")
                .put("anim/sticker.gif", Bytes::from(gif.clone()))
                .await
                .expect("put gif");
            url(
                "anim/sticker.gif",
                &Transform::new().width(20).format(Format::Gif),
            )
            .expect("url")
        })
        .await;
    app.get(&url_over_frames).await.assert_status(422);

    // Total-pixels-across-frames cap: 40 * 20 * 10 = 8000 > 5000.
    let app = test_app_with_limits(5_000, 200).await;
    let url_over_pixels = app
        .scope(async || {
            let _fake = storage::fake("local");
            storage::disk("local")
                .expect("local disk")
                .put("anim/sticker.gif", Bytes::from(gif))
                .await
                .expect("put gif");
            url(
                "anim/sticker.gif",
                &Transform::new().width(20).format(Format::Gif),
            )
            .expect("url")
        })
        .await;
    app.get(&url_over_pixels).await.assert_status(422);
}

/// Rebuilds the animated WebP fixture with embedded ICC, EXIF (GPS) and XMP chunks.
fn inject_webp_metadata(webp: &[u8], icc: &[u8]) -> Vec<u8> {
    fn chunks(data: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
        let mut out = Vec::new();
        let mut pos = 12;
        while pos + 8 <= data.len() {
            let mut fourcc = [0_u8; 4];
            fourcc.copy_from_slice(&data[pos..pos + 4]);
            let size = u32::from_le_bytes(data[pos + 4..pos + 8].try_into().unwrap()) as usize;
            let start = pos + 8;
            out.push((fourcc, data[start..start + size].to_vec()));
            pos = start + size + (size & 1);
        }
        out
    }
    fn push_chunk(out: &mut Vec<u8>, fourcc: [u8; 4], payload: &[u8]) {
        out.extend_from_slice(&fourcc);
        out.extend_from_slice(&u32::try_from(payload.len()).unwrap().to_le_bytes());
        out.extend_from_slice(payload);
        if payload.len() % 2 == 1 {
            out.push(0);
        }
    }

    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF\0\0\0\0WEBP");
    for (fourcc, mut payload) in chunks(webp) {
        if &fourcc == b"VP8X" {
            payload[0] |= 0x02 | 0x08 | 0x04 | 0x20; // animation, EXIF, XMP, ICC
            push_chunk(&mut out, fourcc, &payload);
            push_chunk(&mut out, *b"ICCP", icc);
            push_chunk(&mut out, *b"EXIF", b"Exif\0\0GPS-latitude-51.5");
            push_chunk(&mut out, *b"XMP ", b"<x:xmpmeta>gps</x:xmpmeta>");
        } else {
            push_chunk(&mut out, fourcc, &payload);
        }
    }
    let size = u32::try_from(out.len() - 8).unwrap();
    out[4..8].copy_from_slice(&size.to_le_bytes());
    out
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

#[tokio::test]
async fn animated_webp_passthrough_filters_metadata_and_resize_falls_back_to_gif() {
    let base = include_bytes!("fixtures/animated.webp");
    let icc = b"SFICC-animated-webp-profile".to_vec();
    let webp = inject_webp_metadata(base, &icc);

    let app = test_app(false).await;
    let (identity, strip, resize, first) = app
        .scope(async || {
            let _fake = storage::fake("local");
            storage::disk("local")
                .expect("local disk")
                .put("anim/sticker.webp", Bytes::from(webp.clone()))
                .await
                .expect("put animated webp");
            (
                url("anim/sticker.webp", &Transform::new()).expect("identity"),
                url("anim/sticker.webp", &Transform::new().strip_icc(true)).expect("strip"),
                url("anim/sticker.webp", &Transform::new().width(16)).expect("resize"),
                url(
                    "anim/sticker.webp",
                    &Transform::new()
                        .width(16)
                        .format(Format::Gif)
                        .animation(laravel_image::AnimationMode::First),
                )
                .expect("anim=first"),
            )
        })
        .await;

    // Identity pass-through keeps frames but drops EXIF/XMP; ICC is kept by default.
    let res = app.get(&identity).await;
    res.assert_ok();
    assert_eq!(res.header("content-type"), Some("image/webp"));
    let etag = res.header("etag").expect("etag").to_owned();
    let key = etag.trim_start_matches("W/").trim_matches('"').to_owned();
    for ext in ["webp", "gif"] {
        let f = format!(".image-cache/anim/sticker.webp/{key}.{ext}");
        let exists = app
            .scope(async move || storage::disk("local").expect("d").get(&f).await.is_ok())
            .await;
        eprintln!("DEBUG ext={ext} exists={exists} etag={etag}");
    }
    let bytes = cached_derivative(&app, "anim/sticker.webp", &etag, "webp").await;
    assert!(!contains_bytes(&bytes, b"EXIF"), "EXIF chunk stripped");
    assert!(!contains_bytes(&bytes, b"XMP "), "XMP chunk stripped");
    assert!(!contains_bytes(&bytes, b"GPS"), "GPS payload stripped");
    assert!(contains_bytes(&bytes, b"ICCP"), "ICC kept by default");
    assert!(contains_bytes(&bytes, b"ANIM"), "animation preserved");
    assert!(contains_bytes(&bytes, b"ANMF"), "frame chunks preserved");

    // icc=strip removes the ICCP chunk from the pass-through bytes.
    let res = app.get(&strip).await;
    res.assert_ok();
    let etag = res.header("etag").expect("etag").to_owned();
    let bytes = cached_derivative(&app, "anim/sticker.webp", &etag, "webp").await;
    assert!(!contains_bytes(&bytes, b"ICCP"), "icc=strip removes ICCP");
    assert!(!contains_bytes(&bytes, b"EXIF"), "EXIF still stripped");

    // Negotiated/defaulted output for an animated source falls back to animated GIF.
    let res = app.get(&resize).await;
    res.assert_ok();
    assert_eq!(res.header("content-type"), Some("image/gif"));
    let etag = res.header("etag").expect("etag").to_owned();
    let bytes = cached_derivative(&app, "anim/sticker.webp", &etag, "gif").await;
    let frames = GifDecoder::new(Cursor::new(bytes))
        .expect("decode fallback gif")
        .into_frames()
        .collect_frames()
        .expect("frames");
    assert_eq!(frames.len(), 4, "WebP frames preserved as GIF");
    assert_eq!(frames[0].buffer().width(), 16, "frame resized");

    // anim=first explicitly flattens to one frame.
    let res = app.get(&first).await;
    res.assert_ok();
    let etag = res.header("etag").expect("etag").to_owned();
    let bytes = cached_derivative(&app, "anim/sticker.webp", &etag, "gif").await;
    let frames = GifDecoder::new(Cursor::new(bytes))
        .expect("decode flat gif")
        .into_frames()
        .collect_frames()
        .expect("frames");
    assert_eq!(frames.len(), 1, "anim=first flattens");
}

// ---------------------------------------------------------------------------
// AHL-705: derivative aliases (304 for animated fallbacks) and ICC-safe AVIF
// ---------------------------------------------------------------------------

/// Builds a small sRGB-profile ICC blob with a `desc` description tag.
fn srgb_icc() -> Vec<u8> {
    let text = b"sRGB IEC61966-2.1";
    let mut out = vec![0u8; 128];
    out[16..20].copy_from_slice(b"RGB "); // data colour space signature
    out.extend_from_slice(&1u32.to_be_bytes());
    out.extend_from_slice(b"desc");
    out.extend_from_slice(&144u32.to_be_bytes());
    let mut tag = b"desc\0\0\0\0".to_vec();
    tag.extend_from_slice(&u32::try_from(text.len() + 1).unwrap().to_be_bytes());
    tag.extend_from_slice(text);
    tag.push(0);
    out.extend_from_slice(&u32::try_from(tag.len()).unwrap().to_be_bytes());
    out.extend_from_slice(&tag);
    out
}

fn jpeg_with_icc(icc: &[u8]) -> Vec<u8> {
    let img = RgbImage::from_pixel(64, 48, Rgb([210, 140, 60]));
    let mut out = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut out, 90);
    encoder
        .set_icc_profile(icc.to_vec())
        .expect("icc profile accepted");
    encoder
        .write_image(img.as_raw(), 64, 48, ColorType::Rgb8.into())
        .expect("encode source jpeg");
    out
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

#[tokio::test]
async fn animated_fallback_alias_returns_304_without_reloading_the_source() {
    let gif = animated_gif(4, 32, 24);
    let app = test_app_with_memory_cache(4_000_000).await;
    let auto_url = app
        .scope(async || {
            let _fake = storage::fake("local");
            storage::disk("local")
                .expect("local disk")
                .put("anim/sticker.gif", Bytes::from(gif))
                .await
                .expect("put animated gif");
            url(
                "anim/sticker.gif",
                &Transform::new().width(16).auto_format(),
            )
            .expect("auto url")
        })
        .await;

    // fm=auto + Accept WebP negotiates WebP, but animated sources fall back to GIF and write an
    // alias mapping the negotiated key to the served GIF hash.
    let first = app.get(&auto_url).header("accept", "image/webp,*/*").await;
    first.assert_ok();
    assert_eq!(first.header("content-type"), Some("image/gif"));
    assert_eq!(first.header("vary"), Some("Accept"));
    let etag = first.header("etag").expect("etag").to_owned();

    // Delete the source: a second conditional request must answer 304 from the alias without
    // fetching (or even needing) the source.
    app.scope(async || {
        storage::disk("local")
            .expect("local disk")
            .delete("anim/sticker.gif")
            .await
            .expect("delete source");
    })
    .await;

    app.get(&auto_url)
        .header("accept", "image/webp,*/*")
        .header("if-none-match", &etag)
        .await
        .assert_status(304);

    // Without the conditional header the derivative is still served from the cache, source gone.
    let warm = app.get(&auto_url).header("accept", "image/webp,*/*").await;
    warm.assert_ok();
    assert_eq!(warm.header("content-type"), Some("image/gif"));
    assert_eq!(warm.header("etag"), Some(etag.as_str()));
}

#[tokio::test]
async fn fm_auto_falls_back_to_webp_for_non_srgb_sources() {
    let app = test_app(false).await;
    let p3 = include_bytes!("fixtures/DisplayP3.icc").to_vec();
    let source = jpeg_with_icc(&p3);
    let auto_url = app
        .scope(async || {
            let _fake = storage::fake("local");
            storage::disk("local")
                .expect("local disk")
                .put("photos/p3.jpg", Bytes::from(source))
                .await
                .expect("put P3 jpeg");
            url("photos/p3.jpg", &Transform::new().width(32).auto_format()).expect("auto url")
        })
        .await;

    // AVIF is preferred and accepted, but the P3 profile would be dropped, so WebP wins.
    let res = app
        .get(&auto_url)
        .header("accept", "image/avif,image/webp,*/*")
        .await;
    res.assert_ok();
    assert_eq!(res.header("content-type"), Some("image/webp"));
    let p3_etag = res.header("etag").expect("etag").to_owned();
    let webp_bytes = cached_derivative(&app, "photos/p3.jpg", &p3_etag, "webp").await;
    assert!(
        contains_subslice(&webp_bytes, &p3),
        "WebP fallback must keep the source ICC profile"
    );
    Image::from_bytes(&webp_bytes).expect("WebP fallback must decode");

    // icc=strip removes the profile, so AVIF is safe again.
    let strip_url = app
        .scope(async || {
            url(
                "photos/p3.jpg",
                &Transform::new().width(32).auto_format().strip_icc(true),
            )
            .expect("strip url")
        })
        .await;
    let strip = app
        .get(&strip_url)
        .header("accept", "image/avif,image/webp,*/*")
        .await;
    strip.assert_ok();
    assert_eq!(strip.header("content-type"), Some("image/avif"));

    // An sRGB profile is AVIF-safe.
    let srgb_source = jpeg_with_icc(&srgb_icc());
    let srgb_url = app
        .scope(async || {
            storage::disk("local")
                .expect("local disk")
                .put("photos/srgb.jpg", Bytes::from(srgb_source))
                .await
                .expect("put sRGB jpeg");
            url("photos/srgb.jpg", &Transform::new().width(32).auto_format()).expect("srgb url")
        })
        .await;
    let srgb = app
        .get(&srgb_url)
        .header("accept", "image/avif,image/webp,*/*")
        .await;
    srgb.assert_ok();
    assert_eq!(srgb.header("content-type"), Some("image/avif"));

    // Explicit fm=avif is honoured even for a non-sRGB source (documented limitation).
    let explicit_avif = app
        .scope(async || {
            url(
                "photos/p3.jpg",
                &Transform::new().width(32).format(Format::Avif),
            )
            .expect("explicit avif url")
        })
        .await;
    let explicit = app
        .get(&explicit_avif)
        .header("accept", "image/avif,image/webp,*/*")
        .await;
    explicit.assert_ok();
    assert_eq!(explicit.header("content-type"), Some("image/avif"));
}

#[tokio::test]
async fn non_srgb_fallback_warm_request_skips_the_source_fetch() {
    let app = test_app_with_memory_cache(4_000_000).await;
    let source = jpeg_with_icc(include_bytes!("fixtures/DisplayP3.icc"));
    let auto_url = app
        .scope(async || {
            let _fake = storage::fake("local");
            storage::disk("local")
                .expect("local disk")
                .put("photos/warm.jpg", Bytes::from(source))
                .await
                .expect("put jpeg");
            url("photos/warm.jpg", &Transform::new().width(32).auto_format()).expect("url")
        })
        .await;

    let first = app
        .get(&auto_url)
        .header("accept", "image/avif,image/webp,*/*")
        .await;
    first.assert_ok();
    assert_eq!(first.header("content-type"), Some("image/webp"));
    let etag = first.header("etag").expect("etag").to_owned();

    app.scope(async || {
        storage::disk("local")
            .expect("local disk")
            .delete("photos/warm.jpg")
            .await
            .expect("delete source");
    })
    .await;

    // Alias resolves the negotiated AVIF key to the cached WebP derivative before the source read.
    let warm = app
        .get(&auto_url)
        .header("accept", "image/avif,image/webp,*/*")
        .await;
    warm.assert_ok();
    assert_eq!(warm.header("content-type"), Some("image/webp"));
    assert_eq!(warm.header("etag"), Some(etag.as_str()));
}

#[tokio::test]
async fn gif_passthrough_strips_xmp_application_extension_and_fails_closed() {
    let base = animated_gif(3, 24, 16);
    // Inject an application-extension block `XMP DataXMP` just before the trailer.
    let xmp_block = {
        let payload = b"<x:xmpmeta>secret</x:xmpmeta>";
        let mut block = vec![0x21, 0xFF, 11];
        block.extend_from_slice(b"XMP DataXMP");
        let mut offset = 0;
        while offset < payload.len() {
            let chunk = &payload[offset..usize::min(offset + 255, payload.len())];
            block.push(u8::try_from(chunk.len()).expect("chunk fits"));
            block.extend_from_slice(chunk);
            offset += chunk.len();
        }
        block.push(0);
        block
    };
    let mut with_xmp = base.clone();
    let trailer = with_xmp.len() - 1;
    assert_eq!(with_xmp[trailer], 0x3B);
    with_xmp.splice(trailer..trailer, xmp_block);

    let app = test_app(false).await;
    let identity_url = app
        .scope(async || {
            let _fake = storage::fake("local");
            storage::disk("local")
                .expect("local disk")
                .put("anim/xmp.gif", Bytes::from(with_xmp.clone()))
                .await
                .expect("put gif with xmp");
            storage::disk("local")
                .expect("local disk")
                .put(
                    "anim/truncated.gif",
                    Bytes::from(with_xmp[..with_xmp.len() - 1].to_vec()),
                )
                .await
                .expect("put truncated gif");
            (
                url("anim/xmp.gif", &Transform::new()).expect("identity url"),
                url("anim/truncated.gif", &Transform::new()).expect("truncated url"),
            )
        })
        .await;

    let res = app.get(&identity_url.0).await;
    res.assert_ok();
    assert_eq!(res.header("content-type"), Some("image/gif"));
    let gif_etag = res.header("etag").expect("etag").to_owned();
    let sanitised = cached_derivative(&app, "anim/xmp.gif", &gif_etag, "gif").await;
    assert!(
        !contains_subslice(&sanitised, b"XMP DataXMP"),
        "pass-through must drop the XMP application extension"
    );
    assert!(
        contains_subslice(&sanitised, b"NETSCAPE2.0"),
        "pass-through must keep the loop-count extension"
    );
    let frames = GifDecoder::new(Cursor::new(sanitised))
        .expect("decode sanitised gif")
        .into_frames()
        .collect_frames()
        .expect("frames");
    assert_eq!(frames.len(), 3, "frames preserved by pass-through");

    // A truncated GIF cannot be walked to its trailer, so pass-through fails closed.
    app.get(&identity_url.1).await.assert_status(422);
}

#[tokio::test]
async fn cmyk_source_negotiates_avif_for_fm_auto() {
    let app = test_app(false).await;
    let source = include_bytes!("fixtures/cmyk.jpg").to_vec();
    let auto_url = app
        .scope(async move || {
            let _fake = storage::fake("local");
            storage::disk("local")
                .expect("local disk")
                .put("photos/cmyk.jpg", Bytes::from(source))
                .await
                .expect("put CMYK jpeg");
            url("photos/cmyk.jpg", &Transform::new().width(32).auto_format()).expect("auto url")
        })
        .await;

    let res = app
        .get(&auto_url)
        .header("accept", "image/avif,image/webp,*/*")
        .await;
    res.assert_ok();
    assert_eq!(
        res.header("content-type"),
        Some("image/avif"),
        "a CMYK profile is stripped on decode, so fm=auto must negotiate AVIF"
    );
}

#[tokio::test]
async fn head_requests_answer_a_get_route() {
    let app = test_app(false).await;
    let signed = app
        .scope(async || {
            let _fake = storage::fake("local");
            let png = Image::create_with_color(64, 48, Color::rgb(20, 120, 200))
                .to_png()
                .to_bytes()
                .expect("seed png");
            storage::disk("local")
                .expect("local disk")
                .put("photos/head.png", Bytes::from(png))
                .await
                .expect("put seed");
            url(
                "photos/head.png",
                &Transform::new().width(24).format(Format::Png),
            )
            .expect("url")
        })
        .await;

    let get = app.get(&signed).await;
    get.assert_ok();
    let etag = get.header("etag").expect("etag").to_owned();

    // Routes are matched per HTTP method in framework 0.4; a `GET` route must still answer `HEAD`.
    let head = app.request(laravel::http::Method::HEAD, &signed).await;
    head.assert_ok();
    assert_eq!(head.header("etag"), Some(etag.as_str()));
}

#[tokio::test]
async fn previous_app_key_verifies_and_bad_signature_fails() {
    const OLD_KEY: &str = "base64:previous-rotation-key-32-bytes";
    let app = Application::configure()
        .with_providers(|providers| {
            providers.add(ImageServiceProvider);
        })
        .with_config(move |config, _| {
            config.app.key = Some(TEST_KEY.to_owned());
            config.app.previous_keys = vec![OLD_KEY.to_owned()];
            let img = config.section_mut::<ImageConfig>();
            img.max_dimension = 1000;
            img.max_pixels = 1_000_000;
        })
        .create();
    app.boot().await.expect("boot app");

    let transform = Transform::new().width(16);
    let (old_url, current_url, current_sig) = app
        .scope(async || {
            let _fake = storage::fake("local");
            let png = Image::create_with_color(64, 64, Color::rgb(30, 60, 90))
                .to_png()
                .to_bytes()
                .expect("seed png");
            storage::disk("local")
                .expect("local disk")
                .put("photos/rot.png", Bytes::from(png))
                .await
                .expect("put seed");
            let current = url("photos/rot.png", &transform).expect("current url");
            let sig = current
                .rsplit_once("&s=")
                .map(|(_, sig)| sig.to_owned())
                .expect("signature param");
            (
                signed_url("/img", OLD_KEY, "photos/rot.png", &transform).expect("old url"),
                current,
                sig,
            )
        })
        .await;

    // A link signed before the key rotation (previous key) still verifies.
    app.get(&old_url).await.assert_ok();
    // Current URLs are signed with the current key only, never a previous key.
    app.get(&current_url).await.assert_ok();
    assert_eq!(current_sig, sign(TEST_KEY, "photos/rot.png", &transform));
    assert_ne!(current_sig, sign(OLD_KEY, "photos/rot.png", &transform));

    // A signature from a key that is neither current nor previous fails.
    let forged = signed_url("/img", "attacker-key", "photos/rot.png", &transform).expect("forged");
    app.get(&forged).await.assert_status(403);
}

async fn test_app_with_shared_store(max_bytes: u64) -> Application {
    let app = Application::configure()
        .with_providers(|providers| {
            providers.add(ImageServiceProvider);
        })
        .with_config(move |config, _| {
            config.app.key = Some(TEST_KEY.to_owned());
            let img = config.section_mut::<ImageConfig>();
            img.max_dimension = 1000;
            img.max_pixels = 1_000_000;
            img.cache_store = Some("memory".to_owned());
            img.cache_store_max_bytes = max_bytes;
        })
        .create();
    app.boot().await.expect("boot app");
    app
}

/// Seeds a source image, requests a signed derivative, wipes the cache disk, and requests again.
/// Returns `(served_with_same_etag, derivative_present_on_disk_afterwards)`.
async fn serve_after_disk_wipe(app: &Application) -> (bool, bool) {
    let signed = app
        .scope(async || {
            let _fake = storage::fake("local");
            let png = Image::create_with_color(400, 200, Color::rgb(50, 110, 210))
                .to_png()
                .to_bytes()
                .expect("encode seed png");
            storage::disk("local")
                .expect("local disk")
                .put("photos/shared.png", Bytes::from(png))
                .await
                .expect("put seed image");
            url(
                "photos/shared.png",
                &Transform::new().width(60).format(Format::Png),
            )
            .expect("url")
        })
        .await;

    let first = app.get(&signed).await;
    first.assert_ok();
    let etag = first.header("etag").expect("etag").to_owned();

    app.scope(async || {
        storage::disk("local")
            .expect("local disk")
            .delete_directory(".image-cache")
            .await
            .expect("wipe cache disk");
    })
    .await;

    let second = app.get(&signed).await;
    let same = second.header("etag") == Some(etag.as_str());
    let ok = second.status() == 200;
    let on_disk = app
        .scope(async || {
            let key = etag.trim_start_matches("W/").trim_matches('"').to_owned();
            storage::disk("local")
                .expect("local disk")
                .get(&format!(".image-cache/photos/shared.png/{key}.png"))
                .await
                .is_ok()
        })
        .await;
    (ok && same, on_disk)
}

#[tokio::test]
async fn shared_cache_store_serves_when_disk_is_empty() {
    let app = test_app_with_shared_store(262_144).await;
    let (served, regenerated_on_disk) = serve_after_disk_wipe(&app).await;
    assert!(served, "derivative must be served from the shared store");
    assert!(
        !regenerated_on_disk,
        "a shared-store hit must not regenerate the derivative"
    );
}

#[tokio::test]
async fn shared_cache_store_skips_oversized_derivatives() {
    let app = test_app_with_shared_store(1).await;
    let (served, regenerated_on_disk) = serve_after_disk_wipe(&app).await;
    assert!(served, "oversized derivative falls back to regeneration");
    assert!(
        regenerated_on_disk,
        "regeneration must refill the cache disk"
    );
}
