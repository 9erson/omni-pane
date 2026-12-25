//! The pure half of page screenshots (#633): the sheet's options, the tile
//! plan and its 50-megapixel cap, and the composition and encoding of the
//! tiles. `omni-pane::web_capture` drives WebKit.

pub mod website;

use image::{RgbaImage, imageops};

use crate::convert::{
    EngineAvailability, EngineTier, FormatId, OperationKind, OptionField, OptionKind, OptionSchema,
    OptionValue, OptionValues, RouteProvider, TargetOption, VisibilityCondition,
};
use crate::image_encode::{EncodeOptions, platform_encoder};
use crate::image_export::{DEFAULT_QUALITY, ExportFormat};
use crate::media_transforms::{exceeds_pixel_cap, resize_rgba};

pub const UNAVAILABLE: &str =
    "Capture Page Screenshot needs macOS WebKit (unavailable on this platform)";

/// WebP cannot store a longer side.
const WEBP_MAX_SIDE: u64 = 16_383;
/// JPEG cannot store a longer side.
const JPEG_MAX_SIDE: u64 = 65_535;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Area {
    #[default]
    Viewport,
    FullPage,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaptureSetup {
    pub format: ExportFormat,
    /// 1-100, for JPEG and WebP.
    pub quality: u8,
    pub area: Area,
    /// Output pixels per point: 1 or 2.
    pub scale: u32,
    /// Window size a document renders in; a live view keeps its own.
    pub window: (u32, u32),
}

impl CaptureSetup {
    /// Read the sheet's values; missing or unknown ones keep the default.
    pub fn from_values(target: FormatId, values: &OptionValues) -> Self {
        let text = |key| match values.get(key) {
            Some(OptionValue::Choice(v)) => v.as_str(),
            _ => "",
        };
        Self {
            format: match target {
                FormatId::Jpeg => ExportFormat::Jpeg,
                FormatId::WebP => ExportFormat::WebP,
                _ => ExportFormat::Png,
            },
            quality: match values.get("quality") {
                Some(OptionValue::Int(q)) => (*q).clamp(1, 100) as u8,
                _ => DEFAULT_QUALITY,
            },
            area: match text("area") {
                "full" => Area::FullPage,
                _ => Area::Viewport,
            },
            scale: if text("scale") == "1" { 1 } else { 2 },
            window: match text("window") {
                "tablet" => (768, 1024),
                "mobile" => (390, 844),
                _ => (1440, 900),
            },
        }
    }
}

/// How to cover a page with shots of its window.
#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    /// Output pixels.
    pub width: u32,
    pub height: u32,
    /// Scroll offsets in points; every `x` is shot at every `y`.
    pub xs: Vec<f64>,
    pub ys: Vec<f64>,
}

/// Offsets covering `content` with a window of `view`; the last one ends at
/// the content's end.
fn offsets(content: f64, view: f64) -> Vec<f64> {
    let count = (content / view).ceil().max(1.0) as usize;
    (0..count)
        .map(|i| (i as f64 * view).min(content - view).max(0.0))
        .collect()
}

/// Plan a capture of a `content` page seen through a `view` window, both in
/// points. Refuses an oversized output before any pixel is allocated.
pub fn plan(content: (f64, f64), view: (f64, f64), setup: &CaptureSetup) -> Result<Plan, String> {
    if !(view.0 >= 1.0 && view.1 >= 1.0) {
        return Err("The page has no visible area to capture".into());
    }
    let size = match setup.area {
        Area::Viewport => view,
        Area::FullPage => (content.0.max(view.0), content.1.max(view.1)),
    };
    let scale = f64::from(setup.scale);
    let (width, height) = (
        (size.0 * scale).round() as u64,
        (size.1 * scale).round() as u64,
    );
    let refuse = |why: &str| {
        Err(format!(
            "The screenshot would be {width} × {height} px, over {why}. Capture the visible area or use 1×."
        ))
    };
    if exceeds_pixel_cap(width, height) {
        return refuse("the 50-megapixel limit");
    }
    match setup.format {
        ExportFormat::WebP if width.max(height) > WEBP_MAX_SIDE => {
            return refuse("WebP's 16,383 px side limit");
        }
        ExportFormat::Jpeg if width.max(height) > JPEG_MAX_SIDE => {
            return refuse("JPEG's 65,535 px side limit");
        }
        _ => {}
    }
    let (xs, ys) = match setup.area {
        // Where the reader is, wherever that is.
        Area::Viewport => (Vec::new(), Vec::new()),
        Area::FullPage => (offsets(size.0, view.0), offsets(size.1, view.1)),
    };
    Ok(Plan {
        width: width as u32,
        height: height as u32,
        xs,
        ys,
    })
}

/// One shot: where the window was, in points, and its picture as a file the
/// `image` crate reads.
pub struct Tile {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub bytes: Vec<u8>,
}

/// Paste the shots at their places.
pub fn compose(plan: &Plan, scale: u32, tiles: Vec<Tile>) -> Result<RgbaImage, String> {
    if exceeds_pixel_cap(plan.width.into(), plan.height.into()) {
        return Err("The screenshot is over the 50-megapixel limit".into());
    }
    let mut canvas = RgbaImage::new(plan.width, plan.height);
    let scale = f64::from(scale);
    let px = |points: f64| (points * scale).round().max(0.0) as u32;
    for tile in tiles {
        let shot = image::load_from_memory(&tile.bytes)
            .map_err(|e| format!("Could not read the screenshot: {e}"))?
            .into_rgba8();
        let size = (px(tile.width).max(1), px(tile.height).max(1));
        let shot = if shot.dimensions() == size {
            shot
        } else {
            resize_rgba(shot, size.0, size.1)
        };
        imageops::replace(&mut canvas, &shot, px(tile.x).into(), px(tile.y).into());
    }
    Ok(canvas)
}

/// The file bytes for the composed picture.
pub fn encode(pixels: RgbaImage, setup: &CaptureSetup) -> Result<Vec<u8>, String> {
    let mut options = EncodeOptions::new(setup.format);
    options.quality = setup.quality;
    platform_encoder()
        .ok_or(UNAVAILABLE)?
        .encode(pixels, &options)
}

fn choice(
    key: &'static str,
    label: &'static str,
    description: &'static str,
    choices: &'static [(&'static str, &'static str)],
    default: &'static str,
) -> OptionField {
    OptionField {
        key,
        label,
        description,
        kind: OptionKind::EnumChoice { choices, default },
        visible_when: VisibilityCondition::Always,
        required: false,
    }
}

/// The sheet's PNG, JPEG and WebP rows. `window` adds the window presets for a
/// document that is rendered offscreen.
pub fn targets(window: bool) -> Vec<TargetOption> {
    [
        ("capture.png", FormatId::Png, "Lossless screenshot"),
        ("capture.jpeg", FormatId::Jpeg, "Smaller, lossy screenshot"),
        ("capture.webp", FormatId::WebP, "Compact, lossy screenshot"),
    ]
    .into_iter()
    .map(|(route_id, target, summary)| {
        let mut fields = vec![
            choice(
                "area",
                "Area",
                "What the window shows, or the whole scrolled page.",
                &[("viewport", "Visible Area"), ("full", "Full Page")],
                "viewport",
            ),
            choice(
                "scale",
                "Scale",
                "Pixels per point.",
                &[("2", "2× (Retina)"), ("1", "1×")],
                "2",
            ),
        ];
        if window {
            fields.push(choice(
                "window",
                "Window Size",
                "The window the page is laid out for.",
                &[
                    ("desktop", "Desktop 1440 × 900"),
                    ("tablet", "Tablet 768 × 1024"),
                    ("mobile", "Mobile 390 × 844"),
                ],
                "desktop",
            ));
        }
        if target != FormatId::Png {
            fields.push(OptionField {
                key: "quality",
                label: "Quality",
                description: "Higher keeps more detail.",
                kind: OptionKind::IntRange {
                    min: 1,
                    max: 100,
                    step: 1,
                    unit: "",
                    default: DEFAULT_QUALITY.into(),
                },
                visible_when: VisibilityCondition::Always,
                required: true,
            });
        }
        TargetOption {
            route_id,
            target,
            operation: OperationKind::Convert,
            engine: EngineTier::NativeMacOS,
            availability: if cfg!(target_os = "macos") {
                EngineAvailability::Available
            } else {
                EngineAvailability::PlatformUnavailable {
                    reason: UNAVAILABLE.into(),
                }
            },
            schema: OptionSchema::new(fields),
            notes: Vec::new(),
            summary,
            provider: RouteProvider::Capture,
        }
    })
    .collect()
}

#[cfg(test)]
mod tests;
