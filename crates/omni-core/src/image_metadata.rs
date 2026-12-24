//! Read-only metadata reporting for the image Inspector: the bounded full
//! EXIF dump, and what a Strip Metadata Copy would drop from this source.
//! Nothing here writes.

use crate::media_transforms::{SourceImageFormat, exif_orientation, source_format_for};
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

/// EXIF rows shown before the dump is cut off, the document outline budget.
pub const EXIF_ROW_BUDGET: usize = 40;
/// Longest value shown; maker notes and similar blobs run to kilobytes.
const VALUE_CHARS: usize = 120;
/// Largest file scanned for strippable segments.
const SCAN_BYTES: u64 = 64 * 1024 * 1024;

type Rows = Vec<(String, String)>;

fn read_exif(path: &Path) -> Option<exif::Exif> {
    let file = File::open(path).ok()?;
    exif::Reader::new()
        .read_from_container(&mut BufReader::new(file))
        .ok()
}

/// Every EXIF field the file carries, bounded at [`EXIF_ROW_BUDGET`] with a
/// note naming how many stay hidden.
pub fn exif_dump_rows(path: &Path) -> Rows {
    let Some(exif) = read_exif(path) else {
        return Vec::new();
    };
    let total = exif.fields().count();
    let mut rows: Rows = exif
        .fields()
        .take(EXIF_ROW_BUDGET)
        .map(|field| {
            let ifd = if field.ifd_num == exif::In::THUMBNAIL {
                "Thumbnail "
            } else {
                ""
            };
            let value = field.display_value().with_unit(&exif).to_string();
            let mut short: String = value.chars().take(VALUE_CHARS).collect();
            if short.len() < value.len() {
                short.push('…');
            }
            (format!("EXIF {ifd}{}", field.tag), short)
        })
        .collect();
    if total > EXIF_ROW_BUDGET {
        rows.push((
            "EXIF".into(),
            format!("… {} more fields not shown", total - EXIF_ROW_BUDGET),
        ));
    }
    rows
}

/// What [`crate::media_transforms::strip_metadata_image`] would drop from
/// `path`, one row per kind actually present. Empty when the transform does
/// not apply to the source.
pub fn strippable_rows(path: &Path) -> Rows {
    let Some(format) = source_format_for(path).filter(|f| !f.is_native_decode_only()) else {
        return Vec::new();
    };
    let mut bytes = Vec::new();
    let read = File::open(path).and_then(|f| f.take(SCAN_BYTES + 1).read_to_end(&mut bytes));
    if read.is_err() || bytes.len() as u64 > SCAN_BYTES {
        return vec![(
            "Strip removes".into(),
            "Not inspected (file too large)".into(),
        )];
    }
    // The transform copies an upright JPEG's bitstream and keeps its color
    // segments; everything else is re-encoded from bare pixels.
    let re_encodes = format != SourceImageFormat::Jpeg || exif_orientation(path) != 1;
    let mut found: Vec<&'static str> = match format {
        SourceImageFormat::Jpeg => jpeg_segments(&bytes, re_encodes),
        SourceImageFormat::Png => png_chunks(&bytes),
        SourceImageFormat::WebP => webp_chunks(&bytes),
        _ => Vec::new(),
    };
    let exif = read_exif(path);
    if format == SourceImageFormat::Tiff
        && let Some(exif) = &exif
    {
        found.extend(exif.fields().filter_map(|field| tiff_kind(field.tag)));
    }
    found.sort_unstable();
    found.dedup();
    let gps = exif.is_some_and(|exif| exif.fields().any(|f| f.tag.context() == exif::Context::Gps));
    if gps {
        found.push("GPS location");
    }
    if found.is_empty() {
        return vec![("Strip removes".into(), "No metadata found".into())];
    }
    vec![("Strip removes".into(), found.join(", "))]
}

/// Kinds of the JPEG segments before the scan data that do not survive.
fn jpeg_segments(bytes: &[u8], re_encodes: bool) -> Vec<&'static str> {
    let mut found = Vec::new();
    let mut pos = 2;
    while pos + 4 <= bytes.len() && bytes[pos] == 0xFF {
        let marker = bytes[pos + 1];
        if marker == 0xFF {
            pos += 1;
            continue;
        }
        if marker == 0xDA || marker == 0xD9 {
            break;
        }
        if marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            pos += 2;
            continue;
        }
        let len = usize::from(u16::from_be_bytes([bytes[pos + 2], bytes[pos + 3]]));
        let Some(payload) = bytes.get(pos + 4..pos + 2 + len) else {
            break;
        };
        let kind = match marker {
            0xFE => Some("Comment"),
            0xE1 if payload.starts_with(b"Exif\0") => Some("EXIF"),
            0xE1 if payload.starts_with(b"http://ns.adobe.com/x") => Some("XMP"),
            0xE2 if payload.starts_with(b"ICC_PROFILE\0") => re_encodes.then_some("ICC profile"),
            0xED => Some("IPTC"),
            0xEE if payload.starts_with(b"Adobe") => None,
            0xE1..=0xEF => Some("Other app data"),
            _ => None,
        };
        found.extend(kind);
        pos += 2 + len;
    }
    found
}

/// The kind of a TIFF tag that a re-encode from bare pixels drops, or `None`
/// for tags that describe the pixel layout itself.
fn tiff_kind(tag: exif::Tag) -> Option<&'static str> {
    if tag.context() != exif::Context::Tiff {
        return Some("EXIF");
    }
    match tag.number() {
        // Document and page names, description, make, model, software, date,
        // artist, host computer and copyright.
        269..=272 | 285 | 305 | 306 | 315 | 316 | 33432 => Some("EXIF"),
        700 => Some("XMP"),
        33723 => Some("IPTC"),
        34675 => Some("ICC profile"),
        // The private range: Photoshop blocks, GeoTIFF coordinates, etc.
        32768.. => Some("Other tags"),
        _ => None,
    }
}

fn png_chunks(bytes: &[u8]) -> Vec<&'static str> {
    let mut found = Vec::new();
    let mut pos = 8;
    while let Some(header) = bytes.get(pos..pos + 8) {
        let len = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
        let data = bytes
            .get(pos + 8..pos.saturating_add(8).saturating_add(len))
            .unwrap_or_default();
        let kind = match &header[4..8] {
            b"eXIf" => Some("EXIF"),
            b"iTXt" if data.starts_with(b"XML:com.adobe.xmp") => Some("XMP"),
            b"tEXt" | b"zTXt" | b"iTXt" => Some("Text comments"),
            b"iCCP" => Some("ICC profile"),
            b"tIME" => Some("Modification time"),
            _ => None,
        };
        found.extend(kind);
        pos = pos.saturating_add(12).saturating_add(len);
    }
    found
}

fn webp_chunks(bytes: &[u8]) -> Vec<&'static str> {
    let mut found = Vec::new();
    let mut pos = 12;
    while let Some(header) = bytes.get(pos..pos + 8) {
        let len = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
        let kind = match &header[..4] {
            b"EXIF" => Some("EXIF"),
            b"XMP " => Some("XMP"),
            b"ICCP" => Some("ICC profile"),
            _ => None,
        };
        found.extend(kind);
        pos = pos.saturating_add(8).saturating_add(len + (len & 1));
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media_transforms::strip_metadata_image;

    /// A little-endian TIFF block with Make, `extra` ASCII tags and a GPS IFD.
    fn exif_block(extra: u16) -> Vec<u8> {
        let count = 2 + extra;
        let gps_at = 8 + 2 + u32::from(count) * 12 + 4;
        let mut tiff = b"II*\0\x08\0\0\0".to_vec();
        tiff.extend(count.to_le_bytes());
        let entry = |tiff: &mut Vec<u8>, tag: u16, kind: u16, n: u32, value: [u8; 4]| {
            tiff.extend(tag.to_le_bytes());
            tiff.extend(kind.to_le_bytes());
            tiff.extend(n.to_le_bytes());
            tiff.extend(value);
        };
        entry(&mut tiff, 0x010F, 2, 4, *b"Cam\0");
        for index in 0..extra {
            entry(&mut tiff, 0xC000 + index, 2, 2, *b"x\0\0\0");
        }
        entry(&mut tiff, 0x8825, 4, 1, gps_at.to_le_bytes());
        tiff.extend([0; 4]);
        tiff.extend(1u16.to_le_bytes());
        entry(&mut tiff, 0x0001, 2, 2, *b"N\0\0\0");
        tiff.extend([0; 4]);
        tiff
    }

    fn jpeg_with_metadata(path: &Path, extra: u16) {
        let mut bytes = Vec::new();
        image::RgbImage::new(4, 4)
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Jpeg,
            )
            .unwrap();
        let segment = |marker: u8, payload: &[u8]| {
            let mut out = vec![0xFF, marker];
            out.extend((payload.len() as u16 + 2).to_be_bytes());
            out.extend(payload);
            out
        };
        let mut exif = b"Exif\0\0".to_vec();
        exif.extend(exif_block(extra));
        let mut with = bytes[..2].to_vec();
        with.extend(segment(0xE1, &exif));
        with.extend(segment(0xE1, b"http://ns.adobe.com/xap/1.0/\0<x/>"));
        with.extend(segment(0xFE, b"hello"));
        with.extend(&bytes[2..]);
        std::fs::write(path, with).unwrap();
    }

    #[test]
    fn strip_rows_name_what_the_transform_removes() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("a.jpg");
        jpeg_with_metadata(&source, 0);
        assert_eq!(
            strippable_rows(&source)[0].1,
            "Comment, EXIF, XMP, GPS location"
        );
        let clean = dir.path().join("clean.jpg");
        strip_metadata_image(&source, &clean).unwrap();
        assert_eq!(strippable_rows(&clean)[0].1, "No metadata found");
        assert!(exif_dump_rows(&clean).is_empty());
    }

    #[test]
    fn tiff_strip_rows_name_descriptive_and_private_tags() {
        let dir = tempfile::tempdir().unwrap();
        let plain = dir.path().join("plain.tiff");
        image::RgbaImage::new(2, 2).save(&plain).unwrap();
        assert_eq!(strippable_rows(&plain)[0].1, "No metadata found");

        // Rebuild the directory at the end of the file with extra tags.
        let mut bytes = std::fs::read(&plain).unwrap();
        assert_eq!(&bytes[..4], b"II*\0");
        let at = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
        let count = u16::from_le_bytes(bytes[at..at + 2].try_into().unwrap());
        let mut entries: Vec<[u8; 12]> = bytes[at + 2..at + 2 + usize::from(count) * 12]
            .chunks_exact(12)
            .map(|entry| entry.try_into().unwrap())
            .collect();
        for (tag, kind) in [(315u16, 2u16), (700, 1), (33723, 1), (33922, 1)] {
            let mut entry = [0u8; 12];
            entry[..2].copy_from_slice(&tag.to_le_bytes());
            entry[2..4].copy_from_slice(&kind.to_le_bytes());
            entry[4..8].copy_from_slice(&4u32.to_le_bytes());
            entry[8..].copy_from_slice(b"Ann\0");
            entries.push(entry);
        }
        entries.sort_by_key(|entry| u16::from_le_bytes([entry[0], entry[1]]));
        if bytes.len() % 2 == 1 {
            bytes.push(0);
        }
        let moved = bytes.len() as u32;
        bytes[4..8].copy_from_slice(&moved.to_le_bytes());
        bytes.extend((entries.len() as u16).to_le_bytes());
        bytes.extend(entries.concat());
        bytes.extend([0; 4]);
        let tagged = dir.path().join("tagged.tiff");
        std::fs::write(&tagged, bytes).unwrap();

        assert_eq!(strippable_rows(&tagged)[0].1, "EXIF, IPTC, Other tags, XMP");
        let clean = dir.path().join("clean.tiff");
        strip_metadata_image(&tagged, &clean).unwrap();
        assert_eq!(strippable_rows(&clean)[0].1, "No metadata found");
    }

    #[test]
    fn dump_lists_gps_and_truncates_with_the_hidden_count() {
        let dir = tempfile::tempdir().unwrap();
        let small = dir.path().join("small.jpg");
        jpeg_with_metadata(&small, 0);
        let rows = exif_dump_rows(&small);
        assert!(
            rows.iter()
                .any(|(k, v)| k == "EXIF Make" && v.contains("Cam"))
        );
        assert!(rows.iter().any(|(k, _)| k == "EXIF GPSLatitudeRef"));

        let big = dir.path().join("big.jpg");
        jpeg_with_metadata(&big, 50);
        let rows = exif_dump_rows(&big);
        assert_eq!(rows.len(), EXIF_ROW_BUDGET + 1);
        let (_, note) = rows.last().unwrap();
        assert!(note.contains("more fields not shown"), "{note}");
    }
}
