//! Image metadata writing without re-encoding. Removal that can be done on
//! the file's own structure (location, JPEG segments, PNG and WebP chunks) is
//! done there; tag writes go through the injected [`ImageMetadataWriter`],
//! which copies the compressed pixels untouched.

use std::collections::BTreeMap;
use std::path::Path;

use super::edit::{EditField, FieldEdit, MetadataPatch, StripScope};
use crate::image_container::{EXIF_HEADER, jpeg_image, png_chunk, png_chunks, webp_chunks};
use crate::jobs::JobStage;

#[cfg(target_os = "macos")]
mod imageio;

/// Largest image rewritten in memory.
const IMAGE_BYTES: u64 = 256 * 1024 * 1024;
const XMP_KEYWORD: &[u8] = b"XML:com.adobe.xmp";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageKind {
    Jpeg,
    Png,
    Tiff,
    Heic,
    /// ImageIO cannot write WebP, so it can only be stripped.
    WebP,
}

impl ImageKind {
    pub(super) fn of(extension: &str) -> Option<Self> {
        match extension {
            "jpg" | "jpeg" => Some(Self::Jpeg),
            "png" => Some(Self::Png),
            "tif" | "tiff" => Some(Self::Tiff),
            "heic" | "heif" => Some(Self::Heic),
            "webp" => Some(Self::WebP),
            _ => None,
        }
    }

    pub(super) fn fields(self) -> &'static [EditField] {
        use EditField::*;
        match self {
            Self::WebP => &[],
            _ => &[Title, Description, Author, Copyright, Keywords, DateTaken],
        }
    }

    pub(super) fn validate(self, field: EditField, edit: &FieldEdit) -> Result<(), String> {
        if field == EditField::DateTaken
            && let FieldEdit::Set(text) = edit
        {
            date_taken(text)?;
        }
        Ok(())
    }
}

/// `YYYY-MM-DD HH:MM[:SS]` (or with `T`) as XMP writes it.
pub(crate) fn date_taken(text: &str) -> Result<String, String> {
    let text = text.trim().replacen('T', " ", 1);
    ["%Y-%m-%d %H:%M:%S", "%Y-%m-%d %H:%M"]
        .iter()
        .find_map(|format| chrono::NaiveDateTime::parse_from_str(&text, format).ok())
        .map(|date| date.format("%Y-%m-%dT%H:%M:%S").to_string())
        .ok_or_else(|| "Date taken must look like 2024-05-31 14:30:00".into())
}

/// One tag rewrite of an already prepared file.
#[derive(Debug, Default)]
pub struct ImageWrite {
    pub fields: BTreeMap<EditField, FieldEdit>,
    /// Remove every descriptive, camera and location tag first.
    pub drop_all: bool,
    /// Remove location tags.
    pub drop_gps: bool,
    /// Restore an orientation the preparation removed.
    pub orientation: Option<u8>,
}

pub trait ImageMetadataWriter: Sync {
    /// The editable values `path` holds now.
    fn read(&self, path: &Path) -> Result<BTreeMap<EditField, String>, String>;

    /// Write `source` with `write` applied to `output`, which must not exist.
    /// Fails unless the output decodes to the same pixels and holds exactly
    /// what was asked.
    fn write(&self, source: &Path, output: &Path, write: &ImageWrite) -> Result<(), String>;

    /// The XMP packet of `source`'s tags with `write` applied, for PNG, whose
    /// chunks are rewritten here.
    fn xmp_packet(&self, source: &Path, write: &ImageWrite) -> Result<Vec<u8>, String>;
}

/// ImageIO on macOS; elsewhere a writer that refuses.
pub fn native_image_writer() -> &'static dyn ImageMetadataWriter {
    #[cfg(target_os = "macos")]
    {
        &imageio::ImageIo
    }
    #[cfg(not(target_os = "macos"))]
    {
        &Unavailable
    }
}

#[cfg(not(target_os = "macos"))]
struct Unavailable;

#[cfg(not(target_os = "macos"))]
impl ImageMetadataWriter for Unavailable {
    fn read(&self, _: &Path) -> Result<BTreeMap<EditField, String>, String> {
        Err("Image metadata editing needs macOS".into())
    }

    fn write(&self, _: &Path, _: &Path, _: &ImageWrite) -> Result<(), String> {
        Err("Image metadata editing needs macOS".into())
    }

    fn xmp_packet(&self, _: &Path, _: &ImageWrite) -> Result<Vec<u8>, String> {
        Err("Image metadata editing needs macOS".into())
    }
}

fn png_keyword(data: &[u8]) -> &[u8] {
    data.split(|&b| b == 0).next().unwrap_or_default()
}

fn is_text(kind: &[u8; 4]) -> bool {
    matches!(kind, b"tEXt" | b"zTXt" | b"iTXt")
}

/// The XMP packet of an uncompressed `XML:com.adobe.xmp` chunk.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn png_xmp(bytes: &[u8]) -> Option<&[u8]> {
    let (chunks, _) = png_chunks(bytes).ok()?;
    chunks.iter().find_map(|chunk| {
        let data = &bytes[chunk.data.clone()];
        // Keyword, compression flag and method, language, translated keyword.
        let rest = data.strip_prefix(XMP_KEYWORD)?.strip_prefix(&[0, 0, 0])?;
        let rest = &rest[rest.iter().position(|&b| b == 0)? + 1..];
        Some(&rest[rest.iter().position(|&b| b == 0)? + 1..])
    })
}

/// Drop the PNG chunks `doomed` selects.
fn without_png_chunks(
    bytes: &[u8],
    doomed: impl Fn(&[u8; 4], &[u8]) -> bool,
) -> Result<Vec<u8>, String> {
    let (chunks, _) = png_chunks(bytes)?;
    let mut kept = bytes[..8].to_vec();
    for chunk in chunks {
        if !doomed(&chunk.kind, &bytes[chunk.data.clone()]) {
            kept.extend(&bytes[chunk.whole]);
        }
    }
    Ok(kept)
}

fn before_pixels(bytes: &[u8], chunk: Vec<u8>) -> Result<Vec<u8>, String> {
    let at = png_chunks(bytes)?
        .0
        .iter()
        .find(|c| &c.kind == b"IDAT")
        .ok_or("Damaged PNG")?
        .whole
        .start;
    Ok([&bytes[..at], &chunk, &bytes[at..]].concat())
}

/// The PNG text keyword and TIFF/EXIF tags that would shadow an edited field.
fn shadows(field: EditField) -> (&'static [u8], &'static [u16]) {
    match field {
        EditField::Title => (b"Title", &[0x9C9B]),
        EditField::Description => (b"Description", &[270]),
        EditField::Author => (b"Author", &[315, 0x9C9D]),
        EditField::Copyright => (b"Copyright", &[33432]),
        EditField::Keywords => (b"Keywords", &[0x9C9E]),
        EditField::DateTaken => (b"Creation Time", &[36867]),
        _ => (b"", &[]),
    }
}

/// Tags naming the author, capture or camera rather than describing pixels.
/// The colour profile stays.
fn personal_tag(tag: u16) -> bool {
    matches!(tag, 269..=272 | 285 | 305 | 306 | 315 | 316 | 700) || (tag >= 32768 && tag != 34675)
}

const EXIF_DIRECTORY: u16 = 0x8769;
const GPS_DIRECTORY: u16 = 0x8825;

/// Remove the entries `doomed` selects from a TIFF block's directory chain
/// and EXIF directories, blanking their values and any directory they point
/// to. Every other offset stays.
fn drop_tiff_tags(tiff: &mut [u8], doomed: impl Fn(u16) -> bool) -> Result<(), String> {
    const BAD: &str = "Cannot safely rewrite this file's TIFF directories";
    let little = match tiff.get(..4) {
        Some(b"II*\0") => true,
        Some(b"MM\0*") => false,
        _ => return Err(BAD.into()),
    };
    let u16_at = |tiff: &[u8], at: usize| -> Result<u16, String> {
        let b: [u8; 2] = tiff.get(at..at + 2).ok_or(BAD)?.try_into().unwrap();
        Ok(if little {
            u16::from_le_bytes(b)
        } else {
            u16::from_be_bytes(b)
        })
    };
    let u32_at = |tiff: &[u8], at: usize| -> Result<u32, String> {
        let b: [u8; 4] = tiff.get(at..at + 4).ok_or(BAD)?.try_into().unwrap();
        Ok(if little {
            u32::from_le_bytes(b)
        } else {
            u32::from_be_bytes(b)
        })
    };
    // Each directory, and whether all of it goes.
    let mut directories = vec![(u32_at(tiff, 4)? as usize, false)];
    let mut seen = std::collections::HashSet::new();
    while let Some((ifd, all)) = directories.pop() {
        if ifd == 0 || !seen.insert(ifd) {
            continue;
        }
        if seen.len() > 4096 {
            return Err(BAD.into());
        }
        let count = usize::from(u16_at(tiff, ifd)?);
        let end = ifd + 2 + count * 12 + 4;
        if end > tiff.len() {
            return Err(BAD.into());
        }
        let next = u32_at(tiff, end - 4)? as usize;
        directories.push((next, all));
        let mut kept = Vec::new();
        for index in 0..count {
            let entry = ifd + 2 + index * 12;
            let tag = u16_at(tiff, entry)?;
            let gone = all || doomed(tag);
            if matches!(tag, EXIF_DIRECTORY | GPS_DIRECTORY | 0xA005) {
                directories.push((u32_at(tiff, entry + 8)? as usize, gone));
            }
            if !gone {
                kept.extend_from_slice(&tiff[entry..entry + 12]);
                continue;
            }
            let size = match u16_at(tiff, entry + 2)? {
                3 | 8 => 2,
                4 | 9 | 11 | 13 => 4,
                5 | 10 | 12 => 8,
                _ => 1,
            } * u32_at(tiff, entry + 4)? as usize;
            if size > 4 {
                let at = u32_at(tiff, entry + 8)? as usize;
                tiff.get_mut(at..at.saturating_add(size))
                    .ok_or(BAD)?
                    .fill(0);
            }
        }
        let remaining = (kept.len() / 12) as u16;
        if usize::from(remaining) == count {
            continue;
        }
        kept.extend_from_slice(&tiff[end - 4..end]);
        kept.resize(end - ifd - 2, 0);
        tiff[ifd..ifd + 2].copy_from_slice(&if little {
            remaining.to_le_bytes()
        } else {
            remaining.to_be_bytes()
        });
        tiff[ifd + 2..end].copy_from_slice(&kept);
    }
    Ok(())
}

fn blank_heif_exif(bytes: &mut [u8]) -> Result<(), String> {
    let blocks: Vec<usize> = memchr::memmem::find_iter(bytes, EXIF_HEADER)
        .map(|at| at + EXIF_HEADER.len())
        .filter(|&at| bytes[at..].starts_with(b"II*\0") || bytes[at..].starts_with(b"MM\0*"))
        .collect();
    for at in blocks {
        drop_tiff_tags(&mut bytes[at..], personal_tag)?;
    }
    Ok(())
}

/// Store the edited fields as XMP and remove what would shadow them, leaving
/// every other chunk, the camera's `eXIf` block included, as it was.
fn png_fields(bytes: &[u8], write: &ImageWrite, packet: &[u8]) -> Result<Vec<u8>, String> {
    let shadows: Vec<_> = write.fields.keys().map(|f| shadows(*f)).collect();
    let tags: Vec<u16> = shadows.iter().flat_map(|s| s.1.iter().copied()).collect();
    let (chunks, _) = png_chunks(bytes)?;
    let mut out = bytes[..8].to_vec();
    for chunk in chunks {
        let data = &bytes[chunk.data.clone()];
        if is_text(&chunk.kind) {
            let keyword = png_keyword(data);
            if keyword == XMP_KEYWORD || shadows.iter().any(|s| s.0 == keyword) {
                continue;
            }
        }
        if &chunk.kind == b"eXIf" {
            let mut exif = data.to_vec();
            drop_tiff_tags(&mut exif, |tag| tags.contains(&tag))?;
            out.extend(png_chunk(b"eXIf", &exif));
        } else {
            out.extend(&bytes[chunk.whole]);
        }
    }
    let text = [XMP_KEYWORD, &[0, 0, 0, 0, 0], packet].concat();
    before_pixels(&out, png_chunk(b"iTXt", &text))
}

/// A minimal `eXIf` chunk holding only the orientation, before the pixels.
fn with_png_orientation(bytes: &[u8], orientation: u8) -> Result<Vec<u8>, String> {
    let mut exif = b"MM\0*\0\0\0\x08\0\x01".to_vec();
    exif.extend([0x01, 0x12, 0, 3, 0, 0, 0, 1, 0, orientation, 0, 0]);
    exif.extend([0; 4]);
    before_pixels(bytes, png_chunk(b"eXIf", &exif))
}

/// Remove the EXIF and XMP chunks and clear their flags in `VP8X`.
fn strip_webp(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let mut body = b"WEBP".to_vec();
    for (kind, data) in webp_chunks(bytes)? {
        if matches!(&kind, b"EXIF" | b"XMP ") {
            continue;
        }
        let mut payload = bytes[data].to_vec();
        if &kind == b"VP8X"
            && let Some(flags) = payload.first_mut()
        {
            *flags &= !0b0000_1100;
        }
        body.extend(kind);
        body.extend((payload.len() as u32).to_le_bytes());
        body.extend(&payload);
        if payload.len() % 2 == 1 {
            body.push(0);
        }
    }
    let mut out = b"RIFF".to_vec();
    out.extend((body.len() as u32).to_le_bytes());
    out.extend(body);
    Ok(out)
}

/// Whether Strip All would delete pictures appended after the first one in a
/// JPEG, such as an HDR gain map or a depth map. Blocking.
pub fn strip_drops_images(path: &Path) -> bool {
    let jpeg = matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .and_then(|e| ImageKind::of(&e.to_ascii_lowercase())),
        Some(ImageKind::Jpeg)
    );
    jpeg && std::fs::metadata(path).is_ok_and(|m| m.len() <= IMAGE_BYTES)
        && std::fs::read(path).is_ok_and(|bytes| {
            jpeg_image(&bytes, 0).is_ok_and(|(_, end)| {
                memchr::memmem::find(&bytes[end..], &[0xFF, 0xD8, 0xFF]).is_some()
            })
        })
}

/// Overwrite `staged`, a copy of `source`, with the patched image.
pub(super) fn patch_image(
    source: &Path,
    staged: &Path,
    kind: ImageKind,
    patch: &MetadataPatch,
    writer: &dyn ImageMetadataWriter,
    stage: &JobStage,
) -> Result<(), String> {
    let failed = |e: std::io::Error| format!("Unable to write the image: {e}");
    let length = std::fs::metadata(source).map_err(failed)?.len();
    if length > IMAGE_BYTES {
        return Err("Too large to rewrite".into());
    }
    let original = std::fs::read(source).map_err(failed)?;
    let orientation = crate::media_transforms::exif_orientation(source);
    let mut write = ImageWrite {
        fields: patch.fields.clone(),
        ..Default::default()
    };
    let mut bytes = original;
    match patch.strip {
        Some(StripScope::GpsOnly) => {
            bytes = crate::image_location::remove_location(&bytes)?;
            write.drop_gps = true;
        }
        Some(StripScope::AllPersonal) => {
            let restore = (orientation != 1).then_some(orientation);
            match kind {
                ImageKind::Jpeg => {
                    let clean = crate::media_transforms::strip_jpeg_metadata_lossless(&bytes)?;
                    // Anything after the first image carries its own EXIF.
                    let (_, end) = jpeg_image(&clean, 0)?;
                    bytes = clean[..end].to_vec();
                    write.orientation = restore;
                }
                ImageKind::Png => {
                    bytes = without_png_chunks(&bytes, |kind, _| {
                        is_text(kind) || matches!(kind, b"eXIf" | b"tIME")
                    })?;
                    write.drop_all = true;
                    // The tag writer records orientation only in XMP.
                    if let Some(orientation) = restore {
                        bytes = with_png_orientation(&bytes, orientation)?;
                    }
                }
                ImageKind::WebP => {
                    if restore.is_some() {
                        return Err("This WebP is rotated by its EXIF data, which stripping would remove; convert it first".into());
                    }
                    bytes = strip_webp(&bytes)?;
                }
                // Orientation is not a personal tag, so it simply stays.
                ImageKind::Tiff => drop_tiff_tags(&mut bytes, personal_tag)?,
                // ImageIO removes the tags but carries camera maker notes
                // over, so they are blanked in the EXIF item first.
                ImageKind::Heic => {
                    blank_heif_exif(&mut bytes)?;
                    write.drop_all = true;
                }
            }
        }
        None => {}
    }
    // A removal alone needs no tag writer. PNG is cleared already, so only
    // fields set alongside the strip need one.
    let tags = !write.fields.is_empty()
        || (kind != ImageKind::Png && (write.drop_all || write.orientation.is_some()));
    if tags {
        let extension = source.extension().unwrap_or_default();
        let base = stage.file("base").with_extension(extension);
        // ImageIO keeps a TIFF's native tags over the ones it is given.
        if kind == ImageKind::Tiff {
            let tags: Vec<u16> = write
                .fields
                .keys()
                .flat_map(|f| shadows(*f).1.iter().copied())
                .collect();
            drop_tiff_tags(&mut bytes, |tag| tags.contains(&tag))?;
        }
        std::fs::write(&base, &bytes).map_err(failed)?;
        if kind == ImageKind::Png {
            let packet = writer.xmp_packet(&base, &write)?;
            std::fs::write(staged, png_fields(&bytes, &write, &packet)?).map_err(failed)?;
            check_fields(&writer.read(staged)?, &write)?;
        } else {
            let output = stage.file("written").with_extension(extension);
            writer.write(&base, &output, &write)?;
            std::fs::rename(&output, staged).map_err(failed)?;
        }
    } else {
        std::fs::write(staged, &bytes).map_err(failed)?;
    }
    if patch.strip.is_some() {
        let written = std::fs::read(staged).map_err(failed)?;
        if crate::image_location::position(&written).is_some() {
            return Err("Location data survived; nothing was saved".into());
        }
    }
    Ok(())
}

/// The values read back are the ones asked for.
pub(crate) fn check_fields(
    held: &BTreeMap<EditField, String>,
    write: &ImageWrite,
) -> Result<(), String> {
    let list = |text: &str, split: char| -> Vec<String> {
        text.split(split)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
            .collect()
    };
    for (field, edit) in &write.fields {
        let held = held.get(field);
        let matches = match edit {
            FieldEdit::Clear => held.is_none(),
            FieldEdit::Set(text) => held.is_some_and(|held| match field {
                // The writer may append a zone or fraction.
                EditField::DateTaken => {
                    date_taken(text).is_ok_and(|date| held.starts_with(&date.replacen('T', " ", 1)))
                }
                EditField::Author => list(held, ';') == list(text, ';'),
                EditField::Keywords => list(held, ',') == list(text, ','),
                _ => held == text,
            }),
        };
        if !matches {
            return Err("The change did not apply to this file; nothing was saved".into());
        }
    }
    Ok(())
}
