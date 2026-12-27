//! Turning frames into the bytes of one export: alpha and profile handling
//! shared by every target, then ImageIO, the repo's lossless WebP encoder or
//! the PDF writer. The dialog's size estimate runs this same path.

use super::{Alpha, ExportFormat, ExportSettings, binary_alpha, fit_icon, flatten, icon_side};
use image::RgbaImage;

/// One image of the export, upright with straight alpha.
#[derive(Clone, Debug)]
pub struct Frame {
    pub pixels: RgbaImage,
    pub delay_ms: u32,
}

impl Frame {
    pub fn still(pixels: RgbaImage) -> Self {
        Self {
            pixels,
            delay_ms: 0,
        }
    }
}

/// The frames in order; `loop_plays` is the animation's total play count,
/// zero meaning forever.
#[derive(Clone, Debug)]
pub struct Sequence {
    pub frames: Vec<Frame>,
    pub loop_plays: u32,
}

impl Sequence {
    pub fn still(pixels: RgbaImage) -> Self {
        Self {
            frames: vec![Frame::still(pixels)],
            loop_plays: 0,
        }
    }
}

/// What travels with the pixels.
#[derive(Clone, Debug, Default)]
pub struct Tag {
    /// The ICC profile of the space the pixel values are in; `None` is sRGB.
    pub profile: Option<Vec<u8>>,
    pub dpi: Option<u32>,
    /// Write a progressive JPEG.
    pub progressive: bool,
    /// The TIFF compression tag value; `None` keeps ImageIO's choice.
    pub tiff_compression: Option<u32>,
}

/// The targets this host can really write.
pub fn available() -> Vec<ExportFormat> {
    super::available_formats(writable_types())
}

/// The bytes of `sequence` as `settings` asks.
pub fn encode(sequence: Sequence, settings: ExportSettings, tag: &Tag) -> Result<Vec<u8>, String> {
    let format = settings.format;
    let count = if settings.all_frames {
        sequence.frames.len()
    } else {
        1
    };
    if sequence.frames.is_empty() {
        return Err("Nothing to export".into());
    }
    let mut tag = tag.clone();
    // A gray profile stays with its gray pixels: there is no RGB to match.
    let gray = tag
        .profile
        .as_deref()
        .is_some_and(|icc| icc.get(16..20) == Some(b"GRAY"));
    let convert = (!format.embeds_profile() && !gray)
        .then(|| tag.profile.take())
        .flatten();
    let mut frames = Vec::with_capacity(count);
    for mut frame in sequence.frames.into_iter().take(count) {
        if crate::media_transforms::exceeds_pixel_cap(
            frame.pixels.width().into(),
            frame.pixels.height().into(),
        ) {
            return Err("Image exceeds the 50-megapixel transform limit; not exported".into());
        }
        if let Some(profile) = &convert {
            frame.pixels = to_srgb(frame.pixels, profile)?;
        }
        if let Some(sizes) = format.icon_sizes() {
            let side = icon_side(sizes, frame.pixels.width(), frame.pixels.height());
            frame.pixels = fit_icon(frame.pixels, side);
        }
        if settings.flattens() {
            frame.pixels = flatten(frame.pixels, settings.matte);
        } else if format.alpha() == Alpha::Binary {
            frame.pixels = binary_alpha(frame.pixels, settings.matte);
        }
        frames.push(frame);
    }
    match format {
        ExportFormat::Pdf => super::pdf::write(&frames, &tag),
        ExportFormat::WebP => {
            let mut out = std::io::Cursor::new(Vec::new());
            image::DynamicImage::ImageRgba8(frames.remove(0).pixels)
                .write_to(&mut out, image::ImageFormat::WebP)
                .map_err(|e| e.to_string())?;
            Ok(out.into_inner())
        }
        _ => imageio::encode(&frames, sequence.loop_plays, settings, &tag),
    }
}

/// The `(payload start, end)` of the first `name` box in `bytes[from..to]`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn find_jp2_box(
    bytes: &[u8],
    name: &[u8],
    mut from: usize,
    to: usize,
) -> Option<(usize, usize)> {
    loop {
        let header = bytes.get(from..from + 8)?;
        let length = u32::from_be_bytes(header[..4].try_into().ok()?) as usize;
        if length < 8 || from + length > to {
            return None;
        }
        if &header[4..] == name {
            return Some((from + 8, from + length));
        }
        from += length;
    }
}

/// `bytes` with the resolution in its `jp2h` / `res ` box set to `dpi`.
/// ImageIO always writes 72 there. Resolution is stored per metre, as
/// `dpi / 254 * 10^4`.
#[cfg(any(target_os = "macos", test))]
fn jp2_with_resolution(mut bytes: Vec<u8>, dpi: u32) -> Option<Vec<u8>> {
    let [high, low] = u16::try_from(dpi).ok()?.to_be_bytes();
    let value = [high, low, 0, 254, high, low, 0, 254, 4, 4];
    let header = find_jp2_box(&bytes, b"jp2h", 0, bytes.len())?;
    let res = find_jp2_box(&bytes, b"res ", header.0, header.1)?;
    let mut written = false;
    for name in [b"resc", b"resd"] {
        if let Some((start, end)) = find_jp2_box(&bytes, name, res.0, res.1) {
            bytes.get_mut(start..end)?.copy_from_slice(&value);
            written = true;
        }
    }
    written.then_some(bytes)
}

/// Color-match into sRGB, leaving alpha exactly as it was.
fn to_srgb(pixels: RgbaImage, profile: &[u8]) -> Result<RgbaImage, String> {
    crate::image_colorsync::to_srgb(&pixels, Some(profile))
        .ok_or_else(|| "Could not convert the colour profile to sRGB".into())
}

#[cfg(target_os = "macos")]
pub use imageio::{loop_plays, writable_types};

#[cfg(not(target_os = "macos"))]
pub fn writable_types() -> &'static [String] {
    &[]
}

/// The animation's total play count, zero meaning forever.
#[cfg(not(target_os = "macos"))]
pub fn loop_plays(_path: &std::path::Path) -> u32 {
    0
}

#[cfg(not(target_os = "macos"))]
mod imageio {
    use super::*;

    pub fn encode(_: &[Frame], _: u32, _: ExportSettings, _: &Tag) -> Result<Vec<u8>, String> {
        Err("Image export needs macOS ImageIO".into())
    }
}

#[cfg(target_os = "macos")]
mod imageio {
    use super::{ExportFormat, ExportSettings, Frame, Tag};
    use objc2_core_foundation::{
        CFArray, CFBoolean, CFData, CFDictionary, CFMutableData, CFNumber, CFRetained, CFString,
        CFType, CFURL,
    };
    use objc2_core_graphics::{
        CGBitmapInfo, CGColorRenderingIntent, CGColorSpace, CGDataProvider, CGImage,
        CGImageAlphaInfo, CGImageByteOrderInfo,
    };
    use objc2_image_io::CGImageDestination;
    use std::path::Path;
    use std::sync::OnceLock;

    /// ImageIO's declared destinations, each proven by writing a small
    /// image: some listed types (DDS) cannot produce a file.
    pub fn writable_types() -> &'static [String] {
        static TYPES: OnceLock<Vec<String>> = OnceLock::new();
        TYPES.get_or_init(|| {
            // SAFETY: the array holds CFString type identifiers.
            let declared: CFRetained<CFArray<CFString>> =
                unsafe { CFRetained::cast_unchecked(CGImageDestination::type_identifiers()) };
            let declared: Vec<String> = declared.iter().map(|id| id.to_string()).collect();
            let probe = Frame::still(image::RgbaImage::from_pixel(
                16,
                16,
                image::Rgba([120, 60, 30, 255]),
            ));
            ExportFormat::ALL
                .into_iter()
                .filter_map(|format| {
                    let uti = format.imageio_type()?;
                    (declared.iter().any(|id| id == uti)
                        && encode(
                            std::slice::from_ref(&probe),
                            0,
                            ExportSettings::for_format(format),
                            &Tag::default(),
                        )
                        .is_ok())
                    .then(|| uti.to_owned())
                })
                .collect()
        })
    }

    fn number(value: f64) -> CFRetained<CFType> {
        CFRetained::<CFType>::from(&*CFNumber::new_f64(value))
    }

    fn integer(value: u32) -> CFRetained<CFType> {
        CFRetained::<CFType>::from(&*CFNumber::new_i64(i64::from(value)))
    }

    fn dictionary(
        entries: &[(&CFString, CFRetained<CFType>)],
    ) -> CFRetained<CFDictionary<CFString, CFType>> {
        let keys: Vec<&CFString> = entries.iter().map(|(key, _)| *key).collect();
        let values: Vec<&CFType> = entries.iter().map(|(_, value)| &**value).collect();
        CFDictionary::from_slices(&keys, &values)
    }

    fn nested(entries: &[(&CFString, CFRetained<CFType>)]) -> CFRetained<CFType> {
        let inner = dictionary(entries);
        let erased: &CFType = inner.as_opaque().as_ref();
        // SAFETY: retaining a live object.
        unsafe { CFRetained::retain(erased.into()) }
    }

    fn color_space(profile: Option<&[u8]>) -> Result<CFRetained<CGColorSpace>, String> {
        let space = match profile {
            Some(icc) => {
                let data = CFData::from_bytes(icc);
                let data: &CFType = data.as_ref();
                // SAFETY: a CFData is what the call expects.
                unsafe { CGColorSpace::with_icc_data(Some(data)) }
            }
            None => CGColorSpace::with_name(Some(&CFString::from_str("kCGColorSpaceSRGB"))),
        };
        space
            .filter(|space| matches!(CGColorSpace::number_of_components(Some(space)), 1 | 3))
            .ok_or_else(|| "Export needs an RGB or gray colour profile".into())
    }

    fn cg_image(
        frame: &Frame,
        settings: ExportSettings,
        space: &CGColorSpace,
    ) -> Result<CFRetained<CGImage>, String> {
        let (width, height) = frame.pixels.dimensions();
        // An opaque image is written without an alpha channel.
        let opaque = settings.flattens() || frame.pixels.pixels().all(|p| p[3] == 255);
        let alpha = if opaque {
            CGImageAlphaInfo::NoneSkipLast
        } else {
            CGImageAlphaInfo::Last
        };
        // OpenEXR widens 8-bit input to half floats and 16-bit input to
        // 32-bit floats; every other deep target keeps the input depth.
        let wide = settings.depth > 8
            && !(settings.format == ExportFormat::OpenExr && settings.depth == 16);
        // A gray space takes one value per pixel, plus alpha when needed.
        // The pixels are already gray, so the first channel is the value.
        let gray = CGColorSpace::number_of_components(Some(space)) == 1;
        let channels = match (gray, opaque) {
            (false, _) => 4,
            (true, false) => 2,
            (true, true) => 1,
        };
        let alpha = match (gray, opaque) {
            (true, true) => CGImageAlphaInfo::None,
            _ => alpha,
        };
        let (data, bits, order) = if gray {
            let data: Vec<u8> = frame
                .pixels
                .pixels()
                .flat_map(|p| [p[0], p[3]].into_iter().take(channels))
                .collect();
            (data, 8, 0)
        } else if wide {
            let data: Vec<u8> = frame
                .pixels
                .as_raw()
                .iter()
                .flat_map(|&v| (u16::from(v) * 257).to_le_bytes())
                .collect();
            (data, 16usize, CGImageByteOrderInfo::Order16Little.0)
        } else {
            (frame.pixels.as_raw().clone(), 8, 0)
        };
        let provider = CGDataProvider::with_cf_data(Some(&CFData::from_bytes(&data)))
            .ok_or("Unable to buffer the pixels")?;
        // SAFETY: the provider owns its data and no decode array is passed.
        unsafe {
            CGImage::new(
                width as usize,
                height as usize,
                bits,
                bits * channels,
                width as usize * bits * channels / 8,
                Some(space),
                CGBitmapInfo::from_bits_retain(alpha.0 | order),
                Some(&provider),
                std::ptr::null(),
                false,
                CGColorRenderingIntent::RenderingIntentDefault,
            )
        }
        .ok_or_else(|| "Unable to build the output image".into())
    }

    /// The container dictionary, loop key and delay key of an animated
    /// target.
    fn animation_keys(
        format: ExportFormat,
    ) -> Option<(&'static CFString, &'static CFString, &'static CFString)> {
        use objc2_image_io::*;
        // SAFETY: ImageIO's constant keys.
        unsafe {
            match format {
                ExportFormat::Gif => Some((
                    kCGImagePropertyGIFDictionary,
                    kCGImagePropertyGIFLoopCount,
                    kCGImagePropertyGIFDelayTime,
                )),
                ExportFormat::Png => Some((
                    kCGImagePropertyPNGDictionary,
                    kCGImagePropertyAPNGLoopCount,
                    kCGImagePropertyAPNGDelayTime,
                )),
                _ => None,
            }
        }
    }

    pub fn encode(
        frames: &[Frame],
        loop_plays: u32,
        settings: ExportSettings,
        tag: &Tag,
    ) -> Result<Vec<u8>, String> {
        let format = settings.format;
        let refused = || format!("ImageIO could not write this image as {}", format.label());
        let uti = CFString::from_str(format.imageio_type().ok_or_else(refused)?);
        let data = CFMutableData::new(None, 0).ok_or_else(refused)?;
        // SAFETY: the data, type and count describe this destination.
        let destination = unsafe { CGImageDestination::with_data(&data, &uti, frames.len(), None) }
            .ok_or_else(refused)?;
        let animation = animation_keys(format).filter(|_| frames.len() > 1);
        // A GIF plays once when it names no loop count; naming one would
        // mean "forever".
        if let Some((container, loop_key, _)) = animation
            && !(format == ExportFormat::Gif && loop_plays == 1)
        {
            let properties = dictionary(&[(container, nested(&[(loop_key, integer(loop_plays))]))]);
            // SAFETY: a CFString-keyed property dictionary.
            unsafe { destination.set_properties(Some(properties.as_opaque())) };
        }
        let space = color_space(tag.profile.as_deref())?;
        for frame in frames {
            let image = cg_image(frame, settings, &space)?;
            let mut entries: Vec<(&CFString, CFRetained<CFType>)> = Vec::new();
            if format.has_quality() {
                // SAFETY: ImageIO's constant key.
                let key = unsafe { objc2_image_io::kCGImageDestinationLossyCompressionQuality };
                entries.push((key, number(f64::from(settings.quality) / 100.0)));
            }
            if let Some(dpi) = tag.dpi {
                // SAFETY: ImageIO's constant keys.
                let (x, y) = unsafe {
                    (
                        objc2_image_io::kCGImagePropertyDPIWidth,
                        objc2_image_io::kCGImagePropertyDPIHeight,
                    )
                };
                entries.push((x, number(f64::from(dpi))));
                entries.push((y, number(f64::from(dpi))));
            }
            // SAFETY: ImageIO's constant keys.
            unsafe {
                use objc2_image_io::*;
                if tag.progressive && format == ExportFormat::Jpeg {
                    let on: CFRetained<CFType> =
                        CFRetained::<CFType>::from(&**CFBoolean::new(true));
                    entries.push((
                        kCGImagePropertyJFIFDictionary,
                        nested(&[(kCGImagePropertyJFIFIsProgressive, on)]),
                    ));
                }
                if let Some(code) = tag.tiff_compression
                    && format == ExportFormat::Tiff
                {
                    entries.push((
                        kCGImagePropertyTIFFDictionary,
                        nested(&[(kCGImagePropertyTIFFCompression, integer(code))]),
                    ));
                }
            }
            if let Some((container, _, delay_key)) = animation {
                let seconds = f64::from(frame.delay_ms) / 1000.0;
                entries.push((container, nested(&[(delay_key, number(seconds))])));
            }
            let properties = dictionary(&entries);
            // SAFETY: a live image and a CFString-keyed property dictionary.
            unsafe { destination.add_image(&image, Some(properties.as_opaque())) };
        }
        // SAFETY: every declared image was added.
        if !unsafe { destination.finalize() } {
            return Err(refused());
        }
        if let Some(dpi) = tag.dpi
            && format == ExportFormat::Jpeg2000
        {
            return super::jp2_with_resolution(data.to_vec(), dpi).ok_or_else(refused);
        }
        Ok(data.to_vec())
    }

    /// The source animation's total play count, zero meaning forever.
    /// ImageIO reports every container's count in those terms.
    pub fn loop_plays(path: &Path) -> u32 {
        use objc2_image_io::*;
        // SAFETY: ImageIO's constant keys.
        let keys = unsafe {
            [
                (kCGImagePropertyGIFDictionary, kCGImagePropertyGIFLoopCount),
                (kCGImagePropertyPNGDictionary, kCGImagePropertyAPNGLoopCount),
                (
                    kCGImagePropertyWebPDictionary,
                    kCGImagePropertyWebPLoopCount,
                ),
                (
                    kCGImagePropertyHEICSDictionary,
                    kCGImagePropertyHEICSLoopCount,
                ),
            ]
        };
        let read = || -> Option<u32> {
            let url = CFURL::from_file_path(path)?;
            // SAFETY: a file URL and no options.
            let source = unsafe { CGImageSource::with_url(&url, None) }?;
            // SAFETY: the container's own property dictionary.
            let properties = unsafe { source.properties(None) }?;
            // SAFETY: ImageIO property dictionaries are CFString-keyed.
            let properties: CFRetained<CFDictionary<CFString, CFType>> =
                unsafe { CFRetained::cast_unchecked(properties) };
            keys.iter().find_map(|(container, key)| {
                let inner = properties.get(container)?.downcast::<CFDictionary>().ok()?;
                // SAFETY: as above.
                let inner: CFRetained<CFDictionary<CFString, CFType>> =
                    unsafe { CFRetained::cast_unchecked(inner) };
                let value = inner.get(key)?.downcast::<CFNumber>().ok()?;
                value.as_i64().and_then(|v| u32::try_from(v).ok())
            })
        };
        read().unwrap_or(0)
    }
}
