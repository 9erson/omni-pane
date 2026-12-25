//! Minimal JPEG, PNG and IPTC/Photoshop structure walking shared by the
//! metadata readers and writers. Offsets only; nothing here decodes pixels.

use std::ops::Range;

pub(crate) const EXIF_HEADER: &[u8] = b"Exif\0\0";
pub(crate) const XMP_HEADER: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
pub(crate) const XMP_EXTENSION_HEADER: &[u8] = b"http://ns.adobe.com/xmp/extension/\0";
/// GUID, full length and offset that precede each extended-XMP chunk.
pub(crate) const XMP_EXTENSION_PREFIX: usize = 32 + 4 + 4;
pub(crate) const PHOTOSHOP_HEADER: &[u8] = b"Photoshop 3.0\0";
pub(crate) const MPF_HEADER: &[u8] = b"MPF\0";

pub(crate) const PARSE_ERROR: &str = "Cannot safely read this file's metadata structure";

/// One JPEG marker segment: `start` is the `0xFF`, `payload` follows the
/// length field.
#[derive(Clone, Debug)]
pub(crate) struct Segment {
    pub marker: u8,
    pub start: usize,
    pub payload: Range<usize>,
}

/// Every length-carrying segment of the JPEG image starting at `start`,
/// across all scans, plus the offset just past its EOI.
pub(crate) fn jpeg_image(bytes: &[u8], start: usize) -> Result<(Vec<Segment>, usize), String> {
    if bytes.get(start..start + 2) != Some(&[0xFF, 0xD8]) {
        return Err(PARSE_ERROR.into());
    }
    let mut segments = Vec::new();
    let mut pos = start + 2;
    loop {
        if bytes.get(pos) != Some(&0xFF) {
            return Err(PARSE_ERROR.into());
        }
        while bytes.get(pos + 1) == Some(&0xFF) {
            pos += 1;
        }
        let marker = *bytes.get(pos + 1).ok_or(PARSE_ERROR)?;
        match marker {
            0xD9 => return Ok((segments, pos + 2)),
            0x01 | 0xD0..=0xD7 => pos += 2,
            _ => {
                let len = bytes.get(pos + 2..pos + 4).ok_or(PARSE_ERROR)?;
                let len = usize::from(u16::from_be_bytes([len[0], len[1]]));
                let end = pos + 2 + len;
                if len < 2 || end > bytes.len() {
                    return Err(PARSE_ERROR.into());
                }
                segments.push(Segment {
                    marker,
                    start: pos,
                    payload: pos + 4..end,
                });
                pos = end;
                if marker == 0xDA {
                    // Entropy data: stuffed bytes and restarts belong to it.
                    while let Some(&byte) = bytes.get(pos) {
                        if byte == 0xFF
                            && !matches!(bytes.get(pos + 1), Some(0 | 0xD0..=0xD7 | 0xFF))
                        {
                            break;
                        }
                        pos += 1;
                    }
                }
            }
        }
    }
}

/// A marker segment's bytes; `None` when the payload cannot fit one.
pub(crate) fn jpeg_segment(marker: u8, payload: &[u8]) -> Option<Vec<u8>> {
    let len = u16::try_from(payload.len() + 2).ok()?;
    let mut out = vec![0xFF, marker];
    out.extend(len.to_be_bytes());
    out.extend(payload);
    Some(out)
}

/// One PNG chunk; `whole` spans length, type, data and CRC.
#[derive(Clone, Debug)]
pub(crate) struct Chunk {
    pub kind: [u8; 4],
    pub whole: Range<usize>,
    pub data: Range<usize>,
}

/// The chunks through IEND, plus the offset just past it.
pub(crate) fn png_chunks(bytes: &[u8]) -> Result<(Vec<Chunk>, usize), String> {
    if bytes.get(..8) != Some(b"\x89PNG\r\n\x1a\n") {
        return Err(PARSE_ERROR.into());
    }
    let mut chunks = Vec::new();
    let mut pos = 8;
    loop {
        let header = bytes.get(pos..pos + 8).ok_or(PARSE_ERROR)?;
        let len = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
        let kind = [header[4], header[5], header[6], header[7]];
        let end = pos.saturating_add(12).saturating_add(len);
        if end > bytes.len() {
            return Err(PARSE_ERROR.into());
        }
        chunks.push(Chunk {
            kind,
            whole: pos..end,
            data: pos + 8..pos + 8 + len,
        });
        pos = end;
        if &kind == b"IEND" {
            return Ok((chunks, pos));
        }
    }
}

pub(crate) fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = (data.len() as u32).to_be_bytes().to_vec();
    out.extend(kind);
    out.extend(data);
    let mut crc = crc32fast::Hasher::new();
    crc.update(kind);
    crc.update(data);
    out.extend(crc.finalize().to_be_bytes());
    out
}

/// The RIFF chunks of a WebP file as `(fourcc, data range)`.
pub(crate) fn webp_chunks(bytes: &[u8]) -> Result<Vec<([u8; 4], Range<usize>)>, String> {
    if bytes.get(..4) != Some(b"RIFF") || bytes.get(8..12) != Some(b"WEBP") {
        return Err(PARSE_ERROR.into());
    }
    let mut chunks = Vec::new();
    let mut pos = 12;
    while pos + 8 <= bytes.len() {
        let kind = [bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]];
        let len = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        let end = (pos + 8).saturating_add(len);
        if end > bytes.len() {
            return Err(PARSE_ERROR.into());
        }
        chunks.push((kind, pos + 8..end));
        pos = end + (len & 1);
    }
    Ok(chunks)
}

/// One Photoshop image resource: `whole` includes header and padding.
#[derive(Clone, Debug)]
pub(crate) struct Resource {
    pub id: u16,
    pub whole: Range<usize>,
    pub data: Range<usize>,
}

/// The `8BIM` resources of a Photoshop block; trailing zero padding is fine.
pub(crate) fn photoshop_resources(block: &[u8]) -> Result<Vec<Resource>, String> {
    let mut found = Vec::new();
    let mut pos = 0;
    while pos + 12 <= block.len() && &block[pos..pos + 4] == b"8BIM" {
        let id = u16::from_be_bytes([block[pos + 4], block[pos + 5]]);
        let name = usize::from(block[pos + 6]) + 1;
        let size_at = pos + 6 + name + (name & 1);
        let size = block.get(size_at..size_at + 4).ok_or(PARSE_ERROR)?;
        let size = u32::from_be_bytes([size[0], size[1], size[2], size[3]]) as usize;
        let data = size_at + 4..(size_at + 4).saturating_add(size);
        if data.end > block.len() {
            return Err(PARSE_ERROR.into());
        }
        let end = (data.end + (size & 1)).min(block.len());
        found.push(Resource {
            id,
            whole: pos..end,
            data,
        });
        pos = end;
    }
    if block[pos..].iter().any(|&b| b != 0) {
        return Err(PARSE_ERROR.into());
    }
    Ok(found)
}

pub(crate) fn photoshop_resource(id: u16, data: &[u8]) -> Vec<u8> {
    let mut out = b"8BIM".to_vec();
    out.extend(id.to_be_bytes());
    out.extend([0, 0]);
    out.extend((data.len() as u32).to_be_bytes());
    out.extend(data);
    if data.len() % 2 == 1 {
        out.push(0);
    }
    out
}

/// One IPTC IIM dataset.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Dataset {
    pub record: u8,
    pub number: u8,
    pub value: Vec<u8>,
}

/// The datasets of an IIM stream; parsing stops at zero padding.
pub(crate) fn iim_datasets(stream: &[u8]) -> Result<Vec<Dataset>, String> {
    let mut found = Vec::new();
    let mut pos = 0;
    while pos + 5 <= stream.len() && stream[pos] == 0x1C {
        let len = u16::from_be_bytes([stream[pos + 3], stream[pos + 4]]);
        if len & 0x8000 != 0 {
            return Err(PARSE_ERROR.into());
        }
        let value = stream
            .get(pos + 5..pos + 5 + usize::from(len))
            .ok_or(PARSE_ERROR)?;
        found.push(Dataset {
            record: stream[pos + 1],
            number: stream[pos + 2],
            value: value.to_vec(),
        });
        pos += 5 + usize::from(len);
    }
    if stream[pos..].iter().any(|&b| b != 0) {
        return Err(PARSE_ERROR.into());
    }
    Ok(found)
}

pub(crate) fn iim_bytes(datasets: &[Dataset]) -> Vec<u8> {
    let mut out = Vec::new();
    for set in datasets {
        out.extend([0x1C, set.record, set.number]);
        out.extend((set.value.len() as u16).to_be_bytes());
        out.extend(&set.value);
    }
    out
}
