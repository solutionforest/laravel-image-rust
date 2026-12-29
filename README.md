# Laravel Image for Rust

[![crates.io](https://img.shields.io/crates/v/solutionforest-laravel-image.svg)](https://crates.io/crates/solutionforest-laravel-image)
[![docs.rs](https://img.shields.io/docsrs/solutionforest-laravel-image)](https://docs.rs/solutionforest-laravel-image)
[![CI](https://github.com/solutionforest/laravel-image-rust/actions/workflows/ci.yml/badge.svg)](https://github.com/solutionforest/laravel-image-rust/actions/workflows/ci.yml)
[![Security & Licenses](https://github.com/solutionforest/laravel-image-rust/actions/workflows/security.yml/badge.svg)](https://github.com/solutionforest/laravel-image-rust/actions/workflows/security.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![MSRV: 1.99](https://img.shields.io/badge/MSRV-1.99-orange.svg)](Cargo.toml)
[![Unsafe: Forbidden (default build)](https://img.shields.io/badge/unsafe-forbid-brightgreen.svg)](Cargo.toml)

**Dynamic, on-the-fly image manipulation for [Laravel Rust](https://laravel.com/rust).**

Crop, resize, sharpen, adjust contrast, and apply filters through either a fluent **Laravel PHP 13 `Illuminate\Image`-parity API** or a **signed HTTP transformation route** (`GET /img/{*path}`) whose canonical URL grammar and HMAC-SHA256 signatures match its Go sibling [`solutionforest/laravel-image-go`](https://github.com/solutionforest/laravel-image-go) byte-for-byte.

[![Copper sandstone cliffs frame a turquoise river at sunset](docs/assets/social.jpg)](https://solutionforest.github.io/laravel-image-rust/)

[Documentation](https://solutionforest.github.io/laravel-image-rust/) · [API reference (docs.rs)](https://docs.rs/solutionforest-laravel-image) · [crates.io](https://crates.io/crates/solutionforest-laravel-image) · [Quick start](https://solutionforest.github.io/laravel-image-rust/#quick-start) · [Signed image URLs](https://solutionforest.github.io/laravel-image-rust/#signed-urls)

> **Table of Contents**
> [Highlights](#highlights) · [Why This Library?](#why-this-library) · [Compatibility](#compatibility) · [Quick Start](#quick-start) · [Fluent API](#fluent-manipulation-api) · [Dynamic Signed URLs](#dynamic-on-the-fly-signed-urls) · [Image Drivers](#image-drivers) · [Background removal](#add-background-removal) · [Performance](#performance) · [Configuration](#configuration) · [Custom Drivers](#writing-your-own-driver) · [Quality & Testing](#quality--testing)

---

## Highlights

- **Pure-Rust image engine by default** — `#![forbid(unsafe_code)]`, zero C dependencies in the decode/transform/encode pipeline, SIMD Lanczos3 resizing (`fast_image_resize`), and Rayon-parallel color filters. (The built-in remote `from_url` source uses `reqwest` + `rustls` for TLS.)
- **Optional libvips driver, off by default** — `--features vips` + `IMAGE_DRIVER=vips` adds a hardening-focused libvips backend (shrink-on-load decode, libjpeg-turbo/libwebp/libheif encode) for ~1.35× faster cold JPEG and ~2× faster AVIF, without touching the default build or the signed URL contract.
- **Laravel PHP 13 fluent parity** — `from_storage`, `from_path`, `from_url`, `from_bytes`, `from_base64`, `cover_at` (anchors & focal points), `contain` (hex or automatic `dominant` color), `store` / `store_as` / `store_publicly`, `when` / `unless`, and `into_response`.
- **Full dynamic on-the-fly URL engine** — `GET /img/{*path}` supports crop, resize, DPR, rotate, flip, sharpen, contrast, brightness, gamma, saturation, blur, pixelate, named presets (`warm`, `cool`, `vivid`, `vintage`, `noir`, `grayscale`, `sepia`, `invert`), and `fm=auto` (`Accept` AVIF/WebP negotiation).
- **Expiring links, named URL presets & `srcset`** — optional signed `exp=<unix>` expiry, `p=<name>` presets from `IMAGE_PRESETS`, an `IMAGE_PRESETS_ONLY` lockdown mode, and width/DPR `srcset` helpers.
- **Production guardrails built in** — constant-time HMAC-SHA256 signature verification, strict query whitelist, pre-decode pixel limits (`IMAGE_MAX_PIXELS`), disk derivative caching, weak `ETag` + `304 Not Modified`, singleflight deduplication, core-bounded concurrency, and `laravel image:clear`.
- **TinyPNG & Cloudflare Images parity** — perceptual `q=auto*` (SSIMULACRA2), MIT palette-quantized PNG (≥50% smaller on UI/icon PNGs, transparency preserved), `pos=smart` saliency cropping, `trim`, opt-in `Cache-Tag`/`Surrogate-Key` purge headers, and a ThumbHash LQIP helper.
- **[Background removal](#add-background-removal)** — the optional `rmbg` add-on creates transparent PNGs and solid-color backgrounds locally. You can also [write a custom addon](#write-a-custom-addon) for your own effects.
- **Cross-language contract** — shares `contracts/golden-vectors.json` with [`solutionforest/laravel-image-go`](https://github.com/solutionforest/laravel-image-go), so Rust and Go services behind the same CDN generate and verify identical signed URLs.

---

## Why This Library?

Neither official `laravel-rust` (v0.7) nor `go.laravel.com` (v0.7) ships a first-party image manipulation package yet—Laravel's built-in `Illuminate\Image` is PHP-only and does not include a dynamic URL route or rich color filters.

| Capability | Laravel PHP `Image` | Community Rust Crates | `solutionforest/laravel-image-rust` |
| --- | :---: | :---: | :---: |
| Runs natively in Laravel Rust (`laravel-rust 0.7`) | No (PHP) | Yes | **Yes** |
| Fluent Laravel API (`from_storage`, `store*`, `dominant_color`) | Yes | Partial | **Yes** |
| Signed `/img/{*path}` with crop, sharpen, contrast & filters | No | Resize/fit only | **Full pipeline** |
| `fm=auto` (`Accept` AVIF/WebP negotiation + `Vary: Accept`) | No | No | **Yes** |
| Pluggable `ImageDriver` & custom `Transformation` hooks | Yes | No | **Yes** |
| Identical signed URL contract with Laravel Go | No | No | **Yes (shared golden vectors)** |

---

## Compatibility

| `laravel-image-rust` | `laravel-rust` | Rust |
| --- | --- | --- |
| `main` (next release) | 0.7 | 1.99+ |
| `v0.3.0` | 0.4 | 1.99+ |
| `v0.2.0` | 0.4 | 1.99+ |
| `v0.1.0` | 0.2 | 1.99+ |

The library tracks Laravel Rust minor releases; because `laravel-rust` is pre-1.0, each new minor requires a matching library release.

---

## Quick Start

### 1. Add the dependency

Run this command in your application's directory to install the [core crate](https://crates.io/crates/solutionforest-laravel-image).

```sh
cargo add solutionforest-laravel-image@0.3
```

Cargo updates `[dependencies]` in `Cargo.toml` automatically. Import the library as `laravel_image`, for example `use laravel_image::Image;`.

> **Optional background removal** — [Add the ONNX addon](#add-background-removal) for transparent cut-outs or solid backgrounds.
>
> **Optional libvips driver:** add `features = ["vips"]` and set `IMAGE_DRIVER=vips` for faster cold thumbnails and AVIF. See [Image Drivers](#image-drivers).
>
> **Optional lossy WebP encoding:** enable `--features webp-lossy` (uses BSD-3-Clause `libwebp`, requires a C compiler). Default pure-Rust WebP uses lossless encoding, and AVIF encoding is built in via pure-Rust `ravif`.

### 2. Register `ImageServiceProvider`

```rust
use laravel::Application;
use laravel_image::ImageServiceProvider;

Application::configure().with_providers(|providers| {
    providers.add(ImageServiceProvider);
});
```

### 3. Manipulate fluently or generate a signed URL

```rust
use laravel_image::{Filter, Fit, Image, Position, Transform};

// Fluent storage pipeline
let saved_path = Image::from_storage("uploads/photo.jpg", Some("public"))
    .await?
    .cover_at(400, 400, Position::focal(0.5, 0.3))
    .sharpen(15)
    .contrast(10)
    .filter(Filter::Warm)
    .to_webp()
    .quality(82)
    .store_publicly("avatars", Some("public"))
    .await?;

// Or serve dynamically on the fly via GET /img/{*path}
let signed = laravel_image::url(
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
```

---

## Fluent Manipulation API

Every operation is chainable and returns an updated `Image`:

### Sources & Creation
```rust
let a = Image::from_storage("photos/hero.jpg", None).await?;
let b = Image::from_path("assets/logo.png")?;
let c = Image::from_bytes(&raw_bytes)?;
let d = Image::from_bytes_with_limit(&raw_bytes, 16_000_000)?;
let e = Image::from_base64("data:image/png;base64,...")?;
// HTTPS-only, SSRF-guarded remote source (Laravel PHP `fromUrl` parity)
let f = Image::from_url("https://images.example.com/hero.jpg").await?;
let g = Image::from_url_with(
    "https://images.example.com/hero.jpg",
    &RemoteSource {
        allowed_hosts: vec!["images.example.com".to_owned(), "*.cdn.example.com".to_owned()],
        max_bytes: 16 << 20,
        ..RemoteSource::default()
    },
).await?;
let h = Image::create_with_color(800, 600, Color::rgb(18, 24, 38));
```

`from_url` / `from_url_with` are the fluent API only; the signed HTTP route never fetches remote sources in v1. They are HTTPS-only by default, honour an optional host allowlist, reject loopback/private/link-local/metadata addresses (re-checked on every redirect, max 3 hops), cap body size and duration, and validate the response content type before decoding.

### Geometry, Crops & Orientation
```rust
let img = img
    .orient()                                                  // EXIF auto-orient (applied on decode)
    .crop(600, 400, 50, 20)                                    // Explicit pixel crop (w, h, x, y)
    .cover_at(400, 400, Position::focal(0.5, 0.25))            // Smart fill + focal crop
    .contain(500, 500, Background::Dominant)                   // Fit inside canvas with dominant fill
    .scale_down(Some(1200), None)                              // Fit within max width without upscaling
    .rotate(90, Background::Color(Color::WHITE))               // Fast 90/180/270 or arbitrary angle
    .flip_horizontal();                                        // Or .flip_vertical() / .flip(Flip::Both)
```

### Adjustments, Presets, Watermarks & Conditionals
```rust
let img = img
    .brightness(8)            // -100..=100
    .contrast(12)             // -100..=100
    .gamma(1.1)               // 0.1..=10.0
    .saturation(15)           // -100..=100
    .sharpen(20)              // 0..=100
    .blur(0)                  // 0..=100
    .pixelate(1)              // 1..=100
    .colorize(5, 0, -5)       // RGB shifts (-100..=100 each)
    .filter(Filter::Vivid)    // Warm | Cool | Vivid | Vintage | Noir | Grayscale | Sepia | Invert
    .place(&watermark, Position::BottomRight, 16, 16, 75)
    .when(is_thumbnail, |i| i.sharpen(10))
    .unless(keep_color, Image::grayscale);
```

### Inspection & Outputs
```rust
let (w, h) = img.dimensions();
let avg = img.dominant_color();             // e.g. Color { r, g, b, a }

let bytes    = img.to_webp().quality(82).to_bytes()?;
let data_uri = img.to_png().to_data_uri()?;
let response = img.to_avif().quality(70).into_response()?.max_age(86_400);

img.save("out/thumb.jpg")?;
let path = img.store_publicly("avatars", None).await?;
let named = img.store_publicly_as("avatars", "user-42.webp", None).await?;
```

---

## Dynamic On-the-Fly Signed URLs

```mermaid
flowchart LR
    Req["GET /img/{*path}?w&h&crop&sharpen&filter&fm=auto&s=..."] --> Sig["Verify HMAC-SHA256 + Bounds"]
    Sig --> ETag{"If-None-Match?"}
    ETag -- "Match" --> R304["304 Not Modified"]
    ETag -- "Miss" --> Cache{"Disk Cache Hit?"}
    Cache -- "Hit" --> Resp["200 OK (ETag, Vary: Accept, Cache-Control)"]
    Cache -- "Miss" --> SF["Singleflight + Core Semaphore"]
    SF --> Pipe["Decode -> Crop/Fit -> Filters -> Encode"]
    Pipe --> Store["Write Cache Derivative"] --> Resp
```

### Query Parameter Reference (Shared Rust + Go Spec)

| Parameter | Accepted Values | Description |
| --- | --- | --- |
| `w`, `h` | positive integer (`w=auto` supported) | Target CSS pixels (multiplied by `dpr`); `w=auto` selects a responsive width from Client Hints (`Sec-CH-Width`/`Width`/`Viewport-Width`) using `IMAGE_AUTO_WIDTHS` |
| `dpr` | `1..=4` | Device pixel ratio (default `1`, omitted) |
| `fit` | `scale-down`, `scale`, `cover`, `contain`, `resize` | Resize strategy (default `scale-down`) |
| `pos` | `center`, `top`, `bottom`, `left`, `right`, `top-left`, `top-right`, `bottom-left`, `bottom-right`, `smart`, or `fx,fy` (`0.00..=1.00`) | Focal anchor for `cover` / `contain`. `smart` picks a content-aware saliency point (edge-energy + centre bias); `face` uses the driver's optional face detector or the in-tree skin-tone heuristic, falling back to saliency |
| `crop` | `w,h,x,y` | Explicit pre-resize pixel crop |
| `trim` | `true` or `1..=100` | Auto-trim a solid/transparent border before resize; the number is the per-channel tolerance |
| `bg` | `dominant`, `transparent`, or hex (`ffffff`, `ff000080`) | Background fill for `contain` and `rot` |
| `rot` | `-359..=359` | Clockwise rotation in degrees |
| `flip` | `h`, `v`, `hv` | Horizontal, vertical, or both |
| `sharpen` | `1..=100` | Unsharp mask strength |
| `contrast` | `-100..=100` | Contrast adjustment |
| `brightness` | `-100..=100` | Brightness adjustment |
| `gamma` | `0.1..=10.0` | Gamma curve correction |
| `saturation` | `-100..=100` | Color saturation adjustment |
| `blur` | `1..=100` | Separable Gaussian blur |
| `pixelate` | `1..=100` | Mosaic block size |
| `filter` | comma-separated: `grayscale`, `sepia`, `invert`, `warm`, `cool`, `vivid`, `vintage`, `noir` | Named filter presets applied in order |
| `fm` | `auto`, `jpg`, `png`, `webp`, `avif`, `gif`, `bmp` | `auto` negotiates AVIF -> WebP -> fallback + `Vary: Accept` |
| `q` | `1..=100` or `auto`, `auto:eco`, `auto:best` | Fixed lossy quality, or perceptual auto-quality targeting SSIMULACRA2 ≥ 80 / 70 / 88 via a bounded encode search |
| `icc` | `strip`, `keep` | Drop or keep the source ICC colour profile (default: keep; EXIF/GPS is always stripped). With `fm=auto` a non-sRGB profile falls back to WebP so the profile survives AVIF's encoder limitation |
| `anim` | `first` | Explicitly flatten an animated GIF/WebP to its first frame. Without it, identity requests serve the animated original verbatim and GIF→GIF resizes keep every frame |
| `p` | a name from `IMAGE_PRESETS` | Expands the named preset first; explicit params override it |
| `exp` | positive unix timestamp | Optional expiry bound into the HMAC; `403` once passed |
| `progressive` | `true` or `false` | Enable progressive JPEG or interlaced PNG output (requires `IMAGE_DRIVER=vips`; pure driver returns 400) |
| `metadata` | `strip`, `copyright`, `keep` | Metadata policy: default strips EXIF/GPS/XMP/IPTC/C2PA; `copyright` preserves XMP/IPTC/C2PA (JPEG/PNG); `keep` also preserves EXIF (JPEG/PNG) |
| `addon` | addon name (`[A-Za-z0-9_.-]+`) | Optional registered addon/plugin (`register_addon` / `RegisterAddon`); runs after transform/overlay before encoding |
| `addon_opt` | percent-encoded string | Optional decoded options passed to the selected addon (requires `addon`) |
| `border` | `<width>[,<color>]` | Draw a solid border (`1..=1000` px) in a hex/`transparent` color (default white) around the output |
| `radius` | `0..=1000` | Round the output corners with an anti-aliased alpha mask |
| `pad` | `<all>` or `<v>,<h>` or `<t>,<r>,<b>,<l>` | Expand the canvas around the output using the `bg` color (default transparent) |
| `overlay` | `<path>[,<opacity>[,<anchor>[,<x>,<y>]]]` | Place an overlay asset from the source disk (signed URLs only; not supported on animated output) |
| `remote` | percent-encoded HTTPS URL | Fetch the source from an allowlisted remote origin (`IMAGE_REMOTE_HOSTS`) instead of the source disk; reuses the SSRF guards |
| `s` | 32-char lowercase hex | Required truncated HMAC-SHA256 signature |

### Expiring Links, Named Presets & `srcset`

```rust
use std::time::{SystemTime, UNIX_EPOCH};
use laravel_image::{Fit, Transform, preset_url, srcset, srcset_dpr, url_until};

let expires_at = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() + 3_600;
let expiring = url_until("photos/hero.jpg", &Transform::new().width(800).fit(Fit::Cover), expires_at)?;

// Configure presets via IMAGE_PRESETS; `preset_url` reads them (and the signing key) from config.
let thumb = preset_url("photos/hero.jpg", "thumb", &Transform::new())?; // -> /img/photos/hero.jpg?p=thumb&s=...

// Responsive helpers return signed srcset strings. Widths/DPRs default to 320/640/960/1280 and 1x/2x/3x.
let widths = srcset("/img", key, "photos/hero.jpg", &Transform::new().fit(Fit::Cover), &[])?;
let dpis = srcset_dpr("/img", key, "photos/hero.jpg", &Transform::new().fit(Fit::Cover), &[])?;
```

A preset expands before the cache key is hashed, so a preset URL and its explicit equivalent share one cache file, and `exp` is omitted from the cache key so different expiry links reuse the same derivative. In `IMAGE_PRESETS_ONLY=true` mode only `p`, `exp`, and `s` are accepted; raw `w`/`h`/`filter`/... params return `400`, which prevents cache-busting with arbitrary signed variants.

### Derivative Aliases

When the served format differs from the negotiated one — animated fallbacks (`fm=auto` + `Accept: image/webp` serving an animated GIF) and the non-sRGB ICC fallback (AVIF → WebP) — the route writes a tiny `{key_hash}.alias` file beside the derivative. It holds `<format> <serve_hash>` on one ASCII line (and is mirrored in the in-memory cache when enabled), so repeat requests resolve to the real cached derivative and return `304` or the bytes without fetching the source again. Aliases live in the same cache directory, so `image:clear` removes them, and a changed source (size/mtime) produces a new `key_hash` that never reuses a stale alias.

### Clearing Cached Derivatives

```sh
laravel image:clear                   # Clear entire cache directory
laravel image:clear photos/hero.jpg   # Clear derivatives for a specific image or folder
```

### Compression & Delivery Parity (`q=auto*`, PNG, `pos=smart`, `trim`, CDN tags, ThumbHash)

```rust
use laravel_image::{AutoQuality, Fit, Image, Position, Transform};

// Perceptual auto-quality: the smallest quality meeting the tier's SSIMULACRA2 target.
let t = Transform::new().width(800).fit(Fit::Cover).auto_quality(AutoQuality::Eco);

// Smart attention crop and auto-trim run before the resize/cover step. With the libvips driver
// (IMAGE_DRIVER=vips) they use libvips' native smartcrop (attention) and find_trim; the pure
// driver uses the in-tree saliency focal point and edge scanner.
let smart = Transform::new().width(400).height(400).fit(Fit::Cover).position(Position::Smart);
let trimmed = Transform::new().width(300).trim(25);

// PNG is palette-quantized (Floyd–Steinberg dithering, per-entry alpha, best DEFLATE + adaptive
// filtering) only when a quality below 100 is requested: q=1..99 or q=auto* in the URL, or
// .quality()/encode() in code. Without one, and at q=100, PNG stays 32-bit lossless (and keeps ICC).
let thumbnail = Image::from_bytes(&png)?.quality(80).to_bytes()?;

// ThumbHash LQIP: ~25 bytes, Base64, and a ready-to-use blurred data URI.
let hash = Image::from_bytes(&bytes)?.thumbhash();
let placeholder = Image::from_bytes(&bytes)?.thumbhash_data_uri()?;
```

Set `IMAGE_CACHE_TAGS=true` to add `Cache-Tag: img,img:<sha256-prefix>` and the equivalent
`Surrogate-Key` on both `200` and `304`, so a CDN can purge every variant of one source image in a
single API call.

---

## Configuration

All settings load automatically from environment variables via Laravel Rust's `Section` config:

| Env Var | Default | Description |
| --- | --- | --- |
| `IMAGE_MAX_PIXELS` | `40000000` | Maximum decoded or output pixel count (`w * h`) |
| `IMAGE_MAX_DIMENSION` | `4000` | Maximum requested width or height after `dpr` |
| `IMAGE_QUALITY` | `80` | Default lossy encoding quality (`1..=100`) |
| `IMAGE_FORMAT` | source ext / `jpg` | Default output format when `fm` is omitted |
| `IMAGE_SIGN_KEY` | `APP_KEY` | HMAC-SHA256 signing key (redacted in `Debug`) |
| `IMAGE_SOURCE_DISK` | default disk | Storage disk for source images |
| `IMAGE_CACHE_DISK` | default disk | Storage disk for cached derivatives |
| `IMAGE_CACHE_PATH` | `.image-cache` | Subdirectory inside cache disk |
| `IMAGE_MAX_AGE` | `31536000` | `Cache-Control` `max-age` seconds |
| `IMAGE_PRIVATE` | `false` | Emit `Cache-Control: private` instead of `public, immutable` |
| `IMAGE_ROUTE` | `/img` | Route prefix (set empty string `""` to disable automatic route) |
| `IMAGE_PRESETS` | none | Named presets: `name=query` pairs separated by `;` (e.g. `thumb=w=200&h=200&fit=cover&fm=auto`). Names must match `[A-Za-z0-9_.-]+`; definitions may not contain `p`, `s`, or `exp` (set expiry per link instead) |
| `IMAGE_PRESETS_ONLY` | `false` | Reject raw visual params and only allow `p`/`exp` (with `s`) |
| `IMAGE_AVIF_SPEED` | `8` | AVIF encode speed `0` (best) .. `10` (fastest) |
| `IMAGE_MEMORY_CACHE_BYTES` | `0` (off) | Byte budget for an optional in-memory derivative LRU; when set, also enables a 2s source-metadata cache so warm requests skip storage entirely |
| `IMAGE_CACHE_STORE` | unset (off) | Name of a `laravel-rust` cache store (for example `redis`) used as a shared tier between memory and the cache disk |
| `IMAGE_CACHE_STORE_MAX_BYTES` | `262144` | Largest encoded derivative kept in that store; bigger images stay on the cache disk only |
| `IMAGE_CACHE_STORE_TTL` | `86400` | Seconds before a shared-store entry expires |
| `IMAGE_STRIP_ICC` | `false` | Strip ICC colour profiles from output by default (override per link with `icc=keep`) |
| `IMAGE_MAX_FRAMES` | `200` | Maximum frames decoded/resized for an animated GIF; more frames (or total pixels across frames above `IMAGE_MAX_PIXELS`) return `422` |
| `IMAGE_DRIVER` | `pure` | Image driver: `pure` (zero C dependencies) or `vips` (requires `--features vips` and libvips ≥ 8.15; fails at boot otherwise) |
| `IMAGE_CACHE_TAGS` | `false` | Emit deterministic `Cache-Tag` and `Surrogate-Key` headers (`img,img:<sha256-prefix-of-path>`) on `200`/`304` for one-call CDN purges |
| `IMAGE_AUTO_WIDTHS` | `320,640,960,1280` | Responsive width breakpoints for `w=auto` (comma separated) |
| `IMAGE_REMOTE_HOSTS` | none | Comma-separated host allowlist for signed `remote=` source URLs (exact or `*.example.com`); empty disables remote sources |

### Metadata & animation limitations

- EXIF/XMP is never re-encoded. Animated pass-through strips WebP `EXIF`/`XMP ` chunks and GIF `XMP DataXMP` application extensions (keeping `NETSCAPE2.0` and other blocks), and strips `ICCP` with `icc=strip`. A malformed container that cannot be walked to its end is refused rather than served unsanitised.
- The pure-Rust AVIF encoder cannot embed an ICC profile. When `fm=auto` (including presets and the default `IMAGE_FORMAT`) resolves to AVIF while `icc` is kept and the source carries a non-sRGB profile (Display P3, Adobe RGB, …), the route serves WebP instead so colours are preserved. An explicit `fm=avif` is still honoured and drops the profile (documented limitation); `icc=strip` makes AVIF safe.
- Animated GIF and WebP sources are resized frame-by-frame. Rust re-encodes animated WebP sources as animated GIF because its pure WebP encoder is single-frame; use `anim=first` to flatten instead.

> **Progressive JPEG / interlaced PNG:** supported with `progressive=true` when the optional libvips driver is active (`--features vips` + `IMAGE_DRIVER=vips`). The default pure driver has no progressive encoder and returns a clear `400` (`UnsupportedFormat`).

---

## Image Drivers

Every decode and encode goes through an `ImageDriver`. Two drivers ship with the crate; you can also plug in your own.

| Driver | Enable | Native deps | Best for |
| --- | --- | --- | --- |
| `PureRustDriver` (**default**) | nothing (`IMAGE_DRIVER=pure`) | none, `#![forbid(unsafe_code)]` | portable static binaries, scratch/distroless images, cross-compiling |
| `VipsDriver` (built-in, optional) | `--features vips` **and** `IMAGE_DRIVER=vips` | system libvips ≥ 8.15 (LGPL-2.1, dynamically linked) | cold-path throughput: ~1.35× faster JPEG thumbnails, ~2× faster AVIF |

Both drivers produce the same signed URLs, the same cache keys and the same behaviour (pixel limits, EXIF orientation, ICC handling, metadata stripping, animation rules, error codes), so you can switch per environment without changing any links. A shared conformance suite (`tests/conformance.rs`) runs against both drivers and requires PSNR ≥ 35 dB between them.

### Using the built-in libvips driver

**1. Install libvips ≥ 8.15** (the version is checked at boot):

```sh
# Debian / Ubuntu
sudo apt-get install -y libvips-dev

# macOS (Homebrew)
brew install vips

# Alpine / Docker (build stage)
apk add --no-cache vips-dev build-base pkgconf
# Alpine / Docker (runtime stage)
apk add --no-cache vips vips-heif   # vips-heif adds AVIF encoding via libheif
```

**2. Compile with the `vips` feature:**

```toml
[dependencies]
solutionforest-laravel-image = { version = "0.3", features = ["vips"] }
```

or `cargo build --release --features vips`.

**3. Select it at runtime:**

```sh
IMAGE_DRIVER=vips   # default is `pure`
```

That is all the signed `/img` route needs. `ImageServiceProvider` builds the driver once at boot (initialising and version-checking libvips), and the route, `Image::from_storage` and `Image::from_url` all use it. If `IMAGE_DRIVER=vips` is set in a build **without** `--features vips`, or libvips is missing or too old, boot fails with a clear error (for example "rebuild with `--features vips`"). It never silently falls back to the pure driver.

**4. Use it from code (optional).** The fluent API takes any driver explicitly:

```rust
use std::sync::Arc;
use laravel_image::{DriverKind, Fit, Image, ImageDriver};

// Same rules as IMAGE_DRIVER: errors if the feature is off or libvips is unusable.
let driver: Arc<dyn ImageDriver> = DriverKind::Vips.build()?;

// Decode with libvips, resize/filter in the shared pipeline, encode with libvips.
let thumb = Image::from_bytes_with_driver(&bytes, 40_000_000, Arc::clone(&driver))?
    .cover(400, 400)
    .sharpen(10)
    .to_jpeg()
    .quality(82)
    .to_bytes()?;

// Fastest path: hint the target size so libvips can shrink-on-load (JPEG DCT scaling).
let hinted = Image::from_bytes_with_limit_and_hint_and_driver(
    &bytes, 40_000_000, Some((400, 400)), Arc::clone(&driver),
)?
.cover(400, 400)
.to_bytes()?;

// Switch only the encoder of an existing image (like Laravel PHP's `->using('vips')`).
let avif = Image::from_path("hero.png")?.with_driver(driver).encode(laravel_image::Format::Avif, 60)?;
```

With the feature enabled you can also use `laravel_image::VipsDriver::shared()` directly. It returns the process-wide `Arc<VipsDriver>`, because libvips may only be initialised once per process. Inside a Laravel app, `config.resolve_driver()` on `ImageConfig` returns whichever driver `IMAGE_DRIVER` selected.

**What it does.** Decoding uses libvips shrink-on-load (JPEG DCT `shrink=`), which is where most cold-path time goes. Encoding uses libvips savers (libjpeg-turbo, libwebp, and libheif for AVIF) with the ICC profile attached. Resize and filters stay in the shared Rust pipeline. GIF/BMP encoding and BMP decoding are delegated to the pure driver. AVIF falls back to the pure encoder when the system libvips has no libheif AV1 encoder.

**Security.** libvips is opt-in because it is a large C library that parses untrusted input. The driver:
- only calls the loaders for supported formats (JPEG, PNG, WebP, GIF, HEIF/AVIF, BMP), after sniffing the bytes;
- blocks untrusted loaders (SVG, PDF, ImageMagick, TIFF, RAW, FITS, …) with `vips_block_untrusted_set(TRUE)`;
- disables the operation cache (`vips_cache_set_max(0)`);
- runs libvips single-threaded per operation, because the crate's CPU semaphore already bounds parallelism.

All `unsafe` lives in `src/vips.rs`, with a `SAFETY:` note on each block. The default build still forbids `unsafe` crate-wide.

**Licensing.** The `libvips` Rust bindings are MIT. The native **libvips** library is **LGPL-2.1** and is dynamically linked by your process; it is not compiled into this crate, which stays MIT.

**When to choose it.** Pick `vips` when cold-path throughput matters (many unique derivatives, AVIF-heavy traffic, no CDN in front) and you can ship a native library. Keep the default pure driver for portable, dependency-free binaries. Warm requests come from the cache with either driver, so they perform the same.

### Writing your own driver

Implement `ImageDriver` to plug in another codec backend (for example a hardware encoder or a different JPEG library). Only `dimensions`, `decode` and `encode` are required. Override `decode_with_hint` to shrink-on-load, and `encode_with_icc` to keep colour profiles. Delegate anything you don't handle to `PureRustDriver`:

```rust
use std::sync::Arc;
use image::RgbaImage;
use laravel_image::{DecodedImage, Error, Format, Image, ImageDriver, PureRustDriver};

#[derive(Debug)]
struct MyDriver;

impl ImageDriver for MyDriver {
    fn dimensions(&self, bytes: &[u8]) -> Result<(u32, u32), Error> {
        PureRustDriver.dimensions(bytes)
    }

    fn decode(&self, bytes: &[u8], max_pixels: u64) -> Result<DecodedImage, Error> {
        // Must reject sources above `max_pixels` before allocating, and apply EXIF orientation.
        PureRustDriver.decode(bytes, max_pixels)
    }

    fn encode(&self, image: &RgbaImage, format: Format, quality: u8) -> Result<Vec<u8>, Error> {
        match format {
            Format::Jpeg => my_fast_jpeg::encode(image, quality), // your codec here
            other => PureRustDriver.encode(image, other, quality),
        }
    }
}

let driver: Arc<dyn ImageDriver> = Arc::new(MyDriver);
let image = Image::from_bytes_with_driver(&bytes, 40_000_000, Arc::clone(&driver))?;
// or switch an existing image: image.with_driver(driver)
```

> `IMAGE_DRIVER` only selects the built-in drivers (`pure` / `vips`). A custom driver is used through the fluent API (`from_bytes_with_driver`, `with_driver`). Keep the same pixel-limit, orientation and metadata rules as the built-in drivers so derivatives stay consistent.

### Custom transformations

Hook custom pixel algorithms into any chain via `Transformation`. These run in the shared pipeline, so they work with every driver:

```rust
use laravel_image::{Error, Image, Transformation};

#[derive(Debug)]
struct RedTint;

impl Transformation for RedTint {
    fn apply(&self, image: &mut image::RgbaImage) -> Result<(), Error> {
        for px in image.pixels_mut() {
            px.0[0] = px.0[0].saturating_add(30);
        }
        Ok(())
    }
}

let tinted = img.transform(&RedTint)?;
```

---

## Addons & plugins

### Add background removal

The [`rmbg` add-on](https://crates.io/crates/solutionforest-laravel-image-rmbg) runs on your server. It can turn a photo into a transparent cut-out or place the subject against a solid color. It ships as a separate crate in this repository, so the core library stays free of ONNX dependencies.

![A kingfisher on its original background, a checkerboard showing PNG transparency, and a pale blue background](https://raw.githubusercontent.com/solutionforest/laravel-image-rust/8d5e281cd8d0cb0bdd5c50133ce2c1a83bcbc027/docs/assets/rmbg.png)

*The same [kingfisher photo](https://commons.wikimedia.org/wiki/File:Branch-bird-wing-wildlife-portrait.jpg) (CC0), cropped and processed with U2Netp. The checkerboard shows transparency.*

#### 1. Install the add-on

After [Quick Start](#quick-start), add the companion crate alongside core 0.3.

```sh
cargo add solutionforest-laravel-image-rmbg@0.1
```

Use the same source for both crates so they share the addon registry. If you track `main`, add both from Git with `cargo add --git https://github.com/solutionforest/laravel-image-rust solutionforest-laravel-image solutionforest-laravel-image-rmbg`.

#### 2. Set up the runtime and model

Install [ONNX Runtime](https://github.com/microsoft/onnxruntime/releases) 1.31+ for your platform and download [u2netp.onnx](https://github.com/danielgatis/rembg/releases/download/v0.0.0/u2netp.onnx). The build downloads neither file. Set both paths in your application environment. This example uses Linux with ONNX Runtime 1.31.1.

```sh
export RMBG_RUNTIME=/opt/onnxruntime/lib/libonnxruntime.so.1.31.1
export RMBG_MODEL=/opt/models/u2netp.onnx
```

Check the license for your model weights. The [U-2-Net project](https://github.com/xuebinqin/U-2-Net) uses Apache-2.0. [BRIA RMBG-1.4](https://huggingface.co/briaai/RMBG-1.4) requires separate terms for commercial use.

#### 3. Save a cut-out

Register the add-on once at startup, before other code initializes ONNX Runtime. Pass `""` for the default soft mask or `bg=d6e3ff` for the blue background shown above.

```rust
use std::sync::Arc;
use laravel_image::{Error, Image, register_addon};
use laravel_image_rmbg::RmbgAddon;

fn main() -> Result<(), Error> {
    register_addon(Arc::new(RmbgAddon::from_env()?))?;

    let photo = Image::from_path("kingfisher.jpg")?;
    photo.clone().apply_addon("rmbg", "")?.save("cutout.png")?;
    photo.apply_addon("rmbg", "bg=d6e3ff")?.save("blue.jpg")?;
    Ok(())
}
```

#### 4. Generate a signed URL

Pass the signing key from your server configuration. The helper encodes the comma-separated options and signs the result.

```rust
use laravel_image::{Format, Transform, signed_url};

fn cutout_url(key: &str) -> Result<String, laravel_image::Error> {
    let transform = Transform::new()
        .format(Format::Png)
        .addon("rmbg", "threshold=100,binary=true");
    signed_url("/img", key, "kingfisher.jpg", &transform)
}
```

| Option | Effect |
| --- | --- |
| `threshold=10` | Clear mask values at or below 10 and rescale the rest. Accepts 0–255. Defaults to 0 for soft masks. |
| `binary=true` | Keep source alpha above the threshold and clear the rest. The default binary threshold is 128. |
| `bg=d6e3ff` | Composite onto an opaque six-digit RGB color. Omit for transparency. |

Use `fm=png` or `fm=webp` to preserve transparency. JPEG drops alpha and `fm=auto` can fall back to JPEG. For animated sources, set `anim=first`.

See the [add-on guide](addons/rmbg/README.md#configure-inference) for model presets, session limits and CPU threads. When switching models, restart workers and run `laravel image:clear` because the cache key excludes the model file.

### Write a custom addon

Register a named `ImageAddon` for custom post-processing. The route runs it after transforms and overlays, before encoding. The derivative cache and metrics apply automatically. Unknown addons return `400`.

```rust
use std::sync::Arc;
use laravel_image::{Error, Image, ImageAddon, register_addon};

#[derive(Debug)]
struct Monochrome;

impl ImageAddon for Monochrome {
    fn name(&self) -> &str { "mono" }
    fn apply(&self, image: Image, _options: &str) -> Result<Image, Error> {
        Ok(image.grayscale())
    }
}

register_addon(Arc::new(Monochrome))?;
```

Use `addon=mono` in a signed URL or call `image.apply_addon("mono", "")?`. The optional `addon_opt` parameter reaches `apply` as a decoded string.

## Observability, warming & shared cache

- **Metrics:** the route tracks requests, cache hits/misses, transforms, errors and bytes served. Read a snapshot with `laravel_image::metrics()` (Rust) or `manager.Metrics()` (Go); reset with `reset_metrics()` / `manager.ResetMetrics()`.
- **Prewarming:** run `laravel image:warm <path> [query]` (Rust) or `go run . image:warm <path> [query]` (Go) to generate and cache a derivative through the same signed-route pipeline before traffic arrives.
- **Shared/distributed cache:** point `IMAGE_CACHE_DISK` at a shared object-store disk (S3/R2/GCS) so every app node reuses the same derivatives; keep `IMAGE_MEMORY_CACHE_BYTES` as a per-node hot LRU and use `Cache-Tag`/`Surrogate-Key` for CDN purges.

### Shared Redis cache tier

Point `IMAGE_CACHE_DISK` at S3/R2/GCS so every node shares generated images, then add Redis in front of it for small, hot derivatives:

```env
CACHE_STORE=redis              # or any store defined in your cache config
IMAGE_CACHE_STORE=redis        # enables the shared tier
IMAGE_CACHE_STORE_MAX_BYTES=262144
IMAGE_CACHE_STORE_TTL=86400
```

Lookup order is **memory → Redis → cache disk → generate**. Thumbnails and alias records (up to `IMAGE_CACHE_STORE_MAX_BYTES`) are served from Redis without an S3 request; larger images stay on the disk. The tier is opt-in, needs `laravel-rust`'s `redis` feature in your app, and any Redis error silently falls back to the disk path.

Notes: values are stored base64-encoded (about 33% overhead). `laravel image:clear` clears the disk and in-process memory but not Redis entries, which expire after `IMAGE_CACHE_STORE_TTL`; a changed source or transform produces a new key anyway. De-duplication of concurrent cold requests is still per process.

## Performance

[`examples/bench.rs`](examples/bench.rs) measures the exact decode → transform → encode pipeline the signed `/img` route executes on a cache miss. Reproduce it with:

```sh
cargo run --release --example bench
```

### Latest results (December 2026)

Cold cache-miss path for a 6 MP JPEG (3000×2000, 1.79 MiB) on an Apple M3 Max with rustc 1.99.1 `--release`, comparing the default build with `--features vips` + `IMAGE_DRIVER=vips`:

| Scenario | Pure (default) | libvips | Speed-up |
| --- | :---: | :---: | :---: |
| Cover 400×400 → JPEG q82 (shrink-on-load) | 25.2 ms | **18.6 ms** (best 18.4 ms) | 1.35× |
| Cover 400×400 → WebP q82 | 30.1 ms | 28.9 ms | 1.04× |
| Cover 400×400 → AVIF q82 | 47.3 ms | **23.0 ms** | 2.1× |
| Decode 6 MP JPEG only (no hint) | 25.8 ms | 28.2 ms | 0.9× |
| Cache hit, in-memory LRU | 10 µs | same (no driver work) | — |

- **JPEG thumbnails:** libvips meets the ≤ 18 ms cold-cover target in best runs (18.4 ms), within the rig's ±10–20% variance otherwise. The gain comes from libjpeg-turbo shrink-on-load. A full decode without a size hint is no faster than pure Rust.
- **AVIF:** libheif is about 2× faster than the pure `ravif` encoder at this size.
- **WebP:** near parity, because without `webp-lossy` both drivers encode lossless WebP.
- **Warm requests** are served from the derivative cache and never touch a driver.

Reproduce with `cargo run --release --example bench` (pure) and `cargo run --release --example bench --features vips` (adds the libvips rows). The sections below keep the full history and per-change numbers.

### Compression benchmark (`q=auto*`, PNG, JPEG/WebP/AVIF)

Generated deterministically by [`examples/compression_bench.rs`](examples/compression_bench.rs) from a
3-image synthetic corpus (a 6 MP photo, a 1440×900 UI screenshot, and a 512×512 transparent icon).
No third-party images are used, so the corpus is reproducible and licence-clean. Quality is
**SSIMULACRA2** of the output against the source (0–100), measured after compositing both onto white
so a flattened format (JPEG) compares fairly with alpha-carrying ones. `q=auto*` rows use WebP.

| Image | Variant | Size (KB) | SSIMULACRA2 |
| --- | --- | ---: | ---: |
| 6 MP photo | PNG lossless | 5107.9 | 100.0 |
| 6 MP photo | PNG q=80 | 3342.5 | 64.8 |
| 6 MP photo | JPEG q=85 | 324.8 | 84.8 |
| 6 MP photo | WebP q=85 | 72.1 | 77.6 |
| 6 MP photo | AVIF q=85 | 66.4 | 81.1 |
| 6 MP photo | WebP q=auto:eco | 48.0 | 70.4 |
| 6 MP photo | WebP q=auto | 78.7 | 79.0 |
| 6 MP photo | WebP q=auto:best | 78.7 | 79.0 |
| UI screenshot | PNG lossless | 27.9 | 100.0 |
| UI screenshot | PNG q=80 | 7.3 | 90.7 |
| UI screenshot | JPEG q=85 | 79.0 | 89.8 |
| UI screenshot | WebP q=85 | 6.3 | 88.2 |
| UI screenshot | AVIF q=85 | 5.8 | 88.4 |
| UI screenshot | WebP q=auto:eco | 5.6 | 73.3 |
| UI screenshot | WebP q=auto | 6.1 | 82.9 |
| UI screenshot | WebP q=auto:best | 7.4 | 88.6 |
| transparent icon | PNG lossless | 31.7 | 100.0 |
| transparent icon | PNG q=80 | 4.8 | 76.2 |
| transparent icon | JPEG q=85 | 15.2 | 85.5 |
| transparent icon | WebP q=85 | 9.0 | 86.6 |
| transparent icon | AVIF q=85 | 10.5 | 85.1 |
| transparent icon | WebP q=auto:eco | 7.2 | 74.5 |
| transparent icon | WebP q=auto | 8.0 | 82.7 |
| transparent icon | WebP q=auto:best | 9.1 | 86.7 |

Reproduce with:

```sh
cargo run --release --example compression_bench --features "webp-lossy vips"
```

`webp-lossy` makes the WebP and `q=auto*` rows lossy. `vips` is used only to decode the AVIF output
for scoring, because the pure `image` crate cannot decode AVIF; without it the AVIF quality is
printed as `n/a`. Encoding stays on the default pure driver. Sizes are deterministic for the pinned
codec versions on the same build.

### Pure-Rust driver history

**Test rig:** Apple M3 Max (14 cores), macOS 26.3.1, rustc 1.99.1, `--release`. Source: a synthetic 3000×2000 (6.0 MP) JPEG at 1.79 MiB — a typical web hero photo. Re-run on this rig after AHL-700–703; the machine is shared, so expect ±10% run-to-run.

| Scenario | Before (`f3cf935`) | After (`7632954`) |
| --- | :---: | :---: |
| Decode 6 MP JPEG only | 28.5 ms | 26.0 ms |
| Cover 400×400 → JPEG q82 (full decode) | 31.8 ms | 31.3 ms |
| Cover 400×400 → JPEG q82 (**shrink-on-load**) | 31.8 ms | **25.7 ms**¹ |
| Cover 400×400 → WebP q82 | 30.9 ms | 30.6 ms |
| Cover 400×400 → AVIF q82 | — | **49.5 ms** |
| Cover 400×400 + sharpen + contrast + warm → WebP q82 | 32.1 ms | 31.5 ms |
| Thumbnail 200×200 → WebP q80 | 30.0 ms | 29.3 ms |
| Cover 400×400 → JPEG q82, ICC-tagged source (profile kept) | — | **29.3 ms** |

¹ `25.7 ms` is a best-case idle run; under sustained load the same path measures 29–30 ms. The shrink-on-load hint is worth ~5–19% depending on machine state; the ICC row and the plain full-decode path show no measurable cost from the AHL-702 profile handling.

What changed:

- **JPEG shrink-on-load**: when the signed route knows the target size before decoding, it decodes at 1/2, 1/4, or 1/8 DCT scale (`jpeg-decoder` `scale()`), then runs `fast_image_resize`. This drops the route-shaped cold cover path from 31.3 ms to **25.7 ms** best-case (29–30 ms sustained). The hint is part of the public API (`Image::from_bytes_with_limit_and_hint`).
- **Fused adjustment LUTs**: brightness, contrast, and gamma are composed into a single LUT and applied in one pass instead of three.
- **Rotate/flip after resizing** for right-angle rotations (target dimensions swapped for 90°/270°).
- **CPU permit taken after the source fetch**, so slow storage no longer holds a worker slot.
- **AVIF speed is configurable** via `IMAGE_AVIF_SPEED` (0 = best .. 10 = fastest, default 8) and AVIF is now benchmarked (~49.5 ms; AVIF encoding is the expensive step).
- Optional **in-memory derivative LRU** via `IMAGE_MEMORY_CACHE_BYTES` (plus a 2 s source-metadata cache) so warm requests skip storage.

### Cache-hit and AHL-702 code paths

[`examples/bench_route.rs`](examples/bench_route.rs) drives the real Axum `/img` handler (HMAC verify → cache lookup → response) rather than the fluent API:

```sh
cargo run --release --example bench_route
```

| Path | M3 Max | Linux, AMD EPYC (4 vCPU)¹ |
| --- | :---: | :---: |
| Cache hit, cache disk only (`IMAGE_MEMORY_CACHE_BYTES` unset) | 85 µs | 323 µs |
| Cache hit, in-memory LRU (`IMAGE_MEMORY_CACHE_BYTES` set) | **10 µs** | **26 µs** |
| Animated WebP pass-through, cold (identity transform) | — | 0.67 ms |
| Animated WebP → first frame → cover 200×200 → GIF, cold | — | 2.2 ms |

¹ The animated rows are cache misses: the memory LRU is off and the cache disk is cleared before every request. They were measured on a different machine than the M3 Max tables, so the cache-hit rows are repeated there for scale. The fixture is the small 10-frame `tests/fixtures/animated.webp`.

The in-memory LRU removes the source metadata stat and cache-disk read, making a warm request ~8–12× cheaper; on S3 the saving is larger still. Pass-through serves the container without decoding it, so it costs about one cache-disk write more than a disk cache hit. The first-frame path is new work, not a slowdown of an existing path. The ICC row above matches the non-ICC path, so AHL-702 added no measurable cost to the regular cold path.

### Same-language comparison

The same end-to-end pipeline implemented with the plain [`image`](https://github.com/image-rs/image) crate (`imageops::resize` with Lanczos3 + JPEG encode), i.e. without this crate's SIMD resizer, orientation, and filter pipeline:

| Implementation (decode + cover 400×400 → JPEG q82) | Latency | Throughput |
| --- | :---: | :---: |
| **`solutionforest/laravel-image-rust`** (full decode) | **31.3 ms** | **31.9 img/s** |
| **`solutionforest/laravel-image-rust`** (shrink-on-load) | **25.7 ms** | **38.9 img/s** |
| Plain `image` crate (`imageops::resize`) | 60.2 ms | 16.6 img/s |

→ **2.3× faster** than the stock `image` crate on the route-shaped path (`fast_image_resize` SIMD Lanczos3 + shrink-on-load + Rayon filters).

### Cross-language comparison

Same machine, same 3000×2000 JPEG source, same “cover 400×400 → JPEG q82” workload, comparing the two sibling libraries:

| Implementation | Latency | Relative |
| --- | :---: | :---: |
| **Rust** (`laravel-image-rust`, shrink-on-load, this repo) | **25.7 ms** | **1.0×** |
| Go (`laravel-image-go`) | 73.2 ms | 2.8× slower |

**Reading the numbers:** the cold path is now decode-bound. A 6 MP JPEG needs ~21–26 ms of pure-Rust entropy decoding on this rig, and the SIMD resize plus encode add only a few milliseconds. The `IMAGE_MEMORY_CACHE_BYTES` LRU and the weak `ETag` + disk cache serve warm derivatives without decoding, so steady-state is memory/disk/network bound.

> **On the ≤18 ms target.** The pure-Rust path has a hard floor: `jpeg-decoder` spends ~22–26 ms on entropy decoding a 6 MP baseline even at 1/8 scale (DCT scaling only shrinks the IDCT stage), and the faster `zune-jpeg` decoder used by the `image` crate has no scaled-decode mode. The pure route-shaped path is 25.7 ms best-case (~19%; 29–30 ms sustained). The optional **`IMAGE_DRIVER=vips`** driver clears it in best runs (**18.4 ms**, ~1.35× faster) by decoding with libjpeg-turbo shrink-on-load.

The performance philosophy mirrors `imgproxy`/`imagor`: keep pixel work allocation-free and parallel, never decode the same source twice concurrently (singleflight), and always cache the derivative. These are single-machine micro-benchmarks for regression tracking, not absolute server capacity.

---

## Quality & Testing

This crate enforces strict compile-time and static-analysis guardrails in `Cargo.toml` and GitHub Actions:

- `#![forbid(unsafe_code)]` in the default build (the opt-in `vips` module is the only `unsafe`, with `SAFETY:` notes), `#![forbid(non_ascii_idents)]`, `missing_docs = "deny"`, `unreachable_pub = "deny"`
- Clippy `all`, `pedantic`, `nursery`, plus panic-free restrictions (`unwrap_used`, `expect_used`, `panic`, `clone_on_ref_ptr`, `str_to_string`) all set to `deny`
- Zero-warning `rustdoc` + runnable doctests
- Continuous `cargo-deny` (advisories, permissive license allowlist, bans) and `cargo-audit`

Run the full local verification suite:

```sh
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
cargo test --doc
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps
cargo deny check

# Optional libvips driver (needs libvips >= 8.15 installed)
cargo clippy --all-targets --features vips -- -D warnings
cargo test --all-targets --features vips
```

---

## Sibling Repository

- Go (`go.laravel.com`): [`solutionforest/laravel-image-go`](https://github.com/solutionforest/laravel-image-go)

## CDN deployment recipes & migration guide

### Put a CDN in front

- **Cloudflare:** create a Cache Rule for `/img/*` with Edge TTL respecting origin `Cache-Control`; enable `Vary: Accept` handling (Cloudflare respects `Vary` by default for cache keys; if using client hints for `w=auto`, also vary on the sent hint headers). Purge by URL, or by Cache-Tag on plans that support tag purge.
- **Fastly:** cache `/img/*` with query-string caching enabled, forward `Accept` and the `Sec-CH-*`/`Width` headers when using `fm=auto`/`w=auto`, and purge with the `Surrogate-Key` header emitted when `IMAGE_CACHE_TAGS=true`.
- **CloudFront:** use a managed/custom cache policy that includes all query strings (signed transform params live in the query), forwards `Accept` and client-hint headers, and sets a long TTL matching `IMAGE_MAX_AGE`; invalidate `/img/*` or purge by tag where supported.
- Keep the derivative cache on a shared disk (`IMAGE_CACHE_DISK`) for multi-node origins, and use `image:warm` after deploys or content changes.

### Parameter migration map

| Platform parameter | laravel-image equivalent |
| --- | --- |
| Imgix `w`, `h`, `dpr` | `w`, `h`, `dpr` |
| Imgix `fit=crop` / `crop=faces` / `fp-x/fp-y` | `fit=cover` + `pos=face` / `pos=smart` / `pos=fx,fy` |
| Imgix `auto=format,compress`, `q` | `fm=auto`, `q=auto` (or `q=1..100`) |
| Imgix `trim` | `trim=true` or `trim=1..100` |
| Imgix `mark` / `blend` | `overlay` (path/opacity/anchor/offsets) |
| Cloudinary `w_`, `h_`, `c_fill`, `g_auto`/`g_face` | `w`, `h`, `fit=cover`, `pos=smart`/`pos=face` |
| Cloudinary `f_auto`, `q_auto` | `fm=auto`, `q=auto`/`auto:eco`/`auto:best` |
| Cloudinary `e_trim` | `trim=true` |
| Cloudflare `width`, `height`, `fit=cover`, `gravity=auto` | `w`, `h`, `fit=cover`, `pos=smart` (or `pos=face`) |
| Cloudflare `format=auto`, `quality=high` | `fm=auto`, `q=auto:best` |
| Cloudflare `dpr` | `dpr` (1..4) |
| Cloudflare `trim=color` | `trim=true` |
| Platform signed URL tokens | `s` HMAC-SHA256 + optional `exp`, or presets-only mode |

**Format note:** JPEG, PNG, WebP, GIF, BMP, AVIF and TIFF are supported. HEIC and SVG are intentionally rejected without a sanctioned decoder/rasterizer; convert them upstream or use a dedicated media pipeline.

## License

MIT — Copyright (c) 2026 Solution Forest Limited. See [LICENSE](LICENSE).
