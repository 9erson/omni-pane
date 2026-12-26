//! GPS-only metadata removal and position reading. Location data is
//! overwritten where it lies, so no pixel is re-encoded, camera fields are
//! untouched and every offset in the file stays valid. PNG is the one
//! exception: compressed text chunks are rebuilt, which PNG allows.

use crate::image_container::*;
use crate::xmp;
use flate2::{Compression, read::ZlibDecoder, write::ZlibEncoder};
use std::io::{Read, Write};
use std::ops::Range;

const UNSUPPORTED: &str = "Remove Location Info supports JPEG, PNG, TIFF, WebP and HEIC · this format can't be rewritten without re-encoding";
const LEFTOVER: &str = "Location data remains in a part of the file that can't be rewritten safely · nothing was changed";
/// Bound on inflated PNG text.
const TEXT_LIMIT: u64 = 32 * 1024 * 1024;
/// IPTC record 2 location datasets.
const IPTC_LOCATION: [u8; 7] = [26, 27, 90, 92, 95, 100, 101];
/// GeoTIFF tags: model scale, tiepoint, transformation and geo keys.
const GEOTIFF: [u16; 6] = [33550, 33922, 34264, 34735, 34736, 34737];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Position {
    pub latitude: f64,
    pub longitude: f64,
    /// Metres; negative below sea level.
    pub altitude: Option<f64>,
}

impl Position {
    /// The URL of an explicit Show Location in Maps click.
    pub fn maps_url(&self) -> String {
        format!(
            "https://maps.apple.com/?ll={:.6},{:.6}&q=Photo%20Location",
            self.latitude, self.longitude
        )
    }
}

/// The EXIF GPS position, when both coordinates are present and in range.
pub fn position(bytes: &[u8]) -> Option<Position> {
    let exif = exif::Reader::new()
        .read_from_container(&mut std::io::Cursor::new(bytes))
        .ok()?;
    let field = |tag| exif.get_field(tag, exif::In::PRIMARY);
    let degrees = |tag, reference, negative: &str| -> Option<f64> {
        let exif::Value::Rational(parts) = &field(tag)?.value else {
            return None;
        };
        let value = parts
            .iter()
            .zip([1.0, 60.0, 3600.0])
            .map(|(r, scale)| r.to_f64() / scale)
            .sum::<f64>();
        let sign =
            field(reference).is_some_and(|f| f.display_value().to_string().starts_with(negative));
        value
            .is_finite()
            .then_some(if sign { -value } else { value })
    };
    let latitude = degrees(exif::Tag::GPSLatitude, exif::Tag::GPSLatitudeRef, "S")?;
    let longitude = degrees(exif::Tag::GPSLongitude, exif::Tag::GPSLongitudeRef, "W")?;
    if latitude.abs() > 90.0 || longitude.abs() > 180.0 {
        return None;
    }
    let altitude = field(exif::Tag::GPSAltitude).and_then(|f| {
        let exif::Value::Rational(parts) = &f.value else {
            return None;
        };
        let below = field(exif::Tag::GPSAltitudeRef)
            .and_then(|f| f.value.get_uint(0))
            .is_some_and(|v| v == 1);
        let value = parts.first()?.to_f64();
        value
            .is_finite()
            .then_some(if below { -value } else { value })
    });
    Some(Position {
        latitude,
        longitude,
        altitude,
    })
}

/// `bytes` with every location field removed: the EXIF/TIFF GPS IFD, XMP
/// GPS and place properties, IPTC location datasets, GeoTIFF tags and the
/// same inside embedded thumbnails and extra MPF frames. Returns the input
/// unchanged when there is nothing to remove, and refuses rather than
/// publish a file it could not fully clean.
pub fn remove_location(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = bytes.to_vec();
    if bytes.starts_with(&[0xFF, 0xD8]) {
        scrub_jpeg_file(&mut out)?;
    } else if bytes.starts_with(b"\x89PNG") {
        out = scrub_png(&out)?;
    } else if bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*") {
        scrub_tiff(&mut out, 0)?;
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        scrub_webp(&mut out)?;
    } else if is_heif(bytes) {
        scrub_heif(&mut out)?;
    } else {
        return Err(UNSUPPORTED.into());
    }
    // Independent re-read: fail closed on anything the walk did not reach.
    let exif_left = exif::Reader::new()
        .read_from_container(&mut std::io::Cursor::new(&out))
        .ok()
        .is_some_and(|exif| exif.fields().any(|f| f.tag.context() == exif::Context::Gps));
    let text_left = [&b"exif:GPSL"[..], b"exif:GPSA"]
        .iter()
        .any(|needle| memchr::memmem::find(&out, needle).is_some());
    if exif_left || text_left {
        return Err(LEFTOVER.into());
    }
    Ok(out)
}

fn is_heif(bytes: &[u8]) -> bool {
    bytes.get(4..8) == Some(b"ftyp")
        && bytes.get(8..12).is_some_and(|brand| {
            [
                &b"heic"[..],
                b"heix",
                b"mif1",
                b"msf1",
                b"heim",
                b"heis",
                b"avif",
            ]
            .contains(&brand)
        })
}

/// HEIF keeps EXIF and XMP as items addressed by offset; both are found by
/// their own headers and blanked without moving anything.
fn scrub_heif(bytes: &mut [u8]) -> Result<(), String> {
    if memchr::memmem::find(bytes, b"deflate\0").is_some() {
        return Err(LEFTOVER.into());
    }
    let exif: Vec<usize> = memchr::memmem::find_iter(bytes, EXIF_HEADER).collect();
    for at in exif {
        let tiff = at + EXIF_HEADER.len();
        if matches!(bytes.get(tiff..tiff + 4), Some(b"II*\0" | b"MM\0*")) {
            scrub_tiff(&mut bytes[tiff..], 0)?;
        }
    }
    let packets: Vec<usize> = memchr::memmem::find_iter(bytes, b"<x:xmpmeta").collect();
    for start in packets {
        let close = b"</x:xmpmeta>";
        let end = memchr::memmem::find(&bytes[start..], close).ok_or(LEFTOVER)? + close.len();
        xmp::blank_location(&mut bytes[start..start + end])?;
    }
    Ok(())
}

/// The primary image, then every further image appended after it (MPF
/// frames, depth maps, gain maps).
fn scrub_jpeg_file(bytes: &mut [u8]) -> Result<(), String> {
    let mut start = 0;
    loop {
        let end = scrub_jpeg_image(&mut bytes[start..], 0)? + start;
        let Some(next) = memchr::memmem::find(&bytes[end..], &[0xFF, 0xD8, 0xFF]) else {
            // A motion photo's video carries its own location atoms.
            if memchr::memmem::find(&bytes[end..], b"ftyp").is_some() {
                return Err(
                    "This photo embeds a video that may record location · nothing was changed"
                        .into(),
                );
            }
            return Ok(());
        };
        start = end + next;
    }
}

/// Scrub one JPEG stream in place, returning the offset past its EOI.
fn scrub_jpeg_image(bytes: &mut [u8], depth: u8) -> Result<usize, String> {
    let (segments, end) = jpeg_image(bytes, 0)?;
    let mut photoshop: Vec<Range<usize>> = Vec::new();
    let mut extension: Vec<Range<usize>> = Vec::new();
    for segment in segments {
        let range = segment.payload;
        let payload = &bytes[range.clone()];
        match segment.marker {
            0xE1 if payload.starts_with(EXIF_HEADER) => {
                scrub_tiff(
                    &mut bytes[range.start + EXIF_HEADER.len()..range.end],
                    depth,
                )?;
            }
            0xE1 if payload.starts_with(XMP_HEADER) => {
                xmp::blank_location(&mut bytes[range.start + XMP_HEADER.len()..range.end])?;
            }
            0xE1 if payload.starts_with(XMP_EXTENSION_HEADER) => {
                let from = range.start + XMP_EXTENSION_HEADER.len() + XMP_EXTENSION_PREFIX;
                if from <= range.end {
                    extension.push(from..range.end);
                }
            }
            0xED if payload.starts_with(PHOTOSHOP_HEADER) => {
                photoshop.push(range.start + PHOTOSHOP_HEADER.len()..range.end);
            }
            _ => {}
        }
    }
    across(bytes, &extension, xmp::blank_location)?;
    across(bytes, &photoshop, |block| scrub_photoshop(block, depth))?;
    Ok(end)
}

/// Edit a block split over several segments as one, then write it back.
fn across(
    bytes: &mut [u8],
    parts: &[Range<usize>],
    edit: impl FnOnce(&mut [u8]) -> Result<(), String>,
) -> Result<(), String> {
    if parts.is_empty() {
        return Ok(());
    }
    let mut joined: Vec<u8> = parts
        .iter()
        .flat_map(|r| bytes[r.clone()].iter().copied())
        .collect();
    edit(&mut joined)?;
    let mut at = 0;
    for part in parts {
        bytes[part.clone()].copy_from_slice(&joined[at..at + part.len()]);
        at += part.len();
    }
    Ok(())
}

fn scrub_photoshop(block: &mut [u8], depth: u8) -> Result<(), String> {
    for resource in photoshop_resources(block)? {
        let data = &mut block[resource.data];
        match resource.id {
            0x0404 => scrub_iim(data)?,
            0x0422 | 0x0423 => scrub_tiff(data, depth)?,
            0x0424 => xmp::blank_location(data)?,
            // Thumbnail resources: a 28-byte header, then a JPEG stream.
            0x0409 | 0x040C if data.len() > 28 && depth < 3 => {
                scrub_jpeg_image(&mut data[28..], depth + 1)?;
            }
            _ => {}
        }
    }
    Ok(())
}

/// Drop location datasets and pad the freed tail with zeros.
fn scrub_iim(stream: &mut [u8]) -> Result<(), String> {
    let mut datasets = iim_datasets(stream)?;
    let before = datasets.len();
    datasets.retain(|d| !(d.record == 2 && IPTC_LOCATION.contains(&d.number)));
    if datasets.len() != before {
        let kept = iim_bytes(&datasets);
        stream.fill(0);
        stream[..kept.len()].copy_from_slice(&kept);
    }
    Ok(())
}

pub(crate) struct Tiff<'a> {
    pub(crate) bytes: &'a mut [u8],
    pub(crate) little: bool,
}

impl<'a> Tiff<'a> {
    pub(crate) fn new(bytes: &'a mut [u8]) -> Result<Self, String> {
        let little = match bytes.get(..4) {
            Some(b"II*\0") => true,
            Some(b"MM\0*") => false,
            _ => return Err(PARSE_ERROR.into()),
        };
        Ok(Self { bytes, little })
    }

    /// The offset of each entry in the directory at `ifd`, which lies whole
    /// within the bytes, next-directory link included.
    pub(crate) fn entries(&self, ifd: usize) -> Result<Vec<usize>, String> {
        let count = usize::from(self.u16(ifd)?);
        let end = ifd + 2 + count * 12;
        self.u32(end)?;
        Ok((ifd + 2..end).step_by(12).collect())
    }

    pub(crate) fn put_u32(&mut self, at: usize, value: u32) -> Result<(), String> {
        let raw = if self.little {
            value.to_le_bytes()
        } else {
            value.to_be_bytes()
        };
        self.bytes
            .get_mut(at..at + 4)
            .ok_or(PARSE_ERROR)?
            .copy_from_slice(&raw);
        Ok(())
    }

    /// Make `entry` one SHORT, or one LONG when the value needs it.
    pub(crate) fn put_number(&mut self, entry: usize, value: u32) -> Result<(), String> {
        // The type and the value share their words with the tag and padding.
        let (tag, short) = (u32::from(self.u16(entry)?), value <= 0xFFFF);
        let kind = if short { 3 } else { 4 };
        let (head, value) = match (self.little, short) {
            (true, _) => (tag | kind << 16, value),
            (false, true) => (tag << 16 | kind, value << 16),
            (false, false) => (tag << 16 | kind, value),
        };
        self.put_u32(entry, head)?;
        self.put_u32(entry + 4, 1)?;
        self.put_u32(entry + 8, value)
    }

    pub(crate) fn u16(&self, at: usize) -> Result<u16, String> {
        let b = self.bytes.get(at..at + 2).ok_or(PARSE_ERROR)?;
        let b = [b[0], b[1]];
        Ok(if self.little {
            u16::from_le_bytes(b)
        } else {
            u16::from_be_bytes(b)
        })
    }

    pub(crate) fn u32(&self, at: usize) -> Result<u32, String> {
        let b = self.bytes.get(at..at + 4).ok_or(PARSE_ERROR)?;
        let b = [b[0], b[1], b[2], b[3]];
        Ok(if self.little {
            u32::from_le_bytes(b)
        } else {
            u32::from_be_bytes(b)
        })
    }

    /// The bytes of one entry's value, inline or out of line.
    pub(crate) fn value(&self, entry: usize) -> Result<Range<usize>, String> {
        let size = match self.u16(entry + 2)? {
            3 | 8 => 2,
            4 | 9 | 11 | 13 => 4,
            5 | 10 | 12 => 8,
            _ => 1,
        };
        let len = (self.u32(entry + 4)? as usize)
            .checked_mul(size)
            .ok_or(PARSE_ERROR)?;
        let start = if len <= 4 {
            entry + 8
        } else {
            self.u32(entry + 8)? as usize
        };
        match start.checked_add(len) {
            Some(end) if end <= self.bytes.len() => Ok(start..end),
            _ => Err(PARSE_ERROR.into()),
        }
    }

    /// The unsigned SHORT/LONG values of one entry.
    fn numbers(&self, entry: usize) -> Result<Vec<usize>, String> {
        let range = self.value(entry)?;
        let short = self.u16(entry + 2)? == 3;
        range
            .step_by(if short { 2 } else { 4 })
            .take(4096)
            .map(|at| {
                Ok(if short {
                    usize::from(self.u16(at)?)
                } else {
                    self.u32(at)? as usize
                })
            })
            .collect()
    }
}

/// Scrub a TIFF structure (a whole TIFF file or an EXIF block) in place:
/// unlink the GPS IFD and GeoTIFF tags and zero what they pointed at.
fn scrub_tiff(bytes: &mut [u8], depth: u8) -> Result<(), String> {
    let tiff = Tiff::new(bytes)?;
    let mut queue = vec![tiff.u32(4)? as usize];
    let mut seen = std::collections::HashSet::new();
    let mut doomed: Vec<Range<usize>> = Vec::new();
    let mut kept: Vec<Range<usize>> = Vec::new();
    while let Some(ifd) = queue.pop() {
        if ifd == 0 || !seen.insert(ifd) {
            continue;
        }
        if seen.len() > 4096 {
            return Err(PARSE_ERROR.into());
        }
        let count = usize::from(tiff.u16(ifd)?);
        let table = ifd..ifd + 2 + count * 12 + 4;
        let next = tiff.u32(table.end - 4)?;
        queue.push(next as usize);
        kept.push(table.clone());
        let mut remove = Vec::new();
        let (mut compression, mut strips, mut lengths) = (1, Vec::new(), Vec::new());
        let (mut thumb, mut thumb_len) = (None, None);
        for index in 0..count {
            let entry = ifd + 2 + index * 12;
            let tag = tiff.u16(entry)?;
            match tag {
                0x8825 => {
                    let gps = tiff.u32(entry + 8)? as usize;
                    let fields = usize::from(tiff.u16(gps)?);
                    let end = gps + 2 + fields * 12 + 4;
                    if end > tiff.bytes.len() {
                        return Err(PARSE_ERROR.into());
                    }
                    doomed.push(gps..end);
                    for field in 0..fields {
                        doomed.push(tiff.value(gps + 2 + field * 12)?);
                    }
                    remove.push(index);
                    continue;
                }
                tag if GEOTIFF.contains(&tag) => {
                    doomed.push(tiff.value(entry)?);
                    remove.push(index);
                    continue;
                }
                _ => {}
            }
            let value = tiff.value(entry)?;
            kept.push(value.clone());
            match tag {
                0x8769 | 0xA005 | 0x014A => queue.extend(tiff.numbers(entry)?),
                259 => compression = tiff.numbers(entry)?.first().copied().unwrap_or(1),
                273 => strips = tiff.numbers(entry)?,
                279 => lengths = tiff.numbers(entry)?,
                513 => thumb = tiff.numbers(entry)?.first().copied(),
                514 => thumb_len = tiff.numbers(entry)?.first().copied(),
                700 => xmp::blank_location(&mut tiff.bytes[value])?,
                33723 => scrub_iim(&mut tiff.bytes[value])?,
                34377 => scrub_photoshop(&mut tiff.bytes[value], depth)?,
                _ => {}
            }
        }
        // Embedded previews: the EXIF thumbnail and JPEG-compressed strips.
        let mut previews: Vec<(usize, usize)> = thumb.zip(thumb_len).into_iter().collect();
        for (&start, &len) in strips.iter().zip(&lengths) {
            kept.push(start..start.saturating_add(len));
            if matches!(compression, 6 | 7) {
                previews.push((start, len));
            }
        }
        for (start, len) in previews {
            let end = start.saturating_add(len);
            kept.push(start..end);
            let Some(slice) = tiff.bytes.get_mut(start..end) else {
                continue;
            };
            // Tiled JPEG strips are not standalone streams; only real ones.
            if slice.starts_with(&[0xFF, 0xD8]) && depth < 3 && jpeg_image(slice, 0).is_ok() {
                scrub_jpeg_image(slice, depth + 1)?;
            }
        }
        if !remove.is_empty() {
            let entries: Vec<u8> = (0..count)
                .filter(|i| !remove.contains(i))
                .flat_map(|i| tiff.bytes[ifd + 2 + i * 12..ifd + 14 + i * 12].to_vec())
                .collect();
            let left = (count - remove.len()) as u16;
            let (left, next) = if tiff.little {
                (left.to_le_bytes(), next.to_le_bytes())
            } else {
                (left.to_be_bytes(), next.to_be_bytes())
            };
            let block = &mut tiff.bytes[table];
            block.fill(0);
            block[..2].copy_from_slice(&left);
            block[2..2 + entries.len()].copy_from_slice(&entries);
            block[2 + entries.len()..6 + entries.len()].copy_from_slice(&next);
        }
    }
    let overlaps = |a: &Range<usize>| {
        kept.iter()
            .any(|b| !a.is_empty() && !b.is_empty() && a.start < b.end && b.start < a.end)
    };
    if doomed.iter().any(overlaps) {
        return Err(LEFTOVER.into());
    }
    for range in doomed {
        tiff.bytes[range].fill(0);
    }
    Ok(())
}

fn scrub_webp(bytes: &mut [u8]) -> Result<(), String> {
    for (kind, range) in webp_chunks(bytes)? {
        match &kind {
            b"EXIF" => {
                let skip = if bytes[range.clone()].starts_with(EXIF_HEADER) {
                    EXIF_HEADER.len()
                } else {
                    0
                };
                scrub_tiff(&mut bytes[range.start + skip..range.end], 0)?;
            }
            b"XMP " => xmp::blank_location(&mut bytes[range])?,
            _ => {}
        }
    }
    Ok(())
}

fn inflate(data: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    ZlibDecoder::new(data)
        .take(TEXT_LIMIT + 1)
        .read_to_end(&mut out)
        .map_err(|_| PARSE_ERROR)?;
    if out.len() as u64 > TEXT_LIMIT {
        return Err(PARSE_ERROR.into());
    }
    Ok(out)
}

fn deflate(data: &[u8]) -> Result<Vec<u8>, String> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(data).map_err(|e| e.to_string())?;
    encoder.finish().map_err(|e| e.to_string())
}

fn scrub_png(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let (chunks, end) = png_chunks(bytes)?;
    if [&b"Exif"[..], b"ftyp", b"GPS"]
        .iter()
        .any(|n| memchr::memmem::find(&bytes[end..], n).is_some())
    {
        return Err(LEFTOVER.into());
    }
    let mut out = bytes[..8].to_vec();
    for chunk in chunks {
        let data = &bytes[chunk.data.clone()];
        let replaced = match &chunk.kind {
            b"eXIf" => {
                let mut data = data.to_vec();
                scrub_tiff(&mut data, 0)?;
                Some(Some(data))
            }
            b"tEXt" | b"zTXt" | b"iTXt" => scrub_png_text(&chunk.kind, data)?,
            _ => None,
        };
        match replaced {
            Some(Some(new)) if new != data => out.extend(png_chunk(&chunk.kind, &new)),
            Some(None) => {}
            _ => out.extend(&bytes[chunk.whole]),
        }
    }
    out.extend(&bytes[end..]);
    Ok(out)
}

/// `None` leaves the chunk, `Some(None)` drops it, `Some(Some(_))` is its
/// cleaned data.
fn scrub_png_text(kind: &[u8; 4], data: &[u8]) -> Result<Option<Option<Vec<u8>>>, String> {
    let split = data.iter().position(|&b| b == 0).ok_or(PARSE_ERROR)?;
    let keyword = String::from_utf8_lossy(&data[..split]).to_ascii_lowercase();
    // ImageMagick mirrors EXIF GPS fields as `exif:GPS*` text properties.
    if keyword.contains("gps") {
        return Ok(Some(None));
    }
    let raw_profile = keyword.strip_prefix("raw profile type ");
    if raw_profile.is_none() && keyword != "xml:com.adobe.xmp" {
        return Ok(None);
    }
    let (body, compressed) = match kind {
        b"tEXt" => (split + 1, false),
        b"zTXt" => (split + 2, true),
        _ => {
            let flag = *data.get(split + 1).ok_or(PARSE_ERROR)?;
            let mut at = split + 3;
            for _ in 0..2 {
                at += data
                    .get(at..)
                    .and_then(|rest| rest.iter().position(|&b| b == 0))
                    .ok_or(PARSE_ERROR)?
                    + 1;
            }
            (at, flag != 0)
        }
    };
    let stored = data.get(body..).ok_or(PARSE_ERROR)?;
    let mut text = if compressed {
        inflate(stored)?
    } else {
        stored.to_vec()
    };
    let before = text.clone();
    match raw_profile {
        Some(kind) => scrub_raw_profile(kind, &mut text)?,
        None => xmp::blank_location(&mut text)?,
    }
    if text == before {
        return Ok(None);
    }
    let mut out = data[..body].to_vec();
    out.extend(if compressed { deflate(&text)? } else { text });
    Ok(Some(Some(out)))
}

/// ImageMagick's hex-encoded profile text: name, length, hex lines. The hex
/// digits are rewritten in place so the layout stays.
fn scrub_raw_profile(kind: &str, text: &mut [u8]) -> Result<(), String> {
    let mut newlines = text
        .iter()
        .enumerate()
        .filter(|(_, b)| **b == b'\n')
        .map(|(i, _)| i);
    let start = newlines.nth(2).ok_or(PARSE_ERROR)? + 1;
    let digits: Vec<usize> = (start..text.len())
        .filter(|&i| text[i].is_ascii_hexdigit())
        .collect();
    if digits.len() % 2 != 0 {
        return Err(PARSE_ERROR.into());
    }
    let nibble = |b: u8| (b as char).to_digit(16).unwrap_or(0) as u8;
    let mut data: Vec<u8> = digits
        .chunks(2)
        .map(|p| nibble(text[p[0]]) << 4 | nibble(text[p[1]]))
        .collect();
    if data.starts_with(EXIF_HEADER) {
        scrub_tiff(&mut data[EXIF_HEADER.len()..], 0)?;
    } else if data.starts_with(XMP_HEADER) {
        xmp::blank_location(&mut data[XMP_HEADER.len()..])?;
    } else if data.starts_with(PHOTOSHOP_HEADER) {
        scrub_photoshop(&mut data[PHOTOSHOP_HEADER.len()..], 0)?;
    } else if data.starts_with(b"8BIM") {
        scrub_photoshop(&mut data, 0)?;
    } else if data.first() == Some(&0x1C) {
        scrub_iim(&mut data)?;
    } else if kind == "xmp" {
        xmp::blank_location(&mut data)?;
    }
    for (pair, byte) in digits.chunks(2).zip(data) {
        let hex = format!("{byte:02x}");
        text[pair[0]] = hex.as_bytes()[0];
        text[pair[1]] = hex.as_bytes()[1];
    }
    Ok(())
}
