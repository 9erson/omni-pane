//! Image XObjects: JPEG bytes pass through untouched, PNG alpha becomes an
//! `/SMask`.

use std::path::Path;

use lopdf::{Document, Object, ObjectId, Stream, dictionary};

/// Pixel size and component count from a JPEG's frame header.
fn jpeg_frame(bytes: &[u8]) -> Option<(u32, u32, u8)> {
    let mut at = 2;
    while at + 4 <= bytes.len() {
        if bytes[at] != 0xFF {
            return None;
        }
        let marker = bytes[at + 1];
        if marker == 0xFF {
            at += 1;
            continue;
        }
        let length = usize::from(u16::from_be_bytes([bytes[at + 2], bytes[at + 3]]));
        if matches!(marker, 0xC0..=0xCF) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
            let frame = bytes.get(at + 4..at + 10)?;
            let height = u16::from_be_bytes([frame[1], frame[2]]);
            let width = u16::from_be_bytes([frame[3], frame[4]]);
            return Some((width.into(), height.into(), frame[5]));
        }
        at += 2 + length;
    }
    None
}

/// The XObject for the file at `path`, with its pixel size.
pub fn embed(doc: &mut Document, path: &Path) -> Result<(ObjectId, (u32, u32)), String> {
    let bytes = std::fs::read(path).map_err(|_| format!("Cannot read {}", path.display()))?;
    let image = |width: u32, height: u32, space: &str| {
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => i64::from(width),
            "Height" => i64::from(height),
            "ColorSpace" => space,
            "BitsPerComponent" => 8,
        }
    };
    if bytes.starts_with(&[0xFF, 0xD8]) {
        let (width, height, components) = jpeg_frame(&bytes).ok_or("The JPEG image is damaged")?;
        let space = match components {
            1 => "DeviceGray",
            3 => "DeviceRGB",
            4 => "DeviceCMYK",
            _ => return Err("Unsupported JPEG image".into()),
        };
        let mut dict = image(width, height, space);
        dict.set("Filter", "DCTDecode");
        // Adobe CMYK JPEGs store inverted values.
        if components == 4 && bytes.windows(5).any(|w| w == b"Adobe") {
            let decode: Vec<Object> = (0..8).map(|i| Object::Integer(1 - i % 2)).collect();
            dict.set("Decode", decode);
        }
        let id = doc.add_object(Stream::new(dict, bytes).with_compression(false));
        return Ok((id, (width, height)));
    }
    if !bytes.starts_with(b"\x89PNG") {
        return Err("Watermark images are PNG or JPEG".into());
    }
    let (w, h) = ::image::image_dimensions(path).map_err(|_| "The PNG image is damaged")?;
    if crate::media_transforms::exceeds_pixel_cap(w.into(), h.into()) {
        return Err(crate::image_encode::TOO_LARGE.into());
    }
    let pixels = ::image::load_from_memory(&bytes)
        .map_err(|_| "The PNG image is damaged")?
        .into_rgba8();
    let (width, height) = pixels.dimensions();
    let color: Vec<u8> = pixels.pixels().flat_map(|p| [p[0], p[1], p[2]]).collect();
    let alpha: Vec<u8> = pixels.pixels().map(|p| p[3]).collect();
    let mut dict = image(width, height, "DeviceRGB");
    if alpha.iter().any(|&a| a < 255) {
        let mut mask = Stream::new(image(width, height, "DeviceGray"), alpha);
        let _ = mask.compress();
        dict.set("SMask", doc.add_object(mask));
    }
    let mut stream = Stream::new(dict, color);
    let _ = stream.compress();
    Ok((doc.add_object(stream), (width, height)))
}
