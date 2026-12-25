//! Pure, GPUI-free PDF page-edit session (#438): the in-memory logical page
//! list shared by the Thumbnail rail, the undo/redo stack and the save
//! paths, plus the index-keyed multi-selection state machine that mirrors
//! the Explorer's selection semantics.
//!
//! The session is the UI-side source of truth for page order, count and
//! rotation *offsets* (deltas from each page's intrinsic `/Rotate`). The
//! pdfium worker holds the actual document plus whole-document byte
//! snapshots for undo; the two evolve in lockstep because every session op
//! has a matching worker op and every worker failure rolls the session back
//! through [`PdfEditSession::rollback`]. Page content never changes here —
//! crop requests travel with the entry through reorders and history.

use crate::pdf_markup::{CanvasShape, MarkupColor, MarkupKind};
use crate::pdf_redact::RedactionMark;
use crate::pdf_signature::SignaturePlacement;
use std::path::PathBuf;

/// Finite, non-empty rectangle in unrotated PDF points (left, bottom, right, top).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CropBox((f64, f64, f64, f64));

// Construction excludes NaN.
impl Eq for CropBox {}

impl CropBox {
    pub fn clipped(self, media: Self) -> Option<Self> {
        let (l, b, r, t) = self.points();
        let (ml, mb, mr, mt) = media.points();
        Self::new((l.max(ml), b.max(mb), r.min(mr), t.min(mt)))
    }

    pub fn new(points: (f64, f64, f64, f64)) -> Option<Self> {
        let (l, b, r, t) = points;
        ([l, b, r, t].into_iter().all(f64::is_finite) && l < r && b < t).then_some(Self(points))
    }

    pub fn points(self) -> (f64, f64, f64, f64) {
        self.0
    }
}

/// Rectangle on the rendered page, normalized from the top left. A press
/// near a corner keeps its opposite corner fixed; elsewhere it draws anew.
#[derive(Clone, Copy, Debug)]
pub struct CropSelection {
    corners: [(f64, f64); 2],
    anchor: Option<(f64, f64)>,
}

impl Default for CropSelection {
    fn default() -> Self {
        Self {
            corners: [(0., 0.), (1., 1.)],
            anchor: None,
        }
    }
}

impl CropSelection {
    /// A selection with these normalized `(left, top)` and `(right, bottom)`.
    pub fn from_corners(corners: [(f64, f64); 2]) -> Self {
        Self {
            corners,
            anchor: None,
        }
    }

    pub fn corners(self) -> [(f64, f64); 2] {
        self.corners
    }

    pub fn press(&mut self, point: (f64, f64), tolerance: (f64, f64)) {
        let [(l, t), (r, b)] = self.corners;
        self.anchor = Some(
            [(l, t), (l, b), (r, t), (r, b)]
                .into_iter()
                .find(|&(x, y)| {
                    (point.0 - x).abs() <= tolerance.0 && (point.1 - y).abs() <= tolerance.1
                })
                .map_or(point, |(x, y)| {
                    (if x == l { r } else { l }, if y == t { b } else { t })
                }),
        );
    }

    pub fn release(&mut self) {
        self.anchor = None;
    }

    pub fn drag(&mut self, point: (f64, f64)) {
        let Some((x, y)) = self.anchor else { return };
        let (u, v) = (point.0.clamp(0., 1.), point.1.clamp(0., 1.));
        if x != u && y != v && u.is_finite() && v.is_finite() {
            self.corners = [(x.min(u), y.min(v)), (x.max(u), y.max(v))];
        }
    }

    /// Undo the page's clockwise /Rotate and the screen's inverted Y axis.
    pub fn bounds(self, visible: CropBox, quarters: u8) -> CropBox {
        let (l, b, r, t) = visible.points();
        let [(x, y), (u, v)] = self.corners.map(|(x, y)| {
            let (x, y) = match quarters % 4 {
                0 => (x, 1. - y),
                1 => (y, x),
                2 => (1. - x, y),
                _ => (1. - y, 1. - x),
            };
            (l + x * (r - l), b + y * (t - b))
        });
        CropBox::new((x.min(u), y.min(v), x.max(u), y.max(v))).unwrap_or(visible)
    }
}

/// Old index at every new position after reversing `indices` in place; fewer
/// than two indices reverse all `len` pages.
pub fn reversed_order(indices: &[usize], len: usize) -> Result<Vec<usize>, String> {
    let chosen = match indices.is_empty() {
        true => Vec::new(),
        false => normalized(indices, len)?,
    };
    let chosen = match chosen.len() {
        0 | 1 => (0..len).collect(),
        _ => chosen,
    };
    let mut order: Vec<usize> = (0..len).collect();
    for (&at, &from) in chosen.iter().zip(chosen.iter().rev()) {
        order[at] = from;
    }
    Ok(order)
}

/// `fronts` pages followed by `backs` pages, woven front, back, front, back.
/// Indices `fronts..` name the second stack; leftovers keep their order.
pub fn interleave_order(fronts: usize, backs: usize, reverse: bool) -> Vec<usize> {
    let mut order = Vec::with_capacity(fronts + backs);
    for i in 0..fronts.max(backs) {
        if i < fronts {
            order.push(i);
        }
        if i < backs {
            order.push(fronts + if reverse { backs - 1 - i } else { i });
        }
    }
    order
}

/// Undo/redo entries are full page-list snapshots; evict the oldest past
/// this bound, mirroring [`crate::audio_edit::MAX_HISTORY`].
pub const MAX_HISTORY: usize = 64;

/// The longest note text a markup op accepts (#442), so a runaway paste
/// cannot bloat the saved PDF with a single annotation.
pub const MAX_MARKUP_TEXT_CHARS: usize = 2_000;

/// The most canvas shapes one page may carry (#443), so a runaway
/// drawing session cannot bloat either the session or the saved PDF.
pub const MAX_SHAPES_PER_PAGE: usize = 256;

/// The most placed signatures one page may carry (#444), mirroring the
/// shape cap's honesty about session and saved-PDF bloat.
pub const MAX_SIGNATURES_PER_PAGE: usize = crate::pdf_signature::MAX_SIGNATURES_PER_PAGE;

/// The honest explanation carried by signature commands on a
/// permission-restricted document (#444), shared with the page blockers.
pub const SIGNATURE_BLOCKER: &str =
    "Locked PDF · signature placement is disabled for permission-restricted documents";

/// The honest explanation carried by every destructive page command on a
/// permission-restricted document (#438 acceptance 5).
pub const PROTECTED_EDIT_BLOCKER: &str =
    "Locked PDF · page edits are disabled for permission-restricted documents";

/// Why a page edit is currently impossible. `None` means editable.
pub fn page_edit_blocker(protected: bool, has_document: bool) -> Option<&'static str> {
    if !has_document {
        Some("Open a readable PDF before editing pages")
    } else if protected {
        Some(PROTECTED_EDIT_BLOCKER)
    } else {
        None
    }
}

/// A page's rotation as quarter-turns clockwise, offset from the page's own
/// intrinsic `/Rotate` value. `0..=3`; the actual rendered orientation is
/// intrinsic + offset, which pdfium applies when rastering and measuring.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Rotation(u8);

impl Rotation {
    /// A rotation offset from raw quarter-turns; out-of-range values wrap.
    pub fn from_quarters(quarters: i32) -> Self {
        Self(quarters.rem_euclid(4) as u8)
    }

    /// The offset in quarter-turns clockwise (`0..=3`).
    pub fn quarters(self) -> u8 {
        self.0
    }

    /// Apply a clockwise delta in quarter-turns (negative = counter-
    /// clockwise).
    pub fn apply_delta(self, delta: i32) -> Self {
        Self::from_quarters(self.0 as i32 + delta)
    }
}

/// Where a logical page's content came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PdfPageSource {
    /// An original page of the document as first opened, indexed by its
    /// position at open time. Identity survives reorder, rotate and save.
    Original(u32),
    /// A blank page minted by this session.
    Blank,
    /// Pages copied from another PDF file by this session; one identity per
    /// insert batch.
    Imported { path: PathBuf },
}

/// One logical page in the session's page list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PdfPageEntry {
    pub source: PdfPageSource,
    pub rotation: Rotation,
    /// Requested box before per-page clipping by the worker.
    pub crop: Option<CropBox>,
    /// Canvas shapes drawn on this page (#443), in draw order. The pure
    /// session model is the edit-side source of truth; the worker bakes
    /// them into page content through the staged-write pipeline, so the
    /// shapes ride page moves and die with page deletion automatically.
    pub shapes: Vec<CanvasShape>,
    /// Placed signatures on this page (#444), in placement order. Like
    /// shapes, the pure session model is the edit-side source of truth and
    /// the worker bakes them into page content, so they ride page moves
    /// and die with page deletion automatically.
    pub signatures: Vec<SignaturePlacement>,
    /// Pending redaction marks on this page (#445), in mark order. The
    /// worker bakes each mark as an opaque box immediately (the live
    /// preview), but the mark stays session-owned: the underlying text is
    /// only scrubbed — permanently — by the confirmed save, and removing
    /// the mark before that save removes the box with it.
    pub redactions: Vec<RedactionMark>,
    /// Flat-form overlay fields (#446), in placement order: editable text
    /// boxes the Detect Form Fields mode placed over the page's detected
    /// blanks. Session-owned like redactions; the worker bakes the text
    /// into page content through the staged-write pipeline.
    pub form_overlays: Vec<crate::pdf_forms::FormFieldOverlay>,
}

/// What an applied operation did, so the rail can follow the pages it
/// moved and skip work for no-ops.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PdfEditOutcome {
    /// False when the operation was a no-op: no undo entry, no dirty flag.
    pub changed: bool,
    /// Post-operation positions of the affected pages, in the same order as
    /// the operation's input indices. `None` for insertions.
    pub affected_at: Option<Vec<usize>>,
}

/// One page-list operation. All indices refer to the page list *before* the
/// operation; indices are normalized (sorted, deduplicated) on apply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PdfEditOp {
    CropPages {
        indices: Vec<usize>,
        bounds: CropBox,
    },
    /// Copy the pages and put the copies right after the last of them (#600).
    DuplicatePages { indices: Vec<usize> },
    /// Reverse the order of the given pages within their positions; fewer
    /// than two means the whole document (#600).
    ReversePages { indices: Vec<usize> },
    /// Collate the current pages (the fronts) with `count` pages of another
    /// PDF (the backs), optionally scanned in reverse (#600).
    InterleaveFromFile {
        path: PathBuf,
        count: usize,
        reverse: bool,
    },
    /// Tighten each page to its own crop box (#597).
    AutoCropMargins { boxes: Vec<(usize, CropBox)> },
    /// Resize the pages to one paper size (#597). Their content is rewritten,
    /// so drawn markup becomes part of it and earlier crops are consumed.
    NormalizePageSizes { indices: Vec<usize> },
    /// Remove the given pages. Deleting every page is refused: a PDF must
    /// keep at least one page.
    DeletePages { indices: Vec<usize> },
    /// Move the given pages so the block starts at `to` ("insert before
    /// original page `to`", `0..=len`). A reorder that reproduces the
    /// current order is a no-op.
    MovePages { indices: Vec<usize>, to: usize },
    /// Rotate the given pages by `quarter_turns` clockwise quarter-turns
    /// (negative = counter-clockwise). A zero-mod-4 delta is a no-op.
    RotatePages {
        indices: Vec<usize>,
        quarter_turns: i32,
    },
    /// Insert a blank page at `at` (`0..=len`).
    InsertBlankPage { at: usize },
    /// Insert `count` pages copied from another PDF file at `at`.
    InsertPagesFromFile {
        at: usize,
        count: usize,
        path: PathBuf,
    },
    /// Create one text-markup annotation (#442) on `page`. Highlight,
    /// underline and strikeout kinds anchor to text (the worker request
    /// carries the selection's quads and the color); a note anchors to a
    /// page point and carries its text in `contents`. `author` is the
    /// local default author preference, applied when set.
    AddMarkup {
        page: usize,
        kind: MarkupKind,
        color: MarkupColor,
        contents: String,
        author: Option<String>,
    },
    /// Replace the text of the annotation at `index` within `page`'s
    /// annotation list (#442).
    EditMarkupText {
        page: usize,
        index: u32,
        contents: String,
    },
    /// Move the annotation at `index` within `page` to the next palette
    /// color (`color`) (#442).
    RecolorMarkup {
        page: usize,
        index: u32,
        color: MarkupColor,
    },
    /// Delete the annotation at `index` within `page` (#442).
    DeleteMarkup { page: usize, index: u32 },
    /// Draw one canvas shape (#443) at the end of `page`'s shape list.
    AddShape { page: usize, shape: CanvasShape },
    /// Replace the shape at `index` within `page` (#443) — a move, a
    /// resize, or a recolor all travel as the shape's new value.
    EditShape {
        page: usize,
        index: usize,
        shape: CanvasShape,
    },
    /// Delete the shape at `index` within `page` (#443).
    DeleteShape { page: usize, index: usize },
    /// Place a saved signature (#444) at the end of `page`'s signature
    /// list. The placement references the encrypted library by id; the
    /// signature's content travels with the worker request, so already
    /// placed signatures survive library deletions.
    AddSignature {
        page: usize,
        placement: SignaturePlacement,
    },
    /// Replace the signature at `index` within `page` (#444) — a move or
    /// a resize travels as the placement's new value.
    EditSignature {
        page: usize,
        index: usize,
        placement: SignaturePlacement,
    },
    /// Delete the signature at `index` within `page` (#444).
    DeleteSignature { page: usize, index: usize },
    /// Mark a rectangular region of `page` for redaction (#445). The mark
    /// travels as normalized `(x, y, w, h)` from the top left; the worker
    /// bakes an opaque box over it immediately while the underlying text
    /// survives until the confirmed save scrubs it.
    AddRedaction {
        page: usize,
        /// One region per drag, or one per selected text line; the set
        /// undoes as one step.
        marks: Vec<RedactionMark>,
    },
    /// Remove the pending redaction mark at `index` within `page` (#445).
    /// Refused after nothing has been marked; before the confirmed save a
    /// removed mark leaves nothing behind in the file.
    DeleteRedaction { page: usize, index: usize },
    /// Marks on several pages as one step: a reviewed search (#594).
    AddRedactions {
        pages: Vec<(usize, Vec<RedactionMark>)>,
    },
    /// Set one AcroForm field's value (#446), addressed by the widget's
    /// stable `key`. The value's content travels with the op; the worker
    /// writes it into the live document through the staged pipeline, and
    /// the session's value map keeps the edit-side truth for undo/redo.
    SetFormField {
        page: usize,
        key: String,
        value: crate::pdf_forms::FormFieldValue,
    },
    /// Place the Detect Form Fields overlays (#446) at the end of `page`'s
    /// overlay list, one batch per detection run. The set undoes as one
    /// step.
    AddFormOverlays {
        page: usize,
        overlays: Vec<crate::pdf_forms::FormFieldOverlay>,
    },
    /// Replace the text of the flat-form overlay at `index` within `page`
    /// (#446).
    SetFormOverlayText {
        page: usize,
        index: usize,
        text: String,
    },
    /// Delete the flat-form overlay at `index` within `page` (#446).
    DeleteFormOverlay { page: usize, index: usize },
    /// A byte-level rewrite (#577) drawing on the pages at `indices`, which
    /// may be empty when no page content changes. Drawn markup on those
    /// pages becomes part of the content.
    Stamp { indices: Vec<usize> },
}

impl PdfEditOp {
    /// Map a zero-based page index from before this op to its position after
    /// applying the op to a document of `page_count` pages. Returns `None`
    /// when the page was deleted.
    pub fn map_page_index(&self, page: usize, page_count: usize) -> Option<usize> {
        match self {
            PdfEditOp::DeletePages { indices } => {
                let Ok(indices) = normalized(indices, page_count) else {
                    return Some(page);
                };
                if indices.binary_search(&page).is_ok() {
                    return None;
                }
                let ahead = indices.partition_point(|&i| i < page);
                Some(page - ahead)
            }
            PdfEditOp::MovePages { indices, to } => {
                let Ok(indices) = normalized(indices, page_count) else {
                    return Some(page);
                };
                if *to > page_count {
                    return Some(page);
                }
                let ahead = indices.partition_point(|&i| i < *to);
                let insert_at = to - ahead;
                if let Ok(pos) = indices.binary_search(&page) {
                    return Some(insert_at + pos);
                }
                let rest_idx = page - indices.partition_point(|&i| i < page);
                if rest_idx < insert_at {
                    Some(rest_idx)
                } else {
                    Some(rest_idx + indices.len())
                }
            }
            PdfEditOp::DuplicatePages { indices } => {
                let Ok(indices) = normalized(indices, page_count) else {
                    return Some(page);
                };
                let added = indices
                    .last()
                    .map_or(0, |&last| if page > last { indices.len() } else { 0 });
                Some(page + added)
            }
            PdfEditOp::ReversePages { indices } => Some(
                reversed_order(indices, page_count)
                    .ok()
                    .and_then(|order| order.iter().position(|&old| old == page))
                    .unwrap_or(page),
            ),
            PdfEditOp::InterleaveFromFile { count, reverse, .. } => Some(
                interleave_order(page_count, *count, *reverse)
                    .iter()
                    .position(|&old| old == page)
                    .unwrap_or(page),
            ),
            PdfEditOp::InsertBlankPage { at } => {
                if *at <= page_count && page >= *at {
                    Some(page + 1)
                } else {
                    Some(page)
                }
            }
            PdfEditOp::InsertPagesFromFile { at, count, .. } => {
                if *at <= page_count && page >= *at {
                    Some(page + count)
                } else {
                    Some(page)
                }
            }
            _ => Some(page),
        }
    }
}

/// One undo/redo snapshot of the whole logical document: the page list
/// plus the markup epoch. Markup annotations (#442) live only in the
/// worker's byte snapshots; the epoch is the session's honest memory that
/// they exist and changed, so page edits and markup edits share one
/// dirty flag and one undo/redo history.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct SessionState {
    pages: Vec<PdfPageEntry>,
    markup_epoch: u64,
    /// The AcroForm values the session has set (#446), keyed by the
    /// widget's stable key. The worker document holds the real values;
    /// this map is the session's honest memory that they changed, so
    /// form edits share the one dirty flag and one undo history.
    form_values: std::collections::BTreeMap<String, crate::pdf_forms::FormFieldValue>,
    form_epoch: u64,
}

/// The in-memory edit session: the logical page list, the saved baseline and
/// the undo/redo stacks. GPUI-free; the viewer drives it and the worker's
/// byte snapshots carry the heavy state.
#[derive(Clone, Debug, Default)]
pub struct PdfEditSession {
    state: SessionState,
    baseline: SessionState,
    undo_stack: Vec<SessionState>,
    redo_stack: Vec<SessionState>,
}

impl PdfEditSession {
    /// A fresh session over `entries` (as loaded or as restored from disk).
    pub fn new(entries: Vec<PdfPageEntry>) -> Self {
        Self {
            baseline: SessionState {
                pages: entries.clone(),
                markup_epoch: 0,
                form_values: Default::default(),
                form_epoch: 0,
            },
            state: SessionState {
                pages: entries,
                markup_epoch: 0,
                form_values: Default::default(),
                form_epoch: 0,
            },
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        }
    }

    /// A fresh session of `count` unrotated original pages.
    pub fn original(count: usize) -> Self {
        Self::new(
            (0..count)
                .map(|i| PdfPageEntry {
                    source: PdfPageSource::Original(i as u32),
                    rotation: Rotation::default(),
                    crop: None,
                    shapes: Vec::new(),
                    signatures: Vec::new(),
                    redactions: Vec::new(),
                    form_overlays: Vec::new(),
                })
                .collect(),
        )
    }

    /// The session's AcroForm value map (#446).
    pub fn form_values(
        &self,
    ) -> &std::collections::BTreeMap<String, crate::pdf_forms::FormFieldValue> {
        &self.state.form_values
    }

    /// The form-value epoch: bumped on every form edit so viewers can
    /// invalidate caches without diffing the map.
    pub fn form_epoch(&self) -> u64 {
        self.state.form_epoch
    }

    /// The logical page list, in document order.
    pub fn pages(&self) -> &[PdfPageEntry] {
        &self.state.pages
    }

    pub fn page_count(&self) -> usize {
        self.state.pages.len()
    }

    /// Whether the document differs from the saved baseline — page list
    /// *or* markup annotations (#442).
    pub fn is_dirty(&self) -> bool {
        self.state != self.baseline
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    /// Bake what is drawn on pages whose content is about to be rewritten.
    fn rewrite_pages(&mut self, indices: &[usize]) -> Result<(), String> {
        if self.state.pages.iter().any(|p| !p.redactions.is_empty()) {
            return Err("Apply or remove the redactions first".to_owned());
        }
        for &index in indices {
            let page = self
                .state
                .pages
                .get_mut(index)
                .ok_or_else(|| format!("Page {} is out of range", index + 1))?;
            page.shapes.clear();
            page.signatures.clear();
            page.form_overlays.clear();
        }
        self.state.markup_epoch += 1;
        Ok(())
    }

    fn crop_pages(
        &mut self,
        boxes: &[(usize, CropBox)],
        before: &[PdfPageEntry],
    ) -> Result<PdfEditOutcome, String> {
        let asked: Vec<usize> = boxes.iter().map(|&(i, _)| i).collect();
        let indices = normalized(&asked, self.state.pages.len())?;
        // Cropping re-frames the space marks are measured in.
        if indices
            .iter()
            .any(|&i| !self.state.pages[i].redactions.is_empty())
        {
            return Err("Apply or remove the redactions before cropping".to_owned());
        }
        if indices
            .iter()
            .any(|&i| !self.state.pages[i].form_overlays.is_empty())
        {
            return Err("Save the placed form fields before cropping".to_owned());
        }
        for &(i, bounds) in boxes {
            self.state.pages[i].crop = Some(bounds);
        }
        let changed = self.state.pages != before;
        Ok(PdfEditOutcome {
            changed,
            affected_at: changed.then_some(indices),
        })
    }

    /// Validate and apply `op`, recording an undo entry. Returns the
    /// outcome; a no-op leaves history and the dirty flag untouched.
    /// Append `marks` to one page; `false` when all were already there.
    fn add_redaction_marks(
        &mut self,
        page: usize,
        marks: &[RedactionMark],
    ) -> Result<bool, String> {
        self.markup_page_bounds(page)?;
        let mut next = self.state.pages[page].redactions.clone();
        for mark in marks {
            // The mark must survive a validation round trip: a hand-built
            // one off the page or below the minimum extent refuses here.
            if RedactionMark::new(mark.rect) != Some(*mark) {
                return Err("The redaction region is too small or off the page".to_owned());
            }
            if !next.contains(mark) {
                next.push(*mark);
            }
        }
        if next.len() > crate::pdf_redact::MAX_REDACTIONS_PER_PAGE {
            return Err("This page has too many redaction marks".to_owned());
        }
        let changed = next.len() != self.state.pages[page].redactions.len();
        self.state.pages[page].redactions = next;
        Ok(changed)
    }

    pub fn apply(&mut self, op: &PdfEditOp) -> Result<PdfEditOutcome, String> {
        let snapshot = self.state.clone();
        let outcome = match op {
            PdfEditOp::Stamp { indices } => {
                self.rewrite_pages(indices)?;
                PdfEditOutcome {
                    changed: true,
                    affected_at: None,
                }
            }
            PdfEditOp::NormalizePageSizes { indices } => {
                self.rewrite_pages(indices)?;
                for &index in indices {
                    self.state.pages[index].crop = None;
                }
                PdfEditOutcome {
                    changed: !indices.is_empty(),
                    affected_at: None,
                }
            }
            PdfEditOp::DuplicatePages { indices } => {
                let indices = normalized(indices, self.state.pages.len())?;
                let copies: Vec<_> = indices
                    .iter()
                    .map(|&i| self.state.pages[i].clone())
                    .collect();
                if copies.iter().any(|p| !p.redactions.is_empty()) {
                    return Err("Apply or remove the redactions first".to_owned());
                }
                let at = indices.last().map_or(0, |last| last + 1);
                let changed = !copies.is_empty();
                self.state.pages.splice(at..at, copies);
                PdfEditOutcome {
                    changed,
                    affected_at: None,
                }
            }
            PdfEditOp::ReversePages { indices } => {
                let order = reversed_order(indices, self.state.pages.len())?;
                self.state.pages = order.iter().map(|&i| self.state.pages[i].clone()).collect();
                PdfEditOutcome {
                    changed: order.iter().enumerate().any(|(at, &old)| at != old),
                    affected_at: None,
                }
            }
            PdfEditOp::InterleaveFromFile {
                path,
                count,
                reverse,
            } => {
                let mut all = self.state.pages.clone();
                all.extend((0..*count).map(|_| PdfPageEntry {
                    source: PdfPageSource::Imported { path: path.clone() },
                    rotation: Rotation::default(),
                    crop: None,
                    shapes: Vec::new(),
                    signatures: Vec::new(),
                    redactions: Vec::new(),
                    form_overlays: Vec::new(),
                }));
                let order = interleave_order(self.state.pages.len(), *count, *reverse);
                self.state.pages = order.iter().map(|&i| all[i].clone()).collect();
                PdfEditOutcome {
                    changed: *count > 0,
                    affected_at: None,
                }
            }
            PdfEditOp::CropPages { indices, bounds } => {
                let boxes: Vec<_> = indices.iter().map(|&i| (i, *bounds)).collect();
                self.crop_pages(&boxes, &snapshot.pages)?
            }
            PdfEditOp::AutoCropMargins { boxes } => self.crop_pages(boxes, &snapshot.pages)?,
            PdfEditOp::DeletePages { indices } => {
                let indices = normalized(indices, self.state.pages.len())?;
                if indices.len() == self.state.pages.len() {
                    return Err("A PDF must keep at least one page".to_owned());
                }
                let removed: std::collections::HashSet<usize> = indices.iter().copied().collect();
                self.state.pages = self
                    .state
                    .pages
                    .drain(..)
                    .enumerate()
                    .filter(|(i, _)| !removed.contains(i))
                    .map(|(_, entry)| entry)
                    .collect();
                PdfEditOutcome {
                    changed: true,
                    affected_at: None,
                }
            }
            PdfEditOp::MovePages { indices, to } => {
                let indices = normalized(indices, self.state.pages.len())?;
                if *to > self.state.pages.len() {
                    return Err(format!("Insertion position {} is out of range", to));
                }
                let selected: std::collections::HashSet<usize> = indices.iter().copied().collect();
                // The block lands before original page `to`; in the reduced
                // sequence (selected pages removed) that is `to` minus the
                // selected pages ahead of it.
                let ahead = indices.iter().filter(|&&i| i < *to).count();
                let insert_at = to - ahead;
                let mut moved = Vec::with_capacity(indices.len());
                let mut rest = Vec::with_capacity(self.state.pages.len() - indices.len());
                for (i, entry) in self.state.pages.drain(..).enumerate() {
                    if selected.contains(&i) {
                        moved.push(entry);
                    } else {
                        rest.push(entry);
                    }
                }
                rest.splice(insert_at..insert_at, moved.iter().cloned());
                self.state.pages = rest;
                let affected_at = (insert_at..insert_at + moved.len()).collect::<Vec<_>>();
                let changed = self.state.pages != snapshot.pages;
                PdfEditOutcome {
                    changed,
                    affected_at: changed.then_some(affected_at),
                }
            }
            PdfEditOp::RotatePages {
                indices,
                quarter_turns,
            } => {
                let indices = normalized(indices, self.state.pages.len())?;
                if quarter_turns.rem_euclid(4) == 0 {
                    return Ok(PdfEditOutcome {
                        changed: false,
                        affected_at: None,
                    });
                }
                for &i in &indices {
                    let entry = &mut self.state.pages[i];
                    entry.rotation = entry.rotation.apply_delta(*quarter_turns);
                    // Marks are in rendered-page space, so they turn with
                    // the page and keep covering the same content.
                    for mark in &mut entry.redactions {
                        *mark = mark.rotated(*quarter_turns);
                    }
                    for overlay in &mut entry.form_overlays {
                        overlay.turn(*quarter_turns);
                    }
                    for shape in &mut entry.shapes {
                        *shape = shape.turned(*quarter_turns);
                    }
                    for signature in &mut entry.signatures {
                        let (x, y, w, h) = signature.rect;
                        signature.rect = match quarter_turns.rem_euclid(4) {
                            1 => (1. - y - h, x, h, w),
                            2 => (1. - x - w, 1. - y - h, w, h),
                            3 => (y, 1. - x - w, h, w),
                            _ => (x, y, w, h),
                        };
                    }
                }
                PdfEditOutcome {
                    changed: true,
                    affected_at: Some(indices),
                }
            }
            PdfEditOp::InsertBlankPage { at } => {
                if *at > self.state.pages.len() {
                    return Err(format!("Insertion position {} is out of range", at));
                }
                self.state.pages.insert(
                    *at,
                    PdfPageEntry {
                        source: PdfPageSource::Blank,
                        rotation: Rotation::default(),
                        crop: None,
                        shapes: Vec::new(),
                        signatures: Vec::new(),
                        redactions: Vec::new(),
                        form_overlays: Vec::new(),
                    },
                );
                PdfEditOutcome {
                    changed: true,
                    affected_at: None,
                }
            }
            PdfEditOp::InsertPagesFromFile { at, count, .. } => {
                if *at > self.state.pages.len() {
                    return Err(format!("Insertion position {} is out of range", at));
                }
                if *count == 0 {
                    return Err("The chosen PDF has no pages".to_owned());
                }
                let entries = (0..*count)
                    .map(|_| PdfPageEntry {
                        source: PdfPageSource::Imported {
                            path: match op {
                                PdfEditOp::InsertPagesFromFile { path, .. } => path.clone(),
                                _ => unreachable!("matched arm"),
                            },
                        },
                        rotation: Rotation::default(),
                        crop: None,
                        shapes: Vec::new(),
                        signatures: Vec::new(),
                        redactions: Vec::new(),
                        form_overlays: Vec::new(),
                    })
                    .collect::<Vec<_>>();
                self.state.pages.splice(*at..*at, entries);
                PdfEditOutcome {
                    changed: true,
                    affected_at: None,
                }
            }
            // Markup edits (#442) never move the page list; they bump the
            // epoch so the dirty flag and the shared undo history notice.
            // The annotation content itself lives in the worker document.
            PdfEditOp::AddMarkup { page, contents, .. } => {
                self.markup_page_bounds(*page)?;
                // Text markup arrives with the selection's quads in the
                // worker request; a note may start empty — the icon is the
                // edit — but text is capped so a runaway paste can't bloat
                // the saved PDF.
                if contents.chars().count() > MAX_MARKUP_TEXT_CHARS {
                    return Err(format!(
                        "Note text is limited to {MAX_MARKUP_TEXT_CHARS} characters"
                    ));
                }
                self.state.markup_epoch = self.state.markup_epoch.wrapping_add(1);
                PdfEditOutcome {
                    changed: true,
                    affected_at: None,
                }
            }
            PdfEditOp::EditMarkupText { page, contents, .. } => {
                self.markup_page_bounds(*page)?;
                if contents.chars().count() > MAX_MARKUP_TEXT_CHARS {
                    return Err(format!(
                        "Note text is limited to {MAX_MARKUP_TEXT_CHARS} characters"
                    ));
                }
                self.state.markup_epoch = self.state.markup_epoch.wrapping_add(1);
                PdfEditOutcome {
                    changed: true,
                    affected_at: None,
                }
            }
            PdfEditOp::RecolorMarkup { page, .. } => {
                self.markup_page_bounds(*page)?;
                self.state.markup_epoch = self.state.markup_epoch.wrapping_add(1);
                PdfEditOutcome {
                    changed: true,
                    affected_at: None,
                }
            }
            PdfEditOp::DeleteMarkup { page, .. } => {
                self.markup_page_bounds(*page)?;
                self.state.markup_epoch = self.state.markup_epoch.wrapping_add(1);
                PdfEditOutcome {
                    changed: true,
                    affected_at: None,
                }
            }
            // Shape edits (#443) mutate the page entry's shape list, so
            // they share the markup epoch, the dirty flag and the history
            // with everything else — and ride page moves for free.
            PdfEditOp::AddShape { page, shape } => {
                self.shape_list_mut(*page)?;
                let shapes = &mut self.state.pages[*page].shapes;
                validate_shape(shapes.len(), shape)?;
                shapes.push(shape.clone());
                self.state.markup_epoch = self.state.markup_epoch.wrapping_add(1);
                PdfEditOutcome {
                    changed: true,
                    affected_at: None,
                }
            }
            PdfEditOp::EditShape { page, index, shape } => {
                self.shape_list_mut(*page)?;
                let shapes = &mut self.state.pages[*page].shapes;
                if *index >= shapes.len() {
                    return Err(format!("Shape {} is out of range", index + 1));
                }
                if shapes[*index] == *shape {
                    return Ok(PdfEditOutcome {
                        changed: false,
                        affected_at: None,
                    });
                }
                validate_shape(shapes.len() - 1, shape)?;
                shapes[*index] = shape.clone();
                self.state.markup_epoch = self.state.markup_epoch.wrapping_add(1);
                PdfEditOutcome {
                    changed: true,
                    affected_at: None,
                }
            }
            PdfEditOp::DeleteShape { page, index } => {
                self.shape_list_mut(*page)?;
                let shapes = &mut self.state.pages[*page].shapes;
                if *index >= shapes.len() {
                    return Err(format!("Shape {} is out of range", index + 1));
                }
                shapes.remove(*index);
                self.state.markup_epoch = self.state.markup_epoch.wrapping_add(1);
                PdfEditOutcome {
                    changed: true,
                    affected_at: None,
                }
            }
            // Signature edits (#444) mutate the page entry's signature
            // list and share the markup epoch, the dirty flag and the
            // history with everything else — shapes' story, one more cast.
            PdfEditOp::AddSignature { page, placement } => {
                self.signature_list_mut(*page)?;
                let list = &mut self.state.pages[*page].signatures;
                validate_signature(list.len(), placement)?;
                list.push(placement.clone());
                self.state.markup_epoch = self.state.markup_epoch.wrapping_add(1);
                PdfEditOutcome {
                    changed: true,
                    affected_at: None,
                }
            }
            PdfEditOp::EditSignature {
                page,
                index,
                placement,
            } => {
                self.signature_list_mut(*page)?;
                let list = &mut self.state.pages[*page].signatures;
                if *index >= list.len() {
                    return Err(format!("Signature {} is out of range", index + 1));
                }
                if list[*index] == *placement {
                    return Ok(PdfEditOutcome {
                        changed: false,
                        affected_at: None,
                    });
                }
                validate_signature(list.len() - 1, placement)?;
                list[*index] = placement.clone();
                self.state.markup_epoch = self.state.markup_epoch.wrapping_add(1);
                PdfEditOutcome {
                    changed: true,
                    affected_at: None,
                }
            }
            PdfEditOp::DeleteSignature { page, index } => {
                self.signature_list_mut(*page)?;
                let list = &mut self.state.pages[*page].signatures;
                if *index >= list.len() {
                    return Err(format!("Signature {} is out of range", index + 1));
                }
                list.remove(*index);
                self.state.markup_epoch = self.state.markup_epoch.wrapping_add(1);
                PdfEditOutcome {
                    changed: true,
                    affected_at: None,
                }
            }
            // Redaction marks (#445) share the baked-markup pipeline with
            // shapes and signatures: session-owned, undoable pre-save, one
            // markup epoch bump per change.
            PdfEditOp::AddRedaction { page, marks } => {
                let changed = self.add_redaction_marks(*page, marks)?;
                if changed {
                    self.state.markup_epoch = self.state.markup_epoch.wrapping_add(1);
                }
                PdfEditOutcome {
                    changed,
                    affected_at: None,
                }
            }
            PdfEditOp::AddRedactions { pages } => {
                let mut changed = false;
                for (page, marks) in pages {
                    match self.add_redaction_marks(*page, marks) {
                        Ok(added) => changed |= added,
                        Err(reason) => {
                            self.state = snapshot;
                            return Err(reason);
                        }
                    }
                }
                if changed {
                    self.state.markup_epoch = self.state.markup_epoch.wrapping_add(1);
                }
                PdfEditOutcome {
                    changed,
                    affected_at: None,
                }
            }
            PdfEditOp::DeleteRedaction { page, index } => {
                self.markup_page_bounds(*page)?;
                let list = &mut self.state.pages[*page].redactions;
                if *index >= list.len() {
                    return Err(format!("Redaction mark {} is out of range", index + 1));
                }
                list.remove(*index);
                self.state.markup_epoch = self.state.markup_epoch.wrapping_add(1);
                PdfEditOutcome {
                    changed: true,
                    affected_at: None,
                }
            }
            // Form filling (#446) shares the markup epoch and history like
            // every other non-structural edit: the value map is the
            // session-side truth, the worker document holds the field
            // values, and undo/redo restore both in lockstep.
            PdfEditOp::SetFormField { page, key, value } => {
                self.markup_page_bounds(*page)?;
                if key.is_empty() {
                    return Err("The form field has no identity".to_owned());
                }
                // A runaway paste cannot bloat the saved PDF either.
                if let crate::pdf_forms::FormFieldValue::Text(text) = value
                    && text.chars().count() > MAX_MARKUP_TEXT_CHARS
                {
                    return Err(format!(
                        "Form field text is limited to {MAX_MARKUP_TEXT_CHARS} characters"
                    ));
                }
                if self.state.form_values.get(key) == Some(value) {
                    return Ok(PdfEditOutcome {
                        changed: false,
                        affected_at: None,
                    });
                }
                // Radio kids are exclusive: forget the siblings' choices
                // so picking one again is a real change.
                if matches!(value, crate::pdf_forms::FormFieldValue::Checked(true))
                    && let Some((name, _)) = key.rsplit_once('#')
                {
                    self.state
                        .form_values
                        .retain(|other, _| other.rsplit_once('#').is_none_or(|(n, _)| n != name));
                }
                self.state.form_values.insert(key.clone(), value.clone());
                self.state.form_epoch = self.state.form_epoch.wrapping_add(1);
                PdfEditOutcome {
                    changed: true,
                    affected_at: None,
                }
            }
            PdfEditOp::AddFormOverlays { page, overlays } => {
                self.markup_page_bounds(*page)?;
                for overlay in overlays {
                    // The validation round trip refuses hand-built,
                    // degenerate or off-page boxes.
                    if crate::pdf_forms::FormFieldOverlay::new(overlay.rect)
                        .map(|valid| valid.rect == overlay.rect && valid.text == overlay.text)
                        != Some(true)
                    {
                        return Err(
                            "The form field overlay is too small or off the page".to_owned()
                        );
                    }
                }
                let list = &mut self.state.pages[*page].form_overlays;
                // Refuse before mutating: a rejected batch must leave the
                // page's list exactly as it was.
                let fresh = overlays
                    .iter()
                    .filter(|overlay| !list.contains(overlay))
                    .count();
                if list.len() + fresh > crate::pdf_forms::MAX_FORM_OVERLAYS_PER_PAGE {
                    return Err("This page has too many form field overlays".to_owned());
                }
                for overlay in overlays {
                    if !list.contains(overlay) {
                        list.push(overlay.clone());
                    }
                }
                let changed =
                    self.state.pages[*page].form_overlays != snapshot.pages[*page].form_overlays;
                if !changed {
                    return Ok(PdfEditOutcome {
                        changed: false,
                        affected_at: None,
                    });
                }
                self.state.form_epoch = self.state.form_epoch.wrapping_add(1);
                PdfEditOutcome {
                    changed: true,
                    affected_at: None,
                }
            }
            PdfEditOp::SetFormOverlayText { page, index, text } => {
                self.markup_page_bounds(*page)?;
                let list = &mut self.state.pages[*page].form_overlays;
                if *index >= list.len() {
                    return Err(format!("Form field overlay {} is out of range", index + 1));
                }
                if text.chars().count() > MAX_MARKUP_TEXT_CHARS {
                    return Err(format!(
                        "Form field text is limited to {MAX_MARKUP_TEXT_CHARS} characters"
                    ));
                }
                if list[*index].text == *text {
                    return Ok(PdfEditOutcome {
                        changed: false,
                        affected_at: None,
                    });
                }
                list[*index].text = text.clone();
                self.state.form_epoch = self.state.form_epoch.wrapping_add(1);
                PdfEditOutcome {
                    changed: true,
                    affected_at: None,
                }
            }
            PdfEditOp::DeleteFormOverlay { page, index } => {
                self.markup_page_bounds(*page)?;
                let list = &mut self.state.pages[*page].form_overlays;
                if *index >= list.len() {
                    return Err(format!("Form field overlay {} is out of range", index + 1));
                }
                list.remove(*index);
                self.state.form_epoch = self.state.form_epoch.wrapping_add(1);
                PdfEditOutcome {
                    changed: true,
                    affected_at: None,
                }
            }
        };
        if !outcome.changed {
            return Ok(outcome);
        }
        self.undo_stack.push(snapshot);
        if self.undo_stack.len() > MAX_HISTORY {
            self.undo_stack.remove(0);
        }
        self.redo_stack.clear();
        Ok(outcome)
    }

    /// Undo the most recent operation, restoring the exact page order,
    /// count, rotation and markup epoch it replaced. Returns false with
    /// nothing applied when the stack is empty.
    pub fn undo(&mut self) -> bool {
        let Some(previous) = self.undo_stack.pop() else {
            return false;
        };
        let current = std::mem::replace(&mut self.state, previous);
        self.redo_stack.push(current);
        true
    }

    /// Redo the most recently undone operation. Returns false with nothing
    /// applied when the redo stack is empty.
    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo_stack.pop() else {
            return false;
        };
        let current = std::mem::replace(&mut self.state, next);
        self.undo_stack.push(current);
        true
    }

    /// Failure recovery for an optimistic mutation whose worker operation
    /// never completed: restore the whole session — page list, baseline and
    /// both stacks — to `snapshot`, which the caller cloned before applying.
    /// Cloning is a few dozen bytes per page; correctness matters more than
    /// the copy.
    pub fn restore_snapshot(&mut self, snapshot: &PdfEditSession) {
        *self = snapshot.clone();
    }

    /// Restore the markup a reopened document carries on `page`: part of
    /// the saved state, so it neither dirties the session nor enters
    /// history.
    pub fn seed_markup(
        &mut self,
        page: usize,
        shapes: Vec<CanvasShape>,
        signatures: Vec<SignaturePlacement>,
    ) {
        for state in [&mut self.state, &mut self.baseline] {
            if let Some(entry) = state.pages.get_mut(page) {
                entry.shapes = shapes.clone();
                entry.signatures = signatures.clone();
            }
        }
    }

    /// Re-baseline after a successful save: the current page list and the
    /// markup epoch become the saved state. Undo history survives, so
    /// undoing past a save re-dirties the document.
    pub fn commit_saved(&mut self) {
        self.baseline = self.state.clone();
    }

    /// Replace the whole session (reload, revert to saved): the given page
    /// list becomes both current and baseline and all history clears.
    pub fn reset(&mut self, entries: Vec<PdfPageEntry>) {
        *self = Self::new(entries);
    }

    /// Bounds-check a markup op's page. Markup ops address annotations by
    /// `(page, index)`; the worker is the authority on the index (its
    /// annotation list never changes between lockstep mutations), so only
    /// the page is validated here.
    fn markup_page_bounds(&self, page: usize) -> Result<(), String> {
        if page < self.state.pages.len() {
            Ok(())
        } else {
            Err(format!("Page {} is out of range", page + 1))
        }
    }

    /// Bounds-check a shape op's page (#443). Shapes are session-owned
    /// (unlike worker-addressed annotations), so only the page is looked
    /// up here; the per-shape index is validated by the op arm.
    fn shape_list_mut(&mut self, page: usize) -> Result<(), String> {
        self.markup_page_bounds(page)
    }

    /// Bounds-check a signature op's page (#444); same story as shapes.
    fn signature_list_mut(&mut self, page: usize) -> Result<(), String> {
        self.markup_page_bounds(page)
    }
}

/// Shared shape validation (#443): the per-page cap and drawable
/// geometry, refused honestly before the session changes.
fn validate_shape(shapes_len: usize, shape: &CanvasShape) -> Result<(), String> {
    if shapes_len >= MAX_SHAPES_PER_PAGE {
        return Err("This page has too many shapes".to_owned());
    }
    if !shape.is_valid() {
        return Err("The shape is too small or off the page".to_owned());
    }
    Ok(())
}

/// Shared signature-placement validation (#444): the per-page cap and a
/// real on-page box, refused honestly before the session changes.
fn validate_signature(signatures_len: usize, placement: &SignaturePlacement) -> Result<(), String> {
    if signatures_len >= MAX_SIGNATURES_PER_PAGE {
        return Err("This page has too many signatures".to_owned());
    }
    if crate::pdf_signature::SignaturePlacement::new(placement.signature_id.clone(), placement.rect)
        .is_none()
    {
        return Err("The signature box is too small or off the page".to_owned());
    }
    Ok(())
}

/// Sort, deduplicate and bounds-check operation indices.
fn normalized(indices: &[usize], len: usize) -> Result<Vec<usize>, String> {
    if indices.is_empty() {
        return Err("No pages selected".to_owned());
    }
    let mut sorted = indices.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    if let Some(&last) = sorted.last()
        && last >= len
    {
        return Err(format!("Page {} is out of range", last + 1));
    }
    Ok(sorted)
}

/// The Thumbnail rail's multi-selection: Explorer semantics over page
/// indices — plain click replaces and re-anchors, ⌘-click toggles with a
/// fixed anchor, ⇧-click extends the anchored range, ⌘A selects all.
#[derive(Clone, Debug, Default)]
pub struct PageSelection {
    selected: std::collections::BTreeSet<usize>,
    /// Fixed start of shift-extended ranges; set by plain and ⌘ presses,
    /// never moved by extend transitions.
    anchor: Option<usize>,
    /// The row keyboard movement and insert-after positions act on.
    primary: Option<usize>,
}

impl PageSelection {
    /// Replace the selection with the single page `index`, re-anchoring.
    pub fn select_single(&mut self, index: usize, len: usize) {
        if index >= len {
            return;
        }
        self.selected = std::collections::BTreeSet::from([index]);
        self.anchor = Some(index);
        self.primary = Some(index);
    }

    /// ⌘-press: flip `index` without navigating. The anchor stays fixed;
    /// the primary moves to the pressed page when it becomes selected.
    pub fn toggle(&mut self, index: usize, len: usize) {
        if index >= len {
            return;
        }
        if !self.selected.remove(&index) {
            self.selected.insert(index);
            self.primary = Some(index);
            if self.anchor.is_none() {
                self.anchor = Some(index);
            }
            return;
        }
        if self.primary == Some(index) {
            self.primary = self.selected.last().copied().or(self.anchor);
        }
        if self.selected.is_empty() {
            self.anchor = None;
        }
    }

    /// ⇧-press: select the inclusive range from the fixed anchor through
    /// `index`, recomputing from the original anchor on shrinking or
    /// reversing presses. With no anchor yet, falls back to a single select.
    pub fn extend_to(&mut self, index: usize, len: usize) {
        let Some(anchor) = self.anchor else {
            self.select_single(index, len);
            return;
        };
        if anchor >= len || index >= len {
            return;
        }
        let (lo, hi) = if anchor <= index {
            (anchor, index)
        } else {
            (index, anchor)
        };
        self.selected = (lo..=hi).collect();
        self.primary = Some(index);
    }

    /// ⇧-arrow: move the primary `delta` rows and extend the anchored range
    /// to it, clamped at both edges.
    pub fn extend_step(&mut self, delta: isize, len: usize) {
        let Some(primary) = self.primary else {
            if len > 0 {
                self.select_single(0, len);
            }
            return;
        };
        let next = (primary as isize + delta).clamp(0, len as isize - 1) as usize;
        self.extend_to(next, len);
    }

    /// ⌘A: select every page, keeping the primary when it survives.
    pub fn select_all(&mut self, len: usize) {
        if len == 0 {
            return;
        }
        self.selected = (0..len).collect();
        self.anchor = Some(0);
        self.primary = self.primary.filter(|&p| p < len).or(Some(0));
    }

    /// Clear everything (document reload).
    pub fn clear(&mut self) {
        self.selected.clear();
        self.anchor = None;
        self.primary = None;
    }

    /// Prune out-of-range pages after a structural edit, repairing the
    /// primary to the last surviving row and the anchor to the primary.
    pub fn retain_len(&mut self, len: usize) {
        self.selected.retain(|&i| i < len);
        if self.primary.is_some_and(|p| p >= len) {
            self.primary = self.selected.last().copied();
        }
        if self.anchor.is_some_and(|a| a >= len) {
            self.anchor = self.primary;
        }
    }

    /// Remap every selected, anchor and primary index through `map` after
    /// the pages they point at moved (drag reorder keeps the selection on
    /// the moved pages). Indices whose mapping vanished drop out of the
    /// selection.
    pub fn remap(&mut self, map: &dyn Fn(usize) -> Option<usize>) {
        let remapped: std::collections::BTreeSet<usize> =
            self.selected.iter().filter_map(|&i| map(i)).collect();
        self.selected = remapped;
        let remap = |p: &mut Option<usize>| {
            *p = p.and_then(|i| map(i));
        };
        remap(&mut self.primary);
        remap(&mut self.anchor);
    }

    pub fn contains(&self, index: usize) -> bool {
        self.selected.contains(&index)
    }

    pub fn is_empty(&self) -> bool {
        self.selected.is_empty()
    }

    pub fn len(&self) -> usize {
        self.selected.len()
    }

    /// The page keyboard movement and inserts act on.
    pub fn primary(&self) -> Option<usize> {
        self.primary
    }

    /// The selection in ascending page order.
    pub fn selected(&self) -> Vec<usize> {
        self.selected.iter().copied().collect()
    }
}

/// Which pages a page command acts on: the rail selection when non-empty,
/// otherwise the page being viewed.
pub fn targets_or_current(selection: &[usize], current: usize) -> Vec<usize> {
    if selection.is_empty() {
        vec![current]
    } else {
        selection.to_vec()
    }
}

/// The drop boundary for a rail drag: the pointer at `content_y` over rows
/// of `row_height` inserts before the rounded row, clamped to `0..=len`
/// (`len` = drop after the last row).
pub fn drop_index(content_y: f64, row_height: f64, len: usize) -> usize {
    if row_height <= 0.0 {
        return 0;
    }
    ((content_y / row_height).round() as isize).clamp(0, len as isize) as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(count: usize) -> PdfEditSession {
        PdfEditSession::original(count)
    }

    fn rotations(s: &PdfEditSession) -> Vec<u8> {
        s.pages().iter().map(|p| p.rotation.quarters()).collect()
    }

    fn sources(s: &PdfEditSession) -> Vec<u32> {
        s.pages()
            .iter()
            .map(|p| match p.source {
                PdfPageSource::Original(i) => i,
                _ => panic!("expected original page"),
            })
            .collect()
    }

    #[test]
    fn delete_removes_pages_and_redirties_until_saved() {
        let mut s = session(4);
        let outcome = s
            .apply(&PdfEditOp::DeletePages {
                indices: vec![1, 3],
            })
            .unwrap();
        assert!(outcome.changed);
        assert_eq!(sources(&s), vec![0, 2]);
        assert!(s.is_dirty());
        assert!(s.can_undo());
        assert!(!s.can_redo());

        s.commit_saved();
        assert!(!s.is_dirty(), "save re-baselines");
        // Undo past the save re-dirties.
        assert!(s.undo());
        assert_eq!(sources(&s), vec![0, 1, 2, 3]);
        assert!(s.is_dirty());
    }

    #[test]
    fn deleting_every_page_is_refused_and_leaves_the_session_untouched() {
        let mut s = session(2);
        assert_eq!(
            s.apply(&PdfEditOp::DeletePages {
                indices: vec![0, 1]
            }),
            Err("A PDF must keep at least one page".to_owned())
        );
        assert_eq!(s.page_count(), 2);
        assert!(!s.is_dirty());
        assert!(!s.can_undo());
    }

    #[test]
    fn undo_and_redo_restore_exact_order_count_and_rotation() {
        let mut s = session(5);
        s.apply(&PdfEditOp::RotatePages {
            indices: vec![1],
            quarter_turns: 1,
        })
        .unwrap();
        // Move original page 0 before original page 4.
        s.apply(&PdfEditOp::MovePages {
            indices: vec![0],
            to: 4,
        })
        .unwrap();
        assert_eq!(sources(&s), vec![1, 2, 3, 0, 4]);
        s.apply(&PdfEditOp::DeletePages { indices: vec![2] })
            .unwrap();
        assert_eq!(sources(&s), vec![1, 2, 0, 4]);
        assert_eq!(rotations(&s), vec![1, 0, 0, 0]);

        assert!(s.undo());
        assert_eq!(sources(&s), vec![1, 2, 3, 0, 4]);
        assert_eq!(rotations(&s), vec![1, 0, 0, 0, 0]);
        assert!(s.can_redo());

        assert!(s.undo());
        assert_eq!(sources(&s), vec![0, 1, 2, 3, 4]);
        assert_eq!(rotations(&s), vec![0, 1, 0, 0, 0]);
        assert!(s.undo());
        assert_eq!(rotations(&s), vec![0, 0, 0, 0, 0]);
        assert_eq!(sources(&s), vec![0, 1, 2, 3, 4]);
        assert!(!s.can_undo());
        assert!(!s.is_dirty());

        assert!(s.redo());
        assert_eq!(rotations(&s), vec![0, 1, 0, 0, 0]);
        assert!(s.redo());
        assert_eq!(sources(&s), vec![1, 2, 3, 0, 4]);
        assert!(s.redo());
        assert_eq!(sources(&s), vec![1, 2, 0, 4]);
        assert!(!s.can_redo());
    }

    #[test]
    fn move_pages_supports_forward_backward_and_noop_detection() {
        let mut s = session(5);
        // Move page 0 after page 3.
        let outcome = s
            .apply(&PdfEditOp::MovePages {
                indices: vec![0],
                to: 4,
            })
            .unwrap();
        assert!(outcome.changed);
        assert_eq!(outcome.affected_at, Some(vec![3]));
        assert_eq!(sources(&s), vec![1, 2, 3, 0, 4]);

        // Move a block backward: 0 and 4 back to the front.
        let mut s = session(5);
        s.apply(&PdfEditOp::MovePages {
            indices: vec![0, 4],
            to: 0,
        })
        .unwrap();
        assert_eq!(sources(&s), vec![0, 4, 1, 2, 3]);

        // A reorder that reproduces the current order is a no-op.
        let mut s = session(4);
        let outcome = s
            .apply(&PdfEditOp::MovePages {
                indices: vec![2],
                to: 2,
            })
            .unwrap();
        assert!(!outcome.changed);
        assert_eq!(outcome.affected_at, None);
        assert!(!s.can_undo(), "no undo entry for a no-op");
        assert!(!s.is_dirty());
    }

    #[test]
    fn move_pages_into_the_moved_block_is_honest_about_the_result() {
        // Dropping "before page 2" where page 2 is inside the dragged block
        // lands the block at the nearest legal boundary.
        let mut s = session(4);
        s.apply(&PdfEditOp::MovePages {
            indices: vec![1, 2],
            to: 2,
        })
        .unwrap();
        assert_eq!(sources(&s), vec![0, 1, 2, 3], "block stays put");
    }

    #[test]
    fn rotate_wraps_in_quarter_turns_both_directions() {
        let mut s = session(3);
        s.apply(&PdfEditOp::RotatePages {
            indices: vec![1],
            quarter_turns: 1,
        })
        .unwrap();
        assert_eq!(rotations(&s), vec![0, 1, 0]);
        s.apply(&PdfEditOp::RotatePages {
            indices: vec![1],
            quarter_turns: 1,
        })
        .unwrap();
        s.apply(&PdfEditOp::RotatePages {
            indices: vec![1],
            quarter_turns: -1,
        })
        .unwrap();
        assert_eq!(rotations(&s), vec![0, 1, 0]);
        // Three more right turns wrap past 4.
        for _ in 0..3 {
            s.apply(&PdfEditOp::RotatePages {
                indices: vec![1],
                quarter_turns: 1,
            })
            .unwrap();
        }
        assert_eq!(rotations(&s), vec![0, 0, 0]);
        assert!(
            !s.is_dirty(),
            "wrapping back to the intrinsic rotation is clean"
        );
        // A zero-mod-4 delta is a no-op.
        let outcome = s
            .apply(&PdfEditOp::RotatePages {
                indices: vec![0],
                quarter_turns: 4,
            })
            .unwrap();
        assert!(!outcome.changed);
    }

    #[test]
    fn insert_blank_and_insert_from_file_extend_and_undo_exactly() {
        let mut s = session(2);
        s.apply(&PdfEditOp::InsertBlankPage { at: 1 }).unwrap();
        assert_eq!(s.page_count(), 3);
        assert!(matches!(
            s.pages()[1].source,
            PdfPageSource::Blank | PdfPageSource::Original(_)
        ));
        let blank_at = 1;
        assert!(
            matches!(s.pages()[blank_at].source, PdfPageSource::Blank),
            "the inserted page is blank"
        );
        s.apply(&PdfEditOp::InsertPagesFromFile {
            at: s.page_count(),
            count: 2,
            path: PathBuf::from("/tmp/other.pdf"),
        })
        .unwrap();
        assert_eq!(s.page_count(), 5);
        assert!(matches!(
            s.pages()[3].source,
            PdfPageSource::Imported { .. }
        ));
        assert!(matches!(
            s.pages()[4].source,
            PdfPageSource::Imported { .. }
        ));

        assert!(s.undo());
        assert_eq!(s.page_count(), 3);
        assert!(s.undo());
        assert_eq!(s.page_count(), 2);
        assert!(!s.is_dirty());
    }

    #[test]
    fn restoring_a_snapshot_recovers_a_failed_operation_wholesale() {
        let mut s = session(3);
        s.apply(&PdfEditOp::RotatePages {
            indices: vec![0],
            quarter_turns: 1,
        })
        .unwrap();
        s.undo();
        let before = s.clone();
        // Simulate a mutation the worker rejected after the session applied
        // it optimistically.
        s.apply(&PdfEditOp::DeletePages { indices: vec![1] })
            .unwrap();
        s.restore_snapshot(&before);
        assert_eq!(sources(&s), vec![0, 1, 2]);
        assert!(!s.is_dirty(), "the failed op leaves no trace");
        assert!(s.can_redo(), "the pending undo survives the failure");
        assert!(!s.can_undo());
    }

    #[test]
    fn history_is_bounded_and_undo_reaches_across_the_cap() {
        let mut s = session(10);
        for i in 0..(MAX_HISTORY + 4) {
            s.apply(&PdfEditOp::RotatePages {
                indices: vec![i % 10],
                quarter_turns: 1,
            })
            .unwrap();
        }
        assert!(s.undo_stack.len() <= MAX_HISTORY);
        // The oldest entries were evicted; undo still works and lands on a
        // real snapshot, not the pre-session state.
        assert!(s.undo());
        assert_eq!(s.undo_stack.len(), MAX_HISTORY - 1);
    }

    #[test]
    fn normalized_indices_reject_empty_and_out_of_range() {
        let mut s = session(3);
        assert_eq!(
            s.apply(&PdfEditOp::DeletePages { indices: vec![] }),
            Err("No pages selected".to_owned())
        );
        assert_eq!(
            s.apply(&PdfEditOp::RotatePages {
                indices: vec![3],
                quarter_turns: 1,
            }),
            Err("Page 4 is out of range".to_owned())
        );
        // Duplicates collapse: deleting [1, 1, 2] deletes pages 1 and 2.
        s.apply(&PdfEditOp::DeletePages {
            indices: vec![1, 1, 2],
        })
        .unwrap();
        assert_eq!(s.page_count(), 1);
    }

    #[test]
    fn reset_replaces_everything_and_clears_history() {
        let mut s = session(3);
        s.apply(&PdfEditOp::DeletePages { indices: vec![0] })
            .unwrap();
        s.reset(PdfEditSession::original(5).pages().to_vec());
        assert_eq!(s.page_count(), 5);
        assert!(!s.is_dirty());
        assert!(!s.can_undo() && !s.can_redo());
    }

    // --- PageSelection: Explorer semantics over indices ---

    #[test]
    fn selection_single_toggle_and_extend_mirror_the_explorer_model() {
        let len = 5;
        let mut sel = PageSelection::default();
        sel.select_single(1, len);
        assert_eq!(sel.selected(), vec![1]);
        assert_eq!(sel.primary(), Some(1));

        sel.toggle(3, len);
        assert_eq!(sel.selected(), vec![1, 3]);
        assert_eq!(sel.primary(), Some(3));
        // Toggle off moves the primary to the last remaining row.
        sel.toggle(3, len);
        assert_eq!(sel.selected(), vec![1]);
        assert_eq!(sel.primary(), Some(1));

        // Extend covers forward and recomputes on reverse.
        sel.extend_to(4, len);
        assert_eq!(sel.selected(), vec![1, 2, 3, 4]);
        sel.extend_to(0, len);
        assert_eq!(sel.selected(), vec![0, 1]);

        // Off-list presses are never selected.
        sel.select_single(9, len);
        assert_eq!(sel.selected(), vec![0, 1]);
        sel.toggle(9, len);
        assert_eq!(sel.selected(), vec![0, 1]);
    }

    #[test]
    fn selection_extend_step_and_select_all() {
        let mut sel = PageSelection::default();
        sel.select_single(0, 3);
        sel.extend_step(1, 3);
        assert_eq!(sel.selected(), vec![0, 1]);
        sel.extend_step(5, 3);
        assert_eq!(sel.selected(), vec![0, 1, 2]);
        sel.extend_step(-9, 3);
        assert_eq!(sel.selected(), vec![0]);
        // No primary starts at the first row.
        let mut sel = PageSelection::default();
        sel.extend_step(1, 3);
        assert_eq!(sel.selected(), vec![0]);
        // ⌘A keeps the primary, otherwise anchors at 0.
        let mut sel = PageSelection::default();
        sel.select_single(2, 3);
        sel.select_all(3);
        assert_eq!(sel.selected(), vec![0, 1, 2]);
        assert_eq!(sel.primary(), Some(2));
    }

    #[test]
    fn selection_retain_and_remap_follow_structural_edits() {
        let mut sel = PageSelection::default();
        sel.select_single(1, 5);
        sel.extend_to(4, 5);
        sel.retain_len(3);
        assert_eq!(sel.selected(), vec![1, 2]);
        assert_eq!(sel.primary(), Some(2), "primary falls to the last survivor");
        // The anchor row itself survived, so it stays put.
        assert_eq!(sel.anchor, Some(1));

        // Remap follows moved pages; dropped mappings prune.
        let mut sel = PageSelection::default();
        sel.select_single(1, 4);
        sel.toggle(3, 4);
        sel.remap(&|i| match i {
            1 => Some(2),
            3 => Some(0),
            _ => None,
        });
        assert_eq!(sel.selected(), vec![0, 2]);
        assert_eq!(
            sel.primary(),
            Some(0),
            "the primary follows its own mapping"
        );
    }

    #[test]
    fn targets_fall_back_to_the_current_page() {
        assert_eq!(targets_or_current(&[], 2), vec![2]);
        assert_eq!(targets_or_current(&[1, 3], 2), vec![1, 3]);
    }

    #[test]
    fn drop_index_rounds_between_rows_and_clamps() {
        let row_h = 140.0;
        assert_eq!(drop_index(0.0, row_h, 5), 0);
        assert_eq!(drop_index(100.0, row_h, 5), 1, "bottom half of row 0");
        assert_eq!(drop_index(60.0, row_h, 5), 0, "top half of row 0");
        assert_eq!(drop_index(1000.0, row_h, 5), 5, "past the end");
        assert_eq!(drop_index(-50.0, row_h, 5), 0);
        assert_eq!(drop_index(10.0, 0.0, 5), 0, "degenerate row height");
    }

    #[test]
    fn page_edit_blocker_explains_each_refusal() {
        assert_eq!(page_edit_blocker(false, true), None);
        assert_eq!(page_edit_blocker(true, true), Some(PROTECTED_EDIT_BLOCKER));
        assert!(page_edit_blocker(false, false).is_some());
    }

    #[test]
    fn rotation_offsets_wrap_and_order() {
        assert_eq!(Rotation::from_quarters(-1), Rotation(3));
        assert_eq!(Rotation::from_quarters(5).quarters(), 1);
        assert_eq!(Rotation::default().apply_delta(2), Rotation(2));
        assert_eq!(Rotation(3).apply_delta(1), Rotation(0));
    }
}

#[test]
fn crop_current_page_round_trips_through_history_and_saved_baseline() {
    let mut session = PdfEditSession::original(2);
    let bounds = CropBox::new((10., 20., 500.5, 700.)).unwrap();
    let op = PdfEditOp::CropPages {
        indices: vec![1],
        bounds,
    };
    assert!(session.apply(&op).unwrap().changed);
    assert!(session.is_dirty());
    assert_eq!(session.pages()[0].crop, None);
    assert_eq!(
        session.pages()[1].crop.unwrap().points(),
        (10., 20., 500.5, 700.)
    );
    session.commit_saved();
    assert!(session.undo());
    assert!(session.is_dirty());
    assert_eq!(session.pages()[1].crop, None);
    assert!(session.redo());
    assert!(!session.is_dirty());
    assert!(!session.apply(&op).unwrap().changed);
}

#[test]
fn crop_all_is_one_step_and_clips_to_each_media_box() {
    let mut session = PdfEditSession::original(3);
    let bounds = CropBox::new((-20., 10., 500., 700.)).unwrap();
    let op = PdfEditOp::CropPages {
        indices: (0..3).collect(),
        bounds,
    };
    session.apply(&op).unwrap();
    assert!(session.pages().iter().all(|p| p.crop == Some(bounds)));
    assert!(session.undo());
    assert!(!session.can_undo() && !session.is_dirty());
    let media = CropBox::new((0., 0., 400., 800.)).unwrap();
    assert_eq!(
        bounds.clipped(media).unwrap().points(),
        (0., 10., 400., 700.)
    );
    assert!(
        bounds
            .clipped(CropBox::new((500., 0., 600., 800.)).unwrap())
            .is_none()
    );
    assert!(CropBox::new((0., 0., f64::NAN, 10.)).is_none());
}

#[test]
fn crop_drag_clamps_and_resizes_on_rotated_offset_page() {
    let visible = CropBox::new((10., 20., 410., 820.)).unwrap();
    let mut selection = CropSelection::default();
    selection.press((0.75, 0.5), (0.01, 0.01));
    selection.drag((-0.1, 0.25));
    assert_eq!(
        selection.bounds(visible, 1).points(),
        (110., 20., 210., 620.)
    );
    selection.press((0.749, 0.251), (0.01, 0.01));
    selection.drag((1., 0.));
    assert_eq!(
        selection.bounds(visible, 1).points(),
        (10., 20., 210., 820.)
    );
    assert_eq!(
        selection.bounds(visible, 0).points(),
        (10., 420., 410., 820.)
    );
}

// --- Markup ops (#442): page edits and annotations share one history ---

#[cfg(test)]
fn add_note(page: usize) -> PdfEditOp {
    PdfEditOp::AddMarkup {
        page,
        kind: MarkupKind::Note,
        color: crate::pdf_markup::DEFAULT_COLOR,
        contents: "Check this clause".into(),
        author: Some("Gerson".into()),
    }
}

#[test]
fn add_note_dirties_and_undoes_without_touching_the_page_list() {
    let mut s = PdfEditSession::original(2);
    let outcome = s.apply(&add_note(0)).unwrap();
    assert!(outcome.changed);
    assert_eq!(outcome.affected_at, None, "the page list never moved");
    assert_eq!(s.page_count(), 2);
    assert!(s.is_dirty());
    assert!(s.can_undo());

    assert!(s.undo());
    assert!(!s.is_dirty(), "undo clears the markup edit");
    assert!(!s.can_undo() && s.can_redo());
    assert!(s.redo());
    assert!(s.is_dirty());
}

#[test]
fn markup_and_page_edits_interleave_in_one_history() {
    let mut s = PdfEditSession::original(2);
    s.apply(&PdfEditOp::RotatePages {
        indices: vec![0],
        quarter_turns: 1,
    })
    .unwrap();
    s.apply(&add_note(1)).unwrap();
    s.commit_saved();
    assert!(!s.is_dirty());
    // Undoing the markup edit past the save re-dirties.
    assert!(s.undo());
    assert!(s.is_dirty());
    // Undo the rotation too: every pre-save state differs from the saved
    // baseline (rotate + note), so the tab stays dirty — exactly the
    // "undo past a save re-dirties" contract.
    assert!(s.undo());
    assert!(s.is_dirty());
    assert!(!s.can_undo());
    assert!(s.redo() && s.redo());
    assert!(
        !s.is_dirty(),
        "redoing everything returns to the saved baseline"
    );
}

#[test]
fn editing_and_recoloring_and_deleting_markups_all_count_as_edits() {
    let mut s = PdfEditSession::original(3);
    s.apply(&add_note(0)).unwrap();
    let base_epoch_dirty = s.is_dirty();
    assert!(base_epoch_dirty);

    let edit = PdfEditOp::EditMarkupText {
        page: 0,
        index: 0,
        contents: "Revised text".into(),
    };
    assert!(s.apply(&edit).unwrap().changed);
    assert!(s.can_undo());

    let recolor = PdfEditOp::RecolorMarkup {
        page: 0,
        index: 0,
        color: crate::pdf_markup::PALETTE[2],
    };
    assert!(s.apply(&recolor).unwrap().changed);

    let delete = PdfEditOp::DeleteMarkup { page: 0, index: 0 };
    assert!(s.apply(&delete).unwrap().changed);
    // Four stacked edits (note, edit, recolor, delete): four undos return
    // to the clean baseline.
    for _ in 0..4 {
        assert!(s.undo());
    }
    assert!(!s.can_undo());
    assert!(!s.is_dirty());
}

#[test]
fn markup_ops_refuse_out_of_range_pages_and_oversized_text() {
    let mut s = PdfEditSession::original(2);
    assert_eq!(
        s.apply(&add_note(2)),
        Err("Page 3 is out of range".to_owned())
    );
    assert_eq!(
        s.apply(&PdfEditOp::EditMarkupText {
            page: 9,
            index: 0,
            contents: "x".into(),
        }),
        Err("Page 10 is out of range".to_owned())
    );
    let long: String = "a".repeat(MAX_MARKUP_TEXT_CHARS + 1);
    let oversized = PdfEditOp::AddMarkup {
        page: 0,
        kind: MarkupKind::Note,
        color: crate::pdf_markup::DEFAULT_COLOR,
        contents: long,
        author: None,
    };
    assert!(s.apply(&oversized).is_err());
    assert!(!s.is_dirty(), "refused ops leave no trace");
    assert!(!s.can_undo());
}

#[test]
fn restoring_a_snapshot_rolls_back_markup_edits_wholesale() {
    let mut s = PdfEditSession::original(2);
    let before = s.clone();
    s.apply(&add_note(0)).unwrap();
    assert!(s.is_dirty());
    s.restore_snapshot(&before);
    assert!(!s.is_dirty());
    assert!(!s.can_undo());
}

// --- Canvas shape ops (#443): shapes share the markup epoch and history ---

#[cfg(test)]
fn test_rect() -> crate::pdf_markup::CanvasShape {
    crate::pdf_markup::CanvasShape {
        kind: crate::pdf_markup::ShapeKind::Rectangle,
        color: crate::pdf_markup::DEFAULT_COLOR,
        geometry: crate::pdf_markup::ShapeGeometry::Corners {
            from: (0.1, 0.2),
            to: (0.4, 0.5),
        },
        style: Default::default(),
        text: Default::default(),
    }
}

#[cfg(test)]
fn test_ink() -> crate::pdf_markup::CanvasShape {
    crate::pdf_markup::CanvasShape {
        kind: crate::pdf_markup::ShapeKind::Ink,
        color: crate::pdf_markup::PALETTE[2],
        geometry: crate::pdf_markup::ShapeGeometry::Ink {
            points: vec![(0.1, 0.1), (0.3, 0.3), (0.5, 0.2)],
        },
        style: Default::default(),
        text: Default::default(),
    }
}

#[test]
fn shape_add_edit_and_delete_dirty_undo_and_redo() {
    let mut s = PdfEditSession::original(2);
    assert!(
        s.apply(&PdfEditOp::AddShape {
            page: 0,
            shape: test_rect(),
        })
        .unwrap()
        .changed
    );
    assert_eq!(s.pages()[0].shapes, vec![test_rect()]);
    assert!(s.is_dirty());
    assert!(s.can_undo());

    // Moving the shape through EditShape replaces its geometry.
    let moved = s.pages()[0].shapes[0].moved(0.1, 0.0);
    assert!(
        s.apply(&PdfEditOp::EditShape {
            page: 0,
            index: 0,
            shape: moved.clone(),
        })
        .unwrap()
        .changed
    );
    assert_eq!(s.pages()[0].shapes[0], moved);

    // Deleting removes it; the page list never moved.
    assert!(
        s.apply(&PdfEditOp::DeleteShape { page: 0, index: 0 })
            .unwrap()
            .changed
    );
    assert!(s.pages()[0].shapes.is_empty());
    assert_eq!(s.page_count(), 2);

    // Three stacked edits: three undos return to the clean baseline.
    for _ in 0..3 {
        assert!(s.undo());
    }
    assert!(!s.is_dirty() && !s.can_undo());
    assert!(s.pages()[0].shapes.is_empty());
    // And three redos restore the full sequence.
    for _ in 0..3 {
        assert!(s.redo());
    }
    assert!(s.pages()[0].shapes.is_empty(), "the shape was deleted last");
}

#[test]
fn shapes_ride_page_edits_and_die_with_their_page() {
    let mut s = PdfEditSession::original(3);
    s.apply(&PdfEditOp::AddShape {
        page: 1,
        shape: test_ink(),
    })
    .unwrap();
    // Move original page 1 to the front: its ink rides along.
    s.apply(&PdfEditOp::MovePages {
        indices: vec![1],
        to: 0,
    })
    .unwrap();
    assert_eq!(s.pages()[0].shapes, vec![test_ink()]);
    assert!(s.pages()[1].shapes.is_empty());

    // Deleting the shape's page deletes the shape with it.
    s.apply(&PdfEditOp::DeletePages { indices: vec![0] })
        .unwrap();
    assert!(s.pages().iter().all(|p| p.shapes.is_empty()));
    // Undo restores the page and its shape together.
    assert!(s.undo());
    assert_eq!(s.pages()[0].shapes, vec![test_ink()]);
}

// --- Redaction marks (#445): pending, undoable, riding the pages ---

#[cfg(test)]
fn redaction_mark(rect: (f64, f64, f64, f64)) -> crate::pdf_redact::RedactionMark {
    crate::pdf_redact::RedactionMark::new(rect).expect("test rect is valid")
}

#[test]
fn redaction_add_delete_undo_and_validation() {
    let mut s = PdfEditSession::original(2);
    // A well-formed region marks the page and dirties the session.
    assert!(
        s.apply(&PdfEditOp::AddRedaction {
            page: 0,
            marks: vec![redaction_mark((0.1, 0.1, 0.4, 0.2))],
        })
        .unwrap()
        .changed
    );
    assert_eq!(s.pages()[0].redactions.len(), 1);
    assert!(s.is_dirty() && s.can_undo());
    assert_eq!(
        s.pages()[0].redactions[0].rect,
        (0.1, 0.1, 0.4, 0.2),
        "the mark carries the normalized rect verbatim"
    );

    // Re-marking the exact same region is a no-op: no history entry.
    assert!(
        !s.apply(&PdfEditOp::AddRedaction {
            page: 0,
            marks: vec![redaction_mark((0.1, 0.1, 0.4, 0.2))],
        })
        .unwrap()
        .changed
    );

    // Degenerate, too-small and non-finite marks refuse without trace:
    // the validation round trip catches hand-built marks.
    for bad in [
        (0.1, 0.1, 0.0, 0.2),
        (0.1, 0.1, 0.001, 0.2),
        (0.1, f64::NAN, 0.2, 0.2),
    ] {
        let bogus = crate::pdf_redact::RedactionMark { rect: bad };
        assert!(
            s.apply(&PdfEditOp::AddRedaction {
                page: 0,
                marks: vec![bogus],
            })
            .is_err(),
            "{bad:?} must refuse"
        );
    }
    assert!(!s.can_redo());

    // Out-of-range pages refuse.
    assert!(
        s.apply(&PdfEditOp::AddRedaction {
            page: 5,
            marks: vec![redaction_mark((0.1, 0.1, 0.2, 0.2))],
        })
        .is_err()
    );

    // Deleting the mark returns the page to unmarked; undo brings it back.
    assert!(
        s.apply(&PdfEditOp::DeleteRedaction { page: 0, index: 0 })
            .unwrap()
            .changed
    );
    assert!(s.pages()[0].redactions.is_empty());
    // Deleting past the end refuses honestly.
    assert!(
        s.apply(&PdfEditOp::DeleteRedaction { page: 0, index: 0 })
            .is_err(),
        "nothing left to delete"
    );
    assert!(s.undo(), "undo the delete");
    assert_eq!(s.pages()[0].redactions.len(), 1);
    assert!(s.undo(), "undo the add");
    assert!(s.pages()[0].redactions.is_empty());
    assert!(!s.is_dirty() && !s.can_undo());
}

#[test]
fn marks_on_several_pages_undo_as_one_step() {
    let mut s = PdfEditSession::original(3);
    let mark = redaction_mark((0.1, 0.1, 0.4, 0.2));
    let many = |pages: &[usize]| PdfEditOp::AddRedactions {
        pages: pages.iter().map(|&p| (p, vec![mark])).collect(),
    };
    assert!(s.apply(&many(&[0, 9])).is_err());
    assert!(!s.is_dirty(), "a refused batch marks nothing");
    assert!(s.apply(&many(&[0, 2])).unwrap().changed);
    assert_eq!(s.pages()[2].redactions, [mark]);
    assert!(!s.apply(&many(&[2])).unwrap().changed);
    assert!(s.undo());
    assert!(!s.is_dirty() && s.pages()[0].redactions.is_empty());
}

#[test]
fn redactions_are_capped_per_page_like_the_other_markup() {
    let mut s = PdfEditSession::original(1);
    for i in 0..crate::pdf_redact::MAX_REDACTIONS_PER_PAGE {
        // Stack tiny non-overlapping marks down the page.
        let (x, y) = ((i / 160) as f64 * 0.1, (i % 160) as f64 * 0.006);
        s.apply(&PdfEditOp::AddRedaction {
            page: 0,
            marks: vec![redaction_mark((
                x,
                y,
                0.05,
                crate::pdf_redact::MIN_REDACTION_EXTENT,
            ))],
        })
        .unwrap_or_else(|e| panic!("mark {i} refused: {e}"));
    }
    assert_eq!(
        s.pages()[0].redactions.len(),
        crate::pdf_redact::MAX_REDACTIONS_PER_PAGE
    );
    let refused = s.apply(&PdfEditOp::AddRedaction {
        page: 0,
        marks: vec![redaction_mark((0.1, 0.5, 0.3, 0.05))],
    });
    assert!(refused.is_err(), "the cap is honest");
    assert!(!s.can_redo(), "a refused op records nothing");
}

#[test]
fn redaction_marks_ride_page_edits_and_die_with_their_page() {
    let mut s = PdfEditSession::original(3);
    s.apply(&PdfEditOp::AddRedaction {
        page: 1,
        marks: vec![redaction_mark((0.2, 0.2, 0.3, 0.3))],
    })
    .unwrap();
    s.apply(&PdfEditOp::MovePages {
        indices: vec![1],
        to: 0,
    })
    .unwrap();
    assert_eq!(s.pages()[0].redactions.len(), 1, "the mark rides the move");
    assert!(s.pages()[2].redactions.is_empty());

    s.apply(&PdfEditOp::DeletePages { indices: vec![0] })
        .unwrap();
    assert!(s.pages().iter().all(|p| p.redactions.is_empty()));
    assert!(s.undo());
    assert_eq!(s.pages()[0].redactions.len(), 1, "undo restores page+mark");
}

#[test]
fn shape_ops_refuse_out_of_range_and_invalid_shapes() {
    let mut s = PdfEditSession::original(2);
    assert_eq!(
        s.apply(&PdfEditOp::AddShape {
            page: 2,
            shape: test_rect()
        }),
        Err("Page 3 is out of range".to_owned())
    );
    assert_eq!(
        s.apply(&PdfEditOp::EditShape {
            page: 0,
            index: 0,
            shape: test_rect()
        }),
        Err("Shape 1 is out of range".to_owned())
    );
    assert_eq!(
        s.apply(&PdfEditOp::DeleteShape { page: 0, index: 3 }),
        Err("Shape 4 is out of range".to_owned())
    );
    // A degenerate or non-finite shape is refused before it enters the
    // session.
    let degenerate = crate::pdf_markup::CanvasShape {
        geometry: crate::pdf_markup::ShapeGeometry::Corners {
            from: (0.5, 0.5),
            to: (0.5, 0.5),
        },
        ..test_rect()
    };
    assert!(
        s.apply(&PdfEditOp::AddShape {
            page: 0,
            shape: degenerate
        })
        .is_err()
    );
    let oversized = crate::pdf_markup::CanvasShape {
        kind: crate::pdf_markup::ShapeKind::Ink,
        geometry: crate::pdf_markup::ShapeGeometry::Ink {
            points: (0..=crate::pdf_markup::MAX_INK_POINTS)
                .map(|i| (0.1 + i as f64 * crate::pdf_markup::MIN_INK_SPACING, 0.1))
                .collect(),
        },
        ..test_ink()
    };
    assert!(
        s.apply(&PdfEditOp::AddShape {
            page: 0,
            shape: oversized
        })
        .is_err()
    );
    assert!(!s.is_dirty(), "refused ops leave no trace");
    assert!(!s.can_undo());
}

#[test]
fn shapes_per_page_are_capped() {
    let mut s = PdfEditSession::original(1);
    for _ in 0..MAX_SHAPES_PER_PAGE {
        s.apply(&PdfEditOp::AddShape {
            page: 0,
            shape: test_rect(),
        })
        .unwrap();
    }
    assert_eq!(
        s.apply(&PdfEditOp::AddShape {
            page: 0,
            shape: test_rect()
        }),
        Err("This page has too many shapes".to_owned())
    );
    assert_eq!(s.pages()[0].shapes.len(), MAX_SHAPES_PER_PAGE);
}

// --- Signature placement ops (#444): signatures share the same history ---

#[cfg(test)]
fn test_placement() -> crate::pdf_signature::SignaturePlacement {
    crate::pdf_signature::SignaturePlacement {
        signature_id: "abc123".to_owned(),
        rect: (0.1, 0.2, 0.3, 0.3),
    }
}

#[test]
fn signature_add_move_and_delete_dirty_undo_and_redo() {
    let mut s = PdfEditSession::original(2);
    assert!(
        s.apply(&PdfEditOp::AddSignature {
            page: 0,
            placement: test_placement(),
        })
        .unwrap()
        .changed
    );
    assert_eq!(s.pages()[0].signatures, vec![test_placement()]);
    assert!(s.is_dirty());
    assert!(s.can_undo());

    // Moving (or resizing) the signature through EditSignature replaces
    // its rect.
    let moved = s.pages()[0].signatures[0].moved(0.1, 0.0);
    assert!(
        s.apply(&PdfEditOp::EditSignature {
            page: 0,
            index: 0,
            placement: moved.clone(),
        })
        .unwrap()
        .changed
    );
    assert_eq!(s.pages()[0].signatures[0], moved);
    // An EditSignature that reproduces the current placement is a no-op.
    let outcome = s.apply(&PdfEditOp::EditSignature {
        page: 0,
        index: 0,
        placement: moved.clone(),
    });
    assert!(!outcome.unwrap().changed);

    // Deleting removes it; the page list never moved.
    assert!(
        s.apply(&PdfEditOp::DeleteSignature { page: 0, index: 0 })
            .unwrap()
            .changed
    );
    assert!(s.pages()[0].signatures.is_empty());
    assert_eq!(s.page_count(), 2);

    // Three stacked edits: three undos return to the clean baseline.
    for _ in 0..3 {
        assert!(s.undo());
    }
    assert!(!s.is_dirty() && !s.can_undo());
    assert!(s.pages()[0].signatures.is_empty());
    // And three redos restore the full sequence.
    for _ in 0..3 {
        assert!(s.redo());
    }
    assert!(s.pages()[0].signatures.is_empty(), "deleted last");
}

#[test]
fn signatures_ride_page_edits_and_die_with_their_page() {
    let mut s = PdfEditSession::original(3);
    s.apply(&PdfEditOp::AddSignature {
        page: 1,
        placement: test_placement(),
    })
    .unwrap();
    s.apply(&PdfEditOp::MovePages {
        indices: vec![1],
        to: 0,
    })
    .unwrap();
    assert_eq!(s.pages()[0].signatures, vec![test_placement()]);
    assert!(s.pages()[1].signatures.is_empty());

    s.apply(&PdfEditOp::DeletePages { indices: vec![0] })
        .unwrap();
    assert!(s.pages().iter().all(|p| p.signatures.is_empty()));
    assert!(s.undo());
    assert_eq!(s.pages()[0].signatures, vec![test_placement()]);
}

#[test]
fn signature_ops_refuse_out_of_range_and_degenerate_placements() {
    let mut s = PdfEditSession::original(2);
    assert_eq!(
        s.apply(&PdfEditOp::AddSignature {
            page: 2,
            placement: test_placement()
        }),
        Err("Page 3 is out of range".to_owned())
    );
    assert_eq!(
        s.apply(&PdfEditOp::EditSignature {
            page: 0,
            index: 0,
            placement: test_placement()
        }),
        Err("Signature 1 is out of range".to_owned())
    );
    assert_eq!(
        s.apply(&PdfEditOp::DeleteSignature { page: 0, index: 3 }),
        Err("Signature 4 is out of range".to_owned())
    );
    // A non-finite or sub-minimum rect is refused before it enters the
    // session.
    let degenerate = crate::pdf_signature::SignaturePlacement {
        rect: (0.5, 0.5, 0.001, 0.3),
        ..test_placement()
    };
    assert!(
        s.apply(&PdfEditOp::AddSignature {
            page: 0,
            placement: degenerate
        })
        .is_err()
    );
    assert!(!s.is_dirty(), "refused ops leave no trace");
    assert!(!s.can_undo());
}

#[test]
fn signatures_per_page_are_capped() {
    let mut s = PdfEditSession::original(1);
    for i in 0..crate::pdf_signature::MAX_SIGNATURES_PER_PAGE {
        let placement = crate::pdf_signature::SignaturePlacement {
            rect: (0.01 * i as f64, 0.0, 0.02, 0.02),
            ..test_placement()
        };
        s.apply(&PdfEditOp::AddSignature { page: 0, placement })
            .unwrap();
    }
    assert_eq!(
        s.apply(&PdfEditOp::AddSignature {
            page: 0,
            placement: test_placement()
        }),
        Err("This page has too many signatures".to_owned())
    );
    assert_eq!(
        s.pages()[0].signatures.len(),
        crate::pdf_signature::MAX_SIGNATURES_PER_PAGE
    );
}

#[test]
fn redaction_marks_turn_with_their_page_and_block_cropping() {
    let mut s = PdfEditSession::original(1);
    s.apply(&PdfEditOp::AddRedaction {
        page: 0,
        marks: vec![redaction_mark((0.1, 0.2, 0.3, 0.4))],
    })
    .unwrap();
    s.apply(&PdfEditOp::RotatePages {
        indices: vec![0],
        quarter_turns: 1,
    })
    .unwrap();
    let (x, y, w, h) = s.pages()[0].redactions[0].rect;
    for (got, want) in [(x, 0.4), (y, 0.1), (w, 0.4), (h, 0.3)] {
        assert!((got - want).abs() < 1e-9, "{got} != {want}");
    }
    let crop = CropBox::new((0., 0., 100., 100.)).unwrap();
    assert!(
        s.apply(&PdfEditOp::CropPages {
            indices: vec![0],
            bounds: crop,
        })
        .is_err()
    );
}

// --- Form filling ops (#446): field values and overlays share the history ---

#[cfg(test)]
use crate::pdf_forms::{FormFieldOverlay, FormFieldValue};

#[test]
fn set_form_field_dirties_undoes_and_detects_noops() {
    let mut s = PdfEditSession::original(2);
    let outcome = s
        .apply(&PdfEditOp::SetFormField {
            page: 0,
            key: "Name#0".into(),
            value: FormFieldValue::Text("Ada".into()),
        })
        .unwrap();
    assert!(outcome.changed);
    assert_eq!(
        s.form_values().get("Name#0"),
        Some(&FormFieldValue::Text("Ada".into()))
    );
    assert!(s.is_dirty() && s.can_undo());
    assert_eq!(s.form_epoch(), 1);

    // The identical write is a no-op: no history entry, no dirty churn.
    let outcome = s
        .apply(&PdfEditOp::SetFormField {
            page: 0,
            key: "Name#0".into(),
            value: FormFieldValue::Text("Ada".into()),
        })
        .unwrap();
    assert!(!outcome.changed);
    assert_eq!(s.form_epoch(), 1);

    // Undo restores the pristine map and the clean baseline.
    assert!(s.undo());
    assert!(s.form_values().get("Name#0").is_none());
    assert!(!s.is_dirty() && !s.can_undo());
    assert!(s.redo());
    assert_eq!(
        s.form_values().get("Name#0"),
        Some(&FormFieldValue::Text("Ada".into()))
    );
    assert!(s.is_dirty());
}

#[test]
fn set_form_field_refuses_bad_pages_keys_and_runaway_text() {
    let mut s = PdfEditSession::original(1);
    assert_eq!(
        s.apply(&PdfEditOp::SetFormField {
            page: 3,
            key: "a".into(),
            value: FormFieldValue::Text("x".into()),
        }),
        Err("Page 4 is out of range".to_owned())
    );
    assert_eq!(
        s.apply(&PdfEditOp::SetFormField {
            page: 0,
            key: String::new(),
            value: FormFieldValue::Text("x".into()),
        }),
        Err("The form field has no identity".to_owned())
    );
    let long: String = "a".repeat(MAX_MARKUP_TEXT_CHARS + 1);
    assert!(
        s.apply(&PdfEditOp::SetFormField {
            page: 0,
            key: "a".into(),
            value: FormFieldValue::Text(long),
        })
        .is_err()
    );
    assert!(!s.is_dirty() && !s.can_undo(), "refused ops leave no trace");
}

#[test]
fn form_overlays_add_edit_delete_and_ride_page_edits() {
    let mut s = PdfEditSession::original(2);
    let overlay = FormFieldOverlay::new((0.1, 0.2, 0.3, 0.02)).unwrap();
    assert!(
        s.apply(&PdfEditOp::AddFormOverlays {
            page: 0,
            overlays: vec![overlay.clone()],
        })
        .unwrap()
        .changed
    );
    assert_eq!(s.pages()[0].form_overlays.len(), 1);
    assert!(s.is_dirty() && s.can_undo());

    // Re-placing the identical overlay is a no-op.
    assert!(
        !s.apply(&PdfEditOp::AddFormOverlays {
            page: 0,
            overlays: vec![overlay.clone()],
        })
        .unwrap()
        .changed
    );

    // Typing into the overlay edits its text.
    s.apply(&PdfEditOp::SetFormOverlayText {
        page: 0,
        index: 0,
        text: "Ada".into(),
    })
    .unwrap();
    assert_eq!(s.pages()[0].form_overlays[0].text, "Ada");

    // Out-of-range indices and text refuse without trace.
    assert!(
        s.apply(&PdfEditOp::SetFormOverlayText {
            page: 0,
            index: 5,
            text: "x".into(),
        })
        .is_err()
    );
    assert!(
        s.apply(&PdfEditOp::DeleteFormOverlay { page: 0, index: 5 })
            .is_err()
    );
    // A hand-built degenerate overlay refuses through the validation
    // round trip, exactly like the redaction marks.
    let bogus = FormFieldOverlay {
        rect: (0.5, 0.5, 0.001, 0.02),
        text: String::new(),
    };
    assert!(
        s.apply(&PdfEditOp::AddFormOverlays {
            page: 0,
            overlays: vec![bogus],
        })
        .is_err()
    );

    // The overlay rides a page move and dies with its page, exactly like
    // the other session-owned markup.
    s.apply(&PdfEditOp::MovePages {
        indices: vec![0],
        to: 2,
    })
    .unwrap();
    assert_eq!(s.pages()[1].form_overlays.len(), 1);
    s.apply(&PdfEditOp::DeletePages { indices: vec![1] })
        .unwrap();
    assert!(s.pages().iter().all(|p| p.form_overlays.is_empty()));
    assert!(s.undo());
    assert_eq!(
        s.pages()[1].form_overlays.len(),
        1,
        "undo restores page+overlay"
    );

    // Two more undos unwind the move and the text edit; one final undo
    // unwinds the add.
    for _ in 0..2 {
        assert!(s.undo());
    }
    assert_eq!(s.pages()[0].form_overlays.len(), 1);
    assert_eq!(
        s.pages()[0].form_overlays[0].text,
        "",
        "the text edit unwound with it"
    );
    assert!(s.undo());
    assert!(s.pages().iter().all(|p| p.form_overlays.is_empty()));
    assert!(!s.is_dirty() && !s.can_undo());
}

#[test]
fn form_overlays_are_capped_per_page() {
    let mut s = PdfEditSession::original(1);
    let half = crate::pdf_forms::MAX_FORM_OVERLAYS_PER_PAGE / 2;
    for i in 0..half {
        let y = 0.007 * i as f64;
        for x in [0.1, 0.6] {
            s.apply(&PdfEditOp::AddFormOverlays {
                page: 0,
                overlays: vec![FormFieldOverlay::new((x, y, 0.25, 0.006)).unwrap()],
            })
            .unwrap_or_else(|e| panic!("overlay {i} refused: {e}"));
        }
    }
    assert_eq!(
        s.apply(&PdfEditOp::AddFormOverlays {
            page: 0,
            overlays: vec![FormFieldOverlay::new((0.1, 0.5, 0.3, 0.01)).unwrap()],
        }),
        Err("This page has too many form field overlays".to_owned())
    );
    assert!(!s.can_redo(), "a refused op records nothing");
}

#[test]
fn a_radio_kid_can_be_chosen_again_after_its_sibling() {
    let mut s = PdfEditSession::original(1);
    let pick = |key: &str| PdfEditOp::SetFormField {
        page: 0,
        key: key.into(),
        value: FormFieldValue::Checked(true),
    };
    for key in ["Pick#0", "Pick#1", "Pick#0"] {
        assert!(s.apply(&pick(key)).unwrap().changed, "{key}");
    }
}

#[test]
fn form_overlays_turn_with_their_page_and_block_cropping() {
    let mut s = PdfEditSession::original(1);
    s.apply(&PdfEditOp::AddFormOverlays {
        page: 0,
        overlays: vec![FormFieldOverlay::new((0.1, 0.2, 0.3, 0.02)).unwrap()],
    })
    .unwrap();
    s.apply(&PdfEditOp::RotatePages {
        indices: vec![0],
        quarter_turns: 1,
    })
    .unwrap();
    let (x, y, w, h) = s.pages()[0].form_overlays[0].rect;
    for (got, want) in [x, y, w, h].into_iter().zip([0.78, 0.1, 0.02, 0.3]) {
        assert!((got - want).abs() < 1e-9, "{got} != {want}");
    }
    assert_eq!(
        s.apply(&PdfEditOp::CropPages {
            indices: vec![0],
            bounds: CropBox::new((0.0, 0.0, 100.0, 100.0)).unwrap(),
        }),
        Err("Save the placed form fields before cropping".to_owned())
    );
}

#[test]
fn edit_op_map_page_index_tracks_delete_move_and_insert() {
    let del = PdfEditOp::DeletePages {
        indices: vec![1, 3],
    };
    assert_eq!(del.map_page_index(0, 5), Some(0));
    assert_eq!(del.map_page_index(1, 5), None);
    assert_eq!(del.map_page_index(2, 5), Some(1));
    assert_eq!(del.map_page_index(3, 5), None);
    assert_eq!(del.map_page_index(4, 5), Some(2));

    let move_fwd = PdfEditOp::MovePages {
        indices: vec![0, 2],
        to: 4,
    };
    assert_eq!(move_fwd.map_page_index(0, 5), Some(2));
    assert_eq!(move_fwd.map_page_index(1, 5), Some(0));
    assert_eq!(move_fwd.map_page_index(2, 5), Some(3));
    assert_eq!(move_fwd.map_page_index(3, 5), Some(1));
    assert_eq!(move_fwd.map_page_index(4, 5), Some(4));

    let move_back = PdfEditOp::MovePages {
        indices: vec![3, 4],
        to: 1,
    };
    assert_eq!(move_back.map_page_index(0, 5), Some(0));
    assert_eq!(move_back.map_page_index(1, 5), Some(3));
    assert_eq!(move_back.map_page_index(2, 5), Some(4));
    assert_eq!(move_back.map_page_index(3, 5), Some(1));
    assert_eq!(move_back.map_page_index(4, 5), Some(2));

    let blank = PdfEditOp::InsertBlankPage { at: 2 };
    assert_eq!(blank.map_page_index(1, 5), Some(1));
    assert_eq!(blank.map_page_index(2, 5), Some(3));

    let imported = PdfEditOp::InsertPagesFromFile {
        at: 1,
        count: 2,
        path: PathBuf::from("other.pdf"),
    };
    assert_eq!(imported.map_page_index(0, 5), Some(0));
    assert_eq!(imported.map_page_index(1, 5), Some(3));
}

#[cfg(test)]
mod stamp_tests {
    use super::*;

    #[test]
    fn a_stamp_is_one_undoable_dirtying_edit_and_refuses_pending_redactions() {
        let mut session = PdfEditSession::original(2);
        session
            .apply(&PdfEditOp::Stamp { indices: vec![] })
            .unwrap();
        assert!(session.is_dirty() && session.undo() && !session.is_dirty());
        assert!(
            session
                .apply(&PdfEditOp::Stamp { indices: vec![2] })
                .is_err()
        );
    }
}

#[test]
fn auto_crop_and_normalize_are_single_undoable_steps() {
    let mut s = PdfEditSession::original(3);
    let a = CropBox::new((1., 1., 5., 5.)).unwrap();
    let b = CropBox::new((2., 2., 6., 6.)).unwrap();
    s.apply(&PdfEditOp::AutoCropMargins {
        boxes: vec![(0, a), (2, b)],
    })
    .unwrap();
    let crops: Vec<_> = s.pages().iter().map(|p| p.crop).collect();
    assert_eq!(crops, [Some(a), None, Some(b)]);
    s.apply(&PdfEditOp::NormalizePageSizes {
        indices: vec![0, 1, 2],
    })
    .unwrap();
    assert!(s.pages().iter().all(|p| p.crop.is_none()) && s.is_dirty());
    assert!(s.undo() && s.pages()[2].crop == Some(b));
    assert!(s.undo() && !s.is_dirty());
    assert!(s.redo() && s.redo() && s.pages()[0].crop.is_none());
}

#[test]
fn duplicate_reverse_and_interleave_are_undoable() {
    let ids = |s: &PdfEditSession| -> Vec<Option<u32>> {
        s.pages()
            .iter()
            .map(|p| match p.source {
                PdfPageSource::Original(i) => Some(i),
                _ => None,
            })
            .collect()
    };
    let o = |v: &[u32]| v.iter().map(|&i| Some(i)).collect::<Vec<_>>();
    let mut s = PdfEditSession::original(4);
    let duplicate = PdfEditOp::DuplicatePages {
        indices: vec![2, 0],
    };
    s.apply(&duplicate).unwrap();
    assert_eq!(ids(&s), o(&[0, 1, 2, 0, 2, 3]));
    assert_eq!(duplicate.map_page_index(3, 4), Some(5));
    assert!(s.undo() && !s.is_dirty());

    s.apply(&PdfEditOp::ReversePages {
        indices: vec![0, 3],
    })
    .unwrap();
    assert_eq!(ids(&s), o(&[3, 1, 2, 0]));
    assert!(s.undo());
    let all = PdfEditOp::ReversePages { indices: vec![1] };
    s.apply(&all).unwrap();
    assert_eq!(ids(&s), o(&[3, 2, 1, 0]));
    assert_eq!(all.map_page_index(0, 4), Some(3));
    assert!(s.undo());
    assert_eq!(reversed_order(&[], 3), Ok(vec![2, 1, 0]));

    assert_eq!(interleave_order(3, 2, false), [0, 3, 1, 4, 2]);
    assert_eq!(interleave_order(2, 3, true), [0, 4, 1, 3, 2]);
    s.apply(&PdfEditOp::InterleaveFromFile {
        path: "backs.pdf".into(),
        count: 2,
        reverse: false,
    })
    .unwrap();
    assert_eq!(ids(&s), [Some(0), None, Some(1), None, Some(2), Some(3)]);
    assert!(s.undo() && !s.is_dirty() && s.redo() && s.page_count() == 6);
}
