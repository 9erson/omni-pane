//! Execution helpers bridging [`crate::convert`] options to the existing
//! pure-Rust image, text/config, and audio converters. Every function writes
//! only to a caller-provided staged path and never modifies the source file.

use super::FormatId;
use super::schema::{OptionValue, OptionValues, parse_color_hex};
use crate::audio_edit::convert::{
    Conversion as AudioConversion, Stage as AudioStage, Target as AudioTarget,
};
use crate::export::Export;
use crate::media_transforms::{
    SourceImageFormat, decode_native_image, exceeds_pixel_cap, exif_orientation, oriented_rgba,
    resize_rgba, source_format_for,
};
use image::{DynamicImage, ImageFormat as ImgFmt, Rgba, RgbaImage};
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};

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

/// Convert or optimize a raster image at `source` into `staged` using the
/// validated option values. Re-encodes decoded pixels, so EXIF/XMP/IPTC
/// metadata are always stripped. Never modifies `source`.
pub fn execute_image(
    source: &Path,
    staged: &Path,
    target: FormatId,
    values: &OptionValues,
) -> Result<(), String> {
    let quality = opt_int(values, "quality", 85).clamp(1, 100) as u8;
    let keep_alpha = opt_bool(values, "keep_alpha", true);
    let matte = opt_matte(values);
    let resize_percent = opt_int(values, "resize_percent", 100).clamp(10, 100) as f64 / 100.0;

    let mut rgba =
        if source_format_for(source).is_some_and(SourceImageFormat::is_native_decode_only) {
            let decoded = decode_native_image(source, None)?;
            decoded.into_rgba8()
        } else {
            let bytes = std::fs::read(source).map_err(|e| e.to_string())?;
            let reader = image::ImageReader::new(Cursor::new(&bytes))
                .with_guessed_format()
                .map_err(|e| e.to_string())?;
            if let Ok((w, h)) = reader.into_dimensions()
                && exceeds_pixel_cap(u64::from(w), u64::from(h))
            {
                return Err("Image exceeds the 50-megapixel limit".into());
            }
            let decoded = image::ImageReader::new(Cursor::new(&bytes))
                .with_guessed_format()
                .map_err(|e| e.to_string())?
                .decode()
                .map_err(|e| e.to_string())?;
            oriented_rgba(decoded, exif_orientation(source))
        };

    if exceeds_pixel_cap(u64::from(rgba.width()), u64::from(rgba.height())) {
        return Err("Image exceeds the 50-megapixel limit".into());
    }

    if resize_percent < 0.999 {
        let new_w = (f64::from(rgba.width()) * resize_percent).round().max(1.0) as u32;
        let new_h = (f64::from(rgba.height()) * resize_percent).round().max(1.0) as u32;
        rgba = resize_rgba(rgba, new_w, new_h);
    }

    let must_flatten = !target.supports_alpha() || !keep_alpha;
    if must_flatten {
        let mut flat = RgbaImage::from_pixel(
            rgba.width(),
            rgba.height(),
            Rgba([matte[0], matte[1], matte[2], 255]),
        );
        image::imageops::overlay(&mut flat, &rgba, 0, 0);
        rgba = flat;
    }

    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(staged)
        .map_err(|e| e.to_string())?;
    let mut writer = std::io::BufWriter::new(file);
    let encoded = match target {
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
