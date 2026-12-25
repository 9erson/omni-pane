//! Small bounded decoders for the bitmaps neither ImageIO nor the `image`
//! crate reads on its own: PFM float maps, X11 bitmaps (XBM) and headerless
//! Windows DIBs.

use image::{DynamicImage, ImageDecoder, Rgb, RgbImage};
use std::io::Cursor;
use std::path::Path;

/// Largest bitmap file read into memory.
const MAX_FILE_BYTES: u64 = 256 * 1024 * 1024;

/// Decode `path` if it is one of these bitmaps; `None` for anything else.
pub fn decode_bitmap(path: &Path) -> Option<Result<DynamicImage, String>> {
    let format = crate::viewer::detect_image_format(path)?;
    let decode: fn(&[u8]) -> Result<DynamicImage, String> = match format {
        "PFM" => decode_pfm,
        "XBM" => decode_xbm,
        "DIB" => decode_dib,
        _ => return None,
    };
    let read = || {
        let length = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
        if length > MAX_FILE_BYTES {
            return Err("Bitmap exceeds the 256 MiB limit".to_owned());
        }
        std::fs::read(path).map_err(|e| e.to_string())
    };
    Some(read().and_then(|bytes| decode(&bytes)))
}

fn checked_size(width: u32, height: u32) -> Result<(), String> {
    if width == 0 || height == 0 {
        return Err("Bitmap has zero width or height".into());
    }
    if crate::media_transforms::exceeds_pixel_cap(width.into(), height.into()) {
        return Err("Bitmap exceeds the 50-megapixel limit".into());
    }
    Ok(())
}

/// PFM: `PF` (RGB) or `Pf` (gray), size, a scale whose sign gives the byte
/// order, then 32-bit floats stored bottom row first. Values are linear light,
/// clipped to 0..1 and sRGB-encoded for display.
fn decode_pfm(bytes: &[u8]) -> Result<DynamicImage, String> {
    let bad = || "Malformed PFM header".to_owned();
    let mut at = 0;
    let mut token = || {
        let start = at
            + bytes
                .get(at..)?
                .iter()
                .position(|b| !b.is_ascii_whitespace())?;
        let end = start + bytes[start..].iter().position(u8::is_ascii_whitespace)?;
        // Exactly one whitespace byte separates the header from the data.
        at = end + 1;
        std::str::from_utf8(&bytes[start..end]).ok()
    };
    let channels = match token() {
        Some("PF") => 3,
        Some("Pf") => 1,
        _ => return Err(bad()),
    };
    let width: u32 = token().and_then(|t| t.parse().ok()).ok_or_else(bad)?;
    let height: u32 = token().and_then(|t| t.parse().ok()).ok_or_else(bad)?;
    let scale: f32 = token().and_then(|t| t.parse().ok()).ok_or_else(bad)?;
    checked_size(width, height)?;
    let row = width as usize * channels * 4;
    let data = bytes
        .get(at..at.saturating_add(row * height as usize))
        .ok_or("PFM pixel data is truncated")?;
    let encode = |b: &[u8]| {
        let b = [b[0], b[1], b[2], b[3]];
        let linear = if scale < 0.0 {
            f32::from_le_bytes(b)
        } else {
            f32::from_be_bytes(b)
        }
        .clamp(0.0, 1.0);
        let srgb = if linear <= 0.003_130_8 {
            linear * 12.92
        } else {
            1.055 * linear.powf(1.0 / 2.4) - 0.055
        };
        (srgb * 255.0).round() as u8
    };
    Ok(DynamicImage::ImageRgb8(RgbImage::from_fn(
        width,
        height,
        |x, y| {
            let pixel = (height - 1 - y) as usize * row + x as usize * channels * 4;
            Rgb(std::array::from_fn(|c| {
                encode(&data[pixel + c.min(channels - 1) * 4..])
            }))
        },
    )))
}

/// True when the text before the pixel data declares the bits array over
/// `short` — the X10 16-bit-word form (`short g_bits[]`, possibly with
/// `static`). A mere mention of "short" elsewhere (a `short_width` define
/// name, an unrelated constant) does not disqualify a byte array (#422
/// review).
fn x10_short_array(declaration: &str) -> bool {
    // The tokens immediately before the `…_bits[]` array name: its type.
    let words: Vec<&str> = declaration
        .split(|c: char| c.is_whitespace() || c == '=')
        .filter(|word| !word.is_empty())
        .collect();
    let Some(array_at) = words.iter().position(|word| {
        word.strip_suffix("[]")
            .or_else(|| word.strip_suffix("["))
            .is_some_and(|name| name.ends_with("_bits") || name == "bits")
    }) else {
        return false;
    };
    words[..array_at]
        .iter()
        .rev()
        .find(|word| !word.contains("_width") && !word.contains("_height"))
        .is_some_and(|&word| word == "short")
}

/// XBM (X11): `#define …_width`/`…_height` and a byte array, one bit per
/// pixel, least significant bit first, rows padded to bytes; 1 is black.
fn decode_xbm(bytes: &[u8]) -> Result<DynamicImage, String> {
    let text = std::str::from_utf8(bytes).map_err(|_| "XBM is not text")?;
    let define = |suffix: &str| {
        text.lines()
            .filter_map(|line| line.trim().strip_prefix("#define"))
            .find_map(|rest| {
                let mut words = rest.split_whitespace();
                let name = words.next()?;
                name.ends_with(suffix)
                    .then(|| words.next()?.parse::<u32>().ok())?
            })
            .ok_or_else(|| format!("XBM is missing its {suffix} define"))
    };
    let (width, height) = (define("width")?, define("height")?);
    checked_size(width, height)?;
    let (declaration, body) = text.split_once('{').ok_or("XBM has no pixel data")?;
    if x10_short_array(declaration) {
        return Err("X10 XBM files (16-bit words) are not supported".into());
    }
    let row = width.div_ceil(8) as usize;
    let data = body
        .split('}')
        .next()
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .take(row * height as usize)
        .map(|value| {
            match value
                .strip_prefix("0x")
                .or_else(|| value.strip_prefix("0X"))
            {
                Some(hex) => u8::from_str_radix(hex, 16),
                None => value.parse(),
            }
            .map_err(|_| "XBM has a malformed byte".to_owned())
        })
        .collect::<Result<Vec<u8>, _>>()?;
    if data.len() < row * height as usize {
        return Err("XBM pixel data is truncated".into());
    }
    Ok(DynamicImage::ImageLuma8(image::GrayImage::from_fn(
        width,
        height,
        |x, y| {
            let bit = data[y as usize * row + x as usize / 8] >> (x % 8) & 1;
            image::Luma([if bit == 1 { 0 } else { 255 }])
        },
    )))
}

/// DIB: a BMP without its 14-byte file header.
fn decode_dib(bytes: &[u8]) -> Result<DynamicImage, String> {
    let text = |e: image::ImageError| e.to_string();
    let decoder = image::codecs::bmp::BmpDecoder::new_without_file_header(Cursor::new(bytes))
        .map_err(text)?;
    let (width, height) = decoder.dimensions();
    checked_size(width, height)?;
    DynamicImage::from_decoder(decoder).map_err(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(tag: &str, name: &str, bytes: &[u8]) -> Result<image::RgbImage, String> {
        let dir = std::env::temp_dir().join(format!("omni-433-bm-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        decode_bitmap(&path)
            .expect("handled format")
            .map(DynamicImage::into_rgb8)
    }

    #[test]
    fn pfm_rows_read_bottom_up_in_either_byte_order() {
        let floats = |values: [f32; 2], order: fn(f32) -> [u8; 4]| {
            values.into_iter().flat_map(order).collect::<Vec<u8>>()
        };
        for (scale, order) in [
            ("-1.0", f32::to_le_bytes as fn(f32) -> [u8; 4]),
            ("1.0", f32::to_be_bytes),
        ] {
            let mut bytes = format!("Pf\n1 2\n{scale}\n").into_bytes();
            bytes.extend(floats([0.5, 4.0], order));
            let image = decode("pfm", "a.pfm", &bytes).unwrap();
            assert_eq!(image.get_pixel(0, 0).0, [255; 3], "clipped top row");
            assert_eq!(image.get_pixel(0, 1).0, [188; 3], "linear 0.5 in sRGB");
        }
        assert!(decode("pfm-short", "a.pfm", b"PF\n4 4\n-1.0\n\0\0").is_err());
        assert!(decode("pfm-huge", "a.pfm", b"PF\n100000 100000\n-1.0\n\0").is_err());
    }

    #[test]
    fn xbm_bits_are_least_significant_first_and_set_bits_are_black() {
        let source = "#define g_width 10\n#define g_height 2\n\
            static unsigned char g_bits[] = {\n 0x01, 0x02, 0x00, 0x00 };\n";
        let image = decode("xbm", "g.xbm", source.as_bytes()).unwrap();
        assert_eq!(image.dimensions(), (10, 2));
        assert_eq!(image.get_pixel(0, 0).0, [0; 3]);
        assert_eq!(image.get_pixel(1, 0).0, [255; 3]);
        assert_eq!(image.get_pixel(9, 0).0, [0; 3]);
        assert_eq!(image.get_pixel(0, 1).0, [255; 3]);
        let short = "#define g_width 8\n#define g_height 9\nchar g_bits[] = {0x00};";
        assert!(decode("xbm-short", "g.xbm", short.as_bytes()).is_err());
    }

    /// The X10 refusal keys off the bits declaration's actual type, not any
    /// occurrence of the word "short" (#422 review): a valid 8-bit XBM whose
    /// define names mention `short` must decode, while a genuine
    /// `short <name>_bits[]` X10 array must still refuse.
    #[test]
    fn x10_refusal_parses_the_bits_declaration_not_substrings() {
        // `short_width` is a plain define name for a byte-array bitmap.
        let named_short = "#define short_width 8\n#define short_height 8\n\
            static char short_bits[] = {0xff, 0x81, 0x81, 0xff, 0x81, 0x81, 0x81, 0xff};\n";
        let image = decode("xbm-named-short", "s.xbm", named_short.as_bytes()).unwrap();
        assert_eq!(image.dimensions(), (8, 8));
        assert_eq!(image.get_pixel(0, 0).0, [0; 3], "0xff sets the first bit");
        // An unrelated #define mentioning `short` does not taint a byte
        // array either.
        let mentions_short = "#define g_width 2\n#define g_height 1\n\
            #define SHORT_NAME test\nstatic char g_bits[] = {0x01};\n";
        let image = decode("xbm-mentions-short", "g.xbm", mentions_short.as_bytes()).unwrap();
        assert_eq!(image.dimensions(), (2, 1));
        // A genuine X10 short-array bits declaration refuses.
        let x10 = "#define g_width 8\n#define g_height 8\nshort g_bits[] = {0x0001};";
        assert!(
            decode("xbm-x10", "g.xbm", x10.as_bytes()).is_err(),
            "X10 short arrays must refuse"
        );
        let x10_static = "#define g_width 8\n#define g_height 8\n\
            static short g_bits[] = {0x0001, 0x0002};";
        assert!(decode("xbm-x10-static", "g.xbm", x10_static.as_bytes()).is_err());
    }

    #[test]
    fn dib_is_a_bmp_without_the_file_header() {
        let mut bmp = Vec::new();
        RgbImage::from_pixel(3, 2, Rgb([10, 20, 30]))
            .write_to(&mut Cursor::new(&mut bmp), image::ImageFormat::Bmp)
            .unwrap();
        let image = decode("dib", "s.dib", &bmp[14..]).unwrap();
        assert_eq!(image.dimensions(), (3, 2));
        assert_eq!(image.get_pixel(2, 1).0, [10, 20, 30]);
    }
}
