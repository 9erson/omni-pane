//! The merge fan-in: one PDF from images and PDFs, in order.

use std::path::Path;

use lopdf::{Document, Object, ObjectId, Stream, dictionary};

use crate::convert::FormatId;
use crate::media_transforms::{
    SourceImageFormat, decode_native_image, decode_upright, exceeds_pixel_cap, exif_orientation,
    source_format_for, strip_jpeg_metadata_lossless,
};

/// Page attributes a page may inherit from its parents.
const INHERITED: [&[u8]; 4] = [b"Resources", b"MediaBox", b"CropBox", b"Rotate"];

fn is_pdf(path: &Path) -> bool {
    FormatId::from_path(path) == Some(FormatId::Pdf)
}

/// Whether `path` can join a merge, without building anything.
pub(super) fn check(path: &Path) -> Result<(), String> {
    let (w, h) = image::image_dimensions(path).unwrap_or_default();
    if is_pdf(path) {
        load(path).map(drop)
    } else if exceeds_pixel_cap(u64::from(w), u64::from(h)) {
        Err(crate::image_encode::TOO_LARGE.into())
    } else if source_format_for(path).is_some_and(SourceImageFormat::is_native_decode_only) {
        decode_native_image(path, None).map(drop)
    } else {
        image::ImageReader::open(path)
            .and_then(|r| r.with_guessed_format())
            .map_err(|e| e.to_string())?
            .decode()
            .map(drop)
            .map_err(|e| format!("Cannot read the image: {e}"))
    }
}

fn load(path: &Path) -> Result<Document, String> {
    let doc = Document::load(path).map_err(|e| format!("Cannot read the PDF: {e}"))?;
    if doc.is_encrypted() || doc.was_encrypted() {
        return Err("Password-protected PDFs cannot be merged".into());
    }
    if doc.get_pages().is_empty() {
        return Err("The PDF has no pages".into());
    }
    Ok(doc)
}

pub(super) fn merge(
    inputs: &[&Path],
    staged: &Path,
    check: &dyn Fn() -> Result<(), String>,
) -> Result<(), String> {
    let mut merged = build(inputs, check)?;
    let mut file = std::fs::File::create_new(staged).map_err(|e| e.to_string())?;
    merged.save_to(&mut file).map_err(|e| e.to_string())
}

fn build(inputs: &[&Path], check: &dyn Fn() -> Result<(), String>) -> Result<Document, String> {
    let mut merged = Document::with_version("1.7");
    let pages_id = merged.new_object_id();
    let mut kids: Vec<Object> = Vec::new();
    for input in inputs {
        check()?;
        if is_pdf(input) {
            append_pdf(&mut merged, load(input)?, pages_id, &mut kids)?;
        } else {
            kids.push(image_page(&mut merged, input, pages_id)?.into());
        }
    }
    let count = i64::try_from(kids.len()).map_err(|e| e.to_string())?;
    merged.objects.insert(
        pages_id,
        dictionary! { "Type" => "Pages", "Count" => count, "Kids" => kids }.into(),
    );
    let catalog = merged.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    merged.trailer.set("Root", catalog);
    merged.prune_objects();
    merged.compress();
    Ok(merged)
}

/// The merged document in memory, for steps that follow the merge.
pub(super) fn merged(
    inputs: &[&Path],
    check: &dyn Fn() -> Result<(), String>,
) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    build(inputs, check)?
        .save_to(&mut out)
        .map_err(|e| e.to_string())?;
    Ok(out)
}

fn append_pdf(
    merged: &mut Document,
    mut doc: Document,
    pages_id: ObjectId,
    kids: &mut Vec<Object>,
) -> Result<(), String> {
    doc.renumber_objects_with(merged.max_id + 1);
    let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
    for &page in &pages {
        let mut inherited = Vec::new();
        for key in INHERITED {
            let mut node = page;
            // Bounded against a cyclic page tree.
            for _ in 0..64 {
                let Ok(dict) = doc.get_dictionary(node) else {
                    break;
                };
                if let Ok(value) = dict.get(key) {
                    inherited.push((key, value.clone()));
                    break;
                }
                match dict.get(b"Parent").and_then(Object::as_reference) {
                    Ok(parent) => node = parent,
                    Err(_) => break,
                }
            }
        }
        let dict = doc
            .get_object_mut(page)
            .and_then(Object::as_dict_mut)
            .map_err(|e| format!("Cannot read a PDF page: {e}"))?;
        for (key, value) in inherited {
            dict.set(key, value);
        }
        dict.set("Parent", pages_id);
        kids.push(page.into());
    }
    merged.max_id = doc.max_id;
    merged.objects.extend(doc.objects);
    Ok(())
}

/// One page the size of the image. An upright JPEG is embedded as is, minus
/// its metadata; everything else is stored losslessly.
fn image_page(doc: &mut Document, path: &Path, pages_id: ObjectId) -> Result<ObjectId, String> {
    let format = source_format_for(path);
    let jpeg = (format == Some(SourceImageFormat::Jpeg) && exif_orientation(path) == 1)
        .then(|| -> Option<(u32, u32, &str, Vec<u8>)> {
            use image::ImageDecoder as _;
            let bytes = std::fs::read(path).ok()?;
            let decoder =
                image::codecs::jpeg::JpegDecoder::new(std::io::Cursor::new(&bytes)).ok()?;
            let space = match decoder.original_color_type() {
                image::ExtendedColorType::L8 => "DeviceGray",
                image::ExtendedColorType::Rgb8 => "DeviceRGB",
                _ => return None,
            };
            let (w, h) = decoder.dimensions();
            let (clean, _) = strip_jpeg_metadata_lossless(&bytes).ok()?;
            Some((w, h, space, clean))
        })
        .flatten();
    let (width, height, image) = match jpeg {
        Some((w, h, space, bytes)) => {
            let dict = image_dictionary(w, h, space, Some("DCTDecode"));
            (w, h, Stream::new(dict, bytes).with_compression(false))
        }
        None => {
            let rgba = if format.is_some_and(SourceImageFormat::is_native_decode_only) {
                decode_native_image(path, None)?.into_rgba8()
            } else {
                let (w, h) = image::image_dimensions(path).unwrap_or_default();
                if exceeds_pixel_cap(u64::from(w), u64::from(h)) {
                    return Err(crate::image_encode::TOO_LARGE.into());
                }
                decode_upright(path)?
            };
            let (w, h) = rgba.dimensions();
            let rgb = crate::image_export::flatten(rgba, [255, 255, 255]);
            let pixels: Vec<u8> = rgb.pixels().flat_map(|p| [p[0], p[1], p[2]]).collect();
            let mut stream = Stream::new(image_dictionary(w, h, "DeviceRGB", None), pixels);
            stream.compress().map_err(|e| e.to_string())?;
            (w, h, stream)
        }
    };
    let image = doc.add_object(image);
    let content = format!("q {width} 0 0 {height} 0 0 cm /Im0 Do Q");
    let content = doc.add_object(Stream::new(dictionary! {}, content.into_bytes()));
    Ok(doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), width.into(), height.into()],
        "Resources" => dictionary! { "XObject" => dictionary! { "Im0" => image } },
        "Contents" => content,
    }))
}

fn image_dictionary(
    width: u32,
    height: u32,
    space: &str,
    filter: Option<&str>,
) -> lopdf::Dictionary {
    let mut dict = dictionary! {
        "Type" => "XObject",
        "Subtype" => "Image",
        "Width" => width,
        "Height" => height,
        "BitsPerComponent" => 8,
        "ColorSpace" => space,
    };
    if let Some(filter) = filter {
        dict.set("Filter", filter);
    }
    dict
}
