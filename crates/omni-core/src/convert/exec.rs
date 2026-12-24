//! Execution helpers bridging [`crate::convert`] options to the existing
//! pure-Rust image, text/config, and audio converters. Every function writes
//! only to a caller-provided staged path and never modifies the source file.

use super::FormatId;
use super::schema::{OptionValue, OptionValues, parse_color_hex};
use crate::audio_edit::convert::{
    Conversion as AudioConversion, Stage as AudioStage, Target as AudioTarget,
};
use crate::export::Export;
use crate::image_encode::{
    ColorSpace, EncodeOptions, FitMode, ImageEncoder, TOO_LARGE, TiffCompression, apply_fit,
    platform_encoder,
};
use crate::image_export::{ExportFormat, flatten};
use crate::media_transforms::{
    SourceImageFormat, decode_native_image, decode_upright, exceeds_pixel_cap, resize_rgba,
    source_format_for,
};
use image::{DynamicImage, ImageFormat as ImgFmt, RgbaImage};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

fn opt_int(values: &OptionValues, key: &str, default: i64) -> i64 {
    values
        .get(key)
        .and_then(OptionValue::as_int)
        .unwrap_or(default)
}

fn opt_bool(values: &OptionValues, key: &str, default: bool) -> bool {
    values
        .get(key)
        .and_then(OptionValue::as_bool)
        .unwrap_or(default)
}

fn opt_choice<'a>(values: &'a OptionValues, key: &str, default: &'a str) -> &'a str {
    values
        .get(key)
        .and_then(OptionValue::as_choice)
        .unwrap_or(default)
}

fn opt_matte(values: &OptionValues) -> [u8; 3] {
    values
        .get("matte")
        .and_then(OptionValue::as_text)
        .and_then(parse_color_hex)
        .unwrap_or([255, 255, 255])
}

/// Renders an SVG file to straight-alpha pixels at its own size. The renderer
/// lives in the app crate, which registers it here.
pub type SvgRasterizer = fn(&Path) -> Result<RgbaImage, String>;

static SVG_RASTERIZER: OnceLock<SvgRasterizer> = OnceLock::new();

pub fn set_svg_rasterizer(rasterizer: SvgRasterizer) {
    let _ = SVG_RASTERIZER.set(rasterizer);
}

/// Targets the built-in Rust encoders cannot write at all.
fn needs_platform(target: FormatId) -> bool {
    matches!(
        target,
        FormatId::Heic | FormatId::Avif | FormatId::Jpeg2000 | FormatId::Gif
    )
}

fn encode_options(target: FormatId, values: &OptionValues) -> Option<EncodeOptions> {
    let format = match target {
        FormatId::Png => ExportFormat::Png,
        FormatId::Jpeg => ExportFormat::Jpeg,
        FormatId::Tiff => ExportFormat::Tiff,
        FormatId::Heic => ExportFormat::Heic,
        FormatId::Avif => ExportFormat::Avif,
        FormatId::Jpeg2000 => ExportFormat::Jpeg2000,
        FormatId::Gif => ExportFormat::Gif,
        _ => return None,
    };
    let mut options = EncodeOptions::new(format);
    options.quality = opt_int(values, "quality", 85).clamp(1, 100) as u8;
    options.progressive = opt_bool(values, "progressive", false);
    options.tiff_compression = match opt_choice(values, "tiff_compression", "none") {
        "lzw" => TiffCompression::Lzw,
        "deflate" => TiffCompression::Deflate,
        _ => TiffCompression::None,
    };
    options.dpi = u32::try_from(opt_int(values, "dpi", 0))
        .ok()
        .filter(|&dpi| dpi > 0);
    options.color_space = match opt_choice(values, "color_space", "srgb") {
        "p3" => ColorSpace::DisplayP3,
        "gray" => ColorSpace::Grayscale,
        _ => ColorSpace::Srgb,
    };
    options.matte = opt_matte(values);
    Some(options)
}

fn fit_request(values: &OptionValues) -> Option<((u32, u32), FitMode)> {
    let mode = match opt_choice(values, "fit", "none") {
        "max" => FitMode::Max,
        "crop" => FitMode::Crop,
        "scale" => FitMode::Scale,
        "pad" => FitMode::Pad {
            color: values
                .get("pad_color")
                .and_then(OptionValue::as_text)
                .and_then(parse_color_hex)
                .unwrap_or([255, 255, 255]),
        },
        _ => return None,
    };
    match values.get("fit_size") {
        Some(&OptionValue::Dimensions { width, height, .. }) => Some(((width, height), mode)),
        _ => None,
    }
}

/// Convert or optimize an image at `source` into `staged` using the validated
/// option values. Re-encodes decoded pixels, so EXIF/XMP/IPTC metadata are
/// always stripped. Never modifies `source`.
pub fn execute_image(
    source: &Path,
    staged: &Path,
    target: FormatId,
    values: &OptionValues,
) -> Result<(), String> {
    execute_image_with(source, staged, target, values, platform_encoder())
}

/// [`execute_image`] with the platform encoder injected.
pub fn execute_image_with(
    source: &Path,
    staged: &Path,
    target: FormatId,
    values: &OptionValues,
    platform: Option<&dyn ImageEncoder>,
) -> Result<(), String> {
    let quality = opt_int(values, "quality", 85).clamp(1, 100) as u8;
    let keep_alpha = opt_bool(values, "keep_alpha", true);
    let matte = opt_matte(values);
    let resize_percent = opt_int(values, "resize_percent", 100).clamp(10, 100) as f64 / 100.0;

    let mut rgba = if FormatId::from_path(source) == Some(FormatId::Svg) {
        let rasterize = SVG_RASTERIZER
            .get()
            .ok_or("SVG rendering is unavailable in this process")?;
        rasterize(source)?
    } else if source_format_for(source).is_some_and(SourceImageFormat::is_native_decode_only) {
        decode_native_image(source, None)?.into_rgba8()
    } else {
        let (w, h) = image::image_dimensions(source).unwrap_or_default();
        if exceeds_pixel_cap(u64::from(w), u64::from(h)) {
            return Err(TOO_LARGE.into());
        }
        decode_upright(source)?
    };

    if exceeds_pixel_cap(u64::from(rgba.width()), u64::from(rgba.height())) {
        return Err(TOO_LARGE.into());
    }

    if resize_percent < 0.999 {
        let new_w = (f64::from(rgba.width()) * resize_percent).round().max(1.0) as u32;
        let new_h = (f64::from(rgba.height()) * resize_percent).round().max(1.0) as u32;
        rgba = resize_rgba(rgba, new_w, new_h);
    }
    if let Some((size, mode)) = fit_request(values) {
        rgba = apply_fit(rgba, size, mode)?;
    }

    let must_flatten = !target.supports_alpha() || !keep_alpha;
    if must_flatten {
        rgba = flatten(rgba, matte);
    }

    // The built-in encoders stay in charge of PNG and JPEG unless an option
    // only the platform honors is set.
    let platform_options = encode_options(target, values).filter(|o| {
        needs_platform(target)
            || (target == FormatId::Tiff && platform.is_some())
            || o.progressive
            || o.dpi.is_some()
            || o.color_space != ColorSpace::Srgb
            || o.tiff_compression != TiffCompression::None
    });
    let platform_bytes = match platform_options {
        Some(options) => {
            let encoder = platform.ok_or("These output options need macOS ImageIO")?;
            Some(encoder.encode(rgba.clone(), &options)?)
        }
        None if needs_platform(target) => {
            return Err(format!("{} output needs macOS ImageIO", target.label()));
        }
        None => None,
    };

    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(staged)
        .map_err(|e| e.to_string())?;
    let mut writer = std::io::BufWriter::new(file);
    let encoded = match target {
        _ if platform_bytes.is_some() => writer
            .write_all(&platform_bytes.unwrap_or_default())
            .map_err(|e| e.to_string()),
        FormatId::Jpeg => {
            let mut encoder =
                image::codecs::jpeg::JpegEncoder::new_with_quality(&mut writer, quality);
            encoder
                .encode_image(&DynamicImage::ImageRgba8(rgba))
                .map_err(|e| e.to_string())
        }
        FormatId::Png => {
            let encoder = image::codecs::png::PngEncoder::new_with_quality(
                &mut writer,
                image::codecs::png::CompressionType::Default,
                image::codecs::png::FilterType::Up,
            );
            DynamicImage::ImageRgba8(rgba)
                .write_with_encoder(encoder)
                .map_err(|e| e.to_string())
        }
        FormatId::WebP => DynamicImage::ImageRgba8(rgba)
            .write_to(&mut writer, ImgFmt::WebP)
            .map_err(|e| e.to_string()),
        FormatId::Bmp => DynamicImage::ImageRgba8(rgba)
            .write_to(&mut writer, ImgFmt::Bmp)
            .map_err(|e| e.to_string()),
        FormatId::Tiff => DynamicImage::ImageRgba8(rgba)
            .write_to(&mut writer, ImgFmt::Tiff)
            .map_err(|e| e.to_string()),
        other => Err(format!(
            "Built-in image encoder does not support {}",
            other.label()
        )),
    };
    let result = match encoded {
        Ok(()) => writer.flush().map_err(|e| e.to_string()).and_then(|()| {
            let file = writer.into_inner().map_err(|e| e.error().to_string())?;
            file.sync_all().map_err(|e| e.to_string())
        }),
        Err(err) => Err(err),
    };
    if result.is_err() {
        let _ = std::fs::remove_file(staged);
    }
    result
}

/// Convert or optimize text/config `content` into bytes using the registered
/// [`Export`] provider plus optional line-ending / encoding normalization.
pub fn execute_text(
    export: Export,
    source_ext: &str,
    content: &str,
    values: &OptionValues,
) -> Result<Vec<u8>, String> {
    let ext = source_ext.to_ascii_lowercase();
    let mut bytes = export
        .convert(&ext, content)
        .map_err(|e| format!("{e:#}"))?;
    if matches!(export, Export::BinaryPlist) {
        return Ok(bytes);
    }
    let line_endings = opt_choice(values, "line_endings", "preserve");
    if line_endings != "preserve" {
        let text = String::from_utf8(bytes).map_err(|e| e.to_string())?;
        let lf = text.replace("\r\n", "\n").replace('\r', "\n");
        let normalized = if line_endings == "crlf" {
            lf.replace('\n', "\r\n")
        } else {
            lf
        };
        bytes = normalized.into_bytes();
    }
    if opt_choice(values, "encoding", "utf8") == "utf16le" {
        let text = String::from_utf8(bytes).map_err(|e| e.to_string())?;
        bytes = Export::Utf16
            .convert(&ext, &text)
            .map_err(|e| format!("{e:#}"))?;
    }
    Ok(bytes)
}

/// Execute a registered FFmpeg audio conversion into a private [`AudioStage`]
/// created beside `parent`, returning the staged output path and keeping the
/// stage alive until the caller publishes it.
pub fn execute_audio(
    source: &Path,
    parent: &Path,
    base_target: AudioTarget,
    values: &OptionValues,
    cancelled: &dyn Fn() -> bool,
) -> Result<(AudioStage, PathBuf), String> {
    let target = match base_target {
        AudioTarget::Wav(_) => {
            let depth = opt_choice(values, "bit_depth", "16")
                .parse::<u32>()
                .unwrap_or(16);
            AudioTarget::Wav(depth)
        }
        other => other,
    };
    let bitrate_kbps = values
        .get("bitrate")
        .and_then(OptionValue::as_choice)
        .and_then(|s| s.parse::<u32>().ok());
    let strip_metadata = opt_bool(values, "strip_metadata", true);
    let stage = AudioStage::new(parent).map_err(|e| format!("{e:#}"))?;
    let conversion = AudioConversion {
        target,
        stream: 0,
        solo: None,
        range_ms: None,
        tags: None,
    };
    let staged = conversion
        .execute_with_options(source, &stage, bitrate_kbps, strip_metadata, cancelled)
        .map_err(|e| format!("{e:#}"))?;
    Ok((stage, staged))
}
