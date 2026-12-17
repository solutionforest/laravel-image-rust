//! Optional end-to-end test with local `U2Netp` weights and ONNX Runtime.

use std::sync::Arc;

use image::{Rgba, RgbaImage};
use laravel_image::{Error, Format, Image, Transform, register_addon, signed_url, verify};
use laravel_image_rmbg::RmbgAddon;

#[test]
#[ignore = "set RMBG_RUNTIME and RMBG_MODEL to the runtime library and u2netp.onnx"]
fn signed_cutout_retains_subject_and_removes_background() -> Result<(), Error> {
    register_addon(Arc::new(RmbgAddon::from_env()?))?;
    let transform = Transform::new()
        .format(Format::Png)
        .addon("rmbg", "threshold=100,binary=true");
    let url = signed_url("/img", "test", "disc.jpg", &transform)?;
    let (parsed, signature) = Transform::parse(url.split_once('?').unwrap().1)?;
    assert!(verify("test", "disc.jpg", &parsed, &signature.unwrap()));
    let (addon, options) = parsed.addon_spec().unwrap();

    let pixels = RgbaImage::from_fn(200, 160, |x, y| {
        if x.abs_diff(100).pow(2) + y.abs_diff(80).pow(2) < 40 * 40 {
            Rgba([220, 30, 30, 255])
        } else {
            Rgba([250, 250, 250, 255])
        }
    });
    let image = Image::from_rgba(pixels, Format::Jpeg).to_png();
    // More requests than the default pool size exercises session reuse.
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                let result = image
                    .clone()
                    .apply_addon(addon, "binary=true,bg=ffffff")
                    .unwrap();
                assert_eq!(result.rgba().get_pixel(5, 5).0, [255; 4]);
                assert_eq!(result.rgba().get_pixel(100, 80).0, [220, 30, 30, 255]);
            });
        }
    });
    let result = image.apply_addon(addon, options)?;
    let decoded = Image::from_bytes(&result.to_bytes()?)?;
    assert_eq!(decoded.format(), Format::Png);
    assert_eq!(decoded.dimensions(), (200, 160));
    assert_eq!(decoded.rgba().get_pixel(100, 80)[3], 255);
    assert_eq!(decoded.rgba().get_pixel(5, 5)[3], 0);
    Ok(())
}
