//! What a pixel save keeps of the file it replaces. The encoders write bare
//! pixels, so EXIF, XMP, IPTC, text and resolution are copied over from the
//! source, corrected for pixels that are upright now and may have a new size.

use crate::image_container::*;
use crate::image_keywords::webp_with;
use crate::image_location::Tiff;
use std::ops::Range;

const EXIF_IFD: u16 = 0x8769;
const GPS_IFD: u16 = 0x8825;
const INTEROP_IFD: u16 = 0xA005;
const IPTC: u16 = 0x83BB;
const PHOTOSHOP: u16 = 0x8649;
const XMP: u16 = 0x02BC;
/// First-directory TIFF tags that describe the picture rather than its
/// strips. Orientation is left out: the saved pixels are upright.
const DESCRIPTIVE: [u16; 24] = [
    0x010D, 0x010E, 0x010F, 0x0110, 0x011A, 0x011B, 0x0128, 0x0131, 0x0132, 0x013B, 0x013C, XMP,
    0x4746, 0x4749, IPTC, 0x8298, PHOTOSHOP, EXIF_IFD, GPS_IFD, 0x9C9B, 0x9C9C, 0x9C9D, 0x9C9E,
    0x9C9F,
];

/// `saved`, freshly encoded in the same format as `source`, with the source's
/// metadata put back. `dpi` is a resolution chosen in the session, which wins
/// over the recorded one. Parts that cannot be read safely stay out: a stale
/// orientation would turn the saved picture.
pub fn carry_metadata(source: &[u8], saved: Vec<u8>, dpi: Option<u32>) -> Vec<u8> {
    let Some(size) = dimensions(&saved) else {
        return saved;
    };
    let carried = if both(source, &saved, b"\xFF\xD8") {
        carry_jpeg(source, &saved, size, dpi)
    } else if both(source, &saved, b"\x89PNG") {
        carry_png(source, &saved, size, dpi)
    } else if both(source, &saved, b"RIFF") {
        carry_webp(source, &saved, size, dpi)
    } else if both(source, &saved, b"BM") {
        carry_bmp(source, &saved)
    } else if is_tiff(source) && is_tiff(&saved) {
        carry_tiff(source, &saved, size)
    } else {
        None
    };
    carried
        .filter(|bytes| orientation(bytes) == 1 && dimensions(bytes) == Some(size))
        .unwrap_or(saved)
}

fn both(source: &[u8], saved: &[u8], magic: &[u8]) -> bool {
    source.starts_with(magic) && saved.starts_with(magic)
}

fn is_tiff(bytes: &[u8]) -> bool {
    bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*")
}

fn dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()
}

fn orientation(bytes: &[u8]) -> u32 {
    exif::Reader::new()
        .read_from_container(&mut std::io::Cursor::new(bytes))
        .ok()
        .and_then(|exif| {
            exif.get_field(exif::Tag::Orientation, exif::In::PRIMARY)?
                .value
                .get_uint(0)
        })
        .unwrap_or(1)
}

/// Correct an EXIF block in place: upright, the new size, no thumbnail of the
/// old pixels, and `dpi` when the session chose one.
fn settle_exif(bytes: &mut [u8], size: (u32, u32), dpi: Option<u32>) -> Result<(), String> {
    let mut tiff = Tiff::new(bytes)?;
    let first = tiff.u32(4)? as usize;
    for entry in tiff.entries(first)? {
        match tiff.u16(entry)? {
            0x0100 => tiff.put_number(entry, size.0)?,
            0x0101 => tiff.put_number(entry, size.1)?,
            0x0112 => tiff.put_number(entry, 1)?,
            0x011A | 0x011B => {
                let at = tiff.value(entry)?;
                if let Some(dpi) = dpi
                    && at.len() == 8
                {
                    tiff.put_u32(at.start, dpi)?;
                    tiff.put_u32(at.start + 4, 1)?;
                }
            }
            0x0128 if dpi.is_some() => tiff.put_number(entry, 2)?,
            EXIF_IFD => {
                let nested = tiff.u32(entry + 8)? as usize;
                for entry in tiff.entries(nested)? {
                    match tiff.u16(entry)? {
                        0xA002 => tiff.put_number(entry, size.0)?,
                        0xA003 => tiff.put_number(entry, size.1)?,
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    let link = first + 2 + usize::from(tiff.u16(first)?) * 12;
    let thumbnail = tiff.u32(link)? as usize;
    if thumbnail != 0 {
        tiff.put_u32(link, 0)?;
        // Unlinked is not enough: it may show what a crop removed.
        if let Ok(pixels) = thumbnail_pixels(&tiff, thumbnail) {
            tiff.bytes[pixels].fill(0);
        }
    }
    Ok(())
}

fn thumbnail_pixels(tiff: &Tiff, directory: usize) -> Result<Range<usize>, String> {
    let (mut start, mut len) = (0, 0);
    for entry in tiff.entries(directory)? {
        match tiff.u16(entry)? {
            0x0201 => start = tiff.u32(entry + 8)? as usize,
            0x0202 => len = tiff.u32(entry + 8)? as usize,
            _ => {}
        }
    }
    let range = start..start.saturating_add(len);
    match tiff.bytes.get(range.clone()) {
        Some(pixels) if pixels.starts_with(&[0xFF, 0xD8]) => Ok(range),
        _ => Err(PARSE_ERROR.into()),
    }
}

/// Reset `tiff:Orientation` in an XMP packet, as an attribute or an element.
fn settle_xmp(packet: &mut [u8]) {
    const NAME: &[u8] = b"tiff:Orientation";
    let found: Vec<usize> = memchr::memmem::find_iter(packet, NAME)
        .map(|at| at + NAME.len())
        .collect();
    for mut at in found {
        while matches!(
            packet.get(at),
            Some(b' ' | b'\t' | b'\r' | b'\n' | b'=' | b'"' | b'\'' | b'>')
        ) {
            at += 1;
        }
        if let Some(digit @ b'2'..=b'8') = packet.get_mut(at) {
            *digit = b'1';
        }
    }
}

/// A Photoshop block without its thumbnails of the old pixels, nor its own
/// resolution when the session chose another.
fn settle_photoshop(block: &[u8], dpi: Option<u32>) -> Option<Vec<u8>> {
    let kept: Vec<u8> = photoshop_resources(block)
        .ok()?
        .into_iter()
        .filter(|r| !matches!(r.id, 0x0409 | 0x040C) && !(r.id == 0x03ED && dpi.is_some()))
        .flat_map(|r| block[r.whole].iter().copied())
        .collect();
    (!kept.is_empty()).then_some(kept)
}

/// The marker segments before the first scan, as far as they can be read.
fn jpeg_header(bytes: &[u8]) -> Vec<(u8, &[u8])> {
    let mut found = Vec::new();
    let mut at = 2;
    while let Some(&[0xFF, marker, high, low]) = bytes.get(at..at + 4) {
        if marker == 0xFF {
            at += 1;
            continue;
        }
        let end = at + 2 + usize::from(u16::from_be_bytes([high, low]));
        let Some(payload) = bytes.get(at + 4..end) else {
            break;
        };
        if marker == 0xDA {
            break;
        }
        found.push((marker, payload));
        at = end;
    }
    found
}

fn carry_jpeg(source: &[u8], saved: &[u8], size: (u32, u32), dpi: Option<u32>) -> Option<Vec<u8>> {
    let mut carried = Vec::new();
    let mut photoshop = Vec::new();
    let mut density = None;
    for (marker, payload) in jpeg_header(source) {
        match marker {
            0xE0 if payload.starts_with(b"JFIF\0") => density = payload.get(7..12),
            0xE1 if payload.starts_with(EXIF_HEADER) => {
                let mut payload = payload.to_vec();
                if settle_exif(&mut payload[EXIF_HEADER.len()..], size, dpi).is_ok() {
                    carried.extend(jpeg_segment(0xE1, &payload)?);
                }
            }
            0xE1 if payload.starts_with(XMP_HEADER) => {
                let mut payload = payload.to_vec();
                settle_xmp(&mut payload[XMP_HEADER.len()..]);
                carried.extend(jpeg_segment(0xE1, &payload)?);
            }
            0xE1 if payload.starts_with(XMP_EXTENSION_HEADER) => {
                carried.extend(jpeg_segment(0xE1, payload)?);
            }
            0xED if payload.starts_with(PHOTOSHOP_HEADER) => {
                photoshop.extend(&payload[PHOTOSHOP_HEADER.len()..]);
            }
            0xFE => carried.extend(jpeg_segment(0xFE, payload)?),
            _ => {}
        }
    }
    // A long block runs on over several segments.
    for part in settle_photoshop(&photoshop, dpi)
        .unwrap_or_default()
        .chunks(65_000)
    {
        carried.extend(jpeg_segment(0xED, &[PHOTOSHOP_HEADER, part].concat())?);
    }
    let mut out = match density {
        Some(_) => saved.to_vec(),
        None => crate::presentation::dpi_from_bytes(source)
            .and_then(|dpi| crate::image_edit::jpeg_set_dpi(saved, dpi.round() as u32))
            .unwrap_or_else(|| saved.to_vec()),
    };
    // The encoder's own JFIF segment stays first.
    let mut at = 2;
    if out.get(2..4) == Some(&[0xFF, 0xE0]) && out.get(6..11) == Some(b"JFIF\0") {
        at = 4 + usize::from(u16::from_be_bytes([out[4], out[5]]));
        if let Some(density) = density {
            out.get_mut(13..18)?.copy_from_slice(density);
        }
    }
    out.splice(at..at, carried);
    Some(out)
}

fn carry_png(source: &[u8], saved: &[u8], size: (u32, u32), dpi: Option<u32>) -> Option<Vec<u8>> {
    let mut carried = Vec::new();
    for chunk in png_chunks(source).ok()?.0 {
        let mut data = source[chunk.data].to_vec();
        match &chunk.kind {
            b"eXIf" if settle_exif(&mut data, size, dpi).is_err() => continue,
            b"iTXt" => settle_xmp(&mut data),
            b"eXIf" | b"pHYs" | b"tEXt" | b"zTXt" => {}
            _ => continue,
        }
        carried.extend(png_chunk(&chunk.kind, &data));
    }
    let header = png_chunks(saved).ok()?.0.first()?.whole.end;
    let mut out = saved.to_vec();
    out.splice(header..header, carried);
    Some(out)
}

fn carry_webp(source: &[u8], saved: &[u8], size: (u32, u32), dpi: Option<u32>) -> Option<Vec<u8>> {
    let mut carried = Vec::new();
    for (kind, range) in webp_chunks(source).ok()? {
        let mut data = source[range].to_vec();
        match &kind {
            b"EXIF" => {
                let prefix = if data.starts_with(EXIF_HEADER) {
                    EXIF_HEADER.len()
                } else {
                    0
                };
                if settle_exif(&mut data[prefix..], size, dpi).is_err() {
                    continue;
                }
            }
            b"XMP " => settle_xmp(&mut data),
            _ => continue,
        }
        carried.push((kind, data));
    }
    if carried.is_empty() {
        return None;
    }
    webp_with(saved, &carried).ok()
}

/// BMP records only a resolution, as pixels per metre on each axis.
fn carry_bmp(source: &[u8], saved: &[u8]) -> Option<Vec<u8>> {
    let info = |bytes: &[u8]| Some(u32::from_le_bytes(bytes.get(14..18)?.try_into().ok()?));
    if info(source)? < 40 || info(saved)? < 40 {
        return None;
    }
    let mut out = saved.to_vec();
    out.get_mut(38..46)?.copy_from_slice(source.get(38..46)?);
    Some(out)
}

fn carry_tiff(source: &[u8], saved: &[u8], size: (u32, u32)) -> Option<Vec<u8>> {
    let mut source = source.to_vec();
    // Only the EXIF size matters here: orientation and strips are not copied.
    settle_exif(&mut source, size, None).ok()?;
    let from = Tiff::new(&mut source).ok()?;
    let mut out = saved.to_vec();
    let little = out.starts_with(b"II");
    let first = from.u32(4).ok()? as usize;
    let carried = copy_entries(
        &from,
        first,
        &|tag| DESCRIPTIVE.contains(&tag),
        &mut out,
        little,
    )
    .ok()?;

    let saved = Tiff::new(&mut out).ok()?;
    let own = saved.u32(4).ok()? as usize;
    let mut entries: Vec<(u16, [u8; 12])> = Vec::new();
    for entry in saved.entries(own).ok()? {
        let tag = saved.u16(entry).ok()?;
        if carried.iter().all(|(other, _)| *other != tag) {
            entries.push((tag, saved.bytes[entry..entry + 12].try_into().ok()?));
        }
    }
    entries.extend(carried);
    let at = append_directory(&mut out, entries, little).ok()?;
    Tiff::new(&mut out).ok()?.put_u32(4, at).ok()?;
    Some(out)
}

/// Copy one directory's `wanted` entries into `out`, byte order and offsets
/// adjusted, following the EXIF, GPS and interoperability directories.
fn copy_entries(
    from: &Tiff,
    directory: usize,
    wanted: &dyn Fn(u16) -> bool,
    out: &mut Vec<u8>,
    little: bool,
) -> Result<Vec<(u16, [u8; 12])>, String> {
    let mut copied = Vec::new();
    for entry in from.entries(directory)? {
        let tag = from.u16(entry)?;
        if !wanted(tag) {
            continue;
        }
        let mut kind = from.u16(entry + 2)?;
        let mut count = from.u32(entry + 4)?;
        let value = if matches!(tag, EXIF_IFD | GPS_IFD | INTEROP_IFD) {
            let nested = from.u32(entry + 8)? as usize;
            // Only interoperability nests further, so this always ends.
            let inner = copy_entries(
                from,
                nested,
                &|inner| inner == INTEROP_IFD && tag == EXIF_IFD || !is_directory(inner),
                out,
                little,
            )?;
            (kind, count) = (4, 1);
            word(append_directory(out, inner, little)?, little).to_vec()
        } else {
            let mut value = from.bytes[from.value(entry)?].to_vec();
            match tag {
                XMP => settle_xmp(&mut value),
                PHOTOSHOP => {
                    let Some(kept) = settle_photoshop(&value, None) else {
                        continue;
                    };
                    count = kept.len() as u32;
                    (kind, value) = (7, kept);
                }
                // IPTC is a byte stream however it is typed.
                IPTC => {}
                _ if from.little != little => {
                    let unit = match kind {
                        3 | 8 => 2,
                        4 | 5 | 9 | 10 | 11 | 13 => 4,
                        12 => 8,
                        _ => 1,
                    };
                    value.chunks_mut(unit).for_each(<[u8]>::reverse);
                }
                _ => {}
            }
            value
        };
        let mut raw = [0; 12];
        raw[..2].copy_from_slice(&half(tag, little));
        raw[2..4].copy_from_slice(&half(kind, little));
        raw[4..8].copy_from_slice(&word(count, little));
        if value.len() <= 4 {
            raw[8..8 + value.len()].copy_from_slice(&value);
        } else {
            raw[8..].copy_from_slice(&word(append(out, &value)?, little));
        }
        copied.push((tag, raw));
    }
    Ok(copied)
}

fn is_directory(tag: u16) -> bool {
    matches!(tag, EXIF_IFD | GPS_IFD | INTEROP_IFD)
}

/// Append at an even offset, as TIFF wants.
fn append(out: &mut Vec<u8>, value: &[u8]) -> Result<u32, String> {
    out.resize(out.len().next_multiple_of(2), 0);
    let at = u32::try_from(out.len()).map_err(|_| PARSE_ERROR)?;
    out.extend(value);
    Ok(at)
}

fn append_directory(
    out: &mut Vec<u8>,
    mut entries: Vec<(u16, [u8; 12])>,
    little: bool,
) -> Result<u32, String> {
    entries.sort_by_key(|(tag, _)| *tag);
    let mut table = half(entries.len() as u16, little).to_vec();
    table.extend(entries.iter().flat_map(|(_, raw)| raw));
    table.extend([0; 4]);
    append(out, &table)
}

fn half(value: u16, little: bool) -> [u8; 2] {
    if little {
        value.to_le_bytes()
    } else {
        value.to_be_bytes()
    }
}

fn word(value: u32, little: bool) -> [u8; 4] {
    if little {
        value.to_le_bytes()
    } else {
        value.to_be_bytes()
    }
}

#[cfg(test)]
mod tests;
