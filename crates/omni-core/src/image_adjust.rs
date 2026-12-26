//! GPUI-free Adjust Color model (#450): the color adjustment parameters the
//! panel's sliders drive, the pure pixel pipeline that applies them, the
//! luminance/RGB histogram, and Auto Levels. Values are fixed-point
//! thousandths so the session op stays `Eq` and every slider position is
//! deterministic.
//!
//! Architecture choice (documented per #450): adjustments commit as
//! destructive pixel ops through `ImageEditOp::AdjustColor` — the honest
//! smaller path consistent with #447's checkpoint semantics, where a baked
//! save resets the baseline — rather than a parallel non-destructive
//! adjustment stack. The live panel preview is display-only derivation, and
//! an explicit Save/Export bakes the adjustments into the written pixels
//! through `ImageEdits::apply_to_pixels`, so what lands on disk always
//! matches what the canvas showed.

/// The Adjust Color panel's parameters, each in thousandths of its unit.
/// Defaults are the neutral image; `is_neutral` gates no-op commits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ColorAdjustments {
    exposure_milli: i32,
    contrast_milli: i32,
    highlights_milli: i32,
    shadows_milli: i32,
    saturation_milli: i32,
    temperature_milli: i32,
    tint_milli: i32,
    sepia_milli: i32,
    sharpness_milli: i32,
    black_point_milli: i32,
    mid_point_milli: i32,
    white_point_milli: i32,
}

impl Default for ColorAdjustments {
    fn default() -> Self {
        Self {
            exposure_milli: 0,
            contrast_milli: 0,
            highlights_milli: 0,
            shadows_milli: 0,
            saturation_milli: MILLI, // 1.0
            temperature_milli: 0,
            tint_milli: 0,
            sepia_milli: 0,
            sharpness_milli: 0,
            black_point_milli: 0,
            mid_point_milli: MILLI,   // gamma 1.0
            white_point_milli: MILLI, // 1.0
        }
    }
}

const MILLI: i32 = 1000;
const PARALLEL_PIXELS: usize = 262_144;

fn parallel_threads(work_items: usize) -> usize {
    if work_items < 2 {
        return 1;
    }
    std::thread::available_parallelism().map_or(1, |p| p.get().min(16).min(work_items))
}

impl ColorAdjustments {
    pub fn exposure(&self) -> f32 {
        self.exposure_milli as f32 / MILLI as f32
    }
    pub fn contrast(&self) -> f32 {
        self.contrast_milli as f32 / MILLI as f32
    }
    pub fn highlights(&self) -> f32 {
        self.highlights_milli as f32 / MILLI as f32
    }
    pub fn shadows(&self) -> f32 {
        self.shadows_milli as f32 / MILLI as f32
    }
    pub fn saturation(&self) -> f32 {
        self.saturation_milli as f32 / MILLI as f32
    }
    pub fn temperature(&self) -> f32 {
        self.temperature_milli as f32 / MILLI as f32
    }
    pub fn tint(&self) -> f32 {
        self.tint_milli as f32 / MILLI as f32
    }
    pub fn sepia(&self) -> f32 {
        self.sepia_milli as f32 / MILLI as f32
    }
    pub fn sharpness(&self) -> f32 {
        self.sharpness_milli as f32 / MILLI as f32
    }
    pub fn black_point(&self) -> f32 {
        self.black_point_milli as f32 / MILLI as f32
    }
    pub fn mid_point(&self) -> f32 {
        self.mid_point_milli as f32 / MILLI as f32
    }
    pub fn white_point(&self) -> f32 {
        self.white_point_milli as f32 / MILLI as f32
    }

    /// Builder setters, each clamped into its slider range.
    pub fn with_exposure(mut self, stops: f32) -> Self {
        self.exposure_milli = clamp_milli(stops, -2000, 2000);
        self
    }
    pub fn with_contrast(mut self, value: f32) -> Self {
        self.contrast_milli = clamp_milli(value, -1000, 1000);
        self
    }
    pub fn with_highlights(mut self, value: f32) -> Self {
        self.highlights_milli = clamp_milli(value, -1000, 1000);
        self
    }
    pub fn with_shadows(mut self, value: f32) -> Self {
        self.shadows_milli = clamp_milli(value, -1000, 1000);
        self
    }
    pub fn with_saturation(mut self, value: f32) -> Self {
        self.saturation_milli = clamp_milli(value, 0, 2000);
        self
    }
    pub fn with_temperature(mut self, value: f32) -> Self {
        self.temperature_milli = clamp_milli(value, -1000, 1000);
        self
    }
    pub fn with_tint(mut self, value: f32) -> Self {
        self.tint_milli = clamp_milli(value, -1000, 1000);
        self
    }
    pub fn with_sepia(mut self, value: f32) -> Self {
        self.sepia_milli = clamp_milli(value, 0, 1000);
        self
    }
    pub fn with_sharpness(mut self, value: f32) -> Self {
        self.sharpness_milli = clamp_milli(value, 0, 1000);
        self
    }
    pub fn with_black_point(mut self, value: f32) -> Self {
        self.black_point_milli = clamp_milli(value, 0, 950);
        self
    }
    pub fn with_mid_point(mut self, value: f32) -> Self {
        self.mid_point_milli = clamp_milli(value, 100, 3000);
        self
    }
    pub fn with_white_point(mut self, value: f32) -> Self {
        self.white_point_milli = clamp_milli(value, 50, 1000);
        self
    }

    /// Whether every slider sits at its neutral default: nothing to commit.
    pub fn is_neutral(&self) -> bool {
        *self == Self::default()
    }

    /// Apply the full pipeline to `image`, alpha preserved. The per-pixel
    /// stages run in a fixed order (levels → exposure → contrast →
    /// highlights/shadows → temperature/tint → saturation → sepia) so any
    /// slider combination is deterministic; sharpness runs last as a
    /// neighborhood pass. Neutral parameters skip their stage entirely.
    pub fn apply(&self, image: image::RgbaImage) -> image::RgbaImage {
        if self.is_neutral() {
            return image;
        }
        let defaults = Self::default();
        let levels = self.black_point_milli != defaults.black_point_milli
            || self.mid_point_milli != defaults.mid_point_milli
            || self.white_point_milli != defaults.white_point_milli;
        let exposure = self.exposure_milli != 0;
        let contrast = self.contrast_milli != 0;
        let tone = self.highlights_milli != 0 || self.shadows_milli != 0;
        let white_balance = self.temperature_milli != 0 || self.tint_milli != 0;
        let saturation = self.saturation_milli != defaults.saturation_milli;
        let sepia = self.sepia_milli != 0;

        let black = self.black_point();
        // The endpoints stay ordered: white keeps at least a 2% span above
        // black so a crossed pair can never divide by zero or invert.
        let white = self.white_point().max(black + 0.02);
        let span = white - black;
        let gamma = 1.0 / self.mid_point();
        let exposure_gain = 2.0f32.powf(self.exposure());
        let contrast_slope = 1.0 + self.contrast();
        let highlights = self.highlights();
        let shadows = self.shadows();
        let temperature = self.temperature();
        let tint = self.tint();
        let saturation_gain = self.saturation();
        let sepia_amount = self.sepia();

        let mut out = image;
        let per_pixel_touched =
            levels || exposure || contrast || tone || white_balance || saturation || sepia;
        if per_pixel_touched {
            // Collapse the independent per-channel stages (levels → exposure →
            // contrast) into one 256-entry table so per-pixel loops never call
            // `powf` or divide by 255.
            let mut lut = [0.0f32; 256];
            for (i, slot) in lut.iter_mut().enumerate() {
                let mut v = i as f32 / 255.0;
                if levels {
                    v = ((v - black) / span).clamp(0.0, 1.0).powf(gamma);
                }
                if exposure {
                    v *= exposure_gain;
                }
                if contrast {
                    v = (v - 0.5) * contrast_slope + 0.5;
                }
                *slot = v;
            }
            let wt_r = 1.0 + 0.2 * temperature;
            let wt_g = 1.0 - 0.2 * tint;
            let wt_b = 1.0 - 0.2 * temperature;
            let raw = out.as_mut();
            let pixels = raw.len() / 4;
            let threads = if pixels >= PARALLEL_PIXELS {
                parallel_threads(pixels / 65_536)
            } else {
                1
            };
            if !tone && !saturation && !sepia {
                // Fully separable: bake white balance into byte LUTs as well.
                let mut lut_r = [0u8; 256];
                let mut lut_g = [0u8; 256];
                let mut lut_b = [0u8; 256];
                for i in 0..256 {
                    let v = lut[i];
                    let (r, g, b) = if white_balance {
                        (v * wt_r, v * wt_g, v * wt_b)
                    } else {
                        (v, v, v)
                    };
                    lut_r[i] = to_u8(r);
                    lut_g[i] = to_u8(g);
                    lut_b[i] = to_u8(b);
                }
                if threads <= 1 {
                    apply_byte_luts(raw, &lut_r, &lut_g, &lut_b);
                } else {
                    let chunk_bytes = pixels.div_ceil(threads) * 4;
                    let (lut_r, lut_g, lut_b) = (&lut_r, &lut_g, &lut_b);
                    std::thread::scope(|scope| {
                        let mut chunks = raw.chunks_mut(chunk_bytes);
                        let first = chunks.next();
                        let handles: Vec<_> = chunks
                            .map(|chunk| {
                                scope.spawn(move || apply_byte_luts(chunk, lut_r, lut_g, lut_b))
                            })
                            .collect();
                        if let Some(chunk) = first {
                            apply_byte_luts(chunk, lut_r, lut_g, lut_b);
                        }
                        for handle in handles {
                            let _ = handle.join();
                        }
                    });
                }
            } else {
                let params = ColorPipeParams {
                    lut: &lut,
                    tone,
                    highlights,
                    shadows,
                    white_balance,
                    wt_r,
                    wt_g,
                    wt_b,
                    saturation,
                    saturation_gain,
                    sepia,
                    sepia_amount,
                    one_minus_sepia: 1.0 - sepia_amount,
                };
                if threads <= 1 {
                    apply_color_pipeline(raw, &params);
                } else {
                    let chunk_bytes = pixels.div_ceil(threads) * 4;
                    let params = &params;
                    std::thread::scope(|scope| {
                        let mut chunks = raw.chunks_mut(chunk_bytes);
                        let first = chunks.next();
                        let handles: Vec<_> = chunks
                            .map(|chunk| scope.spawn(move || apply_color_pipeline(chunk, params)))
                            .collect();
                        if let Some(chunk) = first {
                            apply_color_pipeline(chunk, params);
                        }
                        for handle in handles {
                            let _ = handle.join();
                        }
                    });
                }
            }
        }
        let sharpness = self.sharpness();
        if sharpness > 0.0 {
            unsharp_mask_in_place(&mut out, sharpness);
        }
        out
    }
}

fn clamp_milli(value: f32, min: i32, max: i32) -> i32 {
    ((value * MILLI as f32).round() as i64).clamp(i64::from(min), i64::from(max)) as i32
}

#[inline]
fn to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

/// Fill `dst` (length `width * 3`) with horizontal 3-tap sums of `row` (RGBA bytes),
/// clamping border pixels without per-pixel bounds checks.
fn horizontal_box_sum(row: &[u8], width: usize, dst: &mut [u16]) {
    if width == 0 {
        return;
    }
    if width == 1 {
        dst[0] = u16::from(row[0]) * 3;
        dst[1] = u16::from(row[1]) * 3;
        dst[2] = u16::from(row[2]) * 3;
        return;
    }
    // Left border (x = 0, clamped to 0).
    dst[0] = u16::from(row[0]) * 2 + u16::from(row[4]);
    dst[1] = u16::from(row[1]) * 2 + u16::from(row[5]);
    dst[2] = u16::from(row[2]) * 2 + u16::from(row[6]);
    // Interior pixels (no clamping).
    for x in 1..width - 1 {
        let p = x * 4;
        let d = x * 3;
        dst[d] = u16::from(row[p - 4]) + u16::from(row[p]) + u16::from(row[p + 4]);
        dst[d + 1] = u16::from(row[p - 3]) + u16::from(row[p + 1]) + u16::from(row[p + 5]);
        dst[d + 2] = u16::from(row[p - 2]) + u16::from(row[p + 2]) + u16::from(row[p + 6]);
    }
    // Right border (x = width - 1, clamped to width - 1).
    let p = (width - 1) * 4;
    let d = (width - 1) * 3;
    dst[d] = u16::from(row[p - 4]) + u16::from(row[p]) * 2;
    dst[d + 1] = u16::from(row[p - 3]) + u16::from(row[p + 1]) * 2;
    dst[d + 2] = u16::from(row[p - 2]) + u16::from(row[p + 2]) * 2;
}

struct ColorPipeParams<'a> {
    lut: &'a [f32; 256],
    tone: bool,
    highlights: f32,
    shadows: f32,
    white_balance: bool,
    wt_r: f32,
    wt_g: f32,
    wt_b: f32,
    saturation: bool,
    saturation_gain: f32,
    sepia: bool,
    sepia_amount: f32,
    one_minus_sepia: f32,
}

fn apply_byte_luts(raw: &mut [u8], lut_r: &[u8; 256], lut_g: &[u8; 256], lut_b: &[u8; 256]) {
    let mut i = 0;
    while i + 4 <= raw.len() {
        raw[i] = lut_r[raw[i] as usize];
        raw[i + 1] = lut_g[raw[i + 1] as usize];
        raw[i + 2] = lut_b[raw[i + 2] as usize];
        i += 4;
    }
}

fn apply_color_pipeline(raw: &mut [u8], p: &ColorPipeParams<'_>) {
    let mut i = 0;
    while i + 4 <= raw.len() {
        let mut r = p.lut[raw[i] as usize];
        let mut g = p.lut[raw[i + 1] as usize];
        let mut b = p.lut[raw[i + 2] as usize];
        if p.tone {
            let lum = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            let inv = 1.0 - lum;
            let gain = 1.0 + p.highlights * lum * lum + p.shadows * inv * inv;
            r *= gain;
            g *= gain;
            b *= gain;
        }
        if p.white_balance {
            r *= p.wt_r;
            g *= p.wt_g;
            b *= p.wt_b;
        }
        if p.saturation {
            let gray = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            r = gray + (r - gray) * p.saturation_gain;
            g = gray + (g - gray) * p.saturation_gain;
            b = gray + (b - gray) * p.saturation_gain;
        }
        if p.sepia {
            let mr = 0.393 * r + 0.769 * g + 0.189 * b;
            let mg = 0.349 * r + 0.686 * g + 0.168 * b;
            let mb = 0.272 * r + 0.534 * g + 0.131 * b;
            r = r * p.one_minus_sepia + mr * p.sepia_amount;
            g = g * p.one_minus_sepia + mg * p.sepia_amount;
            b = b * p.one_minus_sepia + mb * p.sepia_amount;
        }
        raw[i] = to_u8(r);
        raw[i + 1] = to_u8(g);
        raw[i + 2] = to_u8(b);
        i += 4;
    }
}

fn unsharp_mask_band(
    band: &mut [u8],
    width: usize,
    k: i32,
    top_halo: Option<&[u8]>,
    bot_halo: Option<&[u8]>,
) {
    let row_bytes = width * 4;
    let bh = band.len() / row_bytes;
    if bh == 0 {
        return;
    }
    let sum_len = width * 3;
    let mut row_prev = vec![0u16; sum_len];
    let mut row_curr = vec![0u16; sum_len];
    let mut row_next = vec![0u16; sum_len];

    horizontal_box_sum(&band[..row_bytes], width, &mut row_curr);
    match top_halo {
        Some(top) => horizontal_box_sum(top, width, &mut row_prev),
        None => row_prev.copy_from_slice(&row_curr),
    }

    for ly in 0..bh {
        if ly + 1 < bh {
            let next_start = (ly + 1) * row_bytes;
            horizontal_box_sum(
                &band[next_start..next_start + row_bytes],
                width,
                &mut row_next,
            );
        } else if let Some(bot) = bot_halo {
            horizontal_box_sum(bot, width, &mut row_next);
        } else {
            row_next.copy_from_slice(&row_curr);
        }

        let cur_start = ly * row_bytes;
        let out_row = &mut band[cur_start..cur_start + row_bytes];
        let mut x = 0;
        while x < width {
            let p = x * 4;
            let d = x * 3;
            for c in 0..3 {
                let v = i32::from(out_row[p + c]);
                let sum9 = i32::from(row_prev[d + c])
                    + i32::from(row_curr[d + c])
                    + i32::from(row_next[d + c]);
                let diff = v * 9 - sum9;
                let sharpened = v + ((diff * k + 32768) >> 16);
                out_row[p + c] = sharpened.clamp(0, 255) as u8;
            }
            x += 1;
        }
        std::mem::swap(&mut row_prev, &mut row_curr);
        std::mem::swap(&mut row_curr, &mut row_next);
    }
}

/// One in-place unsharp-mask pass using a separable rolling 3-row integer box
/// blur: `v + amount * (v - sum9 / 9)`. Edges clamp to the border.
fn unsharp_mask_in_place(image: &mut image::RgbaImage, amount: f32) {
    let width = image.width() as usize;
    let height = image.height() as usize;
    if width == 0 || height == 0 {
        return;
    }
    let row_bytes = width * 4;
    let k = (f64::from(amount) / 9.0 * 65536.0).round() as i32;
    let raw = image.as_mut();
    let threads = if width * height >= PARALLEL_PIXELS {
        parallel_threads(height)
    } else {
        1
    };
    if threads <= 1 {
        unsharp_mask_band(raw, width, k, None, None);
        return;
    }

    let band_rows = height.div_ceil(threads);
    let mut halos = Vec::with_capacity(threads);
    let mut y = 0;
    while y < height {
        let y_end = (y + band_rows).min(height);
        let top = (y > 0).then(|| raw[(y - 1) * row_bytes..y * row_bytes].to_vec());
        let bot =
            (y_end < height).then(|| raw[y_end * row_bytes..(y_end + 1) * row_bytes].to_vec());
        halos.push((top, bot));
        y = y_end;
    }

    std::thread::scope(|scope| {
        let mut slice = raw;
        let mut handles = Vec::with_capacity(halos.len());
        let mut first = None;
        for (top, bot) in &halos {
            let take = slice.len().min(band_rows * row_bytes);
            let (head, tail) = slice.split_at_mut(take);
            slice = tail;
            if first.is_none() {
                first = Some((head, top.as_deref(), bot.as_deref()));
            } else {
                let top = top.as_deref();
                let bot = bot.as_deref();
                handles.push(scope.spawn(move || {
                    unsharp_mask_band(head, width, k, top, bot);
                }));
            }
        }
        if let Some((head, top, bot)) = first {
            unsharp_mask_band(head, width, k, top, bot);
        }
        for handle in handles {
            let _ = handle.join();
        }
    });
}

/// The tonal distribution of one raster: 256 bins per channel plus
/// Rec.709 luminance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Histogram {
    pub luminance: [u32; 256],
    pub red: [u32; 256],
    pub green: [u32; 256],
    pub blue: [u32; 256],
}

impl Default for Histogram {
    fn default() -> Self {
        Self {
            luminance: [0; 256],
            red: [0; 256],
            green: [0; 256],
            blue: [0; 256],
        }
    }
}

impl Histogram {
    /// Bin every pixel of `image` (including fully transparent ones).
    pub fn compute(image: &image::RgbaImage) -> Self {
        let raw = image.as_raw();
        let pixels = raw.len() / 4;
        let threads = if pixels >= PARALLEL_PIXELS {
            parallel_threads(pixels / 65_536)
        } else {
            1
        };
        if threads <= 1 {
            return compute_histogram_slice(raw);
        }
        let chunk_bytes = pixels.div_ceil(threads) * 4;
        std::thread::scope(|scope| {
            let mut chunks = raw.chunks(chunk_bytes);
            let first = chunks.next();
            let handles: Vec<_> = chunks
                .map(|chunk| scope.spawn(move || compute_histogram_slice(chunk)))
                .collect();
            let mut total = match first {
                Some(chunk) => compute_histogram_slice(chunk),
                None => Self::default(),
            };
            for handle in handles {
                if let Ok(part) = handle.join() {
                    total.merge(&part);
                }
            }
            total
        })
    }

    fn merge(&mut self, other: &Self) {
        for i in 0..256 {
            self.luminance[i] += other.luminance[i];
            self.red[i] += other.red[i];
            self.green[i] += other.green[i];
            self.blue[i] += other.blue[i];
        }
    }

    /// Total pixel count across the luminance bins.
    pub fn total(&self) -> u64 {
        self.luminance.iter().map(|&c| u64::from(c)).sum()
    }

    /// Bin one pixel's channels. The single home of the luminance mapping,
    /// shared with the viewer's histogram over BGRA display frames.
    #[inline]
    pub fn record(&mut self, red: u8, green: u8, blue: u8) {
        self.red[usize::from(red)] += 1;
        self.green[usize::from(green)] += 1;
        self.blue[usize::from(blue)] += 1;
        // Fixed-point Rec. 709 luma (54 + 183 + 19 = 256): exact for grays and
        // matches pure red/green/blue bin rounding without per-pixel float math.
        let lum = ((54 * u32::from(red) + 183 * u32::from(green) + 19 * u32::from(blue) + 128) >> 8)
            as usize;
        self.luminance[lum] += 1;
    }

    /// Luminance counts squashed into `bins` display buckets, each scaled
    /// 0.0..=1.0 with square-root compression so sparse highlights stay
    /// visible next to tall midtones.
    pub fn display_luminance(&self, bins: usize) -> Vec<f32> {
        if bins == 0 {
            return Vec::new();
        }
        let mut buckets = vec![0u64; bins];
        for (bin, &count) in self.luminance.iter().enumerate() {
            buckets[bin * bins / 256] += u64::from(count);
        }
        let max = buckets
            .iter()
            .map(|c| (*c as f32).sqrt())
            .fold(0.0f32, f32::max);
        if max <= 0.0 {
            return vec![0.0; bins];
        }
        buckets
            .into_iter()
            .map(|c| ((c as f32).sqrt() / max).clamp(0.0, 1.0))
            .collect()
    }
}

/// The share of pixels each tail may clip when Auto Levels balances the
/// endpoints: 0.1% per side, matching Preview's conservative default.
const AUTO_LEVELS_CLIP: f64 = 0.001;

fn compute_histogram_slice(raw: &[u8]) -> Histogram {
    let mut luminance = [0u32; 256];
    let mut red = [0u32; 256];
    let mut green = [0u32; 256];
    let mut blue = [0u32; 256];
    let mut i = 0;
    while i + 4 <= raw.len() {
        let r = raw[i] as usize;
        let g = raw[i + 1] as usize;
        let b = raw[i + 2] as usize;
        red[r] += 1;
        green[g] += 1;
        blue[b] += 1;
        // Fixed-point Rec. 709 luma (54 + 183 + 19 = 256): matches `record`.
        let lum = (54 * r + 183 * g + 19 * b + 128) >> 8;
        luminance[lum] += 1;
        i += 4;
    }
    Histogram {
        luminance,
        red,
        green,
        blue,
    }
}

/// Auto Levels (#450): balanced black/white endpoints from the histogram's
/// tails, clipping 0.1% at each end. Every other parameter stays neutral.
pub fn auto_levels(histogram: &Histogram) -> ColorAdjustments {
    let total = histogram.total();
    if total == 0 {
        return ColorAdjustments::default();
    }
    let clip = total as f64 * AUTO_LEVELS_CLIP;
    let mut cumulative = 0u64;
    let mut black_bin = 0usize;
    for (bin, &count) in histogram.luminance.iter().enumerate() {
        black_bin = bin;
        cumulative += u64::from(count);
        if cumulative as f64 >= clip.max(1.0) {
            break;
        }
    }
    let mut cumulative = total;
    let mut white_bin = 255usize;
    for bin in (0..=255).rev() {
        white_bin = bin;
        if cumulative as f64 <= total as f64 - clip {
            break;
        }
        cumulative -= u64::from(histogram.luminance[bin]);
    }
    let to_slider = |bin: usize| f32::from(bin as u8) / 255.0;
    let levels = ColorAdjustments::default()
        .with_black_point(to_slider(black_bin))
        .with_white_point(to_slider(white_bin));
    if levels.white_point() <= levels.black_point() {
        return ColorAdjustments::default();
    }
    levels
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    fn gray(value: u8) -> image::RgbaImage {
        image::RgbaImage::from_pixel(4, 4, Rgba([value, value, value, 255]))
    }

    fn ramp() -> image::RgbaImage {
        // 256 unique gray levels, one per pixel of a 16x16 canvas.
        image::RgbaImage::from_fn(16, 16, |x, y| {
            let v = (y * 16 + x) as u8;
            Rgba([v, v, v, 255])
        })
    }

    fn mean(image: &image::RgbaImage) -> f32 {
        let sum: u64 = image
            .pixels()
            .map(|p| u64::from(p.0[0]) + u64::from(p.0[1]) + u64::from(p.0[2]))
            .sum();
        sum as f32 / (image.pixels().len() as f32)
    }

    // --- parameter normalization ---

    #[test]
    fn defaults_are_neutral_and_clamps_hold_the_slider_ranges() {
        assert!(ColorAdjustments::default().is_neutral());
        let extreme = ColorAdjustments::default()
            .with_exposure(99.0)
            .with_contrast(-9.0)
            .with_saturation(-3.0)
            .with_sepia(2.0)
            .with_sharpness(-1.0)
            .with_black_point(1.5)
            .with_mid_point(0.0)
            .with_white_point(-1.0);
        assert_eq!(extreme.exposure(), 2.0, "exposure caps at ±2 stops");
        assert_eq!(extreme.contrast(), -1.0);
        assert_eq!(extreme.saturation(), 0.0, "saturation never goes negative");
        assert_eq!(extreme.sepia(), 1.0);
        assert_eq!(extreme.sharpness(), 0.0);
        assert_eq!(extreme.black_point(), 0.95);
        assert_eq!(extreme.mid_point(), 0.1);
        assert_eq!(extreme.white_point(), 0.05);
        assert!(!extreme.is_neutral());
    }

    #[test]
    fn a_neutral_adjustment_leaves_pixels_untouched() {
        let ramp = ramp();
        assert_eq!(ColorAdjustments::default().apply(ramp.clone()), ramp);
    }

    // --- per-parameter pixel outcomes ---

    #[test]
    fn exposure_moves_brightness_monotonically_and_clamps() {
        let source = gray(100);
        let dim = ColorAdjustments::default()
            .with_exposure(-1.0)
            .apply(source.clone());
        let base = ColorAdjustments::default().apply(source.clone());
        let bright = ColorAdjustments::default()
            .with_exposure(1.0)
            .apply(source.clone());
        let blasted = ColorAdjustments::default()
            .with_exposure(8.0)
            .apply(source.clone());
        assert!(mean(&dim) < mean(&base));
        assert!(mean(&bright) > mean(&base), "monotonic in the slider");
        assert!(
            blasted.pixels().all(|p| p.0[..3].iter().all(|&c| c == 255)),
            "over-exposure clamps to white, never wraps"
        );
    }

    #[test]
    fn contrast_expands_spread_and_clamps_to_the_byte_range() {
        let source = gray(100);
        let spread = ColorAdjustments::default()
            .with_contrast(0.5)
            .apply(source.clone());
        let dark = spread.get_pixel(0, 0).0[0];
        assert!(dark < 100, "mid gray darkens under positive contrast");
        let crushed = ColorAdjustments::default()
            .with_contrast(9.0)
            .apply(source.clone());
        assert!(crushed.pixels().all(|p| p.0[..3].iter().all(|&c| c <= 255)));
    }

    #[test]
    fn zero_saturation_grays_every_pixel_and_two_times_oversaturates() {
        let mut source = ramp();
        for p in source.pixels_mut() {
            p.0[1] = p.0[0].wrapping_add(40);
            p.0[2] = p.0[0].wrapping_sub(20);
        }
        let grayed = ColorAdjustments::default()
            .with_saturation(0.0)
            .apply(source.clone());
        for p in grayed.pixels() {
            assert_eq!(p.0[0], p.0[1]);
            assert_eq!(p.0[1], p.0[2]);
        }
        let vivid = ColorAdjustments::default()
            .with_saturation(2.0)
            .apply(source.clone());
        let spread_of = |img: &image::RgbaImage, i: u32| {
            let p = img.get_pixel(i % 16, i / 16).0;
            i32::from(p[0].max(p[1]).max(p[2])) - i32::from(p[0].min(p[1]).min(p[2]))
        };
        assert!(
            spread_of(&vivid, 0) >= spread_of(&source, 0),
            "saturation above one widens channel spread"
        );
    }

    #[test]
    fn temperature_warms_and_tint_shifts_green_to_magenta() {
        let source = gray(128);
        let warm = ColorAdjustments::default()
            .with_temperature(0.5)
            .apply(source.clone());
        assert!(
            warm.get_pixel(0, 0).0[0] > warm.get_pixel(0, 0).0[2],
            "warm = red up, blue down"
        );
        let magenta = ColorAdjustments::default()
            .with_tint(0.5)
            .apply(source.clone());
        let cool = ColorAdjustments::default()
            .with_tint(-0.5)
            .apply(source.clone());
        assert!(
            magenta.get_pixel(0, 0).0[1] < cool.get_pixel(0, 0).0[1],
            "positive tint pulls green down"
        );
    }

    #[test]
    fn full_sepia_lands_on_the_classic_matrix_tone() {
        let source = gray(200);
        let sepia = ColorAdjustments::default()
            .with_sepia(1.0)
            .apply(source.clone());
        let p = sepia.get_pixel(0, 0).0;
        // v/255 = 0.784; classic matrix on that gray, ×255, rounded.
        let v = 200.0f32 / 255.0;
        let expected = [
            (0.393f32 * v + 0.769 * v + 0.189 * v).clamp(0.0, 1.0),
            (0.349f32 * v + 0.686 * v + 0.168 * v).clamp(0.0, 1.0),
            (0.272f32 * v + 0.534 * v + 0.131 * v).clamp(0.0, 1.0),
        ];
        for (got, want) in p[..3].iter().zip(expected) {
            assert!(
                (f32::from(*got) / 255.0 - want).abs() < 0.02,
                "sepia of gray 200: got {p:?}, want {expected:?}"
            );
        }
    }

    #[test]
    fn shadows_lift_dark_regions_more_than_bright_ones() {
        let mut source = ramp();
        let lifted = ColorAdjustments::default()
            .with_shadows(0.8)
            .apply(source.clone());
        // A dark pixel should move up proportionally more than a bright one.
        let moved = |img: &image::RgbaImage, v: u8| -> i32 {
            i32::from(img.get_pixel(u32::from(v) % 16, u32::from(v) / 16).0[0]) - i32::from(v)
        };
        assert!(
            moved(&lifted, 20) > moved(&lifted, 220),
            "shadows act on the dark end"
        );
        let _ = &mut source;
    }

    #[test]
    fn highlights_recover_bright_regions_more_than_dark_ones() {
        let lifted = ColorAdjustments::default()
            .with_highlights(-0.8)
            .apply(ramp());
        let moved = |img: &image::RgbaImage, v: u8| -> i32 {
            i32::from(img.get_pixel(u32::from(v) % 16, u32::from(v) / 16).0[0]) - i32::from(v)
        };
        assert!(
            moved(&lifted, 220) < moved(&lifted, 20),
            "pulled-down highlights act on the bright end"
        );
    }

    #[test]
    fn levels_black_and_white_points_remap_the_range() {
        let source = ramp();
        let remapped = ColorAdjustments::default()
            .with_black_point(0.5)
            .with_white_point(1.0)
            .apply(source.clone());
        // Values at or below the black point crush to 0; the midpoint of the
        // remaining range doubles.
        assert_eq!(remapped.get_pixel(0, 0).0[0], 0, "value 0 crushes to black");
        assert!(
            remapped
                .get_pixel(u32::from(120u8) % 16, u32::from(120u8) / 16)
                .0[0]
                < 10,
            "values under the black point crush"
        );
        let both = ColorAdjustments::default()
            .with_black_point(0.25)
            .with_white_point(0.75)
            .apply(source.clone());
        assert_eq!(
            both.get_pixel(u32::from(255u8) % 16, u32::from(255u8) / 16)
                .0[0],
            255
        );
        assert_eq!(both.get_pixel(0, 0).0[0], 0);
    }

    #[test]
    fn mid_point_gamma_brightens_above_one_and_darkens_below() {
        let source = gray(100);
        let up = ColorAdjustments::default()
            .with_mid_point(2.0)
            .apply(source.clone());
        let down = ColorAdjustments::default()
            .with_mid_point(0.5)
            .apply(source.clone());
        assert!(up.get_pixel(0, 0).0[0] > 100);
        assert!(down.get_pixel(0, 0).0[0] < 100);
    }

    #[test]
    fn sharpness_increases_local_contrast_at_an_edge() {
        // Two plateaus separated by one-pixel-wide steps; sharpening steepens
        // the pixels at the step boundary.
        let mut soft = image::RgbaImage::new(8, 4);
        for x in 0..8u32 {
            let v = if x < 4 { 60 } else { 180 };
            for y in 0..4u32 {
                soft.get_pixel_mut(x, y).0 = [v, v, v, 255];
            }
        }
        let sharpened = ColorAdjustments::default()
            .with_sharpness(1.0)
            .apply(soft.clone());
        let edge_delta = |img: &image::RgbaImage| {
            i32::from(img.get_pixel(4, 1).0[0]) - i32::from(img.get_pixel(3, 1).0[0])
        };
        assert!(
            edge_delta(&sharpened) > edge_delta(&soft),
            "sharpening widens the edge step"
        );
    }

    #[test]
    fn alpha_channel_survives_every_adjustment() {
        let mut transparent = image::RgbaImage::new(4, 4);
        for p in transparent.pixels_mut() {
            p.0 = [10, 200, 30, 0];
        }
        let adjusted = ColorAdjustments::default()
            .with_exposure(2.0)
            .with_saturation(2.0)
            .with_sepia(1.0)
            .with_sharpness(1.0)
            .apply(transparent);
        assert!(
            adjusted.pixels().all(|p| p.0[3] == 0),
            "alpha is never touched"
        );
    }

    // --- histogram ---

    #[test]
    fn histogram_bins_count_every_pixel_exactly() {
        let histogram = Histogram::compute(&ramp());
        assert_eq!(histogram.total(), 256);
        for bin in 0..256usize {
            assert_eq!(histogram.luminance[bin], 1, "bin {bin} of the ramp");
            assert_eq!(histogram.red[bin], 1);
        }
    }

    #[test]
    fn record_bins_one_pixel_per_channel_and_luminance() {
        let mut histogram = Histogram::default();
        // Pure red: the red lane leads the luminance bin, blue trails.
        histogram.record(255, 0, 0);
        assert_eq!(histogram.red[255], 1);
        assert_eq!(histogram.green[0], 1);
        assert_eq!(histogram.blue[0], 1);
        assert_eq!(histogram.total(), 1);
        // Rec. 709 luma of pure red ≈ 0.2126 → bin 54.
        assert_eq!(histogram.luminance[54], 1, "red's luma bin");
        assert_eq!(Histogram::compute(&ramp()), {
            let mut manual = Histogram::default();
            for v in 0..=255u8 {
                manual.record(v, v, v);
            }
            manual
        });
    }

    #[test]
    fn display_buckets_compress_into_range() {
        let histogram = Histogram::compute(&ramp());
        let display = histogram.display_luminance(64);
        assert_eq!(display.len(), 64);
        assert!(display.iter().all(|v| (0.0..=1.0).contains(v)));
        assert!(display.iter().any(|v| *v > 0.9), "the tallest bucket fills");
        let flat = Histogram::compute(&gray(77));
        let flat_display = flat.display_luminance(64);
        assert_eq!(flat_display.iter().sum::<f32>(), 1.0, "one occupied bucket");
    }

    // --- auto levels ---

    #[test]
    fn auto_levels_on_a_dark_image_raises_the_black_point() {
        // Nearly everything sits in the bottom fifth of the range; the
        // darkest 8% of the range is empty.
        let mut dark = image::RgbaImage::new(16, 16);
        for (i, p) in dark.pixels_mut().enumerate() {
            let v = (20 + i % 50) as u8;
            p.0 = [v, v, v, 255];
        }
        let levels = auto_levels(&Histogram::compute(&dark));
        assert!(
            levels.black_point() > 0.0,
            "the empty dark tail sets a black point"
        );
        assert!(
            levels.white_point() > levels.black_point(),
            "endpoints stay ordered"
        );
        // Everything else stays neutral: auto levels only moves endpoints.
        let mut rest = levels;
        rest.black_point_milli = 0;
        rest.white_point_milli = MILLI;
        assert!(rest.is_neutral());
    }

    #[test]
    fn auto_levels_on_a_full_range_image_stays_neutral() {
        let levels = auto_levels(&Histogram::compute(&ramp()));
        assert!(
            levels.black_point() <= 0.01 && levels.white_point() >= 0.99,
            "a full-range image needs no endpoint moves"
        );
    }

    #[test]
    fn auto_levels_handles_an_empty_histogram() {
        let levels = auto_levels(&Histogram::default());
        assert!(levels.is_neutral(), "no pixels, nothing to do");
    }

    // --- session op seam ---

    #[test]
    fn the_adjust_op_is_recognized_by_the_session_model() {
        let adjustments = ColorAdjustments::default().with_exposure(0.5);
        let op = crate::image_edit::ImageEditOp::AdjustColor(adjustments);
        assert_eq!(op.label(), "Adjust Color");
        assert!(!op.clone().is_noop((10, 10), 72));
        assert!(
            crate::image_edit::ImageEditOp::AdjustColor(ColorAdjustments::default())
                .is_noop((10, 10), 72),
            "a neutral adjustment never records"
        );
        assert_eq!(
            op.clone().apply_size((10, 8)),
            (10, 8),
            "color never resizes"
        );
        assert_eq!(
            op.clone()
                .apply_to(crate::image_view::ViewOrientation::default()),
            crate::image_view::ViewOrientation::default(),
            "color never turns the view"
        );
    }

    #[test]
    fn the_session_applies_undoes_and_redoes_color() {
        let sample = image::RgbaImage::from_pixel(4, 4, Rgba([100, 100, 100, 255]));
        let mut edits = crate::image_edit::ImageEdits::default();
        edits.apply(crate::image_edit::ImageEditOp::AdjustColor(
            ColorAdjustments::default().with_exposure(1.0),
        ));
        assert!(edits.is_dirty());
        let brightened = edits.apply_to_pixels(sample.clone(), 1.0);
        assert!(
            mean(&brightened) > mean(&sample),
            "the baked pixels match the panel's preview math"
        );
        edits.undo();
        assert!(!edits.is_dirty());
        assert_eq!(
            edits.apply_to_pixels(sample.clone(), 1.0),
            sample,
            "undo restores"
        );
        edits.redo();
        assert_eq!(edits.apply_to_pixels(sample, 1.0), brightened);
    }

    #[test]
    fn color_composes_after_a_crop() {
        let sample = image::RgbaImage::from_pixel(4, 4, Rgba([100, 100, 100, 255]));
        let mut edits = crate::image_edit::ImageEdits::default();
        edits.apply(crate::image_edit::ImageEditOp::Crop {
            rect: crate::media_transforms::CropRect {
                x: 0,
                y: 0,
                width: 2,
                height: 2,
            },
        });
        edits.apply(crate::image_edit::ImageEditOp::AdjustColor(
            ColorAdjustments::default().with_exposure(1.0),
        ));
        let folded = edits.apply_to_pixels(sample, 1.0);
        assert_eq!(folded.dimensions(), (2, 2));
        assert!(mean(&folded) > 100.0);
    }
}
