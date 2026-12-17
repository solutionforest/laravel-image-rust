# Background removal for Laravel Image

Use `rmbg` to cut out a subject locally with ONNX Runtime. Keep the edges transparent for PNG or `WebP`, or choose a solid color for JPEG.

![A kingfisher on its original background, a checkerboard showing PNG transparency, and a pale blue background](https://raw.githubusercontent.com/solutionforest/laravel-image-rust/8d5e281cd8d0cb0bdd5c50133ce2c1a83bcbc027/docs/assets/rmbg.png)

*`U2Netp` output from a cropped [kingfisher photo](https://commons.wikimedia.org/wiki/File:Branch-bird-wing-wildlife-portrait.jpg) (CC0). The checkerboard shows transparency.*

## Install

In a Rust 1.99+ project, add both crates. If you already use `solutionforest-laravel-image` 0.3 from crates.io, run only the second command.

```sh
cargo add solutionforest-laravel-image@0.3
cargo add solutionforest-laravel-image-rmbg@0.1
```

Install [ONNX Runtime](https://github.com/microsoft/onnxruntime/releases) 1.31+ for your platform and download [u2netp.onnx](https://github.com/danielgatis/rembg/releases/download/v0.0.0/u2netp.onnx). The build fetches neither file. Check the model's license before deployment.

Set these paths in the process running your application. This example uses Linux with ONNX Runtime 1.31.1.

```sh
export RMBG_RUNTIME=/opt/onnxruntime/lib/libonnxruntime.so.1.31.1
export RMBG_MODEL=/opt/models/u2netp.onnx
```

## Save a transparent PNG and a JPEG

Register the addon once at startup, before other code initializes ONNX Runtime. The empty option string keeps the default soft mask.

```no_run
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

## Serve a signed URL

After registration, use the same addon with the Laravel Image route. Pass decoded options to the helper so it can encode and sign them.

```no_run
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
| `binary=true` | Keep the source alpha above the threshold and clear the rest. The default binary threshold is 128. |
| `bg=d6e3ff` | Composite onto an opaque six-digit RGB color. Omit for transparency. |

For animated inputs use `anim=first`. After changing models, restart workers and clear cached derivatives with `laravel image:clear`.

## Configure inference

`RMBG_PRESET` defaults to `u2net` (320×320). For 1024×1024 models choose `isnet`, `isnet_anime` or `birefnet` (logits). Set `RMBG_SESSIONS` for concurrent inferences and `RMBG_INTRA_THREADS` for CPU threads per session. Both default to 1 and accept 1–64. Each session loads its own copy of the model.

From the repository root, run `cargo test --workspace` for tests without a model. With the two paths set and `U2Netp` weights installed, run `cargo test -p solutionforest-laravel-image-rmbg --test u2netp -- --ignored` to check concurrent inference and PNG output.

Preprocessing and masking adapted from [rmbg-rs](https://github.com/WarRaft/rmbg-rs) (MIT, see LICENSE-rmbg-rs).
