//! ICC colour-profile classification shared by encoding and format negotiation.

use std::io::Cursor;

use image::{ImageDecoder, ImageReader};

/// Classification of a source image's embedded ICC colour profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceIcc {
    /// The source carries no ICC profile (its colours are assumed to be sRGB).
    None,
    /// The source carries an sRGB ICC profile.
    Srgb,
    /// The source carries a non-sRGB profile (Display P3, Adobe RGB, ...).
    NonSrgb,
}

/// Classifies an embedded ICC profile: a `desc`/`mluc` description containing `sRGB` is treated as
/// sRGB, an absent profile as [`SourceIcc::None`], and anything else as [`SourceIcc::NonSrgb`].
#[must_use]
pub(crate) fn classify(profile: Option<&[u8]>) -> SourceIcc {
    profile.map_or(SourceIcc::None, |bytes| match description(bytes) {
        Some(text) if text.to_ascii_lowercase().contains("srgb") => SourceIcc::Srgb,
        _ => SourceIcc::NonSrgb,
    })
}

/// Reads the source header (no pixel decode) and classifies its embedded ICC profile.
#[must_use]
pub(crate) fn source_icc(bytes: &[u8]) -> SourceIcc {
    classify(raw_profile(bytes).as_deref())
}

/// Reads the raw embedded ICC profile bytes from the source header (no pixel decode).
#[must_use]
pub(crate) fn raw_profile(bytes: &[u8]) -> Option<Vec<u8>> {
    let reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut decoder = reader.into_decoder().ok()?;
    decoder.icc_profile().ok().flatten()
}

/// Parses the human-readable description from an ICC profile's `desc` or `mluc` tag.
#[must_use]
pub(crate) fn description(profile: &[u8]) -> Option<String> {
    if profile.len() < 132 {
        return None;
    }
    let count = u32::from_be_bytes(profile.get(128..132)?.try_into().ok()?) as usize;
    for index in 0..count {
        let entry_start = 132usize.checked_add(index.checked_mul(12)?)?;
        let entry = profile.get(entry_start..entry_start.checked_add(12)?)?;
        if entry.get(0..4)? != b"desc" {
            continue;
        }
        let offset = u32::from_be_bytes(entry.get(4..8)?.try_into().ok()?) as usize;
        let size = u32::from_be_bytes(entry.get(8..12)?.try_into().ok()?) as usize;
        let end = offset.checked_add(size)?.min(profile.len());
        if offset >= end {
            continue;
        }
        if let Some(text) = parse_tag(profile.get(offset..end)?) {
            return Some(text);
        }
    }
    None
}

fn parse_tag(tag: &[u8]) -> Option<String> {
    let kind = tag.get(0..4)?;
    if kind == b"desc" {
        // textDescriptionType: ASCII count (u32) at offset 8, then the NUL-terminated string.
        let length = u32::from_be_bytes(tag.get(8..12)?.try_into().ok()?) as usize;
        let start = 12usize;
        let end = start.checked_add(length)?.min(tag.len());
        if start >= end {
            return None;
        }
        let text = &tag[start..end];
        let text = text.strip_suffix(&[0]).unwrap_or(text);
        return Some(String::from_utf8_lossy(text).into_owned());
    }
    if kind == b"mluc" {
        // multiLocalizedUnicodeType: record count/size, then UTF-16BE records.
        let records = u32::from_be_bytes(tag.get(8..12)?.try_into().ok()?) as usize;
        let record_size = u32::from_be_bytes(tag.get(12..16)?.try_into().ok()?) as usize;
        if record_size < 12 {
            return None;
        }
        for index in 0..records {
            let base = 16usize.checked_add(index.checked_mul(record_size)?)?;
            let record = tag.get(base..base.checked_add(record_size)?)?;
            let length = u32::from_be_bytes(record.get(4..8)?.try_into().ok()?) as usize;
            let offset = u32::from_be_bytes(record.get(8..12)?.try_into().ok()?) as usize;
            let end = offset.checked_add(length)?.min(tag.len());
            if offset >= end || !length.is_multiple_of(2) {
                continue;
            }
            let utf16: Vec<u16> = tag
                .get(offset..end)?
                .as_chunks::<2>()
                .0
                .iter()
                .map(|chunk| u16::from_be_bytes(*chunk))
                .collect();
            return Some(String::from_utf16_lossy(&utf16));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{SourceIcc, classify, description};

    fn profile_with_desc(text: &str) -> Vec<u8> {
        // Minimal ICC profile: 128-byte header, one `desc` tag at offset 144.
        let mut out = vec![0u8; 128];
        out.extend_from_slice(&1u32.to_be_bytes()); // tag count
        out.extend_from_slice(b"desc");
        out.extend_from_slice(&144u32.to_be_bytes());
        let mut tag = b"desc\0\0\0\0".to_vec();
        let bytes = text.as_bytes();
        tag.extend_from_slice(&u32::try_from(bytes.len() + 1).unwrap().to_be_bytes());
        tag.extend_from_slice(bytes);
        tag.push(0);
        out.extend_from_slice(&u32::try_from(tag.len()).unwrap().to_be_bytes());
        out.extend_from_slice(&tag);
        out
    }

    #[test]
    fn classifies_profiles_by_description() {
        assert_eq!(classify(None), SourceIcc::None);
        assert_eq!(
            classify(Some(&profile_with_desc("sRGB IEC61966-2.1"))),
            SourceIcc::Srgb
        );
        assert_eq!(
            classify(Some(&profile_with_desc("Display P3"))),
            SourceIcc::NonSrgb
        );
        assert_eq!(classify(Some(b"not a profile")), SourceIcc::NonSrgb);
        assert_eq!(
            description(&profile_with_desc("Display P3")).as_deref(),
            Some("Display P3")
        );
    }

    #[test]
    fn fixture_descriptions_are_recognised() {
        let p3 = description(include_bytes!("../tests/fixtures/DisplayP3.icc")).unwrap_or_default();
        assert!(p3.to_ascii_lowercase().contains("display p3"));
        let adobe =
            description(include_bytes!("../tests/fixtures/AdobeRGB1998.icc")).unwrap_or_default();
        assert!(adobe.to_ascii_lowercase().contains("adobe rgb"));
    }
}
