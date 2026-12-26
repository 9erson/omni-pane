//! GPUI-free image edit session (#447): the undo/redo orientation history
//! the viewer records edits into, the transparency backdrop choice, and the
//! save-honesty classifier that decides whether an explicit save may rewrite
//! the file in place or must direct the user to a copy.

use crate::image_selection::ImageSelection;
use crate::image_view::ViewOrientation;
use crate::media_transforms::CropRect;

/// One recorded edit step. Orientation ops are whole-image view changes
/// composing through [`ViewOrientation`]'s tested algebra; crop and resize
/// (#448) cut or resample the pixels themselves; clearing a selection
/// (#449) turns its pixels transparent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImageEditOp {
    RotateCw,
    RotateCcw,
    Rotate180,
    FlipHorizontal,
    FlipVertical,
    /// Cut the pixels inside `rect` (in the image the op lands on).
    Crop {
        rect: CropRect,
    },
    /// Adjust the image's size. With `resample`, the pixels are resampled to
    /// `width` x `height`; without it, the pixels stay and only the
    /// resolution moves to `dpi` (#448).
    Resize {
        width: u32,
        height: u32,
        resample: bool,
        dpi: u32,
    },
    /// Clear the selection's pixels to full transparency (#449): the
    /// Delete- and Cut-Selection outcome. The selection geometry rides in
    /// the op (a snapshot of the transient selection at delete time) so
    /// undo/redo replays exactly; the selection itself is never an op.
    ClearSelection(ImageSelection),
    /// Bake one Adjust Color commit (#450): the committed panel parameters
    /// applied as a destructive pixel pass, so undo replays exactly and a
    /// save bakes the adjusted pixels like every other session op.
    AdjustColor(crate::image_adjust::ColorAdjustments),
    /// Assign a ColorSync profile to the image (#451): a tag, not a pixel
    /// change. The assigned profile is what a save embeds and what the
    /// Inspector reports. Profile identity is its parsed description name.
    AssignProfile {
        name: String,
        data: Vec<u8>,
    },
    /// Convert the image into a ColorSync profile (#451): the pixels are
    /// color-matched from the `from_*` space they carried (sRGB when
    /// `from_data` is empty) into the target space, and the target becomes
    /// the assigned tag a save embeds.
    ConvertProfile {
        name: String,
        data: Vec<u8>,
        from_name: String,
        from_data: Vec<u8>,
    },
    /// Bake one local Vision Remove Background (#452): the segmentation
    /// mask's coverage multiplies every pixel's alpha, so the background
    /// leaves through transparency. The mask rides in the op — like a
    /// [`ImageEditOp::ClearSelection`] snapshot — so undo/redo replays
    /// exactly without ever re-running Vision.
    RemoveBackground {
        mask: crate::image_vision::AlphaMask,
    },
    /// Place one markup object (#454) over the current canvas: a shape,
    /// polygon, star, bubble, text callout, loupe or placed signature.
    /// Geometry rides normalized image space; the composite pass draws it
    /// at whatever resolution the replay targets.
    AddMarkup(crate::image_markup::MarkupItem),
    /// Delete the markup item at `index` (the list order the session's
    /// fold produces, which is also the z-order the composite draws).
    RemoveMarkup(usize),
    /// Move/resize/restyle/text-edit: the pane snapshots the item before a
    /// drag and commits the replaced result, so undo replays exactly
    /// without carrying gesture intermediates.
    ReplaceMarkup {
        index: usize,
        item: crate::image_markup::MarkupItem,
    },
}

impl ImageEditOp {
    /// The view after this op is applied to `view`. Crops and resizes never
    /// turn the view.
    pub fn apply_to(self, view: ViewOrientation) -> ViewOrientation {
        match self {
            Self::RotateCw => view.rotated_cw(),
            Self::RotateCcw => view.rotated_ccw(),
            Self::Rotate180 => view.rotated_cw().rotated_cw(),
            Self::FlipHorizontal => view.flipped_horizontal(),
            Self::FlipVertical => view.flipped_vertical(),
            Self::Crop { .. }
            | Self::Resize { .. }
            | Self::ClearSelection(_)
            | Self::AdjustColor(_)
            | Self::AssignProfile { .. }
            | Self::ConvertProfile { .. }
            | Self::RemoveBackground { .. }
            | Self::AddMarkup(_)
            | Self::RemoveMarkup(_)
            | Self::ReplaceMarkup { .. } => view,
        }
    }

    /// The pixel dimensions after this op lands on a `size` image.
    pub fn apply_size(self, size: (u32, u32)) -> (u32, u32) {
        match self {
            Self::Crop { rect } => {
                let rect = clamp_crop(rect, size);
                (rect.width.max(1), rect.height.max(1))
            }
            Self::Resize {
                width,
                height,
                resample,
                ..
            } => {
                if resample {
                    (width.max(1), height.max(1))
                } else {
                    size
                }
            }
            Self::ClearSelection(_) | Self::AdjustColor(_) => size,
            Self::AssignProfile { .. } | Self::ConvertProfile { .. } => size,
            Self::RemoveBackground { .. } => size,
            Self::AddMarkup(_) | Self::RemoveMarkup(_) | Self::ReplaceMarkup { .. } => size,
            _ => self.apply_to(ViewOrientation::default()).display_size(size),
        }
    }

    /// Whether recording this op would change nothing: a full-image crop,
    /// a resample to the pixels it already has, a resolution change to the
    /// one already carried, or a profile (re)assignment to the one already
    /// carried.
    pub fn is_noop(&self, size: (u32, u32), dpi: u32) -> bool {
        match self {
            Self::Crop { rect } => {
                clamp_crop(*rect, size)
                    == clamp_crop(
                        CropRect {
                            x: 0,
                            y: 0,
                            width: size.0,
                            height: size.1,
                        },
                        size,
                    )
            }
            Self::Resize {
                width,
                height,
                resample,
                dpi: new_dpi,
            } => {
                if *resample {
                    ((*width).max(1), (*height).max(1)) == size
                } else {
                    (*new_dpi).max(1) == dpi.max(1)
                }
            }
            // A selection snapshot never covers less than one pixel, so
            // clearing always changes something (the emptiness guard runs
            // at delete time, where the pixels are available). A neutral
            // adjustment changes nothing by definition. Profile ops are
            // never model-level no-ops either: re-assigning the carried
            // profile is filtered by the session before recording, which
            // alone knows the effective tag.
            Self::ClearSelection(_) => false,
            Self::AdjustColor(adjustments) => adjustments.is_neutral(),
            Self::AssignProfile { .. } | Self::ConvertProfile { .. } => false,
            // A fully-foreground mask would leave every pixel untouched.
            Self::RemoveBackground { mask } => mask.is_full(),
            // Markup mutations change the item list (the pane checks item
            // equality and list bounds before recording, which alone knows
            // both), so the model level never calls them no-ops.
            Self::AddMarkup(_) | Self::RemoveMarkup(_) | Self::ReplaceMarkup { .. } => false,
            _ => false,
        }
    }

    /// The profile name this op leaves the image tagged with, when it is a
    /// profile op: the Assign/Convert target.
    pub fn carried_profile_name(&self) -> Option<&str> {
        match self {
            Self::AssignProfile { name, .. } | Self::ConvertProfile { name, .. } => {
                Some(name.as_str())
            }
            _ => None,
        }
    }

    /// Human-readable name for notices and observability.
    pub fn label(&self) -> &'static str {
        match self {
            Self::RotateCw => "Rotate 90° CW",
            Self::RotateCcw => "Rotate 90° CCW",
            Self::Rotate180 => "Rotate 180°",
            Self::FlipHorizontal => "Flip Horizontal",
            Self::FlipVertical => "Flip Vertical",
            Self::Crop { .. } => "Crop",
            Self::AdjustColor(_) => "Adjust Color",
            Self::ClearSelection(_) => "Delete Selection",
            Self::Resize { resample, .. } if *resample => "Adjust Size",
            Self::Resize { .. } => "Set Resolution",
            Self::AssignProfile { .. } => "Assign ColorSync Profile",
            Self::ConvertProfile { .. } => "Convert to Profile",
            Self::RemoveBackground { .. } => "Remove Background",
            Self::AddMarkup(_) => "Add Markup",
            Self::RemoveMarkup(_) => "Delete Markup",
            Self::ReplaceMarkup { .. } => "Edit Markup",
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

    /// The on-disk baseline orientation the recorded ops compose over.
    pub fn base_view(&self) -> ViewOrientation {
        self.base
    }

    /// The orientation the canvas shows right now.
    pub fn view(&self) -> ViewOrientation {
        self.done
            .iter()
            .fold(self.base, |view, op| op.clone().apply_to(view))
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

    /// The pixel dimensions the canvas shows for a `base`-sized file: every
    /// recorded op's geometry folded over the source size.
    pub fn display_size(&self, base: (u32, u32)) -> (u32, u32) {
        self.done
            .iter()
            .fold(self.base.display_size(base), |size, op| {
                op.clone().apply_size(size)
            })
    }

    /// Fold the baseline turn and every recorded op over the file's decoded
    /// pixels. `scale` maps full-resolution geometry onto a downscaled
    /// display raster (< 1.0), so crops and resizes land in the right place;
    /// pass 1.0 for the file's own pixels.
    pub fn apply_to_pixels(&self, base: image::RgbaImage, scale: f64) -> image::RgbaImage {
        let mut pixels = self.base.apply(base);
        // Markup rides the same fold: each view/crop op remaps the placed
        // items' normalized coordinates alongside the pixels, each markup
        // op mutates the list, and one composite pass draws everything at
        // the end — no extra full-size buffer per op.
        let mut items: Vec<crate::image_markup::MarkupItem> = Vec::new();
        for op in &self.done {
            pixels = match op {
                ImageEditOp::RotateCw
                | ImageEditOp::RotateCcw
                | ImageEditOp::Rotate180
                | ImageEditOp::FlipHorizontal
                | ImageEditOp::FlipVertical => op
                    .clone()
                    .apply_to(ViewOrientation::default())
                    .apply(pixels),
                ImageEditOp::Crop { rect } => {
                    let scaled = CropRect {
                        x: (f64::from(rect.x) * scale).round() as u32,
                        y: (f64::from(rect.y) * scale).round() as u32,
                        width: ((f64::from(rect.width) * scale).round() as u32).max(1),
                        height: ((f64::from(rect.height) * scale).round() as u32).max(1),
                    };
                    let scaled = clamp_crop(scaled, pixels.dimensions());
                    let (w, h) = pixels.dimensions();
                    let normalized = (
                        f64::from(scaled.x) / f64::from(w.max(1)),
                        f64::from(scaled.y) / f64::from(h.max(1)),
                        f64::from(scaled.width) / f64::from(w.max(1)),
                        f64::from(scaled.height) / f64::from(h.max(1)),
                    );
                    items = crate::image_markup::crop_items(&items, normalized);
                    image::imageops::crop_imm(
                        &pixels,
                        scaled.x,
                        scaled.y,
                        scaled.width,
                        scaled.height,
                    )
                    .to_image()
                }
                ImageEditOp::Resize {
                    width,
                    height,
                    resample,
                    ..
                } => {
                    if *resample {
                        let (w, h) = (
                            ((f64::from(*width) * scale).round() as u32).max(1),
                            ((f64::from(*height) * scale).round() as u32).max(1),
                        );
                        // Normalized markup coordinates rescale with the
                        // whole canvas; nothing to remap.
                        crate::media_transforms::resize_rgba(pixels, w, h)
                    } else {
                        pixels
                    }
                }
                ImageEditOp::ClearSelection(selection) => {
                    selection.scaled(scale).clear_pixels(&pixels)
                }
                ImageEditOp::AdjustColor(adjustments) => adjustments.apply(pixels),
                // Assign is a tag, not a pixel change. Convert's pixel
                // transform replays through the macOS ColorSync seam from
                // the `from` space the pixels carried into the target;
                // when the host cannot apply it the pixels pass through
                // honestly (the committing pane refuses the op first, so
                // this arm only replays a transform that once succeeded).
                ImageEditOp::AssignProfile { .. } => pixels,
                // The segmentation mask rides in the op and stretches to
                // whichever raster replays it.
                ImageEditOp::RemoveBackground { mask } => mask.apply_to(&pixels),
                ImageEditOp::ConvertProfile {
                    data, from_data, ..
                } => {
                    // An empty `from_data` means the pixels were in the
                    // sRGB working space (no tag to pass through).
                    let source = (!from_data.is_empty()).then_some(from_data.as_slice());
                    crate::image_colorsync::convert_pixels(&pixels, source, data).unwrap_or(pixels)
                }
                ImageEditOp::AddMarkup(item) => {
                    if items.len() < crate::image_markup::MAX_MARKUP_ITEMS {
                        items.push(item.clone());
                    }
                    pixels
                }
                ImageEditOp::RemoveMarkup(index) => {
                    if *index < items.len() {
                        items.remove(*index);
                    }
                    pixels
                }
                ImageEditOp::ReplaceMarkup { index, item } => {
                    if *index < items.len() {
                        items[*index] = item.clone();
                    }
                    pixels
                }
            };
            // The view ops remap placed items' coordinates exactly like
            // they turn the pixels.
            match op {
                ImageEditOp::RotateCw => {
                    items = items.iter().map(|i| i.turned(1)).collect();
                }
                ImageEditOp::RotateCcw => {
                    items = items.iter().map(|i| i.turned(3)).collect();
                }
                ImageEditOp::Rotate180 => {
                    items = items.iter().map(|i| i.turned(2)).collect();
                }
                ImageEditOp::FlipHorizontal => {
                    items = items.iter().map(|i| i.flipped(true)).collect();
                }
                ImageEditOp::FlipVertical => {
                    items = items.iter().map(|i| i.flipped(false)).collect();
                }
                _ => {}
            }
        }
        crate::image_markup::composite(&mut pixels, &items);
        pixels
    }

    /// The ColorSync profile the session tags the image with (#451), if
    /// any: the most recent Assign/Convert op's target. A baked save
    /// (mark_saved) clears it — the written file now carries the tag.
    pub fn session_profile(&self) -> Option<(&str, &[u8])> {
        self.done.iter().rev().find_map(|op| match op {
            ImageEditOp::AssignProfile { name, data }
            | ImageEditOp::ConvertProfile { name, data, .. } => {
                Some((name.as_str(), data.as_slice()))
            }
            _ => None,
        })
    }

    /// Whether the session recorded a Remove Background cutout (#452), so
    /// the canvas has transparency and a save needs a format that keeps it.
    pub fn removes_background(&self) -> bool {
        self.done
            .iter()
            .any(|op| matches!(op, ImageEditOp::RemoveBackground { .. }))
    }

    /// The markup items the canvas shows right now (#454): the session's
    /// markup ops folded over a `base`-sized file — placement, replacement
    /// and removal in order, with every turn, flip and crop remapping the
    /// placed coordinates the same way the pixels move. This is the list
    /// the viewer overlays live and hit-tests against; the composite pass
    /// draws the same list at save time.
    pub fn markup_items(&self, base: (u32, u32)) -> Vec<crate::image_markup::MarkupItem> {
        let mut items: Vec<crate::image_markup::MarkupItem> = Vec::new();
        let mut size = self.base.display_size(base);
        for op in &self.done {
            match op {
                ImageEditOp::RotateCw => {
                    items = items.iter().map(|i| i.turned(1)).collect();
                }
                ImageEditOp::RotateCcw => {
                    items = items.iter().map(|i| i.turned(3)).collect();
                }
                ImageEditOp::Rotate180 => {
                    items = items.iter().map(|i| i.turned(2)).collect();
                }
                ImageEditOp::FlipHorizontal => {
                    items = items.iter().map(|i| i.flipped(true)).collect();
                }
                ImageEditOp::FlipVertical => {
                    items = items.iter().map(|i| i.flipped(false)).collect();
                }
                ImageEditOp::Crop { rect } => {
                    let clamped = clamp_crop(*rect, size);
                    let (w, h) = (size.0.max(1), size.1.max(1));
                    let normalized = (
                        f64::from(clamped.x) / f64::from(w),
                        f64::from(clamped.y) / f64::from(h),
                        f64::from(clamped.width) / f64::from(w),
                        f64::from(clamped.height) / f64::from(h),
                    );
                    items = crate::image_markup::crop_items(&items, normalized);
                }
                // Resampling scales the whole canvas — normalized markup
                // coordinates ride along unchanged.
                ImageEditOp::Resize { resample: true, .. } => {}
                ImageEditOp::AddMarkup(item) => {
                    if items.len() < crate::image_markup::MAX_MARKUP_ITEMS {
                        items.push(item.clone());
                    }
                }
                ImageEditOp::RemoveMarkup(index) => {
                    if *index < items.len() {
                        items.remove(*index);
                    }
                }
                ImageEditOp::ReplaceMarkup { index, item } => {
                    if *index < items.len() {
                        items[*index] = item.clone();
                    }
                }
                _ => {}
            }
            size = op.clone().apply_size(size);
        }
        items
    }

    /// Whether the session carries placed markup (#454).
    pub fn has_markup(&self) -> bool {
        self.done
            .iter()
            .any(|op| matches!(op, ImageEditOp::AddMarkup(_)))
    }

    /// The resolution override the session records, if any: the dpi of the
    /// most recent non-resampling size change.
    pub fn dpi_override(&self) -> Option<u32> {
        self.done.iter().rev().find_map(|op| match op {
            ImageEditOp::Resize {
                dpi,
                resample: false,
                ..
            } => Some((*dpi).max(1)),
            _ => None,
        })
    }

    /// Whether the canvas shows the file's own pixels exactly: no baseline
    /// turn and no recorded ops.
    pub fn is_untouched(&self) -> bool {
        self.base.is_identity() && self.done.is_empty()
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

    pub fn label(&self) -> &'static str {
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

/// Whether PNG bytes carry the APNG animation chunk (`acTL`), even one that
/// declares a single frame: rewriting such a file would drop the chunk.
pub fn png_is_animated(bytes: &[u8]) -> bool {
    crate::viewer::apng_control(bytes).is_some()
}

/// Header-only APNG check on a file: reads the 8-byte PNG signature and
/// walks chunk headers (seeking past chunk payloads and CRCs) until `acTL`,
/// `IDAT`, `IEND`, EOF, or a chunk bound. Never loads pixel payloads.
pub fn png_file_is_animated(path: &std::path::Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    const MAX_CHUNKS: usize = 10_000;
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut signature = [0u8; 8];
    if file.read_exact(&mut signature).is_err() || &signature != PNG_SIGNATURE {
        return false;
    }
    let mut header = [0u8; 8];
    for _ in 0..MAX_CHUNKS {
        if file.read_exact(&mut header).is_err() {
            return false;
        }
        let length = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
        let kind = &header[4..8];
        if kind == b"acTL" {
            return true;
        }
        if kind == b"IDAT" || kind == b"IEND" {
            return false;
        }
        if file.seek(SeekFrom::Current(i64::from(length) + 4)).is_err() {
            return false;
        }
    }
    false
}

/// Which part of the crop rectangle a mouse press grabbed (#448): the four
/// corners, the four edge midpoints, or the interior (a move of the whole
/// rectangle). A press outside the rectangle draws a fresh one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CropHandle {
    TopLeft,
    Top,
    TopRight,
    Right,
    BottomRight,
    Bottom,
    BottomLeft,
    Left,
    Move,
}

/// The crop rectangle's aspect constraint: freeform, or locked to a
/// width/height ratio (the original image's, per #448).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CropAspect {
    Free,
    /// Locked to this width-over-height ratio.
    Ratio(f64),
}

impl CropAspect {
    /// The ratio constraint as a plain number, if any.
    pub fn ratio(self) -> Option<f64> {
        match self {
            Self::Free => None,
            Self::Ratio(ratio) if ratio > 0.0 => Some(ratio),
            Self::Ratio(_) => None,
        }
    }

    /// The label the crop toolbar's aspect button shows.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Free => "Free",
            Self::Ratio(_) => "Original",
        }
    }

    /// Cycling the single aspect button: free ↔ original ratio.
    pub fn cycle(self) -> Self {
        match self {
            Self::Free => Self::Ratio(1.0),
            Self::Ratio(_) => Self::Free,
        }
    }
}

/// `rect` clamped inside a `bounds` image, never larger than it.
pub fn clamp_crop(mut rect: CropRect, bounds: (u32, u32)) -> CropRect {
    rect.x = rect.x.min(bounds.0);
    rect.y = rect.y.min(bounds.1);
    rect.width = rect.width.min(bounds.0.saturating_sub(rect.x));
    rect.height = rect.height.min(bounds.1.saturating_sub(rect.y));
    rect
}

/// The handle at window point `at`, within `tolerance` image pixels.
/// Corners win over edges, edges over the interior.
pub fn hit_test_crop_handle(rect: CropRect, at: (f64, f64), tolerance: f64) -> Option<CropHandle> {
    let tol = tolerance.max(0.0);
    let near = |a: f64, b: f64| (a - b).abs() <= tol;
    let right = f64::from(rect.x + rect.width);
    let bottom = f64::from(rect.y + rect.height);
    let corners = [
        (f64::from(rect.x), f64::from(rect.y), CropHandle::TopLeft),
        (right, f64::from(rect.y), CropHandle::TopRight),
        (right, bottom, CropHandle::BottomRight),
        (f64::from(rect.x), bottom, CropHandle::BottomLeft),
    ];
    if corners
        .iter()
        .any(|(cx, cy, _)| near(at.0, *cx) && near(at.1, *cy))
    {
        return corners
            .into_iter()
            .find(|(cx, cy, _)| near(at.0, *cx) && near(at.1, *cy))
            .map(|(_, _, handle)| handle);
    }
    let within = |low: f64, high: f64, v: f64| v >= low - tol && v <= high + tol;
    if near(at.0, f64::from(rect.x)) && within(f64::from(rect.y), bottom, at.1) {
        return Some(CropHandle::Left);
    }
    if near(at.0, right) && within(f64::from(rect.y), bottom, at.1) {
        return Some(CropHandle::Right);
    }
    if near(at.1, f64::from(rect.y)) && within(f64::from(rect.x), right, at.0) {
        return Some(CropHandle::Top);
    }
    if near(at.1, bottom) && within(f64::from(rect.x), right, at.0) {
        return Some(CropHandle::Bottom);
    }
    (at.0 >= f64::from(rect.x) && at.0 <= right && at.1 >= f64::from(rect.y) && at.1 <= bottom)
        .then_some(CropHandle::Move)
}

/// The point `to` clamped into a `bounds` image.
fn clamped_point(to: (f64, f64), bounds: (u32, u32)) -> (f64, f64) {
    (
        to.0.clamp(0.0, f64::from(bounds.0)),
        to.1.clamp(0.0, f64::from(bounds.1)),
    )
}

/// The rectangle between a fixed `anchor` and `to`, aspect-locked to
/// `ratio` (width over height) when given, clamped to `bounds`.
fn anchored_rect(
    anchor: (f64, f64),
    to: (f64, f64),
    ratio: Option<f64>,
    bounds: (u32, u32),
) -> Option<CropRect> {
    let (x, y) = clamped_point(to, bounds);
    let (dx, dy) = (x - anchor.0, y - anchor.1);
    let (sx, sy) = (
        if dx < 0.0 { -1.0 } else { 1.0 },
        if dy < 0.0 { -1.0 } else { 1.0 },
    );
    let avail_w = (if sx > 0.0 {
        f64::from(bounds.0) - anchor.0
    } else {
        anchor.0
    })
    .max(1.0);
    let avail_h = (if sy > 0.0 {
        f64::from(bounds.1) - anchor.1
    } else {
        anchor.1
    })
    .max(1.0);
    let (mut w, mut h) = (dx.abs(), dy.abs());
    if let Some(ratio) = ratio {
        // Snap inside the pointer's box: the shorter pull wins, then the
        // available box clamps whichever axis overshoots, keeping the ratio.
        w = w.min(h * ratio);
        h = w / ratio;
        if w > avail_w {
            w = avail_w;
            h = w / ratio;
        }
        if h > avail_h {
            h = avail_h;
            w = h * ratio;
        }
    }
    let (w, h) = (w.min(avail_w), h.min(avail_h));
    let rect = CropRect {
        x: anchor.0.min(anchor.0 + sx * w).round() as u32,
        y: anchor.1.min(anchor.1 + sy * h).round() as u32,
        width: w.round() as u32,
        height: h.round() as u32,
    };
    (rect.width > 0 && rect.height > 0).then_some(clamp_crop(rect, bounds))
}

/// A fresh rectangle drawn between two drag corners over the canvas,
/// aspect-locked when `aspect` says so. `None` when it covers no pixel.
pub fn drag_new_crop(
    anchor: (f64, f64),
    corner: (f64, f64),
    aspect: CropAspect,
    bounds: (u32, u32),
) -> Option<CropRect> {
    anchored_rect(anchor, corner, aspect.ratio(), bounds)
}

/// Drag `handle` of `rect` so the moving corner/edge lands on `to`, keeping
/// the opposite side anchored and honoring `aspect` (width over height).
/// Edge drags with a locked ratio re-center the perpendicular axis.
pub fn drag_crop_handle(
    rect: CropRect,
    handle: CropHandle,
    to: (f64, f64),
    aspect: CropAspect,
    bounds: (u32, u32),
) -> Option<CropRect> {
    let right = f64::from(rect.x + rect.width);
    let bottom = f64::from(rect.y + rect.height);
    match handle {
        CropHandle::Move => None, // moves go through `translate_crop`
        CropHandle::TopLeft => anchored_rect((right, bottom), to, aspect.ratio(), bounds),
        CropHandle::TopRight => {
            anchored_rect((f64::from(rect.x), bottom), to, aspect.ratio(), bounds)
        }
        CropHandle::BottomRight => anchored_rect(
            (f64::from(rect.x), f64::from(rect.y)),
            to,
            aspect.ratio(),
            bounds,
        ),
        CropHandle::BottomLeft => {
            anchored_rect((right, f64::from(rect.y)), to, aspect.ratio(), bounds)
        }
        CropHandle::Left | CropHandle::Right => {
            let edge_x = if handle == CropHandle::Left {
                right
            } else {
                f64::from(rect.x)
            };
            let (x, _) = clamped_point(to, bounds);
            let width = (edge_x - x).abs().round().max(1.0).min(f64::from(bounds.0));
            let x = width.min(edge_x);
            let height = f64::from(rect.height);
            match aspect.ratio() {
                None => Some(clamp_crop(
                    CropRect {
                        x: x.round() as u32,
                        y: rect.y,
                        width: width.round() as u32,
                        height: rect.height,
                    },
                    bounds,
                )),
                Some(ratio) => {
                    // The dragged edge sets the width; the height follows the
                    // ratio around the rectangle's vertical center.
                    let new_h = (width / ratio).round().max(1.0).min(f64::from(bounds.1));
                    let center = f64::from(rect.y) + height / 2.0;
                    let y = (center - new_h / 2.0)
                        .clamp(0.0, f64::from(bounds.1) - new_h)
                        .round() as u32;
                    Some(clamp_crop(
                        CropRect {
                            x: x.round() as u32,
                            y,
                            width: width.round() as u32,
                            height: new_h as u32,
                        },
                        bounds,
                    ))
                }
            }
        }
        CropHandle::Top | CropHandle::Bottom => {
            let edge_y = if handle == CropHandle::Top {
                bottom
            } else {
                f64::from(rect.y)
            };
            let (_, y) = clamped_point(to, bounds);
            let height = (edge_y - y).abs().round().max(1.0).min(f64::from(bounds.1));
            let y = height.min(edge_y);
            let width = f64::from(rect.width);
            match aspect.ratio() {
                None => Some(clamp_crop(
                    CropRect {
                        x: rect.x,
                        y: y.round() as u32,
                        width: rect.width,
                        height: height.round() as u32,
                    },
                    bounds,
                )),
                Some(ratio) => {
                    let new_w = (height * ratio).round().max(1.0).min(f64::from(bounds.0));
                    let center = f64::from(rect.x) + width / 2.0;
                    let x = (center - new_w / 2.0)
                        .clamp(0.0, f64::from(bounds.0) - new_w)
                        .round() as u32;
                    Some(clamp_crop(
                        CropRect {
                            x,
                            y: y.round() as u32,
                            width: new_w as u32,
                            height: height.round() as u32,
                        },
                        bounds,
                    ))
                }
            }
        }
    }
}

/// Translate `rect` by the drag from `from` to `to`, clamped to `bounds`.
pub fn translate_crop(
    rect: CropRect,
    from: (f64, f64),
    to: (f64, f64),
    bounds: (u32, u32),
) -> CropRect {
    let max_x = bounds.0.saturating_sub(rect.width);
    let max_y = bounds.1.saturating_sub(rect.height);
    let x = (f64::from(rect.x) + (to.0 - from.0).round()).clamp(0.0, f64::from(max_x)) as u32;
    let y = (f64::from(rect.y) + (to.1 - from.1).round()).clamp(0.0, f64::from(max_y)) as u32;
    CropRect { x, y, ..rect }
}

/// Resolution assumed when a source carries none.
pub const DEFAULT_IMAGE_DPI: u32 = 72;

/// The unit a dimension field is expressed in (#448).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageSizeUnit {
    Pixels,
    Percent,
    Inches,
    Centimeters,
    Millimeters,
    Points,
}

impl ImageSizeUnit {
    /// The compact label the unit button shows.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Pixels => "px",
            Self::Percent => "%",
            Self::Inches => "in",
            Self::Centimeters => "cm",
            Self::Millimeters => "mm",
            Self::Points => "pt",
        }
    }

    /// The next unit the single cycle button walks to.
    pub fn cycle(self) -> Self {
        match self {
            Self::Pixels => Self::Percent,
            Self::Percent => Self::Inches,
            Self::Inches => Self::Centimeters,
            Self::Centimeters => Self::Millimeters,
            Self::Millimeters => Self::Points,
            Self::Points => Self::Pixels,
        }
    }
}

/// `value` in `unit` along an axis whose full extent is `base` pixels,
/// converted through `dpi`.
pub fn unit_to_pixels(value: f64, unit: ImageSizeUnit, dpi: u32, base: u32) -> f64 {
    let dpi = f64::from(dpi.max(1));
    match unit {
        ImageSizeUnit::Pixels => value,
        ImageSizeUnit::Percent => value * f64::from(base) / 100.0,
        ImageSizeUnit::Inches => value * dpi,
        ImageSizeUnit::Centimeters => value * dpi / 2.54,
        ImageSizeUnit::Millimeters => value * dpi / 25.4,
        ImageSizeUnit::Points => value * dpi / 72.0,
    }
}

/// The inverse of [`unit_to_pixels`]: `pixels` shown in `unit`.
pub fn pixels_to_unit(pixels: u32, unit: ImageSizeUnit, dpi: u32, base: u32) -> f64 {
    let dpi = f64::from(dpi.max(1));
    match unit {
        ImageSizeUnit::Pixels => f64::from(pixels),
        ImageSizeUnit::Percent => f64::from(pixels) * 100.0 / f64::from(base.max(1)),
        ImageSizeUnit::Inches => f64::from(pixels) / dpi,
        ImageSizeUnit::Centimeters => f64::from(pixels) / dpi * 2.54,
        ImageSizeUnit::Millimeters => f64::from(pixels) / dpi * 25.4,
        ImageSizeUnit::Points => f64::from(pixels) / dpi * 72.0,
    }
}

/// What committing the Adjust Size sheet would produce (#448).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SizeOutcome {
    /// Target pixel dimensions: the current ones when resampling is off.
    pub width: u32,
    pub height: u32,
    /// The resolution the output carries.
    pub dpi: u32,
    pub resample: bool,
}

/// The Adjust Size sheet's pure state (#448): two dimension fields in a
/// chosen unit, the resolution, proportional lock and the Resample toggle.
/// With resampling on, the fields are pixel targets; with it off, they are
/// physical sizes and committing changes only the resolution.
#[derive(Clone, Debug, PartialEq)]
pub struct AdjustSize {
    width: f64,
    height: f64,
    unit: ImageSizeUnit,
    dpi: u32,
    locked: bool,
    resample: bool,
    base: (u32, u32),
    base_dpi: u32,
}

impl AdjustSize {
    /// A sheet over an image of `base` pixels at `base_dpi`, prefilled with
    /// the current dimensions in pixels.
    pub fn new(base: (u32, u32), base_dpi: u32) -> Self {
        Self {
            width: f64::from(base.0),
            height: f64::from(base.1),
            unit: ImageSizeUnit::Pixels,
            dpi: base_dpi.max(1),
            locked: true,
            resample: true,
            base,
            base_dpi: base_dpi.max(1),
        }
    }

    pub fn unit(&self) -> ImageSizeUnit {
        self.unit
    }

    pub fn dpi(&self) -> u32 {
        self.dpi
    }

    pub fn locked(&self) -> bool {
        self.locked
    }

    pub fn resample(&self) -> bool {
        self.resample
    }

    /// The fields as typed: `(width, height)` in the chosen unit.
    pub fn fields(&self) -> (f64, f64) {
        (self.width, self.height)
    }

    /// Switch the unit, converting the typed fields along.
    pub fn set_unit(&mut self, unit: ImageSizeUnit) {
        let convert = |value: f64, base: u32| {
            let pixels = unit_to_pixels(value, self.unit, self.dpi, base);
            pixels_to_unit(pixels.round() as u32, unit, self.dpi, base)
        };
        self.width = convert(self.width, self.base.0);
        self.height = convert(self.height, self.base.1);
        self.unit = unit;
    }

    pub fn set_dpi(&mut self, dpi: u32) {
        let old = self.dpi;
        self.dpi = dpi.max(1);
        if self.dpi != old {
            // Physical field values keep their printed size: re-derive them
            // from the pixel base at the new resolution.
            if self.unit != ImageSizeUnit::Pixels && self.unit != ImageSizeUnit::Percent {
                self.set_unit(self.unit);
            }
        }
    }

    pub fn set_locked(&mut self, locked: bool) {
        self.locked = locked;
    }

    pub fn set_resample(&mut self, resample: bool) {
        self.resample = resample;
        if !resample {
            // The fields become the current physical size.
            self.set_unit(self.unit);
        }
    }

    /// The other dimension that keeps the base aspect when one edited
    /// dimension becomes `pixels` wide/tall.
    fn follow(&self, pixels: u32, edited_width: bool) -> u32 {
        let (from, to) = if edited_width {
            (self.base.0, self.base.1)
        } else {
            (self.base.1, self.base.0)
        };
        let scaled = f64::from(pixels) * f64::from(to) / f64::from(from.max(1));
        scaled.round().clamp(1.0, f64::from(u32::MAX)) as u32
    }

    /// Type into the width field; with the lock on, the height follows in
    /// the sheet's current unit.
    pub fn set_width(&mut self, value: f64) {
        self.width = value;
        if self.locked {
            let pixels = unit_to_pixels(value, self.unit, self.dpi, self.base.0);
            let other = self.follow(pixels.round().max(1.0) as u32, true);
            self.height = pixels_to_unit(other, self.unit, self.dpi, self.base.1);
        }
    }

    /// Type into the height field; with the lock on, the width follows.
    pub fn set_height(&mut self, value: f64) {
        self.height = value;
        if self.locked {
            let pixels = unit_to_pixels(value, self.unit, self.dpi, self.base.1);
            let other = self.follow(pixels.round().max(1.0) as u32, false);
            self.width = pixels_to_unit(other, self.unit, self.dpi, self.base.0);
        }
    }

    /// What Apply would commit: pixel dimensions plus the resolution.
    /// Resampling off requires a physical unit, since only that says how
    /// big the print is; pixel units cannot move the DPI.
    pub fn outcome(&self) -> Result<SizeOutcome, &'static str> {
        if !(self.width.is_finite() && self.height.is_finite())
            || self.width <= 0.0
            || self.height <= 0.0
        {
            return Err("Enter sizes greater than zero");
        }
        if self.resample {
            let width = unit_to_pixels(self.width, self.unit, self.dpi, self.base.0)
                .round()
                .clamp(1.0, f64::from(u32::MAX)) as u32;
            let height = unit_to_pixels(self.height, self.unit, self.dpi, self.base.1)
                .round()
                .clamp(1.0, f64::from(u32::MAX)) as u32;
            Ok(SizeOutcome {
                width,
                height,
                dpi: self.dpi,
                resample: true,
            })
        } else {
            let inches = match self.unit {
                ImageSizeUnit::Inches => self.width,
                ImageSizeUnit::Centimeters => self.width / 2.54,
                ImageSizeUnit::Millimeters => self.width / 25.4,
                ImageSizeUnit::Points => self.width / 72.0,
                ImageSizeUnit::Pixels | ImageSizeUnit::Percent => {
                    return Err(
                        "Resample off keeps the pixels: type a physical size (in, cm, mm, pt)",
                    );
                }
            };
            if inches <= 0.0 {
                return Err("Enter sizes greater than zero");
            }
            Ok(SizeOutcome {
                width: self.base.0,
                height: self.base.1,
                dpi: (f64::from(self.base.0) / inches).round().max(1.0) as u32,
                resample: false,
            })
        }
    }

    /// The current dimensions shown in the sheet's unit — what the fields
    /// are refilled with when the user reopens or resets.
    pub fn base_fields(&self) -> (f64, f64) {
        (
            pixels_to_unit(self.base.0, self.unit, self.dpi, self.base.0),
            pixels_to_unit(self.base.1, self.unit, self.dpi, self.base.1),
        )
    }
}

/// Whether a source labeled `format_label` can carry a resolution in its
/// bytes: only the formats whose encoders this build drives expose DPI
/// metadata (PNG's pHYs chunk, JPEG's JFIF density).
pub fn resolution_writable(format_label: &str) -> bool {
    matches!(format_label, "PNG" | "JPEG")
}

/// Whether a saved file labeled `format_label` can carry an embedded ICC
/// profile in bytes this build writes: PNG's `iCCP` chunk and JPEG's APP2
/// `ICC_PROFILE` segments (#451). The pane only offers profile assignment
/// on these, so an assigned profile is never silently dropped.
pub fn profile_embeddable(format_label: &str) -> bool {
    matches!(format_label, "PNG" | "JPEG")
}

/// Whether a saved file labeled `format_label` can hold the transparency
/// a Remove Background cutout needs (#452): PNG, WebP and TIFF carry alpha
/// through this build's encoders; JPEG and BMP would silently flatten the
/// cutout onto black, so the pane refuses them honestly instead.
pub fn alpha_writable(format_label: &str) -> bool {
    matches!(format_label, "PNG" | "WebP" | "TIFF")
}

/// Rewrite PNG `bytes` so the `pHYs` chunk carries `dpi` (pixels per inch,
/// stored as pixels per meter). The chunk is inserted after IHDR, or
/// replaced in place when present. `None` when the bytes are not a PNG or
/// lack an IHDR.
pub fn png_set_dpi(bytes: &[u8], dpi: u32) -> Option<Vec<u8>> {
    const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    if !bytes.starts_with(&SIGNATURE) || bytes.len() < 33 {
        return None;
    }
    let meters = ((f64::from(dpi) / 0.0254).round() as u32).max(1);
    let mut data = Vec::with_capacity(9);
    data.extend_from_slice(&meters.to_be_bytes());
    data.extend_from_slice(&meters.to_be_bytes());
    data.push(1); // unit: meter
    let phys = crate::image_container::png_chunk(b"pHYs", &data);
    let ihdr_end = 8 + 12 + 13; // signature + IHDR chunk
    let mut out = Vec::with_capacity(bytes.len() + phys.len());
    out.extend_from_slice(&bytes[..ihdr_end]);
    out.extend_from_slice(&phys);
    // Copy every following chunk, dropping any pHYs already present so a
    // second resolution never stacks behind the inserted one.
    let mut pos = ihdr_end;
    while pos + 8 <= bytes.len() {
        let length =
            u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
                as usize;
        let chunk_end = (pos + 12 + length).min(bytes.len());
        if &bytes[pos + 4..pos + 8] != b"pHYs" {
            out.extend_from_slice(&bytes[pos..chunk_end]);
        }
        pos = chunk_end;
    }
    out.extend_from_slice(&bytes[pos.min(bytes.len())..]);
    Some(out)
}

/// Rewrite JPEG `bytes` so the JFIF APP0 header carries `dpi` as its
/// density. `None` when the bytes carry no recognizable JFIF APP0.
pub fn jpeg_set_dpi(bytes: &[u8], dpi: u32) -> Option<Vec<u8>> {
    // SOI, then APP0: FF E0, length 16, "JFIF\0", version, units, xd, yd.
    if bytes.len() < 21 || bytes[0..2] != [0xFF, 0xD8] || bytes[2..4] != [0xFF, 0xE0] {
        return None;
    }
    if &bytes[6..11] != b"JFIF\0" {
        return None;
    }
    let mut out = bytes.to_vec();
    // JFIF APP0 layout: version major/minor at 11/12, density units at 13,
    // then the x and y densities as two u16s.
    out[13] = 1; // density units: dots per inch
    let dpi16 = dpi.clamp(1, u16::MAX as u32) as u16;
    out[14..16].copy_from_slice(&dpi16.to_be_bytes());
    out[16..18].copy_from_slice(&dpi16.to_be_bytes());
    Some(out)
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
        for op in &ops {
            let view = op.clone().apply_to(identity);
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

    #[test]
    fn png_file_is_animated_scans_headers_without_reading_idat() {
        let dir = tempfile::tempdir().unwrap();
        let signature: &[u8] = &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        let chunk = |kind: &[u8; 4], data: &[u8]| -> Vec<u8> {
            let mut bytes = (data.len() as u32).to_be_bytes().to_vec();
            bytes.extend_from_slice(kind);
            bytes.extend_from_slice(data);
            bytes.extend_from_slice(&[0, 0, 0, 0]);
            bytes
        };
        let ihdr = chunk(b"IHDR", &[0; 13]);
        let actl = chunk(b"acTL", &[0; 8]);
        let idat = chunk(b"IDAT", &[1, 2, 3, 4]);

        let animated_path = dir.path().join("anim.png");
        let mut animated = signature.to_vec();
        animated.extend_from_slice(&ihdr);
        animated.extend_from_slice(&actl);
        animated.extend_from_slice(&idat);
        std::fs::write(&animated_path, &animated).unwrap();
        assert!(png_file_is_animated(&animated_path));

        let still_path = dir.path().join("still.png");
        let mut still = signature.to_vec();
        still.extend_from_slice(&ihdr);
        still.extend_from_slice(&idat);
        std::fs::write(&still_path, &still).unwrap();
        assert!(!png_file_is_animated(&still_path));

        // An `acTL` after `IDAT` is ignored just like `apng_control`.
        let late_path = dir.path().join("late.png");
        let mut late = signature.to_vec();
        late.extend_from_slice(&ihdr);
        late.extend_from_slice(&idat);
        late.extend_from_slice(&actl);
        std::fs::write(&late_path, &late).unwrap();
        assert!(!png_file_is_animated(&late_path));

        let other_path = dir.path().join("other.bin");
        std::fs::write(&other_path, b"GIF89a whatever").unwrap();
        assert!(!png_file_is_animated(&other_path));
        assert!(!png_file_is_animated(&dir.path().join("missing.png")));
    }

    // --- #448: crop geometry ---

    const CANVAS: (u32, u32) = (100, 80);
    fn rect(x: u32, y: u32, width: u32, height: u32) -> CropRect {
        CropRect {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn clamping_keeps_the_rectangle_inside_the_image() {
        let clamped = clamp_crop(rect(60, 70, 100, 100), CANVAS);
        assert_eq!(clamped, rect(60, 70, 40, 10));
        assert_eq!(
            clamp_crop(rect(200, 0, 10, 10), CANVAS),
            rect(100, 0, 0, 10)
        );
    }

    #[test]
    fn handles_hit_corners_before_edges_before_the_interior() {
        let r = rect(10, 10, 40, 30);
        assert_eq!(
            hit_test_crop_handle(r, (10.0, 10.0), 5.0),
            Some(CropHandle::TopLeft)
        );
        assert_eq!(
            hit_test_crop_handle(r, (50.0, 40.0), 5.0),
            Some(CropHandle::BottomRight)
        );
        assert_eq!(
            hit_test_crop_handle(r, (30.0, 10.0), 5.0),
            Some(CropHandle::Top),
            "an edge midpoint away from the corners"
        );
        assert_eq!(
            hit_test_crop_handle(r, (50.0, 25.0), 5.0),
            Some(CropHandle::Right)
        );
        assert_eq!(
            hit_test_crop_handle(r, (30.0, 25.0), 5.0),
            Some(CropHandle::Move)
        );
        assert_eq!(
            hit_test_crop_handle(r, (80.0, 70.0), 5.0),
            None,
            "far outside"
        );
    }

    #[test]
    fn corner_drags_keep_the_opposite_corner_anchored() {
        let r = rect(10, 10, 40, 30);
        let dragged = drag_crop_handle(
            r,
            CropHandle::BottomRight,
            (60.0, 60.0),
            CropAspect::Free,
            CANVAS,
        )
        .unwrap();
        assert_eq!(dragged, rect(10, 10, 50, 50));
        // Dragging past the image edge clamps instead of escaping it.
        let clamped = drag_crop_handle(
            r,
            CropHandle::TopLeft,
            (-20.0, -20.0),
            CropAspect::Free,
            CANVAS,
        )
        .unwrap();
        assert_eq!(clamped, rect(0, 0, 50, 40));
    }

    #[test]
    fn aspect_locked_corner_drags_hold_the_ratio() {
        let r = rect(0, 0, 20, 10);
        let dragged = drag_crop_handle(
            r,
            CropHandle::BottomRight,
            (80.0, 50.0),
            CropAspect::Ratio(2.0),
            CANVAS,
        )
        .unwrap();
        assert_eq!(
            (dragged.width, dragged.height),
            (80, 40),
            "the pointer's taller pull snaps back to the 2:1 ratio"
        );
        // Ratio survives when the pull would leave the image: it clamps
        // while staying 2:1.
        let clamped = drag_crop_handle(
            r,
            CropHandle::BottomRight,
            (500.0, 500.0),
            CropAspect::Ratio(2.0),
            (60, 40),
        )
        .unwrap();
        assert_eq!(clamped.width, clamped.height * 2);
        assert!(clamped.x + clamped.width <= 60 && clamped.y + clamped.height <= 40);
    }

    #[test]
    fn edge_drags_move_one_side_and_lock_the_ratio_through_the_center() {
        let r = rect(20, 20, 40, 20);
        let free =
            drag_crop_handle(r, CropHandle::Right, (80.0, 0.0), CropAspect::Free, CANVAS).unwrap();
        assert_eq!(free, rect(20, 20, 60, 20), "the top and bottom stay");

        let locked = drag_crop_handle(
            r,
            CropHandle::Right,
            (80.0, 0.0),
            CropAspect::Ratio(3.0),
            CANVAS,
        )
        .unwrap();
        assert_eq!((locked.width, locked.height), (60, 20));
        assert_eq!(
            locked.y + locked.height / 2,
            30,
            "the height re-centers on the old middle"
        );
    }

    #[test]
    fn moving_translates_and_new_drags_draw() {
        let r = rect(10, 10, 40, 30);
        assert_eq!(
            translate_crop(r, (20.0, 20.0), (30.0, 25.0), CANVAS),
            rect(20, 15, 40, 30)
        );
        assert_eq!(
            translate_crop(r, (20.0, 20.0), (-50.0, -50.0), CANVAS),
            rect(0, 0, 40, 30),
            "a big pull pins the rectangle to the corner"
        );
        assert_eq!(
            drag_new_crop((5.0, 5.0), (25.0, 15.0), CropAspect::Free, CANVAS),
            Some(rect(5, 5, 20, 10))
        );
        let locked =
            drag_new_crop((0.0, 0.0), (40.0, 10.0), CropAspect::Ratio(4.0), CANVAS).unwrap();
        assert_eq!(locked, rect(0, 0, 40, 10));
        assert_eq!(
            drag_new_crop((5.0, 5.0), (5.4, 5.2), CropAspect::Free, CANVAS),
            None
        );
    }

    // --- #448: crop and resize as session ops ---

    fn sample(w: u32, h: u32) -> image::RgbaImage {
        image::RgbaImage::from_fn(w, h, |x, y| image::Rgba([(y * w + x) as u8, 0, 0, 255]))
    }

    #[test]
    fn crop_and_resize_ops_change_the_shown_dimensions() {
        let mut edits = ImageEdits::default();
        assert_eq!(edits.display_size((100, 80)), (100, 80));
        edits.apply(ImageEditOp::Crop {
            rect: rect(10, 10, 40, 30),
        });
        assert_eq!(edits.display_size((100, 80)), (40, 30));
        edits.apply(ImageEditOp::Resize {
            width: 20,
            height: 15,
            resample: true,
            dpi: 72,
        });
        assert_eq!(edits.display_size((100, 80)), (20, 15));
        edits.undo();
        assert_eq!(
            edits.display_size((100, 80)),
            (40, 30),
            "undo drops one step"
        );
        edits.undo();
        assert_eq!(edits.display_size((100, 80)), (100, 80));
        edits.redo();
        assert_eq!(edits.display_size((100, 80)), (40, 30));
    }

    #[test]
    fn ops_fold_over_pixels_exactly() {
        let mut edits = ImageEdits::default();
        edits.apply(ImageEditOp::RotateCw);
        edits.apply(ImageEditOp::Crop {
            rect: rect(0, 0, 4, 3),
        });
        let folded = edits.apply_to_pixels(sample(6, 4), 1.0);
        assert_eq!(folded.dimensions(), (4, 3));
        // The 4x3 top strip of the turned image, checked against a plain
        // crop of an independently turned copy.
        let turned = ViewOrientation::default().rotated_cw().apply(sample(6, 4));
        assert_eq!(
            folded,
            image::imageops::crop_imm(&turned, 0, 0, 4, 3).to_image()
        );
    }

    #[test]
    fn resample_off_moves_only_the_resolution() {
        let mut edits = ImageEdits::default();
        edits.apply(ImageEditOp::Resize {
            width: 100,
            height: 80,
            resample: false,
            dpi: 300,
        });
        assert_eq!(edits.display_size((100, 80)), (100, 80), "pixels stay");
        let pixels = sample(6, 4);
        assert_eq!(edits.apply_to_pixels(pixels.clone(), 1.0), pixels);
        assert_eq!(edits.dpi_override(), Some(300));
        assert!(edits.is_dirty());

        edits.apply(ImageEditOp::Resize {
            width: 3,
            height: 2,
            resample: true,
            dpi: 300,
        });
        assert_eq!(
            edits.dpi_override(),
            Some(300),
            "the resolution choice survives a later resample"
        );
    }

    #[test]
    fn noop_edits_are_recognized_before_recording() {
        let full = rect(0, 0, 100, 80);
        assert!(ImageEditOp::Crop { rect: full }.is_noop((100, 80), 72));
        assert!(
            !ImageEditOp::Crop {
                rect: rect(0, 0, 50, 80)
            }
            .is_noop((100, 80), 72)
        );
        assert!(
            ImageEditOp::Resize {
                width: 100,
                height: 80,
                resample: true,
                dpi: 72
            }
            .is_noop((100, 80), 72)
        );
        assert!(
            ImageEditOp::Resize {
                width: 100,
                height: 80,
                resample: false,
                dpi: 72
            }
            .is_noop((100, 80), 72)
        );
        assert!(
            !ImageEditOp::Resize {
                width: 100,
                height: 80,
                resample: false,
                dpi: 300
            }
            .is_noop((100, 80), 72)
        );
        assert!(!ImageEditOp::RotateCw.is_noop((100, 80), 72));
    }

    #[test]
    fn untouched_sessions_report_a_plain_view() {
        let mut edits = ImageEdits::new(ViewOrientation::default().rotated_cw());
        assert!(
            !edits.is_untouched(),
            "the baseline turn already shows edited pixels"
        );
        assert!(ImageEdits::default().is_untouched());
        edits.apply(ImageEditOp::Crop {
            rect: rect(0, 0, 4, 4),
        });
        assert!(!edits.is_untouched());
        edits.mark_saved();
        assert!(edits.is_untouched(), "a baked save is the new file");
    }

    // --- #448: Adjust Size unit/DPI math ---

    #[test]
    fn every_physical_unit_converts_through_dpi() {
        // 100 px at 200 dpi is exactly half an inch.
        let px = |value, unit| unit_to_pixels(value, unit, 200, 100);
        assert_eq!(px(100.0, ImageSizeUnit::Pixels), 100.0);
        assert_eq!(px(50.0, ImageSizeUnit::Percent), 50.0);
        assert_eq!(px(0.5, ImageSizeUnit::Inches), 100.0);
        assert!((px(1.27, ImageSizeUnit::Centimeters) - 100.0).abs() < 1e-9);
        assert!((px(12.7, ImageSizeUnit::Millimeters) - 100.0).abs() < 1e-9);
        assert!((px(36.0, ImageSizeUnit::Points) - 100.0).abs() < 1e-9);
        // And back again.
        for unit in [
            ImageSizeUnit::Pixels,
            ImageSizeUnit::Percent,
            ImageSizeUnit::Inches,
            ImageSizeUnit::Centimeters,
            ImageSizeUnit::Millimeters,
            ImageSizeUnit::Points,
        ] {
            let round_trip = pixels_to_unit(100, unit, 200, 100);
            assert!(
                (unit_to_pixels(round_trip, unit, 200, 100) - 100.0).abs() < 1e-9,
                "{unit:?} round trip"
            );
        }
        assert_eq!(ImageSizeUnit::Points.label(), "pt");
        assert_eq!(
            ImageSizeUnit::Pixels
                .cycle()
                .cycle()
                .cycle()
                .cycle()
                .cycle()
                .cycle(),
            ImageSizeUnit::Pixels
        );
    }

    #[test]
    fn resampled_sheets_convert_units_and_follow_the_lock() {
        let mut sheet = AdjustSize::new((400, 200), 72);
        sheet.set_unit(ImageSizeUnit::Inches);
        // 400 px at 72 dpi is 5.555… in; the field rounds through px.
        assert!(
            (sheet.fields().0 - pixels_to_unit(400, ImageSizeUnit::Inches, 72, 400)).abs() < 1e-9
        );

        sheet.set_unit(ImageSizeUnit::Pixels);
        sheet.set_width(200.0);
        assert_eq!(
            sheet.fields().1,
            100.0,
            "the locked height follows the aspect"
        );
        assert_eq!(
            sheet.outcome().unwrap(),
            SizeOutcome {
                width: 200,
                height: 100,
                dpi: 72,
                resample: true
            }
        );

        sheet.set_unit(ImageSizeUnit::Centimeters);
        sheet.set_width(10.0);
        let outcome = sheet.outcome().unwrap();
        // 10 cm at 72 dpi ≈ 283 px wide, height locked to half.
        assert_eq!(outcome.width, 283);
        assert_eq!(outcome.height, 142);
        assert_eq!(outcome.dpi, 72, "resampling keeps the resolution");
    }

    #[test]
    fn resample_off_keeps_pixels_and_moves_the_dpi() {
        let mut sheet = AdjustSize::new((400, 200), 72);
        sheet.set_unit(ImageSizeUnit::Inches);
        sheet.set_width(2.0);
        assert_eq!(sheet.fields().1, 1.0, "locked to the 2:1 aspect");
        sheet.set_resample(false);
        let outcome = sheet.outcome().unwrap();
        assert_eq!(
            outcome,
            SizeOutcome {
                width: 400,
                height: 200,
                dpi: 200,
                resample: false
            },
            "400 px over 2 in prints at 200 dpi; pixels unchanged"
        );

        // Pixel units cannot move the resolution: that is an honest refusal.
        let mut pixels_only = AdjustSize::new((100, 50), 72);
        pixels_only.set_resample(false);
        assert!(pixels_only.outcome().is_err());
        // Zero and garbage sizes refuse too.
        pixels_only.set_resample(true);
        pixels_only.set_width(0.0);
        assert!(pixels_only.outcome().is_err());
    }

    // --- #449: selection ops ---

    #[test]
    fn deleting_a_selection_clears_pixels_and_is_undoable() {
        let mut edits = ImageEdits::default();
        let selection = ImageSelection::rectangle(rect(0, 0, 2, 1)).unwrap();
        edits.apply(ImageEditOp::ClearSelection(selection));
        assert!(
            edits.is_dirty(),
            "a destructive selection op is a recorded edit"
        );
        // Clearing keeps the canvas dimensions.
        assert_eq!(edits.display_size((4, 2)), (4, 2));
        let pixels = sample(4, 2);
        let cleared = edits.apply_to_pixels(pixels.clone(), 1.0);
        assert_eq!(cleared.get_pixel(0, 0).0[3], 0, "selected pixel cleared");
        assert_eq!(cleared.get_pixel(2, 0).0[3], 255, "outside pixel kept");
        assert_eq!(
            cleared.get_pixel(0, 0).0[0],
            pixels.get_pixel(0, 0).0[0],
            "color kept"
        );

        // Undo restores the exact pixels; redo clears again.
        edits.undo();
        assert_eq!(edits.apply_to_pixels(pixels.clone(), 1.0), pixels);
        edits.redo();
        assert_eq!(edits.apply_to_pixels(pixels, 1.0).get_pixel(0, 0).0[3], 0);
    }

    #[test]
    fn selection_ops_scale_for_downscaled_replay() {
        let mut edits = ImageEdits::default();
        edits.apply(ImageEditOp::ClearSelection(
            ImageSelection::rectangle(rect(0, 0, 4, 2)).unwrap(),
        ));
        // A half-scale display raster: the whole 4x2 selection shrinks to
        // its top-left pixel.
        let pixels = sample(2, 1);
        let cleared = edits.apply_to_pixels(pixels, 0.5);
        assert_eq!(cleared.get_pixel(0, 0).0[3], 0);
    }

    #[test]
    fn a_cropped_canvas_selection_composes_with_the_crop() {
        let mut edits = ImageEdits::default();
        edits.apply(ImageEditOp::Crop {
            rect: rect(4, 0, 4, 2),
        });
        // The selection was drawn on the cropped 4x2 canvas.
        edits.apply(ImageEditOp::ClearSelection(
            ImageSelection::rectangle(rect(2, 0, 2, 2)).unwrap(),
        ));
        let pixels = sample(8, 2);
        let cleared = edits.apply_to_pixels(pixels, 1.0);
        assert_eq!(cleared.dimensions(), (4, 2));
        // The right half of the cropped canvas (source x 6..8) cleared.
        assert_eq!(cleared.get_pixel(3, 0).0[3], 0);
        assert_eq!(cleared.get_pixel(0, 0).0[3], 255);
    }

    #[test]
    fn selection_ops_carry_labels_and_keep_the_view() {
        let op = ImageEditOp::ClearSelection(ImageSelection::rectangle(rect(0, 0, 1, 1)).unwrap());
        assert_eq!(op.label(), "Delete Selection");
        assert!(!op.clone().is_noop((4, 4), 72));
        assert_eq!(
            op.clone().apply_to(ViewOrientation::default()),
            ViewOrientation::default()
        );
        assert_eq!(
            op.clone().apply_size((10, 8)),
            (10, 8),
            "clearing never resizes"
        );
    }

    // --- #448: resolution metadata in the bytes ---

    #[test]
    fn png_bytes_carry_the_resolution_after_injection() {
        use image::GenericImageView;
        use std::io::Cursor;
        let png = |w, h| {
            let mut out = Cursor::new(Vec::new());
            image::DynamicImage::ImageRgba8(image::RgbaImage::new(w, h))
                .write_to(&mut out, image::ImageFormat::Png)
                .unwrap();
            out.into_inner()
        };
        let bytes = png(4, 4);
        let injected = png_set_dpi(&bytes, 144).unwrap();
        // The image crate still decodes it (real CRC), and the pHYs chunk
        // now says 144 dpi ≈ 5669 px/m.
        let decoded = image::load_from_memory(&injected).unwrap();
        assert_eq!(decoded.dimensions(), (4, 4));
        let (chunks, _) = crate::image_container::png_chunks(&injected).unwrap();
        for chunk in chunks {
            assert_eq!(
                crate::image_container::png_chunk(&chunk.kind, &injected[chunk.data]),
                injected[chunk.whole]
            );
        }
        let find_phys = |haystack: &[u8]| haystack.windows(4).position(|w| w == b"pHYs");
        let at = find_phys(&injected).unwrap();
        let meters = u32::from_be_bytes(injected[at + 4..at + 8].try_into().unwrap());
        assert_eq!(meters, 5669);
        // Injecting again never stacks a second chunk.
        let twice = png_set_dpi(&injected, 72).unwrap();
        assert_eq!(find_phys(&twice).unwrap(), at);
        assert!(find_phys(&twice[at + 4..]).is_none());
        assert!(png_set_dpi(b"not a png", 72).is_none());
    }

    // --- #451: ColorSync profile ops ---

    #[test]
    fn assigning_a_profile_tags_without_touching_pixels_and_is_undoable() {
        let mut edits = ImageEdits::default();
        let op = ImageEditOp::AssignProfile {
            name: "Display P3".into(),
            data: vec![1, 2, 3],
        };
        assert_eq!(op.label(), "Assign ColorSync Profile");
        assert_eq!(
            op.clone().apply_size((10, 8)),
            (10, 8),
            "a tag never resizes"
        );
        assert_eq!(
            op.apply_to(ViewOrientation::default()),
            ViewOrientation::default(),
            "a tag never turns the view"
        );
        let op = ImageEditOp::AssignProfile {
            name: "Display P3".into(),
            data: vec![1, 2, 3],
        };
        edits.apply(op);
        assert!(edits.is_dirty(), "an assignment is a recorded edit");
        assert_eq!(
            edits.session_profile(),
            Some(("Display P3", [1u8, 2, 3].as_slice())),
            "the session carries the tag"
        );
        let pixels = sample(4, 2);
        assert_eq!(
            edits.apply_to_pixels(pixels.clone(), 1.0),
            pixels,
            "assignment never changes pixel values"
        );
        edits.undo();
        assert_eq!(edits.session_profile(), None, "undo drops the tag");
    }

    #[test]
    fn reassigning_replaces_the_session_tag_and_a_baked_save_clears_it() {
        let mut edits = ImageEdits::default();
        edits.apply(ImageEditOp::AssignProfile {
            name: "First".into(),
            data: vec![1],
        });
        edits.apply(ImageEditOp::AssignProfile {
            name: "Second".into(),
            data: vec![2],
        });
        assert_eq!(
            edits.session_profile().map(|(name, _)| name),
            Some("Second")
        );
        edits.mark_saved();
        assert_eq!(
            edits.session_profile(),
            None,
            "the written file now carries the tag itself"
        );
    }

    #[test]
    fn a_color_adjustment_between_assignments_does_not_change_the_tag() {
        let mut edits = ImageEdits::default();
        edits.apply(ImageEditOp::AssignProfile {
            name: "P3".into(),
            data: vec![9],
        });
        edits.apply(ImageEditOp::AdjustColor(
            crate::image_adjust::ColorAdjustments::default().with_exposure(0.5),
        ));
        assert_eq!(edits.session_profile().map(|(name, _)| name), Some("P3"));
        edits.undo();
        assert_eq!(edits.session_profile().map(|(name, _)| name), Some("P3"));
    }

    // --- #454: markup as session ops ---

    fn star_item() -> crate::image_markup::MarkupItem {
        crate::image_markup::MarkupItem::star(
            crate::pdf_markup::DEFAULT_COLOR,
            (0.1, 0.2, 0.3, 0.3),
        )
        .unwrap()
    }

    #[test]
    fn markup_ops_are_recorded_edits_that_undo_and_redo_exactly() {
        let mut edits = ImageEdits::default();
        edits.apply(ImageEditOp::AddMarkup(star_item()));
        assert!(edits.is_dirty(), "placing markup is a recorded edit");
        assert_eq!(edits.markup_items((100, 100)).len(), 1);
        assert_eq!(edits.markup_items((100, 100))[0], star_item());
        assert!(
            !ImageEditOp::AddMarkup(star_item()).is_noop((100, 100), 72),
            "placing is never a no-op"
        );
        assert_eq!(
            ImageEditOp::AddMarkup(star_item()).label(),
            "Add Markup",
            "ops carry observability labels"
        );

        // Undo drops the placement; redo restores it.
        edits.undo();
        assert!(edits.markup_items((100, 100)).is_empty());
        assert!(!edits.is_dirty());
        edits.redo();
        assert_eq!(edits.markup_items((100, 100)).len(), 1);

        // Restyle rides ReplaceMarkup.
        let green = crate::pdf_markup::PALETTE[1];
        edits.apply(ImageEditOp::ReplaceMarkup {
            index: 0,
            item: star_item().recolored(green),
        });
        assert_eq!(
            edits.markup_items((100, 100))[0],
            star_item().recolored(green)
        );
        edits.undo();
        assert_eq!(edits.markup_items((100, 100))[0], star_item());

        // Delete rides RemoveMarkup.
        edits.apply(ImageEditOp::RemoveMarkup(0));
        assert!(edits.markup_items((100, 100)).is_empty());
        edits.undo();
        assert_eq!(edits.markup_items((100, 100)).len(), 1);
    }

    #[test]
    fn out_of_range_markup_mutations_are_honored_as_noops() {
        let mut edits = ImageEdits::default();
        edits.apply(ImageEditOp::RemoveMarkup(3));
        assert!(
            !edits.is_dirty() || edits.markup_items((100, 100)).is_empty(),
            "deleting nothing changes nothing"
        );
        // The pixel fold ignores an out-of-range index the same way.
        let pixels = image::RgbaImage::from_pixel(4, 4, image::Rgba([9, 9, 9, 255]));
        let mut edits2 = ImageEdits::default();
        edits2.apply(ImageEditOp::RemoveMarkup(9));
        assert_eq!(edits2.apply_to_pixels(pixels.clone(), 1.0), pixels);
    }

    #[test]
    fn markup_survives_turns_flips_and_composes_with_crops() {
        let mut edits = ImageEdits::default();
        edits.apply(ImageEditOp::AddMarkup(star_item()));
        edits.apply(ImageEditOp::RotateCw);
        // The box (0.1..0.4, 0.2..0.5) maps to (1-y, x) = (0.5..0.8, 0.1..0.4).
        let bounds = edits.markup_items((100, 100))[0].bounds();
        assert!(
            (bounds.0 - 0.5).abs() < 1e-9 && (bounds.1 - 0.1).abs() < 1e-9,
            "the item turned with the view: {bounds:?}"
        );
        assert_eq!(
            edits.display_size((100, 100)),
            (100, 100),
            "markup never resizes"
        );
        // A crop of the right half (where the turned item now sits)
        // remaps it into the new canvas's space.
        edits.apply(ImageEditOp::Crop {
            rect: crate::media_transforms::CropRect {
                x: 50,
                y: 0,
                width: 50,
                height: 100,
            },
        });
        let bounds = edits.markup_items((100, 100))[0].bounds();
        assert!(
            (bounds.0 - 0.0).abs() < 1e-9 && (bounds.2 - 0.6).abs() < 1e-9,
            "the crop remapped x into the new canvas: {bounds:?}"
        );

        // The composite carries the same story: the markup pixels land
        // inside the cropped, turned raster.
        let pixels = image::RgbaImage::from_pixel(100, 100, image::Rgba([9, 9, 9, 255]));
        let folded = edits.apply_to_pixels(pixels, 1.0);
        assert_eq!(folded.dimensions(), (50, 100), "the crop cut the raster");
        let color = crate::pdf_markup::PALETTE[0];
        let painted = folded
            .pixels()
            .filter(|p| p.0[..3] == [color.r, color.g, color.b])
            .count();
        assert!(painted > 0, "the markup bakes into the folded raster");

        // Undoing the crop and the turn puts the item back verbatim.
        edits.undo();
        edits.undo();
        assert_eq!(edits.markup_items((100, 100))[0], star_item());
    }

    #[test]
    fn a_baked_save_clears_markup_like_every_other_session_edit() {
        let mut edits = ImageEdits::default();
        edits.apply(ImageEditOp::AddMarkup(star_item()));
        edits.mark_saved();
        assert!(!edits.is_dirty());
        assert!(
            edits.markup_items((100, 100)).is_empty(),
            "the written file now carries the pixels"
        );
        assert!(!edits.has_markup());
    }

    #[test]
    fn converting_replays_the_pixel_transform_and_updates_the_tag() {
        let mut edits = ImageEdits::default();
        // The working pixels are sRGB (empty from_data). The commit pane
        // refuses unusable profiles, so replay uses a profile the host can
        // apply — synthesized from the host's named Display P3 space when
        // available.
        let Some(p3) = (cfg!(target_os = "macos")).then(|| {
            crate::image_colorsync::named_space_icc_data("kCGColorSpaceDisplayP3").unwrap()
        }) else {
            return;
        };
        edits.apply(ImageEditOp::ConvertProfile {
            name: "Display P3".into(),
            data: p3.clone(),
            from_name: String::new(),
            from_data: Vec::new(),
        });
        assert_eq!(
            edits.session_profile().map(|(name, _)| name),
            Some("Display P3")
        );
        let mut original = sample(2, 1);
        original.put_pixel(0, 0, image::Rgba([255, 0, 0, 255]));
        let converted = edits.apply_to_pixels(original.clone(), 1.0);
        // sRGB red re-encoded as P3 values is no longer (255, 0, 0) — the
        // transform moved the numbers while keeping the colorimetry.
        assert_ne!(
            converted.get_pixel(0, 0).0[..3],
            original.get_pixel(0, 0).0[..3],
            "the convert op color-matches the pixels"
        );
        edits.undo();
        assert_eq!(
            edits.apply_to_pixels(original.clone(), 1.0),
            original,
            "undo drops both the transform and the tag"
        );
    }

    #[test]
    fn jpeg_bytes_carry_the_jfif_density_after_injection() {
        use std::io::Cursor;
        let mut out = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(image::RgbImage::new(4, 4))
            .write_to(&mut out, image::ImageFormat::Jpeg)
            .unwrap();
        let bytes = out.into_inner();
        assert_eq!(&bytes[6..11], b"JFIF\0", "the encoder writes a JFIF header");
        let injected = jpeg_set_dpi(&bytes, 300).unwrap();
        assert_eq!(injected[13], 1, "density units become inches");
        assert_eq!(&injected[14..16], &300u16.to_be_bytes());
        assert_eq!(&injected[16..18], &300u16.to_be_bytes());
        assert!(image::load_from_memory(&injected).is_ok());
        assert!(jpeg_set_dpi(b"nope", 72).is_none());
        assert!(resolution_writable("PNG") && resolution_writable("JPEG"));
        assert!(!resolution_writable("WebP") && !resolution_writable("BMP"));
        assert!(profile_embeddable("PNG") && profile_embeddable("JPEG"));
        assert!(!profile_embeddable("TIFF") && !profile_embeddable("GIF"));
    }
}
