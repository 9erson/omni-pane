//! An image-only PDF: one page per frame, sized by the image's resolution,
//! with the pixels stored losslessly, transparency as a soft mask and the
//! colour profile embedded.

use super::encode::{Frame, Tag};
use lopdf::{Document, Object, ObjectId, Stream, dictionary};
use std::io::Write;

/// The page dimension limit PDF viewers honor, in points.
const MAX_PAGE_POINTS: f64 = 14_400.0;

fn deflate(dict: lopdf::Dictionary, data: &[u8]) -> Result<Stream, String> {
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(data).map_err(|e| e.to_string())?;
    let mut stream = Stream::new(dict, encoder.finish().map_err(|e| e.to_string())?);
    stream.dict.set("Filter", "FlateDecode");
    stream.allows_compression = false;
    Ok(stream)
}

fn color_space(document: &mut Document, tag: &Tag) -> Result<Object, String> {
    let profile = tag
        .profile
        .clone()
        .or_else(crate::image_colorsync::srgb_icc_data);
    let Some(profile) = profile else {
        return Ok("DeviceRGB".into());
    };
    if !crate::image_color::IccProfile::parse(&profile).is_some_and(|p| p.is_rgb()) {
        return Err("Export needs an RGB colour profile".into());
    }
    let stream = deflate(
        dictionary! { "N" => 3, "Alternate" => "DeviceRGB" },
        &profile,
    )?;
    let id = document.add_object(stream);
    Ok(vec!["ICCBased".into(), id.into()].into())
}

fn image_object(document: &mut Document, frame: &Frame, space: Object) -> Result<ObjectId, String> {
    let (width, height) = frame.pixels.dimensions();
    let base = |space: Object| {
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => i64::from(width),
            "Height" => i64::from(height),
            "BitsPerComponent" => 8,
            "ColorSpace" => space,
        }
    };
    let color: Vec<u8> = frame
        .pixels
        .pixels()
        .flat_map(|p| [p[0], p[1], p[2]])
        .collect();
    let mut dict = base(space);
    if frame.pixels.pixels().any(|p| p[3] < 255) {
        let alpha: Vec<u8> = frame.pixels.pixels().map(|p| p[3]).collect();
        let mask = document.add_object(deflate(base("DeviceGray".into()), &alpha)?);
        dict.set("SMask", mask);
    }
    Ok(document.add_object(deflate(dict, &color)?))
}

pub(super) fn write(frames: &[Frame], tag: &Tag) -> Result<Vec<u8>, String> {
    let mut document = Document::with_version("1.7");
    let pages = document.new_object_id();
    let space = color_space(&mut document, tag)?;
    let dpi = f64::from(tag.dpi.unwrap_or(72).max(1));
    let mut kids: Vec<Object> = Vec::with_capacity(frames.len());
    for frame in frames {
        let (width, height) = frame.pixels.dimensions();
        let (w, h) = (
            f64::from(width) * 72.0 / dpi,
            f64::from(height) * 72.0 / dpi,
        );
        let shrink = (MAX_PAGE_POINTS / w.max(h)).min(1.0);
        let (w, h) = ((w * shrink) as f32, (h * shrink) as f32);
        let image = image_object(&mut document, frame, space.clone())?;
        let content = format!("q {w} 0 0 {h} 0 0 cm /Im Do Q");
        let content = document.add_object(Stream::new(dictionary! {}, content.into_bytes()));
        let page = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages,
            "MediaBox" => vec![0.into(), 0.into(), w.into(), h.into()],
            "Resources" => dictionary! { "XObject" => dictionary! { "Im" => image } },
            "Contents" => content,
        });
        kids.push(page.into());
    }
    let count = kids.len() as i64;
    document.objects.insert(
        pages,
        dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => count }.into(),
    );
    let catalog = document.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    document.trailer.set("Root", catalog);
    let mut bytes = Vec::new();
    document.save_to(&mut bytes).map_err(|e| e.to_string())?;
    Ok(bytes)
}
