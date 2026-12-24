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
        // GIF stores no profile: gray values are written as they are.
        let icc = icc.filter(|_| options.format != ExportFormat::Gif);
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
        encode::encode(Sequence::still(pixels), settings, &tag)
    }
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
