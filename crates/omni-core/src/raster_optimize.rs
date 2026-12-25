//! Optimizers behind `Compress` and `Optimize…` (#629): oxipng for PNG,
//! optional palette quantization, and libwebp for lossy or lossless WebP.

use std::collections::HashSet;

use color_quant::NeuQuant;
use image::RgbaImage;
use oxipng::{Options, StripChunks};

pub const DEFAULT_PNG_LEVEL: u8 = 2;
pub const DEFAULT_WEBP_QUALITY: u8 = 75;
/// libwebp's per-axis limit.
const WEBP_MAX_SIDE: u32 = 16_383;

/// Losslessly recompress PNG bytes at oxipng preset `level` (0-6), dropping
/// metadata that does not affect how the image looks.
pub fn optimize_png(bytes: &[u8], level: u8) -> Result<Vec<u8>, String> {
    let mut options = Options::from_preset(level.min(6));
    options.strip = StripChunks::Safe;
    oxipng::optimize_from_memory(bytes, &options).map_err(|e| format!("PNG optimization: {e}"))
}

/// Reduce `pixels` to at most `colors` (2-256) distinct RGBA values. Images
/// already within the limit are returned unchanged.
pub fn quantize(mut pixels: RgbaImage, colors: usize) -> RgbaImage {
    let colors = colors.clamp(2, 256);
    let mut seen = HashSet::new();
    if pixels.pixels().all(|p| {
        seen.insert(p.0);
        seen.len() <= colors
    }) {
        return pixels;
    }
    // NeuQuant needs at least 64 neurons to converge; smaller palettes are
    // trained at 64 and then merged down by popularity.
    let palette = NeuQuant::new(10, colors.max(64), pixels.as_raw());
    let map = palette.color_map_rgba();
    let mut entries: Vec<[u8; 4]> = map
        .chunks_exact(4)
        .map(|c| [c[0], c[1], c[2], c[3]])
        .collect();
    if entries.len() > colors {
        let mut uses = vec![0usize; entries.len()];
        for pixel in pixels.pixels() {
            uses[palette.index_of(&pixel.0)] += 1;
        }
        let mut order: Vec<usize> = (0..entries.len()).collect();
        order.sort_by_key(|&i| std::cmp::Reverse(uses[i]));
        entries = order.iter().take(colors).map(|&i| entries[i]).collect();
    }
    let distance = |a: &[u8; 4], b: &[u8; 4]| -> u32 {
        a.iter()
            .zip(b)
            .map(|(x, y)| u32::from(x.abs_diff(*y)).pow(2))
            .sum()
    };
    let mut nearest = std::collections::HashMap::new();
    for pixel in pixels.pixels_mut() {
        pixel.0 = *nearest.entry(pixel.0).or_insert_with(|| {
            *entries
                .iter()
                .min_by_key(|e| distance(e, &pixel.0))
                .unwrap_or(&pixel.0)
        });
    }
    pixels
}

/// WebP bytes for `pixels`. `quality` (1-100) is ignored when `lossless`.
pub fn encode_webp(pixels: &RgbaImage, lossless: bool, quality: u8) -> Result<Vec<u8>, String> {
    let (width, height) = pixels.dimensions();
    if width > WEBP_MAX_SIDE || height > WEBP_MAX_SIDE {
        return Err(format!("WebP is limited to {WEBP_MAX_SIDE} px per side"));
    }
    // For lossless output libwebp reads `quality` as effort.
    let quality = if lossless { 75 } else { quality.clamp(1, 100) };
    webp::Encoder::from_rgba(pixels.as_raw(), width, height)
        .encode_simple(lossless, f32::from(quality))
        .map(|memory| memory.to_vec())
        .map_err(|e| format!("WebP encoding failed: {e:?}"))
}
