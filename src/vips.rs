//! Optional libvips [`ImageDriver`] implementation (requires the `vips` feature).
//!
//! This module is only compiled with `--features vips`. It is the only place in the crate that
//! contains `unsafe`, and only for two reviewed FFI calls that the safe wrapper does not expose:
//! blocking untrusted libvips loaders and reading libvips' version. Everything else runs through
//! the `libvips` crate's safe, generated operations.
//!
//! The driver is a drop-in [`ImageDriver`] implementation: it uses libvips shrink-on-load for
//! decoding (the dominant cold-path cost) and libvips savers for encoding (mozjpeg/libwebp/libheif
//! when the system library was built with them). Resizing and filters still run in the shared
//! pipeline, so behaviour matches the pure-Rust driver.

#![allow(unsafe_code)]

use std::io::Cursor;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use image::{ImageReader, RgbaImage};
use libvips::ops::{self, BandFormat, ForeignHeifCompression, ForeignKeep};
use libvips::{VipsApp, VipsImage};

use crate::Error;
use crate::driver::{DecodedImage, ImageDriver, PureRustDriver, scale_factor};
use crate::format::Format;
use crate::icc;

/// libvips encodes JPEG/PNG/WebP/AVIF; GIF and BMP are delegated to the pure driver.
const MINIMUM_VIPS: (u32, u32) = (8, 15);

/// A process-wide, initialised libvips driver.
///
/// Construct one with [`VipsDriver::shared`] (libvips may only be initialised once per process).
pub struct VipsDriver {
    app: VipsApp,
}

impl std::fmt::Debug for VipsDriver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VipsDriver")
            .field("version", &self.version())
            .finish()
    }
}

impl VipsDriver {
    /// Returns the process-wide libvips driver, initialising libvips once with the hardened
    /// settings described in the crate documentation.
    ///
    /// # Errors
    ///
    /// Returns [`Error::DriverUnavailable`] when libvips is missing, older than 8.15, or fails to
    /// initialise.
    pub fn shared() -> Result<Arc<Self>, Error> {
        static CELL: OnceLock<Result<Arc<VipsDriver>, Error>> = OnceLock::new();
        match CELL.get_or_init(Self::initialise) {
            Ok(driver) => Ok(Arc::clone(driver)),
            Err(error) => Err(error.clone()),
        }
    }

    fn initialise() -> Result<Arc<Self>, Error> {
        let app = VipsApp::new("laravel-image-rust", false).map_err(|error| {
            Error::DriverUnavailable(format!("failed to initialise libvips: {error:?}"))
        })?;

        let version = app
            .version_string()
            .map_err(|error| Error::DriverUnavailable(format!("libvips version: {error:?}")))?
            .to_owned();
        let (major, minor) = parse_version(&version).ok_or_else(|| {
            Error::DriverUnavailable(format!("could not parse libvips version `{version}`"))
        })?;
        if (major, minor) < MINIMUM_VIPS {
            return Err(Error::DriverUnavailable(format!(
                "libvips {version} is too old; Laravel Image requires >= 8.15"
            )));
        }

        // Security hardening. Loaders for untrusted formats (SVG, PDF, ImageMagick, TIFF, RAW,
        // FITS, ...) are disabled; we additionally only ever call the loaders for the formats the
        // crate supports. `vips_block_untrusted_set` is not exposed by the safe wrapper.
        //
        // SAFETY: libvips has been initialised above and this call takes a single `gboolean` with
        // no pointer arguments, so it cannot violate memory safety.
        unsafe {
            libvips::bindings::vips_block_untrusted_set(1);
        }
        // Our CPU semaphore already bounds request parallelism; keep libvips single-threaded per
        // operation and disable its operation cache so untrusted input cannot grow it.
        app.concurrency_set(1);
        app.cache_set_max(0);

        Ok(Arc::new(Self { app }))
    }

    /// libvips version string (for diagnostics and the boot log).
    #[must_use]
    pub fn version(&self) -> String {
        self.app
            .version_string()
            .map_or_else(|_| "unknown".to_owned(), ToOwned::to_owned)
    }
}

impl ImageDriver for VipsDriver {
    fn dimensions(&self, bytes: &[u8]) -> Result<(u32, u32), Error> {
        let format = detect_format(bytes)?;
        let image = load_header(format, bytes)?;
        dims(&image)
    }

    fn decode(&self, bytes: &[u8], max_pixels: u64) -> Result<DecodedImage, Error> {
        let format = detect_format(bytes)?;
        // BMP has no libvips buffer loader in the generated bindings; use the pure driver.
        if matches!(format, Format::Bmp | Format::Tiff) {
            return PureRustDriver.decode(bytes, max_pixels);
        }
        let header = load_header(format, bytes)?;
        let (width, height) = dims(&header)?;
        check_pixel_limit(width, height, max_pixels)?;

        let image = load_full(format, bytes)?;
        let oriented =
            ops::autorot(&image).map_err(|error| vips_decode_error("autorot", &error))?;
        let rgba = to_rgba(&oriented)?;
        Ok(DecodedImage {
            rgba,
            format,
            icc_profile: icc::rgb_profile(icc::raw_profile(bytes)),
        })
    }

    fn decode_with_hint(
        &self,
        bytes: &[u8],
        max_pixels: u64,
        target: Option<(u32, u32)>,
    ) -> Result<DecodedImage, Error> {
        let Some((target_w, target_h)) = target else {
            return self.decode(bytes, max_pixels);
        };
        let format = detect_format(bytes)?;
        // Only JPEG benefits from libvips shrink-on-load. Everything else takes the full path so
        // output geometry and quality match the pure driver.
        if format != Format::Jpeg && !matches!(format, Format::Bmp | Format::Tiff) {
            return self.decode(bytes, max_pixels);
        }
        if matches!(format, Format::Bmp | Format::Tiff) {
            return PureRustDriver.decode_with_hint(bytes, max_pixels, target);
        }

        let header = load_header(format, bytes)?;
        let (stored_w, stored_h) = dims(&header)?;
        check_pixel_limit(stored_w, stored_h, max_pixels)?;

        // The target is expressed in the oriented frame; shrink applies to the stored frame, so
        // swap the axes for the quarter-turn EXIF orientations (5-8), matching the pure driver.
        let orientation = header.get_orientation();
        let quarter_turn = matches!(orientation, 5..=8);
        let (target_w, target_h) = if quarter_turn {
            (target_h, target_w)
        } else {
            (target_w, target_h)
        };
        let factor = scale_factor(stored_w, stored_h, target_w, target_h).unwrap_or(1);
        let shrink = i32::try_from(factor).unwrap_or(1);

        // `ops::jpegload_buffer_with_opts` must not be used: the generated binding passes the
        // loader's output-only `flags` argument as an input, and libvips then writes through a
        // null pointer (SIGSEGV). An option string sets only `shrink`. The bytes were already
        // sniffed as JPEG above and untrusted loaders are blocked, so libvips selects
        // `jpegload_buffer`; orientation is applied by `autorot`, as in the full decode path.
        let image = VipsImage::new_from_buffer(bytes, &format!("[shrink={shrink}]"))
            .map_err(|error| vips_decode_error("jpegload_buffer", &error))?;
        let oriented =
            ops::autorot(&image).map_err(|error| vips_decode_error("autorot", &error))?;
        let rgba = to_rgba(&oriented)?;
        Ok(DecodedImage {
            rgba,
            format: Format::Jpeg,
            icc_profile: icc::rgb_profile(icc::raw_profile(bytes)),
        })
    }

    fn encode(&self, image: &RgbaImage, format: Format, quality: u8) -> Result<Vec<u8>, Error> {
        self.encode_with_icc(image, format, quality, None)
    }

    fn encode_with_icc(
        &self,
        image: &RgbaImage,
        format: Format,
        quality: u8,
        icc: Option<&[u8]>,
    ) -> Result<Vec<u8>, Error> {
        encode_vips(image, format, quality, icc, false)
    }

    fn encode_progressive(
        &self,
        image: &RgbaImage,
        format: Format,
        quality: u8,
        icc: Option<&[u8]>,
    ) -> Result<Vec<u8>, Error> {
        encode_vips(image, format, quality, icc, true)
    }

    fn smart_crop(&self, image: &RgbaImage, width: u32, height: u32) -> Option<RgbaImage> {
        // `cover` guarantees the resized image is at least the target in both axes, so
        // `smartcrop` always has a window to pick. Any failure falls back to the in-tree focal
        // point rather than returning a broken derivative.
        let source = rgba_to_vips(image).ok()?;
        let cropped = ops::smartcrop(
            &source,
            i32::try_from(width).ok()?,
            i32::try_from(height).ok()?,
        )
        .ok()?;
        to_rgba(&cropped).ok()
    }

    fn trim(&self, image: &RgbaImage, tolerance: u8) -> Option<RgbaImage> {
        let source = rgba_to_vips(image).ok()?;
        // libvips' default `find_trim` background is white; use the top-left pixel like the pure
        // scanner so any uniform border colour is trimmed.
        let reference = image.get_pixel(0, 0).0;
        let options = ops::FindTrimOptions {
            threshold: vips_trim_threshold(tolerance),
            background: reference
                .iter()
                .map(|&channel| f64::from(channel))
                .collect(),
            ..ops::FindTrimOptions::default()
        };
        let (left, top, width, height) = ops::find_trim_with_opts(&source, &options).ok()?;
        if width <= 0 || height <= 0 {
            return None;
        }
        let (src_w, src_h) = image.dimensions();
        let (left, top) = (
            u32::try_from(left.max(0)).ok()?,
            u32::try_from(top.max(0)).ok()?,
        );
        let width = u32::try_from(width).unwrap_or(0);
        let height = u32::try_from(height).unwrap_or(0);
        // A degenerate box means libvips saw the whole image as background; keep the source so a
        // fully uniform image (for example a 1x1 transparent icon) never collapses to nothing.
        if width == 0 || height == 0 || (width <= 1 && height <= 1) {
            return None;
        }
        // Only skip the crop when libvips found nothing to trim on either axis; a border on one
        // axis only (for example letterbox bars) must still be removed.
        if width >= src_w && height >= src_h {
            return Some(image.clone());
        }
        if left.saturating_add(width) > src_w || top.saturating_add(height) > src_h {
            return None;
        }
        Some(image::imageops::crop_imm(image, left, top, width, height).to_image())
    }
}

#[allow(clippy::too_many_lines)]
fn encode_vips(
    image: &RgbaImage,
    format: Format,
    quality: u8,
    icc: Option<&[u8]>,
    progressive: bool,
) -> Result<Vec<u8>, Error> {
    // GIF and BMP are not exposed by the generated libvips savers; keep the shared behaviour.
    let (width, height) = image.dimensions();
    let raw = image.as_raw();

    let source = match format {
        Format::Jpeg | Format::Png | Format::Webp | Format::Avif => {
            VipsImage::new_from_memory_copy(
                raw,
                i32::try_from(width).unwrap_or(i32::MAX),
                i32::try_from(height).unwrap_or(i32::MAX),
                4,
                BandFormat::Uchar,
            )
            .map_err(|error| Error::Encode(format!("libvips memory image: {error:?}")))?
        }
        Format::Gif | Format::Bmp | Format::Tiff => {
            return PureRustDriver.encode_with_icc(image, format, quality, icc);
        }
    };

    let profile = ProfileFile::create(icc);
    let profile_path = profile.path_string();
    let keep = if profile_path.is_some() {
        ForeignKeep::Icc
    } else {
        ForeignKeep::None
    };
    let q = i32::from(quality.clamp(1, 100));

    match format {
        Format::Jpeg => {
            let options = ops::JpegsaveBufferOptions {
                q,
                keep,
                profile: profile_path,
                interlace: progressive,
                ..ops::JpegsaveBufferOptions::default()
            };
            ops::jpegsave_buffer_with_opts(&source, &options)
                .map_err(|error| encode_error("jpegsave_buffer", &error))
        }
        Format::Png => {
            let options = ops::PngsaveBufferOptions {
                keep,
                profile: profile_path,
                interlace: progressive,
                ..ops::PngsaveBufferOptions::default()
            };
            ops::pngsave_buffer_with_opts(&source, &options)
                .map_err(|error| encode_error("pngsave_buffer", &error))
        }
        Format::Webp => {
            // Mirror the pure driver: lossy WebP is only produced when the `webp-lossy`
            // feature is enabled and the quality is below 100; otherwise both drivers encode
            // losslessly so the same URL yields equivalent pixels.
            let lossy = cfg!(feature = "webp-lossy") && q < 100;
            let options = ops::WebpsaveBufferOptions {
                q: if lossy { q } else { 100 },
                lossless: !lossy,
                // Lossless WebP's default effort makes on-the-fly encoding very slow; effort
                // only affects compression ratio, never the decoded pixels.
                effort: if lossy { 4 } else { 0 },
                keep,
                profile: profile_path,
                ..ops::WebpsaveBufferOptions::default()
            };
            ops::webpsave_buffer_with_opts(&source, &options)
                .map_err(|error| encode_error("webpsave_buffer", &error))
        }
        Format::Avif => {
            // `IMAGE_AVIF_SPEED` (0 = best .. 10 = fastest) controls the pure encoder; map it to
            // libheif's effort (high effort is very slow for little size gain).
            let speed = crate::driver::avif_speed();
            let effort = i32::from((10_u8.saturating_sub(speed)) / 2);
            let options = ops::HeifsaveBufferOptions {
                q,
                bitdepth: 8,
                compression: ForeignHeifCompression::Av1,
                effort,
                keep,
                profile: profile_path,
                ..ops::HeifsaveBufferOptions::default()
            };
            // libheif (AV1) is an optional libvips dependency; fall back to the pure AVIF
            // encoder when the system library was built without it.
            ops::heifsave_buffer_with_opts(&source, &options).map_or_else(
                |_error| PureRustDriver.encode_with_icc(image, format, quality, icc),
                Ok,
            )
        }
        Format::Gif | Format::Bmp | Format::Tiff => {
            PureRustDriver.encode_with_icc(image, format, quality, icc)
        }
    }
}

/// Detects the source format using the shared header sniffer, rejecting anything the crate does
/// not support (which also guarantees we never call an untrusted libvips loader).
fn detect_format(bytes: &[u8]) -> Result<Format, Error> {
    let reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|error| Error::Decode(error.to_string()))?;
    let Some(image_format) = reader.format() else {
        return Err(Error::UnsupportedFormat(
            "could not detect image format from bytes".to_owned(),
        ));
    };
    Format::from_image_format(image_format)
}

/// Loads only the header (lazy evaluation, no pixel decode) with the format-specific loader.
fn load_header(format: Format, bytes: &[u8]) -> Result<VipsImage, Error> {
    let loaded = match format {
        // Never autorotate or shrink here: callers need the stored dimensions.
        Format::Jpeg => ops::jpegload_buffer(bytes),
        Format::Png => ops::pngload_buffer(bytes),
        Format::Webp => ops::webpload_buffer(bytes),
        Format::Gif => ops::gifload_buffer(bytes),
        Format::Avif => ops::heifload_buffer(bytes),
        Format::Bmp | Format::Tiff => {
            return Err(Error::UnsupportedFormat(
                "BMP/TIFF decoding uses the pure driver".to_owned(),
            ));
        }
    };
    loaded.map_err(|error| vips_decode_error("header load", &error))
}

/// Loads the full image (first frame for animated GIF/WebP, matching `anim=first`).
fn load_full(format: Format, bytes: &[u8]) -> Result<VipsImage, Error> {
    load_header(format, bytes)
}

fn dims(image: &VipsImage) -> Result<(u32, u32), Error> {
    let width = u32::try_from(image.get_width())
        .map_err(|_| Error::Decode("invalid image width".to_owned()))?;
    let height = u32::try_from(image.get_height())
        .map_err(|_| Error::Decode("invalid image height".to_owned()))?;
    Ok((width, height))
}

fn check_pixel_limit(width: u32, height: u32, max_pixels: u64) -> Result<(), Error> {
    if u64::from(width) * u64::from(height) > max_pixels {
        return Err(Error::TooLarge {
            width,
            height,
            max_pixels,
        });
    }
    Ok(())
}

/// Normalises any libvips image to a 4-band `uchar` RGBA buffer without altering pixel values.
///
/// Colour conversion is deliberately avoided (an ICC profile is captured separately and
/// re-embedded on encode); only band layout is changed.
fn to_rgba(image: &VipsImage) -> Result<RgbaImage, Error> {
    let cast = match image.get_format() {
        Ok(BandFormat::Uchar) => None,
        _ => Some(
            // `shift` correctly reduces higher integer depths (for example a 16-bit AVIF) to
            // 8-bit instead of truncating the low byte.
            ops::cast_with_opts(image, BandFormat::Uchar, &ops::CastOptions { shift: true })
                .map_err(|error| vips_decode_error("cast", &error))?,
        ),
    };
    let base = cast.as_ref().unwrap_or(image);
    let interpretation = base.get_interpretation().ok();
    let bands = base.get_bands();

    let rgba = if matches!(interpretation, Some(ops::Interpretation::Cmyk)) {
        // CMYK JPEGs: convert to sRGB, then add an opaque alpha band.
        let srgb = ops::colourspace(base, ops::Interpretation::Srgb)
            .map_err(|error| vips_decode_error("colourspace", &error))?;
        ops::addalpha(&srgb).map_err(|error| vips_decode_error("addalpha", &error))?
    } else {
        match bands {
            4 => return buffer_to_rgba(base),
            3 => ops::addalpha(base).map_err(|error| vips_decode_error("addalpha", &error))?,
            1 | 2 => {
                let grey_a = ops::extract_band(base, 0)
                    .map_err(|error| vips_decode_error("extract_band", &error))?;
                let grey_b = ops::extract_band(base, 0)
                    .map_err(|error| vips_decode_error("extract_band", &error))?;
                let grey_c = ops::extract_band(base, 0)
                    .map_err(|error| vips_decode_error("extract_band", &error))?;
                let rgb = ops::bandjoin(&mut [grey_a, grey_b, grey_c])
                    .map_err(|error| vips_decode_error("bandjoin", &error))?;
                if bands == 2 {
                    let alpha = ops::extract_band(base, 1)
                        .map_err(|error| vips_decode_error("extract_band", &error))?;
                    ops::bandjoin(&mut [rgb, alpha])
                        .map_err(|error| vips_decode_error("bandjoin", &error))?
                } else {
                    ops::addalpha(&rgb).map_err(|error| vips_decode_error("addalpha", &error))?
                }
            }
            other => {
                return Err(Error::UnsupportedFormat(format!(
                    "libvips produced an unsupported {other}-band image"
                )));
            }
        }
    };

    buffer_to_rgba(&rgba)
}

/// Builds a libvips image from an RGBA buffer without altering pixel values.
///
/// The interpretation is set to sRGB so libvips' smart-crop attention and trim background
/// detection operate on the same colour model as the source.
fn rgba_to_vips(image: &RgbaImage) -> Result<VipsImage, Error> {
    let (width, height) = image.dimensions();
    let source = VipsImage::new_from_memory_copy(
        image.as_raw(),
        i32::try_from(width).unwrap_or(i32::MAX),
        i32::try_from(height).unwrap_or(i32::MAX),
        4,
        BandFormat::Uchar,
    )
    .map_err(|error| Error::Encode(format!("libvips memory image: {error:?}")))?;
    let options = ops::CopyOptions {
        width: i32::try_from(width).unwrap_or(i32::MAX),
        height: i32::try_from(height).unwrap_or(i32::MAX),
        bands: 4,
        interpretation: ops::Interpretation::Srgb,
        ..ops::CopyOptions::default()
    };
    ops::copy_with_opts(&source, &options)
        .map_err(|error| Error::Encode(format!("libvips copy: {error:?}")))
}

/// Maps the URL `trim` tolerance (`1..=100`) onto libvips' absolute per-pixel `find_trim`
/// threshold, matching the scaling the pure driver applies.
fn vips_trim_threshold(tolerance: u8) -> f64 {
    let scaled = u16::from(tolerance.min(100)) * 255 / 100;
    f64::from(scaled)
}

fn buffer_to_rgba(image: &VipsImage) -> Result<RgbaImage, Error> {
    let (width, height) = dims(image)?;
    let memory = image.image_write_to_memory();
    let expected = usize::try_from(u64::from(width) * u64::from(height) * 4)
        .map_err(|_| Error::Decode("image is too large to address in memory".to_owned()))?;
    if memory.len() != expected {
        return Err(Error::Decode(format!(
            "libvips returned {} bytes for a {width}x{height} RGBA image",
            memory.len()
        )));
    }
    RgbaImage::from_raw(width, height, memory)
        .ok_or_else(|| Error::Decode("could not build RGBA buffer".to_owned()))
}

fn vips_decode_error(context: &str, error: &libvips::error::Error) -> Error {
    Error::Decode(format!("libvips {context}: {error:?}"))
}

fn encode_error(context: &str, error: &libvips::error::Error) -> Error {
    Error::Encode(format!("libvips {context}: {error:?}"))
}

fn parse_version(version: &str) -> Option<(u32, u32)> {
    let mut parts = version.trim().split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    Some((major, minor))
}

/// A temporary file holding an ICC profile for a libvips saver's `profile` option.
///
/// libvips loads the profile by filename; the safe wrapper does not expose setting the profile
/// blob on an image, so encode writes the profile to a unique temp file and removes it afterwards.
struct ProfileFile {
    path: Option<PathBuf>,
}

impl ProfileFile {
    fn create(icc: Option<&[u8]>) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let Some(profile) = icc else {
            return Self { path: None };
        };
        let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("laravel-image-{}-{unique}.icc", std::process::id()));
        // The profile bytes come from the untrusted source image and the name is predictable, so
        // never follow a pre-planted file or symlink: `create_new` is O_CREAT|O_EXCL.
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let written = options
            .open(&path)
            .and_then(|mut file| std::io::Write::write_all(&mut file, profile));
        match written {
            Ok(()) => Self { path: Some(path) },
            Err(error) => {
                // Only remove the file if we created it (a pre-existing path yields AlreadyExists).
                if error.kind() != std::io::ErrorKind::AlreadyExists {
                    let _ = std::fs::remove_file(&path);
                }
                Self { path: None }
            }
        }
    }

    fn path_string(&self) -> Option<String> {
        self.path
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned())
    }
}

impl Drop for ProfileFile {
    fn drop(&mut self) {
        if let Some(path) = &self.path {
            let _ = std::fs::remove_file(path);
        }
    }
}
