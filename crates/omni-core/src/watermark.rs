//! Image watermarking (#639): a [`WatermarkSpec`] drawn onto straight-alpha
//! RGBA pixels. Shared by `Watermark Image…`, batch jobs and the pipeline
//! watermark step (#637).

use std::path::{Path, PathBuf};

use image::{Rgba, RgbaImage, imageops};

use crate::convert::{OptionValue, OptionValues, ValidationError, parse_color_hex};
use crate::image_markup::draw_text;
use crate::media_transforms::{
    SourceImageFormat, decode_native_image, decode_upright, exceeds_pixel_cap, source_format_for,
};
use crate::pdf_markup::MarkupColor;

/// Longest text mark, in characters.
pub const MAX_TEXT_CHARS: usize = 120;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Anchor {
    TopLeft,
    Top,
    TopRight,
    Left,
    Center,
    Right,
    BottomLeft,
    Bottom,
    BottomRight,
}

impl Anchor {
    /// Row by row.
    pub const ALL: [Self; 9] = [
        Self::TopLeft,
        Self::Top,
        Self::TopRight,
        Self::Left,
        Self::Center,
        Self::Right,
        Self::BottomLeft,
        Self::Bottom,
        Self::BottomRight,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Self::TopLeft => "top-left",
            Self::Top => "top",
            Self::TopRight => "top-right",
            Self::Left => "left",
            Self::Center => "center",
            Self::Right => "right",
            Self::BottomLeft => "bottom-left",
            Self::Bottom => "bottom",
            Self::BottomRight => "bottom-right",
        }
    }

    /// Top-left corner of a `mark` placed on a `canvas`, `margin` from the edges.
    pub fn position(self, canvas: (u32, u32), mark: (u32, u32), margin: u32) -> (i64, i64) {
        let index = Self::ALL.iter().position(|a| *a == self).unwrap_or(8);
        let along = |slot: usize, canvas: u32, mark: u32| {
            let (canvas, mark, margin) = (i64::from(canvas), i64::from(mark), i64::from(margin));
            match slot {
                0 => margin,
                1 => (canvas - mark) / 2,
                _ => canvas - mark - margin,
            }
            .max(0)
        };
        (
            along(index % 3, canvas.0, mark.0),
            along(index / 3, canvas.1, mark.1),
        )
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Mark {
    Text {
        content: String,
        /// Line height in pixels; `None` follows the image height.
        font_size: Option<u32>,
        color: [u8; 3],
    },
    Image {
        path: PathBuf,
        /// Logo width as a fraction of the image width.
        scale: f32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    Anchor(Anchor),
    /// Repeated over the whole image in staggered rows, `spacing` pixels apart.
    Tile {
        spacing: u32,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct WatermarkSpec {
    pub mark: Mark,
    pub placement: Placement,
    /// 0.0 - 1.0.
    pub opacity: f32,
    /// Clockwise.
    pub rotation_deg: f32,
    /// `None` follows the shorter side.
    pub margin_px: Option<u32>,
}

/// Composite `spec` onto `canvas`.
pub fn apply(canvas: &mut RgbaImage, spec: &WatermarkSpec) -> Result<(), String> {
    let (width, height) = canvas.dimensions();
    if width == 0 || height == 0 {
        return Err("The image is empty".into());
    }
    let mut mark = match &spec.mark {
        Mark::Text {
            content,
            font_size,
            color,
        } => text_mark(content, *font_size, *color, (width, height))?,
        Mark::Image { path, scale } => logo_mark(path, *scale, (width, height))?,
    };
    let opacity = spec.opacity.clamp(0.0, 1.0);
    for pixel in mark.pixels_mut() {
        pixel[3] = (f32::from(pixel[3]) * opacity).round() as u8;
    }
    if spec.rotation_deg.rem_euclid(360.0) != 0.0 {
        mark = rotate(&mark, spec.rotation_deg);
    }
    match spec.placement {
        Placement::Anchor(anchor) => {
            let margin = spec
                .margin_px
                .unwrap_or_else(|| (width.min(height) / 50).max(2));
            let (x, y) = anchor.position((width, height), mark.dimensions(), margin);
            composite(canvas, &mark, x, y);
        }
        Placement::Tile { spacing } => {
            let step_x = i64::from(mark.width().saturating_add(spacing).max(8));
            let step_y = i64::from(mark.height().saturating_add(spacing).max(8));
            let (mut y, mut shift) = (i64::from(spacing / 2), 0);
            while y < i64::from(height) {
                let mut x = shift - step_x;
                while x < i64::from(width) {
                    composite(canvas, &mark, x, y);
                    x += step_x;
                }
                y += step_y;
                shift = (shift + step_x / 2) % step_x;
            }
        }
    }
    Ok(())
}

/// Source-over in integers, so an opaque canvas stays exactly opaque.
fn composite(canvas: &mut RgbaImage, mark: &RgbaImage, left: i64, top: i64) {
    for (mx, my, source) in mark.enumerate_pixels() {
        let (x, y) = (left + i64::from(mx), top + i64::from(my));
        let alpha = u32::from(source[3]);
        if alpha == 0
            || x < 0
            || y < 0
            || x >= i64::from(canvas.width())
            || y >= i64::from(canvas.height())
        {
            continue;
        }
        let pixel = canvas.get_pixel_mut(x as u32, y as u32);
        // Weights in 255ths of 255ths.
        let over = alpha * 255;
        let under = u32::from(pixel[3]) * (255 - alpha);
        let total = over + under;
        for c in 0..3 {
            let sum = u32::from(source[c]) * over + u32::from(pixel[c]) * under;
            pixel[c] = ((sum + total / 2) / total) as u8;
        }
        pixel[3] = ((total + 127) / 255) as u8;
    }
}

/// `content` as a tight stamp over a one-step shadow, fitted to the width.
pub(crate) fn text_mark(
    content: &str,
    font_size: Option<u32>,
    color: [u8; 3],
    (width, height): (u32, u32),
) -> Result<RgbaImage, String> {
    let content = content.trim();
    let chars = content.chars().count();
    if chars == 0 || chars > MAX_TEXT_CHARS {
        return Err(format!(
            "Watermark text is 1 to {MAX_TEXT_CHARS} characters"
        ));
    }
    let line = font_size
        .unwrap_or_else(|| (height / 20).clamp(8, 400))
        .clamp(6, 2000);
    let room = (chars as u32 + 2).saturating_mul(line).min(16_000);
    let shadow = (line / 16).max(1);
    let mut layer = RgbaImage::new(room, line + shadow);
    let [r, g, b] = color;
    let black = MarkupColor { r: 0, g: 0, b: 0 };
    for (offset, color) in [(shadow, black), (0, MarkupColor { r, g, b })] {
        let rect = (
            f64::from(offset),
            f64::from(offset),
            f64::from(room - offset),
            f64::from(line),
        );
        if !draw_text(&mut layer, content, rect, color, false) {
            return Err("No system font can draw this watermark".into());
        }
    }
    let used = (0..room)
        .rev()
        .find(|&x| (0..layer.height()).any(|y| layer.get_pixel(x, y)[3] > 0))
        .map_or(1, |x| x + 1);
    let mark = imageops::crop_imm(&layer, 0, 0, used, layer.height()).to_image();
    let widest = width.saturating_sub(width / 20).max(1);
    Ok(if mark.width() > widest {
        let scaled =
            (u64::from(mark.height()) * u64::from(widest) / u64::from(mark.width())).max(1);
        imageops::resize(&mark, widest, scaled as u32, imageops::Triangle)
    } else {
        mark
    })
}

fn logo_mark(path: &Path, scale: f32, (width, height): (u32, u32)) -> Result<RgbaImage, String> {
    if !path.is_file() {
        return Err(format!("Logo image not found: {}", path.display()));
    }
    let logo = load(path).map_err(|e| format!("Logo image: {e}"))?;
    let wanted = (f64::from(width) * f64::from(scale.clamp(0.01, 1.0))).max(1.0);
    // Never taller than the image either.
    let factor =
        (wanted / f64::from(logo.width())).min(f64::from(height) / f64::from(logo.height()));
    let side = |v: u32| ((f64::from(v) * factor).round() as u32).max(1);
    let size = (side(logo.width()), side(logo.height()));
    Ok(crate::media_transforms::resize_rgba(logo, size.0, size.1))
}

/// Upright pixels of any raster source, within the pixel cap.
pub fn load(path: &Path) -> Result<RgbaImage, String> {
    if source_format_for(path).is_some_and(SourceImageFormat::is_native_decode_only) {
        return Ok(decode_native_image(path, None)?.into_rgba8());
    }
    // By content, as decoding goes: a misnamed file must not skip the cap.
    let header = image::ImageReader::open(path)
        .map_err(|e| e.to_string())?
        .with_guessed_format()
        .map_err(|e| e.to_string())?
        .into_dimensions();
    if header.is_ok_and(|(w, h)| exceeds_pixel_cap(w.into(), h.into())) {
        return Err(crate::image_encode::TOO_LARGE.into());
    }
    // ICNS, JPEG 2000, PSD and the like have no header `image` reads; the
    // system decodes them, so cap what comes back.
    let decoded = decode_upright(path)?;
    if exceeds_pixel_cap(decoded.width().into(), decoded.height().into()) {
        return Err(crate::image_encode::TOO_LARGE.into());
    }
    Ok(decoded)
}

/// `mark` turned clockwise about its centre, grown to hold the corners.
fn rotate(mark: &RgbaImage, degrees: f32) -> RgbaImage {
    let (sin, cos) = degrees.to_radians().sin_cos();
    let (w, h) = (mark.width() as f32, mark.height() as f32);
    let out_w = (w * cos.abs() + h * sin.abs() - 0.01).ceil().max(1.0);
    let out_h = (w * sin.abs() + h * cos.abs() - 0.01).ceil().max(1.0);
    RgbaImage::from_fn(out_w as u32, out_h as u32, |x, y| {
        let dx = x as f32 + 0.5 - out_w / 2.0;
        let dy = y as f32 + 0.5 - out_h / 2.0;
        let sx = dx * cos + dy * sin + w / 2.0 - 0.5;
        let sy = dy * cos - dx * sin + h / 2.0 - 0.5;
        sample(mark, sx, sy)
    })
}

/// Bilinear, alpha-weighted so transparent neighbours do not darken edges.
fn sample(image: &RgbaImage, x: f32, y: f32) -> Rgba<u8> {
    let (x0, y0) = (x.floor(), y.floor());
    let mut sum = [0.0f32; 4];
    for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
        let (px, py) = (x0 as i64 + dx, y0 as i64 + dy);
        if px < 0 || py < 0 || px >= i64::from(image.width()) || py >= i64::from(image.height()) {
            continue;
        }
        let wx = if dx == 1 { x - x0 } else { 1.0 - (x - x0) };
        let wy = if dy == 1 { y - y0 } else { 1.0 - (y - y0) };
        let p = image.get_pixel(px as u32, py as u32).0;
        let alpha = f32::from(p[3]) * wx * wy;
        for c in 0..3 {
            sum[c] += f32::from(p[c]) * alpha;
        }
        sum[3] += alpha;
    }
    if sum[3] <= 0.0 {
        return Rgba([0, 0, 0, 0]);
    }
    let channel = |c: usize| (sum[c] / sum[3]).round().clamp(0.0, 255.0) as u8;
    Rgba([
        channel(0),
        channel(1),
        channel(2),
        sum[3].round().clamp(0.0, 255.0) as u8,
    ])
}

fn int(values: &OptionValues, key: &str, default: i64) -> i64 {
    values
        .get(key)
        .and_then(OptionValue::as_int)
        .unwrap_or(default)
}

fn string<'a>(values: &'a OptionValues, key: &str) -> &'a str {
    values
        .get(key)
        .and_then(|v| v.as_choice().or_else(|| v.as_text()))
        .unwrap_or_default()
}

/// The spec in a `Watermark Image…` form, `None` for any other route's values.
pub fn spec_from_values(values: &OptionValues) -> Option<WatermarkSpec> {
    if !values.contains_key("wm_type") {
        return None;
    }
    let mark = if string(values, "wm_type") == "image" {
        Mark::Image {
            path: PathBuf::from(string(values, "wm_logo").trim()),
            scale: int(values, "wm_logo_width", 20) as f32 / 100.0,
        }
    } else {
        Mark::Text {
            content: string(values, "wm_text").to_owned(),
            font_size: u32::try_from(int(values, "wm_font_size", 0))
                .ok()
                .filter(|&s| s > 0),
            color: parse_color_hex(string(values, "wm_color")).unwrap_or([255, 255, 255]),
        }
    };
    let position = string(values, "wm_position");
    let (placement, rotation) = if position == "tile" {
        let spacing = int(values, "wm_spacing", 80).max(0) as u32;
        (
            Placement::Tile { spacing },
            int(values, "wm_tile_angle", -30),
        )
    } else {
        let anchor = Anchor::ALL
            .into_iter()
            .find(|a| a.key() == position)
            .unwrap_or(Anchor::BottomRight);
        (Placement::Anchor(anchor), int(values, "wm_rotation", 0))
    };
    Some(WatermarkSpec {
        mark,
        placement,
        opacity: int(values, "wm_opacity", 50) as f32 / 100.0,
        rotation_deg: rotation as f32,
        margin_px: Some(int(values, "wm_margin", 16).max(0) as u32),
    })
}

/// What the form still needs before it can run.
pub(crate) fn bounds_errors(values: &OptionValues) -> Option<ValidationError> {
    match spec_from_values(values)?.mark {
        Mark::Text { content, .. } if content.trim().is_empty() => Some(ValidationError {
            key: "wm_text",
            message: "Enter the watermark text".into(),
        }),
        Mark::Image { path, .. } if !path.is_file() => Some(ValidationError {
            key: "wm_logo",
            message: "Choose a logo image file".into(),
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
