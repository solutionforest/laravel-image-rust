//! Pluggable image driver and custom transformation contracts.

use std::fmt;
use std::io::Cursor;
use std::str::FromStr;
use std::sync::Arc;

use image::codecs::avif::AvifEncoder;
use image::codecs::bmp::BmpEncoder;
use image::codecs::gif::GifEncoder;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::codecs::webp::WebPEncoder;
use image::{ColorType, DynamicImage, ImageDecoder, ImageEncoder, ImageReader, RgbaImage};
use rayon::prelude::*;

use crate::Error;
use crate::format::Format;

/// Output of decoding image bytes through an [`ImageDriver`].
#[derive(Clone, Debug)]
pub struct DecodedImage {
    /// Decoded RGBA pixel buffer (already EXIF-oriented).
    pub rgba: RgbaImage,
    /// Detected source format.
    pub format: Format,
    /// Embedded ICC colour profile, if the source carried one.
    pub icc_profile: Option<Vec<u8>>,
}

/// Custom image transformation hook (equivalent to Laravel PHP's `Transformation` contract).
///
/// Implement this trait to plug domain-specific filters, overlays, or pixel algorithms into an
/// [`crate::Image`] chain via [`crate::Image::transform`].
pub trait Transformation: fmt::Debug + Send + Sync {
    /// Mutates the RGBA pixel buffer in place.
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] if the transformation fails.
    fn apply(&self, image: &mut RgbaImage) -> Result<(), Error>;
}

/// Backend driver responsible for decoding, inspecting, and encoding image bytes.
///
/// The default [`PureRustDriver`] has zero native C dependencies. Applications needing custom
/// codecs or `libvips` can implement this trait and attach it via [`crate::Image::with_driver`].
pub trait ImageDriver: fmt::Debug + Send + Sync {
    /// Reads dimensions from the image header without performing a full pixel decode.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Decode`] or [`Error::UnsupportedFormat`] if the header is invalid.
    fn dimensions(&self, bytes: &[u8]) -> Result<(u32, u32), Error>;

    /// Decodes `bytes` into an EXIF-oriented RGBA buffer, enforcing `max_pixels` before allocation.
    ///
    /// # Errors
    ///
    /// Returns [`Error::TooLarge`], [`Error::UnsupportedFormat`], or [`Error::Decode`].
    fn decode(&self, bytes: &[u8], max_pixels: u64) -> Result<DecodedImage, Error>;

    /// Decodes `bytes` while hinting the size the pixels will be resized to (`target`, if known).
    ///
    /// Drivers may use this to shrink-on-load: decoding a 6 MP JPEG directly at 1/2, 1/4, or
    /// 1/8 resolution is dramatically cheaper than a full decode followed by a downscale. The
    /// default implementation ignores the hint and calls [`ImageDriver::decode`].
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`ImageDriver::decode`].
    fn decode_with_hint(
        &self,
        bytes: &[u8],
        max_pixels: u64,
        target: Option<(u32, u32)>,
    ) -> Result<DecodedImage, Error> {
        let _ = target;
        self.decode(bytes, max_pixels)
    }

    /// Encodes `image` in `format` with `quality` (`1..=100`, clamped by the driver).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Encode`] if encoding fails.
    fn encode(&self, image: &RgbaImage, format: Format, quality: u8) -> Result<Vec<u8>, Error>;

    /// Encodes `image` into `format`, embedding `icc` (when the codec supports it) so colour
    /// profiles survive a transform round-trip.
    ///
    /// The default implementation ignores `icc` and calls [`ImageDriver::encode`]; drivers that
    /// can embed colour profiles (such as [`PureRustDriver`]) override it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Encode`] if encoding fails.
    fn encode_with_icc(
        &self,
        image: &RgbaImage,
        format: Format,
        quality: u8,
        icc: Option<&[u8]>,
    ) -> Result<Vec<u8>, Error> {
        let _ = icc;
        self.encode(image, format, quality)
    }

    /// Encodes progressive JPEG or interlaced PNG output.
    ///
    /// Drivers that cannot emit progressive output keep this default, which reports an
    /// unsupported-format error instead of silently producing baseline output.
    ///
    /// # Errors
    ///
    /// Returns [`Error::UnsupportedFormat`] when unsupported, or [`Error::Encode`] on failure.
    fn encode_progressive(
        &self,
        image: &RgbaImage,
        format: Format,
        quality: u8,
        icc: Option<&[u8]>,
    ) -> Result<Vec<u8>, Error> {
        let _ = (image, format, quality, icc);
        Err(Error::UnsupportedFormat(
            "progressive output requires the libvips driver (IMAGE_DRIVER=vips)".to_owned(),
        ))
    }

    /// Picks a face-aware focal point `(fx, fy)` in `0.0..=1.0`, or `None` to use the shared
    /// in-tree heuristic. Drivers with a native face detector (or an external sidecar) override
    /// this; the default returns `None`.
    fn face_focal(&self, image: &RgbaImage) -> Option<(f64, f64)> {
        let _ = image;
        None
    }

    /// Picks a `width` x `height` crop of `image` using a content-aware saliency strategy
    /// (`pos=smart`).
    ///
    /// Returns `None` to use the shared in-tree saliency focal point. Drivers backed by a native
    /// smart-crop (such as the libvips `smartcrop` attention strategy) override this so the
    /// operation runs on their own code. The returned image must be exactly `width` x `height`.
    fn smart_crop(&self, image: &RgbaImage, width: u32, height: u32) -> Option<RgbaImage> {
        let _ = (image, width, height);
        None
    }

    /// Trims a uniform border around `image` (`trim=...`) using the driver's own implementation.
    ///
    /// `tolerance` is the URL tolerance (`1..=100`, 100 = most permissive). Returns `None` to use
    /// the shared in-tree edge scanner, which is what the pure driver does. Native drivers (such
    /// as libvips `find_trim`) override this. A fully uniform image must be returned unchanged so
    /// a 1x1 transparent icon never collapses.
    fn trim(&self, image: &RgbaImage, tolerance: u8) -> Option<RgbaImage> {
        let _ = (image, tolerance);
        None
    }
}

/// Which [`ImageDriver`] implementation the application should use (`IMAGE_DRIVER`).
///
/// The default is [`DriverKind::Pure`], which has no native C dependencies. [`DriverKind::Vips`]
/// requires the crate to be compiled with the `vips` feature and the libvips system library to be
/// installed; selecting it in a build without that feature fails at boot instead of silently
/// falling back to the pure driver.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DriverKind {
    /// The default pure-Rust driver ([`PureRustDriver`]).
    #[default]
    Pure,
    /// The optional libvips driver (`--features vips`).
    Vips,
}

impl DriverKind {
    /// Parses an `IMAGE_DRIVER` value (`pure` or `vips`, case-insensitive).
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidParameter`] for any other value.
    pub fn parse(value: &str) -> Result<Self, Error> {
        match value.trim().to_ascii_lowercase().as_str() {
            "pure" => Ok(Self::Pure),
            "vips" => Ok(Self::Vips),
            other => Err(Error::InvalidParameter(format!(
                "IMAGE_DRIVER must be `pure` or `vips`, not `{other}`"
            ))),
        }
    }

    /// Builds the driver for this kind, initialising libvips once when selected.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidConfig`] when [`DriverKind::Vips`] is selected but the crate was not
    /// built with the `vips` feature, or [`Error::DriverUnavailable`] when libvips is missing, too
    /// old, or fails to initialise.
    pub fn build(self) -> Result<Arc<dyn ImageDriver>, Error> {
        match self {
            Self::Pure => Ok(Arc::new(PureRustDriver)),
            Self::Vips => build_vips(),
        }
    }
}

impl FromStr for DriverKind {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl fmt::Display for DriverKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Pure => "pure",
            Self::Vips => "vips",
        })
    }
}

#[cfg(feature = "vips")]
fn build_vips() -> Result<Arc<dyn ImageDriver>, Error> {
    let driver = crate::vips::VipsDriver::shared()?;
    let erased: Arc<dyn ImageDriver> = driver;
    Ok(erased)
}

#[cfg(not(feature = "vips"))]
fn build_vips() -> Result<Arc<dyn ImageDriver>, Error> {
    Err(Error::InvalidConfig(
        "IMAGE_DRIVER=vips requires rebuilding with `--features vips`",
    ))
}

/// Default pure-Rust image driver (MIT/Apache-2.0 codecs, `#![forbid(unsafe_code)]`).
#[derive(Clone, Copy, Debug, Default)]
pub struct PureRustDriver;

impl ImageDriver for PureRustDriver {
    fn dimensions(&self, bytes: &[u8]) -> Result<(u32, u32), Error> {
        let reader = ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|e| Error::Decode(e.to_string()))?;
        let Some(img_fmt) = reader.format() else {
            return Err(Error::UnsupportedFormat(
                "could not detect image format from bytes".to_owned(),
            ));
        };
        let _ = Format::from_image_format(img_fmt)?;
        reader
            .into_dimensions()
            .map_err(|e| Error::Decode(e.to_string()))
    }

    fn decode(&self, bytes: &[u8], max_pixels: u64) -> Result<DecodedImage, Error> {
        let reader = ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|e| Error::Decode(e.to_string()))?;
        let Some(img_fmt) = reader.format() else {
            return Err(Error::UnsupportedFormat(
                "could not detect image format from bytes".to_owned(),
            ));
        };
        let format = Format::from_image_format(img_fmt)?;

        let mut decoder = reader
            .into_decoder()
            .map_err(|e| Error::Decode(e.to_string()))?;
        let (w, h) = decoder.dimensions();
        let total = u64::from(w) * u64::from(h);
        if total > max_pixels {
            return Err(Error::TooLarge {
                width: w,
                height: h,
                max_pixels,
            });
        }
        let orientation = decoder.orientation().ok();
        let icc_profile = crate::icc::rgb_profile(decoder.icc_profile().ok().flatten());
        let mut dynamic =
            DynamicImage::from_decoder(decoder).map_err(|e| Error::Decode(e.to_string()))?;
        if let Some(orientation) = orientation {
            dynamic.apply_orientation(orientation);
        }

        Ok(DecodedImage {
            rgba: dynamic.to_rgba8(),
            format,
            icc_profile,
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

        // Only JPEG decode benefits from DCT-domain scaling here.
        let reader = ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|e| Error::Decode(e.to_string()))?;
        let Some(img_fmt) = reader.format() else {
            return self.decode(bytes, max_pixels);
        };
        if Format::from_image_format(img_fmt)? != Format::Jpeg {
            return self.decode(bytes, max_pixels);
        }

        // Read header-only metadata: original dimensions (for the pixel guardrail), format, and
        // EXIF orientation.
        let mut header = reader
            .into_decoder()
            .map_err(|e| Error::Decode(e.to_string()))?;
        let (src_w, src_h) = header.dimensions();
        if u64::from(src_w) * u64::from(src_h) > max_pixels {
            return Err(Error::TooLarge {
                width: src_w,
                height: src_h,
                max_pixels,
            });
        }
        let orientation = header.orientation().ok();
        let icc_profile = crate::icc::rgb_profile(header.icc_profile().ok().flatten());
        drop(header);

        // EXIF orientations 5-8 rotate a quarter turn after decode, so the target (expressed in
        // the oriented frame) must be swapped into the stored frame before picking a DCT scale.
        let (target_w, target_h) = if matches!(
            orientation,
            Some(
                image::metadata::Orientation::Rotate90
                    | image::metadata::Orientation::Rotate270
                    | image::metadata::Orientation::Rotate90FlipH
                    | image::metadata::Orientation::Rotate270FlipH
            )
        ) {
            (target_h, target_w)
        } else {
            (target_w, target_h)
        };

        if let Some(rgba) = decode_jpeg_scaled(bytes, src_w, src_h, target_w, target_h) {
            let mut dynamic = DynamicImage::ImageRgba8(rgba);
            if let Some(orientation) = orientation {
                dynamic.apply_orientation(orientation);
            }
            return Ok(DecodedImage {
                rgba: dynamic.into_rgba8(),
                format: Format::Jpeg,
                icc_profile,
            });
        }

        self.decode(bytes, max_pixels)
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
        let q = quality.clamp(1, 100);
        let (w, h) = image.dimensions();
        let mut out = Vec::new();

        match format {
            Format::Jpeg => {
                // Flatten alpha onto white for JPEG.
                let rgb = flatten_to_rgb(image, [255, 255, 255]);
                let mut encoder = JpegEncoder::new_with_quality(&mut out, q);
                if let Some(icc) = icc {
                    let _ = encoder.set_icc_profile(icc.to_vec());
                }
                encoder
                    .write_image(&rgb, w, h, ColorType::Rgb8.into())
                    .map_err(|e| Error::Encode(e.to_string()))?;
            }
            Format::Png => {
                let mut encoder = PngEncoder::new(&mut out);
                if let Some(icc) = icc {
                    let _ = encoder.set_icc_profile(icc.to_vec());
                }
                encoder
                    .write_image(image.as_raw(), w, h, ColorType::Rgba8.into())
                    .map_err(|e| Error::Encode(e.to_string()))?;
            }
            Format::Webp => {
                #[cfg(feature = "webp-lossy")]
                {
                    // The libwebp binding does not expose ICC embedding, so inject the profile
                    // into the RIFF container ourselves on the lossy path.
                    if q < 100 {
                        let encoder = webp::Encoder::from_rgba(image.as_raw(), w, h);
                        let mem = encoder.encode(f32::from(q));
                        let webp_bytes = mem.to_vec();
                        return match icc {
                            Some(profile) => {
                                crate::animation::embed_webp_icc(&webp_bytes, profile, w, h)
                                    .ok_or_else(|| {
                                        Error::Encode(
                                            "failed to embed ICC profile into lossy WebP"
                                                .to_owned(),
                                        )
                                    })
                            }
                            None => Ok(webp_bytes),
                        };
                    }
                }
                let mut encoder = WebPEncoder::new_lossless(&mut out);
                if let Some(icc) = icc {
                    let _ = encoder.set_icc_profile(icc.to_vec());
                }
                encoder
                    .write_image(image.as_raw(), w, h, ColorType::Rgba8.into())
                    .map_err(|e| Error::Encode(e.to_string()))?;
            }
            Format::Avif => {
                // `IMAGE_AVIF_SPEED` (0 = slowest/best .. 10 = fastest) trades encode time for
                // compression. Default 8 keeps on-the-fly AVIF responsive.
                let encoder = AvifEncoder::new_with_speed_quality(&mut out, avif_speed(), q);
                // The pure-Rust AVIF encoder in `image` 0.25 does not expose ICC embedding, so
                // colour profiles are dropped for AVIF output (documented limitation).
                encoder
                    .write_image(image.as_raw(), w, h, ColorType::Rgba8.into())
                    .map_err(|e| Error::Encode(e.to_string()))?;
            }
            Format::Gif => {
                let mut encoder = GifEncoder::new(&mut out);
                encoder
                    .encode(image.as_raw(), w, h, ColorType::Rgba8.into())
                    .map_err(|e| Error::Encode(e.to_string()))?;
            }
            Format::Bmp => {
                let encoder = BmpEncoder::new(&mut out);
                encoder
                    .write_image(image.as_raw(), w, h, ColorType::Rgba8.into())
                    .map_err(|e| Error::Encode(e.to_string()))?;
            }
            Format::Tiff => {
                let mut cursor = Cursor::new(Vec::new());
                let encoder = image::codecs::tiff::TiffEncoder::new(&mut cursor);
                encoder
                    .write_image(image.as_raw(), w, h, ColorType::Rgba8.into())
                    .map_err(|e| Error::Encode(e.to_string()))?;
                out = cursor.into_inner();
            }
        }

        Ok(out)
    }
}

/// Scale factor (1, 2, 4, or 8) for JPEG shrink-on-load, or `None` when the requested target is
/// not at least half the source in both axes.
pub(crate) fn scale_factor(src_w: u32, src_h: u32, target_w: u32, target_h: u32) -> Option<u32> {
    let fx = src_w.checked_div(target_w).unwrap_or(8);
    let fy = src_h.checked_div(target_h).unwrap_or(8);
    let ratio = fx.min(fy);
    let mut factor = 1_u32;
    while factor * 2 <= ratio && factor < 8 {
        factor *= 2;
    }
    (factor >= 2).then_some(factor)
}

/// Decodes a JPEG at the smallest DCT scale (1/2, 1/4, 1/8) that still covers the target size,
/// then expands to RGBA. Returns `None` if the pixel layout is unsupported so the caller can fall
/// back to a full decode.
fn decode_jpeg_scaled(
    bytes: &[u8],
    src_w: u32,
    src_h: u32,
    target_w: u32,
    target_h: u32,
) -> Option<RgbaImage> {
    let factor = scale_factor(src_w, src_h, target_w, target_h)?;
    let requested_w = u16::try_from(src_w / factor).ok()?;
    let requested_h = u16::try_from(src_h / factor).ok()?;

    let mut decoder = jpeg_decoder::Decoder::new(Cursor::new(bytes));
    decoder.scale(requested_w, requested_h).ok()?;
    let pixels = decoder.decode().ok()?;
    let info = decoder.info()?;
    let (width, height) = (u32::from(info.width), u32::from(info.height));

    let pixel_count = usize::try_from(width.checked_mul(height)?).ok()?;
    let mut rgba = vec![0_u8; pixel_count * 4];
    match info.pixel_format {
        jpeg_decoder::PixelFormat::RGB24 => {
            rgba.par_chunks_exact_mut(4)
                .enumerate()
                .for_each(|(i, out)| {
                    let s = i * 3;
                    out[0] = pixels[s];
                    out[1] = pixels[s + 1];
                    out[2] = pixels[s + 2];
                    out[3] = 255;
                });
        }
        jpeg_decoder::PixelFormat::L8 => {
            rgba.par_chunks_exact_mut(4)
                .enumerate()
                .for_each(|(i, out)| {
                    let v = pixels[i];
                    out[0] = v;
                    out[1] = v;
                    out[2] = v;
                    out[3] = 255;
                });
        }
        jpeg_decoder::PixelFormat::L16 | jpeg_decoder::PixelFormat::CMYK32 => return None,
    }

    RgbaImage::from_raw(width, height, rgba)
}

/// Reads `IMAGE_AVIF_SPEED` (0..=10), defaulting to 8.
pub(crate) fn avif_speed() -> u8 {
    std::env::var("IMAGE_AVIF_SPEED")
        .ok()
        .and_then(|v| v.trim().parse::<u8>().ok())
        .map_or(8, |v| v.min(10))
}

fn flatten_to_rgb(image: &RgbaImage, bg: [u8; 3]) -> Vec<u8> {
    let mut rgb = Vec::with_capacity(image.width() as usize * image.height() as usize * 3);
    for px in image.as_raw().as_chunks::<4>().0 {
        let a = u16::from(px[3]);
        if a == 255 {
            rgb.extend_from_slice(&px[0..3]);
        } else {
            let inv = 255 - a;
            rgb.push(((u16::from(px[0]) * a + u16::from(bg[0]) * inv + 127) / 255) as u8);
            rgb.push(((u16::from(px[1]) * a + u16::from(bg[1]) * inv + 127) / 255) as u8);
            rgb.push(((u16::from(px[2]) * a + u16::from(bg[2]) * inv + 127) / 255) as u8);
        }
    }
    rgb
}
