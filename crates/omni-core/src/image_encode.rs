//! Output-side image seam (#628): CloudConvert-style [`FitMode`] geometry as
//! pure pixel work, and the injectable [`ImageEncoder`] for the targets and
//! options only the platform can write. macOS uses ImageIO through the writer
//! image export already owns ([`crate::image_export::encode`]).

use image::{Rgba, RgbaImage, imageops};

use crate::image_export::ExportFormat;
use crate::media_transforms::{exceeds_pixel_cap, resize_rgba};

#[cfg(test)]
#[cfg(target_os = "macos")]
mod roundtrip_tests;
#[cfg(test)]
mod tests;

/// How an image is fitted into a requested width and height.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FitMode {
    /// Contain within the box, keeping the aspect ratio. Never enlarges.
    Max,
    /// Cover the box and crop the centre; the output is exactly the box.
    Crop,
    /// Stretch to exactly the box.
    Scale,
    /// Contain within the box and fill the rest; the output is exactly the box.
    Pad { color: [u8; 3] },
}

/// The pixel work a [`FitMode`] needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FitPlan {
    /// `(x, y, width, height)` of the source pixels used.
    pub window: (u32, u32, u32, u32),
    /// Size the window is resampled to.
    pub scaled: (u32, u32),
    /// Output size.
    pub canvas: (u32, u32),
    /// Where the scaled pixels land on the canvas.
    pub offset: (u32, u32),
}

pub const TOO_LARGE: &str = "Image exceeds the 50-megapixel limit";

/// `value * numerator / denominator`, rounded, at least 1.
fn scale_side(value: u32, numerator: u32, denominator: u32) -> u32 {
    let d = u64::from(denominator.max(1));
    let scaled = (u64::from(value) * u64::from(numerator) + d / 2) / d;
    u32::try_from(scaled.max(1)).unwrap_or(u32::MAX)
}

pub fn fit_plan(source: (u32, u32), target: (u32, u32), mode: FitMode) -> Result<FitPlan, String> {
    let ((w, h), (bw, bh)) = (source, target);
    if w == 0 || h == 0 || bw == 0 || bh == 0 {
        return Err("Width and height must be at least 1 px".into());
    }
    // Whether the source is relatively wider than the box.
    let wider = u64::from(w) * u64::from(bh) > u64::from(h) * u64::from(bw);
    let contain = || {
        if wider {
            (bw, scale_side(h, bw, w).min(bh))
        } else {
            (scale_side(w, bh, h).min(bw), bh)
        }
    };
    let whole = (0, 0, w, h);
    let (window, scaled, canvas) = match mode {
        FitMode::Max => {
            let scaled = if w <= bw && h <= bh {
                source
            } else {
                contain()
            };
            (whole, scaled, scaled)
        }
        FitMode::Scale => (whole, target, target),
        FitMode::Pad { .. } => (whole, contain(), target),
        FitMode::Crop => {
            let (cw, ch) = if wider {
                (scale_side(h, bw, bh).min(w), h)
            } else {
                (w, scale_side(w, bh, bw).min(h))
            };
            (((w - cw) / 2, (h - ch) / 2, cw, ch), target, target)
        }
    };
    if exceeds_pixel_cap(canvas.0.into(), canvas.1.into()) {
        return Err(TOO_LARGE.into());
    }
    Ok(FitPlan {
        window,
        scaled,
        canvas,
        offset: ((canvas.0 - scaled.0) / 2, (canvas.1 - scaled.1) / 2),
    })
}

pub fn apply_fit(
    pixels: RgbaImage,
    target: (u32, u32),
    mode: FitMode,
) -> Result<RgbaImage, String> {
    let plan = fit_plan(pixels.dimensions(), target, mode)?;
    let (x, y, width, height) = plan.window;
    let mut out = if (width, height) == pixels.dimensions() {
        pixels
    } else {
        imageops::crop_imm(&pixels, x, y, width, height).to_image()
    };
    if out.dimensions() != plan.scaled {
        out = resize_rgba(out, plan.scaled.0, plan.scaled.1);
    }
    let FitMode::Pad { color: [r, g, b] } = mode else {
        return Ok(out);
    };
    let mut canvas = RgbaImage::from_pixel(plan.canvas.0, plan.canvas.1, Rgba([r, g, b, 255]));
    // `replace`, not `overlay`: the image keeps its own transparency.
    imageops::replace(
        &mut canvas,
        &out,
        plan.offset.0.into(),
        plan.offset.1.into(),
    );
    Ok(canvas)
}

/// The colour space the written pixels are in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ColorSpace {
    #[default]
    Srgb,
    DisplayP3,
    Grayscale,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TiffCompression {
    #[default]
    None,
    Lzw,
    Deflate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EncodeOptions {
    pub format: ExportFormat,
    /// 1-100, for the lossy targets.
    pub quality: u8,
    /// JPEG only.
    pub progressive: bool,
    /// TIFF only.
    pub tiff_compression: TiffCompression,
    pub dpi: Option<u32>,
    pub color_space: ColorSpace,
    /// Colour behind soft edges where the target's transparency is on or off.
    pub matte: [u8; 3],
}

impl EncodeOptions {
    pub fn new(format: ExportFormat) -> Self {
        Self {
            format,
            quality: crate::image_export::DEFAULT_QUALITY,
            progressive: false,
            tiff_compression: TiffCompression::None,
            dpi: None,
            color_space: ColorSpace::Srgb,
            matte: [255, 255, 255],
        }
    }
}

pub trait ImageEncoder: Send + Sync {
    /// The file bytes for upright, straight-alpha sRGB `pixels`.
    fn encode(&self, pixels: RgbaImage, options: &EncodeOptions) -> Result<Vec<u8>, String>;
}

/// The platform's encoder, `None` where there is none.
pub fn platform_encoder() -> Option<&'static dyn ImageEncoder> {
    #[cfg(target_os = "macos")]
    return Some(&imageio::ImageIoEncoder);
    #[cfg(not(target_os = "macos"))]
    return None;
}

#[cfg(target_os = "macos")]
mod imageio;
