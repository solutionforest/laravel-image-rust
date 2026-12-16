//! Optional metadata/C2PA segment preservation for JPEG and PNG output.

use crate::Error;
use crate::format::Format;
use crate::transform::MetadataMode;

/// Splices preserved metadata segments from `source` into `encoded` based on `mode`.
///
/// JPEG: APP1 (EXIF/XMP), APP11 (JUMBF/C2PA), and APP13 (IPTC) segments are copied after SOI.
/// `copyright` copies only XMP (APP1 containing the XMP namespace), APP11, and APP13.
/// PNG: ancillary text/EXIF/C2PA chunks (tEXt, iTXt, zTXt, eXIf, caBX) are copied before IEND;
/// ICC (`iCCP`) stays under the existing `icc` policy.
///
/// # Errors
///
/// Returns [`Error::UnsupportedFormat`] for formats other than JPEG/PNG, or [`Error::Encode`]
/// when the encoded container is malformed.
pub(crate) fn splice(
    source: &[u8],
    encoded: Vec<u8>,
    format: Format,
    mode: MetadataMode,
) -> Result<Vec<u8>, Error> {
    if mode == MetadataMode::Strip {
        return Ok(encoded);
    }
    match format {
        Format::Jpeg => splice_jpeg(source, encoded, mode),
        Format::Png => splice_png(source, encoded),
        _ => Err(Error::UnsupportedFormat(
            "metadata=keep/copyright is supported for JPEG and PNG output only".to_owned(),
        )),
    }
}

fn jpeg_segments(source: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    if source.len() < 4 || source[0] != 0xFF || source[1] != 0xD8 {
        return out;
    }
    let mut pos = 2;
    while pos + 4 <= source.len() {
        if source[pos] != 0xFF {
            break;
        }
        let marker = source[pos + 1];
        if marker == 0xDA || marker == 0xD9 {
            break;
        }
        if marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            pos += 2;
            continue;
        }
        let len = usize::from(u16::from_be_bytes([source[pos + 2], source[pos + 3]]));
        if len < 2 || pos + 2 + len > source.len() {
            break;
        }
        let seg = &source[pos..pos + 2 + len];
        let payload = &source[pos + 4..pos + 2 + len];
        let keep = marker == 0xEB
            || marker == 0xED
            || (marker == 0xE1
                && (payload.starts_with(b"http://ns.adobe.com/xap/1.0/")
                    || payload.starts_with(b"http://ns.adobe.com/xmp/extension/")));
        if keep {
            out.push(seg.to_vec());
        }
        pos += 2 + len;
    }
    out
}

#[allow(clippy::needless_pass_by_value)]
fn splice_jpeg(source: &[u8], encoded: Vec<u8>, mode: MetadataMode) -> Result<Vec<u8>, Error> {
    if encoded.len() < 2 || encoded[0] != 0xFF || encoded[1] != 0xD8 {
        return Err(Error::Encode("encoded JPEG is missing SOI".to_owned()));
    }
    let mut segments = jpeg_segments(source);
    if mode == MetadataMode::Keep
        && let Some(exif) = source_exif_segment(source)
    {
        segments.insert(0, exif);
    }
    let mut out = Vec::with_capacity(encoded.len() + segments.iter().map(Vec::len).sum::<usize>());
    out.extend_from_slice(&encoded[..2]);
    for seg in segments {
        out.extend_from_slice(&seg);
    }
    out.extend_from_slice(&encoded[2..]);
    Ok(out)
}

fn source_exif_segment(source: &[u8]) -> Option<Vec<u8>> {
    if source.len() < 4 || source[0] != 0xFF || source[1] != 0xD8 {
        return None;
    }
    let mut pos = 2;
    while pos + 4 <= source.len() {
        if source[pos] != 0xFF {
            return None;
        }
        let marker = source[pos + 1];
        if marker == 0xDA || marker == 0xD9 {
            return None;
        }
        if marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            pos += 2;
            continue;
        }
        let len = usize::from(u16::from_be_bytes([source[pos + 2], source[pos + 3]]));
        if len < 2 || pos + 2 + len > source.len() {
            return None;
        }
        if marker == 0xE1 && source[pos + 4..].starts_with(b"Exif\0\0") {
            return Some(source[pos..pos + 2 + len].to_vec());
        }
        pos += 2 + len;
    }
    None
}

fn splice_png(source: &[u8], mut encoded: Vec<u8>) -> Result<Vec<u8>, Error> {
    const SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
    if source.len() < 8 || &source[..8] != SIGNATURE || encoded.len() < 12 {
        return Err(Error::Encode(
            "encoded or source PNG is malformed".to_owned(),
        ));
    }
    if !encoded.ends_with(&[0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82]) {
        return Err(Error::Encode("encoded PNG is missing IEND".to_owned()));
    }
    let mut chunks = Vec::new();
    let mut pos = 8;
    while pos + 12 <= source.len() {
        let len = u32::from_be_bytes([
            source[pos],
            source[pos + 1],
            source[pos + 2],
            source[pos + 3],
        ]) as usize;
        if pos + 12 + len > source.len() {
            return Err(Error::Encode("malformed source PNG chunk".to_owned()));
        }
        let kind = &source[pos + 4..pos + 8];
        if matches!(kind, b"tEXt" | b"iTXt" | b"zTXt" | b"eXIf" | b"caBX") {
            chunks.extend_from_slice(&source[pos..pos + 12 + len]);
        }
        pos += 12 + len;
    }
    let iend_start = encoded.len() - 12;
    let mut out = Vec::with_capacity(encoded.len() + chunks.len());
    out.extend_from_slice(&encoded[..iend_start]);
    out.extend_from_slice(&chunks);
    out.extend_from_slice(&encoded[iend_start..]);
    encoded.clear();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_metadata_modes_preserve_or_strip_text_chunks() {
        let encoded = crate::image::Image::create_with_color(2, 2, crate::color::Color::WHITE)
            .to_png()
            .to_bytes()
            .unwrap();
        let text_chunk = [
            0, 0, 0, 18, b't', b'E', b'X', b't', b'C', b'o', b'm', b'm', b'e', b'n', b't', 0, b'C',
            b'o', b'p', b'y', b'r', b'i', b'g', b'h', b't', 0, 0, 0, 0, 0,
        ];
        let mut source = encoded.clone();
        let iend = source.len() - 12;
        source.splice(iend..iend, text_chunk);
        let kept = splice(&source, encoded.clone(), Format::Png, MetadataMode::Keep).unwrap();
        assert!(kept.windows(4).any(|w| w == b"tEXt"));
        let stripped = splice(&source, encoded.clone(), Format::Png, MetadataMode::Strip).unwrap();
        assert!(!stripped.windows(4).any(|w| w == b"tEXt"));
    }
}
