//! Route-level benchmark for the signed `/img` cache-hit path and the cold (cache-miss)
//! animated pass-through / first-frame paths added in AHL-702.
//!
//! Run with:
//!
//! ```sh
//! cargo run --release --example bench_route
//! ```
//!
//! It drives the real Axum handler through the Laravel testing harness, so the numbers include
//! HMAC verification, cache lookup, and response construction — not just pixel work.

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

use std::time::Instant;

use image::{Rgba, RgbaImage};
use laravel::Application;
use laravel::storage::{self, Bytes};
use laravel::testing::prelude::*;
use laravel_image::{
    AnimationMode, Fit, Format, Image, ImageConfig, ImageServiceProvider, Transform, url,
};

const TEST_KEY: &str = "base64:solutionforest-test-key-32-bytes";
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

async fn build_app(mem_bytes: u64) -> Application {
    let app = Application::configure()
        .with_providers(|providers| {
            providers.add(ImageServiceProvider);
        })
        .with_config(move |config, _| {
            config.app.key = Some(TEST_KEY.to_owned());
            let img = config.section_mut::<ImageConfig>();
            img.max_dimension = 4000;
            img.max_pixels = 30_000_000;
            img.memory_cache_bytes = mem_bytes;
        })
        .create();
    app.boot().await.expect("boot app");
    app
}

async fn seed_source(app: &Application, path: &str, bytes: Vec<u8>) -> storage::FakeDisk {
    app.scope(async || {
        let fake = storage::fake("local").expect("fake disk");
        storage::disk("local")
            .expect("local disk")
            .put(path, Bytes::from(bytes))
            .await
            .expect("put source");
        fake
    })
    .await
}

async fn signed_url(app: &Application, path: &str, transform: Transform) -> String {
    app.scope(async || url(path, &transform).expect("sign url"))
        .await
}

async fn measure_route(app: &Application, signed: &str, iterations: u32, label: &str) {
    app.get(signed).await.assert_ok();

    for _ in 0..3 {
        app.get(signed).await.assert_ok();
    }
    let start = Instant::now();
    for _ in 0..iterations {
        app.get(signed).await.assert_ok();
    }
    let elapsed = start.elapsed();
    let per_micros = elapsed.as_secs_f64() * 1_000_000.0 / f64::from(iterations);
    println!("{label:<34} {iterations:>5} {per_micros:>10.1} us/op");
}

/// Times cold requests: the memory LRU is off and the cache disk is cleared before every
/// request (outside the timer), so each iteration takes the full cache-miss path.
async fn measure_route_cold(app: &Application, signed: &str, iterations: u32, label: &str) {
    let drop_cache = || {
        app.scope(async || {
            storage::disk("local")
                .expect("local disk")
                .delete_directory(".image-cache")
                .await
                .expect("drop cache");
        })
    };

    for _ in 0..3 {
        drop_cache().await;
        app.get(signed).await.assert_ok();
    }
    let mut total = std::time::Duration::ZERO;
    for _ in 0..iterations {
        drop_cache().await;
        let start = Instant::now();
        app.get(signed).await.assert_ok();
        total += start.elapsed();
    }
    let per_micros = total.as_secs_f64() * 1_000_000.0 / f64::from(iterations);
    println!("{label:<34} {iterations:>5} {per_micros:>10.1} us/op");
}

#[tokio::main]
async fn main() {
    println!("{:<34} {:>5} {:>10}", "scenario", "iters", "us/op");

    // Warm cache hit, memory cache disabled: every hit re-stats the source and reads the
    // derivative back from the cache disk.
    {
        let app = build_app(0).await;
        let _fake = seed_source(&app, "photos/hero.jpg", synthetic_source()).await;
        let signed = signed_url(
            &app,
            "photos/hero.jpg",
            Transform::new()
                .width(400)
                .height(400)
                .fit(Fit::Cover)
                .format(Format::Jpeg)
                .quality(82),
        )
        .await;
        measure_route(&app, &signed, 40, "cache hit (disk only)").await;
    }

    // Warm cache hit with the in-memory LRU: the derivative is served from memory.
    {
        let app = build_app(4 << 20).await;
        let _fake = seed_source(&app, "photos/hero.jpg", synthetic_source()).await;
        let signed = signed_url(
            &app,
            "photos/hero.jpg",
            Transform::new()
                .width(400)
                .height(400)
                .fit(Fit::Cover)
                .format(Format::Jpeg)
                .quality(82),
        )
        .await;
        measure_route(&app, &signed, 400, "cache hit (in-memory LRU)").await;
    }

    // Animated WebP, cold: default pass-through (no transform) versus explicitly flattening
    // the first frame. The memory LRU is off and the cache disk is cleared before every
    // request, so these measure the AHL-702 code paths rather than a cache hit.
    let animated = include_bytes!("../tests/fixtures/animated.webp").to_vec();
    {
        let app = build_app(0).await;
        let _fake = seed_source(&app, "anim/sticker.webp", animated.clone()).await;
        let signed = signed_url(&app, "anim/sticker.webp", Transform::new()).await;
        measure_route_cold(&app, &signed, 200, "animated WebP pass-through (cold)").await;
    }
    {
        let app = build_app(0).await;
        let _fake = seed_source(&app, "anim/sticker.webp", animated).await;
        let signed = signed_url(
            &app,
            "anim/sticker.webp",
            Transform::new()
                .width(200)
                .height(200)
                .fit(Fit::Cover)
                .animation(AnimationMode::First)
                .format(Format::Gif)
                .quality(82),
        )
        .await;
        measure_route_cold(&app, &signed, 200, "animated first frame -> GIF (cold)").await;
    }
}
