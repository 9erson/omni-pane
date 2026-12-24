//! Injectable in-process image decode seam (#430): classification and routing
//! stay pure and GPUI-free in [`crate::viewer`]; actual pixel decode and
//! metadata probing for formats the `image` crate cannot parse go through this
//! seam. The macOS default implementation is Apple ImageIO in-process — no
//! `sips` subprocess, no temporary PNG staging files. Tests inject a fake
//! decoder to exercise error paths without any macOS calls.

use crate::image_reps::{ImageAuxKind, ImageRepresentation};
use crate::media_transforms::NativeImageInfo;
use std::path::Path;
use std::sync::{Arc, RwLock};

/// Platform pixel decoder for container formats routed by
/// [`crate::viewer::is_imageio_decode_format`]: the HEIC/HEIF/AVIF family,
/// Camera RAW subtypes, JPEG XL, JPEG 2000, OpenEXR, Radiance HDR, MPO, and
/// Apple Raw JPEG.
pub trait ImageDecodeSeam: Send + Sync {
    /// Probe dimensions and color metadata without decoding full pixels.
    /// Returns `None` when the file cannot be read or probed.
    fn probe(&self, path: &Path) -> Option<NativeImageInfo>;

    /// Decode pixels into a `DynamicImage` with container orientation already
    /// applied (upright). When `max_dim` is `Some(n)`, the longest edge is
    /// bounded to `n` pixels via decode-time downscaling so oversized images
    /// never materialize a full-resolution buffer. Never modifies the source.
    fn decode(&self, path: &Path, max_dim: Option<u32>) -> Result<image::DynamicImage, String>;

    /// Enumerate the embedded representations of a seam-format container
    /// (#434): per-frame entries for multi-image icon containers (ICNS/ICO)
    /// and auxiliary members (depth, mattes, gain maps) for HEIC/HEIF/AVIF
    /// photos. Single-image files without auxiliary data return an empty
    /// list so the viewer stays quiet. Header-only probing; no pixel decode.
    fn frame_representations(&self, _path: &Path, _format: &str) -> Vec<ImageRepresentation> {
        Vec::new()
    }

    /// Decode one container frame by index (#434). Defaults to the primary
    /// decode, so injected test fakes only override what they exercise.
    fn decode_frame(
        &self,
        path: &Path,
        _index: usize,
        max_dim: Option<u32>,
    ) -> Result<image::DynamicImage, String> {
        self.decode(path, max_dim)
    }

    /// Frame delays and loop count of a HEIF/AVIF image sequence. `None`
    /// for stills and multi-image bursts, which carry no delays.
    fn sequence_timing(&self, _path: &Path) -> Option<crate::animation::SequenceTiming> {
        None
    }

    /// Decode one auxiliary representation's pixels (#434) into a displayable
    /// grayscale image. Errors cleanly when the container lacks the member.
    fn decode_auxiliary(
        &self,
        _path: &Path,
        _kind: ImageAuxKind,
        _max_dim: Option<u32>,
    ) -> Result<image::DynamicImage, String> {
        Err("This container carries no auxiliary image data".to_owned())
    }
}

static OVERRIDE: RwLock<Option<Arc<dyn ImageDecodeSeam>>> = RwLock::new(None);

/// Install (or remove, with `None`) a decoder that takes precedence over the
/// platform default. Used by tests to inject a fake; production leaves the
/// platform default in place.
pub fn set_image_decoder(decoder: Option<Arc<dyn ImageDecodeSeam>>) {
    *OVERRIDE.write().expect("decoder override lock") = decoder;
}

/// The active decode seam: the injected override when one is set, otherwise
/// the platform default (macOS ImageIO; `None` elsewhere).
pub fn image_decoder() -> Option<Arc<dyn ImageDecodeSeam>> {
    if let Some(decoder) = OVERRIDE.read().expect("decoder override lock").clone() {
        return Some(decoder);
    }
    platform_decoder()
}

#[cfg(target_os = "macos")]
fn platform_decoder() -> Option<Arc<dyn ImageDecodeSeam>> {
    Some(Arc::new(ImageIODecoder))
}

#[cfg(not(target_os = "macos"))]
fn platform_decoder() -> Option<Arc<dyn ImageDecodeSeam>> {
    None
}

/// macOS ImageIO implementation of [`ImageDecodeSeam`]: metadata comes from
/// `CGImageSourceCopyPropertiesAtIndex` (header-only, no pixel decode) and
/// pixels from `CGImageSourceCreateThumbnailAtIndex`, which performs the
/// decode-time downscale in one pass and bakes EXIF orientation into the
/// thumbnail. Everything runs in-process against the file URL — no subprocess
/// and no staging files (#430).
#[cfg(target_os = "macos")]
pub struct ImageIODecoder;

#[cfg(target_os = "macos")]
mod imageio {
    /// The sRGB working space the decode draws into (#451): Core Graphics
    /// color-matches the source's embedded ICC profile into it.
    fn srgb_working_space() -> Option<CFRetained<CGColorSpace>> {
        let name = CFString::from_str("kCGColorSpaceSRGB");
        CGColorSpace::with_name(Some(&name))
    }

    use super::{ImageDecodeSeam, ImageIODecoder};
    use crate::image_reps::{ImageAuxKind, ImageRepresentation, auxiliary_grayscale};
    use crate::media_transforms::NativeImageInfo;
    use objc2_core_foundation::{
        CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType, CFURL, CGFloat, CGPoint,
        CGRect, CGSize,
    };
    use objc2_core_graphics::{
        CGBitmapContextCreate, CGBitmapContextGetData, CGBitmapContextGetHeight,
        CGBitmapContextGetWidth, CGColorSpace, CGContext, CGImage, CGImageAlphaInfo,
        CGImageByteOrderInfo,
    };
    use objc2_image_io::{
        CGImageSource, kCGImageAuxiliaryDataTypeDepth, kCGImageAuxiliaryDataTypeDisparity,
        kCGImageAuxiliaryDataTypeHDRGainMap, kCGImageAuxiliaryDataTypeISOGainMap,
        kCGImageAuxiliaryDataTypePortraitEffectsMatte,
        kCGImageAuxiliaryDataTypeSemanticSegmentationGlassesMatte,
        kCGImageAuxiliaryDataTypeSemanticSegmentationHairMatte,
        kCGImageAuxiliaryDataTypeSemanticSegmentationSkinMatte,
        kCGImageAuxiliaryDataTypeSemanticSegmentationSkyMatte,
        kCGImageAuxiliaryDataTypeSemanticSegmentationTeethMatte, kCGImagePropertyDepth,
        kCGImagePropertyHasAlpha, kCGImagePropertyPixelHeight, kCGImagePropertyPixelWidth,
        kCGImagePropertyProfileName, kCGImageSourceCreateThumbnailFromImageAlways,
        kCGImageSourceCreateThumbnailWithTransform, kCGImageSourceShouldCache,
        kCGImageSourceThumbnailMaxPixelSize,
    };
    use std::path::Path;

    /// The ImageIO property key for the color-space name. Some SDK revisions
    /// do not export the `kCGImagePropertyColorSpace` constant, and the key
    /// string is stable across macOS versions.
    fn color_space_key() -> CFRetained<CFString> {
        CFString::from_str("ColorSpace")
    }

    fn source_for(path: &Path) -> Option<CFRetained<CGImageSource>> {
        let url = CFURL::from_file_path(path)?;
        // Keep ImageIO's internal decode cache off so bounded memory survives
        // across tab reloads.
        let no_cache = CFDictionary::<CFString, CFBoolean>::from_slices(
            &[should_cache_key()],
            &[CFBoolean::new(false)],
        );
        unsafe { CGImageSource::with_url(&url, Some(no_cache.as_opaque())) }
    }

    /// Typed header-only property access. Property values have fixed types per
    /// ImageIO's contract (numbers, booleans, strings), so an unchecked cast
    /// to the expected type is safe; a missing key yields `None`.
    fn dict_u32(dict: &CFDictionary, key: &CFString) -> Option<u32> {
        unsafe {
            let typed = dict.cast_unchecked::<CFString, CFNumber>();
            typed
                .get_unchecked(key)
                .and_then(|n| n.as_i64())
                .and_then(|v| u32::try_from(v).ok())
        }
    }

    fn dict_bool(dict: &CFDictionary, key: &'static CFString) -> Option<bool> {
        unsafe {
            let typed = dict.cast_unchecked::<CFString, CFBoolean>();
            typed.get_unchecked(key).map(|b| b.as_bool())
        }
    }

    fn dict_string(dict: &CFDictionary, key: &CFString) -> Option<String> {
        unsafe {
            let typed = dict.cast_unchecked::<CFString, CFString>();
            typed
                .get_unchecked(key)
                .map(|s| s.to_string())
                .filter(|s| !s.is_empty())
        }
    }

    /// Nested dictionary access (the aux member's metadata dict).
    fn dict_dict<'a>(dict: &'a CFDictionary, key: &CFString) -> Option<&'a CFDictionary> {
        unsafe {
            dict.cast_unchecked::<CFString, CFDictionary>()
                .get_unchecked(key)
        }
    }

    /// Raw byte payload access (the aux member's pixel data).
    fn dict_data(dict: &CFDictionary, key: &CFString) -> Option<Vec<u8>> {
        unsafe {
            let data = dict
                .cast_unchecked::<CFString, objc2_core_foundation::CFData>()
                .get_unchecked(key)?;
            let length = data.length();
            if length <= 0 {
                return None;
            }
            Some(std::slice::from_raw_parts(data.byte_ptr(), length as usize).to_vec())
        }
    }

    /// Reading ImageIO's `extern static` key constants is `unsafe` in
    /// edition 2024; each helper copies the `&'static CFString` once.
    fn pixel_width_key() -> &'static CFString {
        unsafe { kCGImagePropertyPixelWidth }
    }

    fn pixel_height_key() -> &'static CFString {
        unsafe { kCGImagePropertyPixelHeight }
    }

    fn depth_key() -> &'static CFString {
        unsafe { kCGImagePropertyDepth }
    }

    fn has_alpha_key() -> &'static CFString {
        unsafe { kCGImagePropertyHasAlpha }
    }

    fn profile_name_key() -> &'static CFString {
        unsafe { kCGImagePropertyProfileName }
    }

    fn create_thumbnail_always_key() -> &'static CFString {
        unsafe { kCGImageSourceCreateThumbnailFromImageAlways }
    }

    fn create_thumbnail_transform_key() -> &'static CFString {
        unsafe { kCGImageSourceCreateThumbnailWithTransform }
    }

    fn thumbnail_max_pixel_size_key() -> &'static CFString {
        unsafe { kCGImageSourceThumbnailMaxPixelSize }
    }

    fn should_cache_key() -> &'static CFString {
        unsafe { kCGImageSourceShouldCache }
    }

    /// The ImageIO aux-info key for the raw pixel data. Exported by the
    /// bindings' CGImageProperties module, but read as a raw extern static
    /// like every other key constant.
    fn aux_data_key() -> &'static CFString {
        unsafe { objc2_image_io::kCGImageAuxiliaryDataInfoData }
    }

    /// The ImageIO aux-info key for the member metadata dict.
    fn aux_metadata_key() -> &'static CFString {
        unsafe { objc2_image_io::kCGImageAuxiliaryDataInfoMetadata }
    }

    /// AVFoundation-declared sub-keys of the aux metadata dict
    /// (`AVDepthData.h`); their CFString values are the literal key names.
    fn dimensions_key() -> CFRetained<CFString> {
        CFString::from_str("Dimensions")
    }

    fn width_key() -> CFRetained<CFString> {
        CFString::from_str("Width")
    }

    fn height_key() -> CFRetained<CFString> {
        CFString::from_str("Height")
    }

    fn pixel_format_key() -> CFRetained<CFString> {
        CFString::from_str("PixelBufferPixelFormat")
    }

    /// The ImageIO auxiliary-data-type constant for a named kind. Unknown
    /// kinds never reach this map (the model's `ALL` list is closed).
    fn aux_type_key(kind: ImageAuxKind) -> &'static CFString {
        match kind {
            ImageAuxKind::Depth => unsafe { kCGImageAuxiliaryDataTypeDepth },
            ImageAuxKind::Disparity => unsafe { kCGImageAuxiliaryDataTypeDisparity },
            ImageAuxKind::PortraitEffectsMatte => unsafe {
                kCGImageAuxiliaryDataTypePortraitEffectsMatte
            },
            ImageAuxKind::SemanticSegmentationSkinMatte => unsafe {
                kCGImageAuxiliaryDataTypeSemanticSegmentationSkinMatte
            },
            ImageAuxKind::SemanticSegmentationHairMatte => unsafe {
                kCGImageAuxiliaryDataTypeSemanticSegmentationHairMatte
            },
            ImageAuxKind::SemanticSegmentationTeethMatte => unsafe {
                kCGImageAuxiliaryDataTypeSemanticSegmentationTeethMatte
            },
            ImageAuxKind::SemanticSegmentationGlassesMatte => unsafe {
                kCGImageAuxiliaryDataTypeSemanticSegmentationGlassesMatte
            },
            ImageAuxKind::SemanticSegmentationSkyMatte => unsafe {
                kCGImageAuxiliaryDataTypeSemanticSegmentationSkyMatte
            },
            ImageAuxKind::HDRGainMap => unsafe { kCGImageAuxiliaryDataTypeHDRGainMap },
            ImageAuxKind::ISOGainMap => unsafe { kCGImageAuxiliaryDataTypeISOGainMap },
        }
    }

    /// In-process fallback decode through the `image` crate for #431 formats
    /// the host ImageIO runtime cannot decode: the Netpbm family (PBM/PGM/PPM)
    /// and any other seam format whose signature the `image` crate recognizes
    /// or whose extension names it (TGA carries no signature at all). Only
    /// consulted after the platform decoder refuses, so host-decodable formats
    /// keep their native metadata path.
    fn decode_with_image_crate(
        path: &Path,
        max_dim: Option<u32>,
    ) -> Result<image::DynamicImage, String> {
        // PFM, XBM and headerless DIB have their own bounded decoders.
        if let Some(bitmap) = crate::bitmap_decode::decode_bitmap(path) {
            return bitmap.map(|decoded| bounded(decoded, max_dim));
        }
        let refusal = "Unable to decode the image; use Open With… or Show in Finder".to_owned();
        // First try what the `image` crate can recognize by signature.
        let guessed = image::ImageReader::open(path)
            .ok()
            .and_then(|reader| reader.with_guessed_format().ok())
            .and_then(|reader| reader.decode().ok());
        let decoded = match guessed {
            Some(decoded) => decoded,
            None => {
                // Signature-less formats (TGA) need the extension to name
                // their decoder.
                let format = image::ImageFormat::from_path(path).map_err(|_| refusal.clone())?;
                let mut reader = image::ImageReader::open(path).map_err(|_| refusal.clone())?;
                reader.set_format(format);
                reader.decode().map_err(|_| refusal.clone())?
            }
        };
        Ok(bounded(decoded, max_dim))
    }

    /// `decoded` with its longest edge held to `max_dim`.
    fn bounded(mut decoded: image::DynamicImage, max_dim: Option<u32>) -> image::DynamicImage {
        if let Some(bound) = max_dim.filter(|&d| d > 0) {
            let (width, height) = image::GenericImageView::dimensions(&decoded);
            let longest = width.max(height);
            if longest > bound {
                let scale = f64::from(bound) / f64::from(longest);
                let next_width = ((f64::from(width) * scale).round() as u32).max(1);
                let next_height = ((f64::from(height) * scale).round() as u32).max(1);
                decoded = image::DynamicImage::ImageRgba8(image::imageops::resize(
                    &decoded.to_rgba8(),
                    next_width,
                    next_height,
                    image::imageops::FilterType::Triangle,
                ));
            }
        }
        decoded
    }
    impl ImageDecodeSeam for ImageIODecoder {
        fn probe(&self, path: &Path) -> Option<NativeImageInfo> {
            let source = source_for(path)?;
            // Header-only metadata: no pixel decode happens here.
            let props = unsafe { source.properties_at_index(0, None) }?;
            let width = dict_u32(&props, pixel_width_key())?;
            let height = dict_u32(&props, pixel_height_key())?;
            if width == 0 || height == 0 {
                return None;
            }
            let bits_per_sample = dict_u32(&props, depth_key()).filter(|&d| d > 0);
            let color_space = dict_string(&props, &color_space_key());
            let profile = dict_string(&props, profile_name_key());
            let has_alpha = dict_bool(&props, has_alpha_key());
            Some(NativeImageInfo {
                width,
                height,
                color_space,
                bits_per_sample,
                has_alpha,
                profile,
            })
        }

        fn decode(&self, path: &Path, max_dim: Option<u32>) -> Result<image::DynamicImage, String> {
            self.decode_frame(path, 0, max_dim)
        }

        fn sequence_timing(&self, path: &Path) -> Option<crate::animation::SequenceTiming> {
            let source = source_for(path)?;
            let count = unsafe { source.count() };
            if count < 2 {
                return None;
            }
            // HEIF and AVIF sequences use their own dictionaries with the
            // same key names.
            let dictionaries = unsafe {
                [
                    objc2_image_io::kCGImagePropertyHEICSDictionary,
                    objc2_image_io::kCGImagePropertyAVISDictionary,
                ]
            };
            let number = |dict: &CFDictionary, key: &CFString| unsafe {
                dict.cast_unchecked::<CFString, CFNumber>()
                    .get_unchecked(key)
                    .and_then(|n| n.as_f64())
            };
            let mut delays_ms = Vec::new();
            for index in 0..count.min(crate::animation::MAX_ANIMATION_FRAMES) {
                let props = unsafe { source.properties_at_index(index, None) }?;
                let timing = dictionaries.iter().find_map(|key| dict_dict(&props, key))?;
                let seconds = number(timing, unsafe {
                    objc2_image_io::kCGImagePropertyHEICSUnclampedDelayTime
                })
                .or_else(|| {
                    number(timing, unsafe {
                        objc2_image_io::kCGImagePropertyHEICSDelayTime
                    })
                })?;
                delays_ms.push((seconds * 1000.0).round().max(0.0) as u32);
            }
            let loop_count = unsafe { source.properties(None) }
                .and_then(|props| {
                    dictionaries.iter().find_map(|key| {
                        number(dict_dict(&props, key)?, unsafe {
                            objc2_image_io::kCGImagePropertyHEICSLoopCount
                        })
                    })
                })
                .map_or(0, |n| n as u32);
            Some(crate::animation::SequenceTiming {
                delays_ms,
                loop_count,
            })
        }

        fn frame_representations(&self, path: &Path, format: &str) -> Vec<ImageRepresentation> {
            let Some(source) = source_for(path) else {
                return Vec::new();
            };
            let mut reps = Vec::new();
            // Multi-image icon containers: one entry per frame, dimensions
            // and bit depth from the header-only per-frame properties.
            let count = unsafe { source.count() };
            if count > 1 {
                let limit = if format == "TIFF" {
                    count
                } else {
                    count.min(crate::image_reps::MAX_IMAGE_REPRESENTATIONS)
                };
                for index in 0..limit {
                    let Some(props) = (unsafe { source.properties_at_index(index, None) }) else {
                        continue;
                    };
                    let Some(width) = dict_u32(&props, pixel_width_key()).filter(|&w| w > 0) else {
                        continue;
                    };
                    let Some(height) = dict_u32(&props, pixel_height_key()).filter(|&h| h > 0)
                    else {
                        continue;
                    };
                    reps.push(ImageRepresentation {
                        slot: if format == "TIFF" {
                            let compression = dict_dict(&props, unsafe {
                                objc2_image_io::kCGImagePropertyTIFFDictionary
                            })
                            .and_then(|dict| {
                                dict_u32(dict, unsafe {
                                    objc2_image_io::kCGImagePropertyTIFFCompression
                                })
                            });
                            crate::image_reps::ImageRepSlot::TiffPage { index, compression }
                        } else {
                            crate::image_reps::ImageRepSlot::Frame(index)
                        },
                        width,
                        height,
                        bit_depth: dict_u32(&props, depth_key()).filter(|&d| d > 0),
                    });
                }
                if !reps.is_empty() && !matches!(format, "HEIC" | "HEIF" | "AVIF") {
                    return reps;
                }
            }
            // HEIC/HEIF/AVIF photos: the primary frame never joins the list
            // alone (quiet rule); only present auxiliary members do.
            if matches!(format, "HEIC" | "HEIF" | "AVIF") {
                let primary = unsafe { source.primary_image_index() };
                for kind in ImageAuxKind::ALL {
                    if reps.len() + 1 >= crate::image_reps::MAX_IMAGE_REPRESENTATIONS {
                        break;
                    }
                    let Some(info) = (unsafe {
                        source.auxiliary_data_info_at_index(primary, aux_type_key(*kind))
                    }) else {
                        continue;
                    };
                    let Some(dimensions) = dict_dict(&info, &dimensions_key()) else {
                        continue;
                    };
                    let Some(width) = dict_u32(dimensions, &width_key()).filter(|&w| w > 0) else {
                        continue;
                    };
                    let Some(height) = dict_u32(dimensions, &height_key()).filter(|&h| h > 0)
                    else {
                        continue;
                    };
                    reps.push(ImageRepresentation::auxiliary(*kind, width, height));
                }
            }
            reps
        }

        fn decode_frame(
            &self,
            path: &Path,
            index: usize,
            max_dim: Option<u32>,
        ) -> Result<image::DynamicImage, String> {
            let Some(source) = source_for(path) else {
                // #431: formats the host ImageIO runtime lacks (Netpbm,
                // signature-less TGA) fall back to an in-process `image`
                // crate decode before reporting an honest error.
                return decode_with_image_crate(path, max_dim);
            };
            // Thumbnail options: always decode from the full image (never a
            // stale low-res preview), bake EXIF orientation into the pixels,
            // and bound the longest edge when asked — ImageIO performs the
            // downscale during decode, so oversized images never materialize
            // a full-resolution buffer.
            let max_pixel_size = max_dim
                .filter(|&d| d > 0)
                .map(|d| CFRetained::<CFType>::from(&*CFNumber::new_i64(i64::from(d))));
            let create_always = CFRetained::<CFType>::from(CFBoolean::new(true));
            let with_transform = CFRetained::<CFType>::from(CFBoolean::new(true));
            let mut keys: Vec<&CFString> = vec![
                create_thumbnail_always_key(),
                create_thumbnail_transform_key(),
            ];
            let mut values: Vec<&CFType> = vec![&create_always, &with_transform];
            if let Some(size) = &max_pixel_size {
                keys.push(thumbnail_max_pixel_size_key());
                values.push(size);
            }
            let options = CFDictionary::<CFString, CFType>::from_slices(&keys, &values);
            let native_thumbnail =
                unsafe { source.thumbnail_at_index(index, Some(options.as_opaque())) };
            let Some(thumbnail) = native_thumbnail else {
                // The host runtime has no codec for this container (or the
                // file is corrupt): try the in-process fallback before the
                // honest error — but only for the primary frame, which is
                // what the fallback decodes. A specific representation index
                // reports honestly instead of silently showing frame 0.
                if index == 0 {
                    return decode_with_image_crate(path, max_dim);
                }
                return Err("Unable to decode the selected image representation".to_owned());
            };
            let (width, height) = (
                CGImage::width(Some(&thumbnail)),
                CGImage::height(Some(&thumbnail)),
            );
            if width == 0 || height == 0 {
                return Err("Image has zero width or height".to_owned());
            }

            // Redraw into a fixed RGBA8 layout so every source pixel format
            // (float HDR, 16-bit, grayscale, CMYK, wide-gamut) converts
            // through Core Graphics into the buffer the viewer expects.
            // #451: the target is the sRGB *working space*, not device RGB,
            // so Core Graphics color-matches the source's embedded profile
            // (Display P3, Adobe RGB, CMYK printer spaces) the way
            // ColorSync does — wide-gamut sources no longer render as if
            // their values were sRGB. ByteOrder32Big + PremultipliedLast
            // yields memory-order R,G,B,A bytes.
            let space = srgb_working_space();
            let bitmap_info =
                CGImageByteOrderInfo::Order32Big.0 | CGImageAlphaInfo::PremultipliedLast.0;
            let context = unsafe {
                CGBitmapContextCreate(
                    std::ptr::null_mut(),
                    width,
                    height,
                    8,
                    width * 4,
                    space.as_deref(),
                    bitmap_info,
                )
            }
            .ok_or_else(|| "Unable to prepare the image pixel buffer".to_owned())?;
            let rect = CGRect::new(
                CGPoint::new(CGFloat::from(0.0), CGFloat::from(0.0)),
                CGSize::new(CGFloat::from(width as f64), CGFloat::from(height as f64)),
            );
            CGContext::draw_image(Some(&context), rect, Some(&thumbnail));
            let out_width = CGBitmapContextGetWidth(Some(&context));
            let out_height = CGBitmapContextGetHeight(Some(&context));
            let data = CGBitmapContextGetData(Some(&context));
            if out_width == 0 || out_height == 0 || data.is_null() {
                return Err("Unable to read the decoded image pixels".to_owned());
            }
            let bytes = unsafe {
                std::slice::from_raw_parts(data.cast::<u8>(), out_width * out_height * 4)
            };
            let rgba =
                image::RgbaImage::from_raw(out_width as u32, out_height as u32, bytes.to_vec())
                    .ok_or_else(|| "Unable to read the decoded image pixels".to_owned())?;
            Ok(image::DynamicImage::ImageRgba8(rgba))
        }

        fn decode_auxiliary(
            &self,
            path: &Path,
            kind: ImageAuxKind,
            max_dim: Option<u32>,
        ) -> Result<image::DynamicImage, String> {
            let Some(source) = source_for(path) else {
                return Err("Unable to read the image container".to_owned());
            };
            let primary = unsafe { source.primary_image_index() };
            let info = unsafe { source.auxiliary_data_info_at_index(primary, aux_type_key(kind)) }
                .ok_or_else(|| {
                    format!("This photo carries no {} data", kind.label().to_lowercase())
                })?;
            let data = dict_data(&info, aux_data_key())
                .ok_or_else(|| format!("Unable to read the {} pixel data", kind.label()))?;
            let metadata = dict_dict(&info, &aux_metadata_key())
                .ok_or_else(|| format!("Unable to read the {} dimensions", kind.label()))?;
            let dimensions = dict_dict(metadata, &dimensions_key())
                .ok_or_else(|| format!("Unable to read the {} dimensions", kind.label()))?;
            let width = dict_u32(dimensions, &width_key()).filter(|&w| w > 0);
            let height = dict_u32(dimensions, &height_key()).filter(|&h| h > 0);
            let (width, height) = width
                .zip(height)
                .ok_or_else(|| format!("Unable to read the {} dimensions", kind.label()))?;
            let pixel_format = dict_u32(metadata, &pixel_format_key());
            let gray = auxiliary_grayscale(&data, width, height, pixel_format)
                .ok_or_else(|| format!("Unable to decode the {} pixel data", kind.label()))?;
            // Aux members are small; honor the bound only when exceeded.
            if let Some(bound) = max_dim.filter(|&d| d > 0) {
                let (w, h) = image::GenericImageView::dimensions(&gray);
                if w.max(h) > bound {
                    let scale = f64::from(bound) / f64::from(w.max(h));
                    let next_w = ((f64::from(w) * scale).round() as u32).max(1);
                    let next_h = ((f64::from(h) * scale).round() as u32).max(1);
                    return Ok(image::DynamicImage::ImageLuma8(image::imageops::resize(
                        &gray.to_luma8(),
                        next_w,
                        next_h,
                        image::imageops::FilterType::Triangle,
                    )));
                }
            }
            Ok(gray)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media_transforms::{decode_native_image, probe_native_image_info};
    use std::sync::Mutex;

    /// Serializes every test that swaps the global decoder override.
    static OVERRIDE_LOCK: Mutex<()> = Mutex::new(());

    struct FakeDecoder {
        probe: Option<NativeImageInfo>,
        result: Result<image::DynamicImage, String>,
        decode_calls: std::sync::atomic::AtomicUsize,
    }

    impl ImageDecodeSeam for FakeDecoder {
        fn probe(&self, _path: &Path) -> Option<NativeImageInfo> {
            self.probe.clone()
        }

        fn decode(
            &self,
            _path: &Path,
            _max_dim: Option<u32>,
        ) -> Result<image::DynamicImage, String> {
            self.decode_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.result.clone()
        }
    }

    fn fake(
        probe: Option<NativeImageInfo>,
        result: Result<image::DynamicImage, String>,
    ) -> Arc<FakeDecoder> {
        Arc::new(FakeDecoder {
            probe,
            result,
            decode_calls: std::sync::atomic::AtomicUsize::new(0),
        })
    }

    fn native_info(width: u32, height: u32) -> NativeImageInfo {
        NativeImageInfo {
            width,
            height,
            color_space: Some("RGB".into()),
            bits_per_sample: Some(8),
            has_alpha: Some(false),
            profile: None,
        }
    }

    #[test]
    fn injected_decoder_drives_probe_and_decode() {
        let _guard = OVERRIDE_LOCK.lock().unwrap();
        let fake = fake(
            Some(native_info(4032, 3024)),
            Ok(image::DynamicImage::new_rgba8(4, 3)),
        );
        set_image_decoder(Some(fake.clone()));
        let path = Path::new("/tmp/whatever.heic");

        let probed = probe_native_image_info(path);
        assert_eq!(probed, Some(native_info(4032, 3024)));

        let decoded = decode_native_image(path, Some(1024)).expect("fake success");
        assert_eq!(image::GenericImageView::dimensions(&decoded), (4, 3));
        assert_eq!(
            fake.decode_calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "decode_native_image must route through the seam"
        );

        set_image_decoder(None);
        assert_eq!(
            fake.decode_calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "restored default must not reuse the fake"
        );
    }

    #[test]
    fn seam_decode_errors_surface_from_media_transforms() {
        let _guard = OVERRIDE_LOCK.lock().unwrap();
        let fake = fake(None, Err("corrupt container".into()));
        set_image_decoder(Some(fake));
        let err = decode_native_image(Path::new("/tmp/broken.nef"), None)
            .expect_err("fake error must propagate");
        assert!(err.contains("corrupt container"), "unexpected: {err}");
        assert!(
            probe_native_image_info(Path::new("/tmp/broken.nef")).is_none(),
            "fake probe miss must surface as None"
        );
        set_image_decoder(None);
    }

    #[test]
    fn missing_seam_decodes_refuse_cleanly() {
        let _guard = OVERRIDE_LOCK.lock().unwrap();
        set_image_decoder(None);
        // On macOS the platform default is always present, so this only
        // asserts a clean refusal on non-macOS targets.
        #[cfg(not(target_os = "macos"))]
        {
            let err = decode_native_image(Path::new("/tmp/x.heic"), None).unwrap_err();
            assert!(err.contains("unavailable"), "unexpected: {err}");
        }
        #[cfg(target_os = "macos")]
        {
            assert!(image_decoder().is_some());
        }
    }

    /// macOS integration: the real ImageIO seam decodes generated fixtures
    /// in-process — PNG (RGBA), JPEG, and TIFF (a RAW-family container) — with
    /// bounded downscaling and clean errors for corrupt files. Fixture files
    /// are written with the `image` crate; no fixture creation goes through
    /// the decode path under test.
    #[cfg(target_os = "macos")]
    #[test]
    fn imageio_seam_decodes_generated_fixtures_in_process() {
        let dir = std::env::temp_dir().join(format!("omni-imageio-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let seam = ImageIODecoder;

        // RGBA PNG fixture, 8x6 with a known pixel.
        let png = dir.join("photo.png");
        let mut img = image::RgbaImage::new(8, 6);
        img.put_pixel(0, 0, image::Rgba([255, 0, 0, 255]));
        image::DynamicImage::ImageRgba8(img)
            .save_with_format(&png, image::ImageFormat::Png)
            .unwrap();
        let probed = seam.probe(&png).expect("PNG probe");
        assert_eq!((probed.width, probed.height), (8, 6));
        let decoded = seam.decode(&png, None).expect("PNG decode");
        assert_eq!(image::GenericImageView::dimensions(&decoded), (8, 6));

        // JPEG fixture via the same seam (ImageIO handles JPEG in-process).
        let jpeg = dir.join("cat.jpg");
        image::DynamicImage::new_rgb8(12, 9)
            .save_with_format(&jpeg, image::ImageFormat::Jpeg)
            .unwrap();
        let probed = seam.probe(&jpeg).expect("JPEG probe");
        assert_eq!((probed.width, probed.height), (12, 9));

        // TIFF content stored under a Camera RAW extension: the seam must
        // still decode it — ImageIO sniffs the container itself.
        let tiff = dir.join("raw-container.nef");
        image::DynamicImage::new_rgb8(10, 5)
            .save_with_format(&tiff, image::ImageFormat::Tiff)
            .unwrap();
        let decoded = seam.decode(&tiff, None).expect("RAW-container decode");
        assert_eq!(image::GenericImageView::dimensions(&decoded), (10, 5));

        // Bounded decode: a big fixture capped by max_dim keeps the longest
        // edge within the bound and preserves aspect ratio.
        let big = dir.join("big.png");
        image::DynamicImage::new_rgb8(600, 300)
            .save_with_format(&big, image::ImageFormat::Png)
            .unwrap();
        let bounded = seam.decode(&big, Some(150)).expect("bounded decode");
        assert_eq!(image::GenericImageView::dimensions(&bounded), (150, 75));

        // Corrupt and zero-byte files error cleanly instead of panicking.
        let corrupt = dir.join("broken.png");
        std::fs::write(&corrupt, b"not-an-image-at-all").unwrap();
        assert!(seam.decode(&corrupt, None).is_err());
        let empty = dir.join("empty.png");
        std::fs::write(&empty, b"").unwrap();
        assert!(seam.decode(&empty, None).is_err());
        assert!(seam.probe(&corrupt).is_none());

        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Minimal hand-built Photoshop fixture: 4x3 RGB8, one raw (uncompressed)
    /// image data section with plane-sequential channel data.
    fn psd_fixture(width: u32, height: u32) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(b"8BPS");
        b.extend_from_slice(&1u16.to_be_bytes()); // version
        b.extend_from_slice(&[0u8; 6]); // reserved
        b.extend_from_slice(&3u16.to_be_bytes()); // RGB channels
        b.extend_from_slice(&height.to_be_bytes());
        b.extend_from_slice(&width.to_be_bytes());
        b.extend_from_slice(&8u16.to_be_bytes()); // depth
        b.extend_from_slice(&3u16.to_be_bytes()); // RGB mode
        b.extend_from_slice(&0u32.to_be_bytes()); // color mode data length
        b.extend_from_slice(&0u32.to_be_bytes()); // image resources length
        b.extend_from_slice(&0u32.to_be_bytes()); // layer & mask length
        b.extend_from_slice(&0u16.to_be_bytes()); // compression: raw
        let plane = (width * height) as usize;
        for channel in [200u8, 20u8, 40u8] {
            b.extend(std::iter::repeat(channel).take(plane));
        }
        b
    }

    /// Minimal hand-built Apple ICNS fixture: one `ic07` (128x128) icon
    /// element carrying a PNG payload written by the `image` crate.
    fn icns_fixture(dir: &Path) -> Vec<u8> {
        let png_path = dir.join("icon-source.png");
        image::DynamicImage::new_rgba8(128, 128)
            .save_with_format(&png_path, image::ImageFormat::Png)
            .unwrap();
        let png = std::fs::read(&png_path).unwrap();
        let mut b = Vec::new();
        b.extend_from_slice(b"icns");
        b.extend_from_slice(&((8 + 8 + png.len()) as u32).to_be_bytes());
        b.extend_from_slice(b"ic07");
        b.extend_from_slice(&((8 + png.len()) as u32).to_be_bytes());
        b.extend_from_slice(&png);
        b
    }

    /// Hand-built Apple ICNS fixture with several icon sizes (#434): one
    /// PNG payload per element, sizes 128/256/512 via `ic07`/`ic08`/`ic09`.
    fn multi_icns_fixture(dir: &Path) -> Vec<u8> {
        let mut body = Vec::new();
        for (code, size) in [("ic07", 128u32), ("ic08", 256), ("ic09", 512)] {
            let payload_path = dir.join(format!("icon-{size}.png"));
            image::DynamicImage::new_rgba8(size, size)
                .save_with_format(&payload_path, image::ImageFormat::Png)
                .unwrap();
            let png = std::fs::read(&payload_path).unwrap();
            body.extend_from_slice(code.as_bytes());
            body.extend_from_slice(&((8 + png.len()) as u32).to_be_bytes());
            body.extend_from_slice(&png);
        }
        let mut b = b"icns".to_vec();
        b.extend_from_slice(&((8 + body.len()) as u32).to_be_bytes());
        b.extend_from_slice(&body);
        b
    }

    /// Hand-built ICO fixture with three PNG-compressed entries (#434).
    fn multi_ico_fixture() -> Vec<u8> {
        let sizes = [(16u32, 16u32), (32, 32), (256, 256)];
        let mut payloads = Vec::new();
        for (w, h) in sizes {
            let mut png = Vec::new();
            image::DynamicImage::new_rgba8(w, h)
                .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                .unwrap();
            payloads.push(png);
        }
        let header_size = 6 + 16 * sizes.len();
        let mut b = vec![0u8, 0, 1, 0];
        b.extend_from_slice(&(sizes.len() as u16).to_le_bytes());
        let mut offset = header_size as u32;
        for ((w, h), payload) in sizes.iter().zip(&payloads) {
            b.push(*w as u8);
            b.push(*h as u8);
            b.push(0); // palette count
            b.push(0); // reserved
            b.extend_from_slice(&1u16.to_le_bytes()); // planes
            b.extend_from_slice(&32u16.to_le_bytes()); // bit count
            b.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            b.extend_from_slice(&offset.to_le_bytes());
            offset += payload.len() as u32;
        }
        b.extend(payloads.concat());
        b
    }

    /// macOS integration (#434): multi-size ICNS and multi-entry ICO
    /// containers enumerate every embedded representation through the real
    /// ImageIO runtime, and `decode_frame` at each index renders exactly the
    /// enumerated dimensions. Single-size icons, plain photos, and a
    /// generated HEIC without auxiliary data stay quiet; auxiliary decode on
    /// a container without the member errors cleanly.
    #[cfg(target_os = "macos")]
    #[test]
    fn seam_enumerates_and_decodes_multi_representation_containers() {
        let dir = std::env::temp_dir().join(format!("omni-reps-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let seam = ImageIODecoder;

        // Multi-size ICNS: three frames, decoded dimensions align per index.
        let icns = dir.join("multi.icns");
        std::fs::write(&icns, multi_icns_fixture(&dir)).unwrap();
        let reps = seam.frame_representations(&icns, "ICNS");
        assert_eq!(reps.len(), 3, "enumerated: {reps:?}");
        for (index, rep) in reps.iter().enumerate() {
            let decoded = seam.decode_frame(&icns, index, None).expect("frame decode");
            assert_eq!(
                image::GenericImageView::dimensions(&decoded),
                (rep.width, rep.height),
                "frame {index} must render the enumerated size"
            );
        }
        // Bounded frame decode keeps the representation crisp but bounded.
        let bounded = seam
            .decode_frame(&icns, 2, Some(64))
            .expect("bounded frame");
        assert!(image::GenericImageView::dimensions(&bounded).0 <= 64);

        // Multi-entry ICO: at least the three written entries enumerate and
        // decode at their own index.
        let ico = dir.join("multi.ico");
        std::fs::write(&ico, multi_ico_fixture()).unwrap();
        let reps = seam.frame_representations(&ico, "ICO");
        assert!(reps.len() >= 2, "ICO entries enumerated: {reps:?}");
        for (index, rep) in reps.iter().enumerate() {
            let decoded = seam
                .decode_frame(&ico, index, None)
                .expect("ICO frame decode");
            assert_eq!(
                image::GenericImageView::dimensions(&decoded),
                (rep.width, rep.height),
                "ICO frame {index} must render the enumerated size"
            );
        }

        // Single-size ICNS stays quiet: one frame and no auxiliary members.
        let single = dir.join("single.icns");
        std::fs::write(&single, icns_fixture(&dir)).unwrap();
        assert!(seam.frame_representations(&single, "ICNS").is_empty());

        // A plain PNG is not a representation container.
        let png = dir.join("plain.png");
        image::DynamicImage::new_rgba8(8, 8)
            .save_with_format(&png, image::ImageFormat::Png)
            .unwrap();
        assert!(seam.frame_representations(&png, "PNG").is_empty());
        assert!(
            seam.decode_auxiliary(&png, crate::image_reps::ImageAuxKind::Depth, None)
                .is_err()
        );

        // A generated HEIC without auxiliary data stays quiet, and a
        // missing auxiliary member errors with a reason naming it.
        let heic = dir.join("photo.heic");
        let made = make_heic_fixture(&heic, 64, 64);
        if made {
            assert!(
                seam.frame_representations(&heic, "HEIC").is_empty(),
                "plain HEIC must not invent representations"
            );
            let err = seam
                .decode_auxiliary(&heic, crate::image_reps::ImageAuxKind::Depth, None)
                .expect_err("missing member must error");
            assert!(err.contains("depth"), "unexpected: {err}");
            let decoded = seam.decode(&heic, None).expect("HEIC primary decode");
            assert_eq!(image::GenericImageView::dimensions(&decoded), (64, 64));
        } else {
            eprintln!("HEIC encoding unavailable on this host; skipped the quiet-rule HEIC pass");
        }

        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Encode a solid-color HEIC through the real ImageIO destination so
    /// fixture tests exercise the runtime's HEIC path. Returns `false` when
    /// the host cannot encode HEIC at all.
    #[cfg(target_os = "macos")]
    fn make_heic_fixture(path: &Path, width: u32, height: u32) -> bool {
        use objc2_core_foundation::{
            CFNumber, CFRetained, CFString, CFURL, CGFloat, CGPoint, CGRect, CGSize,
        };
        use objc2_core_graphics::{
            CGBitmapContextCreate, CGBitmapContextCreateImage, CGColorSpace, CGContext,
            CGImageAlphaInfo, CGImageByteOrderInfo,
        };
        use objc2_image_io::CGImageDestination;

        let Some(space) = CGColorSpace::new_device_rgb() else {
            return false;
        };
        let bitmap_info =
            CGImageByteOrderInfo::Order32Big.0 | CGImageAlphaInfo::PremultipliedLast.0;
        let Some(context) = (unsafe {
            CGBitmapContextCreate(
                std::ptr::null_mut(),
                width as usize,
                height as usize,
                8,
                (width * 4) as usize,
                Some(&*space),
                bitmap_info,
            )
        }) else {
            return false;
        };
        let rect = CGRect::new(
            CGPoint::new(CGFloat::from(0.0), CGFloat::from(0.0)),
            CGSize::new(CGFloat::from(width as f64), CGFloat::from(height as f64)),
        );
        CGContext::set_rgb_fill_color(
            Some(&context),
            CGFloat::from(0.5),
            CGFloat::from(0.25),
            CGFloat::from(0.75),
            CGFloat::from(1.0),
        );
        CGContext::fill_rect(Some(&context), rect);
        let Some(image) = (unsafe { CGBitmapContextCreateImage(Some(&context)) }) else {
            return false;
        };
        let Some(url) = CFURL::from_file_path(path) else {
            return false;
        };
        let heic_type = CFString::from_str("public.heic");
        let Some(destination) =
            (unsafe { CGImageDestination::with_url(&url, &heic_type, 1, None) })
        else {
            return false;
        };
        unsafe { destination.add_image(&image, None) };
        let ok = unsafe { destination.finalize() };
        ok && path.exists()
    }

    /// macOS integration (#431): design, icon, and legacy fixtures decode
    /// in-process — PSD and ICNS through the host ImageIO runtime, ICO/TGA
    /// either natively or via the `image` crate fallback, and Netpbm PBM
    /// through the `image` crate fallback (ImageIO has no Netpbm codec).
    /// Formats absent from both runtimes error cleanly.
    #[cfg(target_os = "macos")]
    #[test]
    fn seam_decodes_design_icon_and_legacy_fixtures() {
        let dir = std::env::temp_dir().join(format!("omni-design-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let seam = ImageIODecoder;

        // PSD: hand-built flattened composite decodes with exact dimensions.
        let psd = dir.join("art.psd");
        std::fs::write(&psd, psd_fixture(4, 3)).unwrap();
        let probed = seam.probe(&psd).expect("PSD probe");
        assert_eq!((probed.width, probed.height), (4, 3));
        let decoded = seam.decode(&psd, None).expect("PSD decode");
        assert_eq!(image::GenericImageView::dimensions(&decoded), (4, 3));

        // ICNS: hand-built container with a PNG icon element.
        let icns = dir.join("icon.icns");
        std::fs::write(&icns, icns_fixture(&dir)).unwrap();
        let decoded = seam.decode(&icns, None).expect("ICNS decode");
        assert_eq!(image::GenericImageView::dimensions(&decoded), (128, 128));

        // ICO: `image`-crate-written icon decodes through the seam.
        let ico = dir.join("icon.ico");
        image::DynamicImage::new_rgba8(8, 8)
            .save_with_format(&ico, image::ImageFormat::Ico)
            .unwrap();
        let decoded = seam.decode(&ico, None).expect("ICO decode");
        assert_eq!(image::GenericImageView::dimensions(&decoded), (8, 8));

        // TGA: signature-less format decodes via the extension-forced
        // fallback.
        let tga = dir.join("photo.tga");
        image::DynamicImage::new_rgb8(10, 6)
            .save_with_format(&tga, image::ImageFormat::Tga)
            .unwrap();
        let decoded = seam.decode(&tga, None).expect("TGA decode");
        assert_eq!(image::GenericImageView::dimensions(&decoded), (10, 6));

        // PBM: ASCII Netpbm decodes via the `image` crate fallback.
        let pbm = dir.join("bits.pbm");
        std::fs::write(&pbm, b"P1\n4 2\n0 1 1 0\n1 0 0 1\n").unwrap();
        let decoded = seam.decode(&pbm, None).expect("PBM decode");
        assert_eq!(image::GenericImageView::dimensions(&decoded), (4, 2));

        // Bounded decode through the fallback path keeps the aspect ratio.
        let bounded = seam.decode(&tga, Some(5)).expect("bounded TGA decode");
        assert_eq!(image::GenericImageView::dimensions(&bounded), (5, 3));

        // Formats no runtime on the host decodes (XBM) error cleanly.
        let xbm = dir.join("cursor.xbm");
        std::fs::write(&xbm, b"#define cursor_width 8\n#define cursor_height 8\n").unwrap();
        assert!(seam.decode(&xbm, None).is_err(), "XBM must error cleanly");
        assert!(seam.probe(&xbm).is_none());

        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn tiff_pages_preserve_document_order_and_compression() {
    let pages = ImageIODecoder.frame_representations(
        Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/pages.tiff"
        )),
        "TIFF",
    );
    assert_eq!(pages.len(), 2);
    assert_eq!((pages[0].width, pages[0].height), (36, 24));
    assert_eq!((pages[1].width, pages[1].height), (12, 30));
    assert_eq!(pages[0].label(), "Page 1 · PackBits");
    assert_eq!(pages[1].label(), "Page 2 · LZW");
}
