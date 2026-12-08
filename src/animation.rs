//! Animated GIF/WebP detection and frame-by-frame GIF transforms.

use std::io::Cursor;

use image::codecs::gif::{GifDecoder, GifEncoder, Repeat};
use image::metadata::LoopCount;
use image::{AnimationDecoder, Frame};

use crate::Error;
use crate::format::Format;
use crate::image::Image;
use crate::transform::Transform;

/// Lightweight animation facts read from the container header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AnimationInfo {
    /// Whether the source contains more than one frame.
    pub animated: bool,
    /// Number of frames declared by the container (>= 1).
    pub frames: u32,
    /// Detected source format.
    pub format: Format,
    /// Declared canvas width (`0` when unknown).
    pub width: u32,
    /// Declared canvas height (`0` when unknown).
    pub height: u32,
}

/// Detects animation by scanning container headers (no pixel decoding, no allocation).
pub(crate) fn detect(bytes: &[u8]) -> AnimationInfo {
    if let Some((frames, width, height)) = gif_info(bytes) {
        return AnimationInfo {
            animated: frames > 1,
            frames: frames.max(1),
            format: Format::Gif,
            width,
            height,
        };
    }
    if let Some((frames, width, height)) = webp_info(bytes) {
        return AnimationInfo {
            animated: frames > 1,
            frames: frames.max(1),
            format: Format::Webp,
            width,
            height,
        };
    }
    AnimationInfo {
        animated: false,
        frames: 1,
        format: Format::Jpeg,
        width: 0,
        height: 0,
    }
}

/// Counts GIF image descriptors without decoding pixels. Returns `None` when `bytes` is not a GIF.
fn gif_info(bytes: &[u8]) -> Option<(u32, u32, u32)> {
    if bytes.len() < 13 || (&bytes[0..6] != b"GIF87a" && &bytes[0..6] != b"GIF89a") {
        return None;
    }
    let width = u32::from(u16::from_le_bytes(bytes[6..8].try_into().ok()?));
    let height = u32::from(u16::from_le_bytes(bytes[8..10].try_into().ok()?));
    let packed = bytes[10];
    let mut pos = 13_usize;
    if packed & 0x80 != 0 {
        let entries = 1_usize << (u32::from(packed & 0x07) + 1);
        pos = pos.checked_add(entries * 3)?;
    }

    let mut frames = 0_u32;
    while pos < bytes.len() {
        match bytes[pos] {
            // Trailer (0x3B) and any unrecognized byte both end the scan.
            0x2C => {
                let descriptor = bytes.get(pos + 1..pos + 10)?;
                let local_packed = descriptor[8];
                frames = frames.saturating_add(1);
                let mut cursor = pos + 10;
                if local_packed & 0x80 != 0 {
                    let entries = 1_usize << (u32::from(local_packed & 0x07) + 1);
                    cursor = cursor.checked_add(entries * 3)?;
                }
                // LZW minimum code size, then data sub-blocks.
                cursor = cursor.checked_add(1)?;
                cursor = skip_sub_blocks(bytes, cursor)?;
                pos = cursor;
            }
            0x21 => {
                // Extension introducer + label, then data sub-blocks.
                let cursor = pos.checked_add(2)?;
                pos = skip_sub_blocks(bytes, cursor)?;
            }
            _ => break,
        }
    }
    Some((frames, width, height))
}

/// Skips a GIF sequence of length-prefixed sub-blocks, returning the position after the terminator.
fn skip_sub_blocks(bytes: &[u8], mut pos: usize) -> Option<usize> {
    loop {
        let len = *bytes.get(pos)?;
        pos = pos.checked_add(1)?;
        if len == 0 {
            return Some(pos);
        }
        pos = pos.checked_add(usize::from(len))?;
        if pos > bytes.len() {
            return None;
        }
    }
}

/// Counts WebP animation frames (`ANMF` chunks) and reads the `VP8X` canvas dimensions.
/// Returns `None` when `bytes` is not a WebP, and a single frame for a static WebP.
fn webp_info(bytes: &[u8]) -> Option<(u32, u32, u32)> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return None;
    }
    let mut pos = 12_usize;
    let mut frames = 0_u32;
    let mut has_anim = false;
    let mut width = 0_u32;
    let mut height = 0_u32;
    while pos + 8 <= bytes.len() {
        let fourcc = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().ok()?) as usize;
        let payload = pos.checked_add(8)?;
        if fourcc == b"ANIM" {
            has_anim = true;
        } else if fourcc == b"ANMF" {
            frames = frames.saturating_add(1);
        } else if fourcc == b"VP8X" && size >= 10 && payload + 10 <= bytes.len() {
            width = read_u24(&bytes[payload + 4..payload + 7]).saturating_add(1);
            height = read_u24(&bytes[payload + 7..payload + 10]).saturating_add(1);
        }
        let next = payload.checked_add(size)?.checked_add(size & 1)?;
        if next <= pos {
            break;
        }
        pos = next;
    }
    if frames == 0 && !has_anim {
        Some((1, width, height))
    } else {
        Some((frames.max(1), width, height))
    }
}

fn read_u24(bytes: &[u8]) -> u32 {
    u32::from(bytes[0]) | (u32::from(bytes[1]) << 8) | (u32::from(bytes[2]) << 16)
}

/// Resizes/crops every GIF frame, preserving frame count, delays, and loop count.
///
/// `max_frames` and `max_pixels` (total across all frames) guard against decompression bombs.
pub(crate) fn transform_gif(
    bytes: &[u8],
    transform: &Transform,
    max_pixels: u64,
    max_frames: u32,
) -> Result<Vec<u8>, Error> {
    let decoder = GifDecoder::new(Cursor::new(bytes)).map_err(|e| Error::Decode(e.to_string()))?;
    let loop_count = decoder.loop_count();
    let mut frames: Vec<Frame> = Vec::new();
    let mut total_pixels: u64 = 0;

    for frame in decoder.into_frames() {
        let frame = frame.map_err(|e| Error::Decode(e.to_string()))?;
        if u32::try_from(frames.len()).unwrap_or(u32::MAX) >= max_frames {
            return Err(Error::TooManyFrames {
                frames: u32::try_from(frames.len()).unwrap_or(u32::MAX),
                max_frames,
            });
        }
        let (w, h) = frame.buffer().dimensions();
        total_pixels = total_pixels.saturating_add(u64::from(w) * u64::from(h));
        if total_pixels > max_pixels {
            return Err(Error::TooLarge {
                width: w,
                height: h,
                max_pixels,
            });
        }
        let image = Image::from_rgba(frame.buffer().clone(), Format::Gif);
        let processed = transform.apply_with_limit(image, max_pixels)?;
        frames.push(Frame::from_parts(
            processed.rgba().clone(),
            0,
            0,
            frame.delay(),
        ));
    }

    if frames.len() > 1 {
        let repeat = match loop_count {
            LoopCount::Infinite => Repeat::Infinite,
            LoopCount::Finite(n) => Repeat::Finite(u16::try_from(n.get()).unwrap_or(u16::MAX)),
        };
        let mut out = Vec::new();
        {
            let mut encoder = GifEncoder::new(&mut out);
            let _ = encoder.set_repeat(repeat);
            encoder
                .encode_frames(frames)
                .map_err(|e| Error::Encode(e.to_string()))?;
        }
        return Ok(out);
    }

    // Single-frame GIF: encode through the normal driver path.
    let image = Image::from_rgba(
        frames
            .pop()
            .map_or_else(|| image::RgbaImage::new(1, 1), Frame::into_buffer),
        Format::Gif,
    );
    image.encode(Format::Gif, 100)
}
