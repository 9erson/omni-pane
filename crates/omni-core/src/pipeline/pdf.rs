//! The merge fan-in: one PDF from images and PDFs, in order.

use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::Path;

use lopdf::{Document, ObjectId, Stream, dictionary};

use crate::convert::FormatId;
use crate::media_transforms::{
    SourceImageFormat, decode_native_image, decode_upright, exceeds_pixel_cap, exif_orientation,
    source_format_for, strip_jpeg_metadata_lossless,
};
use crate::pdf_assembly::{Assembly, Source};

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

/// What the sources have that the merged document will not.
pub(super) type Losses = BTreeSet<&'static str>;

pub(super) fn merge(
    inputs: &[&Path],
    staged: &Path,
    check: &dyn Fn() -> Result<(), String>,
) -> Result<Losses, String> {
    let (bytes, losses) = merged(inputs, check)?;
    let mut file = std::fs::File::create_new(staged).map_err(|e| e.to_string())?;
    file.write_all(&bytes).map_err(|e| e.to_string())?;
    Ok(losses)
}

/// The merged document in memory, for steps that follow the merge. Built by
/// the Merge command's page copier, so outlines and layer visibility survive.
pub(super) fn merged(
    inputs: &[&Path],
    check: &dyn Fn() -> Result<(), String>,
) -> Result<(Vec<u8>, Losses), String> {
    let mut assembly = Assembly::default();
    let mut losses = Losses::new();
    for input in inputs {
        check()?;
        let bytes = if is_pdf(input) {
            load(input)?;
            std::fs::read(input).map_err(|e| format!("Cannot read the PDF: {e}"))?
        } else {
            image_document(input)?
        };
        let source = Source::load(&bytes)?;
        losses.extend(source.losses());
        let pages: Vec<usize> = (0..source.page_count()).collect();
        assembly.append(&source, &pages, None)?;
    }
    Ok((assembly.finish()?, losses))
}

/// A one-page PDF holding the image.
fn image_document(path: &Path) -> Result<Vec<u8>, String> {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let page = image_page(&mut doc, path, pages_id)?;
    doc.objects.insert(
        pages_id,
        dictionary! { "Type" => "Pages", "Count" => 1, "Kids" => vec![page.into()] }.into(),
    );
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog);
    let mut out = Vec::new();
    doc.save_to(&mut out).map_err(|e| e.to_string())?;
    Ok(out)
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
