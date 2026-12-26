//! GPUI-free ColorSync ICC profile model (#451): parsing the ICC header and
//! description out of profile bytes, reading and writing the embedded
//! profile in PNG (`iCCP`) and JPEG (APP2 `ICC_PROFILE`) byte streams, and
//! listing the local system profile directories for the Assign/Convert/Soft
//! Proof picker. Pure byte and table logic — every function here is
//! deterministic and testable without GPUI or any platform API.
//!
//! Color-space architecture note (documented per #451): the editor's
//! working pixels are normalized to sRGB at decode time — the macOS seam
//! ([`crate::image_colorsync`]) color-matches embedded-profile pixels
//! through Core Graphics/ColorSync when a profile is present. Assign
//! Profile therefore *tags* the working pixels without changing values,
//! Convert to Profile transforms values into the target space through the
//! seam, and Soft Proof is a display-only derivation. What lands on disk
//! always carries the tag its pixels were written for.

use std::path::{Path, PathBuf};

/// One parsed ICC profile: the header facts and the human-readable
/// description the Inspector and profile picker show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IccProfile {
    /// Total profile byte size claimed by the header. The parse refuses
    /// bytes shorter than this or than the fixed header.
    pub size: u32,
    /// The four-character device class, e.g. `mntr` (display) or `prtr`
    /// (printer).
    pub device_class: [u8; 4],
    /// The four-character data color space, e.g. `RGB `, `GRAY`, `CMYK`.
    pub data_color_space: [u8; 4],
    /// The profile connection space, e.g. `XYZ ` or `Lab `.
    pub pcs: [u8; 4],
    /// The description tag's human-readable name (`desc` or `mluc` tag).
    pub description: Option<String>,
}

impl IccProfile {
    /// Parse the ICC header and description tag out of `bytes`. Returns
    /// `None` when the bytes are shorter than the mandatory 128-byte
    /// header, lack the `acsp` signature, claim a size the bytes don't
    /// have, or carry an unreadable description.
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < 128 || &bytes[36..40] != b"acsp" {
            return None;
        }
        let size = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        // Encoders pad; the claimed size must at least be plausible against
        // the actual bytes.
        if size < 128 || size as usize > bytes.len() {
            return None;
        }
        let quad = |at: usize| [bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]];
        let mut profile = Self {
            size,
            device_class: quad(12),
            data_color_space: quad(16),
            pcs: quad(20),
            description: None,
        };
        profile.description = profile_description(bytes);
        Some(profile)
    }

    /// The color-space label the Inspector shows: `RGB`, `Gray`, `CMYK`,
    /// or the raw signature for anything rarer.
    pub fn color_space_label(&self) -> String {
        color_space_label(&self.data_color_space)
    }

    /// Whether the profile's data color space is RGB — the only model the
    /// editor's pixel pipeline can hold.
    pub fn is_rgb(&self) -> bool {
        &self.data_color_space == b"RGB "
    }
}

/// The color-space label for a four-character data color space signature.
pub fn color_space_label(signature: &[u8; 4]) -> String {
    match signature {
        b"RGB " => "RGB".to_owned(),
        b"GRAY" => "Gray".to_owned(),
        b"CMYK" => "CMYK".to_owned(),
        other => String::from_utf8_lossy(other).trim().to_owned(),
    }
}

/// Resolve the profile description: follow the tag table's `desc` entry and
/// decode either `desc` (textDescriptionType, v2 profiles) or `mluc`
/// (multiLocalizedUnicodeType, v4 profiles) payload bytes.
fn profile_description(bytes: &[u8]) -> Option<String> {
    let count = u32::from_be_bytes([bytes[128], bytes[129], bytes[130], bytes[131]]) as usize;
    // Each entry: signature (4), offset (4), size (4).
    for entry in 0..count {
        let at = 132 + entry * 12;
        if at + 12 > bytes.len() {
            return None;
        }
        if &bytes[at..at + 4] == b"desc" {
            let offset =
                u32::from_be_bytes([bytes[at + 4], bytes[at + 5], bytes[at + 6], bytes[at + 7]])
                    as usize;
            let size =
                u32::from_be_bytes([bytes[at + 8], bytes[at + 9], bytes[at + 10], bytes[at + 11]])
                    as usize;
            let end = offset.checked_add(size)?;
            if end > bytes.len() {
                return None;
            }
            return decode_description_tag(&bytes[offset..end]);
        }
    }
    None
}

/// Decode one `desc` tag payload. `desc` (textDescriptionType) carries an
/// ASCII count + string followed by a Unicode name; `mluc`
/// (multiLocalizedUnicodeType) carries language records with UTF-16BE
/// strings — the first record wins, matching ColorSync's own resolution.
fn decode_description_tag(tag: &[u8]) -> Option<String> {
    if tag.len() < 12 {
        return None;
    }
    match &tag[0..4] {
        b"desc" => {
            let count = u32::from_be_bytes([tag[8], tag[9], tag[10], tag[11]]) as usize;
            let end = 12usize.checked_add(count)?;
            if end > tag.len() {
                return None;
            }
            let ascii = &tag[12..end];
            let text: String = ascii
                .iter()
                .take_while(|&&b| b != 0)
                .map(|&b| b as char)
                .collect();
            let text = text.trim().to_owned();
            (!text.is_empty()).then_some(text)
        }
        b"mluc" => {
            let records = u32::from_be_bytes([tag[8], tag[9], tag[10], tag[11]]) as usize;
            if records == 0 {
                return None;
            }
            // Record layout: language (2), country (2), string length (4),
            // string offset (4). The first record is the fallback ColorSync
            // uses (enUS when present, else the first written).
            let at = 16;
            if at + 12 > tag.len() {
                return None;
            }
            let length =
                u32::from_be_bytes([tag[at + 4], tag[at + 5], tag[at + 6], tag[at + 7]]) as usize;
            let offset =
                u32::from_be_bytes([tag[at + 8], tag[at + 9], tag[at + 10], tag[at + 11]]) as usize;
            let end = offset.checked_add(length)?;
            if offset >= tag.len() || end > tag.len() || length % 2 != 0 {
                return None;
            }
            let utf16: Vec<u16> = tag[offset..end]
                .chunks_exact(2)
                .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
                .collect();
            let text = String::from_utf16(&utf16).ok()?.trim().to_owned();
            (!text.is_empty()).then_some(text)
        }
        _ => None,
    }
}

// --- PNG iCCP chunks ---

const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];

/// One walked PNG chunk.
struct PngChunk<'a> {
    kind: [u8; 4],
    data: &'a [u8],
}

/// Walk the chunk stream of a PNG (each chunk: length, type, data, CRC).
/// Yields only chunks with well-formed headers that stay inside `bytes`.
fn png_chunks(bytes: &[u8]) -> Vec<PngChunk<'_>> {
    let mut chunks = Vec::new();
    if !bytes.starts_with(&PNG_SIGNATURE) {
        return chunks;
    }
    let mut pos = 8usize;
    while pos + 12 <= bytes.len() {
        let length =
            u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
                as usize;
        let data_end = pos.saturating_add(8 + length);
        if data_end + 4 > bytes.len() {
            break;
        }
        let mut kind = [0u8; 4];
        kind.copy_from_slice(&bytes[pos + 4..pos + 8]);
        chunks.push(PngChunk {
            kind,
            data: &bytes[pos + 8..data_end],
        });
        pos = data_end + 4; // skip CRC
    }
    chunks
}

/// Extract the embedded ICC profile from PNG `bytes`: the `iCCP` chunk(s)
/// carry a Latin-1 profile name, a compression method byte (0 = zlib), and
/// the zlib-deflated profile, possibly split across a numbered chunk
/// sequence. Returns `(name, profile bytes)`, or `None` when the bytes are
/// not a PNG or carry no complete readable iCCP.
pub fn png_extract_icc(bytes: &[u8]) -> Option<(String, Vec<u8>)> {
    let walked = png_chunks(bytes);
    let mut chunks: Vec<&PngChunk<'_>> = walked
        .iter()
        .filter(|chunk| &chunk.kind == b"iCCP")
        .collect();
    if chunks.is_empty() {
        return None;
    }
    // A split profile numbers its chunks 1..=n in order; sort defensively
    // by the sequence byte when every chunk is numbered.
    if chunks.iter().all(|chunk| !chunk.data.is_empty()) {
        chunks.sort_by_key(|chunk| chunk.data[0]);
    }
    let mut payload = Vec::new();
    for chunk in &chunks {
        payload.extend_from_slice(chunk.data);
    }
    // Single chunk: name \0, method byte, deflate stream. Split sequences
    // repeat the name header only on the first chunk — peel it there and
    // treat the rest as raw deflate.
    let mut stream: &[u8] = &payload;
    let name = loop {
        let nul = stream.iter().position(|&b| b == 0)?;
        let candidate = String::from_utf8_lossy(&stream[..nul]).to_string();
        if candidate.is_empty() {
            return None;
        }
        // After the name comes the compression method; 0 means zlib.
        let rest = &stream[nul + 1..];
        if rest.first() == Some(&0) {
            stream = &rest[1..];
            break candidate;
        }
        // A sequence continuation chunk: peel this header and keep looking
        // for the chunk whose next byte is a plausible method byte.
        stream = rest;
    };
    let mut decoder = flate2::read::ZlibDecoder::new(stream);
    let mut profile = Vec::new();
    std::io::Read::read_to_end(&mut decoder, &mut profile).ok()?;
    IccProfile::parse(&profile)?;
    Some((name, profile))
}

/// Rewrite PNG `bytes` so their embedded ICC profile is `name` +
/// `profile`: any existing `iCCP` chunks are dropped and one fresh chunk
/// (zlib-deflated) is inserted right after IHDR. `None` when the bytes are
/// not a PNG.
pub fn png_set_icc_profile(bytes: &[u8], name: &str, profile: &[u8]) -> Option<Vec<u8>> {
    if !bytes.starts_with(&PNG_SIGNATURE) || bytes.len() < 33 {
        return None;
    }
    IccProfile::parse(profile)?;
    let mut data = Vec::with_capacity(name.len() + 2 + profile.len());
    data.extend_from_slice(name.as_bytes());
    data.push(0);
    data.push(0); // compression method: zlib
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    std::io::Write::write_all(&mut encoder, profile).ok()?;
    data.extend(encoder.finish().ok()?);

    let chunk = crate::image_container::png_chunk(b"iCCP", &data);

    let ihdr_end = 8 + 12 + 13; // signature + IHDR chunk
    let mut out = Vec::with_capacity(bytes.len() + chunk.len());
    out.extend_from_slice(&bytes[..ihdr_end]);
    out.extend_from_slice(&chunk);
    let mut pos = ihdr_end;
    while pos + 8 <= bytes.len() {
        let length =
            u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
                as usize;
        let chunk_end = (pos + 12 + length).min(bytes.len());
        if &bytes[pos + 4..pos + 8] != b"iCCP" {
            out.extend_from_slice(&bytes[pos..chunk_end]);
        }
        pos = chunk_end;
    }
    out.extend_from_slice(&bytes[pos.min(bytes.len())..]);
    Some(out)
}

// --- JPEG APP2 ICC_PROFILE segments ---

/// Extract the embedded ICC profile from JPEG `bytes`: APP2 segments
/// marked `ICC_PROFILE\0` with a 1-based sequence number and total, reassembled
/// in order. `None` when the bytes are not a JPEG or carry no complete profile.
pub fn jpeg_extract_icc(bytes: &[u8]) -> Option<Vec<u8>> {
    if bytes.len() < 4 || bytes[0..2] != [0xFF, 0xD8] {
        return None;
    }
    let mut parts: Vec<(u8, Vec<u8>)> = Vec::new();
    let mut pos = 2usize;
    while pos + 4 <= bytes.len() {
        if bytes[pos] != 0xFF {
            break;
        }
        let marker = bytes[pos + 1];
        // Standalone markers without a length field end the segment walk.
        if marker == 0xD8 || (0xD0..=0xD7).contains(&marker) || marker == 0x01 {
            pos += 2;
            continue;
        }
        if marker == 0xD9 || (0xDA..=0xD9).contains(&marker) {
            break; // EOI or SOS: entropy-coded data follows
        }
        if pos + 4 > bytes.len() {
            break;
        }
        let length = u16::from_be_bytes([bytes[pos + 2], bytes[pos + 3]]) as usize;
        if length < 2 || pos + 2 + length > bytes.len() {
            break;
        }
        let payload = &bytes[pos + 4..pos + 2 + length];
        if marker == 0xE2 && payload.len() >= 14 && payload.starts_with(b"ICC_PROFILE\0") {
            let sequence = payload[12];
            parts.push((sequence, payload[14..].to_vec()));
        }
        pos += 2 + length;
    }
    if parts.is_empty() {
        return None;
    }
    parts.sort_by_key(|(sequence, _)| *sequence);
    let mut profile = Vec::with_capacity(parts.iter().map(|(_, part)| part.len()).sum());
    for (index, (sequence, _)) in parts.iter().enumerate() {
        if *sequence != index as u8 + 1 {
            return None; // a gap means a truncated profile
        }
    }
    for (_, part) in &parts {
        profile.extend_from_slice(part);
    }
    IccProfile::parse(&profile)?;
    Some(profile)
}

/// Rewrite JPEG `bytes` so their embedded ICC profile is `profile`:
/// existing ICC APP2 segments are dropped and fresh ones (chunked at the
/// 64 KiB segment limit, when needed) are inserted after any JFIF APP0.
/// `None` when the bytes are not a JPEG.
pub fn jpeg_set_icc_profile(bytes: &[u8], profile: &[u8]) -> Option<Vec<u8>> {
    if bytes.len() < 4 || bytes[0..2] != [0xFF, 0xD8] {
        return None;
    }
    IccProfile::parse(profile)?;
    // APP2 payload capacity: 65533 total length minus the two length bytes
    // minus the 14-byte ICC_PROFILE\0 + seq + count header.
    const CHUNK_CAPACITY: usize = 65533 - 2 - 14;
    let total = profile.len().div_ceil(CHUNK_CAPACITY.max(1));
    let mut segments = Vec::new();
    for (index, chunk) in profile.chunks(CHUNK_CAPACITY.max(1)).enumerate() {
        let mut payload = b"ICC_PROFILE\0".to_vec();
        payload.push((index + 1) as u8);
        payload.push(total as u8);
        payload.extend_from_slice(chunk);
        let mut segment = Vec::with_capacity(payload.len() + 4);
        segment.extend_from_slice(&[0xFF, 0xE2]);
        segment.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
        segment.extend_from_slice(&payload);
        segments.push(segment);
    }

    // Rebuild the marker stream: drop old ICC APP2s, and slot the fresh
    // ones in after any leading APP0 (JFIF) or APP1 (EXIF/XMP) blocks.
    let mut out = bytes[..2].to_vec();
    let mut pos = 2usize;
    let mut inserted = false;
    let keep = |marker: u8| !(marker == 0xE2);
    while pos + 4 <= bytes.len() && bytes[pos] == 0xFF {
        let marker = bytes[pos + 1];
        if marker == 0xDA || marker == 0xD9 {
            break; // entropy-coded data or EOI: append the rest untouched
        }
        let length = u16::from_be_bytes([bytes[pos + 2], bytes[pos + 3]]) as usize;
        if length < 2 || pos + 2 + length > bytes.len() {
            return None; // corrupt marker stream; refuse rather than mangle
        }
        let end = pos + 2 + length;
        if !inserted && marker == 0x01 {
            // A lone padding marker carries no data.
            pos += 2;
            continue;
        }
        if keep(marker) {
            out.extend_from_slice(&bytes[pos..end]);
        }
        // The ICC segments go after APP0/APP1/APP2 preamble markers but
        // before anything else (say a COM comment).
        if !inserted && marker != 0xE0 && marker != 0xE1 {
            for segment in &segments {
                out.extend_from_slice(segment);
            }
            inserted = true;
        }
        pos = end;
    }
    if !inserted {
        for segment in &segments {
            out.extend_from_slice(segment);
        }
    }
    out.extend_from_slice(&bytes[pos..]);
    Some(out)
}

// --- Color-managed decode normalization ---

/// Whether `bytes` sniff as PNG or JPEG — the containers this build reads
/// embedded profiles from through the `image`-crate decode path.
fn carries_profile_candidates(bytes: &[u8]) -> bool {
    bytes.starts_with(&PNG_SIGNATURE) || bytes.starts_with(&[0xFF, 0xD8])
}

/// Normalize decoded pixels to the sRGB working space (#451) from
/// container `bytes` already in memory: when they carry an embedded ICC
/// profile, the pixels are color-matched into sRGB through the macOS seam
/// so the working values match what ColorSync displays. Anything else —
/// no profile, an unusable profile, or a non-macOS host — returns the
/// values untouched (the historical assume-sRGB behavior).
pub fn normalize_bytes_to_srgb(bytes: &[u8], rgba: image::RgbaImage) -> image::RgbaImage {
    #[cfg(target_os = "macos")]
    {
        if !carries_profile_candidates(bytes) {
            return rgba;
        }
        let source = match png_extract_icc(bytes) {
            Some((_, profile)) => Some(profile),
            None => jpeg_extract_icc(bytes),
        };
        if let Some(profile) = source
            && let Some(matched) = crate::image_colorsync::to_srgb(&rgba, Some(&profile))
        {
            return matched;
        }
        rgba
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = bytes;
        rgba
    }
}

/// The [`normalize_bytes_to_srgb`] convenience for a decoded file: reads
/// the container bytes once to look for an embedded profile.
pub fn decode_color_managed(path: &Path, rgba: image::RgbaImage) -> image::RgbaImage {
    match std::fs::read(path) {
        Ok(bytes) => normalize_bytes_to_srgb(&bytes, rgba),
        Err(_) => rgba,
    }
}

// --- Local profile discovery ---

/// One selectable local ICC profile: its file path and the description
/// parsed out of its bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalProfile {
    pub path: PathBuf,
    pub name: String,
    /// The parsed header, when the file holds a valid profile.
    pub profile: Option<IccProfile>,
}

/// The directories this build picks ICC profiles from: the machine-wide
/// and per-user ColorSync Profiles folders on macOS.
pub fn profile_search_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![PathBuf::from("/Library/ColorSync/Profiles")];
    if let Some(home) = std::env::var_os("HOME") {
        dirs.push(PathBuf::from(home).join("Library/ColorSync/Profiles"));
    }
    dirs
}

/// List the ICC profiles in `dirs` (non-recursively, `.icc` and `.icc`
/// case variants plus extension-less files), sorted by display name. Files
/// that cannot be read or parsed are skipped honestly — the picker only
/// offers profiles this build can color-match with.
pub fn list_profiles(dirs: &[PathBuf]) -> Vec<LocalProfile> {
    let mut profiles = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let extension = path
                .extension()
                .map(|ext| ext.to_string_lossy().to_lowercase());
            if !matches!(extension.as_deref(), Some("icc") | Some("icm") | None) {
                continue;
            }
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            let Some(profile) = IccProfile::parse(&bytes) else {
                continue;
            };
            let name = profile.description.clone().unwrap_or_else(|| {
                path.file_stem()
                    .map(|stem| stem.to_string_lossy().to_string())
                    .unwrap_or_else(|| "Profile".to_owned())
            });
            profiles.push(LocalProfile {
                path,
                name,
                profile: Some(profile),
            });
        }
    }
    profiles.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    profiles.dedup_by(|a, b| a.path == b.path);
    profiles
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal-but-valid v4 ICC profile: fixed header with `acsp` at 36
    /// and a `desc` tag pointing at an `mluc` payload, sized exactly.
    fn mluc_profile(name: &str) -> Vec<u8> {
        let utf16: Vec<u8> = name
            .encode_utf16()
            .flat_map(|unit| unit.to_be_bytes())
            .collect();
        // Tag payload: 'mluc' + reserved + records(1) + record size(12) +
        // lang(2) country(2) length(4) offset(4) + string.
        let payload_len = 16 + 12 + utf16.len();
        let desc_offset = 132 + 12;
        let total = desc_offset + payload_len;
        let mut b = vec![0u8; total];
        b[0..4].copy_from_slice(&(total as u32).to_be_bytes());
        b[8..12].copy_from_slice(b"0400"); // version 4.0
        b[12..16].copy_from_slice(b"mntr");
        b[16..20].copy_from_slice(b"RGB ");
        b[20..24].copy_from_slice(b"XYZ ");
        b[36..40].copy_from_slice(b"acsp");
        b[128..132].copy_from_slice(&1u32.to_be_bytes()); // one tag
        b[132..136].copy_from_slice(b"desc");
        b[136..140].copy_from_slice(&(desc_offset as u32).to_be_bytes());
        b[140..144].copy_from_slice(&(payload_len as u32).to_be_bytes());
        let payload_at = desc_offset;
        b[payload_at..payload_at + 4].copy_from_slice(b"mluc");
        b[payload_at + 8..payload_at + 12].copy_from_slice(&1u32.to_be_bytes());
        b[payload_at + 12..payload_at + 16].copy_from_slice(&12u32.to_be_bytes());
        b[payload_at + 16..payload_at + 18].copy_from_slice(b"en");
        b[payload_at + 18..payload_at + 20].copy_from_slice(b"US");
        b[payload_at + 20..payload_at + 24].copy_from_slice(&(utf16.len() as u32).to_be_bytes());
        b[payload_at + 24..payload_at + 28].copy_from_slice(&28u32.to_be_bytes());
        b[payload_at + 28..payload_at + 28 + utf16.len()].copy_from_slice(&utf16);
        b
    }

    /// A minimal v2 profile with a classic `desc` textDescriptionType tag.
    fn v2_profile(name: &str) -> Vec<u8> {
        let mut ascii = name.as_bytes().to_vec();
        ascii.push(0);
        // Pad the ASCII string to keep the payload well-formed, then the
        // unicode language code + macintosh trailing fields the spec wants.
        while ascii.len() % 4 != 0 {
            ascii.push(0);
        }
        let payload_len = 12 + ascii.len() + 4 + 2 + 1 + 67;
        let desc_offset = 132 + 12;
        let total = desc_offset + payload_len;
        let mut b = vec![0u8; total];
        b[0..4].copy_from_slice(&(total as u32).to_be_bytes());
        b[8..12].copy_from_slice(b"0200");
        b[12..16].copy_from_slice(b"mntr");
        b[16..20].copy_from_slice(b"RGB ");
        b[20..24].copy_from_slice(b"XYZ ");
        b[36..40].copy_from_slice(b"acsp");
        b[128..132].copy_from_slice(&1u32.to_be_bytes());
        b[132..136].copy_from_slice(b"desc");
        b[136..140].copy_from_slice(&(desc_offset as u32).to_be_bytes());
        b[140..144].copy_from_slice(&(payload_len as u32).to_be_bytes());
        let payload_at = desc_offset;
        b[payload_at..payload_at + 4].copy_from_slice(b"desc");
        b[payload_at + 8..payload_at + 12].copy_from_slice(&(name.len() as u32 + 1).to_be_bytes());
        b[payload_at + 12..payload_at + 12 + ascii.len()].copy_from_slice(&ascii);
        b
    }

    fn png_with_icc(profile: &[u8]) -> Vec<u8> {
        // A real decodable PNG, then the iCCP via the setter (also under
        // test below).
        png_set_icc_profile(&plain_png(), "Test Profile", profile).unwrap()
    }

    fn plain_png() -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image::RgbaImage::new(2, 2))
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    fn plain_jpeg() -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(image::RgbImage::new(2, 2))
            .write_to(&mut out, image::ImageFormat::Jpeg)
            .unwrap();
        out.into_inner()
    }

    #[test]
    fn the_written_iccp_chunk_has_a_valid_crc() {
        let bytes = png_with_icc(&mluc_profile("Display P3"));
        let (chunks, _) = crate::image_container::png_chunks(&bytes).unwrap();
        for chunk in chunks {
            assert_eq!(
                crate::image_container::png_chunk(&chunk.kind, &bytes[chunk.data]),
                bytes[chunk.whole]
            );
        }
    }

    // --- header + description parsing ---

    #[test]
    fn parses_mluc_and_v2_descriptions() {
        let mluc = IccProfile::parse(&mluc_profile("Display P3")).unwrap();
        assert_eq!(mluc.description.as_deref(), Some("Display P3"));
        assert_eq!(mluc.color_space_label(), "RGB");
        assert!(mluc.is_rgb());
        assert_eq!(mluc.device_class, *b"mntr");

        let v2 = IccProfile::parse(&v2_profile("Adobe RGB (1998)")).unwrap();
        assert_eq!(v2.description.as_deref(), Some("Adobe RGB (1998)"));
    }

    #[test]
    fn parsing_refuses_garbage_and_truncated_bytes() {
        assert!(IccProfile::parse(b"").is_none());
        assert!(IccProfile::parse(&[0u8; 100]).is_none(), "under 128 bytes");
        let mut truncated = mluc_profile("X");
        truncated.truncate(truncated.len() - 1);
        assert!(
            IccProfile::parse(&truncated).is_none(),
            "claimed size must fit the actual bytes"
        );
        let mut no_signature = mluc_profile("X");
        no_signature[36..40].copy_from_slice(b"nope");
        assert!(IccProfile::parse(&no_signature).is_none());
    }

    #[test]
    fn color_space_labels_cover_the_known_models() {
        assert_eq!(color_space_label(b"RGB "), "RGB");
        assert_eq!(color_space_label(b"GRAY"), "Gray");
        assert_eq!(color_space_label(b"CMYK"), "CMYK");
        assert_eq!(color_space_label(b"Lab "), "Lab");
    }

    // --- PNG iCCP ---

    #[test]
    fn png_profile_round_trips_through_injection_and_extraction() {
        let profile = mluc_profile("Display P3");
        let png = png_with_icc(&profile);
        let (name, extracted) = png_extract_icc(&png).unwrap();
        assert_eq!(name, "Test Profile");
        assert_eq!(extracted, profile);
        assert_eq!(
            IccProfile::parse(&extracted)
                .unwrap()
                .description
                .as_deref(),
            Some("Display P3")
        );
        // The image crate still decodes the injected PNG (real CRCs).
        let decoded = image::load_from_memory(&png).unwrap();
        assert_eq!(image::GenericImageView::dimensions(&decoded), (2, 2));
    }

    #[test]
    fn png_reinjection_replaces_and_never_stacks() {
        let first = mluc_profile("First");
        let second = mluc_profile("Second");
        let once = png_set_icc_profile(&plain_png(), "First", &first).unwrap();
        let twice = png_set_icc_profile(&once, "Second", &second).unwrap();
        let (name, profile) = png_extract_icc(&twice).unwrap();
        assert_eq!(name, "Second");
        assert_eq!(profile, second);
        assert_eq!(
            twice.windows(4).filter(|w| *w == b"iCCP").count(),
            1,
            "exactly one iCCP chunk survives"
        );
    }

    #[test]
    fn png_without_profile_extracts_nothing_and_garbage_refuses() {
        assert!(png_extract_icc(&plain_png()).is_none());
        assert!(png_extract_icc(b"not a png").is_none());
        assert!(png_set_icc_profile(b"not a png", "X", &mluc_profile("X")).is_none());
        assert!(
            png_set_icc_profile(&plain_png(), "X", b"not an icc").is_none(),
            "a profile that fails to parse must not be injected"
        );
    }

    // --- JPEG APP2 ---

    #[test]
    fn jpeg_profile_round_trips_through_injection_and_extraction() {
        let profile = mluc_profile("Display P3");
        let jpeg = jpeg_set_icc_profile(&plain_jpeg(), &profile).unwrap();
        assert_eq!(jpeg_extract_icc(&jpeg).as_deref(), Some(profile.as_slice()));
        assert!(jpeg_extract_icc(&plain_jpeg()).is_none());
        assert!(jpeg_extract_icc(b"nope").is_none());
        assert!(jpeg_set_icc_profile(b"nope", &profile).is_none());
        assert!(jpeg_set_icc_profile(&plain_jpeg(), b"not an icc").is_none());
    }

    #[test]
    fn jpeg_reinjection_replaces_existing_segments() {
        let first = mluc_profile("First");
        let second = mluc_profile("Second");
        let once = jpeg_set_icc_profile(&plain_jpeg(), &first).unwrap();
        let twice = jpeg_set_icc_profile(&once, &second).unwrap();
        assert_eq!(jpeg_extract_icc(&twice).as_deref(), Some(second.as_slice()));
        assert_eq!(
            twice.windows(11).filter(|w| *w == b"ICC_PROFILE").count(),
            second.len().div_ceil(65517),
            "old segments are gone; only the fresh chunking remains"
        );
        assert!(
            image::load_from_memory(&twice).is_ok(),
            "still a decodable JPEG"
        );
    }

    #[test]
    fn jpeg_profiles_chunk_across_the_segment_limit() {
        // A 200 KB profile must split into several APP2 segments that
        // reassemble in sequence order.
        let mut profile = mluc_profile("Big");
        profile.extend(std::iter::repeat(0xABu8).take(200_000));
        let total_len = profile.len();
        profile[0..4].copy_from_slice(&(total_len as u32).to_be_bytes());
        let jpeg = jpeg_set_icc_profile(&plain_jpeg(), &profile).unwrap();
        let extracted = jpeg_extract_icc(&jpeg).unwrap();
        assert_eq!(extracted, profile);
    }

    // --- local profile discovery ---

    #[test]
    fn lists_only_parseable_profile_files_sorted_by_name() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("b-srgb.icc"), mluc_profile("Beta Profile")).unwrap();
        std::fs::write(dir.path().join("a-p3.icc"), mluc_profile("Alpha P3")).unwrap();
        std::fs::write(dir.path().join("broken.icc"), b"not an icc").unwrap();
        std::fs::write(dir.path().join("note.txt"), mluc_profile("Wrong Extension")).unwrap();
        let found = list_profiles(&[dir.path().to_path_buf()]);
        let names: Vec<_> = found.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["Alpha P3", "Beta Profile"]);
        // Only the two real profiles appear; the garbage and the .txt skip.
        assert!(found.iter().all(|p| p.profile.is_some()));
    }

    #[test]
    fn missing_directories_are_skipped_and_search_dirs_cover_both_roots() {
        let ghost = tempfile::tempdir().unwrap().keep();
        assert!(list_profiles(&[ghost.join("does-not-exist")]).is_empty());
        let dirs = profile_search_dirs();
        assert!(
            dirs.iter()
                .any(|dir| dir.ends_with("Library/ColorSync/Profiles"))
        );
        assert!(
            dirs.iter()
                .any(|dir| dir == &PathBuf::from("/Library/ColorSync/Profiles"))
        );
    }
}
