# ONNX background removal for Laravel Image

Use `addon=rmbg` to produce a transparent cut-out. The [setup guide](https://github.com/solutionforest/laravel-image-rust#add-background-removal) covers installation, model presets and CPU limits.

Set `RMBG_RUNTIME` to the ONNX Runtime 1.31+ shared library and `RMBG_MODEL` to a
U2-Net or `U2Netp` ONNX file. Register the addon once at application boot.

```no_run
use std::sync::Arc;
use laravel_image::{Format, Transform, register_addon, signed_url};
use laravel_image_rmbg::RmbgAddon;

fn main() -> Result<(), laravel_image::Error> {
    register_addon(Arc::new(RmbgAddon::from_env()?))?;
    let cutout = Transform::new().format(Format::Png).addon("rmbg", "threshold=10");
    let url = signed_url("/img", "example-key", "shoe.jpg", &cutout)?;
    println!("{url}");
    Ok(())
}
```

Pass comma-separated options to `Transform::addon` or `Image::apply_addon`.
Use `threshold=10` to remove faint edges, `binary=true` for a hard mask,
or `bg=ffffff` to composite onto white for JPEG. Use PNG or WebP to keep alpha.

From the repository root, run `cargo test --workspace` for offline tests.
With the two paths set and `U2Netp` weights installed, run
`cargo test -p solutionforest-laravel-image-rmbg --test u2netp -- --ignored`
to check concurrent inference and PNG output.

Preprocessing and masking adapted from [rmbg-rs](https://github.com/WarRaft/rmbg-rs)
(MIT, see LICENSE-rmbg-rs).
