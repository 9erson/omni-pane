//! Image canvas selection (#449): the GPUI-free geometry and pixel model
//! behind the image viewer's selection tools. A selection is a shape over
//! the displayed image's own pixels — the same space crop ops land in —
//! plus an invert flag, and answers the three questions every selection
//! consumer has: which pixels are in, what bounding box covers them, and
//! what clearing or extracting them does to the raster.
//!
//! A selection itself is transient viewer state, never an edit-session op;
//! the destructive actions that consume it (delete/cut) snapshot the
//! geometry they need into their own op.

use crate::image_edit::clamp_crop;
use crate::media_transforms::CropRect;
#[cfg(test)]
use image::Rgba;
use image::RgbaImage;

/// The widest color distance Instant Alpha treats as "the same color",
/// clamped so a wild tolerance can never silently turn into "select the
/// whole image".
pub const MAX_INSTANT_ALPHA_TOLERANCE: u8 = 128;

/// The tolerance a fresh Instant Alpha selection starts with.
pub const DEFAULT_INSTANT_ALPHA_TOLERANCE: u8 = 32;

/// Screen pixels of drag per step of tolerance.
const DRAG_PER_TOLERANCE: f64 = 2.0;

/// Instant Alpha's tolerance for a drag of `(dx, dy)` screen pixels from the
/// press: right or down widens it, left or up narrows it.
pub fn drag_tolerance(dx: f64, dy: f64) -> u8 {
    let steps = (dx + dy) / DRAG_PER_TOLERANCE;
    (f64::from(DEFAULT_INSTANT_ALPHA_TOLERANCE) + steps)
        .round()
        .clamp(0.0, f64::from(MAX_INSTANT_ALPHA_TOLERANCE)) as u8
}

/// The shape a selection covers, in displayed image pixels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SelectionMask {
    Rectangle {
        rect: CropRect,
    },
    Ellipse {
        rect: CropRect,
    },
    /// A closed freehand path; membership is even-odd point-in-polygon.
    Polygon {
        points: Vec<(u32, u32)>,
    },
    /// Contiguous similarly colored pixels flooded from `seed` with a
    /// per-channel `tolerance`. `bounds` is the flooded region's bounding
    /// box, resolved when the selection was made; replaying the flood from
    /// seed and tolerance reproduces the mask deterministically.
    Color {
        seed: (u32, u32),
        tolerance: u8,
        bounds: CropRect,
    },
}

impl SelectionMask {
    /// The shape's own bounding box, before any invert flag widens it.
    pub fn bounds(&self) -> CropRect {
        match self {
            Self::Rectangle { rect }
            | Self::Ellipse { rect }
            | Self::Color { bounds: rect, .. } => *rect,
            Self::Polygon { points } => {
                let (mut min_x, mut min_y) = (u32::MAX, u32::MAX);
                let (mut max_x, mut max_y) = (0u32, 0u32);
                for (x, y) in points {
                    min_x = min_x.min(*x);
                    min_y = min_y.min(*y);
                    max_x = max_x.max(*x);
                    max_y = max_y.max(*y);
                }
                CropRect {
                    x: min_x,
                    y: min_y,
                    width: max_x.saturating_sub(min_x).max(1),
                    height: max_y.saturating_sub(min_y).max(1),
                }
            }
        }
    }

    /// Rectangle and ellipse membership at `(x, y)`, ignoring the invert
    /// flag. Polygons fill by scanline and a Color shape needs the pixels.
    fn contains(&self, x: u32, y: u32) -> bool {
        match self {
            Self::Rectangle { rect } => {
                x >= rect.x && x < rect.x + rect.width && y >= rect.y && y < rect.y + rect.height
            }
            Self::Ellipse { rect } => {
                let cx = f64::from(rect.x) + f64::from(rect.width) / 2.0;
                let cy = f64::from(rect.y) + f64::from(rect.height) / 2.0;
                let rx = f64::from(rect.width) / 2.0;
                let ry = f64::from(rect.height) / 2.0;
                if rx <= 0.0 || ry <= 0.0 {
                    return false;
                }
                let dx = (f64::from(x) + 0.5 - cx) / rx;
                let dy = (f64::from(y) + 0.5 - cy) / ry;
                dx * dx + dy * dy <= 1.0
            }
            Self::Polygon { .. } | Self::Color { .. } => false,
        }
    }
}

/// Where the edges of a closed path cross the horizontal line `py`, sorted.
/// A point is inside (even-odd) when an odd number lie to its right.
fn crossings(py: f64, points: &[(u32, u32)]) -> Vec<f64> {
    if points.len() < 3 {
        return Vec::new();
    }
    let mut at = Vec::new();
    let mut previous = points[points.len() - 1];
    for &point in points {
        let (ax, ay) = (f64::from(previous.0), f64::from(previous.1));
        let (bx, by) = (f64::from(point.0), f64::from(point.1));
        if (ay > py) != (by > py) {
            at.push(ax + (py - ay) * (bx - ax) / (by - ay));
        }
        previous = point;
    }
    at.sort_by(f64::total_cmp);
    at
}

/// The pixels a flood from a seed color reached: membership over the
/// flooded region's bounding box.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FloodMask {
    bounds: CropRect,
    bits: Vec<bool>,
}

impl FloodMask {
    pub fn bounds(&self) -> CropRect {
        self.bounds
    }

    /// Whether the flood reached the pixel at absolute coordinates.
    pub fn contains(&self, x: u32, y: u32) -> bool {
        let lx = x - self.bounds.x;
        let ly = y - self.bounds.y;
        self.bits[(ly * self.bounds.width + lx) as usize]
    }
}

/// Flood 4-connected pixels within `tolerance` (per channel, clamped to
/// [`MAX_INSTANT_ALPHA_TOLERANCE`]) of the seed's color. `None` when the
/// seed is off the image. The seed itself always belongs to the flood.
pub fn flood_mask(image: &RgbaImage, seed: (u32, u32), tolerance: u8) -> Option<FloodMask> {
    let tolerance = tolerance.min(MAX_INSTANT_ALPHA_TOLERANCE);
    let (width, height) = image.dimensions();
    if seed.0 >= width || seed.1 >= height {
        return None;
    }
    let w = width as usize;
    let h = height as usize;
    let raw = image.as_raw();
    let seed_idx = seed.1 as usize * w + seed.0 as usize;
    let sp = seed_idx * 4;
    let (sr, sg, sb, sa) = (raw[sp], raw[sp + 1], raw[sp + 2], raw[sp + 3]);
    // Compare premultiplied channels, so every fully transparent pixel
    // counts as one color regardless of the RGB its bytes happen to carry,
    // while opaque colors compare channel by channel as usual.
    let sa16 = u16::from(sa);
    let tr = u16::from(sr) * sa16;
    let tg = u16::from(sg) * sa16;
    let tb = u16::from(sb) * sa16;
    let ta = sa16 * 255;
    let tol_scaled = u16::from(tolerance) * 255;

    let seed_opaque = sa == 255;
    let is_close = |idx: usize| -> bool {
        let p = idx * 4;
        let pa = raw[p + 3];
        if seed_opaque && pa == 255 {
            return raw[p].abs_diff(sr) <= tolerance
                && raw[p + 1].abs_diff(sg) <= tolerance
                && raw[p + 2].abs_diff(sb) <= tolerance;
        }
        let pa16 = u16::from(pa);
        (u16::from(raw[p]) * pa16).abs_diff(tr) <= tol_scaled
            && (u16::from(raw[p + 1]) * pa16).abs_diff(tg) <= tol_scaled
            && (u16::from(raw[p + 2]) * pa16).abs_diff(tb) <= tol_scaled
            && (pa16 * 255).abs_diff(ta) <= tol_scaled
    };

    // Scanline 4-connected fill: sweeps horizontal runs directly over raw bytes
    // so the queue holds one entry per contiguous run rather than per pixel.
    let mut visited = vec![false; w * h];
    visited[seed_idx] = true;
    let mut queue = vec![seed_idx];
    let (mut min_x, mut max_x) = (seed.0 as usize, seed.0 as usize);
    let (mut min_y, mut max_y) = (seed.1 as usize, seed.1 as usize);

    while let Some(idx) = queue.pop() {
        let y = idx / w;
        let x = idx - y * w;
        let row_base = y * w;

        let mut lx = x;
        while lx > 0 {
            let ni = row_base + lx - 1;
            if visited[ni] || !is_close(ni) {
                break;
            }
            visited[ni] = true;
            lx -= 1;
        }
        let mut rx = x;
        while rx + 1 < w {
            let ni = row_base + rx + 1;
            if visited[ni] || !is_close(ni) {
                break;
            }
            visited[ni] = true;
            rx += 1;
        }
        if lx < min_x {
            min_x = lx;
        }
        if rx > max_x {
            max_x = rx;
        }
        if y < min_y {
            min_y = y;
        }
        if y > max_y {
            max_y = y;
        }
        if y > 0 {
            let above = row_base - w;
            let mut in_run = false;
            for nx in lx..=rx {
                let ni = above + nx;
                if !visited[ni] && is_close(ni) {
                    if !in_run {
                        visited[ni] = true;
                        queue.push(ni);
                        in_run = true;
                    }
                } else {
                    in_run = false;
                }
            }
        }
        if y + 1 < h {
            let below = row_base + w;
            let mut in_run = false;
            for nx in lx..=rx {
                let ni = below + nx;
                if !visited[ni] && is_close(ni) {
                    if !in_run {
                        visited[ni] = true;
                        queue.push(ni);
                        in_run = true;
                    }
                } else {
                    in_run = false;
                }
            }
        }
    }

    let bw = max_x - min_x + 1;
    let bh = max_y - min_y + 1;
    let bounds = CropRect {
        x: min_x as u32,
        y: min_y as u32,
        width: bw as u32,
        height: bh as u32,
    };
    let bits = if bw == w && bh == h {
        visited
    } else {
        let mut bits = Vec::with_capacity(bw * bh);
        for y in min_y..=max_y {
            let start = y * w + min_x;
            bits.extend_from_slice(&visited[start..start + bw]);
        }
        bits
    };
    Some(FloodMask { bounds, bits })
}

/// The pixel footprint a selection covers: a bounding box plus membership
/// bits over it, with the invert flag already folded in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectionRegion {
    pub bounds: CropRect,
    /// Row-major membership over `bounds`.
    pub bits: Vec<bool>,
}

impl SelectionRegion {
    pub fn contains(&self, x: u32, y: u32) -> bool {
        x >= self.bounds.x
            && x < self.bounds.x + self.bounds.width
            && y >= self.bounds.y
            && y < self.bounds.y + self.bounds.height
            && self.bits[((y - self.bounds.y) * self.bounds.width + (x - self.bounds.x)) as usize]
    }

    /// Whether not one pixel of the source is selected.
    pub fn is_empty(&self) -> bool {
        self.bits.iter().all(|bit| !bit)
    }

    /// The selected pixels as a `bounds`-sized raster: selected pixels keep
    /// their color and alpha, everything else is fully transparent.
    pub fn extract(&self, source: &RgbaImage) -> RgbaImage {
        let mut out = RgbaImage::new(self.bounds.width, self.bounds.height);
        for ly in 0..self.bounds.height {
            for lx in 0..self.bounds.width {
                if self.bits[(ly * self.bounds.width + lx) as usize] {
                    out.put_pixel(
                        lx,
                        ly,
                        *source.get_pixel(self.bounds.x + lx, self.bounds.y + ly),
                    );
                }
            }
        }
        out
    }

    /// A copy of `source` with the selected pixels cleared to full
    /// transparency (delete-to-transparency).
    pub fn clear(&self, source: &RgbaImage) -> RgbaImage {
        let mut out = source.clone();
        for ly in 0..self.bounds.height {
            for lx in 0..self.bounds.width {
                if self.bits[(ly * self.bounds.width + lx) as usize] {
                    let mut pixel = *source.get_pixel(self.bounds.x + lx, self.bounds.y + ly);
                    pixel.0[3] = 0;
                    out.put_pixel(self.bounds.x + lx, self.bounds.y + ly, pixel);
                }
            }
        }
        out
    }
}

/// A committed selection: a shape plus the invert flag. Transient — the
/// viewer owns it, undo/redo never records it; only the ops that consume
/// it reach the edit session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageSelection {
    mask: SelectionMask,
    inverted: bool,
}

impl ImageSelection {
    /// A rectangular selection; `None` when the rectangle covers nothing.
    pub fn rectangle(rect: CropRect) -> Option<Self> {
        (rect.width > 0 && rect.height > 0).then_some(Self {
            mask: SelectionMask::Rectangle { rect },
            inverted: false,
        })
    }

    /// An elliptical selection inscribed in `rect`; `None` when empty.
    pub fn ellipse(rect: CropRect) -> Option<Self> {
        (rect.width > 0 && rect.height > 0).then_some(Self {
            mask: SelectionMask::Ellipse { rect },
            inverted: false,
        })
    }

    /// A freehand closed selection. Points are rounded to whole pixels,
    /// consecutive duplicates dropped; `None` until at least three
    /// distinct points remain.
    pub fn polygon(points: Vec<(f64, f64)>) -> Option<Self> {
        let mut rounded: Vec<(u32, u32)> = Vec::with_capacity(points.len());
        for (x, y) in points {
            let point = (x.max(0.0).round() as u32, y.max(0.0).round() as u32);
            if rounded.last() != Some(&point) {
                rounded.push(point);
            }
        }
        while rounded.len() > 1 && rounded[0] == rounded[rounded.len() - 1] {
            rounded.pop();
        }
        (rounded.len() >= 3).then_some(Self {
            mask: SelectionMask::Polygon { points: rounded },
            inverted: false,
        })
    }

    /// Instant Alpha: flood similarly colored contiguous pixels from
    /// `seed`. `None` when the seed is off the image.
    pub fn instant_alpha(seed: (u32, u32), tolerance: u8, image: &RgbaImage) -> Option<Self> {
        let flood = flood_mask(image, seed, tolerance)?;
        Some(Self {
            mask: SelectionMask::Color {
                seed,
                tolerance: tolerance.min(MAX_INSTANT_ALPHA_TOLERANCE),
                bounds: flood.bounds(),
            },
            inverted: false,
        })
    }

    pub fn mask(&self) -> &SelectionMask {
        &self.mask
    }

    pub fn is_inverted(&self) -> bool {
        self.inverted
    }

    /// Invert: the selection becomes everything it was not. Transient
    /// selection state, never an edit op.
    pub fn invert(&mut self) {
        self.inverted = !self.inverted;
    }

    /// The bounding box the selection's actions work over: the shape's own
    /// bounds, or the whole image when inverted.
    pub fn bounds(&self, dims: (u32, u32)) -> CropRect {
        if self.inverted {
            clamp_crop(
                CropRect {
                    x: 0,
                    y: 0,
                    width: dims.0,
                    height: dims.1,
                },
                dims,
            )
        } else {
            clamp_crop(self.mask.bounds(), dims)
        }
    }

    /// The membership footprint, invert flag folded in. A Color shape
    /// replays its flood against these pixels.
    pub fn region(&self, image: &RgbaImage) -> SelectionRegion {
        let dims = image.dimensions();
        let bounds = self.bounds(dims);
        let flood = match &self.mask {
            SelectionMask::Color {
                seed, tolerance, ..
            } => flood_mask(image, *seed, *tolerance),
            _ => None,
        };
        let count = (bounds.width as usize) * (bounds.height as usize);
        let mut bits = Vec::with_capacity(count);
        for ly in 0..bounds.height {
            // One scanline per row keeps many-vertex outlines cheap.
            let row = match &self.mask {
                SelectionMask::Polygon { points } => {
                    crossings(f64::from(bounds.y + ly) + 0.5, points)
                }
                _ => Vec::new(),
            };
            let mut passed = 0;
            for lx in 0..bounds.width {
                let (x, y) = (bounds.x + lx, bounds.y + ly);
                while passed < row.len() && row[passed] <= f64::from(x) + 0.5 {
                    passed += 1;
                }
                let inside = match &flood {
                    Some(flood) => {
                        // An inverted region spans pixels outside the flood.
                        let b = flood.bounds();
                        (b.x..b.x + b.width).contains(&x)
                            && (b.y..b.y + b.height).contains(&y)
                            && flood.contains(x, y)
                    }
                    None if matches!(self.mask, SelectionMask::Polygon { .. }) => {
                        (row.len() - passed) % 2 == 1
                    }
                    None => self.mask.contains(x, y),
                };
                bits.push(inside != self.inverted);
            }
        }
        SelectionRegion { bounds, bits }
    }

    /// The selected pixels as their own raster (the Copy/Cut payload).
    pub fn extract_pixels(&self, image: &RgbaImage) -> RgbaImage {
        self.region(image).extract(image)
    }

    /// A copy of the image with the selected pixels cleared to transparency
    /// (the Delete/Cut outcome).
    pub fn clear_pixels(&self, image: &RgbaImage) -> RgbaImage {
        self.region(image).clear(image)
    }

    /// The selection redrawn for a raster scaled by `scale` (full
    /// resolution onto a downscaled display raster, or back): geometry
    /// shrinks with the pixels, tolerance is scale-free.
    pub fn scaled(&self, scale: f64) -> Self {
        let shrink = |v: u32| (f64::from(v) * scale).round() as u32;
        let mask = match &self.mask {
            SelectionMask::Rectangle { rect } => SelectionMask::Rectangle {
                rect: CropRect {
                    x: shrink(rect.x),
                    y: shrink(rect.y),
                    width: shrink(rect.width).max(1),
                    height: shrink(rect.height).max(1),
                },
            },
            SelectionMask::Ellipse { rect } => SelectionMask::Ellipse {
                rect: CropRect {
                    x: shrink(rect.x),
                    y: shrink(rect.y),
                    width: shrink(rect.width).max(1),
                    height: shrink(rect.height).max(1),
                },
            },
            SelectionMask::Polygon { points } => SelectionMask::Polygon {
                points: points
                    .iter()
                    .map(|(x, y)| (shrink(*x), shrink(*y)))
                    .collect(),
            },
            SelectionMask::Color {
                seed,
                tolerance,
                bounds,
            } => SelectionMask::Color {
                seed: (shrink(seed.0), shrink(seed.1)),
                tolerance: *tolerance,
                bounds: CropRect {
                    x: shrink(bounds.x),
                    y: shrink(bounds.y),
                    width: shrink(bounds.width).max(1),
                    height: shrink(bounds.height).max(1),
                },
            },
        };
        Self {
            mask,
            inverted: self.inverted,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: u32, y: u32, width: u32, height: u32) -> CropRect {
        CropRect {
            x,
            y,
            width,
            height,
        }
    }

    /// A 10x10 raster, opaque red, with a 4x4 opaque blue square at (6, 0).
    fn sample() -> RgbaImage {
        let mut image = RgbaImage::from_pixel(10, 10, Rgba([255, 0, 0, 255]));
        for y in 0..4 {
            for x in 6..10 {
                image.put_pixel(x, y, Rgba([0, 0, 255, 255]));
            }
        }
        image
    }

    // --- geometry ---

    #[test]
    fn rectangles_contain_their_interior_only() {
        let selection = ImageSelection::rectangle(rect(2, 3, 4, 5)).unwrap();
        assert_eq!(selection.bounds((10, 10)), rect(2, 3, 4, 5));
        let region = selection.region(&sample());
        assert!(region.contains(2, 3));
        assert!(region.contains(5, 7));
        assert!(!region.contains(1, 3));
        assert!(!region.contains(6, 3));
        assert!(!region.contains(2, 8));
    }

    #[test]
    fn empty_rectangles_make_no_selection() {
        assert!(ImageSelection::rectangle(rect(0, 0, 0, 5)).is_none());
        assert!(ImageSelection::ellipse(rect(5, 5, 0, 3)).is_none());
    }

    #[test]
    fn ellipses_keep_the_corners_out_and_the_center_in() {
        let selection = ImageSelection::ellipse(rect(0, 0, 10, 10)).unwrap();
        let region = selection.region(&sample());
        assert!(region.contains(5, 5), "center");
        assert!(!region.contains(0, 0), "corner stays out");
        assert!(!region.contains(9, 0), "far corner stays out");
        assert!(region.contains(3, 5), "well inside the horizontal reach");
        // A tall ellipse reaches further along its long axis but not its
        // narrow one.
        let tall = ImageSelection::ellipse(rect(0, 0, 6, 10))
            .unwrap()
            .region(&sample());
        assert!(tall.contains(2, 8));
        assert!(!tall.contains(5, 0), "beyond the narrow width");
    }

    #[test]
    fn polygons_close_and_take_freehand_points() {
        let triangle = ImageSelection::polygon(vec![
            (0.0, 0.0),
            (8.0, 0.0),
            (8.0, 8.0),
            (0.4, 0.2), // closing tail rounds onto the first point
        ])
        .unwrap();
        let region = triangle.region(&sample());
        assert!(region.contains(7, 1), "inside the triangle");
        assert!(!region.contains(1, 7), "outside the triangle's hypotenuse");
        // Degenerate paths make no selection.
        assert!(ImageSelection::polygon(vec![(1.0, 1.0), (2.0, 2.0)]).is_none());
        assert!(
            ImageSelection::polygon(vec![(3.0, 3.0), (3.0, 3.0), (3.0, 3.0), (3.0, 3.0)]).is_none()
        );
    }

    // --- instant alpha ---

    #[test]
    fn flood_stays_contiguous_and_bounded() {
        let image = sample();
        // The blue square is never reached from the red seed, even at the
        // widest tolerance, because it is not contiguous with it.
        let flood = flood_mask(&image, (0, 0), 0).unwrap();
        let wide = flood_mask(&image, (0, 0), MAX_INSTANT_ALPHA_TOLERANCE).unwrap();
        assert_eq!(flood.bounds(), rect(0, 0, 10, 10));
        assert_eq!(wide.bounds(), rect(0, 0, 10, 10));
        assert!(!wide.contains(7, 1), "the blue island stays out");
        assert!(wide.contains(5, 5));
    }

    #[test]
    fn flood_tolerance_is_per_channel_and_clamped() {
        let mut image = RgbaImage::from_pixel(4, 4, Rgba([100, 100, 100, 255]));
        image.put_pixel(3, 3, Rgba([140, 100, 100, 255]));
        // One channel 40 apart is beyond tolerance 32.
        let tight = flood_mask(&image, (0, 0), 32).unwrap();
        assert!(!tight.contains(3, 3));
        let loose = flood_mask(&image, (0, 0), 40).unwrap();
        assert!(loose.contains(3, 3));
        // The clamp caps how far a tolerance may reach.
        assert_eq!(
            flood_mask(&image, (0, 0), 255).unwrap(),
            flood_mask(&image, (0, 0), MAX_INSTANT_ALPHA_TOLERANCE).unwrap()
        );
        assert!(flood_mask(&image, (9, 0), 32).is_none(), "off-image seed");
    }

    #[test]
    fn instant_alpha_selections_resolved_from_pixels() {
        let image = sample();
        let selection = ImageSelection::instant_alpha((0, 0), 32, &image).unwrap();
        assert_eq!(
            selection.mask(),
            &SelectionMask::Color {
                seed: (0, 0),
                tolerance: 32,
                bounds: rect(0, 0, 10, 10)
            }
        );
        let region = selection.region(&image);
        assert!(region.contains(5, 5));
        assert!(!region.contains(7, 1), "the blue island is not selected");
        assert!(ImageSelection::instant_alpha((20, 20), 32, &image).is_none());
    }

    // --- invert ---

    #[test]
    fn inverting_selects_everything_the_shape_did_not() {
        let mut selection = ImageSelection::rectangle(rect(2, 2, 4, 4)).unwrap();
        assert!(!selection.is_inverted());
        assert_eq!(selection.bounds((10, 10)), rect(2, 2, 4, 4));
        selection.invert();
        assert!(selection.is_inverted());
        assert_eq!(
            selection.bounds((10, 10)),
            rect(0, 0, 10, 10),
            "the inverted bounds are the whole image"
        );
        let region = selection.region(&sample());
        assert!(!region.contains(3, 3), "the old interior drops out");
        assert!(region.contains(0, 0));
        assert!(region.contains(9, 9));
        selection.invert();
        assert!(!selection.is_inverted(), "inverting twice restores");
    }

    // --- pixels ---

    #[test]
    fn extract_puts_selection_pixels_on_transparency() {
        let selection = ImageSelection::rectangle(rect(2, 2, 4, 4)).unwrap();
        let extracted = selection.extract_pixels(&sample());
        assert_eq!(extracted.dimensions(), (4, 4));
        assert_eq!(*extracted.get_pixel(0, 0), Rgba([255, 0, 0, 255]));
        // Nothing was selected in the blue island, so it cannot appear.
        assert!(extracted.pixels().all(|pixel| pixel.0[0] == 255));
    }

    #[test]
    fn clearing_turns_selected_pixels_transparent_in_place() {
        let selection = ImageSelection::rectangle(rect(2, 2, 4, 4)).unwrap();
        let cleared = selection.clear_pixels(&sample());
        assert_eq!(cleared.dimensions(), (10, 10), "the raster keeps its size");
        assert_eq!(*cleared.get_pixel(3, 3), Rgba([255, 0, 0, 0]));
        assert_eq!(
            *cleared.get_pixel(0, 0),
            Rgba([255, 0, 0, 255]),
            "outside stays"
        );
        assert_eq!(
            *cleared.get_pixel(7, 1),
            Rgba([0, 0, 255, 255]),
            "blue island stays"
        );
    }

    #[test]
    fn clearing_an_inverted_selection_empties_the_outside() {
        let mut selection = ImageSelection::rectangle(rect(2, 2, 4, 4)).unwrap();
        selection.invert();
        let cleared = selection.clear_pixels(&sample());
        assert_eq!(
            *cleared.get_pixel(0, 0),
            Rgba([255, 0, 0, 0]),
            "outside cleared"
        );
        assert_eq!(
            *cleared.get_pixel(3, 3),
            Rgba([255, 0, 0, 255]),
            "interior kept"
        );
        assert_eq!(
            *cleared.get_pixel(7, 1),
            Rgba([0, 0, 255, 0]),
            "island cleared too"
        );
    }

    #[test]
    fn alpha_similarity_joins_transparent_runs() {
        let mut image = RgbaImage::from_pixel(4, 4, Rgba([10, 20, 30, 255]));
        image.put_pixel(1, 1, Rgba([10, 20, 30, 0]));
        image.put_pixel(2, 1, Rgba([99, 99, 99, 0]));
        let selection = ImageSelection::instant_alpha((1, 1), 0, &image).unwrap();
        let region = selection.region(&image);
        assert!(region.contains(2, 1), "fully transparent neighbors join");
        assert!(
            !region.contains(0, 0),
            "opaque pixels with other colors stay out"
        );
    }

    #[test]
    fn dragging_widens_and_narrows_the_tolerance_within_bounds() {
        assert_eq!(drag_tolerance(0.0, 0.0), DEFAULT_INSTANT_ALPHA_TOLERANCE);
        assert_eq!(drag_tolerance(40.0, 0.0), 52);
        assert_eq!(drag_tolerance(0.0, -20.0), 22);
        assert_eq!(drag_tolerance(9000.0, 9000.0), MAX_INSTANT_ALPHA_TOLERANCE);
        assert_eq!(drag_tolerance(-9000.0, 0.0), 0);
    }

    // --- scaling (replay on downscaled rasters) ---

    #[test]
    fn scaling_shrinks_geometry_and_keeps_tolerance() {
        let mut selection = ImageSelection::ellipse(rect(10, 20, 40, 30)).unwrap();
        selection.invert();
        let scaled = selection.scaled(0.5);
        assert_eq!(
            scaled.mask(),
            &SelectionMask::Ellipse {
                rect: rect(5, 10, 20, 15)
            }
        );
        assert!(scaled.is_inverted(), "the invert flag survives");

        let alpha = ImageSelection::instant_alpha((4, 6), 48, &sample()).unwrap();
        let scaled = alpha.scaled(2.0);
        assert_eq!(
            scaled.mask(),
            &SelectionMask::Color {
                seed: (8, 12),
                tolerance: 48,
                bounds: rect(0, 0, 20, 20)
            }
        );

        let polygon =
            ImageSelection::polygon(vec![(10.0, 10.0), (20.0, 10.0), (10.0, 20.0)]).unwrap();
        assert_eq!(
            polygon.scaled(0.25).mask(),
            &SelectionMask::Polygon {
                points: vec![(3, 3), (5, 3), (3, 5)]
            }
        );
    }
}
