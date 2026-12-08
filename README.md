# Laravel Image for Rust (`solutionforest/laravel-image-rust`)

Dynamic image manipulation library for [Laravel Rust](https://laravel.com/rust) — combining a fluent **Laravel PHP 13 `Illuminate\Image`-parity API**, SIMD resizing, rich color adjustments & preset filters, and a **signed on-the-fly dynamic URL route** (`GET /img/{*path}`) whose canonical URL grammar and HMAC-SHA256 signatures match [`solutionforest/laravel-image-go`](https://github.com/solutionforest/laravel-image-go) byte-for-byte.

- **License:** MIT
- **Default engine:** 100% pure Rust (`#![forbid(unsafe_code)]`, zero native C dependencies) using `image` + `fast_image_resize` (AVX2/NEON SIMD) + Rayon-parallel filters.
- **Optional lossy WebP:** `--features webp-lossy` (BSD-3-Clause `libwebp`).

## Installation

```toml
[dependencies]
solutionforest-laravel-image = { git = "https://github.com/solutionforest/laravel-image-rust" }
```

Register `ImageServiceProvider` in your Laravel Rust application:

```rust
use laravel::Application;
use laravel_image::ImageServiceProvider;

Application::configure().with_providers(|providers| {
    providers.add(ImageServiceProvider);
});
```

## 1. Fluent Manipulation API

```rust
use laravel_image::{Background, Filter, Format, Image, Position};

let image = Image::from_storage("avatars/photo.jpg", Some("public")).await?;

let path = image
    .cover_at(400, 400, Position::focal(0.5, 0.3))
    .sharpen(15)
    .contrast(10)
    .filter(Filter::Warm)
    .to_webp()
    .quality(82)
    .store_publicly("avatars", Some("public"))
    .await?;
```

### Supported Operations
- **Sources:** `from_storage`, `from_path`, `from_bytes` (`read`), `from_bytes_with_limit`, `from_base64` (raw or `data:` URI), `create`, `create_with_color`
- **Geometry:** `resize`, `scale`, `scale_down`, `cover`, `cover_at` (anchors or `Position::focal(x, y)`), `contain` / `contain_at` (hex or `Background::Dominant`), `crop`
- **Transforms & Filters:** `orient`, `rotate` (90/180/270 or arbitrary angle with hex/`dominant` fill), `flip_horizontal`, `flip_vertical`, `sharpen(0..=100)`, `contrast(-100..=100)`, `brightness(-100..=100)`, `gamma(0.1..=10.0)`, `saturation(-100..=100)`, `blur(0..=100)`, `pixelate(1..=100)`, `colorize(r, g, b)`, `grayscale`, `sepia`, `invert`, `filter(Filter::Warm | Cool | Vivid | Vintage | Noir | Grayscale | Sepia | Invert)`, `place` (watermark), `when` / `unless`
- **Extensibility:** `with_driver(Arc<dyn ImageDriver>)` and `transform(&dyn Transformation)`
- **Inspection & Outputs:** `width`, `height`, `dimensions`, `dominant_color`, `mime_type`, `extension`, `to_webp`, `to_jpg`/`to_jpeg`, `to_png`, `to_gif`, `to_avif`, `to_bmp`, `quality`, `optimize`, `to_bytes`, `to_base64`, `to_data_uri`, `save`, `store`, `store_as`, `store_publicly`, `store_publicly_as`, `into_response`

## 2. Dynamic On-the-Fly Signed URL Route

`ImageServiceProvider` mounts `GET /img/{*path}` with HMAC-SHA256 verification, decompression-bomb protection, disk caching, weak `ETag` + `304 Not Modified`, singleflight deduplication, core-bounded concurrency, and `Accept` header format negotiation (`fm=auto` + `Vary: Accept`).

```rust
use laravel_image::{Background, Filter, Fit, Position, Transform};

let signed_url = laravel_image::url(
    "photos/hero.jpg",
    &Transform::new()
        .width(800)
        .height(600)
        .dpr(2)
        .fit(Fit::Cover)
        .position(Position::focal(0.5, 0.3))
        .sharpen(15)
        .contrast(10)
        .filter(Filter::Warm)
        .auto_format()
        .quality(82),
)?;
// => /img/photos/hero.jpg?w=800&h=600&dpr=2&fit=cover&pos=0.50,0.30&sharpen=15&contrast=10&filter=warm&fm=auto&q=82&s=...
```

### Dynamic URL Query Parameters (Shared Rust + Go Spec)

| Param | Values | Notes |
| --- | --- | --- |
| `w`, `h` | positive integer | CSS pixels (multiplied by `dpr`) |
| `dpr` | `1..=4` | Default `1` (omitted) |
| `fit` | `scale-down`, `scale`, `cover`, `contain`, `resize` | Default `scale-down` |
| `pos` | `center`, `top`, `bottom`, `left`, `right`, `top-left`, `top-right`, `bottom-left`, `bottom-right`, or `fx,fy` (`0.00..=1.00`) | Default `center` |
| `crop` | `w,h,x,y` | Explicit pre-resize pixel crop |
| `bg` | `dominant` or hex (`ffffff`, `ff000080`) | Background for `contain` and `rot` |
| `rot` | `-359..=359` | Clockwise rotation degrees |
| `flip` | `h`, `v`, `hv` | Horizontal / vertical / both |
| `sharpen` | `1..=100` | Unsharp mask strength |
| `contrast` | `-100..=100` | Contrast adjustment |
| `brightness` | `-100..=100` | Brightness adjustment |
| `gamma` | `0.1..=10.0` | Gamma correction |
| `saturation` | `-100..=100` | Saturation adjustment |
| `blur` | `1..=100` | Gaussian blur |
| `pixelate` | `1..=100` | Mosaic block size |
| `filter` | comma-separated presets (`grayscale`, `sepia`, `invert`, `warm`, `cool`, `vivid`, `vintage`, `noir`) | Applied in order |
| `fm` | `auto`, `jpg`, `png`, `webp`, `avif`, `gif`, `bmp` | `auto` negotiates AVIF → WebP → fallback + `Vary: Accept` |
| `q` | `1..=100` | Encoding quality |
| `s` | 32-char lowercase hex | Required HMAC-SHA256 signature |

Clear cached derivatives via CLI:

```sh
laravel image:clear
laravel image:clear photos/hero.jpg
```

## Configuration (`IMAGE_*`)

| Env Var | Default | Description |
| --- | --- | --- |
| `IMAGE_MAX_PIXELS` | `40000000` | Max decoded or output pixel count |
| `IMAGE_MAX_DIMENSION` | `4000` | Max requested width/height after `dpr` |
| `IMAGE_QUALITY` | `80` | Default lossy quality |
| `IMAGE_FORMAT` | path ext / `jpg` | Default output format when `fm` is omitted |
| `IMAGE_SIGN_KEY` | `APP_KEY` | HMAC-SHA256 signing key |
| `IMAGE_SOURCE_DISK` | default disk | Storage disk for source images |
| `IMAGE_CACHE_DISK` | default disk | Storage disk for cached derivatives |
| `IMAGE_CACHE_PATH` | `.image-cache` | Subdirectory on cache disk |
| `IMAGE_MAX_AGE` | `31536000` | `Cache-Control` `max-age` seconds |
| `IMAGE_PRIVATE` | `false` | Emit `Cache-Control: private` |
| `IMAGE_ROUTE` | `/img` | Route prefix (empty disables route registration) |

## License

MIT — Copyright (c) 2026 Solution Forest Limited.
