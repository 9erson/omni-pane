//! Bounded raster to SVG tracing with `vtracer`.

use crate::media_transforms::{decode_upright, exceeds_pixel_cap, resize_rgba};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use vtracer::{CancelToken, Clustering, ColorImage, Config};

/// Larger inputs are downscaled first: tracing time and SVG size grow with
/// the pixel count.
pub const MAX_TRACE_PIXELS: u64 = 1_500_000;
const MAX_TRACE_OUTPUT: usize = 32 * 1024 * 1024;
const CANCELLED: &str = "Cancelled";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TraceMode {
    Color,
    Monochrome,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TraceDetail {
    Low,
    Medium,
    High,
}

#[derive(Debug)]
pub struct Traced {
    pub svg: String,
    pub downscaled_to: Option<(u32, u32)>,
}

pub fn trace_image(
    source: &Path,
    mode: TraceMode,
    detail: TraceDetail,
    cancelled: &dyn Fn() -> bool,
) -> Result<Traced, String> {
    let check = || match cancelled() {
        true => Err(CANCELLED.to_owned()),
        false => Ok(()),
    };
    check()?;
    let mut _t = crate::workflow::span("vector_trace");
    if let Some(span) = _t.as_mut() {
        span.set_field("mode", format!("{mode:?}"));
        span.set_field("detail", format!("{detail:?}"));
    }
    let (width, height) = image::image_dimensions(source).map_err(|e| e.to_string())?;
    if exceeds_pixel_cap(width.into(), height.into()) {
        return Err(crate::image_encode::TOO_LARGE.into());
    }
    let mut rgba = decode_upright(source)?;
    let pixels = u64::from(rgba.width()) * u64::from(rgba.height());
    let mut downscaled_to = None;
    if pixels > MAX_TRACE_PIXELS {
        let scale = (MAX_TRACE_PIXELS as f64 / pixels as f64).sqrt();
        let side = |v: u32| (f64::from(v) * scale).floor().max(1.0) as u32;
        let size = (side(rgba.width()), side(rgba.height()));
        rgba = resize_rgba(rgba, size.0, size.1);
        downscaled_to = Some(size);
    }
    // Check for an all-transparent image and blend onto white in a single pass
    // over raw RGBA bytes. The tracer divides by the visible pixel count and
    // ignores alpha except for fully transparent areas.
    let mut any_visible = false;
    for px in rgba.as_mut().chunks_exact_mut(4) {
        let alpha = px[3];
        if alpha == 255 {
            any_visible = true;
        } else if alpha == 0 {
            px[0] = 255;
            px[1] = 255;
            px[2] = 255;
        } else {
            any_visible = true;
            let a = u32::from(alpha);
            let white = 255 * (255 - a);
            px[0] = ((u32::from(px[0]) * a + white) / 255) as u8;
            px[1] = ((u32::from(px[1]) * a + white) / 255) as u8;
            px[2] = ((u32::from(px[2]) * a + white) / 255) as u8;
            px[3] = 255;
        }
    }
    if !any_visible {
        return Err("Nothing to trace: the image is fully transparent".into());
    }
    check()?;

    let mut config = Config::default();
    (
        config.filter_speckle,
        config.color_precision,
        config.layer_difference,
    ) = match detail {
        TraceDetail::Low => (10, 5, 32),
        TraceDetail::Medium => (4, 6, 16),
        TraceDetail::High => (2, 8, 8),
    };
    if mode == TraceMode::Monochrome {
        config.clustering = Clustering::Binary;
    }
    let image = ColorImage {
        width: rgba.width() as usize,
        height: rgba.height() as usize,
        pixels: rgba.into_raw(),
    };
    let token = CancelToken::new();
    let pipeline = config.build().map_err(|e| e.to_string())?;
    // A panic inside the tracer must not take the job worker down.
    let document = crate::crash::caught(catch_unwind(AssertUnwindSafe(|| {
        pipeline.run_with_progress(&image, &token, &mut |_| {
            if cancelled() {
                token.cancel();
            }
        })
    })))
    .map_err(|_| "The tracer could not process this image".to_owned())?;
    check()?;
    let document = document.map_err(|e| e.to_string())?;
    let svg = pipeline.writer.write(&document);
    if svg.len() > MAX_TRACE_OUTPUT {
        return Err("The traced drawing is too complex; choose a lower detail".into());
    }
    Ok(Traced { svg, downscaled_to })
}
