//! GPUI-free Vision feature model (#452): the pieces of Remove Background
//! and Live Text that are pure math over pixels and rectangles, so the
//! macOS Vision bridge in the pane only has to produce the inputs.
//!
//! Remove Background is a per-pixel foreground coverage raster from Apple's
//! segmentation; folding it over an image is an alpha multiplication, and it
//! records as one undoable [`ImageEditOp`] that replays exactly (the mask
//! rides in the op — Vision itself is never re-run for undo/redo).
//!
//! Live Text recognition returns line boxes in Vision's normalized
//! bottom-left coordinate space; [`region_from_normalized`] maps them into
//! the displayed image's own pixel space, where drag selection and copy
//! compose with the same geometry the crop and selection tools use.

use crate::image_edit::clamp_crop;
use crate::media_transforms::CropRect;
use image::RgbaImage;
use std::sync::Arc;

/// Per-pixel foreground coverage (row-major, `0` = background, `255` =
/// foreground) for a raster of `width` x `height`, straight from Vision's
/// mask pixel buffer. Values between the ends are soft edges.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AlphaMask {
    width: u32,
    height: u32,
    coverage: Arc<Vec<u8>>,
}

impl AlphaMask {
    /// A coverage raster; `None` when `coverage` does not fill the raster.
    pub fn new(width: u32, height: u32, coverage: Vec<u8>) -> Option<Self> {
        let count = u64::from(width) * u64::from(height);
        (coverage.len() as u64 == count && count > 0).then_some(Self {
            width,
            height,
            coverage: Arc::new(coverage),
        })
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Whether not one pixel was classified as background: applying the
    /// mask would change nothing, so the op is a session no-op.
    pub fn is_full(&self) -> bool {
        self.coverage.iter().all(|value| *value == u8::MAX)
    }

    /// Whether every pixel was classified as background: Vision found no
    /// subject, and the committing pane refuses the op.
    pub fn is_empty(&self) -> bool {
        self.coverage.iter().all(|value| *value == 0)
    }

    /// A copy of `pixels` with every pixel's alpha multiplied by its
    /// coverage: background leaves the image through transparency while
    /// colors keep their exact values. The mask stretches to the raster
    /// (nearest-neighbor), so a downscaled display replay lines up even
    /// when thumbnail rounding leaves it a pixel off.
    pub fn apply_to(&self, pixels: &RgbaImage) -> RgbaImage {
        let (w, h) = pixels.dimensions();
        let mut out = pixels.clone();
        for (x, y, pixel) in out.enumerate_pixels_mut() {
            let sx = (u64::from(x) * u64::from(self.width) / u64::from(w)) as usize;
            let sy = (u64::from(y) * u64::from(self.height) / u64::from(h)) as usize;
            let coverage = u16::from(self.coverage[sy * self.width as usize + sx]);
            pixel.0[3] = ((u16::from(pixel.0[3]) * coverage + 127) / 255) as u8;
        }
        out
    }
}

/// One recognized text line, in the displayed image's own pixel space —
/// the same space crop rects and selections live in.
#[derive(Clone, Debug, PartialEq)]
pub struct TextRegion {
    pub text: String,
    pub confidence: f32,
    pub rect: CropRect,
}

/// Vision reports line boxes normalized to the image with the origin at
/// the bottom-left; map one into pixel space with the origin at the
/// top-left, rounded and clamped onto the raster.
pub fn region_from_normalized(
    text: String,
    confidence: f32,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    dims: (u32, u32),
) -> TextRegion {
    // Clip each edge onto the raster, so a box hanging off the image
    // shrinks instead of sliding.
    let edge = |v: f64, max: u32| (v * f64::from(max)).round().clamp(0.0, f64::from(max)) as u32;
    let left = edge(x, dims.0);
    let top = edge(1.0 - y - height, dims.1);
    let rect = CropRect {
        x: left,
        y: top,
        width: (edge(x + width, dims.0) - left).max(1),
        height: (edge(1.0 - y, dims.1) - top).max(1),
    };
    TextRegion {
        text,
        confidence,
        rect: clamp_crop(rect, dims),
    }
}

/// Recognition quality floor: below this mean confidence the overlay says
/// so, so the copied text is never presented as trustworthy.
pub const LOW_CONFIDENCE_THRESHOLD: f32 = 0.35;

/// The recognized text of one image: the lines Vision found, kept in
/// reading order. No results means no overlay at all.
#[derive(Clone, Debug, PartialEq)]
pub struct LiveText {
    regions: Vec<TextRegion>,
}

impl LiveText {
    /// Build from recognition output. Whitespace-only lines are dropped;
    /// `None` when nothing readable remains (the pane shows the honest
    /// "no text found" pill and never opens an overlay).
    pub fn new(regions: Vec<TextRegion>) -> Option<Self> {
        let regions: Vec<_> = regions
            .into_iter()
            .filter(|region| !region.text.trim().is_empty())
            .collect();
        (!regions.is_empty()).then_some(Self { regions })
    }

    pub fn regions(&self) -> &[TextRegion] {
        &self.regions
    }

    pub fn mean_confidence(&self) -> f32 {
        let total: f32 = self.regions.iter().map(|r| r.confidence).sum();
        total / self.regions.len() as f32
    }

    /// The recognition quality notice, when the mean confidence falls
    /// below [`LOW_CONFIDENCE_THRESHOLD`].
    pub fn quality_notice(&self) -> Option<&'static str> {
        (self.mean_confidence() < LOW_CONFIDENCE_THRESHOLD)
            .then_some("Recognition confidence is low — review the copied text")
    }

    /// The lines whose boxes overlap `area`, joined in reading order
    /// (the recognition order, which Vision returns top-to-bottom).
    /// `None` when the area touches no line.
    pub fn selected_text(&self, area: CropRect) -> Option<String> {
        let hit = |rect: &CropRect| {
            rect.x < area.x + area.width
                && area.x < rect.x + rect.width
                && rect.y < area.y + area.height
                && area.y < rect.y + rect.height
        };
        let text = self
            .regions
            .iter()
            .filter(|region| hit(&region.rect))
            .map(|region| region.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        (!text.is_empty()).then_some(text)
    }

    /// All recognized text — the Select All copy.
    pub fn all_text(&self) -> Option<String> {
        let text = self
            .regions
            .iter()
            .map(|region| region.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        (!text.is_empty()).then_some(text)
    }

    /// The bounds a Select All marks on the canvas: the union of every
    /// line box inside `dims`.
    pub fn full_bounds(&self, dims: (u32, u32)) -> CropRect {
        let (mut min_x, mut min_y) = (u32::MAX, u32::MAX);
        let (mut max_x, mut max_y) = (0u32, 0u32);
        for region in &self.regions {
            let rect = clamp_crop(region.rect, dims);
            min_x = min_x.min(rect.x);
            min_y = min_y.min(rect.y);
            max_x = max_x.max(rect.x + rect.width);
            max_y = max_y.max(rect.y + rect.height);
        }
        if min_x >= max_x || min_y >= max_y {
            return clamp_crop(
                CropRect {
                    x: 0,
                    y: 0,
                    width: dims.0,
                    height: dims.1,
                },
                dims,
            );
        }
        clamp_crop(
            CropRect {
                x: min_x,
                y: min_y,
                width: max_x - min_x,
                height: max_y - min_y,
            },
            dims,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    fn rect(x: u32, y: u32, width: u32, height: u32) -> CropRect {
        CropRect {
            x,
            y,
            width,
            height,
        }
    }

    /// Left pixel foreground, right pixel background.
    fn half_mask() -> AlphaMask {
        AlphaMask::new(2, 1, vec![255, 0]).unwrap()
    }

    #[test]
    fn mask_alpha_multiplies_coverage_and_keeps_foreground_colors() {
        let mut pixels = RgbaImage::new(2, 1);
        pixels.put_pixel(0, 0, Rgba([10, 20, 30, 255]));
        pixels.put_pixel(1, 0, Rgba([40, 50, 60, 200]));
        let cut = half_mask().apply_to(&pixels);
        assert_eq!(
            cut.get_pixel(0, 0),
            &Rgba([10, 20, 30, 255]),
            "foreground keeps its color and alpha"
        );
        assert_eq!(
            cut.get_pixel(1, 0),
            &Rgba([40, 50, 60, 0]),
            "background leaves through full transparency"
        );

        // Soft coverage scales the existing alpha, rounding to nearest.
        let soft = AlphaMask::new(1, 1, vec![128]).unwrap();
        let softened = soft.apply_to(&image::imageops::crop_imm(&pixels, 1, 0, 1, 1).to_image());
        assert_eq!(softened.get_pixel(0, 0).0[3], 100, "200 * 128 / 255 ≈ 100");
    }

    #[test]
    fn malformed_masks_are_refused_and_endpoints_are_recognized() {
        assert!(AlphaMask::new(2, 1, vec![255]).is_none(), "short raster");
        assert!(AlphaMask::new(0, 0, Vec::new()).is_none());
        let mask = half_mask();
        assert!(!mask.is_full());
        assert!(!mask.is_empty());
        assert!(AlphaMask::new(2, 1, vec![255, 255]).unwrap().is_full());
        assert!(AlphaMask::new(2, 1, vec![0, 0]).unwrap().is_empty());
    }

    #[test]
    fn masks_stretch_onto_a_downscaled_raster() {
        // Left half foreground over a 4x2 source, replayed on 2x1.
        let mask = AlphaMask::new(4, 2, vec![255, 255, 0, 0, 255, 255, 0, 0]).unwrap();
        let cut = mask.apply_to(&RgbaImage::from_pixel(2, 1, Rgba([1, 2, 3, 255])));
        assert_eq!(cut.get_pixel(0, 0).0[3], 255);
        assert_eq!(cut.get_pixel(1, 0).0[3], 0);
    }

    // --- Remove Background as a session op ---

    #[test]
    fn removing_background_records_an_undoable_alpha_edit() {
        use crate::image_edit::{ImageEditOp, ImageEdits};
        let mut pixels = RgbaImage::new(2, 1);
        pixels.put_pixel(0, 0, Rgba([10, 20, 30, 255]));
        pixels.put_pixel(1, 0, Rgba([40, 50, 60, 255]));
        let mut edits = ImageEdits::default();
        let op = ImageEditOp::RemoveBackground { mask: half_mask() };
        assert_eq!(op.label(), "Remove Background");
        assert_eq!(op.clone().apply_size((2, 1)), (2, 1), "never resizes");
        assert_eq!(
            op.clone()
                .apply_to(crate::image_view::ViewOrientation::default()),
            crate::image_view::ViewOrientation::default(),
            "never turns the view"
        );
        assert!(!op.is_noop((2, 1), 72));
        assert!(
            ImageEditOp::RemoveBackground {
                mask: AlphaMask::new(2, 1, vec![255, 255]).unwrap()
            }
            .is_noop((2, 1), 72),
            "a fully-foreground mask changes nothing"
        );

        edits.apply(op);
        assert!(edits.is_dirty());
        let cut = edits.apply_to_pixels(pixels.clone(), 1.0);
        assert_eq!(cut.get_pixel(0, 0), &Rgba([10, 20, 30, 255]));
        assert_eq!(cut.get_pixel(1, 0), &Rgba([40, 50, 60, 0]));

        // Undo restores the exact source pixels.
        edits.undo();
        assert_eq!(edits.apply_to_pixels(pixels.clone(), 1.0), pixels);
    }

    #[test]
    fn background_removal_composes_with_selection_ops_and_downscale() {
        use crate::image_edit::{ImageEditOp, ImageEdits};
        use crate::image_selection::ImageSelection;
        let mut pixels = RgbaImage::new(2, 2);
        pixels.put_pixel(0, 0, Rgba([10, 0, 0, 255]));
        pixels.put_pixel(1, 0, Rgba([20, 0, 0, 255]));
        pixels.put_pixel(0, 1, Rgba([0, 30, 0, 255]));
        pixels.put_pixel(1, 1, Rgba([0, 40, 0, 255]));
        let mut edits = ImageEdits::default();
        // A selection clear recorded first, then the mask over it.
        edits.apply(ImageEditOp::ClearSelection(
            ImageSelection::rectangle(rect(0, 0, 1, 1)).unwrap(),
        ));
        edits.apply(ImageEditOp::RemoveBackground {
            mask: AlphaMask::new(2, 2, vec![255, 255, 255, 0]).unwrap(),
        });
        let folded = edits.apply_to_pixels(pixels.clone(), 1.0);
        assert_eq!(
            folded.get_pixel(0, 0),
            &Rgba([10, 0, 0, 0]),
            "the earlier selection clear survives the mask"
        );
        assert_eq!(folded.get_pixel(1, 0), &Rgba([20, 0, 0, 255]));
        assert_eq!(folded.get_pixel(0, 1), &Rgba([0, 30, 0, 255]));
        assert_eq!(
            folded.get_pixel(1, 1),
            &Rgba([0, 40, 0, 0]),
            "the masked-out corner goes transparent"
        );

        // Replay against a half-scale raster: the mask subsamples to match.
        let small = RgbaImage::from_pixel(1, 1, Rgba([9, 9, 9, 255]));
        let replayed = edits.apply_to_pixels(small, 0.5);
        assert_eq!(replayed.get_pixel(0, 0), &Rgba([9, 9, 9, 0]));
    }

    // --- Live Text ---

    #[test]
    fn normalized_vision_boxes_map_to_pixel_rects_with_a_flip() {
        // Bottom half of a 100x50 image in Vision's coordinates (y grows
        // upward) is the top half in pixel space.
        let region = region_from_normalized("HI".into(), 0.9, 0.0, 0.5, 1.0, 0.5, (100, 50));
        assert_eq!(region.rect, rect(0, 0, 100, 25));
        // Boxes clamp onto the image.
        let region = region_from_normalized("HI".into(), 0.9, 0.9, 0.9, 0.5, 0.5, (100, 50));
        assert_eq!(region.rect, rect(90, 0, 10, 5));
    }

    #[test]
    fn drag_selection_reads_the_lines_it_covers_in_order() {
        let regions = vec![
            region_from_normalized("ONE".into(), 0.9, 0.0, 0.8, 0.4, 0.15, (100, 100)),
            region_from_normalized("TWO".into(), 0.9, 0.0, 0.4, 0.4, 0.15, (100, 100)),
            region_from_normalized("THREE".into(), 0.9, 0.0, 0.0, 0.4, 0.15, (100, 100)),
        ];
        let live = LiveText::new(regions).unwrap();
        // Everything: reading order, not box order in the input.
        let all = live.selected_text(rect(0, 0, 100, 100)).unwrap();
        assert_eq!(all, "ONE\nTWO\nTHREE");
        // Just the middle line.
        assert_eq!(live.selected_text(rect(0, 40, 100, 20)).unwrap(), "TWO");
        // A corner touching nothing is no selection at all.
        assert_eq!(live.selected_text(rect(90, 0, 5, 5)), None);
    }

    #[test]
    fn empty_recognition_makes_no_live_text() {
        assert!(LiveText::new(Vec::new()).is_none());
        assert!(
            LiveText::new(vec![region_from_normalized(
                "  ".into(),
                0.9,
                0.0,
                0.0,
                1.0,
                0.1,
                (10, 10)
            )])
            .is_none(),
            "whitespace-only lines are not text"
        );
    }

    #[test]
    fn low_confidence_reports_a_quality_notice() {
        let good = LiveText::new(vec![
            region_from_normalized("ONE".into(), 0.95, 0.0, 0.5, 0.4, 0.2, (10, 10)),
            region_from_normalized("TWO".into(), 0.85, 0.0, 0.0, 0.4, 0.2, (10, 10)),
        ])
        .unwrap();
        assert_eq!(good.mean_confidence(), 0.9);
        assert_eq!(good.quality_notice(), None);
        let poor = LiveText::new(vec![region_from_normalized(
            "?".into(),
            0.1,
            0.0,
            0.0,
            1.0,
            0.5,
            (10, 10),
        )])
        .unwrap();
        assert_eq!(
            poor.quality_notice(),
            Some("Recognition confidence is low — review the copied text")
        );
    }

    #[test]
    fn select_all_copies_everything_and_marks_the_union() {
        let live = LiveText::new(vec![
            region_from_normalized("ONE".into(), 0.9, 0.1, 0.8, 0.2, 0.1, (100, 100)),
            region_from_normalized("TWO".into(), 0.9, 0.5, 0.2, 0.2, 0.1, (100, 100)),
        ])
        .unwrap();
        assert_eq!(live.all_text().unwrap(), "ONE\nTWO");
        let bounds = live.full_bounds((100, 100));
        assert_eq!(bounds, rect(10, 10, 60, 70), "the union of both boxes");
        // Select All's bounds feed the same copy path as a drag.
        assert_eq!(
            live.selected_text(bounds).unwrap(),
            live.all_text().unwrap()
        );
    }
}
