//! Animated GIF/WebP detection and frame-by-frame GIF transforms.

use std::io::Cursor;

use image::codecs::gif::{GifDecoder, GifEncoder, Repeat};
use image::codecs::webp::WebPDecoder;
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
    let frames = process_frames(decoder.into_frames(), transform, max_pixels, max_frames)?;
    encode_gif(frames, loop_count)
}

/// Decodes every animated WebP frame, applies the transform, and encodes an animated GIF.
///
/// Rust's pure WebP encoder only writes single frames, so an animated WebP source falls back to
/// animated GIF output (rather than silently flattening).
pub(crate) fn transform_webp_to_gif(
    bytes: &[u8],
    transform: &Transform,
    max_pixels: u64,
    max_frames: u32,
) -> Result<Vec<u8>, Error> {
    let decoder = WebPDecoder::new(Cursor::new(bytes)).map_err(|e| Error::Decode(e.to_string()))?;
    let loop_count = decoder.loop_count();
    let frames = process_frames(decoder.into_frames(), transform, max_pixels, max_frames)?;
    encode_gif(frames, loop_count)
}

fn process_frames<I>(
    frames: I,
    transform: &Transform,
    max_pixels: u64,
    max_frames: u32,
) -> Result<Vec<Frame>, Error>
where
    I: Iterator<Item = image::ImageResult<Frame>>,
{
    let mut out: Vec<Frame> = Vec::new();
    let mut total_pixels: u64 = 0;
    for frame in frames {
        let frame = frame.map_err(|e| Error::Decode(e.to_string()))?;
        if u32::try_from(out.len()).unwrap_or(u32::MAX) >= max_frames {
            return Err(Error::TooManyFrames {
                frames: u32::try_from(out.len()).unwrap_or(u32::MAX),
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
        out.push(Frame::from_parts(
            processed.rgba().clone(),
            0,
            0,
            frame.delay(),
        ));
    }
    Ok(out)
}

fn encode_gif(mut frames: Vec<Frame>, loop_count: LoopCount) -> Result<Vec<u8>, Error> {
    if frames.is_empty() {
        return Err(Error::Decode(
            "animated image contained no frames".to_owned(),
        ));
    }
    if frames.len() > 1 {
        let repeat = match loop_count {
            LoopCount::Infinite => Repeat::Infinite,
            LoopCount::Finite(n) => Repeat::Finite(u16::try_from(n.get()).unwrap_or(u16::MAX)),
        };
        let mut out = Vec::new();
        {
            // Speed 10 uses the fast NeuQuant path instead of the very slow speed 1 default.
            let mut encoder = GifEncoder::new_with_speed(&mut out, 10);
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

/// Removes application-extension blocks whose identifier is `XMP DataXMP`, keeping
/// `NETSCAPE2.0` and every other block, and rewrites the container up to its trailer.
///
/// Fails closed: returns `None` when the block structure cannot be walked to the trailer, because
/// a malformed GIF may hide metadata that could not be removed.
pub(crate) fn sanitize_gif(bytes: &[u8]) -> Option<Vec<u8>> {
    if bytes.len() < 13 || (&bytes[0..6] != b"GIF87a" && &bytes[0..6] != b"GIF89a") {
        return None;
    }
    let packed = *bytes.get(10)?;
    let mut header_end = 13usize;
    if packed & 0x80 != 0 {
        let entries = 1_usize << (u32::from(packed & 0x07) + 1);
        header_end = header_end.checked_add(entries.checked_mul(3)?)?;
    }
    if header_end > bytes.len() {
        return None;
    }

    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(bytes.get(..header_end)?);

    let mut pos = header_end;
    let mut reached_trailer = false;
    while pos < bytes.len() {
        match *bytes.get(pos)? {
            0x3B => {
                out.push(0x3B);
                reached_trailer = true;
                break;
            }
            0x21 => {
                let label = *bytes.get(pos + 1)?;
                let mut cursor = pos.checked_add(2)?;
                cursor = skip_sub_blocks(bytes, cursor)?;
                let is_xmp_app = label == 0xFF
                    && bytes.get(pos + 2) == Some(&11)
                    && bytes.get(pos + 3..pos + 14) == Some(b"XMP DataXMP".as_slice());
                if !is_xmp_app {
                    out.extend_from_slice(bytes.get(pos..cursor)?);
                }
                pos = cursor;
            }
            0x2C => {
                let descriptor = bytes.get(pos + 1..pos + 10)?;
                let local_packed = descriptor[8];
                let mut cursor = pos.checked_add(10)?;
                if local_packed & 0x80 != 0 {
                    let entries = 1_usize << (u32::from(local_packed & 0x07) + 1);
                    cursor = cursor.checked_add(entries.checked_mul(3)?)?;
                }
                cursor = cursor.checked_add(1)?;
                cursor = skip_sub_blocks(bytes, cursor)?;
                out.extend_from_slice(bytes.get(pos..cursor)?);
                pos = cursor;
            }
            _ => return None,
        }
    }
    if reached_trailer { Some(out) } else { None }
}

/// Strips EXIF/XMP chunks from a WebP (always) and its ICC profile (`strip_icc`), updating the
/// `VP8X` feature flags and RIFF size. Non-WebP input is returned unchanged.
///
/// Fails closed: returns `None` when the RIFF container cannot be fully parsed, because a
/// truncated or malformed file may hide `EXIF`/`XMP` chunks that could not be removed.
pub(crate) fn sanitize_webp(bytes: &[u8], strip_icc: bool) -> Option<Vec<u8>> {
    let chunks = parse_riff_chunks(bytes)?;
    let has_exif_or_xmp = chunks
        .iter()
        .any(|(fourcc, _)| matches!(*fourcc, b"EXIF" | b"XMP "));
    let has_icc = chunks.iter().any(|(fourcc, _)| *fourcc == b"ICCP");
    if !(has_exif_or_xmp || strip_icc && has_icc) {
        return Some(bytes.to_vec());
    }

    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&[0, 0, 0, 0]);
    out.extend_from_slice(b"WEBP");
    for (fourcc, payload) in chunks {
        if matches!(fourcc, b"EXIF" | b"XMP ") || (strip_icc && fourcc == b"ICCP".as_slice()) {
            continue;
        }
        if fourcc == b"VP8X".as_slice() {
            // Clear the EXIF (0x08) and XMP (0x04) flags, plus ICC (0x20) when stripping.
            let mut patched = payload.to_vec();
            if let Some(flags) = patched.first_mut() {
                *flags &= !0x08;
                *flags &= !0x04;
                if strip_icc {
                    *flags &= !0x20;
                }
            }
            append_riff_chunk(&mut out, fourcc, &patched);
        } else {
            append_riff_chunk(&mut out, fourcc, payload);
        }
    }
    let riff_size = u32::try_from(out.len().saturating_sub(8)).unwrap_or(u32::MAX);
    out[4..8].copy_from_slice(&riff_size.to_le_bytes());
    Some(out)
}

/// Embeds an ICC profile into a WebP produced by a codec that cannot set it itself (the optional
/// `webp-lossy` libwebp path), creating or patching the `VP8X` extended-format header.
///
/// Returns `None` when the RIFF container cannot be parsed.
#[cfg(feature = "webp-lossy")]
pub(crate) fn embed_webp_icc(bytes: &[u8], icc: &[u8], width: u32, height: u32) -> Option<Vec<u8>> {
    if icc.is_empty() {
        return Some(bytes.to_vec());
    }
    let chunks = parse_riff_chunks(bytes)?;
    let mut out = Vec::with_capacity(bytes.len().saturating_add(icc.len() + 32));
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&[0, 0, 0, 0]);
    out.extend_from_slice(b"WEBP");
    let mut wrote_header = false;
    for (fourcc, payload) in chunks {
        if fourcc == b"ICCP" {
            continue;
        }
        if fourcc == b"VP8X" {
            let mut patched = payload.to_vec();
            if let Some(flags) = patched.first_mut() {
                *flags |= 0x20;
            }
            append_riff_chunk(&mut out, fourcc, &patched);
            append_riff_chunk(&mut out, b"ICCP", icc);
            wrote_header = true;
        } else {
            append_riff_chunk(&mut out, fourcc, payload);
        }
    }
    if !wrote_header {
        // libwebp's simple lossy output has no VP8X chunk; prepend one before the image chunk.
        let mut header = vec![0u8; 10];
        header[0] = 0x20; // ICC flag
        header[4..7].copy_from_slice(&width.saturating_sub(1).to_le_bytes()[..3]);
        header[7..10].copy_from_slice(&height.saturating_sub(1).to_le_bytes()[..3]);
        let mut rebuilt = Vec::with_capacity(out.len() + 18);
        rebuilt.extend_from_slice(&out[..12]);
        append_riff_chunk(&mut rebuilt, b"VP8X", &header);
        append_riff_chunk(&mut rebuilt, b"ICCP", icc);
        rebuilt.extend_from_slice(&out[12..]);
        out = rebuilt;
    }
    let riff_size = u32::try_from(out.len().saturating_sub(8)).unwrap_or(u32::MAX);
    out[4..8].copy_from_slice(&riff_size.to_le_bytes());
    Some(out)
}

fn parse_riff_chunks(bytes: &[u8]) -> Option<Vec<(&[u8], &[u8])>> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return None;
    }
    let mut chunks = Vec::new();
    let mut pos = 12_usize;
    while pos + 8 <= bytes.len() {
        let fourcc = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().ok()?) as usize;
        let start = pos.checked_add(8)?;
        let end = start.checked_add(size)?;
        if end > bytes.len() {
            return None;
        }
        chunks.push((fourcc, &bytes[start..end]));
        pos = end.checked_add(size & 1)?;
    }
    Some(chunks)
}

fn append_riff_chunk(out: &mut Vec<u8>, fourcc: &[u8], payload: &[u8]) {
    out.extend_from_slice(fourcc);
    let size = u32::try_from(payload.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(payload);
    if payload.len() % 2 == 1 {
        out.push(0);
    }
}

#[cfg(test)]
mod sanitize_tests {
    use super::{append_riff_chunk, sanitize_gif, sanitize_webp};

    fn webp_with_exif() -> Vec<u8> {
        let mut out = b"RIFF\0\0\0\0WEBP".to_vec();
        append_riff_chunk(&mut out, b"VP8X", &[0x08, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        append_riff_chunk(&mut out, b"ANIM", &[0; 6]);
        append_riff_chunk(&mut out, b"EXIF", b"Exif\0\0GPS-secret");
        let size = u32::try_from(out.len() - 8).unwrap_or(u32::MAX);
        out[4..8].copy_from_slice(&size.to_le_bytes());
        out
    }

    #[test]
    fn strips_exif_from_well_formed_webp() {
        let clean = sanitize_webp(&webp_with_exif(), false);
        assert!(clean.is_some_and(|b| !b.windows(4).any(|w| w == b"EXIF")));
    }

    #[test]
    fn truncated_webp_fails_closed() {
        let full = webp_with_exif();
        // The trailing EXIF chunk now claims more bytes than exist.
        assert!(sanitize_webp(&full[..full.len() - 3], false).is_none());
    }

    fn looping_gif_with_xmp() -> Vec<u8> {
        use image::codecs::gif::{GifEncoder, Repeat};
        use image::{Delay, Frame, RgbaImage};
        let mut out = Vec::new();
        {
            let mut encoder = GifEncoder::new(&mut out);
            encoder.set_repeat(Repeat::Infinite).unwrap();
            let frames: Vec<Frame> = (0..2)
                .map(|i| {
                    Frame::from_parts(
                        RgbaImage::from_pixel(16, 12, image::Rgba([i * 40, 10, 20, 255])),
                        0,
                        0,
                        Delay::from_numer_denom_ms(100, 1),
                    )
                })
                .collect();
            encoder.encode_frames(frames).unwrap();
        }
        let mut block = vec![0x21, 0xFF, 11];
        block.extend_from_slice(b"XMP DataXMP");
        block.extend_from_slice(&[3, b'a', b'b', b'c', 0]);
        let trailer = out.len() - 1;
        assert_eq!(out[trailer], 0x3B);
        out.splice(trailer..trailer, block);
        out
    }

    #[test]
    fn strips_xmp_application_extension_and_keeps_netscape() {
        let clean = sanitize_gif(&looping_gif_with_xmp()).expect("well-formed gif");
        assert!(!clean.windows(11).any(|w| w == b"XMP DataXMP"));
        assert!(clean.windows(11).any(|w| w == b"NETSCAPE2.0"));
        assert_eq!(clean.last(), Some(&0x3B));
    }

    #[test]
    fn gif_without_trailer_fails_closed() {
        let full = looping_gif_with_xmp();
        // Drop the trailer: the container can no longer be walked to its end.
        assert!(sanitize_gif(&full[..full.len() - 1]).is_none());
    }
}
