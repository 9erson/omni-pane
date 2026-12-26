//! Smart Lasso (#449): turns a rough hand-drawn outline into one that
//! follows the image's own edges. Paths run on the pixel *corner* lattice,
//! so a snapped outline sits exactly on a boundary between pixels and the
//! result is an ordinary polygon selection.
//!
//! The drawn path is resampled into anchors, each anchor moves to the
//! strongest edge within reach, and neighbouring anchors are joined by the
//! cheapest path that hugs edges. Where there is no edge, the outline keeps
//! close to what was drawn.

use image::RgbaImage;
use std::cmp::Reverse;
use std::collections::BinaryHeap;

/// The weakest per-channel contrast an anchor treats as an edge.
const MIN_EDGE: u8 = 24;

/// Snap `rough` (corner coordinates, closed implicitly) to the edges within
/// `radius` pixels of it. Returns the outline's vertices.
pub fn snap(image: &RgbaImage, rough: &[(f64, f64)], radius: u32) -> Vec<(f64, f64)> {
    let width = i64::from(image.width());
    let height = i64::from(image.height());
    if rough.is_empty() || width == 0 || height == 0 {
        return rough.to_vec();
    }
    let radius = i64::from(radius.max(1));
    let samples = resample(rough, (radius * 2) as f64);
    if samples.len() < 3 {
        return rough.to_vec();
    }

    // Bound the corner-lattice region that anchor snapping and segment walks
    // can touch so edge strengths and Dijkstra scratch buffers stay compact
    // and are reused across every segment.
    let (mut min_x, mut max_x) = (width, 0i64);
    let (mut min_y, mut max_y) = (height, 0i64);
    for &(sx, sy) in &samples {
        let cx = (sx.round() as i64).clamp(0, width);
        let cy = (sy.round() as i64).clamp(0, height);
        min_x = min_x.min(cx);
        max_x = max_x.max(cx);
        min_y = min_y.min(cy);
        max_y = max_y.max(cy);
    }
    let pad = radius * 2 + 1;
    let roi_left = (min_x - pad).max(0);
    let roi_top = (min_y - pad).max(0);
    let roi_right = (max_x + pad).min(width);
    let roi_bottom = (max_y + pad).min(height);
    let mut lattice = Lattice::new(image, roi_left, roi_top, roi_right, roi_bottom);

    let mut anchors: Vec<(i64, i64)> = samples
        .into_iter()
        .map(|at| lattice.nearest_edge(at, radius))
        .collect();
    anchors.dedup();
    if anchors.len() < 3 {
        return rough.to_vec();
    }
    let mut scratch = WalkScratch::new(lattice.roi_len());
    let mut outline = Vec::new();
    for (index, &from) in anchors.iter().enumerate() {
        let to = anchors[(index + 1) % anchors.len()];
        lattice.walk(from, to, radius, &mut scratch, &mut outline);
    }
    corners_only(&outline)
}

/// Points every `spacing` or less along the closed path, drawn vertices
/// included.
fn resample(path: &[(f64, f64)], spacing: f64) -> Vec<(f64, f64)> {
    let mut out: Vec<(f64, f64)> = Vec::new();
    let mut travelled = spacing;
    for (index, &from) in path.iter().enumerate() {
        let to = path[(index + 1) % path.len()];
        let length = (to.0 - from.0).hypot(to.1 - from.1);
        let mut along = (spacing - travelled).max(0.0);
        while along < length {
            let t = along / length;
            out.push((from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t));
            travelled = -along;
            along += spacing;
        }
        travelled += length;
    }
    out
}

/// Drop the vertices in the middle of straight runs.
fn corners_only(outline: &[(i64, i64)]) -> Vec<(f64, f64)> {
    let count = outline.len();
    (0..count)
        .filter(|&i| {
            let (a, b, c) = (
                outline[(i + count - 1) % count],
                outline[i],
                outline[(i + 1) % count],
            );
            (b.0 - a.0, b.1 - a.1) != (c.0 - b.0, c.1 - b.1)
        })
        .map(|i| (outline[i].0 as f64, outline[i].1 as f64))
        .collect()
}

/// Reusable Dijkstra scratch buffers for [`Lattice::walk`]. A generation
/// stamp avoids clearing the whole grid between segments.
struct WalkScratch {
    cost: Vec<u32>,
    stamp: Vec<u32>,
    previous: Vec<u32>,
    generation: u32,
    queue: BinaryHeap<Reverse<(u32, u32)>>,
}

impl WalkScratch {
    fn new(len: usize) -> Self {
        Self {
            cost: vec![u32::MAX; len],
            stamp: vec![0; len],
            previous: vec![0; len],
            generation: 0,
            queue: BinaryHeap::new(),
        }
    }

    fn begin(&mut self) -> u32 {
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.stamp.fill(0);
            self.generation = 1;
        }
        self.queue.clear();
        self.generation
    }
}

/// The `(width + 1) × (height + 1)` corners between an image's pixels, with a
/// lazy edge-strength cache scoped to the active bounding box.
struct Lattice<'a> {
    raw: &'a [u8],
    width: i64,
    height: i64,
    roi_left: i64,
    roi_top: i64,
    roi_cols: i64,
    roi_rows: i64,
    strength_cache: Vec<i16>,
}

impl<'a> Lattice<'a> {
    fn new(
        image: &'a RgbaImage,
        roi_left: i64,
        roi_top: i64,
        roi_right: i64,
        roi_bottom: i64,
    ) -> Self {
        let roi_cols = roi_right - roi_left + 1;
        let roi_rows = roi_bottom - roi_top + 1;
        let count = (roi_cols * roi_rows) as usize;
        Self {
            raw: image.as_raw(),
            width: i64::from(image.width()),
            height: i64::from(image.height()),
            roi_left,
            roi_top,
            roi_cols,
            roi_rows,
            strength_cache: vec![-1; count],
        }
    }

    #[inline]
    fn roi_len(&self) -> usize {
        (self.roi_cols * self.roi_rows) as usize
    }

    #[inline]
    fn roi_index(&self, x: i64, y: i64) -> usize {
        ((y - self.roi_top) * self.roi_cols + (x - self.roi_left)) as usize
    }

    #[inline]
    fn premul_pixel(&self, px: i64, py: i64) -> [u8; 4] {
        let cx = px.clamp(0, self.width - 1) as usize;
        let cy = py.clamp(0, self.height - 1) as usize;
        let offset = (cy * self.width as usize + cx) * 4;
        let r = self.raw[offset];
        let g = self.raw[offset + 1];
        let b = self.raw[offset + 2];
        let a = self.raw[offset + 3];
        if a == 255 {
            return [r, g, b, 255];
        }
        let alpha = u16::from(a);
        [
            (u16::from(r) * alpha / 255) as u8,
            (u16::from(g) * alpha / 255) as u8,
            (u16::from(b) * alpha / 255) as u8,
            a,
        ]
    }

    /// The contrast among the pixels touching a corner (uncached).
    #[inline]
    fn compute_strength(&self, x: i64, y: i64) -> u8 {
        let p0 = self.premul_pixel(x - 1, y - 1);
        let p1 = self.premul_pixel(x, y - 1);
        let p2 = self.premul_pixel(x - 1, y);
        let p3 = self.premul_pixel(x, y);
        let mut best = 0u8;
        for c in 0..4 {
            let low = p0[c].min(p1[c]).min(p2[c]).min(p3[c]);
            let high = p0[c].max(p1[c]).max(p2[c]).max(p3[c]);
            let diff = high - low;
            if diff > best {
                best = diff;
            }
        }
        best
    }

    /// The contrast among the pixels touching a corner, cached inside the ROI.
    #[inline]
    fn strength(&mut self, x: i64, y: i64) -> u8 {
        if x >= self.roi_left
            && x < self.roi_left + self.roi_cols
            && y >= self.roi_top
            && y < self.roi_top + self.roi_rows
        {
            let idx = self.roi_index(x, y);
            let cached = self.strength_cache[idx];
            if cached >= 0 {
                return cached as u8;
            }
            let val = self.compute_strength(x, y);
            self.strength_cache[idx] = i16::from(val);
            val
        } else {
            self.compute_strength(x, y)
        }
    }

    /// The best edge corner within `radius` of `at`, preferring strong and
    /// close; `at` itself when nothing there is an edge.
    fn nearest_edge(&mut self, at: (f64, f64), radius: i64) -> (i64, i64) {
        let origin = (
            (at.0.round() as i64).clamp(0, self.width),
            (at.1.round() as i64).clamp(0, self.height),
        );
        let radius_f = radius as f64;
        let radius_sq = radius_f * radius_f;
        let mut best = (f64::MIN, origin);
        let y_start = (origin.1 - radius).max(0);
        let y_end = (origin.1 + radius).min(self.height);
        let x_start = (origin.0 - radius).max(0);
        let x_end = (origin.0 + radius).min(self.width);
        for y in y_start..=y_end {
            let dy = y as f64 - at.1;
            let dy_sq = dy * dy;
            for x in x_start..=x_end {
                let dx = x as f64 - at.0;
                if dx * dx + dy_sq > radius_sq {
                    continue;
                }
                let strength = self.strength(x, y);
                if strength < MIN_EDGE {
                    continue;
                }
                let score = f64::from(strength) - (dx * dx + dy_sq).sqrt() * 4.0;
                if score > best.0 {
                    best = (score, (x, y));
                }
            }
        }
        best.1
    }

    /// Append the cheapest 4-connected path from `from` up to, not
    /// including, `to`, searched within `radius` of their bounding box.
    fn walk(
        &mut self,
        from: (i64, i64),
        to: (i64, i64),
        radius: i64,
        scratch: &mut WalkScratch,
        out: &mut Vec<(i64, i64)>,
    ) {
        if from == to {
            return;
        }
        let left = (from.0.min(to.0) - radius).max(0);
        let top = (from.1.min(to.1) - radius).max(0);
        let right = (from.0.max(to.0) + radius).min(self.width);
        let bottom = (from.1.max(to.1) + radius).min(self.height);
        let (dx, dy) = ((to.0 - from.0) as f64, (to.1 - from.1) as f64);
        let length = dx.hypot(dy).max(1.0);
        let inv_len_radius = 100.0 / (length * radius as f64);
        let roi_cols = self.roi_cols as usize;
        let roi_left = self.roi_left;
        let roi_top = self.roi_top;

        let stamp_gen = scratch.begin();
        let from_idx = self.roi_index(from.0, from.1);
        let to_idx = self.roi_index(to.0, to.1);
        scratch.stamp[from_idx] = stamp_gen;
        scratch.cost[from_idx] = 0;
        scratch.queue.push(Reverse((0u32, from_idx as u32)));

        while let Some(Reverse((reached, idx_u32))) = scratch.queue.pop() {
            let idx = idx_u32 as usize;
            if idx == to_idx {
                break;
            }
            if scratch.stamp[idx] == stamp_gen && reached > scratch.cost[idx] {
                continue;
            }
            let ry = idx / roi_cols;
            let rx = idx - ry * roi_cols;
            let x = roi_left + rx as i64;
            let y = roi_top + ry as i64;

            let neighbors: [(i64, i64, usize); 4] = [
                (x - 1, y, idx.wrapping_sub(1)),
                (x + 1, y, idx + 1),
                (x, y - 1, idx.wrapping_sub(roi_cols)),
                (x, y + 1, idx + roi_cols),
            ];
            for (nx, ny, nidx) in neighbors {
                if nx < left || nx > right || ny < top || ny > bottom {
                    continue;
                }
                let flatness = 255 - u32::from(self.strength(nx, ny));
                let cross = ((nx - from.0) as f64 * dy - (ny - from.1) as f64 * dx).abs();
                let penalty = (cross * inv_len_radius).min(100.0) as u32;
                let total = reached + 20 + flatness * 4 + penalty;
                let prev_cost = if scratch.stamp[nidx] == stamp_gen {
                    scratch.cost[nidx]
                } else {
                    u32::MAX
                };
                if total < prev_cost {
                    scratch.stamp[nidx] = stamp_gen;
                    scratch.cost[nidx] = total;
                    scratch.previous[nidx] = idx_u32;
                    scratch.queue.push(Reverse((total, nidx as u32)));
                }
            }
        }
        if scratch.stamp[to_idx] != stamp_gen {
            return;
        }
        let start = out.len();
        let mut cur = to_idx;
        while cur != from_idx {
            cur = scratch.previous[cur] as usize;
            let ry = cur / roi_cols;
            let rx = cur - ry * roi_cols;
            out.push((roi_left + rx as i64, roi_top + ry as i64));
        }
        out[start..].reverse();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image_selection::ImageSelection;
    use image::Rgba;

    /// Red 60×60 with a blue block over x 15..45, y 20..40.
    fn block() -> RgbaImage {
        RgbaImage::from_fn(60, 60, |x, y| {
            if (15..45).contains(&x) && (20..40).contains(&y) {
                Rgba([0, 0, 255, 255])
            } else {
                Rgba([255, 0, 0, 255])
            }
        })
    }

    #[test]
    fn a_sloppy_outline_snaps_exactly_onto_the_object() {
        let rough = [
            (12.0, 17.0),
            (30.0, 23.0),
            (48.0, 18.0),
            (43.0, 30.0),
            (47.0, 43.0),
            (30.0, 37.0),
            (12.0, 42.0),
            (18.0, 30.0),
        ];
        let image = block();
        let selection = ImageSelection::polygon(snap(&image, &rough, 6)).unwrap();
        let region = selection.region(&image);
        for y in 0..60 {
            for x in 0..60 {
                let inside = (15..45).contains(&x) && (20..40).contains(&y);
                assert_eq!(region.contains(x, y), inside, "pixel {x},{y}");
            }
        }
    }

    #[test]
    fn without_edges_the_outline_stays_near_what_was_drawn() {
        let image = RgbaImage::from_pixel(60, 60, Rgba([9, 9, 9, 255]));
        let rough = [(10.0, 10.0), (50.0, 10.0), (50.0, 50.0), (10.0, 50.0)];
        let selection = ImageSelection::polygon(snap(&image, &rough, 6)).unwrap();
        let bounds = selection.bounds((60, 60));
        assert_eq!(
            (bounds.x, bounds.y, bounds.width, bounds.height),
            (10, 10, 40, 40)
        );
    }

    #[test]
    fn paths_off_the_image_and_tiny_paths_are_safe() {
        let image = block();
        let rough = [(-20.0, -20.0), (90.0, -5.0), (90.0, 90.0)];
        assert!(
            snap(&image, &rough, 6)
                .iter()
                .all(|p| (0.0..=60.0).contains(&p.0) && (0.0..=60.0).contains(&p.1))
        );
        assert_eq!(snap(&image, &[(1.0, 1.0)], 6), vec![(1.0, 1.0)]);
        assert!(snap(&image, &[], 6).is_empty());
    }
}
