//! GPUI-free image edit session (#447): the undo/redo orientation history
//! the viewer records edits into, the transparency backdrop choice, and the
//! save-honesty classifier that decides whether an explicit save may rewrite
//! the file in place or must direct the user to a copy.

use crate::image_view::ViewOrientation;

/// One recorded edit step. Every op is a whole-image orientation change;
/// composing them reuses [`ViewOrientation`]'s tested algebra.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageEditOp {
    RotateCw,
    RotateCcw,
    Rotate180,
    FlipHorizontal,
    FlipVertical,
}

impl ImageEditOp {
    /// The view after this op is applied to `view`.
    pub fn apply_to(self, view: ViewOrientation) -> ViewOrientation {
        match self {
            Self::RotateCw => view.rotated_cw(),
            Self::RotateCcw => view.rotated_ccw(),
            Self::Rotate180 => view.rotated_cw().rotated_cw(),
            Self::FlipHorizontal => view.flipped_horizontal(),
            Self::FlipVertical => view.flipped_vertical(),
        }
    }

    /// Human-readable name for notices and observability.
    pub fn label(self) -> &'static str {
        match self {
            Self::RotateCw => "Rotate 90° CW",
            Self::RotateCcw => "Rotate 90° CCW",
            Self::Rotate180 => "Rotate 180°",
            Self::FlipHorizontal => "Flip Horizontal",
            Self::FlipVertical => "Flip Vertical",
        }
    }
}

/// The undo/redo history of one image tab's edit session. The `base` is the
/// orientation the file's pixels already carry on disk (the view restored
/// from the previous session counts: it is display state, not an edit), and
/// `done` holds the ops recorded since.
///
/// Checkpoint semantics: [`Self::mark_saved`] is called only after the
/// pixels of [`Self::view`] were actually written to the file, so it resets
/// to an identity base — the former ops are now baked into the decoded
/// pixels and composing them again would double-apply. Undoing a baked save
/// is therefore not offered; the edit was written where it asked to go.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImageEdits {
    base: ViewOrientation,
    done: Vec<ImageEditOp>,
    undone: Vec<ImageEditOp>,
}

impl ImageEdits {
    /// A session over a file whose on-disk pixels carry `base`.
    pub fn new(base: ViewOrientation) -> Self {
        Self {
            base,
            done: Vec::new(),
            undone: Vec::new(),
        }
    }

    /// The orientation the canvas shows right now.
    pub fn view(&self) -> ViewOrientation {
        self.done
            .iter()
            .fold(self.base, |view, op| op.apply_to(view))
    }

    /// Record `op` and return the view it produces. Branches: a new edit
    /// drops the redo tail, like every text editor.
    pub fn apply(&mut self, op: ImageEditOp) -> ViewOrientation {
        self.done.push(op);
        self.undone.clear();
        self.view()
    }

    /// Take back the last op; `None` when history is empty.
    pub fn undo(&mut self) -> Option<ViewOrientation> {
        let op = self.done.pop()?;
        self.undone.push(op);
        Some(self.view())
    }

    /// Re-apply the most recently undone op; `None` when there is none.
    pub fn redo(&mut self) -> Option<ViewOrientation> {
        let op = self.undone.pop()?;
        self.done.push(op);
        Some(self.view())
    }

    pub fn can_undo(&self) -> bool {
        !self.done.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.undone.is_empty()
    }

    /// Whether unsaved edits exist: the view differs from the file's pixels.
    pub fn is_dirty(&self) -> bool {
        !self.done.is_empty()
    }

    /// The pixels of [`Self::view`] were written to the file: the baked ops
    /// become the on-disk baseline and the history starts over.
    pub fn mark_saved(&mut self) {
        self.base = ViewOrientation::default();
        self.done.clear();
        self.undone.clear();
    }

    /// Discard every unsaved edit; the view returns to the file's pixels.
    pub fn revert(&mut self) {
        self.done.clear();
        self.undone.clear();
    }
}

/// The transparency backdrop behind images with alpha (#447 story 13).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ImageBackdrop {
    /// The classic two-tone checkerboard.
    #[default]
    Checkerboard,
    /// A solid light matte: dark icons stay visible.
    Light,
    /// A solid dark matte: white icons stay visible.
    Dark,
}

impl ImageBackdrop {
    /// The next choice in the cycle the single toggle command walks.
    pub fn cycle(self) -> Self {
        match self {
            Self::Checkerboard => Self::Light,
            Self::Light => Self::Dark,
            Self::Dark => Self::Checkerboard,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Checkerboard => "Checkerboard",
            Self::Light => "Light",
            Self::Dark => "Dark",
        }
    }
}

/// What an explicit save (⌘S) may do to this source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SavePlan {
    /// The file may be rewritten in place: a static raster in a format this
    /// build can re-encode.
    InPlace,
    /// In-place rewrite is refused; the reason says why and the UI directs
    /// the user to Save Copy / Export.
    CopyOnly { reason: &'static str },
}

/// The formats an explicit in-place save may rewrite. Everything else —
/// decode-only sources (HEIC/HEIF/AVIF, Camera RAW, PSD), vector sources,
/// document containers — is refused honestly rather than silently
/// re-encoded into pixels its own format could never round-trip.
const IN_PLACE_FORMATS: [&str; 5] = ["PNG", "JPEG", "WebP", "BMP", "TIFF"];

/// The save decision for a source labeled `format_label` (the viewer's
/// detected format name) whose pixels are `animated`.
pub fn save_plan(format_label: &str, animated: bool) -> SavePlan {
    if animated {
        return SavePlan::CopyOnly {
            reason: "Animated images can't be overwritten without flattening the frames",
        };
    }
    if IN_PLACE_FORMATS.contains(&format_label) {
        SavePlan::InPlace
    } else {
        SavePlan::CopyOnly {
            reason: "This format can be decoded but not rewritten, so the file can't be saved in place",
        }
    }
}

/// Whether PNG bytes carry the APNG animation chunk (`acTL`). The GIF/WebP
/// animation probe does not cover PNG, so the overwrite gate checks this
/// separately: an animated PNG saved in place would silently flatten to its
/// first frame.
pub fn png_is_animated(bytes: &[u8]) -> bool {
    const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    if !bytes.starts_with(&PNG_SIGNATURE) {
        return false;
    }
    // Walk chunk headers: length (4, big endian), type (4). `acTL` may sit
    // anywhere before IDAT, so scan until the data chunks start.
    let mut pos = 8usize;
    while pos + 8 <= bytes.len() {
        let length =
            u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
                as usize;
        if &bytes[pos + 4..pos + 8] == b"acTL" {
            return true;
        }
        if &bytes[pos + 4..pos + 8] == b"IDAT" {
            return false;
        }
        pos = pos.saturating_add(12 + length); // header + data + CRC
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_tracks_dirty_state_and_branches_after_undo() {
        let mut edits = ImageEdits::default();
        assert!(!edits.is_dirty());
        assert!(edits.view().is_identity());

        edits.apply(ImageEditOp::RotateCw);
        assert!(edits.is_dirty());
        assert!(edits.view().swaps_axes());

        edits.undo();
        assert!(!edits.is_dirty());
        assert!(edits.view().is_identity());

        // Redo replays it; a fresh edit after undo drops the redo tail.
        edits.redo();
        assert!(edits.view().swaps_axes());
        edits.undo();
        edits.apply(ImageEditOp::RotateCcw);
        assert!(!edits.can_redo(), "a new edit branches the history");
        edits.redo();
        assert!(
            edits.view().swaps_axes(),
            "redo never resurrects a dropped op"
        );
    }

    #[test]
    fn composed_ops_match_their_pixel_outcome() {
        let sample =
            image::RgbaImage::from_fn(3, 2, |x, y| image::Rgba([(y * 3 + x) as u8, 0, 0, 255]));
        let mut edits = ImageEdits::default();
        edits.apply(ImageEditOp::FlipHorizontal);
        edits.apply(ImageEditOp::Rotate180);
        let view = edits.view();
        // Flip H then 180° composes to exactly one Flip V.
        assert_eq!(
            view.apply(sample.clone()),
            ViewOrientation::default().flipped_vertical().apply(sample)
        );
        assert_eq!(view.display_size((3, 2)), (3, 2));
    }

    #[test]
    fn every_op_moves_the_identity_view_distinctly() {
        let identity = ViewOrientation::default();
        let ops = [
            ImageEditOp::RotateCw,
            ImageEditOp::RotateCcw,
            ImageEditOp::Rotate180,
            ImageEditOp::FlipHorizontal,
            ImageEditOp::FlipVertical,
        ];
        let mut views = Vec::new();
        for op in ops {
            let view = op.apply_to(identity);
            assert!(!view.is_identity(), "{op:?} must move the identity");
            assert!(!views.contains(&view), "{op:?} duplicates an earlier view");
            views.push(view);
        }
        assert!(ops.iter().all(|op| !op.label().is_empty()));
    }

    #[test]
    fn revert_discards_every_unsaved_edit() {
        let base = ViewOrientation::default().rotated_cw();
        let mut edits = ImageEdits::new(base);
        edits.apply(ImageEditOp::FlipVertical);
        edits.apply(ImageEditOp::RotateCcw);
        edits.undo();
        edits.revert();
        assert!(!edits.is_dirty());
        assert_eq!(edits.view(), base, "revert lands on the file's own view");
        assert!(!edits.can_undo());
        assert!(!edits.can_redo());
    }

    #[test]
    fn mark_saved_bakes_the_view_into_a_fresh_baseline() {
        let mut edits = ImageEdits::new(ViewOrientation::default().rotated_cw());
        edits.apply(ImageEditOp::FlipHorizontal);
        let shown = edits.view();
        edits.mark_saved();
        assert!(!edits.is_dirty());
        assert!(edits.view().is_identity());
        assert_eq!(
            shown,
            ViewOrientation::default().rotated_cw().flipped_horizontal(),
            "the saved view stays reproducible for the write that just happened"
        );
        // Post-save edits compose over the identity baseline: one more turn
        // dirties again relative to the file's new pixels.
        edits.apply(ImageEditOp::RotateCw);
        assert!(edits.is_dirty());
    }

    #[test]
    fn backdrop_cycles_through_all_three_choices() {
        let cycle = ImageBackdrop::Checkerboard.cycle().cycle().cycle();
        assert_eq!(cycle, ImageBackdrop::Checkerboard);
        assert_eq!(ImageBackdrop::Light.cycle(), ImageBackdrop::Dark);
        assert_eq!(ImageBackdrop::Dark.label(), "Dark");
    }

    #[test]
    fn static_writable_rasters_save_in_place() {
        for format in ["PNG", "JPEG", "WebP", "BMP", "TIFF"] {
            assert_eq!(save_plan(format, false), SavePlan::InPlace, "{format}");
        }
    }

    #[test]
    fn animated_and_decode_only_sources_refuse_in_place() {
        assert!(matches!(
            save_plan("PNG", true),
            SavePlan::CopyOnly { reason } if reason.contains("flattening")
        ));
        assert!(matches!(save_plan("GIF", true), SavePlan::CopyOnly { .. }));
        for format in ["HEIC", "HEIF", "AVIF", "RAW", "PSD", "SVG", "DNG", "ICNS"] {
            assert!(
                matches!(save_plan(format, false), SavePlan::CopyOnly { .. }),
                "{format} must not rewrite in place"
            );
        }
    }

    #[test]
    fn apng_chunks_are_detected_and_static_pngs_pass() {
        let signature: &[u8] = &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        let chunk = |kind: &[u8; 4], data: &[u8]| -> Vec<u8> {
            let mut bytes = (data.len() as u32).to_be_bytes().to_vec();
            bytes.extend_from_slice(kind);
            bytes.extend_from_slice(data);
            bytes.extend_from_slice(&[0, 0, 0, 0]); // CRC placeholder
            bytes
        };
        let ihdr = chunk(b"IHDR", &[0; 13]);
        let actl = chunk(b"acTL", &[0; 8]);
        let idat = chunk(b"IDAT", &[1, 2, 3]);

        let mut animated = signature.to_vec();
        animated.extend_from_slice(&ihdr);
        animated.extend_from_slice(&actl);
        animated.extend_from_slice(&idat);
        assert!(png_is_animated(&animated));

        let mut still = signature.to_vec();
        still.extend_from_slice(&ihdr);
        still.extend_from_slice(&idat);
        assert!(!png_is_animated(&still));

        assert!(!png_is_animated(&[]));
        assert!(!png_is_animated(b"GIF89a whatever"));
    }
}
