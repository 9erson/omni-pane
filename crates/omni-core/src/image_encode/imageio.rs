//! ImageIO through [`crate::image_export::encode`], with the colour-space
//! conversion done by Core Graphics first.

use image::RgbaImage;
use objc2_core_foundation::{CFString, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGBitmapContextGetData, CGBitmapInfo, CGColorRenderingIntent,
    CGColorSpace, CGContext, CGDataProvider, CGImage, CGImageAlphaInfo,
};

use super::{ColorSpace, EncodeOptions, ImageEncoder, TiffCompression};
use crate::image_colorsync::{convert_pixels, named_space_icc_data};
use crate::image_export::encode::{self, Sequence, Tag};
use crate::image_export::{ExportFormat, ExportSettings};

const GRAY: &str = "kCGColorSpaceGenericGrayGamma2_2";

pub(super) struct ImageIoEncoder;

impl ImageEncoder for ImageIoEncoder {
    fn encode(&self, pixels: RgbaImage, options: &EncodeOptions) -> Result<Vec<u8>, String> {
        let profile = |name| {
            named_space_icc_data(name).ok_or_else(|| "Colour profile is unavailable".to_owned())
        };
        let (pixels, icc) = match options.color_space {
            ColorSpace::Srgb => (pixels, None),
            ColorSpace::DisplayP3 => {
                let icc = profile("kCGColorSpaceDisplayP3")?;
                let converted =
                    convert_pixels(&pixels, None, &icc).ok_or("Could not convert to Display P3")?;
                (converted, Some(icc))
            }
            ColorSpace::Grayscale => (to_gray(&pixels)?, Some(profile(GRAY)?)),
        };
        // ImageIO writes no profile into GIF and replaces Display P3 with sRGB
        // in JPEG 2000, so there the values go in as they are and the profile
        // is added to the file afterwards. A gray profile cannot describe
        // GIF's RGB palette.
        let gif = options.format == ExportFormat::Gif;
        let p3 = options.color_space == ColorSpace::DisplayP3;
        let added = icc
            .clone()
            .filter(|_| p3 && (gif || options.format == ExportFormat::Jpeg2000));
        let icc = icc.filter(|_| !gif && added.is_none());
        let mut settings = ExportSettings::for_format(options.format);
        settings.quality = options.quality;
        settings.matte = options.matte;
        let tag = Tag {
            profile: icc,
            dpi: options.dpi,
            progressive: options.progressive,
            tiff_compression: (options.format == ExportFormat::Tiff).then_some(
                match options.tiff_compression {
                    TiffCompression::None => 1,
                    TiffCompression::Lzw => 5,
                    TiffCompression::Deflate => 8,
                },
            ),
        };
        let bytes = encode::encode(Sequence::still(pixels), settings, &tag)?;
        let Some(icc) = added else {
            return Ok(bytes);
        };
        if gif {
            gif_with_profile(bytes, &icc)
        } else {
            display_p3_v2(&icc).and_then(|icc| jp2_with_profile(bytes, &icc))
        }
        .ok_or_else(|| "Could not add the colour profile".to_owned())
    }
}

/// `gif` with `icc` in the ICC application extension, placed before the first
/// image as the ICC specification asks.
fn gif_with_profile(mut gif: Vec<u8>, icc: &[u8]) -> Option<Vec<u8>> {
    // Header, logical screen descriptor and the global colour table.
    let flags = *gif.get(10)?;
    let at = 13
        + if flags & 0x80 != 0 {
            3 * (2 << (flags & 7))
        } else {
            0
        };
    if !gif.starts_with(b"GIF8") || gif.len() < at {
        return None;
    }
    // Extensions need the 89a header.
    gif[4] = b'9';
    let mut block = b"\x21\xff\x0bICCRGBG1012".to_vec();
    for chunk in icc.chunks(255) {
        block.push(chunk.len() as u8);
        block.extend(chunk);
    }
    block.push(0);
    gif.splice(at..at, block);
    Some(gif)
}

/// `bytes` with the `jp2h` / `colr` box carrying `icc` as a restricted ICC
/// profile.
fn jp2_with_profile(bytes: Vec<u8>, icc: &[u8]) -> Option<Vec<u8>> {
    let find = |name: &[u8], mut from: usize, to: usize| loop {
        let header = bytes.get(from..from + 8)?;
        let length = u32::from_be_bytes(header[..4].try_into().ok()?) as usize;
        if length < 8 || from + length > to {
            return None;
        }
        if &header[4..] == name {
            return Some((from, from + length));
        }
        from += length;
    };
    let (header, header_end) = find(b"jp2h", 0, bytes.len())?;
    let (colour, colour_end) = find(b"colr", header + 8, header_end)?;
    // Method 2 (restricted ICC), precedence and approximation 0.
    let mut new = u32::try_from(11 + icc.len()).ok()?.to_be_bytes().to_vec();
    new.extend(b"colr\x02\0\0");
    new.extend(icc);
    let length = header_end - header - (colour_end - colour) + new.len();
    let mut out = bytes.clone();
    out.splice(colour..colour_end, new);
    out[header..header + 4].copy_from_slice(&u32::try_from(length).ok()?.to_be_bytes());
    Some(out)
}

/// A version 2 matrix profile with the colorants of `icc` and the sRGB tone
/// curve, or `None` when `icc` is not a Display P3 profile. JPEG 2000 allows
/// only this kind of profile, not the system's compact version 4 one.
fn display_p3_v2(icc: &[u8]) -> Option<Vec<u8>> {
    crate::image_color::IccProfile::parse(icc)?
        .description
        .filter(|name| name.contains("Display P3"))?;
    let word = |at: usize| Some(u32::from_be_bytes(icc.get(at..at + 4)?.try_into().ok()?) as usize);
    let tag = |name: &[u8]| {
        (0..word(128)?).map(|i| 132 + i * 12).find_map(|entry| {
            if icc.get(entry..entry + 4)? != name {
                return None;
            }
            let (from, length) = (word(entry + 4)?, word(entry + 8)?);
            icc.get(from..from.checked_add(length)?)
        })
    };
    let mut description = b"desc\0\0\0\0".to_vec();
    description.extend(11u32.to_be_bytes());
    description.extend(b"Display P3\0");
    // Empty Unicode and Macintosh descriptions.
    description.resize(description.len() + 4 + 4 + 2 + 1 + 67, 0);
    let mut curve = b"curv\0\0\0\0".to_vec();
    curve.extend(1024u32.to_be_bytes());
    for i in 0..1024 {
        let v = f64::from(i) / 1023.0;
        let linear = if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        };
        curve.extend(((linear * 65535.0).round() as u16).to_be_bytes());
    }
    let tags: [(&[u8], Vec<u8>); 9] = [
        (b"desc", description),
        (b"cprt", b"text\0\0\0\0No copyright\0".to_vec()),
        (b"wtpt", tag(b"wtpt")?.to_vec()),
        (b"rXYZ", tag(b"rXYZ")?.to_vec()),
        (b"gXYZ", tag(b"gXYZ")?.to_vec()),
        (b"bXYZ", tag(b"bXYZ")?.to_vec()),
        (b"rTRC", curve.clone()),
        (b"gTRC", curve.clone()),
        (b"bTRC", curve),
    ];
    let mut out = vec![0; 128];
    out[8..12].copy_from_slice(&0x0210_0000u32.to_be_bytes());
    out[12..24].copy_from_slice(b"mntrRGB XYZ ");
    out[36..40].copy_from_slice(b"acsp");
    // The D50 illuminant.
    out[68..80].copy_from_slice(&[0, 0, 0xf6, 0xd6, 0, 1, 0, 0, 0, 0, 0xd3, 0x2d]);
    out.extend((tags.len() as u32).to_be_bytes());
    let mut at = 132 + tags.len() * 12;
    let mut data = Vec::new();
    for (name, bytes) in &tags {
        out.extend(*name);
        out.extend((at as u32).to_be_bytes());
        out.extend((bytes.len() as u32).to_be_bytes());
        data.extend(bytes);
        data.resize(data.len().next_multiple_of(4), 0);
        at = 132 + tags.len() * 12 + data.len();
    }
    out.extend(data);
    let size = (out.len() as u32).to_be_bytes();
    out[..4].copy_from_slice(&size);
    Some(out)
}

/// Core Graphics luminance conversion; alpha is carried around it untouched.
fn to_gray(pixels: &RgbaImage) -> Result<RgbaImage, String> {
    let failed = || "Could not convert to grayscale".to_owned();
    let (width, height) = (pixels.width() as usize, pixels.height() as usize);
    let mut opaque = pixels.as_raw().clone();
    for pixel in opaque.chunks_exact_mut(4) {
        pixel[3] = 255;
    }
    let space = |name| CGColorSpace::with_name(Some(&CFString::from_str(name)));
    let srgb = space("kCGColorSpaceSRGB").ok_or_else(failed)?;
    let gray = space(GRAY).ok_or_else(failed)?;
    let data = objc2_core_foundation::CFData::from_bytes(&opaque);
    let provider = CGDataProvider::with_cf_data(Some(&data)).ok_or_else(failed)?;
    // SAFETY: the provider owns its bytes and no decode array is passed.
    let image = unsafe {
        CGImage::new(
            width,
            height,
            8,
            32,
            width * 4,
            Some(&srgb),
            CGBitmapInfo::from_bits_retain(CGImageAlphaInfo::NoneSkipLast.0),
            Some(&provider),
            std::ptr::null(),
            false,
            CGColorRenderingIntent::RenderingIntentDefault,
        )
    }
    .ok_or_else(failed)?;
    // SAFETY: a null buffer asks Core Graphics to allocate one.
    let context = unsafe {
        CGBitmapContextCreate(
            std::ptr::null_mut(),
            width,
            height,
            8,
            width,
            Some(&gray),
            CGImageAlphaInfo::None.0,
        )
    }
    .ok_or_else(failed)?;
    let rect = CGRect::new(
        CGPoint::new(0.0, 0.0),
        CGSize::new(width as f64, height as f64),
    );
    CGContext::draw_image(Some(&context), rect, Some(&image));
    let values = CGBitmapContextGetData(Some(&context));
    if values.is_null() {
        return Err(failed());
    }
    // SAFETY: the context holds `width * height` 8-bit values.
    let values = unsafe { std::slice::from_raw_parts(values.cast::<u8>(), width * height) };
    let mut out = pixels.clone();
    for (pixel, &v) in out.pixels_mut().zip(values) {
        pixel.0 = [v, v, v, pixel.0[3]];
    }
    Ok(out)
}
