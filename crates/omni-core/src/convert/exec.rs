//! Execution helpers bridging [`crate::convert`] options to the existing
//! pure-Rust image, text/config, and audio converters. Every function writes
//! only to a caller-provided staged path and never modifies the source file.

use super::FormatId;
use super::schema::{OptionValue, OptionValues, parse_color_hex};
use crate::animation_convert::{AnimationOptions, convert_animation, keeps_animation};
use crate::audio_edit::convert::{Stage as AudioStage, Target as AudioTarget, export_with_tools};
use crate::audio_edit::options::AudioExportOptions;
use crate::export::Export;
use crate::icon_bundle::{ICNS_SIZES, ICO_SIZES, encode_icns, encode_ico};
use crate::image_encode::{
    ColorSpace, EncodeOptions, FitMode, ImageEncoder, TOO_LARGE, TiffCompression, apply_fit,
    platform_encoder,
};
use crate::image_export::{ExportFormat, flatten};
use crate::media_transforms::{
    SourceImageFormat, decode_native_image, decode_upright, exceeds_pixel_cap, exif_orientation,
    resize_rgba, source_format_for,
};
use crate::raster_optimize::{encode_webp, optimize_png, quantize};
use crate::tools::ToolRegistry;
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

/// How large to draw an SVG.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SvgSize {
    /// Its own size, scaled up until the longer side reaches this many pixels.
    AtLeast(u32),
    /// A multiple of its own size.
    Scale(f64),
    /// Exactly this canvas, the drawing fitted and centred.
    Canvas(u32, u32),
}

/// Renders an SVG file to straight-alpha pixels. The renderer lives in the app
/// crate, which registers it here.
pub type SvgRasterizer = fn(&Path, SvgSize) -> Result<RgbaImage, String>;

static SVG_RASTERIZER: OnceLock<SvgRasterizer> = OnceLock::new();

pub fn set_svg_rasterizer(rasterizer: SvgRasterizer) {
    let _ = SVG_RASTERIZER.set(rasterizer);
}

/// An SVG drawn with its longer side at least `side` pixels.
pub(crate) fn rasterize_svg_at_least(path: &Path, side: u32) -> Result<RgbaImage, String> {
    let rasterize = SVG_RASTERIZER
        .get()
        .ok_or("SVG rendering is unavailable in this process")?;
    rasterize(path, SvgSize::AtLeast(side))
}

fn svg_size(values: &OptionValues) -> SvgSize {
    match opt_choice(values, "svg_size_by", "natural") {
        "scale" => SvgSize::Scale(opt_int(values, "svg_scale", 2).clamp(1, 4) as f64),
        "dpi" => SvgSize::Scale(opt_int(values, "svg_dpi", 96).clamp(36, 1200) as f64 / 96.0),
        "size" => match values.get("svg_box") {
            Some(&OptionValue::Dimensions { width, height, .. }) => SvgSize::Canvas(width, height),
            _ => SvgSize::AtLeast(0),
        },
        _ => SvgSize::AtLeast(0),
    }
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
    let mut dpi = opt_int(values, "dpi", 0);
    // A drawing rendered for a print density is tagged with that density.
    if dpi == 0 && opt_choice(values, "svg_size_by", "natural") == "dpi" {
        dpi = opt_int(values, "svg_dpi", 0);
    }
    options.dpi = u32::try_from(dpi).ok().filter(|&dpi| dpi > 0);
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
    let icon_sizes = icon_sizes(target, values);
    let watermark = crate::watermark::spec_from_values(values);

    if watermark.is_some()
        && crate::viewer::inspect_image_animation(source).is_some_and(|a| a.is_animated())
    {
        return Err("Animated images are not watermarked".into());
    }
    if watermark.is_none() && keeps_animation(source, target) {
        return write_staged(staged, &animated(source, target, values)?);
    }

    if let Some(level) = direct_png_level(source, target, values) {
        let bytes = std::fs::read(source).map_err(|e| e.to_string())?;
        return write_staged(staged, &optimize_png(&bytes, level)?);
    }

    let mut rgba = if FormatId::from_path(source) == Some(FormatId::Svg) {
        let rasterize = SVG_RASTERIZER
            .get()
            .ok_or("SVG rendering is unavailable in this process")?;
        let largest = icon_sizes.iter().flatten().copied().max();
        let size = match largest {
            Some(side) => SvgSize::AtLeast(side),
            None => svg_size(values),
        };
        rasterize(source, size)?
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

    if let Some(sizes) = icon_sizes {
        let bytes = if target == FormatId::Ico {
            encode_ico(&rgba, &sizes)?
        } else {
            encode_icns(&rgba, &sizes)?
        };
        return write_staged(staged, &bytes);
    }

    if let Some(spec) = &watermark {
        crate::watermark::apply(&mut rgba, spec)?;
    }

    let must_flatten = !target.supports_alpha() || !keep_alpha;
    if must_flatten {
        rgba = flatten(rgba, matte);
    }

    if target == FormatId::Png && opt_bool(values, "quantize", false) {
        let colors = opt_int(values, "colors", 256).clamp(2, 256) as usize;
        rgba = quantize(rgba, colors);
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

    if let Some(bytes) = platform_bytes {
        return match png_level(values) {
            Some(level) if target == FormatId::Png => {
                write_staged(staged, &optimize_png(&bytes, level)?)
            }
            _ => write_staged(staged, &bytes),
        };
    }

    let mut writer = std::io::Cursor::new(Vec::new());
    match target {
        FormatId::Jpeg => {
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut writer, quality)
                .encode_image(&DynamicImage::ImageRgba8(rgba))
                .map_err(|e| e.to_string())?;
        }
        FormatId::Png => {
            let encoder = image::codecs::png::PngEncoder::new_with_quality(
                &mut writer,
                image::codecs::png::CompressionType::Default,
                image::codecs::png::FilterType::Up,
            );
            DynamicImage::ImageRgba8(rgba)
                .write_with_encoder(encoder)
                .map_err(|e| e.to_string())?;
        }
        FormatId::WebP => {
            let lossless = opt_bool(values, "lossless", true);
            return write_staged(staged, &encode_webp(&rgba, lossless, quality)?);
        }
        FormatId::Bmp => DynamicImage::ImageRgba8(rgba)
            .write_to(&mut writer, ImgFmt::Bmp)
            .map_err(|e| e.to_string())?,
        FormatId::Tiff => DynamicImage::ImageRgba8(rgba)
            .write_to(&mut writer, ImgFmt::Tiff)
            .map_err(|e| e.to_string())?,
        other => {
            return Err(format!(
                "Built-in image encoder does not support {}",
                other.label()
            ));
        }
    }
    let bytes = writer.into_inner();
    match png_level(values) {
        Some(level) if target == FormatId::Png => {
            write_staged(staged, &optimize_png(&bytes, level)?)
        }
        _ => write_staged(staged, &bytes),
    }
}

/// Re-encode an animated GIF or WebP, resizing and flattening every frame as
/// the form asks.
fn animated(source: &Path, target: FormatId, values: &OptionValues) -> Result<Vec<u8>, String> {
    if opt_choice(values, "color_space", "srgb") != "srgb" {
        return Err("Color space conversion is not available for animations".into());
    }
    let options = AnimationOptions {
        plays: match opt_choice(values, "loop", "source") {
            "forever" => Some(0),
            "custom" => Some(opt_int(values, "loop_count", 1).clamp(1, 65_535) as u32),
            _ => None,
        },
        colors: opt_int(values, "colors", 256).clamp(2, 256) as u16,
        lossless: opt_bool(values, "lossless", true),
        quality: opt_int(values, "quality", 85).clamp(1, 100) as u8,
    };
    let percent = opt_int(values, "resize_percent", 100).clamp(10, 100) as f64 / 100.0;
    let flattened = !opt_bool(values, "keep_alpha", true);
    convert_animation(source, target, options, |mut pixels| {
        if percent < 0.999 {
            let side = |v: u32| (f64::from(v) * percent).round().max(1.0) as u32;
            let size = (side(pixels.width()), side(pixels.height()));
            pixels = resize_rgba(pixels, size.0, size.1);
        }
        if let Some((size, mode)) = fit_request(values) {
            pixels = apply_fit(pixels, size, mode)?;
        }
        if flattened {
            pixels = flatten(pixels, opt_matte(values));
        }
        Ok(pixels)
    })
}

/// oxipng preset, present only on routes that optimize.
fn png_level(values: &OptionValues) -> Option<u8> {
    values
        .get("optimize_level")
        .and_then(OptionValue::as_int)
        .map(|level| level.clamp(0, 6) as u8)
}

/// The level to run oxipng straight on the source bytes, which keeps 16-bit
/// depth, animation and the colour profile. `None` when any option changes
/// pixels or the file needs turning upright.
fn direct_png_level(source: &Path, target: FormatId, values: &OptionValues) -> Option<u8> {
    let level = png_level(values)?;
    let untouched = target == FormatId::Png
        && source_format_for(source) == Some(SourceImageFormat::Png)
        && exif_orientation(source) == 1
        && !opt_bool(values, "quantize", false)
        && opt_bool(values, "keep_alpha", true)
        && opt_int(values, "resize_percent", 100) >= 100
        && fit_request(values).is_none()
        && opt_int(values, "dpi", 0) == 0
        && opt_choice(values, "color_space", "srgb") == "srgb";
    let within_cap =
        image::image_dimensions(source).is_ok_and(|(w, h)| !exceeds_pixel_cap(w.into(), h.into()));
    (untouched && within_cap).then_some(level)
}

/// The requested slots of an icon target, `None` for other targets.
fn icon_sizes(target: FormatId, values: &OptionValues) -> Option<Vec<u32>> {
    let all: &[u32] = match target {
        FormatId::Ico => &ICO_SIZES,
        FormatId::Icns => &ICNS_SIZES,
        _ => return None,
    };
    Some(
        all.iter()
            .copied()
            .filter(|size| opt_bool(values, &format!("size_{size}"), true))
            .collect(),
    )
}

/// Exclusively create `staged` and write `bytes`, leaving nothing on failure.
fn write_staged(staged: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(staged)
        .map_err(|e| e.to_string())?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    written.map_err(|e| {
        let _ = std::fs::remove_file(staged);
        e.to_string()
    })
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
    tools: &ToolRegistry,
    source: &Path,
    parent: &Path,
    base_target: AudioTarget,
    values: &OptionValues,
    cancelled: &dyn Fn() -> bool,
) -> Result<(AudioStage, PathBuf), String> {
    let options = AudioExportOptions::from_values(base_target, values)?;
    let stage = AudioStage::new(parent).map_err(|e| format!("{e:#}"))?;
    let staged = export_with_tools(tools, source, &stage, &options, cancelled)
        .map_err(|e| format!("{e:#}"))?;
    Ok((stage, staged))
}

/// `Watermark…` over a PDF (#583): the image form's values, in points.
pub fn execute_pdf_stamp(
    source: &std::path::Path,
    staged: &std::path::Path,
    values: &super::OptionValues,
) -> Result<(), String> {
    let spec = crate::watermark::spec_from_values(values).ok_or("Missing watermark settings")?;
    let bytes = std::fs::read(source).map_err(|e| e.to_string())?;
    let rewrite =
        crate::pdf_stamp::Rewrite::Watermark(crate::pdf_stamp::Watermark::from_raster(&spec));
    let output = crate::pdf_stamp::apply(&bytes, &rewrite)?;
    std::fs::write(staged, output).map_err(|e| e.to_string())
}
