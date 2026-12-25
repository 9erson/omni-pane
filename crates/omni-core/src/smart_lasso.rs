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
    let lattice = Lattice { image };
    let radius = i64::from(radius.max(1));
    let mut anchors: Vec<(i64, i64)> = resample(rough, (radius * 2) as f64)
        .into_iter()
        .map(|at| lattice.nearest_edge(at, radius))
        .collect();
    anchors.dedup();
    if anchors.len() < 3 {
        return rough.to_vec();
    }
    let mut outline = Vec::new();
    for (index, &from) in anchors.iter().enumerate() {
        let to = anchors[(index + 1) % anchors.len()];
        lattice.walk(from, to, radius, &mut outline);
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

/// The `(width + 1) × (height + 1)` corners between an image's pixels.
struct Lattice<'a> {
    image: &'a RgbaImage,
}

impl Lattice<'_> {
    fn size(&self) -> (i64, i64) {
        (
            i64::from(self.image.width()),
            i64::from(self.image.height()),
        )
    }

    /// The contrast among the pixels touching a corner.
    fn strength(&self, (x, y): (i64, i64)) -> u8 {
        let (width, height) = self.size();
        let (mut low, mut high) = ([u8::MAX; 4], [0u8; 4]);
        for (px, py) in [(x - 1, y - 1), (x, y - 1), (x - 1, y), (x, y)] {
            let pixel = self
                .image
                .get_pixel(
                    px.clamp(0, width - 1) as u32,
                    py.clamp(0, height - 1) as u32,
                )
                .0;
            // Premultiplied, so invisible RGB under zero alpha is no edge.
            let alpha = u16::from(pixel[3]);
            for channel in 0..4 {
                let value = if channel == 3 {
                    pixel[3]
                } else {
                    (u16::from(pixel[channel]) * alpha / 255) as u8
                };
                low[channel] = low[channel].min(value);
                high[channel] = high[channel].max(value);
            }
        }
        (0..4).map(|c| high[c] - low[c]).max().unwrap_or(0)
    }

    /// The best edge corner within `radius` of `at`, preferring strong and
    /// close; `at` itself when nothing there is an edge.
    fn nearest_edge(&self, at: (f64, f64), radius: i64) -> (i64, i64) {
        let (width, height) = self.size();
        let origin = (
            (at.0.round() as i64).clamp(0, width),
            (at.1.round() as i64).clamp(0, height),
        );
        let mut best = (f64::MIN, origin);
        for y in (origin.1 - radius).max(0)..=(origin.1 + radius).min(height) {
            for x in (origin.0 - radius).max(0)..=(origin.0 + radius).min(width) {
                let strength = self.strength((x, y));
                let distance = (x as f64 - at.0).hypot(y as f64 - at.1);
                if strength < MIN_EDGE || distance > radius as f64 {
                    continue;
                }
                let score = f64::from(strength) - distance * 4.0;
                if score > best.0 {
                    best = (score, (x, y));
                }
            }
        }
        best.1
    }

    /// Append the cheapest 4-connected path from `from` up to, not
    /// including, `to`, searched within `radius` of their bounding box.
    fn walk(&self, from: (i64, i64), to: (i64, i64), radius: i64, out: &mut Vec<(i64, i64)>) {
        let (width, height) = self.size();
        let left = (from.0.min(to.0) - radius).max(0);
        let top = (from.1.min(to.1) - radius).max(0);
        let columns = (from.0.max(to.0) + radius).min(width) - left + 1;
        let rows = (from.1.max(to.1) + radius).min(height) - top + 1;
        let index = |(x, y): (i64, i64)| ((y - top) * columns + (x - left)) as usize;
        let (dx, dy) = ((to.0 - from.0) as f64, (to.1 - from.1) as f64);
        let length = dx.hypot(dy).max(1.0);
        let step_cost = |at: (i64, i64)| {
            let flatness = 255 - u32::from(self.strength(at));
            let off_line =
                ((at.0 - from.0) as f64 * dy - (at.1 - from.1) as f64 * dx).abs() / length;
            20 + flatness * 4 + ((off_line / radius as f64).min(1.0) * 100.0) as u32
        };
        let count = (columns * rows) as usize;
        let mut cost = vec![u32::MAX; count];
        let mut previous = vec![from; count];
        cost[index(from)] = 0;
        let mut queue = BinaryHeap::from([Reverse((0u32, from.0, from.1))]);
        while let Some(Reverse((reached, x, y))) = queue.pop() {
            if (x, y) == to {
                break;
            }
            if reached > cost[index((x, y))] {
                continue;
            }
            for next in [(x - 1, y), (x + 1, y), (x, y - 1), (x, y + 1)] {
                if next.0 < left || next.0 >= left + columns || next.1 < top || next.1 >= top + rows
                {
                    continue;
                }
                let total = reached + step_cost(next);
                if total < cost[index(next)] {
                    cost[index(next)] = total;
                    previous[index(next)] = (x, y);
                    queue.push(Reverse((total, next.0, next.1)));
                }
            }
        }
        let start = out.len();
        let mut at = to;
        while at != from {
            at = previous[index(at)];
            out.push(at);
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
