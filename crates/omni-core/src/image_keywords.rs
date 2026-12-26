//! Image keywords: XMP `dc:subject` kept in step with IPTC 2:25, rewritten
//! around the untouched image data in JPEG, PNG, TIFF and WebP.

use crate::image_container::*;
use crate::xmp;
use std::ops::Range;

const UNSUPPORTED: &str = "Keywords can be saved to JPEG, PNG, TIFF and WebP · this format can't be rewritten without re-encoding";
const SPLIT: &str = "This file splits its IPTC or XMP data in a way that can't be rewritten safely";
const TOO_LARGE: &str = "The keyword list doesn't fit in this file's XMP segment";
const IPTC_KEYWORD: u8 = 25;
/// IIM 1:90, "the following text is UTF-8".
const UTF8_CHARSET: &[u8] = b"\x1b%G";

/// Every keyword the file carries, XMP first, without duplicates.
pub fn read_keywords(bytes: &[u8]) -> Vec<String> {
    let (xmp, iim) = sources(bytes).unwrap_or_default();
    let mut found = xmp.map(|p| xmp::keywords(&p)).unwrap_or_default();
    for set in iim_datasets(&iim).unwrap_or_default() {
        if set.record == 2 && set.number == IPTC_KEYWORD {
            let text = String::from_utf8(set.value)
                .unwrap_or_else(|e| e.as_bytes().iter().map(|&b| b as char).collect());
            found.push(text);
        }
    }
    let mut seen = std::collections::HashSet::new();
    found.retain(|k| !k.is_empty() && seen.insert(k.clone()));
    found
}

/// The XMP packet and IPTC stream of a file.
pub(crate) fn sources(bytes: &[u8]) -> Option<(Option<Vec<u8>>, Vec<u8>)> {
    let mut packet = None;
    let mut iim = Vec::new();
    if bytes.starts_with(&[0xFF, 0xD8]) {
        let (segments, _) = jpeg_image(bytes, 0).ok()?;
        let mut photoshop = Vec::new();
        for segment in segments {
            let payload = &bytes[segment.payload];
            if segment.marker == 0xE1 && payload.starts_with(XMP_HEADER) {
                packet.get_or_insert_with(|| payload[XMP_HEADER.len()..].to_vec());
            } else if segment.marker == 0xED && payload.starts_with(PHOTOSHOP_HEADER) {
                photoshop.extend_from_slice(&payload[PHOTOSHOP_HEADER.len()..]);
            }
        }
        iim = photoshop_iim(&photoshop);
    } else if bytes.starts_with(b"\x89PNG") {
        let (chunks, _) = png_chunks(bytes).ok()?;
        packet = chunks
            .iter()
            .find_map(|c| png_xmp(&c.kind, &bytes[c.data.clone()]));
    } else if bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*") {
        let directory = Directory::read(bytes).ok()?;
        packet = directory.value(bytes, 700).map(<[u8]>::to_vec);
        iim = directory
            .value(bytes, 33723)
            .map(<[u8]>::to_vec)
            .unwrap_or_default();
    } else if bytes.starts_with(b"RIFF") {
        packet = webp_chunks(bytes)
            .ok()?
            .into_iter()
            .find(|(kind, _)| kind == b"XMP ")
            .map(|(_, range)| bytes[range].to_vec());
    } else if let Some(start) = memchr::memmem::find(bytes, b"<x:xmpmeta") {
        // HEIF and friends: read only.
        let close = b"</x:xmpmeta>";
        packet = memchr::memmem::find(&bytes[start..], close)
            .map(|end| bytes[start..start + end + close.len()].to_vec());
    }
    Some((packet, iim))
}

fn photoshop_iim(block: &[u8]) -> Vec<u8> {
    photoshop_resources(block)
        .unwrap_or_default()
        .into_iter()
        .find(|r| r.id == 0x0404)
        .map(|r| block[r.data].to_vec())
        .unwrap_or_default()
}

/// The XMP text of an uncompressed `iTXt` chunk.
fn png_xmp(kind: &[u8; 4], data: &[u8]) -> Option<Vec<u8>> {
    if kind != b"iTXt" {
        return None;
    }
    let rest = data.strip_prefix(b"XML:com.adobe.xmp\0\0\0")?;
    let mut parts = rest.splitn(3, |&b| b == 0);
    let (_, _) = (parts.next()?, parts.next()?);
    parts.next().map(<[u8]>::to_vec)
}

/// `bytes` carrying exactly `keywords`. Image data is copied as is, and the
/// result is re-read before it is handed back.
pub fn write_keywords(bytes: &[u8], keywords: &[String]) -> Result<Vec<u8>, String> {
    let out = if bytes.starts_with(&[0xFF, 0xD8]) {
        write_jpeg(bytes, keywords)?
    } else if bytes.starts_with(b"\x89PNG") {
        write_png(bytes, keywords)?
    } else if bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*") {
        write_tiff(bytes, keywords)?
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        write_webp(bytes, keywords)?
    } else {
        return Err(UNSUPPORTED.into());
    };
    let mut written = read_keywords(&out);
    let mut wanted = keywords.to_vec();
    written.sort();
    wanted.sort();
    if written != wanted {
        return Err("Could not verify the written keywords · nothing was changed".into());
    }
    Ok(out)
}

fn packet_with(existing: Option<&[u8]>, keywords: &[String]) -> Result<Vec<u8>, String> {
    xmp::set_keywords(existing.unwrap_or(xmp::EMPTY_PACKET.as_bytes()), keywords)
}

/// The IIM stream with its keyword datasets replaced.
fn iim_with(stream: &[u8], keywords: &[String]) -> Result<Vec<u8>, String> {
    let mut sets = iim_datasets(stream)?;
    sets.retain(|d| !(d.record == 2 && d.number == IPTC_KEYWORD));
    let declared = sets.iter().any(|d| d.record == 1 && d.number == 90);
    if !declared && keywords.iter().any(|k| !k.is_ascii()) {
        // Declaring UTF-8 must not reinterpret older Latin-1 text.
        if sets.iter().any(|d| std::str::from_utf8(&d.value).is_err()) {
            return Err("This file's IPTC text uses a legacy encoding · use ASCII keywords".into());
        }
        sets.insert(
            0,
            Dataset {
                record: 1,
                number: 90,
                value: UTF8_CHARSET.to_vec(),
            },
        );
    }
    let at = sets.iter().position(|d| d.record > 2).unwrap_or(sets.len());
    sets.splice(
        at..at,
        keywords.iter().map(|k| Dataset {
            record: 2,
            number: IPTC_KEYWORD,
            value: k.as_bytes().to_vec(),
        }),
    );
    Ok(iim_bytes(&sets))
}

fn write_jpeg(bytes: &[u8], keywords: &[String]) -> Result<Vec<u8>, String> {
    let (segments, _) = jpeg_image(bytes, 0)?;
    let is = |marker: u8, header: &[u8], s: &Segment| {
        s.marker == marker && bytes[s.payload.clone()].starts_with(header)
    };
    let xmps: Vec<&Segment> = segments
        .iter()
        .filter(|s| is(0xE1, XMP_HEADER, s))
        .collect();
    let photoshops: Vec<&Segment> = segments
        .iter()
        .filter(|s| is(0xED, PHOTOSHOP_HEADER, s))
        .collect();
    let extended = segments
        .iter()
        .filter(|s| is(0xE1, XMP_EXTENSION_HEADER, s))
        .any(|s| memchr::memmem::find(&bytes[s.payload.clone()], b"dc:subject").is_some());
    if xmps.len() > 1 || photoshops.len() > 1 || extended {
        return Err(SPLIT.into());
    }
    let existing = xmps
        .first()
        .map(|s| &bytes[s.payload.start + XMP_HEADER.len()..s.payload.end]);
    let mut payload = XMP_HEADER.to_vec();
    payload.extend(packet_with(existing, keywords)?);
    let xmp_segment = jpeg_segment(0xE1, &payload).ok_or(TOO_LARGE)?;

    // New metadata goes after the leading JFIF and Exif segments, which is
    // also before any MPF index.
    let insert = segments
        .iter()
        .take_while(|s| s.marker == 0xE0 || is(0xE1, EXIF_HEADER, s))
        .last()
        .map_or(2, |s| s.payload.end);
    let mut edits: Vec<(Range<usize>, Vec<u8>)> = Vec::new();
    match xmps.first() {
        Some(s) => edits.push((s.start..s.payload.end, xmp_segment)),
        None => edits.push((insert..insert, xmp_segment)),
    }
    if let Some(s) = photoshops.first() {
        let block = &bytes[s.payload.start + PHOTOSHOP_HEADER.len()..s.payload.end];
        let resources = photoshop_resources(block)?;
        let iim = iim_with(&photoshop_iim(block), keywords)?;
        let mut payload = PHOTOSHOP_HEADER.to_vec();
        payload.extend(photoshop_resource(0x0404, &iim));
        for r in resources {
            // 0x0425 is the digest of the IPTC block just replaced.
            if r.id != 0x0404 && r.id != 0x0425 {
                payload.extend(&block[r.whole]);
            }
        }
        let segment = jpeg_segment(0xED, &payload).ok_or(TOO_LARGE)?;
        edits.push((s.start..s.payload.end, segment));
    }
    edits.sort_by_key(|(range, _)| (range.start, range.end));
    let mut out = Vec::with_capacity(bytes.len() + 1024);
    let mut at = 0;
    for (range, new) in &edits {
        out.extend(&bytes[at..range.start]);
        out.extend(new);
        at = range.end;
    }
    out.extend(&bytes[at..]);
    let mpf = segments.iter().find(|s| is(0xE2, MPF_HEADER, s));
    if let Some(mpf) = mpf {
        shift_mpf(&mut out, mpf.payload.start + MPF_HEADER.len(), &edits)?;
    }
    Ok(out)
}

/// Repoint an MPF index after segments around it changed size. Image offsets
/// count from the index's own TIFF header.
fn shift_mpf(
    out: &mut [u8],
    old_header: usize,
    edits: &[(Range<usize>, Vec<u8>)],
) -> Result<(), String> {
    let delta = |after: bool| -> i64 {
        edits
            .iter()
            .filter(|(r, _)| (r.start >= old_header) == after)
            .map(|(r, new)| new.len() as i64 - r.len() as i64)
            .sum()
    };
    let (before, after) = (delta(false), delta(true));
    let header = (old_header as i64 + before) as usize;
    let tiff = out.get_mut(header..).ok_or(PARSE_ERROR)?;
    let little = tiff.starts_with(b"II");
    let get = |tiff: &[u8], at: usize, len: usize| -> Result<u32, String> {
        let b = tiff.get(at..at + len).ok_or(PARSE_ERROR)?;
        Ok(b.iter().enumerate().fold(0, |value, (i, &byte)| {
            let shift = if little { i } else { len - 1 - i } * 8;
            value | u32::from(byte) << shift
        }))
    };
    let put = |tiff: &mut [u8], at: usize, value: i64| -> Result<(), String> {
        let value = u32::try_from(value).map_err(|_| PARSE_ERROR)?;
        let raw = if little {
            value.to_le_bytes()
        } else {
            value.to_be_bytes()
        };
        tiff.get_mut(at..at + 4)
            .ok_or(PARSE_ERROR)?
            .copy_from_slice(&raw);
        Ok(())
    };
    let ifd = get(tiff, 4, 4)? as usize;
    for index in 0..get(tiff, ifd, 2)? as usize {
        let entry = ifd + 2 + index * 12;
        if get(tiff, entry, 2)? != 0xB002 {
            continue;
        }
        let count = get(tiff, entry + 4, 4)? as usize / 16;
        let table = get(tiff, entry + 8, 4)? as usize;
        for image in 0..count {
            let record = table + image * 16;
            let offset = get(tiff, record + 8, 4)?;
            if offset == 0 {
                // The primary image holds every edit made to it.
                let size = i64::from(get(tiff, record + 4, 4)?);
                put(tiff, record + 4, size + before + after)?;
            } else {
                put(tiff, record + 8, i64::from(offset) + after)?;
            }
        }
    }
    Ok(())
}

fn write_png(bytes: &[u8], keywords: &[String]) -> Result<Vec<u8>, String> {
    let (chunks, end) = png_chunks(bytes)?;
    let is_xmp = |c: &Chunk| {
        matches!(&c.kind, b"iTXt" | b"tEXt" | b"zTXt")
            && bytes[c.data.clone()].starts_with(b"XML:com.adobe.xmp\0")
    };
    let existing: Vec<&Chunk> = chunks.iter().filter(|c| is_xmp(c)).collect();
    let packet = match existing.as_slice() {
        [] => None,
        [one] => Some(png_xmp(&one.kind, &bytes[one.data.clone()]).ok_or(SPLIT)?),
        _ => return Err(SPLIT.into()),
    };
    let mut data = b"XML:com.adobe.xmp\0\0\0\0\0".to_vec();
    data.extend(packet_with(packet.as_deref(), keywords)?);
    let mut out = bytes[..8].to_vec();
    for chunk in &chunks {
        if is_xmp(chunk) {
            out.extend(png_chunk(b"iTXt", &data));
            continue;
        }
        out.extend(&bytes[chunk.whole.clone()]);
        if existing.is_empty() && &chunk.kind == b"IHDR" {
            out.extend(png_chunk(b"iTXt", &data));
        }
    }
    out.extend(&bytes[end..]);
    Ok(out)
}

/// The first image directory of a classic TIFF.
struct Directory {
    little: bool,
    at: usize,
    entries: Vec<[u8; 12]>,
    next: u32,
}

impl Directory {
    fn read(bytes: &[u8]) -> Result<Self, String> {
        let little = bytes.starts_with(b"II");
        let mut directory = Self {
            little,
            at: 0,
            entries: Vec::new(),
            next: 0,
        };
        directory.at = directory.u32(bytes.get(4..8).ok_or(PARSE_ERROR)?) as usize;
        let at = directory.at;
        let count = usize::from(directory.u16(bytes.get(at..at + 2).ok_or(PARSE_ERROR)?));
        let table = bytes
            .get(at + 2..at + 2 + count * 12 + 4)
            .ok_or(PARSE_ERROR)?;
        directory.entries = table[..count * 12]
            .chunks_exact(12)
            .map(|e| std::array::from_fn(|i| e[i]))
            .collect();
        directory.next = directory.u32(&table[count * 12..]);
        Ok(directory)
    }

    fn u16(&self, b: &[u8]) -> u16 {
        let b = [b[0], b[1]];
        if self.little {
            u16::from_le_bytes(b)
        } else {
            u16::from_be_bytes(b)
        }
    }

    fn u32(&self, b: &[u8]) -> u32 {
        let b = [b[0], b[1], b[2], b[3]];
        if self.little {
            u32::from_le_bytes(b)
        } else {
            u32::from_be_bytes(b)
        }
    }

    fn raw16(&self, v: u16) -> [u8; 2] {
        if self.little {
            v.to_le_bytes()
        } else {
            v.to_be_bytes()
        }
    }

    fn raw32(&self, v: u32) -> [u8; 4] {
        if self.little {
            v.to_le_bytes()
        } else {
            v.to_be_bytes()
        }
    }

    fn entry(&self, tag: u16) -> Option<&[u8; 12]> {
        self.entries.iter().find(|e| self.u16(&e[..2]) == tag)
    }

    /// The out-of-line or inline value range of a byte-ish or LONG entry.
    fn range(&self, tag: u16) -> Option<Range<usize>> {
        let entry = self.entry(tag)?;
        let size = match self.u16(&entry[2..4]) {
            3 => 2,
            4 => 4,
            _ => 1,
        };
        let len = (self.u32(&entry[4..8]) as usize).checked_mul(size)?;
        if len <= 4 {
            return None;
        }
        let start = self.u32(&entry[8..]) as usize;
        Some(start..start.checked_add(len)?)
    }

    fn value<'a>(&self, bytes: &'a [u8], tag: u16) -> Option<&'a [u8]> {
        bytes.get(self.range(tag)?)
    }
}

/// The tag of a raw directory entry in the file's byte order.
fn entry_tag(entry: &[u8], little: bool) -> u16 {
    let raw = [entry[0], entry[1]];
    if little {
        u16::from_le_bytes(raw)
    } else {
        u16::from_be_bytes(raw)
    }
}

/// TIFF offsets are absolute, so the new values and a new first directory are
/// appended and the header repointed; the pixel strips never move.
fn write_tiff(bytes: &[u8], keywords: &[String]) -> Result<Vec<u8>, String> {
    let mut directory = Directory::read(bytes)?;
    if directory
        .value(bytes, 34377)
        .is_some_and(|block| !photoshop_iim(block).is_empty())
    {
        return Err(SPLIT.into());
    }
    let mut updates = vec![(700u16, packet_with(directory.value(bytes, 700), keywords)?)];
    if let Some(stream) = directory.value(bytes, 33723) {
        updates.push((33723, iim_with(stream, keywords)?));
    }
    let mut out = bytes.to_vec();
    // The replaced values would otherwise keep the old keywords readable.
    for &(tag, _) in &updates {
        if let Some(old) = directory.range(tag).and_then(|r| out.get_mut(r)) {
            old.fill(0);
        }
    }
    for (tag, mut value) in updates {
        if out.len() % 2 == 1 {
            out.push(0);
        }
        // IPTC is conventionally typed LONG, padded to a multiple of four.
        let (kind, count) = if tag == 33723 {
            value.resize(value.len().next_multiple_of(4).max(8), 0);
            (4u16, value.len() / 4)
        } else {
            value.resize(value.len().max(5), b' ');
            (1u16, value.len())
        };
        let mut entry = [0u8; 12];
        entry[..2].copy_from_slice(&directory.raw16(tag));
        entry[2..4].copy_from_slice(&directory.raw16(kind));
        entry[4..8].copy_from_slice(&directory.raw32(count as u32));
        entry[8..].copy_from_slice(&directory.raw32(out.len() as u32));
        out.extend(value);
        let little = directory.little;
        directory.entries.retain(|e| tag != entry_tag(e, little));
        directory.entries.push(entry);
    }
    if out.len() % 2 == 1 {
        out.push(0);
    }
    let at = u32::try_from(out.len()).map_err(|_| "TIFF is too large to rewrite")?;
    let little = directory.little;
    directory.entries.sort_by_key(|e| entry_tag(e, little));
    out.extend(directory.raw16(directory.entries.len() as u16));
    out.extend(directory.entries.concat());
    out.extend(directory.raw32(directory.next));
    out[4..8].copy_from_slice(&directory.raw32(at));
    Ok(out)
}

fn write_webp(bytes: &[u8], keywords: &[String]) -> Result<Vec<u8>, String> {
    let chunks = webp_chunks(bytes)?;
    let existing = chunks
        .iter()
        .find(|(kind, _)| kind == b"XMP ")
        .map(|(_, r)| &bytes[r.clone()]);
    let packet = packet_with(existing, keywords)?;
    webp_with(bytes, &[(*b"XMP ", packet)])
}

/// `bytes` with its `EXIF` and `XMP ` chunks replaced by those in `metadata`;
/// a kind that is not given stays as it was.
pub(crate) fn webp_with(bytes: &[u8], metadata: &[([u8; 4], Vec<u8>)]) -> Result<Vec<u8>, String> {
    let chunks = webp_chunks(bytes)?;
    let flags = metadata.iter().fold(0, |flags, (kind, _)| {
        flags | if kind == b"EXIF" { 0x08 } else { 0x04 }
    });
    let chunk = |kind: &[u8; 4], data: &[u8]| {
        let mut out = kind.to_vec();
        out.extend((data.len() as u32).to_le_bytes());
        out.extend(data);
        if data.len() % 2 == 1 {
            out.push(0);
        }
        out
    };
    let mut body = b"WEBP".to_vec();
    if !chunks.iter().any(|(kind, _)| kind == b"VP8X") {
        // A simple file needs the extended header before it can hold metadata.
        use image::ImageDecoder as _;
        let decoder = image::codecs::webp::WebPDecoder::new(std::io::Cursor::new(bytes))
            .map_err(|_| PARSE_ERROR)?;
        let (width, height) = decoder.dimensions();
        let mut header = [0u8; 10];
        header[0] = flags
            | if decoder.color_type().has_alpha() {
                0x10
            } else {
                0
            };
        header[4..7].copy_from_slice(&(width - 1).to_le_bytes()[..3]);
        header[7..10].copy_from_slice(&(height - 1).to_le_bytes()[..3]);
        body.extend(chunk(b"VP8X", &header));
    }
    for (kind, range) in &chunks {
        if metadata.iter().any(|(new, _)| new == kind) {
            continue;
        }
        let mut data = bytes[range.clone()].to_vec();
        if kind == b"VP8X" && !data.is_empty() {
            data[0] |= flags;
        }
        body.extend(chunk(kind, &data));
    }
    for (kind, data) in metadata {
        body.extend(chunk(kind, data));
    }
    let mut out = b"RIFF".to_vec();
    out.extend((body.len() as u32).to_le_bytes());
    out.extend(body);
    Ok(out)
}
