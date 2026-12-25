//! `Extract Embedded Images…` (#587): the `/XObject` `/Image` streams of a PDF
//! at their native resolution. `/DCTDecode` streams pass through untouched;
//! everything else is decoded to PNG, with `/SMask` alpha when present.

use std::collections::HashSet;
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};

use lopdf::{Dictionary, Document, Object, ObjectId, Stream};

use crate::jobs::{JobContext, JobItemOutcome, JobStage};

pub const PROTECTED: &str = "Protected PDF is view only";
pub const NO_IMAGES: &str = "No embedded images found on these pages";
pub const DEFAULT_MIN_DIMENSION: u32 = 16;
/// Decode limit per image.
const MAX_PIXELS: u64 = 100_000_000;

/// Load an unprotected PDF, refusing locked ones.
pub fn load_unprotected(bytes: &[u8]) -> Result<Document, String> {
    let doc = Document::load_mem(bytes).map_err(|e| {
        if bytes.windows(8).any(|w| w == b"/Encrypt") {
            PROTECTED.to_owned()
        } else {
            format!("Unable to read the PDF: {e}")
        }
    })?;
    if doc.is_encrypted() || doc.was_encrypted() || doc.encryption_state.is_some() {
        return Err(PROTECTED.into());
    }
    Ok(doc)
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub written: usize,
    pub duplicates: usize,
    pub small: usize,
    /// Images in encodings this build cannot decode.
    pub unsupported: usize,
}

impl Summary {
    pub fn message(&self) -> String {
        let mut text = format!("Extracted {} images", self.written);
        for (count, what) in [
            (self.duplicates, "duplicates skipped"),
            (self.small, "below the size limit skipped"),
            (self.unsupported, "in unsupported encodings skipped"),
        ] {
            if count > 0 {
                text.push_str(&format!(" · {count} {what}"));
            }
        }
        text
    }
}

pub struct Extracted {
    pub extension: &'static str,
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// Visit every distinct image on `pages` (zero-based; empty is all) in page
/// order. Images smaller than `min_dimension` on either side are skipped.
pub fn extract_images(
    doc: &Document,
    pages: &[u32],
    min_dimension: u32,
    check: &dyn Fn() -> Result<(), String>,
    sink: &mut dyn FnMut(Extracted) -> Result<(), String>,
) -> Result<Summary, String> {
    let all = doc.get_pages();
    let mut walk = Walk {
        doc,
        seen: HashSet::new(),
        hashes: HashSet::new(),
        summary: Summary::default(),
        min_dimension,
        check,
        sink,
    };
    for (number, page) in &all {
        if !pages.is_empty() && !pages.contains(&(number - 1)) {
            continue;
        }
        check()?;
        if let Some(resources) = inherited(doc, *page, b"Resources").and_then(as_dict(doc)) {
            walk.resources(resources, 0)?;
        }
    }
    Ok(walk.summary)
}

fn as_dict<'a>(doc: &'a Document) -> impl Fn(&'a Object) -> Option<&'a Dictionary> {
    |object| match doc.dereference(object).ok()?.1 {
        Object::Dictionary(dict) => Some(dict),
        Object::Stream(stream) => Some(&stream.dict),
        _ => None,
    }
}

/// A page attribute, looked up through the page tree.
pub(crate) fn inherited<'a>(doc: &'a Document, page: ObjectId, key: &[u8]) -> Option<&'a Object> {
    let mut id = page;
    for _ in 0..32 {
        let dict = doc.get_dictionary(id).ok()?;
        if let Ok(value) = dict.get(key) {
            return Some(value);
        }
        id = dict.get(b"Parent").and_then(Object::as_reference).ok()?;
    }
    None
}

struct Walk<'a, 'f> {
    doc: &'a Document,
    seen: HashSet<ObjectId>,
    hashes: HashSet<u64>,
    summary: Summary,
    min_dimension: u32,
    check: &'f dyn Fn() -> Result<(), String>,
    sink: &'f mut dyn FnMut(Extracted) -> Result<(), String>,
}

impl<'a> Walk<'a, '_> {
    fn resources(&mut self, resources: &'a Dictionary, depth: usize) -> Result<(), String> {
        let Some(objects) = resources.get(b"XObject").ok().and_then(as_dict(self.doc)) else {
            return Ok(());
        };
        for (_, entry) in objects.iter() {
            (self.check)()?;
            let Ok((id, Object::Stream(stream))) = self.doc.dereference(entry) else {
                continue;
            };
            let repeated = id.is_some_and(|id| !self.seen.insert(id));
            match stream.dict.get(b"Subtype").and_then(Object::as_name) {
                Ok(b"Image") if repeated => self.summary.duplicates += 1,
                Ok(b"Image") => self.image(stream)?,
                Ok(b"Form") if !repeated && depth < 16 => {
                    if let Some(inner) = stream
                        .dict
                        .get(b"Resources")
                        .ok()
                        .and_then(as_dict(self.doc))
                    {
                        self.resources(inner, depth + 1)?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn image(&mut self, stream: &'a Stream) -> Result<(), String> {
        let side = |key: &[u8]| number(self.doc, &stream.dict, key).unwrap_or(0).max(0) as u32;
        let (width, height) = (side(b"Width"), side(b"Height"));
        if width == 0 || height == 0 {
            return Ok(());
        }
        if width < self.min_dimension || height < self.min_dimension {
            self.summary.small += 1;
            return Ok(());
        }
        let mask = match stream.dict.get(b"SMask").map(|m| self.doc.dereference(m)) {
            Ok(Ok((_, Object::Stream(mask)))) => Some(mask),
            _ => None,
        };
        let mut hasher = DefaultHasher::new();
        (width, height, &stream.content).hash(&mut hasher);
        mask.map(|m| &m.content).hash(&mut hasher);
        if !self.hashes.insert(hasher.finish()) {
            self.summary.duplicates += 1;
            return Ok(());
        }
        match encode(self.doc, stream, mask, width, height) {
            Some((extension, bytes)) => {
                (self.sink)(Extracted {
                    extension,
                    bytes,
                    width,
                    height,
                })?;
                self.summary.written += 1;
            }
            None => self.summary.unsupported += 1,
        }
        Ok(())
    }
}

fn number(doc: &Document, dict: &Dictionary, key: &[u8]) -> Option<i64> {
    doc.dereference(dict.get(key).ok()?).ok()?.1.as_i64().ok()
}

fn filters(doc: &Document, dict: &Dictionary) -> Vec<Vec<u8>> {
    match dict.get(b"Filter").map(|f| doc.dereference(f)) {
        Ok(Ok((_, Object::Name(name)))) => vec![name.clone()],
        Ok(Ok((_, Object::Array(items)))) => items
            .iter()
            .filter_map(|item| item.as_name().ok().map(<[u8]>::to_vec))
            .collect(),
        _ => Vec::new(),
    }
}

/// The content with its transport filters removed, up to a final image codec,
/// which is returned by name.
fn unwrap_stream(
    doc: &Document,
    stream: &Stream,
    limit: usize,
) -> Option<(Vec<u8>, Option<Vec<u8>>)> {
    let mut names = filters(doc, &stream.dict);
    let codec = names
        .last()
        .filter(|n| matches!(n.as_slice(), b"DCTDecode" | b"DCT" | b"JPXDecode"))
        .cloned();
    if codec.is_some() {
        names.pop();
    }
    if names.is_empty() {
        return Some((stream.content.clone(), codec));
    }
    let mut prefix = stream.clone();
    prefix.dict.set(
        "Filter",
        Object::Array(names.into_iter().map(Object::Name).collect()),
    );
    Some((prefix.decompressed_content_with_limit(limit).ok()?, codec))
}

#[derive(Clone)]
enum Space {
    Gray,
    Rgb,
    Cmyk,
    Indexed(Box<Space>, Vec<u8>),
}

impl Space {
    fn components(&self) -> usize {
        match self {
            Self::Gray | Self::Indexed(..) => 1,
            Self::Rgb => 3,
            Self::Cmyk => 4,
        }
    }

    fn rgb(&self, v: &[u8]) -> [u8; 3] {
        match self {
            Self::Gray => [v[0]; 3],
            Self::Rgb => [v[0], v[1], v[2]],
            Self::Cmyk => {
                let ink = |c: u8| (u32::from(255 - c) * u32::from(255 - v[3]) / 255) as u8;
                [ink(v[0]), ink(v[1]), ink(v[2])]
            }
            Self::Indexed(base, table) => {
                let n = base.components();
                let at = usize::from(v[0]) * n;
                table
                    .get(at..at + n)
                    .map_or([0; 3], |entry| base.rgb(entry))
            }
        }
    }
}

fn color_space(doc: &Document, object: &Object, depth: usize) -> Option<Space> {
    if depth > 4 {
        return None;
    }
    match doc.dereference(object).ok()?.1 {
        Object::Name(name) => match name.as_slice() {
            b"DeviceGray" | b"CalGray" | b"G" => Some(Space::Gray),
            b"DeviceRGB" | b"CalRGB" | b"RGB" => Some(Space::Rgb),
            b"DeviceCMYK" | b"CMYK" => Some(Space::Cmyk),
            _ => None,
        },
        Object::Array(items) => match items.first()?.as_name().ok()? {
            b"CalGray" => Some(Space::Gray),
            b"CalRGB" => Some(Space::Rgb),
            b"ICCBased" => {
                let (_, Object::Stream(profile)) = doc.dereference(items.get(1)?).ok()? else {
                    return None;
                };
                match number(doc, &profile.dict, b"N")? {
                    1 => Some(Space::Gray),
                    3 => Some(Space::Rgb),
                    4 => Some(Space::Cmyk),
                    _ => None,
                }
            }
            b"Indexed" | b"I" => {
                let base = color_space(doc, items.get(1)?, depth + 1)?;
                let table = match doc.dereference(items.get(3)?).ok()?.1 {
                    Object::String(bytes, _) => bytes.clone(),
                    Object::Stream(s) => s.decompressed_content().unwrap_or(s.content.clone()),
                    _ => return None,
                };
                Some(Space::Indexed(Box::new(base), table))
            }
            _ => None,
        },
        _ => None,
    }
}

/// `/Decode` as per-component `(min, max)`, when present.
fn decode_array(doc: &Document, dict: &Dictionary) -> Option<Vec<(f32, f32)>> {
    let (_, Object::Array(items)) = doc.dereference(dict.get(b"Decode").ok()?).ok()? else {
        return None;
    };
    let values: Vec<f32> = items.iter().filter_map(|i| i.as_float().ok()).collect();
    Some(values.chunks_exact(2).map(|p| (p[0], p[1])).collect())
}

/// Samples of a `bits`-deep raster as one byte each, scaled to 0..=255 unless
/// they are palette indices.
fn samples(
    data: &[u8],
    (width, height): (u32, u32),
    components: usize,
    bits: u32,
    indexed: bool,
    decode: Option<&[(f32, f32)]>,
) -> Option<Vec<u8>> {
    let per_row = width as usize * components;
    let row = (per_row * bits as usize).div_ceil(8);
    if data.len() < row * height as usize {
        return None;
    }
    let max = (1u32 << bits) - 1;
    let mut out = Vec::with_capacity(per_row * height as usize);
    for line in data.chunks_exact(row).take(height as usize) {
        for i in 0..per_row {
            let raw = match bits {
                8 => u32::from(line[i]),
                16 => u32::from(u16::from_be_bytes([line[i * 2], line[i * 2 + 1]])),
                1 | 2 | 4 => {
                    let at = i * bits as usize;
                    u32::from(line[at / 8] >> (8 - bits as usize - at % 8)) & max
                }
                _ => return None,
            };
            out.push(if indexed {
                raw.min(255) as u8
            } else {
                let (lo, hi) = decode
                    .and_then(|d| d.get(i % components))
                    .copied()
                    .unwrap_or((0.0, 1.0));
                let value = lo + raw as f32 / max as f32 * (hi - lo);
                (value.clamp(0.0, 1.0) * 255.0).round() as u8
            });
        }
    }
    Some(out)
}

struct Raster {
    rgb: Vec<[u8; 3]>,
    gray: bool,
}

fn raster(doc: &Document, stream: &Stream, width: u32, height: u32) -> Option<Raster> {
    let pixels = u64::from(width) * u64::from(height);
    if pixels == 0 || pixels > MAX_PIXELS {
        return None;
    }
    let dict = &stream.dict;
    let stencil = matches!(dict.get(b"ImageMask"), Ok(Object::Boolean(true)));
    let bits = if stencil {
        1
    } else {
        number(doc, dict, b"BitsPerComponent").unwrap_or(8) as u32
    };
    let (data, codec) = unwrap_stream(doc, stream, pixels as usize * 8 + height as usize + 1024)?;
    match codec.as_deref() {
        Some(b"DCTDecode" | b"DCT") => {
            let image =
                image::load_from_memory_with_format(&data, image::ImageFormat::Jpeg).ok()?;
            if (image.width(), image.height()) != (width, height) {
                return None;
            }
            let gray = !image.color().has_color();
            let rgb = image.into_rgb8().pixels().map(|p| p.0).collect();
            Some(Raster { rgb, gray })
        }
        Some(_) => None,
        None => {
            let space = if stencil {
                Space::Gray
            } else {
                color_space(doc, dict.get(b"ColorSpace").ok()?, 0)?
            };
            let n = space.components();
            let decode = decode_array(doc, dict);
            let values = samples(
                &data,
                (width, height),
                n,
                bits,
                matches!(space, Space::Indexed(..)),
                decode.as_deref(),
            )?;
            Some(Raster {
                gray: matches!(space, Space::Gray),
                rgb: values.chunks_exact(n).map(|v| space.rgb(v)).collect(),
            })
        }
    }
}

fn encode(
    doc: &Document,
    stream: &Stream,
    mask: Option<&Stream>,
    width: u32,
    height: u32,
) -> Option<(&'static str, Vec<u8>)> {
    if mask.is_none() {
        let limit = stream.content.len().saturating_mul(64).max(1 << 20);
        match unwrap_stream(doc, stream, limit)? {
            (data, Some(codec)) if codec == b"JPXDecode" => return Some(("jp2", data)),
            (data, Some(_)) => return Some(("jpg", data)),
            _ => {}
        }
    }
    let image = raster(doc, stream, width, height)?;
    let stencil = matches!(stream.dict.get(b"ImageMask"), Ok(Object::Boolean(true)));
    // Samples of 0 paint a stencil, so they are the opaque ones.
    let alpha: Option<Vec<u8>> = if stencil {
        Some(image.rgb.iter().map(|p| 255 - p[0]).collect())
    } else if let Some(mask) = mask {
        let side = |key| number(doc, &mask.dict, key).unwrap_or(0).max(0) as u32;
        let (w, h) = (side(b"Width"), side(b"Height"));
        let soft = raster(doc, mask, w, h)?;
        let soft = image::GrayImage::from_raw(w, h, soft.rgb.iter().map(|p| p[0]).collect())?;
        let soft = if (w, h) == (width, height) {
            soft
        } else {
            image::imageops::resize(&soft, width, height, image::imageops::Triangle)
        };
        Some(soft.into_raw())
    } else {
        None
    };
    let (color, data): (image::ExtendedColorType, Vec<u8>) = match alpha {
        Some(alpha) => (
            image::ExtendedColorType::Rgba8,
            image
                .rgb
                .iter()
                .zip(alpha)
                .flat_map(|(p, a)| {
                    let [r, g, b] = if stencil { [0; 3] } else { *p };
                    [r, g, b, a]
                })
                .collect(),
        ),
        None if image.gray => (
            image::ExtendedColorType::L8,
            image.rgb.iter().map(|p| p[0]).collect(),
        ),
        None => (image::ExtendedColorType::Rgb8, image.rgb.concat()),
    };
    let mut out = Vec::new();
    image::ImageEncoder::write_image(
        image::codecs::png::PngEncoder::new(&mut out),
        &data,
        width,
        height,
        color,
    )
    .ok()?;
    Some(("png", out))
}

/// Extract into a new `<stem>-images/` folder beside `source`. Nothing is
/// published unless every image was written.
pub fn run(
    ctx: &JobContext,
    source: &Path,
    pages: &[u32],
    min_dimension: u32,
) -> Result<(), String> {
    let bytes = crate::pdf_compress::load_file(source)?;
    let doc = load_unprotected(&bytes)?;
    let stem = source
        .file_stem()
        .ok_or("Missing file name")?
        .to_string_lossy();
    let stage = JobStage::beside(source).map_err(|e| e.to_string())?;
    let inner = stage.path().join("out");
    fs::create_dir(&inner).map_err(|e| e.to_string())?;
    let mut names: Vec<PathBuf> = Vec::new();
    let summary = extract_images(&doc, pages, min_dimension, &|| ctx.check(), &mut |image| {
        let name = format!("image-{:03}.{}", names.len() + 1, image.extension);
        ctx.step(format!("Image {}", names.len() + 1));
        fs::write(inner.join(&name), image.bytes).map_err(|e| e.to_string())?;
        names.push(name.into());
        Ok(())
    })?;
    if names.is_empty() {
        return Err(if summary.small + summary.unsupported > 0 {
            format!("{NO_IMAGES} · {}", summary.message())
        } else {
            NO_IMAGES.into()
        });
    }
    ctx.check()?;
    let folder =
        crate::pdf_split::publish_folder(&inner, &source.with_file_name(format!("{stem}-images")))?;
    for name in names {
        let output = folder.join(name);
        ctx.record(JobItemOutcome::Written {
            source: source.to_path_buf(),
            bytes: fs::metadata(&output).map_or(0, |m| m.len()),
            output,
        });
    }
    ctx.completion_message(summary.message());
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests;
