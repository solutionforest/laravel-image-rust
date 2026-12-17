//! Unit & integration tests for fluent manipulation, filters, formats, limits, config, and extensibility.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::str::FromStr;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use laravel_image::{
    Background, Color, CropRect, DecodedImage, Error, Filter, Fit, Flip, Format, Image,
    ImageConfig, ImageDriver, OutputFormat, Position, PureRustDriver, Transform, Transformation,
    normalize_path, sign, signed_url, verify,
};

fn default_config() -> ImageConfig {
    ImageConfig {
        max_pixels: 40_000_000,
        max_dimension: 4000,
        quality: 80,
        format: None,
        sign_key: Some("secret-key".to_owned()),
        source_disk: None,
        cache_disk: None,
        cache_path: ".image-cache".to_owned(),
        max_age: 31_536_000,
        private: false,
        route: "/img".to_owned(),
        presets: Vec::new(),
        presets_only: false,
        memory_cache_bytes: 0,
        cache_store: None,
        cache_store_max_bytes: 262_144,
        cache_store_ttl: 86_400,
        strip_icc: false,
        max_frames: 200,
        driver: laravel_image::DriverKind::Pure,
        cache_tags: false,
        auto_widths: Vec::new(),
        remote_hosts: Vec::new(),
    }
}

#[test]
fn color_and_background_parsing_formatting_and_dominant_color() {
    assert_eq!(
        Color::from_hex("#abc").unwrap(),
        Color::rgb(0xaa, 0xbb, 0xcc)
    );
    assert_eq!(
        Color::from_hex("abcd").unwrap(),
        Color::rgba(0xaa, 0xbb, 0xcc, 0xdd)
    );
    assert_eq!(
        Color::from_hex("#112233").unwrap(),
        Color::rgb(0x11, 0x22, 0x33)
    );
    assert_eq!(
        Color::from_hex("11223380").unwrap(),
        Color::rgba(0x11, 0x22, 0x33, 0x80)
    );
    assert_eq!(Color::rgb(0x11, 0x22, 0x33).to_hex(), "#112233");
    assert_eq!(Color::rgb(0x11, 0x22, 0x33).to_query_hex(), "112233");
    assert_eq!(Color::rgba(0x11, 0x22, 0x33, 0x80).to_hex(), "#11223380");
    assert_eq!(
        Color::rgba(0x11, 0x22, 0x33, 0x80).to_query_hex(),
        "11223380"
    );
    assert_eq!(format!("{}", Color::WHITE), "#ffffff");
    assert_eq!(Color::from_str("#000").unwrap(), Color::BLACK);

    assert!(Color::from_hex("").is_err());
    assert!(Color::from_hex("#12").is_err());
    assert!(Color::from_hex("#12345").is_err());
    assert!(Color::from_hex("#zzzzzz").is_err());

    assert_eq!(
        Background::from_str("dominant").unwrap(),
        Background::Dominant
    );
    assert_eq!(
        Background::from_str("DOMINANT").unwrap(),
        Background::Dominant
    );
    assert_eq!(
        Background::from_str("transparent").unwrap(),
        Background::Color(Color::TRANSPARENT)
    );
    assert_eq!(
        Background::from_str("#ff00aa").unwrap(),
        Background::from(Color::rgb(0xff, 0x00, 0xaa))
    );
    assert_eq!(format!("{}", Background::Dominant), "dominant");
    assert_eq!(format!("{}", Background::Color(Color::WHITE)), "ffffff");
    assert!(Background::from_str("not-a-color").is_err());

    // Fully transparent image falls back to black dominant color.
    let transparent = Image::create(16, 16);
    assert_eq!(transparent.dominant_color(), Color::BLACK);

    // Large image (> 65,536 px) exercises subsampling path.
    let large = Image::create_with_color(300, 300, Color::rgb(12, 34, 56));
    assert_eq!(large.dominant_color(), Color::rgb(12, 34, 56));
}

#[test]
fn format_position_flip_fit_filter_and_crop_parsing() {
    assert_eq!(Format::from_str("jpeg").unwrap(), Format::Jpeg);
    assert_eq!(Format::from_str("jpe").unwrap(), Format::Jpeg);
    assert_eq!(Format::from_str("jfif").unwrap(), Format::Jpeg);
    assert_eq!(Format::from_str("PNG").unwrap(), Format::Png);
    assert_eq!(Format::from_str("webp").unwrap(), Format::Webp);
    assert_eq!(Format::from_str("avif").unwrap(), Format::Avif);
    assert_eq!(Format::from_str("gif").unwrap(), Format::Gif);
    assert_eq!(Format::from_str("bmp").unwrap(), Format::Bmp);
    assert_eq!(Format::from_str("tiff").unwrap(), Format::Tiff);
    assert!(Format::from_str("heic").is_err());

    assert_eq!(Format::from_path("a/b/photo.JPEG"), Some(Format::Jpeg));
    assert_eq!(Format::from_path("noext"), None);
    assert_eq!(Format::Webp.mime_type(), "image/webp");
    assert_eq!(Format::Avif.extension(), "avif");
    assert_eq!(format!("{}", Format::Jpeg), "jpg");

    assert_eq!(OutputFormat::from_str("auto").unwrap(), OutputFormat::Auto);
    assert_eq!(
        OutputFormat::from_str("webp").unwrap(),
        OutputFormat::Fixed(Format::Webp)
    );
    assert_eq!(format!("{}", OutputFormat::Auto), "auto");
    assert_eq!(format!("{}", OutputFormat::from(Format::Png)), "png");
    assert!(OutputFormat::from_str("invalid").is_err());

    for (raw, expected) in [
        ("center", Position::Center),
        ("top", Position::Top),
        ("bottom", Position::Bottom),
        ("left", Position::Left),
        ("right", Position::Right),
        ("top-left", Position::TopLeft),
        ("top-right", Position::TopRight),
        ("bottom-left", Position::BottomLeft),
        ("bottom-right", Position::BottomRight),
    ] {
        let parsed = Position::from_str(raw).unwrap();
        assert_eq!(parsed, expected);
        assert_eq!(parsed.to_string(), raw);
        let (rx, ry) = parsed.ratios();
        assert!((0.0..=1.0).contains(&rx) && (0.0..=1.0).contains(&ry));
    }
    let focal = Position::from_str("0.25,0.75").unwrap();
    assert_eq!(focal, Position::focal(0.25, 0.75));
    assert_eq!(focal.to_string(), "0.25,0.75");
    assert!(Position::from_str("1.5,0.5").is_err());
    assert!(Position::from_str("-0.1,0.5").is_err());
    assert!(Position::from_str("bogus").is_err());
    assert!(Position::from_str("abc,0.5").is_err());

    assert_eq!(Flip::from_str("horizontal").unwrap(), Flip::Horizontal);
    assert_eq!(Flip::from_str("vertical").unwrap(), Flip::Vertical);
    assert_eq!(Flip::from_str("both").unwrap(), Flip::Both);
    assert_eq!(Flip::from_str("vh").unwrap(), Flip::Both);
    assert_eq!(Flip::Both.to_string(), "hv");
    assert!(Flip::from_str("diagonal").is_err());

    for (raw, expected) in [
        ("resize", Fit::Resize),
        ("scale", Fit::Scale),
        ("scale-down", Fit::ScaleDown),
        ("cover", Fit::Cover),
        ("contain", Fit::Contain),
    ] {
        assert_eq!(Fit::from_str(raw).unwrap(), expected);
        assert_eq!(expected.to_string(), raw);
    }
    assert!(Fit::from_str("stretch").is_err());

    assert_eq!(Filter::from_str("greyscale").unwrap(), Filter::Grayscale);
    assert_eq!(Filter::from_str("negative").unwrap(), Filter::Invert);
    assert_eq!(Filter::Noir.to_string(), "noir");
    assert!(Filter::from_str("sepia2").is_err());

    let crop = CropRect::from_str("100,80,10,20").unwrap();
    assert_eq!(crop.to_string(), "100,80,10,20");
    assert!(CropRect::from_str("0,80,10,20").is_err());
    assert!(CropRect::from_str("100,0,10,20").is_err());
    assert!(CropRect::from_str("100,80,10").is_err());
    assert!(CropRect::from_str("100,80,-1,0").is_err());
}

#[test]
fn fluent_resize_crop_cover_contain_and_dominant_color() {
    let img = Image::create_with_color(200, 100, Color::rgb(40, 120, 200));
    assert_eq!(img.dominant_color(), Color::rgb(40, 120, 200));
    assert_eq!(img.width(), 200);
    assert_eq!(img.height(), 100);
    assert_eq!(img.mime_type(), "image/png");
    assert_eq!(img.extension(), "png");

    let resized = img.clone().resize(80, 80);
    assert_eq!(resized.dimensions(), (80, 80));

    let same_size = img.clone().resize(200, 100);
    assert_eq!(same_size.dimensions(), (200, 100));

    let scaled = img.clone().scale(Some(100), None);
    assert_eq!(scaled.dimensions(), (100, 50));

    let scaled_h = img.clone().scale(None, Some(200));
    assert_eq!(scaled_h.dimensions(), (400, 200));

    let scaled_both = img.clone().scale(Some(100), Some(100));
    assert_eq!(scaled_both.dimensions(), (100, 50));

    let scaled_none = img.clone().scale(None, None);
    assert_eq!(scaled_none.dimensions(), (200, 100));

    let scaled_down_noop = img.clone().scale_down(Some(500), None);
    assert_eq!(scaled_down_noop.dimensions(), (200, 100));

    let covered = img.clone().cover(100, 100);
    assert_eq!(covered.dimensions(), (100, 100));

    let covered_focal = img.clone().cover_at(100, 100, Position::focal(0.25, 0.75));
    assert_eq!(covered_focal.dimensions(), (100, 100));

    let contained = img.clone().contain(100, 100, Background::Dominant);
    assert_eq!(contained.dimensions(), (100, 100));
    assert_eq!(contained.rgba().get_pixel(0, 0).0, [40, 120, 200, 255]);

    let contained_pos =
        img.clone()
            .contain_at(200, 200, Position::TopLeft, Background::Color(Color::WHITE));
    assert_eq!(contained_pos.dimensions(), (200, 200));
    assert_eq!(
        contained_pos.rgba().get_pixel(199, 199).0,
        [255, 255, 255, 255]
    );

    let cropped = img.clone().crop(60, 40, 20, 10);
    assert_eq!(cropped.dimensions(), (60, 40));

    // Out-of-bounds crop clamps cleanly without panicking.
    let clamped_crop = img.crop(999, 999, 190, 90);
    assert_eq!(clamped_crop.dimensions(), (10, 10));
}

#[test]
fn filters_adjustments_noops_and_watermark_placement() {
    let mut img = Image::create_with_color(32, 32, Color::rgb(60, 120, 180));
    let overlay = Image::create_with_color(16, 32, Color::rgb(200, 80, 60));
    img = img.place(&overlay, Position::TopRight, 0, 0, 100);

    let orig_px = img.rgba().get_pixel(4, 4).0;
    assert_eq!(orig_px, [60, 120, 180, 255]);

    // No-op paths preserve pixel data identically.
    let noop = img
        .clone()
        .orient()
        .brightness(0)
        .contrast(0)
        .gamma(1.0)
        .saturation(0)
        .blur(0)
        .sharpen(0)
        .pixelate(1)
        .colorize(0, 0, 0)
        .rotate(0, Background::Dominant);
    assert_eq!(noop.rgba().as_raw(), img.rgba().as_raw());

    let gray = img.clone().greyscale();
    let gpx = gray.rgba().get_pixel(4, 4).0;
    assert_eq!(gpx[0], gpx[1]);
    assert_eq!(gpx[1], gpx[2]);

    let sep = img.clone().sepia();
    assert_ne!(sep.rgba().get_pixel(4, 4).0, orig_px);

    let col = img.clone().colorize(20, -10, 5);
    assert!(col.rgba().get_pixel(4, 4).0[0] > orig_px[0]);
    assert!(col.rgba().get_pixel(4, 4).0[1] < orig_px[1]);

    let inv = img.clone().invert();
    assert_eq!(inv.rgba().get_pixel(4, 4).0, [195, 135, 75, 255]);

    let bright = img.clone().brightness(25);
    assert!(bright.rgba().get_pixel(4, 4).0[0] > orig_px[0]);

    let high_contrast = img.clone().contrast(30);
    assert!(high_contrast.rgba().get_pixel(4, 4).0[0] < orig_px[0]);

    let gamma_up = img.clone().gamma(2.0);
    assert!(gamma_up.rgba().get_pixel(4, 4).0[0] > orig_px[0]);

    let desat = img.clone().saturation(-100);
    let dpx = desat.rgba().get_pixel(4, 4).0;
    assert!((i16::from(dpx[0]) - i16::from(dpx[1])).abs() <= 1);

    let blurred = img.clone().blur(10);
    assert!(blurred.rgba().get_pixel(15, 16).0[0] > 60);

    let sharp = img.clone().sharpen(40);
    assert_ne!(sharp.rgba().get_pixel(15, 16).0, orig_px);

    let pix = img.clone().pixelate(8);
    assert_eq!(pix.dimensions(), (32, 32));

    // Semi-transparent watermark placement at bottom-right with offset & zero opacity.
    let badge = Image::create_with_color(8, 8, Color::rgba(255, 255, 255, 128));
    let stamped = img.clone().place(&badge, Position::BottomRight, 2, 2, 50);
    assert_ne!(
        stamped.rgba().get_pixel(26, 26).0,
        img.rgba().get_pixel(26, 26).0
    );
    let zero_op = img.clone().place(&badge, Position::Center, 0, 0, 0);
    assert_eq!(zero_op.rgba().as_raw(), img.rgba().as_raw());

    for preset in [
        Filter::Grayscale,
        Filter::Sepia,
        Filter::Invert,
        Filter::Warm,
        Filter::Cool,
        Filter::Vivid,
        Filter::Vintage,
        Filter::Noir,
    ] {
        let filtered = img.clone().filter(preset);
        assert_eq!(filtered.dimensions(), (32, 32));
        assert_ne!(filtered.rgba().as_raw(), img.rgba().as_raw());
    }
}

#[test]
fn rotation_flip_conditional_formats_and_disk_io_roundtrip() {
    let img = Image::create_with_color(40, 20, Color::rgb(10, 200, 100));
    assert_eq!(
        img.clone().rotate(90, Background::Dominant).dimensions(),
        (20, 40)
    );
    assert_eq!(
        img.clone().rotate(180, Background::Dominant).dimensions(),
        (40, 20)
    );
    assert_eq!(
        img.clone().rotate(270, Background::Dominant).dimensions(),
        (20, 40)
    );
    assert_eq!(
        img.clone().rotate(-90, Background::Dominant).dimensions(),
        (20, 40)
    );

    let rot45 = img.clone().rotate(45, Background::Color(Color::WHITE));
    assert!(rot45.width() > 40 && rot45.height() > 20);

    let cond = img
        .clone()
        .when(true, |i| i.flip(Flip::Horizontal))
        .when(false, |i| i.resize(5, 5))
        .unless(true, |i| i.resize(10, 10))
        .unless(false, |i| i.flip(Flip::Both));
    assert_eq!(cond.dimensions(), (40, 20));

    for fmt in [
        Format::Png,
        Format::Jpeg,
        Format::Webp,
        Format::Gif,
        Format::Bmp,
    ] {
        let bytes = img.clone().optimize(fmt, 85).to_bytes().expect("encode ok");
        let (dw, dh) = PureRustDriver
            .dimensions(&bytes)
            .expect("header dimensions");
        assert_eq!((dw, dh), (40, 20));
        let decoded = Image::read(&bytes).expect("decode ok");
        assert_eq!(decoded.dimensions(), (40, 20));
        assert_eq!(decoded.format(), fmt);
    }

    // Pure-Rust AVIF encoder produces a valid ISOBMFF `ftypavif` container.
    let avif_bytes = img
        .clone()
        .to_avif()
        .quality(70)
        .to_bytes()
        .expect("encode avif");
    assert!(avif_bytes.len() > 16);
    assert!(avif_bytes.windows(8).any(|w| w == b"ftypavif"));

    // Format setters & JPEG alpha flattening.
    let semi = Image::create_with_color(10, 10, Color::rgba(200, 0, 0, 128));
    let jpg = semi.to_jpeg().quality(75).to_bytes().unwrap();
    assert!(jpg.len() > 2);
    assert_eq!(Image::create(4, 4).to_webp().format(), Format::Webp);
    assert_eq!(Image::create(4, 4).to_gif().format(), Format::Gif);
    assert_eq!(Image::create(4, 4).to_avif().format(), Format::Avif);
    assert_eq!(Image::create(4, 4).to_bmp().format(), Format::Bmp);

    // Base64 raw + data URI + invalid payloads.
    let raw_b64 = img.clone().to_png().to_base64().unwrap();
    assert_eq!(Image::from_base64(&raw_b64).unwrap().dimensions(), (40, 20));
    let uri = img.clone().to_png().to_data_uri().unwrap();
    assert!(uri.starts_with("data:image/png;base64,"));
    assert_eq!(Image::from_base64(&uri).unwrap().dimensions(), (40, 20));
    assert!(matches!(
        Image::from_base64("!!!not-b64!!!"),
        Err(Error::Decode(_))
    ));
    assert!(matches!(
        Image::from_bytes(b"not an image"),
        Err(Error::UnsupportedFormat(_))
    ));
    assert!(matches!(
        PureRustDriver.dimensions(b"garbage"),
        Err(Error::UnsupportedFormat(_))
    ));

    // Save & from_path roundtrip in unique temp path.
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let temp_file = std::env::temp_dir().join(format!("laravel-image-rust-test-{stamp}.png"));
    img.save(&temp_file).unwrap();
    let loaded = Image::from_path(&temp_file).unwrap();
    assert_eq!(loaded.dimensions(), (40, 20));
    let _ = std::fs::remove_file(&temp_file);
    assert!(matches!(Image::from_path(&temp_file), Err(Error::Io(_))));
}

#[test]
fn enforces_pixel_limit_before_decoding_and_during_transform() {
    let png = Image::create_with_color(100, 100, Color::BLACK)
        .to_png()
        .to_bytes()
        .expect("encode png");
    let err = Image::from_bytes_with_limit(&png, 5_000).unwrap_err();
    assert!(matches!(
        err,
        Error::TooLarge {
            width: 100,
            height: 100,
            max_pixels: 5_000
        }
    ));

    let img = Image::create_with_color(10, 10, Color::BLACK);
    let upscale = Transform::new().width(100).height(100).fit(Fit::Resize);
    let err = upscale.apply_with_limit(img, 5_000).unwrap_err();
    assert!(matches!(err, Error::TooLarge { .. }));
}

#[derive(Debug)]
struct TintRed;

impl Transformation for TintRed {
    fn apply(&self, image: &mut image::RgbaImage) -> Result<(), Error> {
        for px in image.pixels_mut() {
            px.0[0] = 255;
        }
        Ok(())
    }
}

#[derive(Debug)]
struct CountingDriver(PureRustDriver);

impl ImageDriver for CountingDriver {
    fn dimensions(&self, bytes: &[u8]) -> Result<(u32, u32), Error> {
        self.0.dimensions(bytes)
    }

    fn decode(&self, bytes: &[u8], max_pixels: u64) -> Result<DecodedImage, Error> {
        self.0.decode(bytes, max_pixels)
    }

    fn encode(
        &self,
        image: &image::RgbaImage,
        format: Format,
        quality: u8,
    ) -> Result<Vec<u8>, Error> {
        self.0.encode(image, format, quality)
    }
}

#[test]
fn supports_custom_transformations_and_drivers() {
    let img = Image::create_with_color(16, 16, Color::rgb(10, 20, 30))
        .with_driver(Arc::new(CountingDriver(PureRustDriver)))
        .transform(&TintRed)
        .expect("custom transform");
    assert_eq!(img.rgba().get_pixel(0, 0).0, [255, 20, 30, 255]);
    let encoded = img.to_png().to_bytes().expect("custom driver encode");
    assert!(encoded.len() > 8);

    let decoded =
        Image::from_bytes_with_driver(&encoded, 10_000, Arc::new(CountingDriver(PureRustDriver)))
            .expect("custom driver decode");
    assert_eq!(decoded.dimensions(), (16, 16));
}

#[test]
fn accept_header_format_negotiation() {
    assert_eq!(
        OutputFormat::Auto.resolve(Some("image/avif,image/webp,*/*"), Format::Jpeg),
        Format::Avif
    );
    assert_eq!(
        OutputFormat::Auto.resolve(Some("image/webp,image/png,*/*"), Format::Jpeg),
        Format::Webp
    );
    assert_eq!(
        OutputFormat::Auto.resolve(Some("image/avif;q=0,image/webp;q=0.9"), Format::Jpeg),
        Format::Webp
    );
    assert_eq!(
        OutputFormat::Auto.resolve(Some("text/html,*/*"), Format::Png),
        Format::Png
    );
    assert_eq!(OutputFormat::Auto.resolve(None, Format::Gif), Format::Gif);
    assert_eq!(
        OutputFormat::Fixed(Format::Bmp).resolve(Some("image/avif"), Format::Jpeg),
        Format::Bmp
    );
}

#[test]
fn transform_builder_parser_validation_signing_and_paths() {
    let full = Transform::new()
        .width(300)
        .height(200)
        .dpr(2)
        .fit(Fit::Contain)
        .position(Position::TopLeft)
        .crop(100, 80, 5, 5)
        .background(Background::Dominant)
        .rotate(-90)
        .flip(Flip::Horizontal)
        .sharpen(20)
        .contrast(15)
        .brightness(-10)
        .gamma(1.25)
        .saturation(30)
        .blur(5)
        .pixelate(4)
        .filter(Filter::Warm)
        .filter(Filter::Warm) // duplicate deduplicated
        .filter(Filter::Noir)
        .auto_format()
        .quality(82);

    let q = full.query();
    let (reparsed, sig) = Transform::parse(&q).unwrap();
    assert!(sig.is_none());
    assert_eq!(reparsed, full);

    // Percent-encoded values (`%2C` comma) parse identically.
    let (pct, _) = Transform::parse("pos=0.50%2C0.30&filter=warm%2Cnoir").unwrap();
    assert_eq!(pct.query(), "pos=0.50,0.30&filter=warm,noir");

    // Apply all operations through pipeline.
    let out = full.apply(Image::create_with_color(600, 400, Color::rgb(80, 90, 100)));
    assert_eq!(out.dimensions(), (600, 400));

    // Empty query is identity.
    let (empty, _) = Transform::parse("").unwrap();
    assert_eq!(empty.query(), "");

    // Signed URL with & without query + long (>64-byte) HMAC key exercises SHA-256 key hashing path.
    let long_key = "k".repeat(100);
    let url_empty = signed_url("/img/", &long_key, "/photos/a.jpg", &empty).unwrap();
    assert!(url_empty.starts_with("/img/photos/a.jpg?s="));
    let long_sig = sign(&long_key, "photos/a.jpg", &full);
    assert!(verify(&long_key, "photos/a.jpg", &full, &long_sig));
    assert!(!verify(&long_key, "photos/a.jpg", &full, "short"));
    assert!(!verify(&long_key, "photos/a.jpg", &full, &"z".repeat(32)));

    // Strict parser rejection cases.
    for bad in [
        "unknown=1",
        "w=100&w=200",
        "w=0",
        "h=0",
        "dpr=0",
        "dpr=5",
        "rot=360",
        "rot=-360",
        "sharpen=0",
        "sharpen=101",
        "contrast=120",
        "brightness=-120",
        "gamma=0.05",
        "gamma=11.0",
        "saturation=101",
        "blur=0",
        "blur=101",
        "pixelate=0",
        "pixelate=101",
        "filter=warm,",
        "q=0",
        "q=101",
        "barekey",
        "w=%ZZ",
        "w=%2",
    ] {
        assert!(Transform::parse(bad).is_err(), "expected error for `{bad}`");
    }

    // Config validation & Transform::validate guardrails.
    assert_config_and_path_validation();
}

fn assert_config_and_path_validation() {
    let cfg = default_config();
    assert!(cfg.validate().is_ok());
    assert!(format!("{cfg:?}").contains("[redacted]"));
    assert!(!format!("{cfg:?}").contains("secret-key"));

    assert!(Transform::new().width(5000).validate(&cfg).is_err());
    assert!(Transform::new().height(5000).validate(&cfg).is_err());
    assert!(
        Transform::new()
            .width(u32::MAX)
            .dpr(2)
            .validate(&cfg)
            .is_err()
    );
    assert!(Transform::new().quality(101).validate(&cfg).is_err());

    let mut tight = cfg;
    tight.max_pixels = 10_000;
    assert!(matches!(
        Transform::new().width(200).height(200).validate(&tight),
        Err(Error::TooLarge { .. })
    ));

    // Path normalization traversal guards.
    assert_eq!(
        normalize_path("/photos/hero.jpg").unwrap(),
        "photos/hero.jpg"
    );
    for bad_path in ["", "/", "../secret", "a/../b", "a/./b", "a//b", r"a\b"] {
        assert!(
            normalize_path(bad_path).is_err(),
            "expected path error for `{bad_path}`"
        );
    }

    // ImageConfig::validate rejection branches.
    let mut bad_cfg = default_config();
    bad_cfg.max_pixels = 0;
    assert!(bad_cfg.validate().is_err());

    let mut bad_cfg = default_config();
    bad_cfg.max_dimension = 0;
    assert!(bad_cfg.validate().is_err());

    let mut bad_cfg = default_config();
    bad_cfg.quality = 0;
    assert!(bad_cfg.validate().is_err());

    let mut bad_cfg = default_config();
    "img".clone_into(&mut bad_cfg.route);
    assert!(bad_cfg.validate().is_err());

    let mut bad_cfg = default_config();
    "../escape".clone_into(&mut bad_cfg.cache_path);
    assert!(bad_cfg.validate().is_err());
}

#[test]
fn preset_config_rejects_unsafe_definitions_and_names() {
    let rejected: [&[&str]; 7] = [
        &["thumb=w=100&exp=4102444800"],
        &["thumb=w=100&s=abc"],
        &["a=p=b", "b=w=1"],
        &["th umb=w=100"],
        &["a&w=9=w=100"],
        &["thumb=w=100&w=200"],
        &["thumb=w=1", "thumb=w=2"],
    ];
    for entries in rejected {
        let mut cfg = default_config();
        cfg.presets = entries.iter().map(|e| (*e).to_owned()).collect();
        assert!(cfg.validate().is_err(), "{entries:?} should be rejected");
    }

    let mut cfg = default_config();
    cfg.presets = vec!["thumb_v2.sm-1=w=100&h=100&fit=cover".to_owned()];
    assert!(cfg.validate().is_ok());
}

#[test]
fn jpeg_decode_hint_shrinks_on_load() {
    // A 800x600 JPEG decoded with a (100,100) hint should use DCT scaling (1/4) and arrive at
    // roughly 200x150 instead of the full-resolution 800x600 buffer.
    let mut canvas = image::RgbaImage::new(800, 600);
    for (x, y, px) in canvas.enumerate_pixels_mut() {
        *px = image::Rgba([(x % 256) as u8, (y % 256) as u8, 128, 255]);
    }
    let jpeg = Image::from_rgba(canvas, Format::Jpeg)
        .to_jpg()
        .quality(90)
        .to_bytes()
        .unwrap();

    let full = Image::from_bytes_with_limit(&jpeg, u64::MAX).unwrap();
    assert_eq!(full.dimensions(), (800, 600));

    let hinted = Image::from_bytes_with_limit_and_hint(&jpeg, u64::MAX, Some((100, 100))).unwrap();
    let (w, h) = hinted.dimensions();
    assert!(
        w < 800 && h < 600,
        "hinted decode should shrink on load, got {w}x{h}"
    );
    assert!(w >= 100 && h >= 100, "hinted decode overshot: {w}x{h}");
}

#[test]
fn rotate_after_resize_preserves_geometry() {
    let img = Image::create_with_color(40, 20, Color::rgb(10, 20, 30));

    // 90° clockwise: pre-rotation resize to 20x10, then rotate -> 10x20 output.
    let out = Transform::new()
        .width(10)
        .height(20)
        .fit(Fit::Resize)
        .rotate(90)
        .apply(img.clone());
    assert_eq!(out.dimensions(), (10, 20));

    // cover with a 90° rotation swaps the requested dimensions before resizing.
    let covered = Transform::new()
        .width(30)
        .height(10)
        .fit(Fit::Cover)
        .rotate(90)
        .apply(img);
    assert_eq!(covered.dimensions(), (30, 10));
}

/// Minimal big-endian TIFF APP1 segment carrying only an EXIF Orientation tag (0x0112).
fn inject_exif_orientation(jpeg: &[u8], orient: u16) -> Vec<u8> {
    let mut tiff = Vec::new();
    tiff.extend_from_slice(b"MM");
    tiff.extend_from_slice(&42u16.to_be_bytes());
    tiff.extend_from_slice(&8u32.to_be_bytes()); // IFD0 offset
    tiff.extend_from_slice(&1u16.to_be_bytes()); // one entry
    tiff.extend_from_slice(&0x0112u16.to_be_bytes()); // Orientation
    tiff.extend_from_slice(&3u16.to_be_bytes()); // SHORT
    tiff.extend_from_slice(&1u32.to_be_bytes()); // count
    tiff.extend_from_slice(&orient.to_be_bytes());
    tiff.extend_from_slice(&0u16.to_be_bytes());
    tiff.extend_from_slice(&0u32.to_be_bytes()); // next IFD offset

    let mut payload = Vec::new();
    payload.extend_from_slice(b"Exif\x00\x00");
    payload.extend_from_slice(&tiff);

    let mut out = Vec::new();
    out.extend_from_slice(&jpeg[..2]); // SOI
    out.extend_from_slice(&[0xFF, 0xE1]);
    out.extend_from_slice(&u16::try_from(payload.len() + 2).unwrap().to_be_bytes());
    out.extend_from_slice(&payload);
    out.extend_from_slice(&jpeg[2..]);
    out
}

#[test]
fn exif_orientation_two_to_eight_is_applied() {
    let jpeg = Image::create_with_color(40, 20, Color::rgb(30, 90, 150))
        .to_jpg()
        .quality(90)
        .to_bytes()
        .unwrap();

    for orient in 2..=8u16 {
        let with_exif = inject_exif_orientation(&jpeg, orient);
        let decoded = Image::from_bytes(&with_exif)
            .unwrap_or_else(|e| panic!("decode EXIF orient={orient}: {e}"));
        let (want_w, want_h) = if orient >= 5 { (20, 40) } else { (40, 20) };
        assert_eq!(
            decoded.dimensions(),
            (want_w, want_h),
            "EXIF orient={orient}"
        );

        // Rotating a quarter turn after orientation still lands on the expected geometry.
        let rotated = Transform::new()
            .width(10)
            .height(5)
            .fit(Fit::Cover)
            .rotate(90)
            .apply(decoded);
        assert_eq!(rotated.dimensions(), (10, 5), "orient={orient} rotated");
    }
}

/// 40x20 image: left half red, right half blue.
fn split_red_blue() -> Image {
    let mut canvas = image::RgbaImage::new(40, 20);
    for (x, _, px) in canvas.enumerate_pixels_mut() {
        *px = if x < 20 {
            image::Rgba([255, 0, 0, 255])
        } else {
            image::Rgba([0, 0, 255, 255])
        };
    }
    Image::from_rgba(canvas, Format::Png)
}

#[test]
fn rotate_and_flip_with_anchor_match_rotate_first_reference() {
    // `pos` is expressed in the rotated frame, so `rot=90&pos=top` must keep the edge that is on
    // top *after* rotating (the original left/red half).
    let out = Transform::new()
        .width(10)
        .height(10)
        .fit(Fit::Cover)
        .position(Position::Top)
        .rotate(90)
        .apply(split_red_blue());
    let reference =
        split_red_blue()
            .rotate(90, Background::default())
            .cover_at(10, 10, Position::Top);
    assert_eq!(out.rgba().as_raw(), reference.rgba().as_raw());

    // `flip=h&pos=left` keeps the left edge of the *flipped* image (the original blue half).
    let flipped = Transform::new()
        .width(10)
        .height(20)
        .fit(Fit::Cover)
        .position(Position::Left)
        .flip(Flip::Horizontal)
        .apply(split_red_blue());
    let reference = split_red_blue()
        .flip(Flip::Horizontal)
        .cover_at(10, 20, Position::Left);
    assert_eq!(flipped.rgba().as_raw(), reference.rgba().as_raw());
    assert_eq!(flipped.rgba().get_pixel(5, 10).0, [0, 0, 255, 255]);
}

#[test]
fn shrink_on_load_respects_exif_quarter_turn() {
    // Stored 800x400, EXIF orientation 6 -> displayed 400x800. A cover target of 200x100 in the
    // displayed frame needs at least 200 displayed columns, i.e. a DCT scale of at most 1/2.
    let mut canvas = image::RgbaImage::new(800, 400);
    for (x, y, px) in canvas.enumerate_pixels_mut() {
        *px = image::Rgba([(x % 256) as u8, (y % 256) as u8, 64, 255]);
    }
    let jpeg = Image::from_rgba(canvas, Format::Jpeg)
        .to_jpg()
        .quality(90)
        .to_bytes()
        .unwrap();
    let rotated = inject_exif_orientation(&jpeg, 6);
    let hinted =
        Image::from_bytes_with_limit_and_hint(&rotated, u64::MAX, Some((200, 100))).unwrap();
    let (w, h) = hinted.dimensions();
    assert!(
        w >= 200 && h >= 100,
        "shrink-on-load overshot below the target: {w}x{h}"
    );
    assert!(h > w, "EXIF orientation must still be applied: {w}x{h}");
}

#[test]
fn driver_kind_parsing_and_selection() {
    use laravel_image::DriverKind;

    assert_eq!(DriverKind::parse("pure").unwrap(), DriverKind::Pure);
    assert_eq!(DriverKind::parse("VIPS").unwrap(), DriverKind::Vips);
    assert!(DriverKind::parse("magick").is_err());
    assert_eq!(default_config().driver, DriverKind::Pure);
    assert!(format!("{:?}", default_config().resolve_driver().unwrap()).contains("PureRustDriver"));
}

#[test]
fn vips_driver_requires_the_feature() {
    let mut config = default_config();
    config.driver = laravel_image::DriverKind::Vips;

    #[cfg(not(feature = "vips"))]
    {
        assert!(matches!(config.validate(), Err(Error::InvalidConfig(_))));
        assert!(matches!(
            config.resolve_driver(),
            Err(Error::InvalidConfig(_))
        ));
    }
    #[cfg(feature = "vips")]
    {
        assert!(config.validate().is_ok());
        assert!(config.resolve_driver().is_ok());
    }
}

#[test]
fn auto_width_query_and_resolution() {
    let transform = Transform::new().auto_width();
    assert_eq!(transform.query(), "w=auto");
    let (parsed, _) = Transform::parse("w=auto").unwrap();
    assert!(parsed.is_auto_width());
    assert_eq!(parsed.query(), "w=auto");
    let resolved = parsed.with_resolved_width(640);
    assert!(!resolved.is_auto_width());
    assert_eq!(resolved.query(), "w=640");
}

#[test]
fn remote_source_query_encoding_round_trips() {
    let transform = Transform::new().remote("https://images.example.com/a b.jpg?x=1");
    assert_eq!(
        transform.query(),
        "remote=https%3A%2F%2Fimages.example.com%2Fa%20b.jpg%3Fx%3D1"
    );
    let (parsed, _) = Transform::parse(&transform.query()).unwrap();
    assert_eq!(
        parsed.remote_url(),
        Some("https://images.example.com/a b.jpg?x=1")
    );
    assert_eq!(parsed.query(), transform.query());
}

#[test]
fn progressive_query_and_driver_support() {
    let transform = Transform::new().progressive(true);
    assert_eq!(transform.query(), "progressive=true");
    let (parsed, _) = Transform::parse("progressive=true").unwrap();
    assert!(parsed.is_progressive());
    assert_eq!(parsed.query(), "progressive=true");
    let img = Image::create_with_color(4, 4, Color::rgb(1, 2, 3));
    assert!(matches!(
        img.encode_with_options(Format::Jpeg, 80, true, true),
        Err(Error::UnsupportedFormat(_))
    ));
}

#[test]
fn face_position_uses_skin_region_and_parses() {
    let (pos, _) = Transform::parse("pos=face").unwrap();
    assert_eq!(pos.query(), "pos=face");
    assert_eq!("face".parse::<Position>().unwrap(), Position::Face);

    let mut rgba = image::RgbaImage::from_pixel(100, 100, image::Rgba([30, 80, 200, 255]));
    for y in 0..20 {
        for x in 0..20 {
            rgba.put_pixel(x, y, image::Rgba([224, 172, 140, 255]));
        }
    }
    let face = Image::from_rgba(rgba.clone(), Format::Png).cover_at(50, 25, Position::Face);
    let px = face.rgba().get_pixel(1, 1).0;
    assert!(
        px[0] > 200 && px[1] > 150,
        "expected skin region, got {px:?}"
    );
    let center = Image::from_rgba(rgba, Format::Png).cover_at(50, 25, Position::Center);
    let px = center.rgba().get_pixel(1, 1).0;
    assert!(
        px[2] > 150 && px[0] < 100,
        "expected blue center crop, got {px:?}"
    );
}

#[test]
fn metadata_mode_query_contract() {
    let (parsed, _) = Transform::parse("metadata=keep").unwrap();
    assert_eq!(parsed.metadata_mode(), laravel_image::MetadataMode::Keep);
    assert_eq!(parsed.query(), "metadata=keep");
    let (parsed, _) = Transform::parse("metadata=copyright").unwrap();
    assert_eq!(parsed.query(), "metadata=copyright");
    assert!(Transform::parse("metadata=bogus").is_err());
}

#[test]
fn tiff_round_trips_and_parses() {
    let (parsed, _) = Transform::parse("fm=tiff").unwrap();
    assert_eq!(parsed.query(), "fm=tiff");
    let tiff = Image::create_with_color(4, 4, Color::rgb(10, 20, 30))
        .to_tiff()
        .to_bytes()
        .unwrap();
    assert!(tiff.starts_with(b"II*") || tiff.starts_with(b"MM\0*"));
    let decoded = Image::from_bytes(&tiff).unwrap();
    assert_eq!(decoded.dimensions(), (4, 4));
}

#[test]
fn addon_query_contract_round_trips() {
    let transform = Transform::new().addon("removebg", "mode=fast");
    assert_eq!(transform.query(), "addon=removebg&addon_opt=mode%3Dfast");
    let (parsed, _) = Transform::parse("addon=removebg&addon_opt=mode%3Dfast").unwrap();
    assert_eq!(parsed.addon_spec(), Some(("removebg", "mode=fast")));
    assert_eq!(parsed.query(), transform.query());
    assert!(Transform::parse("addon_opt=orphan").is_err());
    assert!(Transform::parse("addon=bad/name").is_err());
}

#[test]
fn border_radius_pad_and_overlay_query_contract() {
    let transform = Transform::new()
        .width(10)
        .border(2, Color::rgb(255, 0, 0))
        .radius(3)
        .pad(1, 2, 3, 4)
        .overlay("logo.png", 50, Position::TopLeft, 4, 5);
    assert_eq!(
        transform.query(),
        "w=10&border=2,ff0000&radius=3&pad=1,2,3,4&overlay=logo.png,50,top-left,4,5"
    );
    let (parsed, _) = Transform::parse(
        "w=10&border=2,ff0000&radius=3&pad=1,2,3,4&overlay=logo.png,50,top-left,4,5",
    )
    .unwrap();
    assert_eq!(parsed.query(), transform.query());

    let padded =
        Image::create_with_color(4, 4, Color::rgb(10, 20, 30)).pad(1, 2, 3, 4, Color::WHITE);
    assert_eq!(padded.dimensions(), (10, 8));
    assert_eq!(
        *padded.rgba().get_pixel(0, 0),
        image::Rgba([255, 255, 255, 255])
    );
    assert_eq!(
        *padded.rgba().get_pixel(4, 1),
        image::Rgba([10, 20, 30, 255])
    );

    let rounded = Image::create_with_color(10, 10, Color::WHITE).round_corners(3);
    assert_eq!(rounded.rgba().get_pixel(0, 0)[3], 0);
    assert_eq!(rounded.rgba().get_pixel(5, 5)[3], 255);
}
