//! End-to-end tests for the Laravel Rust signed dynamic image route (`GET /img/{*path}`).

use laravel::Application;
use laravel::storage::{self, Bytes};
use laravel::testing::prelude::*;
use laravel_image::{
    Color, Filter, Fit, Format, Image, ImageConfig, ImageServiceProvider, Transform, url,
};

async fn test_app() -> Application {
    let app = Application::configure()
        .with_providers(|providers| {
            providers.add(ImageServiceProvider);
        })
        .with_config(|config, _| {
            config.app.key = Some("base64:solutionforest-test-key-32-bytes".to_owned());
            let img = config.section_mut::<ImageConfig>();
            img.max_dimension = 1000;
            img.max_pixels = 1_000_000;
        })
        .create();
    app.boot().await.expect("boot app");
    app
}

#[tokio::test]
async fn serves_signed_dynamic_transforms_with_filters_caching_and_etag() {
    let app = test_app().await;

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

    // 1. Valid signed request transforms on the fly and caches derivative
    let res = app.get(&signed).await;
    res.assert_ok();
    assert_eq!(res.header("content-type"), Some("image/png"));
    assert_eq!(res.header("x-content-type-options"), Some("nosniff"));
    let etag = res.header("etag").expect("etag present").to_owned();

    // Verify cached derivative exists and decodes to 120x120 PNG
    let cache_key = etag.trim_start_matches("W/").trim_matches('"').to_owned();
    app.scope(async || {
        let disk = storage::disk("local").expect("local disk");
        let cached_bytes = disk
            .get(&format!(".image-cache/photos/hero.png/{cache_key}.png"))
            .await
            .expect("read cached derivative");
        let decoded = Image::from_bytes(&cached_bytes).expect("decode cached derivative");
        assert_eq!(decoded.dimensions(), (120, 120));
    })
    .await;

    // 2. Conditional GET with matching ETag returns 304
    let res_304 = app.get(&signed).header("if-none-match", &etag).await;
    res_304.assert_status(304);

    // 3. fm=auto negotiates WebP and emits Vary: Accept
    let res_webp = app
        .get(&auto_signed)
        .header("accept", "image/webp,image/png,*/*")
        .await;
    res_webp.assert_ok();
    assert_eq!(res_webp.header("content-type"), Some("image/webp"));
    assert_eq!(res_webp.header("vary"), Some("Accept"));

    // 4. Tampered signature -> 403
    let tampered = format!("{signed}0");
    app.get(&tampered).await.assert_status(403);

    // 5. Unknown parameter -> 400
    app.get("/img/photos/hero.png?foo=bar&s=00000000000000000000000000000000")
        .await
        .assert_status(400);

    // 6. Missing source image with valid signature -> 404
    let missing = app
        .scope(async || url("photos/missing.png", &Transform::new().width(50)).expect("url"))
        .await;
    app.get(&missing).await.assert_status(404);
}
