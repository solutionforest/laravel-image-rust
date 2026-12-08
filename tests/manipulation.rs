//! Unit & integration tests for fluent manipulation, filters, formats, limits, and extensibility.

use std::sync::Arc;

use laravel_image::{
    Background, Color, DecodedImage, Error, Filter, Fit, Flip, Format, Image, ImageDriver,
    OutputFormat, Position, PureRustDriver, Transform, Transformation,
};

#[test]
fn fluent_resize_crop_cover_contain_and_dominant_color() {
    let img = Image::create_with_color(200, 100, Color::rgb(40, 120, 200));
    assert_eq!(img.dominant_color(), Color::rgb(40, 120, 200));

    let resized = img.clone().resize(80, 80);
    assert_eq!(resized.dimensions(), (80, 80));

    let scaled = img.clone().scale(Some(100), None);
    assert_eq!(scaled.dimensions(), (100, 50));

    let scaled_down_noop = img.clone().scale_down(Some(500), None);
    assert_eq!(scaled_down_noop.dimensions(), (200, 100));

    let covered = img.clone().cover_at(100, 100, Position::focal(0.25, 0.75));
    assert_eq!(covered.dimensions(), (100, 100));

    let contained = img.clone().contain(100, 100, Background::Dominant);
    assert_eq!(contained.dimensions(), (100, 100));
    // Padding row at top should have the dominant color.
    assert_eq!(contained.rgba().get_pixel(0, 0).0, [40, 120, 200, 255]);

    let cropped = img.crop(60, 40, 20, 10);
    assert_eq!(cropped.dimensions(), (60, 40));
}

#[test]
fn filters_and_adjustments_modify_pixels_predictably() {
    // Build a two-tone image with an edge so sharpen/blur/contrast all have measurable effect.
    let mut img = Image::create_with_color(32, 32, Color::rgb(60, 120, 180));
    let overlay = Image::create_with_color(16, 32, Color::rgb(200, 80, 60));
    img = img.place(&overlay, Position::TopRight, 0, 0, 100);

    let orig_px = img.rgba().get_pixel(4, 4).0;
    assert_eq!(orig_px, [60, 120, 180, 255]);

    let gray = img.clone().grayscale();
    let gpx = gray.rgba().get_pixel(4, 4).0;
    assert_eq!(gpx[0], gpx[1]);
    assert_eq!(gpx[1], gpx[2]);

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
    // Edge pixel x=15 should now be blended with the right half.
    assert!(blurred.rgba().get_pixel(15, 16).0[0] > 60);

    let sharp = img.clone().sharpen(40);
    assert_ne!(sharp.rgba().get_pixel(15, 16).0, orig_px);

    let pix = img.clone().pixelate(8);
    assert_eq!(pix.dimensions(), (32, 32));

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
fn rotation_flip_conditional_and_formats_roundtrip() {
    let img = Image::create_with_color(40, 20, Color::rgb(10, 200, 100));
    let rot90 = img.clone().rotate(90, Background::Dominant);
    assert_eq!(rot90.dimensions(), (20, 40));

    let rot45 = img.clone().rotate(45, Background::Color(Color::WHITE));
    assert!(rot45.width() > 40 && rot45.height() > 20);

    let cond = img
        .clone()
        .when(true, |i| i.flip(Flip::Horizontal))
        .unless(true, |i| i.resize(10, 10));
    assert_eq!(cond.dimensions(), (40, 20));

    for fmt in [
        Format::Png,
        Format::Jpeg,
        Format::Webp,
        Format::Gif,
        Format::Bmp,
    ] {
        let bytes = img.clone().optimize(fmt, 85).to_bytes().expect("encode ok");
        let decoded = Image::from_bytes(&bytes).expect("decode ok");
        assert_eq!(decoded.dimensions(), (40, 20));
        assert_eq!(decoded.format(), fmt);
    }

    let uri = img.clone().to_png().to_data_uri().expect("data uri");
    assert!(uri.starts_with("data:image/png;base64,"));
    let from_uri = Image::from_base64(&uri).expect("decode data uri");
    assert_eq!(from_uri.dimensions(), (40, 20));
}

#[test]
fn enforces_pixel_limit_before_decoding() {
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
}

#[test]
fn transform_builder_and_strict_parser_validation() {
    let t = Transform::new()
        .width(300)
        .height(200)
        .fit(Fit::Cover)
        .sharpen(20)
        .contrast(15)
        .filter(Filter::Warm)
        .auto_format()
        .quality(82);

    let out = t.apply(Image::create_with_color(600, 400, Color::rgb(80, 90, 100)));
    assert_eq!(out.dimensions(), (300, 200));

    assert!(Transform::parse("unknown=1").is_err());
    assert!(Transform::parse("w=100&w=200").is_err());
    assert!(Transform::parse("dpr=5").is_err());
    assert!(Transform::parse("sharpen=101").is_err());
    assert!(Transform::parse("contrast=120").is_err());
}
