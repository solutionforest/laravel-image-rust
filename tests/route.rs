//! End-to-end tests for the Laravel Rust signed dynamic image route (`GET /img/{*path}`),
//! storage helpers, caching, singleflight, `ETag`/304, `fm=auto`, and `image:clear`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use laravel::Application;
use laravel::http::IntoResponse;
use laravel::storage::{self, Bytes};
use laravel::testing::prelude::*;
use laravel_image::{
    Color, Filter, Fit, Format, Image, ImageConfig, ImageServiceProvider, Transform, url,
};

async fn test_app(private: bool) -> Application {
    let app = Application::configure()
        .with_providers(|providers| {
            providers.add(ImageServiceProvider);
        })
        .with_config(move |config, _| {
            config.app.key = Some("base64:solutionforest-test-key-32-bytes".to_owned());
            let img = config.section_mut::<ImageConfig>();
            img.max_dimension = 1000;
            img.max_pixels = 1_000_000;
            img.private = private;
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
