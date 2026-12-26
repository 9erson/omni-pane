//! Cross-platform PDF compression (#582): drop unused objects, merge identical
//! streams, recompress images that are larger than they need to be, and pack
//! the rest into object streams. Pages are never rasterized, so text, vector
//! art, links and bookmarks survive. An image is only replaced when the new
//! bytes are smaller, and the whole file is only rewritten when that helps.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;
use std::path::Path;

use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, ExtendedColorType, ImageEncoder, imageops::FilterType};
use lopdf::content::Content;
use lopdf::{Dictionary, Document, Object, ObjectId, SaveOptions, Stream};

use crate::convert::{OptionValue, OptionValues};
use crate::media_transforms::MAX_INPUT_PIXELS;

/// Larger inputs are refused: the whole document is rewritten in memory.
pub const MAX_BYTES: u64 = 512 * 1024 * 1024;
const PROTECTED: &str = "Protected PDF · it can't be compressed without removing its security";
const UNREADABLE: &str = "Cannot read this PDF · try Repair PDF";
/// How deep Form XObjects are followed when measuring placed images.
const MAX_DEPTH: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preset {
    Extreme,
    Recommended,
    Less,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    /// Images placed at a higher resolution than this are downsampled.
    pub dpi: u32,
    pub quality: u8,
    pub grayscale: bool,
    /// Drop `/Info`, XMP and editor leftovers.
    pub strip_metadata: bool,
    pub strip_thumbnails: bool,
}

impl Preset {
    pub const fn settings(self) -> Settings {
        let (dpi, quality, strip_thumbnails) = match self {
            Preset::Extreme => (72, 50, true),
            Preset::Recommended => (150, 75, false),
            Preset::Less => (300, 88, false),
        };
        Settings {
            dpi,
            quality,
            grayscale: false,
            strip_metadata: false,
            strip_thumbnails,
        }
    }
}

impl Settings {
    /// From the conversion sheet's `preset`, `dpi`, `jpeg_quality`,
    /// `grayscale` and `strip_metadata` fields. The last four only count for
    /// the custom preset.
    pub fn from_values(values: &OptionValues) -> Self {
        let text = match values.get("preset") {
            Some(OptionValue::Choice(v) | OptionValue::Text(v)) => v.as_str(),
            _ => "recommended",
        };
        match text {
            "extreme" => Preset::Extreme.settings(),
            "less" => Preset::Less.settings(),
            "custom" => {
                let int = |key, default: i64| match values.get(key) {
                    Some(OptionValue::Int(v)) => *v,
                    _ => default,
                };
                let flag = |key| matches!(values.get(key), Some(OptionValue::Bool(true)));
                Settings {
                    dpi: int("dpi", 150).clamp(36, 600) as u32,
                    quality: int("jpeg_quality", 75).clamp(20, 95) as u8,
                    grayscale: flag("grayscale"),
                    strip_metadata: flag("strip_metadata"),
                    strip_thumbnails: flag("strip_metadata"),
                }
            }
            _ => Preset::Recommended.settings(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Compressed {
    pub bytes: Vec<u8>,
    /// False when nothing got smaller and `bytes` is the input unchanged.
    pub reduced: bool,
}

/// The whole file, within the size compression accepts.
pub fn load_file(path: &Path) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(MAX_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|e| format!("Unable to read the PDF: {e}"))?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("PDF exceeds the 512 MiB compression limit".into());
    }
    Ok(bytes)
}

/// Whether `Compress Selected PDFs…` applies (#607): two or more regular
/// files, every one a PDF.
pub fn selection_applicable(paths: &[std::path::PathBuf]) -> bool {
    paths.len() >= 2
        && paths.iter().all(|path| {
            path.extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
                && path.is_file()
        })
}

fn protected(doc: &Document) -> bool {
    doc.is_encrypted() || doc.was_encrypted() || doc.encryption_state.is_some()
}

/// `progress` takes 0..1 and returns an error to cancel.
pub fn compress(
    input: &[u8],
    settings: &Settings,
    progress: &mut dyn FnMut(f32) -> Result<(), String>,
) -> Result<Compressed, String> {
    progress(0.0)?;
    let mut doc = Document::load_mem(input).map_err(|e| match e {
        lopdf::Error::InvalidPassword | lopdf::Error::Decryption(_) => PROTECTED,
        _ => UNREADABLE,
    })?;
    if protected(&doc) {
        return Err(PROTECTED.into());
    }
    let pages = doc.get_pages().len();
    if pages == 0 {
        return Err(UNREADABLE.into());
    }
    strip(&mut doc, settings);
    // Object and cross-reference streams are rebuilt on save.
    doc.objects.retain(|_, object| {
        !object
            .type_name()
            .is_ok_and(|name| matches!(name, b"ObjStm" | b"XRef"))
    });
    doc.prune_objects();
    deduplicate(&mut doc);
    progress(0.1)?;

    let placed = placed_sizes(&doc);
    let images: Vec<ObjectId> = image_ids(&doc);
    let replacements: Vec<(ObjectId, Stream)> = if images.len() >= 2 {
        let workers = std::thread::available_parallelism()
            .map_or(4, |n| n.get())
            .min(images.len())
            .max(1);
        let chunk_size = images.len().div_ceil(workers).max(1);
        let doc_ref = &doc;
        let placed_ref = &placed;
        let chunks: Vec<Result<Vec<(ObjectId, Stream)>, String>> = std::thread::scope(|scope| {
            let handles: Vec<_> = images
                .chunks(chunk_size)
                .map(|chunk| {
                    scope.spawn(move || -> Result<Vec<(ObjectId, Stream)>, String> {
                        Ok(chunk
                            .iter()
                            .filter_map(|&id| {
                                let Object::Stream(stream) = doc_ref.objects.get(&id)? else {
                                    return None;
                                };
                                recompress(doc_ref, stream, placed_ref.get(&id).copied(), settings)
                                    .map(|replacement| (id, replacement))
                            })
                            .collect())
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| {
                    h.join()
                        .unwrap_or_else(|_| Err("PDF compression worker panicked".into()))
                })
                .collect()
        });
        let mut collected = Vec::new();
        for chunk in chunks {
            collected.extend(chunk?);
        }
        collected
    } else {
        let count = images.len().max(1) as f32;
        let mut collected = Vec::with_capacity(images.len());
        for (index, id) in images.into_iter().enumerate() {
            progress(0.1 + 0.8 * index as f32 / count)?;
            if let Some(Object::Stream(stream)) = doc.objects.get(&id)
                && let Some(replacement) =
                    recompress(&doc, stream, placed.get(&id).copied(), settings)
            {
                collected.push((id, replacement));
            }
        }
        collected
    };
    for (id, stream) in replacements {
        doc.objects.insert(id, Object::Stream(stream));
    }
    progress(0.9)?;

    for object in doc.objects.values_mut() {
        if let Object::Stream(stream) = object
            && stream.allows_compression
            && !stream.dict.has_type(b"Metadata")
        {
            // Failing to shrink one stream leaves it as it was.
            let _ = stream.compress();
        }
    }
    doc.prune_objects();
    doc.renumber_objects();
    if doc.get_pages().len() != pages {
        return Err("Could not verify the compressed PDF · nothing was written".into());
    }
    for key in [
        "Prev",
        "XRefStm",
        "Type",
        "W",
        "Index",
        "Length",
        "Filter",
        "DecodeParms",
    ] {
        doc.trailer.remove(key.as_bytes());
    }
    let mut out = Vec::with_capacity(input.len());
    let options = SaveOptions {
        use_object_streams: true,
        use_xref_streams: true,
        ..Default::default()
    };
    doc.save_with_options(&mut out, options)
        .map_err(|e| format!("Unable to write the compressed PDF: {e}"))?;
    if !out.starts_with(b"%PDF-") {
        return Err("Could not verify the compressed PDF · nothing was written".into());
    }
    progress(1.0)?;
    // A requested metadata strip is delivered even if it saves nothing.
    let reduced = out.len() < input.len();
    Ok(if reduced || settings.strip_metadata {
        Compressed {
            bytes: out,
            reduced,
        }
    } else {
        Compressed {
            bytes: input.to_vec(),
            reduced: false,
        }
    })
}

fn strip(doc: &mut Document, settings: &Settings) {
    if !settings.strip_metadata && !settings.strip_thumbnails {
        return;
    }
    if settings.strip_metadata {
        doc.trailer.remove(b"Info");
    }
    for object in doc.objects.values_mut() {
        let dict = match object {
            Object::Dictionary(dict) => dict,
            Object::Stream(stream) => &mut stream.dict,
            _ => continue,
        };
        dict.remove(b"Thumb");
        dict.remove(b"PieceInfo");
        if settings.strip_metadata {
            dict.remove(b"Metadata");
        }
    }
}

fn remap(object: &mut Object, map: &HashMap<ObjectId, ObjectId>) {
    match object {
        Object::Reference(id) => {
            if let Some(kept) = map.get(id) {
                *id = *kept;
            }
        }
        Object::Array(items) => items.iter_mut().for_each(|item| remap(item, map)),
        Object::Dictionary(dict) => dict.iter_mut().for_each(|(_, item)| remap(item, map)),
        Object::Stream(stream) => stream
            .dict
            .iter_mut()
            .for_each(|(_, item)| remap(item, map)),
        _ => {}
    }
}

/// Point every reference to a repeated stream at one copy. Runs until stable,
/// so two images with equal but separate soft masks merge too.
fn deduplicate(doc: &mut Document) {
    loop {
        let mut seen: HashMap<(String, &[u8]), ObjectId> = HashMap::new();
        let mut map = HashMap::new();
        for (id, object) in &doc.objects {
            let Object::Stream(stream) = object else {
                continue;
            };
            use std::fmt::Write as _;
            let mut dict_key = String::new();
            for (k, v) in stream.dict.iter() {
                if k.as_slice() == b"Length" {
                    continue;
                }
                let _ = write!(dict_key, "{k:?}={v:?};");
            }
            match seen.entry((dict_key, &stream.content)) {
                std::collections::hash_map::Entry::Occupied(kept) => {
                    map.insert(*id, *kept.get());
                }
                std::collections::hash_map::Entry::Vacant(slot) => {
                    slot.insert(*id);
                }
            }
        }
        drop(seen);
        if map.is_empty() {
            return;
        }
        doc.objects.retain(|id, _| !map.contains_key(id));
        doc.objects
            .values_mut()
            .for_each(|object| remap(object, &map));
        doc.trailer
            .iter_mut()
            .for_each(|(_, object)| remap(object, &map));
    }
}

fn is_image(stream: &Stream) -> bool {
    stream
        .dict
        .get(b"Subtype")
        .and_then(Object::as_name)
        .is_ok_and(|name| name == b"Image")
}

/// Every image that is not some other image's soft mask: recompressing alpha
/// lossily leaves halos.
fn image_ids(doc: &Document) -> Vec<ObjectId> {
    let images = || {
        doc.objects.iter().filter_map(|(id, o)| match o {
            Object::Stream(s) if is_image(s) => Some((*id, s)),
            _ => None,
        })
    };
    let masks: HashSet<ObjectId> = images()
        .flat_map(|(_, s)| [s.dict.get(b"SMask"), s.dict.get(b"Mask")])
        .filter_map(|entry| entry.ok()?.as_reference().ok())
        .collect();
    images()
        .map(|(id, _)| id)
        .filter(|id| !masks.contains(id))
        .collect()
}

fn resolve<'a>(doc: &'a Document, object: &'a Object) -> Option<&'a Object> {
    Some(doc.dereference(object).ok()?.1)
}

fn sub_dict<'a>(doc: &'a Document, dict: &'a Dictionary, key: &[u8]) -> Option<&'a Dictionary> {
    resolve(doc, dict.get(key).ok()?)?.as_dict().ok()
}

fn number(object: &Object) -> Option<f32> {
    match object {
        Object::Integer(v) => Some(*v as f32),
        Object::Real(v) => Some(*v as f32),
        _ => None,
    }
}

type Matrix = [f32; 6];

fn concat(m: Matrix, ctm: Matrix) -> Matrix {
    [
        m[0] * ctm[0] + m[1] * ctm[2],
        m[0] * ctm[1] + m[1] * ctm[3],
        m[2] * ctm[0] + m[3] * ctm[2],
        m[2] * ctm[1] + m[3] * ctm[3],
        m[4] * ctm[0] + m[5] * ctm[2] + ctm[4],
        m[4] * ctm[1] + m[5] * ctm[3] + ctm[5],
    ]
}

fn matrix(values: &[Object]) -> Option<Matrix> {
    let v: Vec<f32> = values.iter().filter_map(number).collect();
    v.try_into().ok()
}

/// The largest size, in points, at which each image XObject is drawn.
fn placed_sizes(doc: &Document) -> BTreeMap<ObjectId, (f32, f32)> {
    let mut placed = BTreeMap::new();
    let mut budget = 20_000usize;
    for page in doc.get_pages().into_values() {
        // Resources are inherited from ancestors in the page tree.
        let mut node = doc.get_dictionary(page).ok();
        let mut resources = None;
        for _ in 0..32 {
            let Some(dict) = node else { break };
            resources = sub_dict(doc, dict, b"Resources");
            if resources.is_some() {
                break;
            }
            node = sub_dict(doc, dict, b"Parent");
        }
        let Some(resources) = resources else {
            continue;
        };
        let content = doc.get_page_content(page);
        walk(
            doc,
            &content,
            resources,
            [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            0,
            &mut budget,
            &mut placed,
        );
    }
    placed
}

fn walk(
    doc: &Document,
    content: &[u8],
    resources: &Dictionary,
    mut ctm: Matrix,
    depth: usize,
    budget: &mut usize,
    placed: &mut BTreeMap<ObjectId, (f32, f32)>,
) {
    let Ok(content) = Content::decode(content) else {
        return;
    };
    let xobjects = sub_dict(doc, resources, b"XObject");
    let mut stack = Vec::new();
    for operation in content.operations {
        match operation.operator.as_str() {
            "q" => stack.push(ctm),
            "Q" => ctm = stack.pop().unwrap_or(ctm),
            "cm" => {
                if let Some(m) = matrix(&operation.operands) {
                    ctm = concat(m, ctm);
                }
            }
            "Do" => {
                let Some(id) = operation
                    .operands
                    .first()
                    .and_then(|o| o.as_name().ok())
                    .and_then(|name| xobjects?.get(name).ok()?.as_reference().ok())
                else {
                    continue;
                };
                let Ok(Object::Stream(stream)) = doc.get_object(id) else {
                    continue;
                };
                if is_image(stream) {
                    let size = (ctm[0].hypot(ctm[1]), ctm[2].hypot(ctm[3]));
                    let entry = placed.entry(id).or_insert(size);
                    *entry = (entry.0.max(size.0), entry.1.max(size.1));
                } else if depth < MAX_DEPTH && *budget > 0 {
                    *budget -= 1;
                    let inner = stream
                        .dict
                        .get(b"Matrix")
                        .ok()
                        .and_then(|m| matrix(resolve(doc, m)?.as_array().ok()?))
                        .map_or(ctm, |m| concat(m, ctm));
                    let own = sub_dict(doc, &stream.dict, b"Resources").unwrap_or(resources);
                    if let Ok(data) = stream.decompressed_content_with_limit(16 << 20) {
                        walk(doc, &data, own, inner, depth + 1, budget, placed);
                    }
                }
            }
            _ => {}
        }
    }
}

/// 1 or 3 for the color spaces whose samples can be resampled and re-encoded
/// as they are. CMYK, indexed, Lab and separation images are left alone.
fn channels(doc: &Document, space: &Object) -> Option<u8> {
    match resolve(doc, space)? {
        Object::Name(name) => match name.as_slice() {
            b"DeviceRGB" => Some(3),
            b"DeviceGray" => Some(1),
            _ => None,
        },
        Object::Array(items) if items.first()?.as_name().ok()? == b"ICCBased" => {
            let profile = resolve(doc, items.get(1)?)?.as_stream().ok()?;
            match profile.dict.get(b"N").ok()?.as_i64().ok()? {
                3 => Some(3),
                1 => Some(1),
                _ => None,
            }
        }
        _ => None,
    }
}

fn decode_image(
    doc: &Document,
    stream: &Stream,
    width: u32,
    height: u32,
    channels: u8,
) -> Option<DynamicImage> {
    let filters: Vec<&[u8]> = match stream.dict.get(b"Filter") {
        Ok(filter) => match resolve(doc, filter)? {
            Object::Name(name) => vec![name],
            Object::Array(items) => items
                .iter()
                .map(|o| o.as_name().ok())
                .collect::<Option<_>>()?,
            _ => return None,
        },
        Err(_) => Vec::new(),
    };
    let jpeg = |data: &[u8]| {
        let mut reader =
            image::ImageReader::with_format(std::io::Cursor::new(data), image::ImageFormat::Jpeg);
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(width);
        limits.max_image_height = Some(height);
        reader.limits(limits);
        let image = reader.decode().ok()?;
        (image.color().channel_count() == channels).then_some(image)
    };
    match filters.as_slice() {
        [b"DCTDecode"] => jpeg(&stream.content),
        [b"FlateDecode", b"DCTDecode"] => {
            let mut inner = Vec::new();
            flate2::read::ZlibDecoder::new(&stream.content[..])
                .take(MAX_BYTES)
                .read_to_end(&mut inner)
                .ok()?;
            jpeg(&inner)
        }
        [] | [b"FlateDecode"] => {
            let size = width as usize * height as usize * channels as usize;
            // Room for one predictor byte per row.
            let mut data = stream
                .decompressed_content_with_limit(size + height as usize)
                .ok()?;
            if data.len() < size {
                return None;
            }
            data.truncate(size);
            match channels {
                1 => image::GrayImage::from_raw(width, height, data).map(DynamicImage::ImageLuma8),
                _ => image::RgbImage::from_raw(width, height, data).map(DynamicImage::ImageRgb8),
            }
        }
        _ => None,
    }
}

/// A smaller stand-in for one image, or `None` to keep it.
fn recompress(
    doc: &Document,
    stream: &Stream,
    placed: Option<(f32, f32)>,
    settings: &Settings,
) -> Option<Stream> {
    let dict = &stream.dict;
    let int = |key: &[u8]| resolve(doc, dict.get(key).ok()?)?.as_i64().ok();
    let width = u32::try_from(int(b"Width")?).ok()?;
    let height = u32::try_from(int(b"Height")?).ok()?;
    let pixels = u64::from(width) * u64::from(height);
    // Stencil masks, color-key masks, remapped samples and pre-blended mattes
    // would all change meaning under a lossy re-encode.
    let unsafe_entry = pixels == 0
        || pixels > MAX_INPUT_PIXELS
        || int(b"BitsPerComponent") != Some(8)
        || dict
            .get(b"ImageMask")
            .and_then(Object::as_bool)
            .unwrap_or(false)
        || dict.has(b"Decode")
        || dict.get(b"Mask").is_ok_and(|m| m.as_reference().is_err())
        || sub_stream_has_matte(doc, dict);
    if unsafe_entry {
        return None;
    }
    let channels = channels(doc, dict.get(b"ColorSpace").ok()?)?;
    let image = decode_image(doc, stream, width, height, channels)?;

    let dpi = settings.dpi as f32;
    let scale = match placed {
        Some((w, h)) if w > 0.0 && h > 0.0 => {
            (w / 72.0 * dpi / width as f32).max(h / 72.0 * dpi / height as f32)
        }
        // Drawn by a pattern or annotation: cap the long side at an A4 page's.
        _ => dpi * 11.7 / width.max(height) as f32,
    };
    // Resampling for a few percent only blurs.
    let image = if scale < 0.95 {
        let size = |v: u32| ((v as f32 * scale).round() as u32).clamp(1, v);
        image.resize_exact(size(width), size(height), FilterType::Triangle)
    } else {
        image
    };
    let gray = channels == 1 || settings.grayscale;
    let image = if gray {
        DynamicImage::ImageLuma8(image.into_luma8())
    } else {
        DynamicImage::ImageRgb8(image.into_rgb8())
    };
    let mut content = Vec::new();
    JpegEncoder::new_with_quality(&mut content, settings.quality)
        .write_image(
            image.as_bytes(),
            image.width(),
            image.height(),
            if gray {
                ExtendedColorType::L8
            } else {
                ExtendedColorType::Rgb8
            },
        )
        .ok()?;
    if content.len() >= stream.content.len() {
        return None;
    }
    let mut dict = dict.clone();
    dict.remove(b"DecodeParms");
    dict.set("Width", i64::from(image.width()));
    dict.set("Height", i64::from(image.height()));
    dict.set("Filter", Object::Name(b"DCTDecode".to_vec()));
    if gray && channels != 1 {
        dict.set("ColorSpace", Object::Name(b"DeviceGray".to_vec()));
    }
    Some(Stream::new(dict, content).with_compression(false))
}

fn sub_stream_has_matte(doc: &Document, dict: &Dictionary) -> bool {
    dict.get(b"SMask")
        .ok()
        .and_then(|m| resolve(doc, m))
        .and_then(|m| m.as_stream().ok())
        .is_some_and(|m| m.dict.has(b"Matte"))
}

#[cfg(test)]
pub(crate) mod tests;
