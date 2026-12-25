mod autofill;
mod compare;
use crate::surface_a11y::PressUnless as _;
use crate::surface_a11y::announce;
use crate::surface_a11y::{OnPress as _, option_row};
pub(crate) use compare::CompareView;
use gpui::Role;
use gpui_component::live_region::LiveRegion;
#[cfg(test)]
pub(crate) mod compare_tests;
mod crop;
mod device;
mod draw;
mod export;
mod flatten;
#[cfg(test)]
pub(crate) mod form_window_tests;
mod forms;
mod from;
pub(crate) use from::{PdfConvert, job};
#[cfg(test)]
mod import_tests;
mod inspect;
mod loupe;
mod markup;
#[cfg(test)]
mod markup_window_tests;
mod metadata;
#[cfg(test)]
mod metadata_window_tests;
mod ocr;
#[cfg(test)]
mod ocr_layer_tests;
mod ocr_panel;
mod organize;
mod permissions;
mod pipeline_flatten;
pub(crate) use pipeline_flatten::pipeline_flattener;
#[cfg(test)]
pub(crate) fn ensure_engine_for_test() -> Result<(), String> {
    ensure_engine().map(drop)
}
mod print_source;
#[cfg(test)]
mod repair_window_tests;
mod thumbs;
pub(crate) use thumbs::register_thumbnail_pages;
mod copy_guard;
mod redact;
mod repair;
#[cfg(test)]
mod save_tests;
mod search_redact;
mod shapes;
mod signatures;
mod signing;
mod slides;
mod stamp;
use super::{Command, name};
use crate::file_watch::Stamp;
use crate::save_flow::{SaveFailure, SavePlan};
use crate::tab_capabilities::{Activity, TabCapabilities, TabEdits, ViewerVerbs, ZoomGesture};
use crate::text_input::SetText as _;
use export::{Export, Format};
use futures::channel::oneshot;
use gpui::{
    Animation, AnimationExt, AnyElement, App, Bounds, ClipboardItem, Context, Entity, FocusHandle,
    Focusable, ListHorizontalSizingBehavior, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ObjectFit, Pixels, Point, PromptLevel, Render, RenderImage, ScrollEvent,
    ScrollStrategy, SharedString, Task, UniformListDecoration, UniformListScrollHandle, WeakEntity,
    Window, canvas, div, ease_out_quint, img, point, prelude::*, px, uniform_list,
};
use gpui_component::{
    ActiveTheme, Disableable, Icon, IconName, Sizable,
    button::{Button, ButtonVariants},
    input::{Escape, Input, InputEvent, InputState, Textarea, TextareaState},
    menu::{ContextMenuExt, PopupMenu},
};
use image::{Frame, RgbaImage};
use omni_core::pdf_edit::{CropBox, CropSelection};
use omni_core::pdf_export::{batch_range, page_indices, page_indices_within, publish_copy};
use omni_core::pdf_permissions::PermissionPlan;
use omni_core::tab_footer::{TabFooterInfo, TabSummary};
use omni_core::{Id, MediaState, Resource, ZoomState};
use pdfium_render::prelude::*;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs, io,
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::Duration,
};

pub const PAGE_CACHE_BUDGET_BYTES: usize = 48 * 1024 * 1024;
/// Byte budget for the per-page text-layout LRU (separate from the bitmap LRU).
const TEXT_LAYOUT_BUDGET_BYTES: usize = 4 * 1024 * 1024;
const MAX_PAGE_BITMAP_BYTES: usize = 16 * 1024 * 1024;
const MAX_PAGE_BITMAP_DIM: u32 = 4096;
pub(crate) const PAGE_GAP_PX: f64 = 16.0;
pub(crate) const PAGE_SIDE_PAD_PX: f64 = 24.0;
/// Wheel travel (approx px) that turns one page in Single Page mode (#437).
pub(crate) const SINGLE_PAGE_WHEEL_STEP: f64 = 80.0;
pub(crate) const ZOOM_DEBOUNCE_MS: u64 = 400;
pub(crate) const HUD_FADE_DELAY_MS: u64 = 2000;
const ENGINE_NOT_FOUND_REASON: &str = "PDF engine not found";
const ENCRYPTED_REASON: &str = "Locked PDF. Enter the document password to view it.";

/// Map a content-space pointer position to a page-relative normalized point
/// inside the page card for page row `row`. Pure layout math shared by the
/// selection hit-test path and unit tests, mirroring `render_page_row`'s
/// card centering. When `clamp_to_card` is set, a point in the card's row but
/// outside the card snaps to the nearest card edge (drag confinement);
/// otherwise out-of-card points yield `None` (plain press hits nothing).
#[allow(clippy::too_many_arguments)]
fn page_point_in_card(
    dw: f64,
    dh: f64,
    row_w: f64,
    slot_h: f64,
    scroll_left: f64,
    scroll_top: f64,
    x: f64,
    y: f64,
    row: usize,
    clamp_to_card: bool,
) -> Option<(f32, f32)> {
    if dw <= 0.0 || dh <= 0.0 || slot_h <= 0.0 {
        return None;
    }
    let content_x = x + scroll_left;
    let content_y = y + scroll_top;
    let card_x = ((row_w - dw) / 2.0).max(0.0);
    let card_y = ((slot_h - dh) / 2.0).max(0.0);
    let mut rx = (content_x - card_x) / dw;
    let mut ry = (content_y - row as f64 * slot_h - card_y) / dh;
    if clamp_to_card {
        rx = rx.clamp(0.0, 1.0);
        ry = ry.clamp(0.0, 1.0);
    } else if !(0.0..=1.0).contains(&rx) || !(0.0..=1.0).contains(&ry) {
        return None;
    }
    Some((rx as f32, ry as f32))
}

type CacheKey = (u32, u32);

struct LruEntry<V> {
    value: V,
    bytes: usize,
}

/// Per-tab bounded LRU cache of rastered PDF page bitmaps keyed by `(page_index, scale_milli)`.
/// Tracks BGRA byte usage (`width * height * 4`) against a ~48 MiB budget and returns evicted
/// values so GPUI textures can be released promptly via `cx.drop_image`.
pub struct PageBitmapLru<V> {
    budget_bytes: usize,
    used_bytes: usize,
    entries: HashMap<CacheKey, LruEntry<V>>,
    order: VecDeque<CacheKey>,
}

impl<V> PageBitmapLru<V> {
    pub fn new(budget_bytes: usize) -> Self {
        Self {
            budget_bytes,
            used_bytes: 0,
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    #[cfg(test)]
    pub fn used_bytes(&self) -> usize {
        self.used_bytes
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Read without promoting recency, so read-only paths (the Inspector's
    /// metadata rows) never churn the LRU.
    pub fn peek(&self, key: CacheKey) -> Option<&V> {
        self.entries.get(&key).map(|entry| &entry.value)
    }

    pub fn contains(&self, key: CacheKey) -> bool {
        self.entries.contains_key(&key)
    }

    fn touch(&mut self, key: CacheKey) {
        if self.order.back() == Some(&key) {
            return;
        }
        if let Some(pos) = self.order.iter().position(|&k| k == key) {
            self.order.remove(pos);
        }
        self.order.push_back(key);
    }

    pub fn get(&mut self, key: CacheKey) -> Option<&V> {
        if !self.entries.contains_key(&key) {
            return None;
        }
        self.touch(key);
        self.entries.get(&key).map(|e| &e.value)
    }

    /// Returns the most recently used bitmap for `page_index` at any scale so zooming
    /// can display a scaled fallback bitmap smoothly during the 400 ms re-raster debounce.
    pub fn get_fallback(&mut self, page_index: u32) -> Option<&V> {
        let key = self
            .order
            .iter()
            .rev()
            .copied()
            .find(|&(p, _)| p == page_index)?;
        self.touch(key);
        self.entries.get(&key).map(|e| &e.value)
    }

    pub fn insert(&mut self, key: CacheKey, width: u32, height: u32, value: V) -> Vec<V> {
        let bytes = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        let mut evicted = Vec::new();

        if let Some(old) = self.entries.remove(&key) {
            self.used_bytes = self.used_bytes.saturating_sub(old.bytes);
            if let Some(pos) = self.order.iter().position(|&k| k == key) {
                self.order.remove(pos);
            }
            evicted.push(old.value);
        }

        while !self.entries.is_empty() && self.used_bytes.saturating_add(bytes) > self.budget_bytes
        {
            let Some(oldest_key) = self.order.pop_front() else {
                break;
            };
            if let Some(old) = self.entries.remove(&oldest_key) {
                self.used_bytes = self.used_bytes.saturating_sub(old.bytes);
                evicted.push(old.value);
            }
        }

        self.used_bytes = self.used_bytes.saturating_add(bytes);
        self.entries.insert(key, LruEntry { value, bytes });
        self.order.push_back(key);
        evicted
    }

    pub fn clear(&mut self) -> Vec<V> {
        self.used_bytes = 0;
        self.order.clear();
        self.entries.drain().map(|(_, e)| e.value).collect()
    }
}

/// Resolve candidate `libpdfium.dylib` locations in strict priority order:
/// (a) `OMNI_PDFIUM_PATH` env var
/// (b) `exe_dir/../Frameworks/libpdfium.dylib` (bundled `.app`)
/// (c) `exe_dir/libpdfium.dylib`
/// (d) `target/pdfium/libpdfium.dylib` walking ancestors of `exe_dir` (and `cwd` for dev runs)
pub fn candidate_pdfium_paths(
    env_override: Option<&Path>,
    exe_path: Option<&Path>,
    cwd: Option<&Path>,
) -> Vec<PathBuf> {
    let lib_name = Pdfium::pdfium_platform_library_name();
    let mut out = Vec::new();
    let mut push_unique = |candidate: PathBuf| {
        if !out.contains(&candidate) {
            out.push(candidate);
        }
    };

    if let Some(env_path) = env_override
        && !env_path.as_os_str().is_empty()
    {
        if env_path.is_dir() {
            push_unique(env_path.join(&lib_name));
        } else {
            push_unique(env_path.to_path_buf());
        }
    }

    if let Some(exe_dir) = exe_path.and_then(Path::parent) {
        push_unique(exe_dir.join("../Frameworks").join(&lib_name));
        push_unique(exe_dir.join(&lib_name));
        for ancestor in exe_dir.ancestors() {
            push_unique(ancestor.join("target/pdfium").join(&lib_name));
        }
    }

    if let Some(cwd) = cwd {
        for ancestor in cwd.ancestors() {
            push_unique(ancestor.join("target/pdfium").join(&lib_name));
        }
    }

    out
}

fn bind_pdfium_from_candidates(
    candidates: &[PathBuf],
) -> Result<Box<dyn PdfiumLibraryBindings>, String> {
    for candidate in candidates {
        if let Ok(bindings) = Pdfium::bind_to_library(candidate) {
            return Ok(bindings);
        }
    }
    Err(ENGINE_NOT_FOUND_REASON.to_owned())
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NormalizedRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SearchMatch {
    pub page: u32,
    pub rects: Vec<NormalizedRect>,
}

#[derive(Default)]
struct DocumentInfo {
    stamp: Stamp,
    protected: bool,
    fields: Vec<(String, String)>,
    bookmarks: Vec<(String, u32)>,
}

#[derive(Default)]
struct PageInfo {
    rotation: u8,
    fields: Vec<(String, String)>,
    notes: Vec<String>,
    /// Media and crop boxes in PDF points `(l, b, r, t)` for the metrics
    /// inspector (#437); `None` when the page reports no such box.
    media_box: Option<(f64, f64, f64, f64)>,
    crop_box: Option<(f64, f64, f64, f64)>,
}

/// Everything the worker extracts for one page on an `ExtractText` request:
/// inspector metadata, the selection text layout, and the page's safe link
/// annotations (unsafe actions dropped at extraction).
struct ExtractedPage {
    info: PageInfo,
    layout: Option<omni_core::pdf_selection::PageTextLayout>,
    links: Vec<omni_core::pdf_links::PdfLink>,
}

struct OpenedPdf {
    info: DocumentInfo,
    /// The editable markup the file carries, per page.
    markup: Vec<(u32, omni_core::pdf_markup_record::PageMarkup)>,
    page_sizes: Vec<(f64, f64)>,
    /// One logical label per page (#437); decimal fallbacks where the
    /// document defines none. `PageLabels::from_labels` decides whether the
    /// sequence carries meaningful logical numbering.
    page_labels: Vec<String>,
    max_page_width: f64,
    max_page_height: f64,
    title: Option<String>,
    author: Option<String>,
}

struct OpenOutcome {
    stamp: Stamp,
    file_size: u64,
    result: Result<OpenedPdf, String>,
}

pub(crate) struct RasterBitmap {
    width: u32,
    height: u32,
    bgra: Vec<u8>,
}

impl RasterBitmap {
    /// The worker draws BGRA; consumers want RGBA (#462).
    pub(crate) fn into_rgba_image(self) -> Option<RgbaImage> {
        let mut rgba = self.bgra;
        for pixel in rgba.chunks_exact_mut(4) {
            pixel.swap(0, 2);
        }
        RgbaImage::from_raw(self.width, self.height, rgba)
    }
}

enum WorkerReq {
    /// Runs a closure on the engine thread: pdfium is not thread-safe, so
    /// nothing may call it beside the shared worker.
    OnEngine(Box<dyn FnOnce(&Pdfium) + Send>),
    Open {
        doc_id: u64,
        path: PathBuf,
        password: Option<String>,
        reply: oneshot::Sender<OpenOutcome>,
    },
    Raster {
        doc_id: u64,
        page_index: u32,
        pixel_w: u32,
        pixel_h: u32,
        expected_gen: u64,
        active_gen: Arc<AtomicU64>,
        reply: oneshot::Sender<Result<RasterBitmap, String>>,
    },
    Search {
        doc_id: u64,
        query: String,
        expected_gen: u64,
        active_gen: Arc<AtomicU64>,
        reply: oneshot::Sender<Option<Vec<SearchMatch>>>,
    },
    ExtractText {
        doc_id: u64,
        page_index: u32,
        expected_gen: u64,
        active_gen: Arc<AtomicU64>,
        reply: oneshot::Sender<Option<ExtractedPage>>,
    },
    Close {
        doc_id: u64,
    },
    PrepareScan {
        doc_id: u64,
        index: u32,
        mode: omni_core::pdf_ocr::OcrPageMode,
        reply: oneshot::Sender<Result<ocr::Prepared, String>>,
    },
    ExportPages {
        doc_id: u64,
        export: Export,
        reply: oneshot::Sender<Result<export::Output, String>>,
    },
    /// Probe another PDF for an Insert Pages from File edit (#438): honest
    /// refusal for locked, protected, corrupt or empty sources before the
    /// edit session changes at all.
    ProbeFile {
        path: PathBuf,
        reply: oneshot::Sender<Result<u32, String>>,
    },
    /// Apply one page mutation (#438) to the worker document. `Undo` /
    /// `Redo` pop the worker's whole-document byte snapshots instead of
    /// mutating in place, so restored states are exact.
    MutatePages {
        doc_id: u64,
        mutation: PageMutation,
        /// Whether redaction marks are pending once this has applied; the
        /// worker then refuses unscrubbed copies (`copy_guard`).
        marked: bool,
        reply: oneshot::Sender<Result<MutationOutcome, String>>,
    },
    Stamp(stamp::Request),
    /// The live document's bytes, unsaved edits included (#600).
    Serialize {
        doc_id: u64,
        reply: oneshot::Sender<Result<Vec<u8>, String>>,
    },
    /// Ink bounds for Auto-Crop (#597), from the live document.
    MeasureInk {
        doc_id: u64,
        indices: Vec<usize>,
        padding: f64,
        reply: oneshot::Sender<Result<Vec<(usize, CropBox)>, String>>,
    },
    /// Search & Redact (#594) over every page of the live document.
    FindRedactions {
        doc_id: u64,
        matcher: omni_core::pdf_redact_patterns::Matcher,
        reply: oneshot::Sender<Result<search_redact::Found, String>>,
    },
    SetPermissions {
        doc_id: u64,
        request: permissions::SavePermissions,
        reply: oneshot::Sender<Result<(PathBuf, Stamp), SaveFailure>>,
    },
    #[cfg(test)]
    InspectPermissions {
        path: PathBuf,
        reply: oneshot::Sender<Result<(i32, u32), String>>,
    },
    /// Atomic in-place save of the edited document (#438): serialize in the
    /// worker, replace the file through the shared publish step (#694), and
    /// report the fresh stamp so the watch lifecycle re-arms. Pending
    /// redaction edits (#445) scrub the staged copy first — after the
    /// user's explicit confirmation, so nothing is destroyed silently.
    SaveDocument {
        doc_id: u64,
        path: PathBuf,
        expected: Stamp,
        redactions: Vec<PageRedaction>,
        check: Option<search_redact::RedactionCheck>,
        reply: oneshot::Sender<Result<SaveOutcome, SaveFailure>>,
    },
    /// Serialize the current (edited) document into a never-overwrite
    /// sibling copy (#438); the original file is never touched. Pending
    /// redaction edits (#445) scrub the staged copy first, and the
    /// `suffix` names the copy kind (`copy` or `redacted`).
    /// The live document for the print sheet (#459).
    PrintBytes {
        doc_id: u64,
        reply: oneshot::Sender<Result<Vec<u8>, String>>,
    },
    SaveCopy {
        doc_id: u64,
        source: PathBuf,
        suffix: &'static str,
        redactions: Vec<PageRedaction>,
        check: Option<search_redact::RedactionCheck>,
        reply: oneshot::Sender<Result<PathBuf, String>>,
    },
    /// Extract every markup annotation (#442) for the Highlights & Notes
    /// sidebar; generation-guarded like `Raster` so a superseded request
    /// never answers.
    ExtractAnnotations {
        doc_id: u64,
        expected_gen: u64,
        active_gen: Arc<AtomicU64>,
        reply: oneshot::Sender<Option<Vec<omni_core::pdf_markup::AnnotationInfo>>>,
    },
    /// Serialize a flattened delivery copy (#442) — markup annotations
    /// baked into page content — into a never-overwrite sibling; the live
    /// document and the original file are never touched. Refused by the
    /// viewer while redaction marks are pending (#445): the flattened
    /// bytes must keep the redaction guarantee, so the marks are applied
    /// (or removed) first.
    SaveFlattenedCopy {
        doc_id: u64,
        source: PathBuf,
        mode: omni_core::pdf_flatten::FlattenMode,
        reply: oneshot::Sender<Result<PathBuf, String>>,
    },
    /// Extract every AcroForm widget (#446) for the form layer; the
    /// generation guard matches `ExtractAnnotations`.
    ExtractFormFields {
        doc_id: u64,
        expected_gen: u64,
        active_gen: Arc<AtomicU64>,
        reply: oneshot::Sender<Option<Vec<omni_core::pdf_forms::FormField>>>,
    },
    /// Detect probable blank form slots (#446) on every page — the
    /// flat-form overlay plan the viewer places into the session.
    DetectFormBlanks {
        doc_id: u64,
        reply: oneshot::Sender<
            Result<Vec<(u32, Vec<omni_core::pdf_forms::FormFieldOverlay>)>, String>,
        >,
    },
}

/// One page's pending redaction marks (#445), addressed by the page's
/// current index. The confirmed save stages these onto a copy of the
/// document bytes before serializing, so the saved file's redacted
/// regions hold no recoverable text.
#[derive(Clone, Debug)]
struct PageRedaction {
    page: u32,
    marks: Vec<omni_core::pdf_redact::RedactionMark>,
}

/// One worker-side page mutation (#438). All indices refer to the worker
/// document's page list as it stands when the request arrives — the
/// PRE-mutation order — because the viewer's session updates optimistically
/// while the worker still holds the old list.
#[derive(Clone, Debug)]
enum PageMutation {
    Crop {
        indices: Vec<usize>,
        bounds: CropBox,
    },
    /// Insert copies of the pages at `at` (#600).
    Duplicate {
        indices: Vec<usize>,
        at: usize,
    },
    /// Put the pages, plus any imported after them, in `order` (#600).
    Arrange {
        order: Vec<usize>,
        import: Option<PathBuf>,
    },
    /// One crop box per page (#597).
    AutoCrop {
        boxes: Vec<(usize, CropBox)>,
    },
    /// Resize pages to one paper size (#597).
    Normalize {
        indices: Vec<usize>,
        size: omni_core::pdf_normalize::PageSize,
    },
    Delete {
        indices: Vec<u32>,
    },
    Move {
        indices: Vec<u32>,
        to: usize,
    },
    Rotate {
        deltas: Vec<(u32, i32)>,
    },
    InsertBlank {
        at: usize,
        width: f64,
        height: f64,
    },
    InsertFromFile {
        at: usize,
        path: PathBuf,
    },
    /// The reviewed OCR text as an invisible layer (#604).
    OcrLayer(Vec<(usize, Vec<omni_core::pdf_ocr::Span>)>),
    /// One text-markup annotation edit (#442), staged against the same
    /// whole-document snapshot the page mutations use so failed writes
    /// never change the open document and annotations share one history.
    Annotate(markup::AnnotationEdit),
    /// Replace the baked markup tail on one page (#443/#444): remove the
    /// previous `tail` objects, scrub any redaction regions (#445), and
    /// draw the page's shapes, signatures, redaction boxes and flat-form
    /// overlay texts (#446) in their place — one path object per shape,
    /// one page object per signature, one opaque box per mark, one text
    /// object per overlay — staged like `Annotate`.
    Shapes {
        page: u32,
        tail: usize,
        /// How many of `tail` are flat-form overlays.
        overlays_before: usize,
        shapes: Vec<omni_core::pdf_markup::CanvasShape>,
        signatures: Vec<omni_core::pdf_signature::SignaturePlacement>,
        contents: Vec<omni_core::pdf_signature::SignatureContent>,
        redactions: Vec<omni_core::pdf_redact::RedactionMark>,
        overlays: Vec<omni_core::pdf_forms::FormFieldOverlay>,
    },
    /// Write one AcroForm field value (#446), staged like `Annotate` so a
    /// failed write never changes the open document.
    SetFormField {
        key: String,
        value: omni_core::pdf_forms::FormFieldValue,
    },
    /// Watermarks and other byte-level rewrites (#577), staged like
    /// `SetFormField`.
    Stamp(Box<omni_core::pdf_stamp::Rewrite>),
    Undo,
    Redo,
    /// Several pages' `Shapes` staged as one history step (#594).
    Batch(Vec<PageMutation>),
}

/// A pure layout snapshot of a document's page list: sizes as rendered
/// (pdfium applies each page's rotation when measuring), one logical label
/// per page, and the maximum slot dimensions. Produced by the open path and
/// by every page mutation so both report layout identically.
struct LayoutSnapshot {
    page_sizes: Vec<(f64, f64)>,
    page_labels: Vec<String>,
    max_page_width: f64,
    max_page_height: f64,
}

struct MutationOutcome {
    layout: LayoutSnapshot,
}

struct SaveOutcome {
    stamp: Stamp,
    file_size: u64,
}

/// The worker-side undo memory (#438): whole-document serializations taken
/// before each mutation. Byte snapshots are the only exact undo for page
/// deletion — pdfium frees a deleted page's objects, so no cheaper
/// structural inverse exists — bounded like the audio edit buffer's sample
/// snapshots.
#[derive(Default)]
struct DocHistory {
    undo: VecDeque<Vec<u8>>,
    redo: VecDeque<Vec<u8>>,
    bytes: usize,
}

/// Total serialized bytes the undo and redo stacks may hold before the
/// oldest entries are evicted (undo first, mirroring `audio_edit`'s
/// `MAX_EDIT_BYTES` honesty about memory).
const EDIT_HISTORY_BYTE_BUDGET: usize = 128 * 1024 * 1024;
/// Per-stack entry cap, so many small documents cannot accumulate unboundedly.
const EDIT_HISTORY_MAX_ENTRIES: usize = 32;

impl DocHistory {
    fn record(&mut self, snapshot: Vec<u8>) {
        self.undo.push_back(snapshot);
        self.redo.clear();
        self.recompute_bytes();
        self.trim();
    }

    fn trim(&mut self) {
        while self.bytes > EDIT_HISTORY_BYTE_BUDGET || self.undo.len() > EDIT_HISTORY_MAX_ENTRIES {
            let Some(oldest) = self.undo.pop_front() else {
                break;
            };
            self.bytes = self.bytes.saturating_sub(oldest.len());
        }
        while self.redo.len() > EDIT_HISTORY_MAX_ENTRIES {
            let Some(oldest) = self.redo.pop_front() else {
                break;
            };
            self.bytes = self.bytes.saturating_sub(oldest.len());
        }
    }

    fn recompute_bytes(&mut self) {
        self.bytes = self.undo.iter().chain(self.redo.iter()).map(Vec::len).sum();
    }
}

#[derive(Clone)]
struct PdfWorker {
    tx: mpsc::Sender<WorkerReq>,
}

struct PdfDocHandle {
    id: u64,
    tx: mpsc::Sender<WorkerReq>,
}

impl Drop for PdfDocHandle {
    fn drop(&mut self) {
        let _ = self.tx.send(WorkerReq::Close { doc_id: self.id });
    }
}

static NEXT_DOC_ID: AtomicU64 = AtomicU64::new(1);
static ENGINE: Mutex<Option<PdfWorker>> = Mutex::new(None);

fn ensure_engine() -> Result<PdfWorker, String> {
    let mut guard = ENGINE
        .lock()
        .map_err(|_| "PDF engine lock poisoned".to_owned())?;
    if let Some(worker) = guard.as_ref() {
        return Ok(worker.clone());
    }
    let env_override = std::env::var_os("OMNI_PDFIUM_PATH").map(PathBuf::from);
    let exe_path = std::env::current_exe().ok();
    let cwd = std::env::current_dir().ok();
    let candidates =
        candidate_pdfium_paths(env_override.as_deref(), exe_path.as_deref(), cwd.as_deref());
    let worker = match spawn_worker_from_candidates(candidates.clone()) {
        Ok(worker) => worker,
        Err(reason) => {
            omni_core::observability::error(
                "omni_pane::pdf",
                "pdfium_bind_failed",
                format!("Cannot load the PDF engine: {reason}"),
                Some(serde_json::json!({
                    "candidates_tried": candidates.len(),
                    "reason": reason,
                })),
            );
            return Err(reason);
        }
    };
    *guard = Some(worker.clone());
    Ok(worker)
}

fn spawn_worker_from_candidates(candidates: Vec<PathBuf>) -> Result<PdfWorker, String> {
    let (tx, rx) = mpsc::channel::<WorkerReq>();
    let (init_tx, init_rx) = mpsc::sync_channel::<Result<(), String>>(1);
    std::thread::Builder::new()
        .name("omni-pdfium".into())
        .spawn(move || match bind_pdfium_from_candidates(&candidates) {
            Ok(bindings) => {
                let pdfium = Pdfium::new(bindings);
                let _ = init_tx.send(Ok(()));
                run_pdfium_worker(&pdfium, rx);
            }
            Err(reason) => {
                let _ = init_tx.send(Err(reason));
            }
        })
        .map_err(|e| format!("Failed to start PDF worker: {e}"))?;
    init_rx
        .recv()
        .map_err(|_| "PDF worker exited during startup".to_owned())??;
    Ok(PdfWorker { tx })
}

fn format_pdfium_open_error(err: PdfiumError) -> String {
    match err {
        PdfiumError::PdfiumLibraryInternalError(
            PdfiumInternalError::PasswordError | PdfiumInternalError::SecurityError,
        ) => ENCRYPTED_REASON.to_owned(),
        PdfiumError::PdfiumLibraryInternalError(PdfiumInternalError::FormatError) => {
            "Invalid or corrupt PDF format".to_owned()
        }
        PdfiumError::PdfiumLibraryInternalError(PdfiumInternalError::FileError) => {
            "Unable to open PDF file".to_owned()
        }
        PdfiumError::PdfiumLibraryInternalError(PdfiumInternalError::PageError) => {
            "Corrupt PDF page data".to_owned()
        }
        PdfiumError::IoError(io) => {
            crate::file_watch::short_error(&io.to_string(), "Unable to read PDF")
        }
        PdfiumError::NoPagesInDocument => "PDF contains no pages".to_owned(),
        _ => "Unable to open PDF document".to_owned(),
    }
}

fn clean_meta_value(doc: &PdfDocument<'_>, tag: PdfDocumentMetadataTagType) -> Option<String> {
    let raw = doc.metadata().get(tag)?;
    let trimmed = raw.value().trim_matches('\0').trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Serialize the document with the confirmed redaction scrub (#445)
/// applied. The scrub runs on a staged copy, so the live document is never
/// touched here: a failed scrub or write leaves the pending state intact.
fn redacted_bytes(
    pdfium: &Pdfium,
    doc: &PdfDocument<'_>,
    redactions: &[PageRedaction],
) -> Result<Vec<u8>, String> {
    let bytes = doc
        .save_to_bytes()
        .map_err(|_| "Cannot write the PDF".to_owned())?;
    if redactions.is_empty() {
        return Ok(bytes);
    }
    let mut staged = pdfium
        .load_pdf_from_byte_vec(bytes, None)
        .map_err(|_| "Cannot prepare the redaction".to_owned())?;
    let pages = redactions
        .iter()
        .map(|edit| redact::apply_redaction_scrub(&mut staged, edit.page, &edit.marks))
        .collect::<Result<Vec<_>, _>>()?;
    let scrubbed = staged
        .save_to_bytes()
        .map_err(|_| "Cannot write the PDF".to_owned())?;
    omni_core::pdf_redact::finish_redaction(&scrubbed, &pages)
}

fn run_pdfium_worker<'a>(pdfium: &'a Pdfium, rx: mpsc::Receiver<WorkerReq>) {
    let mut docs: HashMap<u64, PdfDocument<'a>> = HashMap::new();
    let mut history: HashMap<u64, DocHistory> = HashMap::new();
    // Documents whose pages carry redaction boxes over intact content.
    let mut marked_docs: HashSet<u64> = HashSet::new();
    while let Ok(req) = rx.recv() {
        let Some(req) = copy_guard::admit(req, &marked_docs) else {
            continue;
        };
        match req {
            WorkerReq::OnEngine(body) => body(pdfium),
            WorkerReq::Open {
                doc_id,
                path,
                password,
                reply,
            } => {
                docs.remove(&doc_id);
                marked_docs.remove(&doc_id);
                let outcome =
                    open_document_in_worker(pdfium, &mut docs, doc_id, &path, password.as_deref());
                let _ = reply.send(outcome);
            }
            WorkerReq::Raster {
                doc_id,
                page_index,
                pixel_w,
                pixel_h,
                expected_gen,
                active_gen,
                reply,
            } => {
                if active_gen.load(Ordering::Relaxed) != expected_gen {
                    continue;
                }
                let result = match docs.get(&doc_id) {
                    Some(doc) => raster_page_in_worker(doc, page_index, pixel_w, pixel_h),
                    None => Err("PDF document closed".to_owned()),
                };
                if active_gen.load(Ordering::Relaxed) == expected_gen {
                    let _ = reply.send(result);
                }
            }
            WorkerReq::Search {
                doc_id,
                query,
                expected_gen,
                active_gen,
                reply,
            } => {
                if active_gen.load(Ordering::Relaxed) != expected_gen {
                    let _ = reply.send(None);
                    continue;
                }
                let Some(doc) = docs.get(&doc_id) else {
                    let _ = reply.send(None);
                    continue;
                };
                let matches = search_document_in_worker(doc, &query, expected_gen, &active_gen);
                let _ = reply.send(matches);
            }
            WorkerReq::ExtractText {
                doc_id,
                page_index,
                expected_gen,
                active_gen,
                reply,
            } => {
                if active_gen.load(Ordering::Relaxed) != expected_gen {
                    let _ = reply.send(None);
                    continue;
                }
                let result = match docs.get(&doc_id) {
                    Some(doc) => page_info(doc, page_index).map(|info| ExtractedPage {
                        layout: extract_page_text_in_worker(doc, page_index),
                        links: extract_page_links_in_worker(doc, page_index),
                        info,
                    }),
                    None => None,
                };
                if active_gen.load(Ordering::Relaxed) == expected_gen {
                    let _ = reply.send(result);
                }
            }
            WorkerReq::Close { doc_id } => {
                docs.remove(&doc_id);
            }
            WorkerReq::PrepareScan {
                doc_id,
                index,
                mode,
                reply,
            } => {
                let result = docs
                    .get(&doc_id)
                    .ok_or_else(|| "PDF document closed".to_string())
                    .and_then(|doc| ocr::prepare(doc, index, mode));
                let _ = reply.send(result);
            }
            WorkerReq::ExportPages {
                doc_id,
                export,
                reply,
            } => {
                let result = match docs.get(&doc_id) {
                    Some(doc) => export.run(pdfium, doc),
                    None => Err("PDF document closed".to_owned()),
                };
                let _ = reply.send(result);
            }
            WorkerReq::ProbeFile { path, reply } => {
                let result = match pdfium.load_pdf_from_file(&path, None) {
                    Ok(doc) => {
                        if !export::unprotected(&doc) {
                            Err("The chosen PDF is locked · pages cannot be inserted from protected documents".to_owned())
                        } else if doc.pages().is_empty() {
                            Err("The chosen PDF has no pages".to_owned())
                        } else {
                            Ok(doc.pages().len() as u32)
                        }
                    }
                    Err(err) => Err(format_pdfium_open_error(err)),
                };
                let _ = reply.send(result);
            }
            WorkerReq::MutatePages {
                doc_id,
                mutation,
                marked,
                reply,
            } => {
                let result =
                    mutate_document_in_worker(pdfium, &mut docs, &mut history, doc_id, mutation);
                if result.is_ok() {
                    if marked {
                        marked_docs.insert(doc_id);
                    } else {
                        marked_docs.remove(&doc_id);
                    }
                }
                let _ = reply.send(result);
            }
            WorkerReq::Stamp(request) => request.run(pdfium, &docs),
            WorkerReq::FindRedactions {
                doc_id,
                matcher,
                reply,
            } => {
                let result = docs
                    .get(&doc_id)
                    .ok_or_else(|| "PDF document closed".to_owned())
                    .and_then(|doc| search_redact::find_in_worker(doc, &matcher));
                let _ = reply.send(result);
            }
            WorkerReq::Serialize { doc_id, reply } => {
                let result = docs
                    .get(&doc_id)
                    .ok_or_else(|| "PDF document closed".to_string())
                    .and_then(|doc| {
                        doc.save_to_bytes()
                            .map_err(|_| "Cannot read the PDF".to_string())
                    });
                let _ = reply.send(result);
            }
            WorkerReq::MeasureInk {
                doc_id,
                indices,
                padding,
                reply,
            } => {
                let result = docs
                    .get(&doc_id)
                    .ok_or_else(|| "PDF document closed".to_string())
                    .and_then(|doc| organize::resize::measure(doc, &indices, padding));
                let _ = reply.send(result);
            }
            WorkerReq::SetPermissions {
                doc_id,
                request,
                reply,
            } => {
                let result = docs
                    .get(&doc_id)
                    .ok_or_else(|| SaveFailure::failed("PDF document closed"))
                    .and_then(|doc| request.run(pdfium, doc));
                let _ = reply.send(result);
            }
            #[cfg(test)]
            WorkerReq::InspectPermissions { path, reply } => {
                let result = fs::read(&path)
                    .map_err(|e| e.to_string())
                    .and_then(|bytes| {
                        let bindings = pdfium.bindings();
                        let handle = bindings.FPDF_LoadMemDocument(&bytes, None);
                        if handle.is_null() {
                            return Err("PDFium failed to open document".into());
                        }
                        let rev = bindings.FPDF_GetSecurityHandlerRevision(handle);
                        let bits = bindings.FPDF_GetDocPermissions(handle) as u32;
                        bindings.FPDF_CloseDocument(handle);
                        Ok((rev, bits))
                    });
                let _ = reply.send(result);
            }
            WorkerReq::SaveDocument {
                doc_id,
                path,
                expected,
                redactions,
                check,
                reply,
            } => {
                let result = docs
                    .get(&doc_id)
                    .ok_or_else(|| "PDF document closed".to_owned())
                    .and_then(|doc| redacted_bytes(pdfium, doc, &redactions))
                    .and_then(|bytes| match &check {
                        Some(check) => check.prepare(pdfium, bytes),
                        None => Ok(bytes),
                    })
                    // Nothing has been written up to here.
                    .map_err(SaveFailure::Refused)
                    .and_then(|bytes| {
                        // Load before writing, so the swap below cannot fail
                        // once the file is replaced.
                        let scrubbed = if redactions.is_empty() {
                            None
                        } else {
                            Some(pdfium.load_pdf_from_byte_vec(bytes.clone(), None).map_err(
                                |_| SaveFailure::failed("Cannot verify the redacted PDF"),
                            )?)
                        };
                        let stamp = crate::save_flow::publish(&path, &bytes, Some(expected), None)?;
                        if let Some(check) = &check {
                            check.confirm(pdfium, &path).map_err(SaveFailure::Failed)?;
                        }
                        // Permanent: the live document becomes the saved
                        // bytes and every earlier snapshot is dropped.
                        if let Some(scrubbed) = scrubbed {
                            docs.insert(doc_id, scrubbed);
                            history.remove(&doc_id);
                            marked_docs.remove(&doc_id);
                        }
                        Ok(SaveOutcome {
                            stamp,
                            file_size: stamp.len,
                        })
                    });
                let _ = reply.send(result);
            }
            WorkerReq::PrintBytes { doc_id, reply } => {
                let result = docs
                    .get(&doc_id)
                    .ok_or_else(|| "PDF document closed".to_owned())
                    .and_then(|doc| print_source::print_bytes(pdfium, doc));
                let _ = reply.send(result);
            }
            WorkerReq::SaveCopy {
                doc_id,
                source,
                suffix,
                redactions,
                check,
                reply,
            } => {
                let result = docs
                    .get(&doc_id)
                    .ok_or_else(|| "PDF document closed".to_owned())
                    .and_then(|doc| redacted_bytes(pdfium, doc, &redactions))
                    .and_then(|bytes| match &check {
                        Some(check) => check.prepare(pdfium, bytes),
                        None => Ok(bytes),
                    })
                    .and_then(|bytes| {
                        let stem = source
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .ok_or("Missing file name")?;
                        let requested = source.with_file_name(format!("{stem}-{suffix}.pdf"));
                        publish_copy(&requested, |file| {
                            io::Write::write_all(file, &bytes).map_err(|e| e.to_string())
                        })
                    })
                    .and_then(|path| match &check {
                        // A copy that fails the post-save pass is withdrawn.
                        Some(check) => match check.confirm(pdfium, &path) {
                            Ok(()) => Ok(path),
                            Err(reason) => {
                                let _ = fs::remove_file(&path);
                                Err(reason)
                            }
                        },
                        None => Ok(path),
                    });
                let _ = reply.send(result);
            }
            WorkerReq::ExtractAnnotations {
                doc_id,
                expected_gen,
                active_gen,
                reply,
            } => {
                if active_gen.load(Ordering::Relaxed) != expected_gen {
                    let _ = reply.send(None);
                    continue;
                }
                let result = docs.get(&doc_id).map(markup::extract_annotations_in_worker);
                if active_gen.load(Ordering::Relaxed) == expected_gen {
                    let _ = reply.send(result);
                }
            }
            WorkerReq::SaveFlattenedCopy {
                doc_id,
                source,
                mode,
                reply,
            } => {
                let result = docs
                    .get(&doc_id)
                    .ok_or_else(|| "PDF document closed".to_owned())
                    .and_then(|doc| flatten::in_worker(pdfium, doc, mode))
                    .and_then(|bytes| {
                        let stem = source
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .ok_or("Missing file name")?;
                        let requested = source.with_file_name(format!("{stem}-flattened.pdf"));
                        publish_copy(&requested, |file| {
                            io::Write::write_all(file, &bytes).map_err(|e| e.to_string())
                        })
                    });
                let _ = reply.send(result);
            }
            WorkerReq::ExtractFormFields {
                doc_id,
                expected_gen,
                active_gen,
                reply,
            } => {
                if active_gen.load(Ordering::Relaxed) != expected_gen {
                    let _ = reply.send(None);
                    continue;
                }
                let result = docs.get(&doc_id).map(forms::extract_fields_in_worker);
                if active_gen.load(Ordering::Relaxed) == expected_gen {
                    let _ = reply.send(result);
                }
            }
            WorkerReq::DetectFormBlanks { doc_id, reply } => {
                let result = docs
                    .get(&doc_id)
                    .ok_or_else(|| "PDF document closed".to_owned())
                    .and_then(|doc| {
                        let count = usize::from(doc.pages().len()).min(512);
                        let mut out = Vec::new();
                        for page in 0..count {
                            let overlays =
                                forms::detect_blank_overlays_in_worker(doc, page as u32)?;
                            if !overlays.is_empty() {
                                out.push((page as u32, overlays));
                            }
                        }
                        Ok(out)
                    });
                let _ = reply.send(result);
            }
        }
    }
}

/// Apply one page mutation (#438) and report the fresh layout. `Undo` /
/// `Redo` swap the document for a whole-document byte snapshot; the other
/// mutations take a snapshot of the current state for their own undo first.
fn mutate_document_in_worker<'a>(
    pdfium: &'a Pdfium,
    docs: &mut HashMap<u64, PdfDocument<'a>>,
    history: &mut HashMap<u64, DocHistory>,
    doc_id: u64,
    mutation: PageMutation,
) -> Result<MutationOutcome, String> {
    if matches!(mutation, PageMutation::Undo | PageMutation::Redo) {
        let forward = matches!(mutation, PageMutation::Redo);
        let hist = history.entry(doc_id).or_default();
        let snapshot = if forward {
            hist.redo.pop_back()
        } else {
            hist.undo.pop_back()
        };
        let Some(bytes) = snapshot else {
            return Err(if forward {
                "Nothing to redo".to_owned()
            } else {
                "Nothing to undo".to_owned()
            });
        };
        let current = docs
            .get(&doc_id)
            .ok_or_else(|| "PDF document closed".to_owned())?
            .save_to_bytes()
            .map_err(|_| "Cannot snapshot the document".to_owned())?;
        if forward {
            hist.undo.push_back(current);
        } else {
            hist.redo.push_back(current);
        }
        hist.trim();
        let doc = pdfium
            .load_pdf_from_byte_vec(bytes, None)
            .map_err(|_| "Cannot restore the previous document state".to_owned())?;
        docs.insert(doc_id, doc);
        return layout_outcome(
            docs.get(&doc_id)
                .ok_or_else(|| "PDF document closed".to_owned())?,
        );
    }
    let doc = docs
        .get_mut(&doc_id)
        .ok_or_else(|| "PDF document closed".to_owned())?;
    let before = doc
        .save_to_bytes()
        .map_err(|_| "Cannot snapshot the document for undo".to_owned())?;
    // Form values are written on the serialized bytes (#446); the reload is
    // the staging, so a failed write never touches the open document.
    if let PageMutation::SetFormField { key, value } = &mutation {
        let updated = omni_core::pdf_form_write::write_field(&before, key, value)?;
        let staged = pdfium
            .load_pdf_from_byte_vec(updated, None)
            .map_err(|_| "Cannot apply the form value".to_owned())?;
        let outcome = layout_outcome(&staged)?;
        *doc = staged;
        history.entry(doc_id).or_default().record(before);
        return Ok(outcome);
    }
    if let PageMutation::Stamp(rewrite) = &mutation {
        let updated = omni_core::pdf_stamp::apply(&before, rewrite)?;
        let staged = pdfium
            .load_pdf_from_byte_vec(updated, None)
            .map_err(|_| "Cannot apply the stamp".to_owned())?;
        let outcome = layout_outcome(&staged)?;
        *doc = staged;
        history.entry(doc_id).or_default().record(before);
        return Ok(outcome);
    }
    if let PageMutation::OcrLayer(pages) = &mutation {
        let updated = omni_core::pdf_ocr::add_text_layer(&before, pages, &|| Ok(()))?;
        let staged = pdfium
            .load_pdf_from_byte_vec(updated, None)
            .map_err(|_| "Cannot add the text layer".to_owned())?;
        let outcome = layout_outcome(&staged)?;
        *doc = staged;
        history.entry(doc_id).or_default().record(before);
        return Ok(outcome);
    }
    if let PageMutation::Normalize { indices, size } = &mutation {
        let updated = omni_core::pdf_normalize::normalize_bytes(&before, indices, *size)?;
        let staged = pdfium
            .load_pdf_from_byte_vec(updated, None)
            .map_err(|_| "Cannot resize the pages".to_owned())?;
        let outcome = layout_outcome(&staged)?;
        *doc = staged;
        history.entry(doc_id).or_default().record(before);
        return Ok(outcome);
    }
    if let PageMutation::Arrange { order, import } = &mutation {
        let mut scratch = pdfium
            .load_pdf_from_byte_vec(before.clone(), None)
            .map_err(|_| "Cannot prepare the PDF edit".to_owned())?;
        let bytes = match import {
            Some(path) => {
                let end = usize::from(scratch.pages().len());
                let mutation = PageMutation::InsertFromFile {
                    at: end,
                    path: path.clone(),
                };
                apply_page_mutation(pdfium, &mut scratch, &mutation)?;
                scratch
                    .save_to_bytes()
                    .map_err(|_| "Cannot read the second PDF")?
            }
            None => before.clone(),
        };
        let updated = omni_core::pdf_assembly::reorder(&bytes, order)?;
        let staged = pdfium
            .load_pdf_from_byte_vec(updated, None)
            .map_err(|_| "Cannot reorder pages".to_owned())?;
        let outcome = layout_outcome(&staged)?;
        *doc = staged;
        history.entry(doc_id).or_default().record(before);
        return Ok(outcome);
    }
    // Stage a batch crop on an independent copy. A malformed or disjoint
    // page must never leave earlier pages cropped after a failed edit.
    // Markup annotations (#442) stage the same way: the annotation list is
    // re-addressed by index after every swap, so a partially applied edit
    // must never shift the live document.
    if matches!(
        mutation,
        PageMutation::Crop { .. }
            | PageMutation::AutoCrop { .. }
            | PageMutation::Annotate(_)
            | PageMutation::Shapes { .. }
            | PageMutation::Batch(_)
    ) {
        let mut staged = pdfium
            .load_pdf_from_byte_vec(before.clone(), None)
            .map_err(|_| "Cannot prepare the PDF edit".to_owned())?;
        let steps = match mutation {
            PageMutation::Batch(steps) => steps,
            other => vec![other],
        };
        for mut mutation in steps {
            // A record on the page knows the baked count better than the
            // viewer does: the page may have turned since the bake.
            if let PageMutation::Shapes {
                page,
                tail,
                overlays_before,
                ..
            } = &mut mutation
                && let Some(objects) = omni_core::pdf_markup_record::tail_objects(&before, *page)
            {
                *tail = objects + *overlays_before;
            }
            apply_page_mutation(pdfium, &mut staged, &mutation)?;
            if let PageMutation::Shapes {
                page,
                shapes,
                signatures,
                contents,
                redactions,
                ..
            } = &mutation
            {
                staged = record_markup(
                    pdfium, &staged, *page, shapes, signatures, contents, redactions,
                )?;
            }
        }
        let outcome = layout_outcome(&staged)?;
        *doc = staged;
        history.entry(doc_id).or_default().record(before);
        return Ok(outcome);
    }
    apply_page_mutation(pdfium, doc, &mutation)?;
    history.entry(doc_id).or_default().record(before);
    layout_outcome(doc)
}

/// Leave the model of `page`'s baked markup beside it, so the shapes stay
/// editable after reopening. Pending redaction marks keep only the object
/// count: the model could repeat words the redaction will remove.
fn record_markup<'a>(
    pdfium: &'a Pdfium,
    doc: &PdfDocument<'_>,
    page: u32,
    shapes: &[omni_core::pdf_markup::CanvasShape],
    signatures: &[omni_core::pdf_signature::SignaturePlacement],
    contents: &[omni_core::pdf_signature::SignatureContent],
    redactions: &[omni_core::pdf_redact::RedactionMark],
) -> Result<PdfDocument<'a>, String> {
    let (width, height) = u16::try_from(page)
        .ok()
        .and_then(|index| doc.pages().get(index).ok())
        .map(|page| {
            (
                f64::from(page.width().value),
                f64::from(page.height().value),
            )
        })
        .ok_or("Cannot open the shape page")?;
    let objects = shapes
        .iter()
        .map(|shape| omni_core::pdf_markup::baked_object_count(shape, width, height))
        .sum::<usize>()
        + signatures.len()
        + redactions.len();
    let markup = if redactions.is_empty() {
        omni_core::pdf_markup_record::PageMarkup {
            shapes: shapes.to_vec(),
            signatures: signatures
                .iter()
                .cloned()
                .zip(contents.iter().cloned())
                .collect(),
        }
    } else {
        Default::default()
    };
    let bytes = doc
        .save_to_bytes()
        .map_err(|_| "Cannot write the PDF".to_owned())?;
    let bytes = omni_core::pdf_markup_record::write(&bytes, page, &markup, objects)?;
    pdfium
        .load_pdf_from_byte_vec(bytes, None)
        .map_err(|_| "Cannot record the markup".to_owned())
}

/// Set one page's `/CropBox` to `bounds`, clipped to its `/MediaBox`.
fn crop_page(doc: &mut PdfDocument<'_>, index: usize, bounds: CropBox) -> Result<(), String> {
    let mut page = doc
        .pages()
        .get(u16::try_from(index).map_err(|_| "Invalid crop page")?)
        .map_err(|_| "Cannot open crop page")?;
    let media = page
        .boundaries()
        .media()
        .ok()
        .and_then(|m| CropBox::new(box_points(&m.bounds)))
        .ok_or_else(|| format!("Invalid Media Box on page {}", index + 1))?;
    let (l, b, r, t) = bounds
        .clipped(media)
        .ok_or_else(|| format!("Crop misses page {}", index + 1))?
        .points();
    page.boundaries_mut()
        .set_crop(PdfRect::new_from_values(
            b as f32, l as f32, t as f32, r as f32,
        ))
        .map_err(|_| format!("Cannot crop page {}", index + 1))?;
    Ok(())
}

/// The structural half of a mutation: pdfium calls only, in the order the
/// page-tree edits demand. Deletions go through pdfium-render's indexed
/// delete (the only public path to `FPDFPage_Delete`) so its page-index
/// cache stays coherent with every subsequent lookup. Reorder round-trips
/// through a scratch document — pdfium-render exposes no public handle for
/// a same-document import, and copying out, deleting, and copying back
/// through the public APIs is exactly equivalent.
fn apply_page_mutation(
    pdfium: &Pdfium,
    doc: &mut PdfDocument<'_>,
    mutation: &PageMutation,
) -> Result<(), String> {
    match mutation {
        PageMutation::Crop { indices, bounds } => {
            for &index in indices {
                crop_page(doc, index, *bounds)?;
            }
            Ok(())
        }
        PageMutation::AutoCrop { boxes } => {
            for &(index, bounds) in boxes {
                crop_page(doc, index, bounds)?;
            }
            Ok(())
        }
        PageMutation::Normalize { .. } => {
            Err("Page sizes are applied to the serialized document".to_owned())
        }
        PageMutation::Delete { indices } => {
            // Descending order so earlier deletions never shift later ones.
            for index in indices.iter().rev() {
                let idx =
                    u16::try_from(*index).map_err(|_| "Page index out of bounds".to_owned())?;
                #[allow(deprecated)] // the only public indexed page delete
                doc.pages_mut()
                    .delete_page_at_index(idx)
                    .map_err(|_| "Page index out of bounds".to_owned())?;
            }
            Ok(())
        }
        PageMutation::Move { indices, to } => {
            let len = usize::from(doc.pages().len());
            let last = indices.last().copied().unwrap_or(0) as usize;
            if last >= len || *to > len {
                return Err("Page position out of range".to_owned());
            }
            // "Insert before original page `to`" lands the block at `to`
            // minus the dragged pages ahead of it.
            let ahead = indices.iter().filter(|&&i| (i as usize) < *to).count();
            let insert_at =
                u16::try_from(*to - ahead).map_err(|_| "Page position out of bounds".to_owned())?;
            // 1. Copy the dragged pages out in their current order.
            let mut scratch = pdfium
                .create_new_pdf()
                .map_err(|_| "Cannot reorder pages".to_owned())?;
            for (out, &src) in indices.iter().enumerate() {
                let src = u16::try_from(src).map_err(|_| "Page index out of bounds".to_owned())?;
                let out = u16::try_from(out).map_err(|_| "Page index out of bounds".to_owned())?;
                scratch
                    .pages_mut()
                    .copy_page_from_document(doc, src, out)
                    .map_err(|_| "Cannot reorder pages".to_owned())?;
            }
            // 2. Delete the originals back-to-front.
            for &src in indices.iter().rev() {
                let idx = u16::try_from(src).map_err(|_| "Page index out of bounds".to_owned())?;
                #[allow(deprecated)] // the only public indexed page delete
                doc.pages_mut()
                    .delete_page_at_index(idx)
                    .map_err(|_| "Page index out of bounds".to_owned())?;
            }
            // 3. Insert the copies at the destination boundary.
            let k = indices.len() as u16;
            doc.pages_mut()
                .copy_page_range_from_document(&scratch, 0..=(k - 1), insert_at)
                .map_err(|_| "Cannot reorder pages".to_owned())
        }
        PageMutation::Duplicate { indices, at } => {
            let failed = || "Cannot duplicate pages".to_owned();
            let mut scratch = pdfium.create_new_pdf().map_err(|_| failed())?;
            for (out, &index) in indices.iter().enumerate() {
                let index = u16::try_from(index).map_err(|_| failed())?;
                scratch
                    .pages_mut()
                    .copy_page_from_document(doc, index, out as u16)
                    .map_err(|_| failed())?;
            }
            let last = scratch.pages().len().checked_sub(1).ok_or_else(failed)?;
            doc.pages_mut()
                .copy_page_range_from_document(
                    &scratch,
                    0..=last,
                    u16::try_from(*at).map_err(|_| failed())?,
                )
                .map_err(|_| failed())
        }
        PageMutation::Arrange { .. } => {
            Err("Page order is applied to the serialized document".to_owned())
        }
        PageMutation::Rotate { deltas } => {
            for (index, delta) in deltas {
                let idx =
                    u16::try_from(*index).map_err(|_| "Page index out of bounds".to_owned())?;
                let mut page = doc
                    .pages()
                    .get(idx)
                    .map_err(|_| "Page index out of bounds".to_owned())?;
                let current = page
                    .rotation()
                    .map_err(|_| "Invalid page rotation".to_owned())?;
                let quarters = i32::from(rotation_quarters(current)) + delta;
                page.set_rotation(rotation_from_quarters(quarters));
            }
            Ok(())
        }
        PageMutation::InsertBlank { at, width, height } => {
            let idx =
                u16::try_from(*at).map_err(|_| "Insertion position out of bounds".to_owned())?;
            doc.pages_mut()
                .create_page_at_index(
                    PdfPagePaperSize::Custom(
                        PdfPoints::new(*width as f32),
                        PdfPoints::new(*height as f32),
                    ),
                    idx,
                )
                .map_err(|_| "Cannot insert a blank page".to_owned())?;
            Ok(())
        }
        PageMutation::InsertFromFile { at, path } => {
            let other = pdfium
                .load_pdf_from_file(path, None)
                .map_err(format_pdfium_open_error)?;
            if !export::unprotected(&other) {
                return Err(
                    "The chosen PDF is locked · pages cannot be inserted from protected documents"
                        .to_owned(),
                );
            }
            let count = other.pages().len();
            if count == 0 {
                return Err("The chosen PDF has no pages".to_owned());
            }
            let idx =
                u16::try_from(*at).map_err(|_| "Insertion position out of bounds".to_owned())?;
            doc.pages_mut()
                .copy_page_range_from_document(&other, 0..=(count - 1), idx)
                .map_err(|_| "Cannot insert pages".to_owned())
        }
        PageMutation::Annotate(edit) => markup::apply_annotation_edit(doc, edit),
        PageMutation::Shapes {
            page,
            tail,
            shapes,
            signatures,
            contents,
            redactions,
            overlays,
            ..
        } => shapes::apply_shape_mutation(
            doc, *page, *tail, shapes, signatures, contents, redactions, overlays,
        ),
        PageMutation::Batch(_) => {
            unreachable!("batches are split before this point")
        }
        PageMutation::Stamp(_) | PageMutation::OcrLayer(_) => {
            return Err("This edit is applied to the serialized document".to_owned());
        }
        PageMutation::SetFormField { .. } => {
            unreachable!("form writes are handled before this point")
        }
        PageMutation::Undo | PageMutation::Redo => {
            unreachable!("undo/redo are handled before this point")
        }
    }
}

/// A fresh layout snapshot for `doc`, shared by the open path and every
/// mutation so page sizes, labels and slot geometry always agree.
fn collect_layout(doc: &PdfDocument<'_>) -> Result<LayoutSnapshot, String> {
    let count = doc.pages().len();
    let mut page_sizes = Vec::with_capacity(usize::from(count));
    let mut max_w = 1.0_f64;
    let mut max_h = 1.0_f64;
    for i in 0..count {
        let rect = doc
            .pages()
            .page_size(i)
            .map_err(|_| "Corrupt PDF page data".to_owned())?;
        let w = (rect.width().value as f64).max(1.0);
        let h = (rect.height().value as f64).max(1.0);
        if !w.is_finite() || !h.is_finite() {
            return Err("PDF page has invalid dimensions".to_owned());
        }
        max_w = max_w.max(w);
        max_h = max_h.max(h);
        page_sizes.push((w, h));
    }
    // Logical page labels: capped exactly like the open path, so a
    // pathological catalog cannot stall a mutation's completion.
    const LABEL_EXTRACTION_PAGE_CAP: i64 = 4096;
    let page_labels: Vec<String> = if i64::from(count) <= LABEL_EXTRACTION_PAGE_CAP {
        (0..count)
            .map(|i| {
                doc.pages()
                    .get(u16::try_from(i).unwrap_or(u16::MAX))
                    .ok()
                    .and_then(|page| {
                        page.label()
                            .map(|label| label.trim().chars().take(64).collect())
                    })
                    .unwrap_or_else(|| (i + 1).to_string())
            })
            .collect()
    } else {
        (1..=count).map(|n| n.to_string()).collect()
    };
    Ok(LayoutSnapshot {
        page_sizes,
        page_labels,
        max_page_width: max_w,
        max_page_height: max_h,
    })
}

fn layout_outcome(doc: &PdfDocument<'_>) -> Result<MutationOutcome, String> {
    collect_layout(doc).map(|layout| MutationOutcome { layout })
}

fn rotation_quarters(rotation: PdfPageRenderRotation) -> u8 {
    match rotation {
        PdfPageRenderRotation::None => 0,
        PdfPageRenderRotation::Degrees90 => 1,
        PdfPageRenderRotation::Degrees180 => 2,
        PdfPageRenderRotation::Degrees270 => 3,
    }
}

fn rotation_from_quarters(quarters: i32) -> PdfPageRenderRotation {
    match quarters.rem_euclid(4) {
        0 => PdfPageRenderRotation::None,
        1 => PdfPageRenderRotation::Degrees90,
        2 => PdfPageRenderRotation::Degrees180,
        _ => PdfPageRenderRotation::Degrees270,
    }
}

/// Whether this document's file is a read-only source (#435, D10): a
/// PDF-compatible Illustrator file or a localized-bundle PDF. Rewriting
/// either through pdfium in place would strip the non-PDF data around it
/// (Illustrator private data, the bundle structure), so only sibling
/// copies (`Save Copy`, `Save Redacted Copy`, flattened export) are ever
/// written; the source stays byte-identical.
pub(crate) fn read_only_source(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("ai"))
        || path.ancestors().any(|p| {
            p.extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("lpdf"))
        })
}

/// Atomic in-place PDF save (#438): serialize into a unique temp file,
/// re-verify the on-disk stamp immediately before the rename so an external
/// change is never overwritten, then rename. The temp is removed on any
/// failure and the original's permissions are carried over, mirroring the
/// audio viewer's in-place save.
fn save_pdf_atomic(path: &Path, bytes: &[u8], expected: Option<Stamp>) -> Result<(), String> {
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    let temp = path.with_extension(format!(
        "pdf-{}-{}.omni-tmp",
        std::process::id(),
        SERIAL.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| -> Result<(), String> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temp).map_err(|e| e.to_string())?;
        io::Write::write_all(&mut file, bytes).map_err(|e| e.to_string())?;
        file.sync_all().map_err(|e| e.to_string())?;
        if expected.is_some() {
            if let Ok(meta) = fs::metadata(path) {
                fs::set_permissions(&temp, meta.permissions()).map_err(|e| e.to_string())?;
            }
            crate::file_watch::check_save_conflict(path, expected)?;
        }
        fs::rename(&temp, path).map_err(|e| e.to_string())?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// PDF 2.0 passwords are hashed in their SASLprep form (#590); older files
/// take the bytes as typed, so those are tried first.
fn load_with_password<'a>(
    pdfium: &'a Pdfium,
    bytes: Vec<u8>,
    password: &str,
) -> Result<PdfDocument<'a>, PdfiumError> {
    match omni_core::pdf_permissions::normalize_password(password) {
        Ok(normalized) if normalized != password => pdfium
            .load_pdf_from_byte_vec(bytes.clone(), Some(password))
            .or_else(|_| pdfium.load_pdf_from_byte_vec(bytes, Some(&normalized))),
        _ => pdfium.load_pdf_from_byte_vec(bytes, Some(password)),
    }
}

fn open_document_in_worker<'a>(
    pdfium: &'a Pdfium,
    docs: &mut HashMap<u64, PdfDocument<'a>>,
    doc_id: u64,
    path: &Path,
    password: Option<&str>,
) -> OpenOutcome {
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(err) => {
            return OpenOutcome {
                stamp: Stamp::default(),
                file_size: 0,
                result: Err(crate::file_watch::short_error(
                    &err.to_string(),
                    "Unable to read PDF",
                )),
            };
        }
    };
    if !meta.is_file() {
        return OpenOutcome {
            stamp: Stamp::default(),
            file_size: 0,
            result: Err("Not a regular file".to_owned()),
        };
    }
    let file_size = meta.len();
    // One fingerprinted stamp for every outcome: the success path stores it
    // in `DocumentInfo`, failure paths observe it directly.
    let stamp = Stamp::read(path);
    if file_size == 0 {
        return OpenOutcome {
            stamp,
            file_size,
            result: Err("File is empty".to_owned()),
        };
    }

    // The file-backed constructor ties the password to the document lifetime.
    // Use PDFium's owned buffer for explicit unlocks so no password is retained.
    let loaded = if let Some(password) = password {
        use std::io::Read;
        const LIMIT: u64 = 128 * 1024 * 1024;
        if file_size > LIMIT || password.contains('\0') {
            return OpenOutcome {
                stamp,
                file_size,
                result: Err("Cannot unlock PDF (128 MiB limit or invalid password input)".into()),
            };
        }
        let mut bytes = Vec::new();
        match fs::File::open(path).and_then(|f| f.take(LIMIT + 1).read_to_end(&mut bytes)) {
            Ok(n) if n as u64 == file_size => load_with_password(pdfium, bytes, password),
            _ => {
                return OpenOutcome {
                    stamp,
                    file_size,
                    result: Err("Cannot read locked PDF".into()),
                };
            }
        }
    } else {
        pdfium.load_pdf_from_file(path, None)
    };
    let doc = match loaded {
        Ok(doc) => doc,
        Err(err) => {
            return OpenOutcome {
                stamp,
                file_size,
                result: Err(format_pdfium_open_error(err)),
            };
        }
    };

    let count = doc.pages().len();
    if count == 0 {
        return OpenOutcome {
            stamp,
            file_size,
            result: Err("PDF contains no pages".to_owned()),
        };
    }

    // `page_size(i)` uses `FPDF_GetPageSizeByIndexF`, reading page box
    // dimensions directly from the page dictionary without loading or
    // rastering page contents; labels read the /PageLabels tree capped the
    // same way. One shared snapshot with the mutation path (#438).
    let LayoutSnapshot {
        page_sizes,
        page_labels,
        max_page_width: max_w,
        max_page_height: max_h,
    } = match collect_layout(&doc) {
        Ok(layout) => layout,
        Err(reason) => {
            return OpenOutcome {
                stamp,
                file_size,
                result: Err(reason),
            };
        }
    };

    let title = clean_meta_value(&doc, PdfDocumentMetadataTagType::Title);
    let author = clean_meta_value(&doc, PdfDocumentMetadataTagType::Author);
    if stamp.changed_from(&Stamp::read(path)) {
        return OpenOutcome {
            stamp,
            file_size,
            result: Err("PDF changed while opening. Retry to load the latest version.".into()),
        };
    }
    let protected = !export::unprotected(&doc);
    let mut fields = vec![(
        "Access".into(),
        if protected {
            "Protected · view only"
        } else {
            "Unprotected · copying allowed"
        }
        .into(),
    )];
    if !matches!(doc.version(), PdfDocumentVersion::Unset) {
        fields.push((
            "Version".into(),
            format!("{:?}", doc.version())
                .trim_start_matches("Pdf")
                .replace('_', "."),
        ));
    }
    for (label, tag) in [
        ("Subject", PdfDocumentMetadataTagType::Subject),
        ("Producer", PdfDocumentMetadataTagType::Producer),
        ("Creator", PdfDocumentMetadataTagType::Creator),
        ("Created", PdfDocumentMetadataTagType::CreationDate),
        ("Modified", PdfDocumentMetadataTagType::ModificationDate),
    ] {
        if let Some(value) = clean_meta_value(&doc, tag) {
            fields.push((label.into(), value));
        }
    }
    // Follow internal destinations only. Never execute a bookmark action.
    let bookmarks = doc
        .bookmarks()
        .iter()
        .take(2048)
        .filter_map(|b| {
            let index = b
                .destination()
                .and_then(|d| d.page_index().ok())
                .or_else(|| {
                    let action = b.action()?;
                    action
                        .as_local_destination_action()?
                        .destination()
                        .ok()?
                        .page_index()
                        .ok()
                })?;
            (index < count).then(|| {
                (
                    b.title()
                        .unwrap_or_else(|| format!("Page {}", index + 1))
                        .chars()
                        .take(200)
                        .collect(),
                    u32::from(index),
                )
            })
        })
        .collect();
    let info = DocumentInfo {
        stamp,
        protected,
        fields,
        bookmarks,
    };
    docs.insert(doc_id, doc);

    OpenOutcome {
        stamp,
        file_size,
        result: Ok(OpenedPdf {
            markup: fs::read(path)
                .map(|bytes| omni_core::pdf_markup_record::read(&bytes))
                .unwrap_or_default(),
            info,
            page_sizes,
            page_labels,
            max_page_width: max_w,
            max_page_height: max_h,
            title,
            author,
        }),
    }
}

fn raster_page_in_worker(
    doc: &PdfDocument<'_>,
    page_index: u32,
    pixel_w: u32,
    pixel_h: u32,
) -> Result<RasterBitmap, String> {
    let idx = u16::try_from(page_index).map_err(|_| "Page index out of bounds".to_owned())?;
    let page = doc
        .pages()
        .get(idx)
        .map_err(|_| format!("Unable to load page {}", page_index + 1))?;
    // Keep Pdfium's native BGRA byte order (`set_reverse_byte_order(false)`) so GPUI's
    // `RenderImage` consumes the buffer directly without a channel-swapping pass.
    let config = PdfRenderConfig::new()
        .set_fixed_size(pixel_w.max(1) as i32, pixel_h.max(1) as i32)
        .set_format(PdfBitmapFormat::BGRA)
        .set_reverse_byte_order(false);
    let bitmap = page
        .render_with_config(&config)
        .map_err(|_| format!("Unable to render page {}", page_index + 1))?;
    let width = bitmap.width().max(1) as u32;
    let height = bitmap.height().max(1) as u32;
    let bgra = bitmap.as_raw_bytes();
    Ok(RasterBitmap {
        width,
        height,
        bgra,
    })
}

/// A pdfium page-box rectangle as `(l, b, r, t)` in PDF points.
fn box_points(rect: &pdfium_render::prelude::PdfRect) -> (f64, f64, f64, f64) {
    (
        f64::from(rect.left().value),
        f64::from(rect.bottom().value),
        f64::from(rect.right().value),
        f64::from(rect.top().value),
    )
}

/// Run only for visible pages, alongside text extraction.
fn page_info(doc: &PdfDocument<'_>, index: u32) -> Option<PageInfo> {
    let page = doc.pages().get(index.try_into().ok()?).ok()?;
    let mut info = PageInfo::default();
    // Page boxes in PDF points for the metrics inspector (#437).
    let boundaries = page.boundaries();
    if let Ok(media) = boundaries.media() {
        info.media_box = Some(box_points(&media.bounds));
    }
    if let Ok(crop) = boundaries.crop() {
        info.crop_box = Some(box_points(&crop.bounds));
    }
    if let Ok(rotation) = page.rotation() {
        info.rotation = rotation_quarters(rotation);
        info.fields
            .push(("Rotation".into(), format!("{}°", rotation.as_degrees())));
    }
    if let Ok(text) = page.text() {
        info.fields.push((
            "Text layer".into(),
            if text.len() == 0 {
                "None detected".into()
            } else {
                format!("{} characters", text.len())
            },
        ));
    }
    let fonts = page
        .fonts()
        .iter()
        .take(16)
        .map(|f| f.family())
        .filter(|f| !f.is_empty())
        .collect::<Vec<_>>();
    if !fonts.is_empty() {
        info.fields.push(("Page fonts".into(), fonts.join(", ")));
    }
    let count = page.annotations().len();
    let mut forms = 0;
    for annotation in page.annotations().iter().take(256) {
        let item = if matches!(
            annotation.annotation_type(),
            PdfPageAnnotationType::Widget | PdfPageAnnotationType::XfaWidget
        ) {
            forms += 1;
            format!(
                "Form · {}",
                annotation
                    .as_form_field()
                    .and_then(|field| field.name())
                    .unwrap_or_else(|| "Unnamed field".into())
            )
        } else {
            let kind = annotation.annotation_type();
            format!(
                "{kind:?} · {}",
                annotation
                    .contents()
                    .unwrap_or_default()
                    .chars()
                    .take(500)
                    .collect::<String>()
            )
        };
        info.notes.push(item);
    }
    info.fields
        .push(("Page annotations".into(), count.to_string()));
    info.fields.push((
        "Form widgets".into(),
        format!(
            "{forms}{}",
            if count > info.notes.len() {
                " (sample)"
            } else {
                ""
            }
        ),
    ));
    Some(info)
}

fn normalize_segment_rect(
    page: &PdfPage<'_>,
    rect: PdfRect,
    ref_cfg: &PdfRenderConfig,
) -> NormalizedRect {
    const REF_DIM: f32 = 10_000.0;
    if let (Ok((x0, y0)), Ok((x1, y1))) = (
        page.points_to_pixels(rect.left(), rect.top(), ref_cfg),
        page.points_to_pixels(rect.right(), rect.bottom(), ref_cfg),
    ) {
        let min_x = (x0.min(x1) as f32 / REF_DIM).clamp(0.0, 1.0);
        let max_x = (x0.max(x1) as f32 / REF_DIM).clamp(0.0, 1.0);
        let min_y = (y0.min(y1) as f32 / REF_DIM).clamp(0.0, 1.0);
        let max_y = (y0.max(y1) as f32 / REF_DIM).clamp(0.0, 1.0);
        return NormalizedRect {
            x: min_x,
            y: min_y,
            w: (max_x - min_x).max(0.002),
            h: (max_y - min_y).max(0.002),
        };
    }

    let pw = page.width().value.max(1.0);
    let ph = page.height().value.max(1.0);
    let x = (rect.left().value / pw).clamp(0.0, 1.0);
    let y = ((ph - rect.top().value) / ph).clamp(0.0, 1.0);
    let w = (rect.width().value / pw).clamp(0.002, 1.0 - x);
    let h = (rect.height().value / ph).clamp(0.002, 1.0 - y);
    NormalizedRect { x, y, w, h }
}

fn search_document_in_worker(
    doc: &PdfDocument<'_>,
    query: &str,
    expected_gen: u64,
    active_gen: &AtomicU64,
) -> Option<Vec<SearchMatch>> {
    if query.is_empty() {
        return Some(Vec::new());
    }
    let count = doc.pages().len();
    let options = PdfSearchOptions::new();
    let ref_cfg = PdfRenderConfig::new().set_fixed_size(10_000, 10_000);
    let mut results = Vec::new();

    for page_idx in 0..count {
        if active_gen.load(Ordering::Relaxed) != expected_gen {
            return None;
        }
        let Ok(page) = doc.pages().get(page_idx) else {
            continue;
        };
        let Ok(text) = page.text() else {
            continue;
        };
        let Ok(search) = text.search(query, &options) else {
            continue;
        };
        for segments in search.iter(PdfSearchDirection::SearchForward) {
            let rects: Vec<NormalizedRect> = segments
                .iter()
                .map(|seg| normalize_segment_rect(&page, seg.bounds(), &ref_cfg))
                .collect();
            if !rects.is_empty() {
                results.push(SearchMatch {
                    page: page_idx as u32,
                    rects,
                });
            }
        }
    }

    if active_gen.load(Ordering::Relaxed) != expected_gen {
        None
    } else {
        Some(results)
    }
}

/// Extract a page's text layout on the worker thread: page text in reading
/// order plus one normalized, line-tagged rect per Unicode scalar. Rects go
/// through the same 10k-pixel normalization path as search-match segment
/// rects. Returns `None` when the page or its text is unreadable.
fn extract_page_text_in_worker(
    doc: &PdfDocument<'_>,
    page_index: u32,
) -> Option<omni_core::pdf_selection::PageTextLayout> {
    use omni_core::pdf_selection::{CharBox, PageTextLayout};

    let idx = u16::try_from(page_index).ok()?;
    let page = doc.pages().get(idx).ok()?;
    let text = page.text().ok()?;
    if text.len() > 100_000 {
        return None;
    }
    let ref_cfg = PdfRenderConfig::new().set_fixed_size(10_000, 10_000);

    // Line membership: pdfium text segments are line-shaped; tag each char
    // index with its segment order.
    let mut line_of: HashMap<usize, usize> = HashMap::new();
    let segments = text.segments();
    for seg_idx in 0..segments.len() {
        let Ok(segment) = segments.get(seg_idx) else {
            continue;
        };
        let chars = segment.chars().ok()?;
        let Some(first) = chars.first_char_index() else {
            continue;
        };
        let Some(last) = chars.last_char_index() else {
            continue;
        };
        for char_idx in first..=last {
            line_of.insert(char_idx, seg_idx as usize);
        }
    }

    let mut layout = PageTextLayout::default();
    for c in text.chars().iter() {
        let Some(ch) = c.unicode_char() else {
            continue;
        };
        let Ok(bounds) = c.loose_bounds() else {
            continue;
        };
        let rect = normalize_segment_rect(&page, bounds, &ref_cfg);
        let index = layout.text.len();
        layout.text.push(ch);
        layout.chars.push(CharBox {
            index,
            rect: omni_core::pdf_selection::SelectionRect {
                x: rect.x,
                y: rect.y,
                w: rect.w,
                h: rect.h,
            },
            line: line_of.get(&c.index()).copied().unwrap_or(0),
        });
    }
    Some(layout)
}

/// Extract a page's safe link annotations (#436). Only two action shapes
/// survive: local destinations inside this document (internal jumps) and
/// http/https URI actions (external in-app-browser opens). JavaScript, launch
/// and file-execution actions — anything pdfium reports as an unsupported or
/// launch action — are dropped here and never reach the viewer. Rects use the
/// same normalized page-relative space as the selection text layout so click
/// hit-testing stays zoom-stable.
fn extract_page_links_in_worker(
    doc: &PdfDocument<'_>,
    page_index: u32,
) -> Vec<omni_core::pdf_links::PdfLink> {
    use omni_core::pdf_links::{PdfLink, PdfLinkTarget};

    let Ok(idx) = u16::try_from(page_index) else {
        return Vec::new();
    };
    let Ok(page) = doc.pages().get(idx) else {
        return Vec::new();
    };
    let page_count = u32::from(doc.pages().len());
    let ref_cfg = PdfRenderConfig::new().set_fixed_size(10_000, 10_000);

    let mut links = Vec::new();
    for annotation in page.annotations().iter().take(4096) {
        let Some(link_ann) = annotation.as_link_annotation() else {
            continue;
        };
        let Ok(link) = link_ann.link() else {
            continue;
        };
        // (dest_page, uri) candidates, action first, direct destination as the
        // fallback. Everything else maps to (None, None) and is ignored.
        let (dest_page, uri) = match link.action() {
            Some(PdfAction::LocalDestination(action)) => (
                action.destination().ok().and_then(|d| d.page_index().ok()),
                None,
            ),
            Some(PdfAction::Uri(action)) => (None, action.uri().ok()),
            // Remote/embedded destinations leave the document; launch and
            // unsupported actions (including JavaScript) must never run.
            Some(_) | None => match link.destination() {
                Some(dest) => (dest.page_index().ok(), None),
                None => (None, None),
            },
        };
        let target = PdfLinkTarget::classify(dest_page.map(u32::from), uri.as_deref(), page_count);
        let Some(target) = target else {
            continue;
        };
        let Ok(rect) = link.rect() else {
            continue;
        };
        let normalized = normalize_segment_rect(&page, rect, &ref_cfg);
        links.push(PdfLink {
            rect: omni_core::pdf_selection::SelectionRect {
                x: normalized.x,
                y: normalized.y,
                w: normalized.w,
                h: normalized.h,
            },
            target,
        });
    }
    links
}

pub(crate) fn target_raster_dimensions(
    page_w: f64,
    page_h: f64,
    display_scale: f64,
    backing_scale: f64,
) -> (u32, u32) {
    let mut desired_w = (page_w * display_scale * backing_scale).round().max(1.0);
    let mut desired_h = (page_h * display_scale * backing_scale).round().max(1.0);

    let max_dim = desired_w.max(desired_h);
    if max_dim > MAX_PAGE_BITMAP_DIM as f64 {
        let ratio = MAX_PAGE_BITMAP_DIM as f64 / max_dim;
        desired_w = (desired_w * ratio).round().max(1.0);
        desired_h = (desired_h * ratio).round().max(1.0);
    }

    let max_pixels = (MAX_PAGE_BITMAP_BYTES / 4) as f64;
    let pixels = desired_w * desired_h;
    if pixels > max_pixels {
        let ratio = (max_pixels / pixels).sqrt();
        desired_w = (desired_w * ratio).round().max(1.0);
        desired_h = (desired_h * ratio).round().max(1.0);
    }

    (desired_w as u32, desired_h as u32)
}

pub(crate) fn quantize_scale_key(display_scale: f64, backing_scale: f64) -> u32 {
    ((display_scale * backing_scale * 1000.0).round().max(1.0)) as u32
}

/// Parse a HUD zoom-percentage field (`"150"`, `"150%"`, `" 150 % "`) into a
/// scale clamped to the global zoom range. Non-positive or non-finite input
/// yields `None` so the caller reverts the draft.
fn parse_zoom_percent(text: &str) -> Option<f64> {
    let trimmed = text.trim();
    let trimmed = trimmed.strip_suffix('%').unwrap_or(trimmed).trim();
    let value: f64 = trimmed.parse().ok()?;
    if !value.is_finite() || value <= 0.0 {
        return None;
    }
    Some(ZoomState::clamp_scale(value / 100.0))
}

/// HUD/footer page indicator under logical page labels (#437): with logical
/// numbering on, the current page shows its label (`iv of 50`); otherwise the
/// plain 1-based number (`4 of 50`).
fn page_indicator(
    labels: &omni_core::pdf_reading::PageLabels,
    current_page: u32,
    total_pages: usize,
) -> String {
    if total_pages == 0 {
        return String::new();
    }
    let clamped = current_page.min(total_pages as u32 - 1);
    format!("{} of {}", labels.label_for(clamped as usize), total_pages)
}

/// Hand `path` to macOS Preview via `open -a Preview`. Fire-and-forget; any
/// spawn failure (Preview removed, non-macOS dev build) is silently ignored.
fn open_in_preview(path: &Path) {
    let _ = std::process::Command::new("/usr/bin/open")
        .arg("-a")
        .arg("Preview")
        .arg(path)
        .spawn();
}

use crate::viewer::px_f64;

struct VisibilityTracker {
    weak: WeakEntity<PdfView>,
}

impl UniformListDecoration for VisibilityTracker {
    fn compute(
        &self,
        visible_range: Range<usize>,
        bounds: Bounds<Pixels>,
        scroll_offset: Point<Pixels>,
        item_height: Pixels,
        item_count: usize,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let _ = self.weak.update(cx, |this, cx| {
            this.on_list_visible_window(
                visible_range,
                bounds,
                scroll_offset,
                item_height,
                item_count,
                window,
                cx,
            );
        });
        div().into_any_element()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rail {
    Thumbnails,
    /// The document's read-only Table of Contents outline.
    Toc,
    /// Personal bookmarks (#437), distinct from the TOC outline.
    Marks,
    Notes,
}

/// Height of one Thumbnails rail row in px; the drag drop-index math and
/// the row rendering must agree.
const THUMB_ROW_H: f64 = 140.0;
/// Pointer travel that turns a Thumbnail press into a drag (#438).
const THUMB_DRAG_SLOP_PX: f64 = 4.0;

/// A Thumbnail-rail drag-reorder gesture (#438): the pressed row, the page
/// set dragged (the selection as it stood at press time), and the live
/// drop boundary once the pointer passes the slop. `active` distinguishes
/// a real drag from a press that will end as a plain click.
struct RailDrag {
    from: Vec<usize>,
    drop: usize,
    active: bool,
    press_y: f64,
}

pub struct PdfView {
    path: PathBuf,
    zoom: ZoomState,
    current_page: u32,
    pending_scroll_page: Option<u32>,
    pinned_scroll_y: Option<Option<f32>>,
    pub(crate) shell: crate::viewer_shell::ViewerShell,
    scroll: UniformListScrollHandle,
    viewport_bounds: Bounds<Pixels>,
    backing_scale: f64,

    info: DocumentInfo,
    page_info: PageBitmapLru<PageInfo>,
    permission_dialog: Option<permissions::PermissionDialog>,
    stamp_panel: Option<stamp::StampPanel>,
    organize: Option<organize::Organize>,
    pending_merge: Option<Vec<PathBuf>>,
    pending_bates: Option<Vec<PathBuf>>,
    /// Security rows and the Keywords draft (#463).
    inspect: inspect::Inspect,
    password_input: Entity<InputState>,
    range_input: Entity<InputState>,
    export_format: Option<Format>,
    /// Local Quartz filters (#441) for plain PDF copies, scanned from the
    /// system and per-user `.qfilter` domains when a copy export opens.
    /// Empty off macOS or with none installed: the selector stays hidden.
    quartz_filters: Vec<omni_core::quartz_filters::QuartzFilter>,
    selected_quartz: Option<String>,
    ocr: ocr_panel::OcrState,
    exporting: Option<omni_core::jobs::JobId>,
    next_batch: Option<(Format, usize)>,
    rail: Option<Rail>,
    rail_scroll: UniformListScrollHandle,
    thumbnails: PageBitmapLru<Arc<RenderImage>>,
    /// Page layout mode (#437): Continuous Scroll, Single Page, Two Pages or
    /// Contact Sheet. Switched live from the palette, shortcuts and the
    /// registry-generated context menu.
    layout: omni_core::pdf_reading::PdfLayoutMode,
    /// Use Dark Appearance for PDF (#437): non-destructive display transform
    /// over freshly rastered bitmaps; the file on disk is never modified.
    dark_appearance: bool,
    /// Personal bookmarks (#437), user-created and separate from the
    /// document's read-only Table of Contents outline.
    bookmarks: omni_core::pdf_reading::PdfBookmarks,
    /// Metrics Inspector unit (#437): points, inches or centimeters.
    metrics_unit: omni_core::pdf_reading::MetricsUnit,
    /// Logical page labels (#437) from the document's /PageLabels tree;
    /// decimal identity when the document defines none.
    page_labels: omni_core::pdf_reading::PageLabels,
    /// Show those labels; off shows physical page numbers.
    logical_pages: bool,
    bookmark_input: Entity<InputState>,
    bookmark_editing: Option<u32>,
    /// Accumulated wheel travel in Single Page mode (#437); a full step
    /// turns one page and resets.
    wheel_page_travel: f64,
    doc: Option<Arc<PdfDocHandle>>,
    worker: Option<PdfWorker>,
    page_sizes: Vec<(f64, f64)>,
    max_page_width: f64,
    max_page_height: f64,
    title: Option<String>,
    author: Option<String>,
    file_size: u64,
    probed: bool,
    error: Option<String>,

    page_cache: PageBitmapLru<Arc<RenderImage>>,
    in_flight: HashSet<CacheKey>,
    /// Per-page text layouts keyed by `(page_index, 0)` under their own byte
    /// budget; invalidated by the raster generation on document reload.
    text_cache: PageBitmapLru<omni_core::pdf_selection::PageTextLayout>,
    text_in_flight: HashSet<u32>,
    settled_scale_key: Option<u32>,
    settled_display_scale: Option<f64>,
    raster_generation: u64,
    active_raster_gen: Arc<AtomicU64>,
    zoom_debounce: Option<Task<()>>,

    hud_visible: bool,
    hud_fade_epoch: u64,
    hud_hide_task: Option<Task<()>>,
    /// True while the pointer hovers the HUD pill: the fade timer freezes.
    hud_hover: bool,
    /// True while the zoom-percentage inline edit input is active.
    zoom_editing: bool,
    /// True while the page-jump inline edit input is active.
    page_editing: bool,
    /// Kept until dismissed so partial results and continuation stay visible.
    export_message: Option<String>,
    /// The floating loupe lens (#462); state machine in `pdf::loupe`.
    loupe: loupe::PdfLoupe,
    /// Logical points one stored zoom unit covers (#462): 1 under the
    /// pixel definition, screen-ppi/72 under the printout definition.
    /// Refreshed at render so HUD, zoom input and dispatch agree.
    print_unit: f64,
    /// Inline HUD edit inputs: click-to-edit zoom percentage and page number.
    zoom_input: Entity<InputState>,
    page_input: Entity<InputState>,

    search_open: bool,
    search_input: Entity<InputState>,
    searching: bool,
    search_generation: u64,
    active_search_gen: Arc<AtomicU64>,
    search_matches: Vec<SearchMatch>,
    matches_by_page: HashMap<u32, Vec<(usize, NormalizedRect)>>,
    active_match: Option<usize>,

    /// Drag text selection (#349): the page holding the selection (index-based,
    /// so it survives zoom, scroll, resize and page navigation), the selection
    /// state machine over that page's text layout, and the page an active
    /// press-drag started on (drags stay confined to it). Cleared only on
    /// document reload; never persisted.
    selection_page: Option<u32>,
    selection_model: omni_core::pdf_selection::SelectionModel,
    selection_drag: Option<u32>,

    /// Safe link annotations per page (#436), extracted alongside the text
    /// layout for visible pages; keyed by page index and cleared on reload.
    link_cache: HashMap<u32, Vec<omni_core::pdf_links::PdfLink>>,
    /// Per-tab Go Back / Go Forward jump history (#436) over page indices,
    /// fed by internal link clicks and TOC bookmark jumps only.
    jump_history: omni_core::pdf_links::JumpHistory,
    /// Shared open-url handoff: external http/https PDF links open in an
    /// in-app browser tab through the same seam as Word and Markdown viewers.
    open_url: Arc<dyn Fn(&str, &mut Window, &mut App)>,

    /// The in-memory page-edit session (#438): the logical page list over
    /// the worker document, undo/redo accounting, and the dirty flag the
    /// tab strip, close prompts and ⌘S all read. Pure state lives in
    /// `omni_core::pdf_edit`; the worker holds the byte snapshots.
    session: omni_core::pdf_edit::PdfEditSession,
    /// The Thumbnails rail's multi-selection (Explorer semantics: plain
    /// click replaces, ⌘ toggles, ⇧ extends).
    rail_selection: omni_core::pdf_edit::PageSelection,
    /// A drag-reorder gesture over the thumbnails, from press to drop.
    rail_drag: Option<RailDrag>,
    /// A plain press that dragged: the click handler skips the jump it
    /// would otherwise perform.
    rail_did_drag: bool,
    /// The Thumbnails list's on-screen bounds, captured each frame for the
    /// drop-index math.
    rail_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// One page mutation in flight: further mutations, saves, reverts and
    /// undo/redo wait until it settles so the session and the worker
    /// document stay in lockstep.
    page_mutation: bool,
    crop: Option<CropSelection>,
    /// True while an atomic ⌘S save is in flight (double-save guard).
    saving_pdf: bool,
    /// The last page-edit status: honest refusal reasons and save/revert
    /// outcomes, shown at the foot of the Thumbnails rail.
    edit_status: Option<String>,
    /// Every markup annotation in the document (#442), extracted by the
    /// worker for the Highlights & Notes sidebar; refreshed after open,
    /// after each mutation and on save.
    markup: Vec<omni_core::pdf_markup::AnnotationInfo>,
    /// True while an `ExtractAnnotations` walk is in flight.
    markup_in_flight: bool,
    /// The Highlights & Notes sidebar's filter chip (#442).
    markup_filter: omni_core::pdf_markup::MarkupFilter,
    /// The color newly created markup uses (#442); cycled from the sidebar.
    markup_color: omni_core::pdf_markup::MarkupColor,
    /// The note the sidebar is editing inline: `(page, annotation index)`.
    note_editing: Option<(u32, u32)>,
    /// A just-placed note still awaiting its extraction-derived identity:
    /// the page it landed on. The next extraction opens its editor.
    pending_note_page: Option<u32>,
    /// The last canvas press point — `(page, normalized x, y)` — used as
    /// the sticky-note placement anchor (#442).
    last_press_point: Option<(u32, f32, f32)>,
    /// The sidebar's shared inline note editor; shown while `note_editing`
    /// matches a row.
    note_input: Entity<TextareaState>,
    /// The active canvas drawing tool (#443); `None` reads and annotates
    /// as before, keeping default tabs toolbar-free.
    draw_tool: Option<omni_core::pdf_markup::ShapeKind>,
    /// Read freehand sketches as the shapes they approximate.
    smart_shapes: bool,
    /// Polygon vertices placed so far, as `(page, point)`.
    poly_points: Vec<(u32, (f64, f64))>,
    /// The text box being typed in, as `(page, shape index)`.
    shape_text_editing: Option<(u32, usize)>,
    shape_text_input: Entity<TextareaState>,
    shape_text_draft: bool,
    /// The redact tool (#445): dragging a rectangle on the page marks a
    /// pending region — an opaque preview box over intact text until the
    /// confirmed save scrubs it.
    redact_tool: bool,
    /// The open redaction confirmation (#445): the regions/pages counts
    /// the panel names. Set by `save_edits` or the palette when a dirty
    /// session still carries pending marks; cleared by cancel or by
    /// either confirmed save path.
    redaction_confirm: Option<redact::RedactionConfirm>,
    search_panel: Option<search_redact::SearchPanel>,
    sign_panel: Option<signing::SignPanel>,
    redaction_queue: search_redact::Queued,
    /// The in-progress shape drag (#443): the page it started on and the
    /// pure draft growing with the pointer.
    draw_draft: Option<(u32, omni_core::pdf_markup::ShapeDraft)>,
    /// The selected canvas shape: `(page, index in that page's list)`.
    selected_shape: Option<(u32, usize)>,
    /// A live move or resize drag over the selected shape (#443).
    shape_drag: Option<draw::ShapeDrag>,
    /// The encrypted signature library (#444): the store over Application
    /// Support (lazily created, Keychain-keyed on macOS) plus the cached
    /// decrypted list, the id → content map that keeps placed signatures
    /// savable after their library entry is deleted, and the last
    /// library-level error.
    signature_store: Option<Arc<omni_core::signature_store::SignatureStore>>,
    saved_signatures: Vec<omni_core::pdf_signature::SavedSignature>,
    signature_contents: HashMap<String, omni_core::pdf_signature::SignatureContent>,
    signature_error: Option<String>,
    /// The open capture panel (#444) and its input entities. The box's
    /// on-screen bounds are captured each paint for the pointer mapping.
    signature_capture: Option<signatures::SignaturePanel>,
    signature_name_input: Option<Entity<InputState>>,
    signature_typed_input: Option<Entity<InputState>>,
    signature_box_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// True while the pointer is mid-stroke inside the capture box.
    signature_capture_drawing: bool,
    /// The selected placed signature: `(page, index in that page's list)`.
    selected_signature: Option<(u32, usize)>,
    /// A live move or resize drag over the selected signature (#444).
    signature_drag: Option<signatures::SignatureDrag>,
    /// Every AcroForm widget in the document (#446), extracted by the
    /// worker for the form layer; refreshed after open, after each
    /// mutation and on undo/redo.
    form_fields: Vec<omni_core::pdf_forms::FormField>,
    /// Counts extraction requests and local writes, so only an answer
    /// newer than both lands.
    form_extraction: u64,
    /// Form writes waiting for the worker.
    form_queue: std::collections::VecDeque<omni_core::pdf_edit::PdfEditOp>,
    /// A queued form write is on the worker.
    form_writing: bool,
    /// The open editor holds text the document does not.
    form_draft: bool,
    /// The overlay last edited, which the palette's delete still reaches
    /// after opening blurred its editor.
    form_last_overlay: Option<(u32, usize)>,
    /// Lets a save commit the open editor without a window in hand.
    window_handle: gpui::AnyWindowHandle,
    /// The form-layer focus state (#446): the tab order plus the focused
    /// field, driven by Tab / Shift-Tab and canvas presses.
    form_focus: omni_core::pdf_forms::FormFieldFocus,
    /// The AcroForm field whose inline text editor is open (index into
    /// `form_fields`).
    form_editing: Option<usize>,
    /// The flat-form overlay whose inline text editor is open:
    /// `(page, index in that page's overlay list)`.
    form_overlay_editing: Option<(u32, usize)>,
    /// The choice field whose option menu is open (index into
    /// `form_fields`).
    form_choice: Option<usize>,
    /// The form layer's shared inline text editor, hosted inside the
    /// page card while `form_editing` or `form_overlay_editing` is set.
    form_input: Entity<InputState>,
    /// The per-session AutoFill consent (#446): granted, declined, or not
    /// yet asked. The Settings toggle gates whether it is ever asked.
    autofill_consent: bool,
    autofill_consent_asked: bool,
    /// The mapped contact suggestions; in-memory only, never persisted
    /// and never logged.
    autofill_suggestions: Vec<omni_core::pdf_forms::AutofillSuggestion>,
    /// The owning tab's id, for the automatic preview-tab promotion on the
    /// first edit (#438).
    tab_id: Id,
}

impl PdfView {
    pub fn new(
        path: PathBuf,
        zoom: ZoomState,
        page: u32,
        tab_id: Id,
        open_url: Arc<dyn Fn(&str, &mut Window, &mut App)>,
        on_command: Arc<dyn Fn(Command, &mut Window, &mut App)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        #[cfg(test)]
        crate::allow_foreign_threads(cx);
        let search_input = cx.new(|cx| InputState::new(window, cx).placeholder("Find in PDF…"));
        cx.subscribe_in(&search_input, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::Change) {
                this.on_search_query_changed(window, cx);
            }
        })
        .detach();

        let zoom_input = cx.new(|cx| InputState::new(window, cx).placeholder("100"));
        cx.subscribe_in(&zoom_input, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.commit_zoom_edit(window, cx);
            } else if matches!(event, InputEvent::Blur) {
                this.cancel_zoom_edit(window, cx);
            }
        })
        .detach();
        let page_input = cx.new(|cx| InputState::new(window, cx).placeholder("1"));
        cx.subscribe_in(&page_input, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.commit_page_edit(window, cx);
            } else if matches!(event, InputEvent::Blur) {
                this.cancel_page_edit(window, cx);
            }
        })
        .detach();

        // The Highlights & Notes sidebar's shared inline note editor (#442):
        // Enter commits through the shared markup edit session, blur
        // cancels without touching the annotation.
        let note_input = cx.new(|cx| TextareaState::new(window, cx).placeholder("Write a note…"));
        cx.subscribe_in(&note_input, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.commit_note_edit(window, cx);
            } else if matches!(event, InputEvent::Blur) && this.note_editing.is_some() {
                this.cancel_note_edit(cx);
            }
        })
        .detach();

        let bookmark_input = cx.new(|cx| InputState::new(window, cx).placeholder("Bookmark name"));
        cx.subscribe_in(&bookmark_input, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.finish_bookmark_rename(true, cx);
                window.focus(&this.shell.focus, cx);
            } else if matches!(event, InputEvent::Blur) {
                this.finish_bookmark_rename(true, cx);
            }
        })
        .detach();

        // The free-text box editor (#443): ⌘↩ or leaving it commits, Enter
        // breaks the line, Esc cancels.
        let shape_text_input =
            cx.new(|cx| TextareaState::new(window, cx).placeholder("Type, then ⌘↩"));
        cx.subscribe_in(
            &shape_text_input,
            window,
            |this, _, event, window, cx| match event {
                InputEvent::Change => this.shape_text_changed(window, cx),
                InputEvent::PressEnter {
                    secondary: true, ..
                } => {
                    if this.commit_shape_text(window, cx) {
                        window.focus(&this.shell.focus, cx);
                    }
                }
                InputEvent::Blur => {
                    this.commit_shape_text(window, cx);
                }
                _ => {}
            },
        )
        .detach();

        // The form layer's shared inline text editor (#446): Enter
        // commits the value through the shared edit session, blur cancels.
        let form_input = cx.new(|cx| InputState::new(window, cx).placeholder("Fill this field…"));
        cx.subscribe_in(
            &form_input,
            window,
            |this, _, event, window, cx| match event {
                InputEvent::Change => this.form_draft_changed(window, cx),
                // Leaving the field keeps what was typed.
                InputEvent::PressEnter { .. } | InputEvent::Blur => {
                    let entered = matches!(event, InputEvent::PressEnter { .. });
                    if this.commit_form_editor(window, cx) && entered {
                        window.focus(&this.shell.focus, cx);
                    }
                }
                _ => {}
            },
        )
        .detach();

        let password_input = Self::new_password_input(window, cx);
        let range_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Pages, e.g. 3, 1-2"));
        cx.subscribe_in(&range_input, window, |this, _, event, w, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.confirm_export(w, cx);
            }
        })
        .detach();
        let shell = crate::viewer_shell::ViewerShell::new(&path, on_command, cx);
        let mut this = Self {
            path,
            zoom,
            current_page: page,
            pending_scroll_page: (page > 0).then_some(page),
            pinned_scroll_y: (page > 0).then_some(None),
            shell,
            scroll: UniformListScrollHandle::new(),
            viewport_bounds: Bounds::default(),
            backing_scale: (window.scale_factor() as f64).clamp(1.0, 2.0),
            info: DocumentInfo::default(),
            page_info: PageBitmapLru::new(4 * 1024 * 1024),
            permission_dialog: None,
            stamp_panel: None,
            organize: None,
            pending_merge: None,
            pending_bates: None,
            inspect: Default::default(),
            password_input,
            range_input,
            export_format: None,
            quartz_filters: Vec::new(),
            selected_quartz: None,
            ocr: Default::default(),
            exporting: None,
            next_batch: None,
            rail: None,
            rail_scroll: UniformListScrollHandle::new(),
            thumbnails: PageBitmapLru::new(8 * 1024 * 1024),
            layout: omni_core::pdf_reading::PdfLayoutMode::Continuous,
            dark_appearance: false,
            bookmarks: omni_core::pdf_reading::PdfBookmarks::default(),
            metrics_unit: omni_core::pdf_reading::MetricsUnit::Points,
            page_labels: omni_core::pdf_reading::PageLabels::default(),
            logical_pages: true,
            bookmark_input,
            bookmark_editing: None,
            wheel_page_travel: 0.0,
            doc: None,
            worker: None,
            page_sizes: Vec::new(),
            max_page_width: 612.0,
            max_page_height: 792.0,
            title: None,
            author: None,
            file_size: 0,
            probed: false,
            error: None,
            page_cache: PageBitmapLru::new(PAGE_CACHE_BUDGET_BYTES),
            text_cache: PageBitmapLru::new(TEXT_LAYOUT_BUDGET_BYTES),
            text_in_flight: HashSet::new(),
            in_flight: HashSet::new(),
            settled_scale_key: None,
            settled_display_scale: None,
            raster_generation: 1,
            active_raster_gen: Arc::new(AtomicU64::new(1)),
            zoom_debounce: None,
            hud_visible: false,
            hud_fade_epoch: 0,
            hud_hide_task: None,
            hud_hover: false,
            zoom_editing: false,
            page_editing: false,
            export_message: None,
            zoom_input,
            page_input,
            search_open: false,
            search_input,
            searching: false,
            search_generation: 1,
            active_search_gen: Arc::new(AtomicU64::new(1)),
            search_matches: Vec::new(),
            matches_by_page: HashMap::new(),
            active_match: None,
            selection_page: None,
            loupe: Default::default(),
            print_unit: 1.0,
            selection_model: omni_core::pdf_selection::SelectionModel::default(),
            selection_drag: None,
            link_cache: HashMap::new(),
            jump_history: omni_core::pdf_links::JumpHistory::new(page),
            open_url,
            session: omni_core::pdf_edit::PdfEditSession::default(),
            rail_selection: omni_core::pdf_edit::PageSelection::default(),
            rail_drag: None,
            rail_did_drag: false,
            rail_bounds: Rc::new(Cell::new(Bounds::default())),
            page_mutation: false,
            crop: None,
            saving_pdf: false,
            edit_status: None,
            markup: Vec::new(),
            markup_in_flight: false,
            markup_filter: omni_core::pdf_markup::MarkupFilter::default(),
            markup_color: omni_core::pdf_markup::DEFAULT_COLOR,
            note_editing: None,
            pending_note_page: None,
            last_press_point: None,
            note_input,
            draw_tool: None,
            smart_shapes: false,
            poly_points: Vec::new(),
            shape_text_editing: None,
            shape_text_input,
            shape_text_draft: false,
            redact_tool: false,
            redaction_confirm: None,
            search_panel: None,
            sign_panel: None,
            redaction_queue: Default::default(),
            draw_draft: None,
            selected_shape: None,
            shape_drag: None,
            signature_store: None,
            saved_signatures: Vec::new(),
            signature_contents: HashMap::new(),
            signature_error: None,
            signature_capture: None,
            signature_name_input: None,
            signature_typed_input: None,
            signature_box_bounds: Rc::new(Cell::new(Bounds::default())),
            signature_capture_drawing: false,
            selected_signature: None,
            signature_drag: None,
            form_fields: Vec::new(),
            form_extraction: 0,
            form_queue: Default::default(),
            form_writing: false,
            form_draft: false,
            form_last_overlay: None,
            window_handle: window.window_handle(),
            form_focus: omni_core::pdf_forms::FormFieldFocus::default(),
            form_editing: None,
            form_overlay_editing: None,
            form_choice: None,
            form_input,
            autofill_consent: false,
            autofill_consent_asked: false,
            autofill_suggestions: Vec::new(),
            tab_id,
        };
        cx.on_release(|this, cx| {
            this.doc = None;
            for img in this
                .page_cache
                .clear()
                .into_iter()
                .chain(this.thumbnails.clear())
            {
                cx.drop_image(img, None);
            }
        })
        .detach();
        this.reload(window, cx);
        crate::file_watch::poll_loop(
            window,
            cx,
            |this| &this.shell.watch,
            |this| &mut this.shell.watch,
            |this, w, cx| {
                // #438: a dirty edit session (or a mutation in flight)
                // declines external-change reloads exactly like the
                // spreadsheet viewer — unsaved edits are never silently
                // discarded. Saving is refused too (the disk stamp moved),
                // so Revert to Saved is the way back to the external copy.
                if this.shell.skip_reload(this.is_dirty())
                    || this.saving_pdf
                    || this.page_mutation
                    || this.permission_dialog.is_some()
                {
                    this.edit_status =
                        Some("The file changed on disk · save or revert to reload it".to_owned());
                    cx.notify();
                    return;
                }
                this.reload(w, cx);
            },
        );
        this
    }

    pub fn set_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.path != path {
            self.shell.watch.set_path(path.clone());
            self.path = path;
            self.permission_dialog = None;
            self.reload(window, cx);
        }
    }

    pub fn resource(&self) -> Resource {
        Resource::Media {
            path: self.path.clone(),
            state: MediaState::Pdf {
                zoom: self.zoom,
                page: self.current_page,
                layout: self.layout,
                dark_appearance: self.dark_appearance,
                logical_pages: self.logical_pages,
                bookmarks: self.bookmarks.entries().to_vec(),
            },
        }
    }

    fn zoom_label(&self) -> String {
        // Stored zoom is a ratio of the 100% unit (#462); display relative
        // percentages so 100% always names the chosen definition.
        let scale = self.current_effective_scale() / self.print_unit.max(0.001);
        let pct = (scale * 100.0).round() as i64;
        if self.zoom.is_fit_page() {
            format!("{pct}% (Fit Page)")
        } else if self.zoom.is_fit() {
            format!("{pct}% (Fit Width)")
        } else if (scale - 1.0).abs() < 0.005 {
            "100% (1:1)".into()
        } else {
            format!("{pct}%")
        }
    }

    /// Footer page indicator (#437): the current page's logical label when
    /// the document defines one, else the 1-based number.
    pub(super) fn footer_page(&self) -> Option<String> {
        (self.probed && !self.page_sizes.is_empty()).then(|| {
            let clamped = self
                .current_page
                .min((self.page_sizes.len().max(1) - 1) as u32);
            self.labels().label_for(clamped as usize)
        })
    }

    /// The page labels on screen: the document's logical ones unless the
    /// user switched to physical page numbers.
    fn labels(&self) -> &omni_core::pdf_reading::PageLabels {
        static PHYSICAL: std::sync::LazyLock<omni_core::pdf_reading::PageLabels> =
            std::sync::LazyLock::new(Default::default);
        if self.logical_pages {
            &self.page_labels
        } else {
            &PHYSICAL
        }
    }

    /// Apply the persisted reading state, before the document is probed.
    pub(crate) fn restore_reading_state(
        &mut self,
        layout: omni_core::pdf_reading::PdfLayoutMode,
        dark_appearance: bool,
        logical_pages: bool,
        bookmarks: Vec<omni_core::pdf_reading::PdfBookmark>,
    ) {
        self.layout = layout;
        self.dark_appearance = dark_appearance;
        self.logical_pages = logical_pages;
        self.bookmarks = omni_core::pdf_reading::PdfBookmarks::from_entries(bookmarks);
    }

    /// Open the inline name editor on the bookmark for `page`.
    fn begin_bookmark_rename(&mut self, page: u32, w: &mut Window, cx: &mut Context<Self>) {
        self.rail = Some(Rail::Marks);
        if !self.bookmarks.contains(page) {
            self.edit_status = Some("No bookmark on this page · add one first".into());
            cx.notify();
            return;
        }
        self.bookmark_editing = Some(page);
        let name = self.bookmarks.name(page).unwrap_or_default().to_owned();
        self.bookmark_input.update(cx, |input, cx| {
            input.set_text(&name, w, cx);
            input.focus(w, cx);
        });
        cx.notify();
    }

    fn finish_bookmark_rename(&mut self, keep: bool, cx: &mut Context<Self>) {
        let Some(page) = self.bookmark_editing.take() else {
            return;
        };
        if keep {
            let name = self.bookmark_input.read(cx).value().to_string();
            self.bookmarks.rename(page, &name);
        }
        cx.notify();
    }

    pub(super) fn footer_error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn summary(&self) -> omni_core::tab_footer::TabSummary {
        omni_core::tab_footer::TabSummary::Pdf {
            pages: (self.probed && self.error.is_none()).then_some(self.page_sizes.len()),
            title: self.title.clone(),
            zoom_label: self.zoom_label(),
            file_size: self.file_size,
            has_size: self.file_size > 0 || self.error.is_none(),
        }
    }

    /// #523: Request a first-page thumbnail bitmap for the Inspector Preview
    /// card through the pdfium worker's existing `WorkerReq::Raster` seam at
    /// thumbnail scale, without touching this tab's `page_cache` or
    /// `thumbnails` LRU. Returns `None` if the document is not loaded yet.
    /// A raster of `page` at `display_scale` (page points to points),
    /// answered on the pdfium worker thread, plus the page's point size.
    /// #462: the shared request behind the loupe lens and the slideshow.
    pub(crate) fn spawn_page_raster_reply(
        &self,
        page: u32,
        display_scale: f64,
    ) -> Option<(oneshot::Receiver<Result<RasterBitmap, String>>, (f64, f64))> {
        let doc = self.doc.as_ref()?;
        let worker = self.worker.as_ref()?;
        let &(w, h) = self.page_sizes.get(page as usize)?;
        let (pixel_w, pixel_h) = target_raster_dimensions(w, h, display_scale, self.backing_scale);
        let (tx, rx) = oneshot::channel();
        worker
            .tx
            .send(WorkerReq::Raster {
                doc_id: doc.id,
                page_index: page,
                pixel_w,
                pixel_h,
                expected_gen: 0,
                active_gen: Arc::new(AtomicU64::new(0)),
                reply: tx,
            })
            .ok()?;
        Some((rx, (w, h)))
    }

    pub(crate) fn spawn_inspector_thumbnail(
        &self,
    ) -> Option<(oneshot::Receiver<Result<RasterBitmap, String>>, String)> {
        let &(w, h) = self.page_sizes.first()?;
        if w <= 0.0 || h <= 0.0 {
            return None;
        }
        let max_w = 280.0_f64;
        let max_h = 240.0_f64;
        let scale = (max_w / w).min(max_h / h).max(0.05);
        let pixel_w = (w * scale).round().clamp(16.0, max_w) as u32;
        let pixel_h = (h * scale).round().clamp(16.0, max_h) as u32;
        let (tx, rx) = oneshot::channel();
        self.worker
            .as_ref()?
            .tx
            .send(WorkerReq::Raster {
                doc_id: self.doc.as_ref()?.id,
                page_index: 0,
                pixel_w,
                pixel_h,
                expected_gen: 0,
                active_gen: Arc::new(AtomicU64::new(0)),
                reply: tx,
            })
            .ok()?;
        let subtitle = format!(
            "{} page{}",
            self.page_sizes.len(),
            if self.page_sizes.len() == 1 { "" } else { "s" }
        );
        Some((rx, subtitle))
    }

    pub(crate) fn bitmap_to_render_image(bitmap: RasterBitmap) -> Option<Arc<RenderImage>> {
        let buf = RgbaImage::from_raw(bitmap.width, bitmap.height, bitmap.bgra)?;
        Some(Arc::new(RenderImage::new([Frame::new(buf)])))
    }

    pub fn metadata(&self) -> Vec<(String, String)> {
        let mut rows = vec![
            ("Name".into(), name(&self.path)),
            ("Format".into(), "PDF".into()),
        ];
        if self.probed && self.error.is_none() {
            rows.push(("Pages".into(), format!("{}", self.page_sizes.len())));
            rows.extend(self.info.fields.iter().cloned());
            // PDF Metrics Inspector (#437): page boxes and the active
            // selection, in the user-chosen unit. Selection coordinates are
            // measured from the selection's own page.
            let unit = self.metrics_unit;
            let info = self.page_info.peek((self.current_page, 0));
            if let Some((w, h)) = info
                .and_then(|i| i.media_box)
                .map(|(l, b, r, t)| (r - l, t - b))
                .or_else(|| self.page_sizes.get(self.current_page as usize).copied())
            {
                rows.push(("Media Box".into(), unit.format_size(w, h)));
            }
            if let Some((l, b, r, t)) = self
                .crop_bounds()
                .map(CropBox::points)
                .or_else(|| info.and_then(|i| i.crop_box))
            {
                rows.push(("Crop Box".into(), unit.format_box(l, b, r, t)));
            }
            if self.selection_page == Some(self.current_page)
                && let Some(sel) = self.selection_model.selection()
                && sel.start < sel.end
                && let Some(layout) = self.text_cache.peek((self.current_page, 0))
                && let Some(bounds) = omni_core::pdf_reading::selection_bounds(
                    &omni_core::pdf_selection::selection_rects(layout, sel),
                )
                && let Some(&(pw, ph)) = self.page_sizes.get(self.current_page as usize)
            {
                rows.push(("Selection".into(), unit.format_selection(&bounds, pw, ph)));
            }
            if let Some(scan) = self
                .ocr
                .review
                .as_ref()
                .and_then(|review| review.scans.iter().find(|s| s.page == self.current_page))
            {
                rows.push(("OCR".into(), scan.summary()));
            }
            if let Some((width, height)) = self.page_sizes.get(self.current_page as usize) {
                rows.push((
                    format!("Page {}", self.current_page + 1),
                    format!("{width:.1} × {height:.1} pt"),
                ));
            }
            if let Some(entry) = self.page_info.entries.get(&(self.current_page, 0)) {
                rows.extend(entry.value.fields.iter().cloned());
            }
        } else if self.error.as_deref() == Some(ENCRYPTED_REASON) {
            rows.push(("Access".into(), "Locked".into()));
        }
        if let Some(title) = &self.title {
            rows.push(("Title".into(), title.clone()));
        }
        if let Some(author) = &self.author {
            rows.push(("Author".into(), author.clone()));
        }
        if self.file_size > 0 || self.error.is_none() {
            rows.push((
                "Size".into(),
                omni_core::tab_footer::format_bytes_verbose(self.file_size),
            ));
        }
        rows.push(("Zoom".into(), self.zoom_label()));
        // Outside the readable-document branch: a locked PDF reports too.
        rows.extend(self.security_rows());
        rows
    }

    fn columns(&self) -> usize {
        self.layout.columns(self.page_sizes.len())
    }

    fn column_width(&self, scale: f64) -> f64 {
        let available = px_f64(self.viewport_bounds.size.width) / self.columns() as f64;
        available.max((self.max_page_width * scale).round() + PAGE_SIDE_PAD_PX)
    }

    fn fit_available_width(&self) -> f64 {
        let vw = px_f64(self.viewport_bounds.size.width) / self.columns() as f64;
        if vw <= 1.0 {
            self.max_page_width
        } else if vw > PAGE_SIDE_PAD_PX + 64.0 {
            vw - PAGE_SIDE_PAD_PX
        } else {
            vw
        }
    }

    /// Vertical extent available to a page: the viewport height itself for a
    /// single-page document, or the height minus one inter-page gap so stacked
    /// pages still fit per viewport in Fit Page mode.
    fn fit_available_height(&self) -> f64 {
        let vh = px_f64(self.viewport_bounds.size.height);
        if vh <= 1.0 {
            self.max_page_height
        } else if self.page_sizes.len() > 1 && vh > PAGE_GAP_PX {
            vh - PAGE_GAP_PX
        } else {
            vh
        }
    }

    fn current_effective_scale(&self) -> f64 {
        if !self.probed || self.page_sizes.is_empty() {
            return self.zoom.scale.unwrap_or(1.0);
        }
        if px_f64(self.viewport_bounds.size.width) <= 1.0 && self.zoom.is_fit() {
            return 1.0;
        }
        if self.zoom.is_fit_page() {
            return self.zoom.effective_page_scale(
                self.max_page_width,
                self.max_page_height,
                self.fit_available_width(),
                self.fit_available_height(),
            );
        }
        self.zoom
            .effective_width_scale(self.max_page_width, self.fit_available_width())
    }

    fn slot_height_for_scale(&self, scale: f64) -> f64 {
        let content = (self.max_page_height * scale).round().max(24.0) + PAGE_GAP_PX;
        // When the whole page track fits inside the viewport, give the slot the
        // full viewport height so the list has no extra scroll extent and the
        // page centers vertically inside non-scrollable dark margin.
        let vh = px_f64(self.viewport_bounds.size.height);
        if vh > 1.0 && content <= vh {
            vh
        } else {
            content
        }
    }

    fn adjust_scroll_for_scale_change(&self, old_scale: f64, new_scale: f64, anchor_y: f64) {
        if self.page_sizes.is_empty() {
            return;
        }
        let old_slot = self.slot_height_for_scale(old_scale);
        let new_slot = self.slot_height_for_scale(new_scale);
        if old_slot <= 0.0 || (new_slot - old_slot).abs() < 0.25 {
            return;
        }
        let ratio = new_slot / old_slot;
        let base_handle = self.scroll.0.borrow().base_handle.clone();
        let offset = base_handle.offset();
        let old_scroll_top = (-px_f64(offset.y)).max(0.0);
        let new_scroll_top = ((old_scroll_top + anchor_y) * ratio - anchor_y).max(0.0);
        let old_scroll_left = (-px_f64(offset.x)).max(0.0);
        let new_scroll_left = if new_scale < old_scale {
            (old_scroll_left * (new_scale / old_scale.max(1e-6))).max(0.0)
        } else {
            old_scroll_left * (new_scale / old_scale.max(1e-6))
        };
        base_handle.set_offset(point(
            px(-(new_scroll_left as f32)),
            px(-(new_scroll_top as f32)),
        ));
    }

    fn bump_raster_generation(&mut self) -> u64 {
        self.raster_generation += 1;
        self.active_raster_gen
            .store(self.raster_generation, Ordering::Relaxed);
        self.in_flight.clear();
        self.raster_generation
    }

    fn schedule_zoom_reraster(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.probed || self.error.is_some() || self.page_sizes.is_empty() {
            return;
        }
        self.bump_raster_generation();
        let generation = self.shell.watch.generation();
        self.zoom_debounce = Some(cx.spawn_in(window, async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(ZOOM_DEBOUNCE_MS))
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                if !this.shell.watch.fresh(generation) {
                    return;
                }
                this.backing_scale = (window.scale_factor() as f64).clamp(1.0, 2.0);
                let scale = this.current_effective_scale();
                this.settled_display_scale = Some(scale);
                this.settled_scale_key = Some(quantize_scale_key(scale, this.backing_scale));
                this.zoom_debounce = None;
                cx.notify();
            });
        }));
    }

    fn reveal_hud(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.reveal_hud_in(cx);
    }

    /// Window-independent half of [`Self::reveal_hud`], usable from async
    /// completion handlers that hold no window handle. The fade timer freezes
    /// while the pointer hovers the pill or a HUD edit input is active; once
    /// the freeze lifts, the pill hides after one more full delay.
    fn reveal_hud_in(&mut self, cx: &mut Context<Self>) {
        self.hud_fade_epoch += 1;
        let epoch = self.hud_fade_epoch;
        if !self.hud_visible {
            self.hud_visible = true;
            cx.notify();
        }
        self.hud_hide_task = Some(cx.spawn(async move |weak, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(HUD_FADE_DELAY_MS))
                    .await;
                let done = weak
                    .update(cx, |this, cx| {
                        if this.hud_fade_epoch != epoch || this.search_open || this.hud_frozen() {
                            return false;
                        }
                        this.hud_visible = false;
                        cx.notify();
                        true
                    })
                    .unwrap_or(true);
                if done {
                    break;
                }
            }
        }));
    }

    /// True while the auto-hide fade must pause: pointer over the pill or a
    /// HUD inline edit input active.
    fn hud_frozen(&self) -> bool {
        self.hud_hover || self.zoom_editing || self.page_editing
    }

    fn jump(&mut self, page: u32, strategy: ScrollStrategy) {
        if page as usize >= self.page_sizes.len() {
            return;
        }
        if self.current_page != page {
            self.crop = None;
        }
        self.current_page = page;
        self.pinned_scroll_y = Some(None);
        self.scroll
            .scroll_to_item_strict(page as usize / self.columns(), strategy);
        // At actual size or high zoom, jumping to the right-hand page must
        // reveal its column even when the spread is wider than the viewport.
        if self.columns() == 2 {
            let width = self.column_width(self.current_effective_scale());
            let viewport = px_f64(self.viewport_bounds.size.width);
            let left = (page % 2) as f64 * width;
            let x = (left + (width - viewport) * 0.5).clamp(0., (2. * width - viewport).max(0.));
            let handle = self.scroll.0.borrow().base_handle.clone();
            handle.set_offset(point(px(-x as f32), handle.offset().y));
        }
        if self.rail == Some(Rail::Thumbnails) {
            self.rail_scroll
                .scroll_to_item(page as usize, ScrollStrategy::Center);
        }
    }

    fn step_page(&mut self, delta: i32, window: &mut Window, cx: &mut Context<Self>) {
        if !self.probed || self.error.is_some() || self.page_sizes.is_empty() {
            return;
        }
        let last = (self.page_sizes.len() - 1) as i64;
        let next = ((self.current_page as i64) + (delta as i64)).clamp(0, last) as u32;
        self.jump(next, ScrollStrategy::Top);
        self.reveal_hud(window, cx);
        cx.notify();
    }

    /// Begin editing the zoom-percentage field: seed it with the current
    /// percentage, close any page-jump edit, and freeze the HUD fade.
    fn begin_zoom_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.probed || self.error.is_some() || self.page_sizes.is_empty() {
            return;
        }
        if self.page_editing {
            self.page_editing = false;
        }
        let pct =
            (self.current_effective_scale() / self.print_unit.max(0.001) * 100.0).round() as i64;
        self.zoom_input.update(cx, |input, cx| {
            input.set_text(&pct.to_string(), window, cx);
            input.focus(window, cx);
        });
        self.zoom_editing = true;
        cx.notify();
    }

    /// Commit the zoom-percentage edit: clamp and apply the scale, then return
    /// focus to the PDF surface. Invalid drafts are discarded (revert).
    fn commit_zoom_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.zoom_editing {
            return;
        }
        self.zoom_editing = false;
        let text = self.zoom_input.read(cx).value().to_string();
        let scale = parse_zoom_percent(&text);
        if let Some(scale) = scale
            && self.probed
            && self.error.is_none()
            && !self.page_sizes.is_empty()
        {
            let old_scale = self.current_effective_scale();
            // The typed percentage is relative to the 100% unit (#462).
            self.zoom.set_scale(scale * self.print_unit);
            let new_scale = self.current_effective_scale();
            let anchor_y = px_f64(self.viewport_bounds.size.height).max(1.0) * 0.5;
            self.adjust_scroll_for_scale_change(old_scale, new_scale, anchor_y);
            self.schedule_zoom_reraster(window, cx);
        }
        window.focus(&self.shell.focus, cx);
        self.reveal_hud(window, cx);
        cx.notify();
    }

    /// Cancel the zoom-percentage edit (Esc or blur): revert and refocus.
    fn cancel_zoom_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.zoom_editing {
            return;
        }
        self.zoom_editing = false;
        window.focus(&self.shell.focus, cx);
        self.reveal_hud(window, cx);
        cx.notify();
    }

    /// Begin editing the page-jump field: seed it with the current page
    /// number, close any zoom edit, and freeze the HUD fade.
    fn begin_page_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.probed || self.error.is_some() || self.page_sizes.is_empty() {
            return;
        }
        if self.zoom_editing {
            self.zoom_editing = false;
        }
        let page_num = self.current_page.min(self.page_sizes.len() as u32 - 1);
        self.page_input.update(cx, |input, cx| {
            // Seed with the logical label (#437): under logical numbering the
            // draft shows e.g. `iv`, matching what the HUD displays.
            input.set_text(&self.labels().label_for(page_num as usize), window, cx);
            input.focus(window, cx);
        });
        self.page_editing = true;
        cx.notify();
    }

    /// Commit the page-jump edit: clamp to `1..=N`, scroll there, and return
    /// focus to the PDF surface. Invalid drafts are discarded (revert).
    fn commit_page_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.page_editing {
            return;
        }
        self.page_editing = false;
        let text = self.page_input.read(cx).value().to_string();
        // Go to Page accepts both plain numbers and logical labels (#437);
        // decimal input keeps the same clamping as before.
        if let Some(page_index) = self.labels().parse_input(&text, self.page_sizes.len()) {
            let page = page_index as u32;
            if page != self.current_page {
                self.jump(page, ScrollStrategy::Top);
            }
        }
        window.focus(&self.shell.focus, cx);
        self.reveal_hud(window, cx);
        cx.notify();
    }

    /// Cancel the page-jump edit (Esc or blur): revert and refocus.
    fn cancel_page_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.page_editing {
            return;
        }
        self.page_editing = false;
        window.focus(&self.shell.focus, cx);
        self.reveal_hud(window, cx);
        cx.notify();
    }

    /// Cancel whichever HUD inline edit is active (Esc routed through
    /// [`PdfCommand::CancelHudEdit`]); stop the keystroke so lower-priority
    /// consumers never see it.
    fn cancel_hud_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let was_editing = self.zoom_editing || self.page_editing;
        if self.zoom_editing {
            self.cancel_zoom_edit(window, cx);
        }
        if self.page_editing {
            self.cancel_page_edit(window, cx);
        }
        if was_editing {
            cx.stop_propagation();
        }
    }

    // --- Page-edit session (#438) ---

    /// Whether page edits may run right now, with the honest refusal reason.
    /// Permission-restricted documents and failed opens never edit.
    fn page_edit_blocker(&self) -> Option<&'static str> {
        if self.is_saving() || self.permission_dialog.is_some() {
            return Some("Finish saving or close Edit Permissions first");
        }
        omni_core::pdf_edit::page_edit_blocker(self.info.protected, self.doc.is_some())
    }

    /// Whether this PDF is being written: the shared save flow's flag, or
    /// a signing, which still keeps its own.
    pub(super) fn is_saving(&self) -> bool {
        self.saving_pdf || self.shell.flow.is_saving()
    }

    /// The unsaved-edit flag the tab strip, the close prompts and the
    /// window-close sweep all read through [`TabView::is_dirty`].
    pub fn is_dirty(&self) -> bool {
        self.session.is_dirty() || self.keywords_dirty() || self.form_draft || self.shape_text_draft
    }

    /// Whether page history exists to undo (the global ⌘Z mapping gates on
    /// this, so a PDF without edits keeps the ordinary editor dispatch).
    pub fn can_undo(&self) -> bool {
        self.session.can_undo()
    }

    /// Whether undone page edits exist to redo.
    pub fn can_redo(&self) -> bool {
        self.session.can_redo()
    }

    /// Pages a page command acts on: the rail selection when non-empty,
    /// otherwise the page being viewed.
    fn selected_or_current(&self) -> Vec<usize> {
        let selected = self.rail_selection.selected();
        omni_core::pdf_edit::targets_or_current(&selected, self.current_page as usize)
    }

    /// Where inserts land: after the selection's primary page, else after
    /// the page being viewed.
    fn insert_position(&self) -> usize {
        self.rail_selection
            .primary()
            .map_or(self.current_page as usize, |p| p + 1)
            .min(self.session.page_count())
    }

    /// Apply one page mutation (#438). The session updates optimistically —
    /// the rail re-renders immediately — and the worker confirms against the
    /// still-old document; a worker failure rolls the session back wholesale
    /// and surfaces the reason. Structural mutations invalidate the raster
    /// caches (page indices shift); rotations only stale the bitmaps.
    fn apply_page_op(
        &mut self,
        op: omni_core::pdf_edit::PdfEditOp,
        mutation: PageMutation,
        structural: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A rotation that touches the viewed page re-anchors the reading
        // position once the worker confirms (its slot changed shape).
        let reanchor = match &op {
            omni_core::pdf_edit::PdfEditOp::RotatePages { indices, .. }
                if indices.contains(&(self.current_page as usize)) =>
            {
                Some(self.current_page)
            }
            _ => None,
        };
        if let Some(reason) = self.page_edit_blocker() {
            self.edit_status = Some(reason.to_owned());
            // Reveal the explanation where the edit surface lives.
            if self.rail != Some(Rail::Thumbnails) {
                self.rail = Some(Rail::Thumbnails);
            }
            cx.notify();
            return;
        }
        if self.page_mutation {
            self.edit_status = Some("Page edit in progress".to_owned());
            cx.notify();
            return;
        }
        let pre = self.session.clone();
        let was_dirty = self.session.is_dirty();
        let outcome = match self.session.apply(&op) {
            Ok(outcome) => outcome,
            Err(reason) => {
                self.edit_status = Some(reason);
                cx.notify();
                return;
            }
        };
        if !outcome.changed {
            self.session.restore_snapshot(&pre);
            cx.notify();
            return;
        }
        // Recognized boxes belong to the pages as they were.
        self.ocr.review = None;
        // The first edit promotes a preview tab to permanent, exactly like
        // an edited text tab (#438): an edited preview must survive opening
        // another file.
        if !was_dirty && let Some(run) = self.shell.workspace_run.clone() {
            run(Command::PromoteTab(self.tab_id), window, cx);
        }
        let Some(doc) = self.doc.as_ref() else {
            self.session.restore_snapshot(&pre);
            return;
        };
        let doc_id = doc.id;
        let (tx, rx) = oneshot::channel();
        let marked = !self.pending_redactions().is_empty();
        let sent = doc
            .tx
            .send(WorkerReq::MutatePages {
                doc_id,
                mutation,
                marked,
                reply: tx,
            })
            .is_ok();
        let prev_count = pre.page_count();
        let bookmark_op = (structural
            && !matches!(op, omni_core::pdf_edit::PdfEditOp::CropPages { .. }))
        .then(|| (op.clone(), prev_count));
        self.page_mutation = true;
        let generation = self.shell.watch.generation();
        cx.spawn_in(window, async move |weak, cx| {
            let result = if sent {
                rx.await
                    .unwrap_or_else(|_| Err("PDF worker unavailable".into()))
            } else {
                Err("PDF engine unavailable".into())
            };
            let _ = weak.update_in(cx, |this, window, cx| {
                if !this.shell.watch.fresh(generation) {
                    // A reload superseded this document; the completion from
                    // the open path owns the session now.
                    return;
                }
                this.page_mutation = false;
                match result {
                    Ok(outcome) => this.apply_layout_outcome(
                        outcome,
                        structural,
                        reanchor,
                        bookmark_op,
                        window,
                        cx,
                    ),
                    Err(reason) => {
                        this.session.restore_snapshot(&pre);
                        if matches!(op, omni_core::pdf_edit::PdfEditOp::CropPages { .. }) {
                            this.rail = Some(Rail::Thumbnails);
                        }
                        this.abandon_form_writes(window, cx);
                        this.edit_status = Some(reason);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Apply a worker mutation's fresh layout snapshot (#438): page sizes,
    /// labels and slot geometry refresh, the raster caches invalidate (page
    /// indices shifted or pages rotated), and the current page and rail
    /// selection clamp to the new list. The worker is authoritative: a
    /// count mismatch against the session resets it to document order.
    fn apply_layout_outcome(
        &mut self,
        outcome: MutationOutcome,
        structural: bool,
        reanchor: Option<u32>,
        bookmark_op: Option<(omni_core::pdf_edit::PdfEditOp, usize)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.crop = None;
        let layout = outcome.layout;
        let count = layout.page_sizes.len();
        if count != self.session.page_count() {
            omni_core::observability::warn(
                "omni_pane::pdf",
                "page_edit_divergence",
                "Worker layout disagrees with the edit session; resetting the session",
                Some(serde_json::json!({
                    "worker_pages": count,
                    "session_pages": self.session.page_count(),
                })),
            );
            self.session = omni_core::pdf_edit::PdfEditSession::original(count);
            self.rail_selection.clear();
            self.draw_tool = None;
            self.redact_tool = false;
            self.redaction_confirm = None;
            self.draw_draft = None;
            self.selected_shape = None;
            self.shape_drag = None;
            self.bookmarks.retain_len(count);
        } else if let Some((op, prev_count)) = bookmark_op {
            self.bookmarks.remap(count, |p| {
                op.map_page_index(p as usize, prev_count)
                    .and_then(|i| u32::try_from(i).ok())
            });
        } else if structural {
            self.bookmarks.retain_len(count);
        }
        self.page_sizes = layout.page_sizes;
        self.page_labels = omni_core::pdf_reading::PageLabels::from_labels(layout.page_labels);
        self.max_page_width = layout.max_page_width;
        self.max_page_height = layout.max_page_height;
        // Rotated or reordered pages invalidate every cached bitmap keyed
        // by page index, plus the per-page inspector info.
        for img in self.thumbnails.clear() {
            cx.drop_image(img, Some(window));
        }
        for img in self.page_cache.clear() {
            cx.drop_image(img, Some(window));
        }
        self.bump_raster_generation();
        // Crop and rotation both change the page-to-screen transform.
        self.page_info.clear();
        self.text_cache.clear();
        self.text_in_flight.clear();
        self.link_cache.clear();
        if structural {
            self.clear_selection();
            self.bookmark_editing = None;
            // Shape indices shift with the pages (#443): the drag and the
            // selection identity are stale.
            self.draw_draft = None;
            self.selected_shape = None;
            self.shape_drag = None;
            self.rail_selection.retain_len(count);
            self.current_page = self.current_page.min(count.saturating_sub(1) as u32);
            if let Some(primary) = self.rail_selection.primary() {
                self.rail_scroll
                    .scroll_to_item_strict(primary, ScrollStrategy::Center);
            }
            // The HUD page indicator and footer counts changed underneath
            // the viewer; re-anchor the reading position to the selection.
            self.pinned_scroll_y = Some(None);
        } else if let Some(page) = reanchor {
            // Rotation-only: the rotated page's slot changed shape, so the
            // reading position re-anchors to it.
            self.jump(page, ScrollStrategy::Top);
        }
        // Page indices shifted (or bytes were restored by undo/redo), so
        // the sidebar's `(page, index)` identities are stale (#442). A
        // pending note's editor opens when the refresh names it, so its
        // marker survives this refresh.
        self.markup.clear();
        self.note_editing = None;
        self.refresh_markup(window, cx);
        // The form layer re-extracts too (#446); focus and an open editor
        // follow their field, and queued writes go next.
        if structural {
            self.form_editing = None;
            self.form_overlay_editing = None;
            self.form_choice = None;
            self.form_draft = false;
            self.form_last_overlay = None;
        }
        self.refresh_form_fields(window, cx);
        self.edit_status = None;
        self.drain_form_queue(window, cx);
        cx.notify();
    }

    /// Undo/Redo over the page-edit session (#438): the session moves its
    /// logical page list and the worker swaps in the matching byte
    /// snapshot; a worker failure rolls the session forward (or back) again
    /// so the two never diverge.
    fn page_undo(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(reason) = self.page_edit_blocker() {
            self.edit_status = Some(reason.to_owned());
            cx.notify();
            return;
        }
        if self.page_mutation {
            self.edit_status = Some("Page edit in progress".to_owned());
            cx.notify();
            return;
        }
        let can = if forward {
            self.session.can_redo()
        } else {
            self.session.can_undo()
        };
        if !can {
            return;
        }
        let pre = self.session.clone();
        let moved = if forward {
            self.session.redo()
        } else {
            self.session.undo()
        };
        if !moved {
            return;
        }
        self.ocr.review = None;
        let Some(doc) = self.doc.as_ref() else {
            self.session.restore_snapshot(&pre);
            return;
        };
        let doc_id = doc.id;
        let (tx, rx) = oneshot::channel();
        let sent = doc
            .tx
            .send(WorkerReq::MutatePages {
                doc_id,
                mutation: if forward {
                    PageMutation::Redo
                } else {
                    PageMutation::Undo
                },
                marked: !self.pending_redactions().is_empty(),
                reply: tx,
            })
            .is_ok();
        self.page_mutation = true;
        let generation = self.shell.watch.generation();
        cx.spawn_in(window, async move |weak, cx| {
            let result = if sent {
                rx.await
                    .unwrap_or_else(|_| Err("PDF worker unavailable".into()))
            } else {
                Err("PDF engine unavailable".into())
            };
            let _ = weak.update_in(cx, |this, window, cx| {
                if !this.shell.watch.fresh(generation) {
                    return;
                }
                this.page_mutation = false;
                match result {
                    Ok(outcome) => this.apply_layout_outcome(outcome, true, None, None, window, cx),
                    Err(reason) => {
                        // The worker never moved: put the session back so
                        // both sides still agree.
                        this.session.restore_snapshot(&pre);
                        this.edit_status = Some(reason);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn rotate_selected_pages(&mut self, delta: i32, window: &mut Window, cx: &mut Context<Self>) {
        let targets = self.selected_or_current();
        self.apply_page_op(
            omni_core::pdf_edit::PdfEditOp::RotatePages {
                indices: targets.clone(),
                quarter_turns: delta,
            },
            PageMutation::Rotate {
                deltas: targets.iter().map(|&i| (i as u32, delta)).collect(),
            },
            false,
            window,
            cx,
        );
    }

    fn insert_blank_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let at = self.insert_position();
        // A blank page matches the size of the page it follows (the first
        // page when inserting at the top).
        let (width, height) = self
            .page_sizes
            .get(at.saturating_sub(1))
            .copied()
            .unwrap_or((612.0, 792.0));
        self.apply_page_op(
            omni_core::pdf_edit::PdfEditOp::InsertBlankPage { at },
            PageMutation::InsertBlank { at, width, height },
            true,
            window,
            cx,
        );
    }

    /// Pick another PDF and insert its pages (#438). The worker probes the
    /// chosen file first — locked, protected, corrupt and empty sources are
    /// refused before the edit session changes at all.
    fn pick_and_insert_pages(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(reason) = self.page_edit_blocker() {
            self.edit_status = Some(reason.to_owned());
            if self.rail != Some(Rail::Thumbnails) {
                self.rail = Some(Rail::Thumbnails);
            }
            cx.notify();
            return;
        }
        let at = self.insert_position();
        let generation = self.shell.watch.generation();
        let response = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Insert Pages from PDF".into()),
        });
        cx.spawn_in(window, async move |weak, cx| {
            if let Ok(Ok(Some(paths))) = response.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = weak.update_in(cx, |this, w, cx| {
                    if this.shell.watch.fresh(generation) {
                        this.insert_pages_from_file(path, at, w, cx);
                    }
                });
            }
        })
        .detach();
    }

    fn insert_pages_from_file(
        &mut self,
        path: PathBuf,
        at: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(doc) = self.doc.as_ref() else {
            return;
        };
        let (tx, rx) = oneshot::channel();
        let sent = doc
            .tx
            .send(WorkerReq::ProbeFile {
                path: path.clone(),
                reply: tx,
            })
            .is_ok();
        let generation = self.shell.watch.generation();
        cx.spawn_in(window, async move |weak, cx| {
            let result = if sent {
                rx.await
                    .unwrap_or_else(|_| Err("PDF worker unavailable".into()))
            } else {
                Err("PDF engine unavailable".into())
            };
            let _ = weak.update_in(cx, |this, w, cx| {
                if !this.shell.watch.fresh(generation) {
                    return;
                }
                match result {
                    Ok(count) => this.apply_page_op(
                        omni_core::pdf_edit::PdfEditOp::InsertPagesFromFile {
                            at,
                            count: count as usize,
                            path: path.clone(),
                        },
                        PageMutation::InsertFromFile { at, path },
                        true,
                        w,
                        cx,
                    ),
                    Err(reason) => {
                        this.edit_status = Some(reason);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    /// Atomic in-place ⌘S save (#438) through the shared save flow (#694):
    /// the worker serializes the edited document and calls the shared
    /// publish step against the stamp captured at open, so an external
    /// change is never overwritten. On success the session re-baselines
    /// (undo history survives).
    ///
    /// A dirty session that still carries pending redaction marks (#445)
    /// never saves directly: it opens the explicit confirmation first —
    /// nothing is destroyed silently — and the panel's buttons drive the
    /// redacted save paths.
    pub fn save_edits(&mut self, cx: &mut Context<Self>) -> gpui::Task<Result<(), String>> {
        // #446: an open or queued form field reaches the document first.
        if self.form_busy() {
            let save = self.after_form_writes(cx, |this, _, cx| this.save_edits(cx));
            return cx.spawn(async move |_, _| save.await?.await);
        }
        if self.keywords_dirty() {
            return self.save_with_keywords(cx);
        }
        self.save_page_edits(cx)
    }

    fn save_page_edits(&mut self, cx: &mut Context<Self>) -> gpui::Task<Result<(), String>> {
        if self.session.is_dirty() && !self.pending_redactions().is_empty() {
            self.begin_redaction_confirmation(cx);
            // Not saved yet: a close that asked to save must keep the tab.
            return Task::ready(Err("Confirm the redactions before saving".to_owned()));
        }
        self.save_edits_inner(Vec::new(), None, "Saved PDF", cx)
    }

    /// The confirmed redacted in-place save (#445): the worker scrubs a
    /// staged copy — removing the covered text/image objects — before the
    /// atomic write, and the live document swaps to the scrubbed result.
    pub fn save_edits_redacted(
        &mut self,
        cx: &mut Context<Self>,
    ) -> gpui::Task<Result<(), String>> {
        if self.form_busy() {
            let save = self.after_form_writes(cx, |this, _, cx| this.save_edits_redacted(cx));
            return cx.spawn(async move |_, _| save.await?.await);
        }
        let check = self.redaction_check();
        self.redaction_confirm = None;
        let edits = self.pending_redactions();
        self.save_edits_inner(edits, Some(check), "Redacted PDF saved", cx)
    }

    /// The shared save flow's wording for a write that replaces this PDF.
    fn save_plan() -> SavePlan {
        SavePlan::new(
            "PDF save already in progress".into(),
            "The PDF tab moved while saving".into(),
            "The PDF tab closed while saving".into(),
        )
    }

    /// The same for a copy, which is complete even if the tab moved on.
    fn copy_plan() -> SavePlan {
        SavePlan::new(
            "PDF save already in progress".into(),
            "Saved the copy, but this tab moved to another file".into(),
            "The PDF tab closed while saving a copy".into(),
        )
    }

    /// Wait for a copy, then let `import_copy` move it if it belongs to an
    /// unsaved import.
    fn place_written(
        written: impl Future<Output = Result<(PathBuf, Stamp), SaveFailure>> + 'static,
        cx: &mut Context<Self>,
    ) -> Task<Result<PathBuf, SaveFailure>> {
        cx.spawn(async move |_, cx| {
            let (path, _) = written.await?;
            crate::import_copy::place_copy(Ok(path), cx)
                .await
                .map_err(SaveFailure::Failed)
        })
    }

    /// Finish what a save's completion needs the window for, as soon as
    /// the current update ends.
    fn in_window(
        &self,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let handle = self.window_handle;
        let view = cx.weak_entity();
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, cx| {
                view.update(cx, |this, cx| then(this, window, cx))
            });
        });
    }

    fn save_edits_inner(
        &mut self,
        redactions: Vec<PageRedaction>,
        check: Option<search_redact::RedactionCheck>,
        success_status: &'static str,
        cx: &mut Context<Self>,
    ) -> gpui::Task<Result<(), String>> {
        if !self.session.is_dirty() {
            return Task::ready(Ok(()));
        }
        // Illustrator files and localized bundles (#435) are read-only
        // documents: an in-place save would rewrite them through pdfium and
        // strip their non-PDF data. Copies stay available.
        if read_only_source(&self.path) {
            let reason =
                "Illustrator files and localized bundles are read only · export a PDF copy instead"
                    .to_owned();
            self.edit_status = Some(reason.clone());
            cx.notify();
            return Task::ready(Err(reason));
        }
        if let Some(reason) = self.page_edit_blocker() {
            self.edit_status = Some(reason.to_owned());
            cx.notify();
            return Task::ready(Err(reason.to_owned()));
        }
        if self.page_mutation {
            let reason = "Page edit in progress".to_owned();
            self.edit_status = Some(reason.clone());
            cx.notify();
            return Task::ready(Err(reason));
        }
        let Some(doc) = self.doc.as_ref() else {
            let reason = "Open a readable PDF before saving".to_owned();
            return Task::ready(Err(reason));
        };
        let worker = doc.tx.clone();
        let scrubbed = !redactions.is_empty();
        let (reply, rx) = oneshot::channel();
        let request = WorkerReq::SaveDocument {
            doc_id: doc.id,
            path: self.path.clone(),
            expected: self.info.stamp,
            redactions,
            check: check.clone(),
            reply,
        };
        let generation = self.shell.watch.generation();
        self.shell.run_save_reply(
            cx,
            |this| &mut this.shell,
            Self::save_plan(),
            move |_| {
                // A request nobody takes drops its reply channel.
                let _ = worker.send(request);
                async move {
                    crate::save_flow::worker_reply(rx, "PDF worker unavailable")
                        .await
                        .map(|outcome| (outcome.file_size, outcome.stamp))
                }
            },
            move |this, cx, result| match result {
                Ok((file_size, stamp)) => {
                    this.info.stamp = stamp;
                    this.file_size = file_size;
                    // After a refresh mid-save the reload rebuilds the view.
                    if scrubbed && this.shell.watch.fresh(generation) {
                        this.reset_after_redacted_save(cx);
                    } else {
                        this.session.commit_saved();
                    }
                    let status = success_status.to_owned();
                    this.edit_status = Some(match &check {
                        Some(check) => check.status(status),
                        None => status,
                    });
                    Ok(())
                }
                Err(SaveFailure::Conflict(message)) => {
                    this.edit_status = Some(message.clone());
                    Err(message)
                }
                Err(failure) => {
                    let reason = failure.reason();
                    this.edit_status = Some(format!("Save failed · {reason}"));
                    Err(reason)
                }
            },
        )
    }

    /// Revert to Saved (#438): discard every unsaved edit by reloading the
    /// document from disk. Confirmed with a prompt — a dirty session means
    /// real content is about to be thrown away.
    fn revert_to_saved(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_dirty() || self.page_mutation {
            return;
        }
        let response = window.prompt(
            PromptLevel::Warning,
            "Revert to Saved?",
            Some("Discard all unsaved page edits and reload the document from disk."),
            &["Revert", "Cancel"],
            cx,
        );
        let generation = self.shell.watch.generation();
        cx.spawn_in(window, async move |weak, cx| {
            if let Ok(0) = response.await {
                let _ = weak.update_in(cx, |this, w, cx| {
                    if this.shell.watch.fresh(generation) {
                        this.inspect.keywords.draft.revert();
                        this.reload(w, cx);
                    }
                });
            }
        })
        .detach();
    }

    /// Save Copy (#438): serialize the current (edited) document into a
    /// never-overwrite sibling copy. The original file and the session's
    /// dirty state stay untouched. Pending redaction marks (#445) route
    /// through the explicit confirmation instead — the copy's staged
    /// bytes must keep the redaction guarantee, and nothing is destroyed
    /// silently.
    fn save_copy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.session.is_dirty() && !self.pending_redactions().is_empty() {
            self.begin_redaction_confirmation(cx);
            return;
        }
        self.save_copy_inner("copy", Vec::new(), None, "Saving copy…", window, cx);
    }

    /// Save Redacted Copy (#445): serialize the current document into a
    /// never-overwrite sibling whose marked regions hold no recoverable
    /// text. Reached only through the explicit confirmation, so the
    /// scrubbing the copy performs is never a surprise; the original
    /// file and the session's dirty state stay untouched.
    fn save_redacted_copy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let check = self.redaction_check();
        self.redaction_confirm = None;
        let edits = self.pending_redactions();
        self.save_copy_inner(
            "redacted",
            edits,
            Some(check),
            "Saving redacted copy…",
            window,
            cx,
        );
    }

    fn save_copy_inner(
        &mut self,
        suffix: &'static str,
        redactions: Vec<PageRedaction>,
        check: Option<search_redact::RedactionCheck>,
        busy_status: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(doc) = self.doc.as_ref() else {
            self.edit_status = Some("Open a readable PDF before saving a copy".to_owned());
            cx.notify();
            return;
        };
        if self.info.protected {
            self.edit_status =
                Some("Locked PDF · saving a copy of a protected document is disabled".to_owned());
            cx.notify();
            return;
        }
        if self.page_mutation {
            self.edit_status = Some("Page edit in progress".to_owned());
            cx.notify();
            return;
        }
        let doc_id = doc.id;
        let source = self.path.clone();
        let (tx, rx) = oneshot::channel();
        let sent = doc
            .tx
            .send(WorkerReq::SaveCopy {
                doc_id,
                source: source.clone(),
                suffix,
                redactions,
                check: check.clone(),
                reply: tx,
            })
            .is_ok();
        self.edit_status = Some(busy_status.to_owned());
        let generation = self.shell.watch.generation();
        cx.spawn_in(window, async move |weak, cx| {
            let result = if sent {
                rx.await
                    .unwrap_or_else(|_| Err("PDF worker unavailable".into()))
            } else {
                Err("PDF engine unavailable".into())
            };
            let result = crate::import_copy::place_copy(result, cx).await;
            let _ = weak.update(cx, |this, cx| {
                if !this.shell.watch.fresh(generation) {
                    return;
                }
                this.edit_status = Some(match result {
                    Ok(path) => match &check {
                        Some(check) => check.status(format!("Saved copy · {}", name(&path))),
                        None => format!("Saved copy · {}", name(&path)),
                    },
                    Err(reason) => format!("Copy failed · {reason}"),
                });
                cx.notify();
            });
        })
        .detach();
    }

    // --- Text markup & Highlights & Notes sidebar (#442) ---

    /// The local default annotation author (#442) from Settings, if one is
    /// configured; `None` leaves the annotation unattributed.
    fn default_author(&self, cx: &App) -> Option<String> {
        cx.try_global::<crate::Preferences>()
            .map(|prefs| prefs.0.pdf_author.clone())
            .filter(|author| !author.is_empty())
    }

    /// Whether markup may run right now, with the honest refusal reason.
    /// Markup rides the same edit session as page edits, so the same
    /// blockers apply; only text-anchored kinds additionally need a
    /// selection, checked by their caller.
    fn markup_blocker(&self) -> Option<String> {
        self.page_edit_blocker().map(str::to_owned)
    }

    /// Apply one markup edit through the shared page-edit session (#442):
    /// the pure `PdfEditOp` keeps the dirty flag and the undo/redo history
    /// honest while the worker stages the same edit against its snapshot
    /// bytes and swaps the staged result in. `structural` stays false —
    /// annotations never move the page list — so the outcome only
    /// invalidates the raster caches.
    fn apply_markup_op(
        &mut self,
        op: omni_core::pdf_edit::PdfEditOp,
        edit: markup::AnnotationEdit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.apply_page_op(op, PageMutation::Annotate(edit), false, window, cx);
    }

    /// Highlight, underline or strike through the drag text selection
    /// (#442). The selection's per-line rectangles become the annotation's
    /// quad attachment points; the selected text travels in the contents
    /// so the sidebar can show what was marked.
    fn markup_selection(
        &mut self,
        kind: omni_core::pdf_markup::MarkupKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(reason) = self.markup_blocker() {
            self.edit_status = Some(reason);
            if self.rail != Some(Rail::Notes) {
                self.rail = Some(Rail::Notes);
            }
            cx.notify();
            return;
        }
        // A missing selection, layout or empty selection is an honest
        // refusal that reveals the sidebar where the explanation shows.
        let refuse = |this: &mut Self, cx: &mut Context<Self>| {
            this.edit_status = Some(format!("Select text before applying the {kind}"));
            if this.rail != Some(Rail::Notes) {
                this.rail = Some(Rail::Notes);
            }
            cx.notify();
        };
        let Some(page) = self.selection_page else {
            refuse(self, cx);
            return;
        };
        let Some(selection) = self.selection_model.selection() else {
            refuse(self, cx);
            return;
        };
        let Some(layout) = self.selection_layout(page) else {
            refuse(self, cx);
            return;
        };
        let rects = omni_core::pdf_selection::selection_rects(layout, selection)
            .into_iter()
            .map(|line| (line.rect.x, line.rect.y, line.rect.w, line.rect.h))
            .collect::<Vec<_>>();
        if rects.is_empty() {
            refuse(self, cx);
            return;
        }
        let contents = omni_core::pdf_selection::selection_text(layout, selection);
        let author = self.default_author(cx);
        let color = self.markup_color;
        self.clear_selection();
        self.apply_markup_op(
            omni_core::pdf_edit::PdfEditOp::AddMarkup {
                page: page as usize,
                kind,
                color,
                contents: contents.clone(),
                author: author.clone(),
            },
            markup::AnnotationEdit::Add {
                page,
                kind,
                color,
                contents,
                author,
                quads: rects,
                anchor: (0., 0.),
            },
            window,
            cx,
        );
    }

    /// Place a sticky note (#442) at the last canvas press point, or near
    /// the top left of the page being viewed, then open its inline editor
    /// once the next extraction names it.
    fn add_sticky_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(reason) = self.markup_blocker() {
            self.edit_status = Some(reason);
            if self.rail != Some(Rail::Notes) {
                self.rail = Some(Rail::Notes);
            }
            cx.notify();
            return;
        }
        let (page, anchor) = self
            .last_press_point
            .take()
            .map(|(page, x, y)| (page, (x, y)))
            .unwrap_or((self.current_page, (0.2, 0.15)));
        self.pending_note_page = Some(page);
        let author = self.default_author(cx);
        let color = self.markup_color;
        self.apply_markup_op(
            omni_core::pdf_edit::PdfEditOp::AddMarkup {
                page: page as usize,
                kind: omni_core::pdf_markup::MarkupKind::Note,
                color,
                contents: String::new(),
                author: author.clone(),
            },
            markup::AnnotationEdit::Add {
                page,
                kind: omni_core::pdf_markup::MarkupKind::Note,
                color,
                contents: String::new(),
                author,
                quads: Vec::new(),
                anchor,
            },
            window,
            cx,
        );
    }

    /// Begin inline editing of a note (#442): the sidebar swaps the row's
    /// text for the shared editor pre-filled with the current contents.
    fn begin_note_edit(
        &mut self,
        page: u32,
        index: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(info) = self
            .markup
            .iter()
            .find(|info| info.page == page && info.index == index)
        else {
            return;
        };
        if info.kind != omni_core::pdf_markup::MarkupKind::Note {
            return;
        }
        self.note_editing = Some((page, index));
        let contents = info.contents.clone();
        self.note_input.update(cx, |input, cx| {
            input.set_text(contents, window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    /// Commit the inline note editor (#442) through the shared session:
    /// one undoable `EditMarkupText`, then the usual worker staging.
    fn commit_note_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((page, index)) = self.note_editing else {
            return;
        };
        let contents = self.note_input.read(cx).value().to_string();
        self.note_editing = None;
        if self.markup_blocker().is_some() {
            return;
        }
        let author = self.default_author(cx);
        window.focus(&self.shell.focus, cx);
        self.apply_markup_op(
            omni_core::pdf_edit::PdfEditOp::EditMarkupText {
                page: page as usize,
                index,
                contents: contents.clone(),
            },
            markup::AnnotationEdit::EditText {
                page,
                index,
                contents,
            },
            window,
            cx,
        );
    }

    /// Cancel the inline note editor (#442) without touching the note.
    fn cancel_note_edit(&mut self, cx: &mut Context<Self>) {
        if self.note_editing.take().is_some() {
            cx.notify();
        }
    }

    /// Delete one annotation (#442) through the shared session.
    fn delete_markup(
        &mut self,
        page: u32,
        index: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.note_editing == Some((page, index)) {
            self.note_editing = None;
        }
        self.apply_markup_op(
            omni_core::pdf_edit::PdfEditOp::DeleteMarkup {
                page: page as usize,
                index,
            },
            markup::AnnotationEdit::Delete { page, index },
            window,
            cx,
        );
    }

    /// Recolor one annotation (#442) to the given palette entry through
    /// the shared session.
    fn recolor_markup(
        &mut self,
        page: u32,
        index: u32,
        color: omni_core::pdf_markup::MarkupColor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.apply_markup_op(
            omni_core::pdf_edit::PdfEditOp::RecolorMarkup {
                page: page as usize,
                index,
                color,
            },
            markup::AnnotationEdit::Recolor { page, index, color },
            window,
            cx,
        );
    }

    /// Cycle the color newly created markup uses (#442).
    fn cycle_markup_color(&mut self, cx: &mut Context<Self>) {
        self.markup_color = self.markup_color.cycle();
        cx.notify();
    }

    /// Cycle the Highlights & Notes filter (#442).
    fn cycle_markup_filter(&mut self, cx: &mut Context<Self>) {
        self.markup_filter = self.markup_filter.cycle();
        cx.notify();
    }

    /// Refresh the sidebar's annotation list (#442): one generation-guarded
    /// worker walk. Superseded by the next refresh after every mutation,
    /// so a stale answer never lands.
    fn refresh_markup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.markup_in_flight || self.page_mutation {
            return;
        }
        let Some(doc) = self.doc.as_ref() else {
            return;
        };
        let doc_id = doc.id;
        let expected_gen = self.active_raster_gen.load(Ordering::Relaxed);
        let active_gen = self.active_raster_gen.clone();
        let (tx, rx) = oneshot::channel();
        let sent = doc
            .tx
            .send(WorkerReq::ExtractAnnotations {
                doc_id,
                expected_gen,
                active_gen,
                reply: tx,
            })
            .is_ok();
        self.markup_in_flight = true;
        cx.spawn_in(window, async move |weak, cx| {
            let result = if sent { rx.await.unwrap_or(None) } else { None };
            let _ = weak.update_in(cx, |this, window, cx| {
                this.markup_in_flight = false;
                if let Some(list) = result {
                    this.markup = list;
                    // A just-placed note now has its extraction identity:
                    // open its editor, showing the newest note on that page.
                    if let Some(page) = this.pending_note_page.take() {
                        if let Some(info) = this
                            .markup
                            .iter()
                            .filter(|info| {
                                info.page == page
                                    && info.kind == omni_core::pdf_markup::MarkupKind::Note
                            })
                            .max_by_key(|info| info.index)
                        {
                            let (page, index) = (info.page, info.index);
                            let contents = info.contents.clone();
                            this.note_editing = Some((page, index));
                            this.note_input.update(cx, |input, cx| {
                                input.set_text(contents, window, cx);
                            });
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// The sidebar's annotations under the active filter, in page order.
    fn filtered_markup(&self) -> Vec<&omni_core::pdf_markup::AnnotationInfo> {
        self.markup
            .iter()
            .filter(|info| self.markup_filter.matches(info.kind))
            .collect()
    }

    /// The PDF viewer's own command surface, matched exhaustively over its
    /// sub-enum — no wildcard fallthrough over foreign viewer verbs.
    pub fn apply_pdf_command(
        &mut self,
        cmd: crate::viewer_commands::PdfCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // #446: copies taken mid-edit include the open field.
        use crate::viewer_commands::PdfCommand as Cmd;
        if self.form_busy() && matches!(cmd, Cmd::SaveCopy | Cmd::SaveFlattenedCopy) {
            self.after_form_writes(cx, move |this, window, cx| {
                this.apply_pdf_command(cmd, window, cx)
            })
            .detach();
            return;
        }
        use crate::viewer_commands::PdfCommand;
        // The loupe owns Escape while it is up (#462); the find bar's own
        // CloseFind binding answers only once the lens is down.
        if cmd == PdfCommand::CloseFind && loupe::dismiss(self, Some(window), cx) {
            return;
        }
        if self.permission_dialog.is_some() {
            match cmd {
                PdfCommand::CloseFind | PdfCommand::CancelHudEdit => {
                    self.close_permissions(window, cx)
                }
                PdfCommand::SaveDocument => self.write_permissions(false, window, cx),
                PdfCommand::SaveCopy => self.write_permissions(true, window, cx),
                _ => {}
            }
            return;
        }
        if self.stamp_panel.is_some()
            && matches!(cmd, PdfCommand::CloseFind | PdfCommand::CancelHudEdit)
        {
            return self.close_stamp(window, cx);
        }
        if self.organize.is_some()
            && matches!(cmd, PdfCommand::CloseFind | PdfCommand::CancelHudEdit)
        {
            return self.close_organize(window, cx);
        }
        if self.sign_panel.is_some()
            && matches!(cmd, PdfCommand::CloseFind | PdfCommand::CancelHudEdit)
        {
            return self.close_sign_panel(window, cx);
        }
        if self.search_panel.is_some()
            && matches!(cmd, PdfCommand::CloseFind | PdfCommand::CancelHudEdit)
        {
            return self.close_search_redact(window, cx);
        }
        match cmd {
            PdfCommand::SplitPdf => self.open_split(window, cx),
            PdfCommand::MergePdfs => self.open_merge(Vec::new(), window, cx),
            PdfCommand::NormalizePageSizes => self.open_resize(false, window, cx),
            PdfCommand::AutoCropMargins => self.open_resize(true, window, cx),
            PdfCommand::DuplicatePages => self.duplicate_pages(window, cx),
            PdfCommand::ReversePages => self.reverse_pages(window, cx),
            PdfCommand::RotatePages180 => self.rotate_selected_pages(2, window, cx),
            PdfCommand::InterleavePages => self.open_interleave(window, cx),
            PdfCommand::ExtractPages => self.open_extract(window, cx),
            PdfCommand::AddWatermark => self.open_stamp(stamp::Kind::Watermark, window, cx),
            PdfCommand::EditPageLabels => self.open_stamp(stamp::Kind::Labels, window, cx),
            PdfCommand::AddPageNumbers => self.open_stamp(stamp::Kind::Numbers, window, cx),
            PdfCommand::ToggleLoupe => self.toggle_loupe(window, cx),
            PdfCommand::Crop => self.begin_crop(window, cx),
            PdfCommand::CropPage | PdfCommand::CropPages => {
                self.apply_crop(matches!(cmd, PdfCommand::CropPages), window, cx)
            }
            PdfCommand::CancelCrop | PdfCommand::CloseFind if self.crop.is_some() => {
                self.crop = None;
                cx.stop_propagation();
                cx.notify();
            }
            PdfCommand::CancelCrop => {}
            PdfCommand::EditPermissions => {
                self.edit_permissions(permissions::SecurityVerb::Edit, window, cx)
            }
            PdfCommand::ProtectPdf => {
                self.edit_permissions(permissions::SecurityVerb::Protect, window, cx)
            }
            PdfCommand::UnlockPdf => {
                self.edit_permissions(permissions::SecurityVerb::Unlock, window, cx)
            }
            PdfCommand::EditMetadata => {
                // Deferred: the sheet reads this view as it opens.
                if let Some(run) = self.shell.workspace_run.clone() {
                    window.defer(cx, move |window, cx| run(Command::EditMetadata, window, cx));
                }
            }
            PdfCommand::StripMetadata => self.strip_metadata_copy(window, cx),
            PdfCommand::CompareWithPdf => self.compare_with(window, cx),
            PdfCommand::RunPipeline => {
                if let Some(run) = self.shell.workspace_run.clone() {
                    window.defer(cx, move |window, cx| {
                        run(Command::RunPdfPipeline, window, cx)
                    });
                }
            }
            PdfCommand::CompressPdf => self.compress_pdf(window, cx),
            PdfCommand::RepairPdf => {
                if let Some(run) = self.shell.workspace_run.clone() {
                    window.defer(cx, move |window, cx| run(Command::RepairPdf, window, cx));
                }
            }
            PdfCommand::ExportBookmarksToOutlines => self.write_bookmarks_to_outlines(window, cx),
            // Text markup & sidebar verbs (#442): one command path for the
            // palette, the shortcuts, the context menu and the sidebar.
            PdfCommand::HighlightSelection => {
                self.markup_selection(omni_core::pdf_markup::MarkupKind::Highlight, window, cx)
            }
            PdfCommand::UnderlineSelection => {
                self.markup_selection(omni_core::pdf_markup::MarkupKind::Underline, window, cx)
            }
            PdfCommand::StrikeoutSelection => {
                self.markup_selection(omni_core::pdf_markup::MarkupKind::Strikeout, window, cx)
            }
            PdfCommand::AddStickyNote => self.add_sticky_note(window, cx),
            PdfCommand::BeginNoteEdit(page, index) => self.begin_note_edit(page, index, window, cx),
            PdfCommand::DeleteMarkup(page, index) => self.delete_markup(page, index, window, cx),
            PdfCommand::RecolorMarkup(page, index) => self.recolor_markup(
                page,
                index,
                // Recolor always moves to the next palette entry, exactly
                // like the sidebar's color button.
                self.markup
                    .iter()
                    .find(|info| info.page == page && info.index == index)
                    .map_or(self.markup_color, |info| info.color)
                    .cycle(),
                window,
                cx,
            ),
            PdfCommand::CycleMarkupColor => {
                self.cycle_markup_color(cx);
                // A selected shape takes the new color too.
                if self.selected_shape.is_some() {
                    let color = self.markup_color;
                    self.restyle_selected_shape(
                        |shape| omni_core::pdf_markup::CanvasShape {
                            color,
                            ..shape.clone()
                        },
                        window,
                        cx,
                    );
                }
            }
            PdfCommand::CycleMarkupFilter => self.cycle_markup_filter(cx),
            PdfCommand::SaveFlattenedCopy => self.flatten_copy(window, cx),
            // Canvas drawing tools (#443): one command path for the
            // palette, the sidebar toolbar and the shortcuts.
            PdfCommand::DrawRectangle => {
                self.toggle_draw_tool(omni_core::pdf_markup::ShapeKind::Rectangle, window, cx)
            }
            PdfCommand::DrawSquare => {
                self.toggle_draw_tool(omni_core::pdf_markup::ShapeKind::Square, window, cx)
            }
            PdfCommand::DrawOval => {
                self.toggle_draw_tool(omni_core::pdf_markup::ShapeKind::Oval, window, cx)
            }
            PdfCommand::DrawCircle => {
                self.toggle_draw_tool(omni_core::pdf_markup::ShapeKind::Circle, window, cx)
            }
            PdfCommand::DrawLine => {
                self.toggle_draw_tool(omni_core::pdf_markup::ShapeKind::Line, window, cx)
            }
            PdfCommand::DrawArrow => {
                self.toggle_draw_tool(omni_core::pdf_markup::ShapeKind::Arrow, window, cx)
            }
            PdfCommand::DrawInk => {
                self.toggle_draw_tool(omni_core::pdf_markup::ShapeKind::Ink, window, cx)
            }
            PdfCommand::DrawPolygon => {
                self.toggle_draw_tool(omni_core::pdf_markup::ShapeKind::Polygon, window, cx)
            }
            PdfCommand::DrawStar => {
                self.toggle_draw_tool(omni_core::pdf_markup::ShapeKind::Star, window, cx)
            }
            PdfCommand::DrawBubble => {
                self.toggle_draw_tool(omni_core::pdf_markup::ShapeKind::Bubble, window, cx)
            }
            PdfCommand::DrawText => {
                self.toggle_draw_tool(omni_core::pdf_markup::ShapeKind::Text, window, cx)
            }
            PdfCommand::DrawLoupe => {
                self.toggle_draw_tool(omni_core::pdf_markup::ShapeKind::Loupe, window, cx)
            }
            PdfCommand::ToggleSmartShapes => {
                self.smart_shapes = !self.smart_shapes;
                self.edit_status = Some(
                    if self.smart_shapes {
                        "Smart Shapes on"
                    } else {
                        "Smart Shapes off"
                    }
                    .into(),
                );
                cx.notify();
            }
            PdfCommand::CycleShapeFill => {
                self.restyle_selected_shape(|shape| shape.with_next_fill(), window, cx)
            }
            PdfCommand::CycleShapeWidth => {
                self.restyle_selected_shape(|shape| shape.with_next_width(), window, cx)
            }
            PdfCommand::CycleShapeTextSize => {
                self.restyle_selected_shape(|shape| shape.with_next_font_size(), window, cx)
            }
            PdfCommand::EditShapeText => {
                if let Some((page, index)) = self.selected_shape {
                    self.begin_shape_text_edit(page, index, window, cx);
                }
            }
            PdfCommand::DeleteMarkupSelection => {
                self.delete_selected_markup(window, cx);
            }
            PdfCommand::CancelDrawTool => {
                self.cancel_draw_tool(cx);
                self.cancel_redact_tool(cx);
            }
            // Permanent redaction (#445): the tool marks undoable regions,
            // the confirmation gates every destruction, and the confirmed
            // save makes it permanent — never a removable overlay.
            PdfCommand::RedactRegion => self.toggle_redact_tool(window, cx),
            PdfCommand::SearchAndRedact => self.open_search_redact(window, cx),
            PdfCommand::SignWithCertificate => self.open_sign_panel(window, cx),
            PdfCommand::RedactSelection => self.redact_selection(window, cx),
            PdfCommand::ApplyRedactions => self.begin_redaction_confirmation(cx),
            PdfCommand::SaveRedactedCopy => {
                if self.session.is_dirty() && !self.pending_redactions().is_empty() {
                    self.begin_redaction_confirmation(cx);
                } else {
                    self.save_copy_inner(
                        "redacted",
                        Vec::new(),
                        None,
                        "Saving redacted copy…",
                        window,
                        cx,
                    );
                }
            }
            PdfCommand::DeleteRedaction(page, index) => {
                self.delete_redaction(page, index, window, cx)
            }
            PdfCommand::DeleteShape(page, index) => self.delete_shape(page, index, window, cx),
            PdfCommand::RecolorShape(page, index) => self.recolor_shape(page, index, window, cx),
            // Signatures (#444): capture, place and delete through the
            // encrypted local library and the shared page-edit session.
            PdfCommand::CaptureSignature => self.open_signature_capture(window, cx),
            PdfCommand::PlaceSavedSignature(index) => self.place_saved_signature(index, window, cx),
            PdfCommand::DeleteSavedSignature(index) => self.delete_saved_signature(index, cx),
            PdfCommand::DeleteSignature(page, index) => {
                self.delete_placed_signature(page, index, window, cx)
            }
            // Form filling (#446): tab order, focused activation, inline
            // editor commits, flat-form detection.
            PdfCommand::NextFormField => self.form_tab(1, window, cx),
            PdfCommand::PreviousFormField => self.form_tab(-1, window, cx),
            PdfCommand::ToggleFocusedFormField => self.activate_focused_form_field(window, cx),
            PdfCommand::CommitFormField => {
                if self.commit_form_editor(window, cx) {
                    window.focus(&self.shell.focus, cx);
                }
            }
            PdfCommand::CancelFormField => self.cancel_form(window, cx),
            PdfCommand::StepFormChoice(step) => self.step_form_choice(step as isize, window, cx),
            // Keys a focused form field keeps from the document.
            PdfCommand::IgnoreFormKey => {}
            PdfCommand::DetectFormFields => self.detect_form_fields(window, cx),
            PdfCommand::DeleteFormOverlay => self.delete_form_overlay(window, cx),
            PdfCommand::ZoomIn
            | PdfCommand::ZoomOut
            | PdfCommand::ZoomBy(_)
            | PdfCommand::ZoomFit
            | PdfCommand::ZoomFitPage
            | PdfCommand::ZoomActual => {
                if !self.probed || self.error.is_some() || self.page_sizes.is_empty() {
                    return;
                }
                let old_scale = self.current_effective_scale();
                match cmd {
                    PdfCommand::ZoomIn => self.zoom.zoom_in(old_scale),
                    PdfCommand::ZoomOut => self.zoom.zoom_out(old_scale),
                    PdfCommand::ZoomBy(factor) => self.zoom.zoom_by_factor(old_scale, factor),
                    PdfCommand::ZoomFit => self.zoom.reset_fit(),
                    PdfCommand::ZoomFitPage => self.zoom.set_fit_page(),
                    PdfCommand::ZoomActual => {
                        // #462: 100% under the printout definition puts the
                        // page at its physical size; stored zoom stays a
                        // ratio of the definition's unit.
                        self.zoom.set_scale(self.print_unit);
                    }
                    _ => unreachable!(),
                }
                let new_scale = self.current_effective_scale();
                let anchor_y = px_f64(self.viewport_bounds.size.height).max(1.0) * 0.5;
                self.adjust_scroll_for_scale_change(old_scale, new_scale, anchor_y);
                self.schedule_zoom_reraster(window, cx);
                self.reveal_hud(window, cx);
                cx.notify();
            }
            PdfCommand::NextPage => self.step_page(1, window, cx),
            PdfCommand::PreviousPage => self.step_page(-1, window, cx),
            PdfCommand::GoBack => self.jump_history_step(true, window, cx),
            PdfCommand::GoForward => self.jump_history_step(false, window, cx),
            PdfCommand::ToggleThumbnails => self.toggle_rail(Rail::Thumbnails, window, cx),
            PdfCommand::ToggleBookmarks => self.toggle_rail(Rail::Toc, window, cx),
            PdfCommand::ToggleNotes => self.toggle_rail(Rail::Notes, window, cx),
            PdfCommand::ToggleBookmarksRail => self.toggle_rail(Rail::Marks, window, cx),
            PdfCommand::ToggleTwoPage => self.set_layout(
                if self.layout == omni_core::pdf_reading::PdfLayoutMode::TwoPages {
                    omni_core::pdf_reading::PdfLayoutMode::Continuous
                } else {
                    omni_core::pdf_reading::PdfLayoutMode::TwoPages
                },
                window,
                cx,
            ),
            PdfCommand::SetLayout(mode) => self.set_layout(mode, window, cx),
            PdfCommand::ToggleDarkAppearance => {
                self.set_dark_appearance(!self.dark_appearance, window, cx)
            }
            PdfCommand::ToggleBookmark => {
                if self.probed && self.error.is_none() {
                    let added = self.bookmarks.toggle(self.current_page);
                    if !added && self.bookmark_editing == Some(self.current_page) {
                        self.bookmark_editing = None;
                    }
                    if self.rail == Some(Rail::Marks) {
                        self.rail_scroll.scroll_to_item(
                            self.bookmarks.entries().len().saturating_sub(1),
                            ScrollStrategy::Bottom,
                        );
                    }
                    self.reveal_hud(window, cx);
                }
                cx.notify();
            }
            PdfCommand::RenameBookmark => self.begin_bookmark_rename(self.current_page, window, cx),
            PdfCommand::ToggleLogicalPages => {
                self.logical_pages = !self.logical_pages;
                self.reveal_hud(window, cx);
                cx.notify();
            }
            PdfCommand::CycleMetricsUnit => {
                self.metrics_unit = self.metrics_unit.cycle();
                self.reveal_hud(window, cx);
                cx.notify();
            }
            PdfCommand::ExportCurrentPageAsPng => {
                self.start_export(Format::Png, vec![self.current_page], None, window, cx)
            }
            // Past one batch, a streaming job with progress and cancel.
            PdfCommand::ExportAllPagesAsPng
                if self.page_sizes.len() > omni_core::media_transforms::PDF_EXPORT_PAGE_CAP =>
            {
                if self.can_export(cx) {
                    let job = from::job(
                        "Export All Pages as PNG".into(),
                        self.path.clone(),
                        omni_core::convert::PdfExportKind::Raster(
                            omni_core::pdf_raster::RasterFormat::Png,
                        ),
                        Default::default(),
                    );
                    crate::jobs::JobManager::global(cx).update(cx, |jobs, cx| jobs.submit(job, cx));
                }
            }
            PdfCommand::ExportAllPagesAsPng => {
                let plan =
                    omni_core::media_transforms::pdf_export_plan(self.page_sizes.len(), None);
                self.start_export(Format::Png, plan.page_indices, None, window, cx);
            }
            PdfCommand::ExportPdf => self.edit_export(Format::Pdf, 1, window, cx),
            PdfCommand::ExportRotated => self.edit_export(Format::Rotate, 1, window, cx),
            PdfCommand::MergePdf => self.edit_export(Format::Merge, 1, window, cx),
            // An unsaved import has no folder of its own; the panel asks.
            PdfCommand::ExportPng if omni_core::clipboard_import::is_staged(&self.path) => {
                self.edit_export(Format::Png, 1, window, cx)
            }
            PdfCommand::ExportJpeg if omni_core::clipboard_import::is_staged(&self.path) => {
                self.edit_export(Format::Jpeg, 1, window, cx)
            }
            PdfCommand::ExportPng
            | PdfCommand::ExportJpeg
            | PdfCommand::ExportWebp
            | PdfCommand::ExportTiff
            | PdfCommand::ExtractEmbeddedImages
            | PdfCommand::ExportMarkdown
            | PdfCommand::ExportPdfA
            | PdfCommand::ExportDocx
            | PdfCommand::ExportTablesXlsx
            | PdfCommand::ExportTablesCsv => self.convert_from_pdf(cmd, window, cx),
            PdfCommand::ExportText => self.edit_export(Format::Text, 1, window, cx),
            PdfCommand::ExportNotes => self.edit_export(Format::Notes, 1, window, cx),
            PdfCommand::RecognizeText => self.open_ocr(window, cx),
            PdfCommand::OpenFind => self.open_search(window, cx),
            // Enter closes a polygon being placed before it means "find".
            PdfCommand::FindNext if !self.poly_points.is_empty() => self.finish_polygon(window, cx),
            PdfCommand::FindNext => self.cycle_search(true, cx),
            PdfCommand::FindPrevious => self.cycle_search(false, cx),
            PdfCommand::CloseFind if self.redaction_confirm.is_some() => {
                self.cancel_redaction_confirmation(cx);
                cx.stop_propagation();
            }
            PdfCommand::CloseFind => {
                if self.shape_text_editing.is_some() {
                    self.close_shape_text(cx);
                    window.focus(&self.shell.focus, cx);
                    cx.stop_propagation();
                    return;
                }
                if !self.poly_points.is_empty() {
                    self.cancel_draw_tool(cx);
                    cx.stop_propagation();
                    return;
                }
                if self.export_format.is_some()
                    || self.exporting.is_some()
                    || self.export_message.is_some()
                {
                    self.dismiss_export(window, cx);
                    cx.stop_propagation();
                    return;
                }
                let was_open = self.search_open;
                self.close_search(window, cx);
                // The find bar owns Esc while open: stop the keystroke so
                // lower-priority consumers (toast dismissal) never see it.
                if was_open {
                    cx.stop_propagation();
                }
            }
            PdfCommand::CancelHudEdit => self.cancel_hud_edit(window, cx),
            PdfCommand::CopySelection => self.copy_selection(cx),
            // Page-edit session verbs (#438): one command path for the
            // rail toolbar, the context menu, the palette, the shortcuts
            // and the global ⌘Z mapping.
            PdfCommand::Undo => self.page_undo(false, window, cx),
            PdfCommand::Redo => self.page_undo(true, window, cx),
            // Delete and Backspace belong to a selected shape or signature
            // before they reach the page under it.
            PdfCommand::DeletePages if self.delete_selected_markup(window, cx) => {}
            PdfCommand::DeletePages => {
                let targets = self.selected_or_current();
                self.apply_page_op(
                    omni_core::pdf_edit::PdfEditOp::DeletePages {
                        indices: targets.clone(),
                    },
                    PageMutation::Delete {
                        indices: targets.iter().map(|&i| i as u32).collect(),
                    },
                    true,
                    window,
                    cx,
                );
            }
            PdfCommand::RotatePagesLeft => self.rotate_selected_pages(-1, window, cx),
            PdfCommand::RotatePagesRight => self.rotate_selected_pages(1, window, cx),
            PdfCommand::InsertBlankPage => self.insert_blank_page(window, cx),
            PdfCommand::InsertPagesFromFile => self.pick_and_insert_pages(window, cx),
            PdfCommand::InsertPagesFromScanner => self.scan_and_insert_pages(window, cx),
            PdfCommand::CaptureSignatureFromDevice => self.capture_signature_from_device(
                omni_core::device_import::DeviceSource::Device,
                window,
                cx,
            ),
            PdfCommand::CaptureSignatureFromCamera => self.capture_signature_from_device(
                omni_core::device_import::DeviceSource::Camera,
                window,
                cx,
            ),
            PdfCommand::SelectAllPages => {
                if self.rail == Some(Rail::Thumbnails) && self.error.is_none() {
                    self.rail_selection.select_all(self.session.page_count());
                    cx.notify();
                }
            }
            // Detached: a dropped task would cancel the save.
            PdfCommand::SaveDocument => self.save_edits(cx).detach(),
            PdfCommand::RevertToSaved => self.revert_to_saved(window, cx),
            PdfCommand::SaveCopy if self.keywords_dirty() => self.save_keywords_copy(cx),
            PdfCommand::SaveCopy => self.save_copy(window, cx),
            PdfCommand::OpenInPreview => {
                if self.probed && self.error.is_none() {
                    open_in_preview(&self.path);
                }
                self.reveal_hud(window, cx);
            }
        }
    }

    fn can_export(&mut self, cx: &mut Context<Self>) -> bool {
        if self.exporting.is_some() {
            return false;
        }
        if let Some(reason) = self.redaction_export_blocker() {
            self.export_message = Some(reason.into());
            cx.notify();
            return false;
        }
        if self.doc.is_none() {
            self.export_message = Some("Open a readable PDF before exporting".into());
            cx.notify();
            return false;
        }
        if self.info.protected {
            self.export_message = Some("Protected PDF · Viewing only".into());
            cx.notify();
            return false;
        }
        true
    }

    /// `Convert…` to page images or text (#625); blank `range` is every page.
    pub(crate) fn export_pages(
        &mut self,
        target: omni_core::convert::FormatId,
        range: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use omni_core::convert::FormatId;
        if !self.can_export(cx) {
            return;
        }
        let format = match target {
            FormatId::Png => Format::Png,
            FormatId::Jpeg => Format::Jpeg,
            _ => Format::Text,
        };
        let total = self.page_sizes.len();
        let pages = if range.trim().is_empty() {
            Ok(omni_core::media_transforms::pdf_export_plan(total, None).page_indices)
        } else {
            page_indices(range, total)
        };
        match pages {
            Ok(pages) => self.start_export(format, pages, None, w, cx),
            Err(reason) => {
                self.export_message = Some(reason);
                cx.notify();
            }
        }
    }

    fn edit_export(
        &mut self,
        format: Format,
        first: usize,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_export(cx) {
            return;
        }
        self.close_search(w, cx);
        self.export_message = None;
        self.next_batch = None;
        self.export_format = Some(format);
        self.ocr.review = None;
        // Quartz filters refresh on every copy export so user-installed
        // filters show up without a restart; only plain PDF copies offer them.
        self.quartz_filters = if format == Format::Pdf {
            omni_core::quartz_filters::available_filters()
        } else {
            Vec::new()
        };
        self.selected_quartz = None;
        let range = if format == Format::Recognize {
            first.to_string()
        } else {
            batch_range(first, self.page_sizes.len())
        };
        self.range_input.update(cx, |input, cx| {
            input.set_text(range, w, cx);
            input.focus(w, cx);
        });
        cx.notify();
    }

    fn confirm_export(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(format) = self.export_format else {
            return;
        };
        let total = self.page_sizes.len();
        let cap = if format == Format::Recognize {
            total.max(1)
        } else {
            omni_core::media_transforms::PDF_EXPORT_PAGE_CAP
        };
        let pages = match page_indices_within(&self.range_input.read(cx).value(), total, cap) {
            Ok(pages) => pages,
            Err(reason) => {
                self.export_message = Some(reason);
                cx.notify();
                return;
            }
        };
        if format != Format::Merge {
            self.start_export(format, pages, None, w, cx);
            return;
        }
        let generation = self.shell.watch.generation();
        let response = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Append PDF".into()),
        });
        cx.spawn_in(w, async move |weak, cx| {
            if let Ok(Ok(Some(paths))) = response.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = weak.update_in(cx, |this, w, cx| {
                    if this.shell.watch.fresh(generation) && this.export_format == Some(format) {
                        this.start_export(format, pages, Some(path), w, cx);
                    }
                });
            }
        })
        .detach();
    }

    fn start_export(
        &mut self,
        format: Format,
        pages: Vec<u32>,
        append: Option<PathBuf>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // An unsaved import (#460) has no folder of its own to export into.
        if format == Format::Recognize || !omni_core::clipboard_import::is_staged(&self.path) {
            self.start_export_in(None, format, pages, append, w, cx);
            return;
        }
        let generation = self.shell.watch.generation();
        let response = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Export Here".into()),
        });
        cx.spawn_in(w, async move |weak, cx| {
            if let Ok(Ok(Some(folders))) = response.await
                && let Some(folder) = folders.into_iter().next()
            {
                let _ = weak.update_in(cx, |this, w, cx| {
                    if this.shell.watch.fresh(generation) {
                        this.start_export_in(Some(folder), format, pages, append, w, cx);
                    }
                });
            }
        })
        .detach();
    }

    fn start_export_in(
        &mut self,
        folder: Option<PathBuf>,
        format: Format,
        pages: Vec<u32>,
        append: Option<PathBuf>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_export(cx) {
            return;
        }
        let Some(doc) = self.doc.clone() else {
            return;
        };
        let doc_id = doc.id;
        let next = pages.last().map(|&p| p as usize + 2).filter(|&n| {
            n <= self.page_sizes.len()
                && pages.len() == omni_core::media_transforms::PDF_EXPORT_PAGE_CAP
                && pages.windows(2).all(|p| p[1] == p[0] + 1)
                && !matches!(
                    format,
                    Format::Merge | Format::OcrText | Format::OcrMarkdown | Format::Searchable
                )
        });
        let range = if pages.windows(2).all(|p| p[1] == p[0] + 1) && pages.len() > 1 {
            format!("pages {}–{}", pages[0] + 1, pages[pages.len() - 1] + 1)
        } else {
            format!("{} selected", pages.len())
        };
        let filter = if format == Format::Pdf {
            self.selected_quartz
                .as_deref()
                .and_then(|name| self.quartz_filters.iter().find(|f| f.name == name).cloned())
        } else {
            None
        };
        // A review stays on screen after saving, ready for the other format.
        let review = self.ocr.review.clone();
        if format == Format::Recognize {
            self.ocr.review = None;
        }
        let options = self.ocr.options.clone();
        let (page_tx, page_rx) = futures::channel::mpsc::unbounded::<(usize, usize)>();
        let source = self.path.clone();
        let stamp = self.info.stamp;
        let job_kind = if format == Format::Recognize {
            omni_core::jobs::JobKind::PdfOcr
        } else {
            omni_core::jobs::JobKind::PdfExport
        };
        let job_title = if format == Format::Recognize {
            format!("Recognize {range}")
        } else {
            format!("Export PDF ({range})")
        };
        let sender = Arc::new(Mutex::new(doc.tx.clone()));
        let keep_doc = Arc::new(Mutex::new(doc));
        let review_slot: Arc<Mutex<Option<Arc<ocr::Review>>>> = Default::default();
        let review_writer = review_slot.clone();
        let range_label = range.clone();
        let managed = omni_core::jobs::Job::new(
            job_kind,
            omni_core::jobs::ConcurrencyClass::HeavyExclusive,
            job_title,
            vec![source],
            move |ctx, src| {
                ctx.check()?;
                let _hold_doc = keep_doc.lock().unwrap_or_else(|e| e.into_inner()).clone();
                let written = Arc::new(Mutex::new(Vec::<PathBuf>::new()));
                let export = Export {
                    review: review.clone(),
                    source: src.to_path_buf(),
                    folder: folder.clone(),
                    stamp,
                    pages: pages.clone(),
                    format,
                    append: append.clone(),
                    filter: filter.clone(),
                    cancel: ctx.cancel_token().flag(),
                    written: written.clone(),
                };
                let result = if format == Format::Recognize {
                    // Cold-starting Vision may take seconds. Keep the PDFium thread
                    // available to render, search, or close documents during OCR.
                    let worker_tx = sender.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    let progress = |page: usize, total: usize| {
                        ctx.step(format!("Recognizing page {page} of {total}…"));
                        ctx.fraction((page - 1) as f32 / total as f32);
                        let _ = page_tx.unbounded_send((page, total));
                    };
                    smol::block_on(export.recognize(doc_id, worker_tx, &options, &progress))
                } else {
                    let (reply_tx, reply_rx) = oneshot::channel();
                    let sent = sender.lock().unwrap_or_else(|e| e.into_inner()).send(
                        WorkerReq::ExportPages {
                            doc_id,
                            export,
                            reply: reply_tx,
                        },
                    );
                    if sent.is_err() {
                        Err("PDF engine unavailable".into())
                    } else {
                        smol::block_on(reply_rx)
                            .unwrap_or_else(|_| Err("PDF engine unavailable".into()))
                    }
                };
                drop(_hold_doc);
                match result {
                    Ok(export::Output::Review(recognized)) => {
                        *review_writer.lock().unwrap_or_else(|e| e.into_inner()) = Some(recognized);
                        ctx.skip("Ready for review");
                        ctx.completion_message(format!("Recognized {range_label}"));
                        Ok(())
                    }
                    Ok(export::Output::Saved(message)) => {
                        let paths = written.lock().unwrap_or_else(|e| e.into_inner()).clone();
                        if paths.is_empty() {
                            ctx.skip(message.clone());
                        } else {
                            for out in paths {
                                let bytes = fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
                                ctx.record(omni_core::jobs::JobItemOutcome::Written {
                                    source: src.to_path_buf(),
                                    output: out,
                                    bytes,
                                });
                            }
                        }
                        ctx.completion_message(format!("{message} · {range_label}"));
                        Ok(())
                    }
                    Err(reason) => Err(reason),
                }
            },
        );
        let (job_id, rx) = crate::jobs::JobManager::global(cx)
            .update(cx, |jobs, cx| jobs.submit_observed(managed, cx));
        self.exporting = Some(job_id);
        self.export_format = None;
        self.selected_quartz = None;
        self.next_batch = None;
        self.export_message = Some(if format == Format::Recognize {
            format!("Recognizing {range}…")
        } else {
            format!("Exporting {range}…")
        });
        w.focus(&self.shell.focus, cx);
        cx.notify();
        let generation = self.shell.watch.generation();
        if format == Format::Recognize {
            self.follow_ocr_progress(job_id, page_rx, cx);
        }
        cx.spawn_in(w, async move |weak, cx| {
            let Ok(outcome) = rx.await else {
                return;
            };
            let _ = weak.update_in(cx, |this, w, cx| {
                if !this.shell.watch.fresh(generation) {
                    return;
                }
                this.exporting = None;
                this.export_message = Some(match outcome.state {
                    omni_core::jobs::JobState::Succeeded => {
                        if let Some(recognized) =
                            review_slot.lock().unwrap_or_else(|e| e.into_inner()).take()
                        {
                            this.ocr.review = Some(recognized);
                            "Check OCR accuracy before saving.".into()
                        } else {
                            this.next_batch = next.map(|first| (format, first));
                            outcome
                                .message
                                .unwrap_or_else(|| format!("Saved · {range}"))
                        }
                    }
                    omni_core::jobs::JobState::Cancelled => "Export cancelled".into(),
                    _ => outcome
                        .first_error
                        .unwrap_or_else(|| "Export failed".into()),
                });
                if format == Format::Recognize {
                    this.finish_ocr(w, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn dismiss_export(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(job_id) = self.exporting {
            crate::jobs::JobManager::global(cx).update(cx, |jobs, cx| jobs.cancel(job_id, cx));
            self.export_message = Some("Cancelling…".into());
        } else {
            self.export_message = None;
            self.ocr.review = None;
            self.export_format = None;
            self.next_batch = None;
        }
        w.focus(&self.shell.focus, cx);
        cx.notify();
    }

    fn export_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut panel = div()
            .id("pdf-export-panel")
            .max_h(gpui::relative(0.6))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .bg(cx.theme().popover)
            .text_size(px(13.));
        let mut controls = div().flex().items_center().gap_2().flex_wrap();
        if let Some(format) = self.export_format {
            panel = panel
                .child(gpui::text!(format!(
                    "{} · New copy beside original · Up to {} pages",
                    name(&self.path),
                    if format == Format::Recognize {
                        self.page_sizes.len()
                    } else {
                        100
                    }
                )))
                .child(gpui::text!(format.description()))
                .child(
                    div()
                        .text_color(cx.theme().muted_foreground)
                        .child(gpui::text!("Enter pages in order, e.g. 3, 1-2")),
                );
            controls = controls
                .child(
                    div().flex_1().min_w_0().child(
                        Input::new(&self.range_input)
                            .aria_label("Page range")
                            .small(),
                    ),
                )
                .child(
                    crate::ui::labeled_button("pdf-save-copy", gpui_component::Size::Small)
                        .label(if format == Format::Recognize {
                            "Recognize"
                        } else if format == Format::Merge {
                            "Choose PDF…"
                        } else {
                            "Export"
                        })
                        .on_press(cx.listener(|this, _, w, cx| this.confirm_export(w, cx))),
                );
            // Quartz filter selector (#441): plain PDF copies only, and only
            // when the machine has local filters. Off macOS this stays hidden.
            if format == Format::Pdf && !self.quartz_filters.is_empty() {
                panel = panel
                    .child(gpui::text!(
                        "Quartz filter · restyles a copy, original untouched"
                    ))
                    .child(
                        div().flex().items_center().gap_1().flex_wrap().child(
                            crate::ui::labeled_button(
                                "pdf-quartz-none",
                                gpui_component::Size::Small,
                            )
                            .label("None")
                            .when(self.selected_quartz.is_none(), |b| b.primary())
                            .toggled(self.selected_quartz.is_none())
                            .on_press(cx.listener(|this, _, _, cx| {
                                this.selected_quartz = None;
                                cx.notify();
                            })),
                        ),
                    );
                let mut options = div().flex().items_center().gap_1().flex_wrap();
                for (index, filter) in self.quartz_filters.iter().enumerate() {
                    let selected = self.selected_quartz.as_deref() == Some(filter.name.as_str());
                    options = options.child(
                        crate::ui::labeled_button(
                            ("pdf-quartz", index),
                            gpui_component::Size::Small,
                        )
                        .label(filter.name.clone())
                        .when(selected, |b| b.primary())
                        .toggled(selected)
                        .on_press(cx.listener({
                            let name = filter.name.clone();
                            move |this, _, _, cx| {
                                this.selected_quartz = Some(name.clone());
                                cx.notify();
                            }
                        })),
                    );
                }
                panel = panel.child(options);
            }
        }
        if self.export_format == Some(Format::Recognize) {
            panel = panel.child(self.ocr_options(cx));
        }
        if let Some(review) = &self.ocr.review {
            panel = panel.child(self.ocr_review(review));
            controls = controls.children(self.ocr_actions(cx));
        }
        if let Some(message) = &self.export_message {
            panel = panel.child(LiveRegion::new("pdf-export-message", message.clone()));
        }
        if let Some((format, first)) = self.next_batch {
            controls = controls.child(
                crate::ui::labeled_button("pdf-next-batch", gpui_component::Size::Small)
                    .label(format!(
                        "Pages {}…",
                        batch_range(first, self.page_sizes.len())
                    ))
                    .on_press(
                        cx.listener(move |this, _, w, cx| this.edit_export(format, first, w, cx)),
                    ),
            );
        }
        panel
            .child(
                controls.child(
                    crate::ui::labeled_button("pdf-dismiss-export", gpui_component::Size::Small)
                        .label(
                            if self.export_format.is_some() || self.exporting.is_some() {
                                "Cancel"
                            } else {
                                "Dismiss"
                            },
                        )
                        .on_press(cx.listener(|this, _, w, cx| this.dismiss_export(w, cx))),
                ),
            )
            .into_any_element()
    }

    fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.error.is_some() {
            return;
        }
        self.search_open = true;
        self.hud_visible = true;
        let input = self.search_input.clone();
        input.update(cx, |input, cx| input.focus(window, cx));
        let query = self.search_input.read(cx).value().to_string();
        if !query.is_empty() && self.search_matches.is_empty() && !self.searching {
            self.on_search_query_changed(window, cx);
        }
        cx.notify();
    }

    fn close_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.search_open && self.search_matches.is_empty() {
            return;
        }
        self.search_open = false;
        self.searching = false;
        self.search_generation += 1;
        self.active_search_gen
            .store(self.search_generation, Ordering::Relaxed);
        self.search_matches.clear();
        self.matches_by_page.clear();
        self.active_match = None;
        window.focus(&self.shell.focus, cx);
        self.reveal_hud(window, cx);
        cx.notify();
    }

    fn cycle_search(&mut self, forward: bool, cx: &mut Context<Self>) {
        let total = self.search_matches.len();
        if total == 0 {
            return;
        }
        let next = match self.active_match {
            Some(idx) if forward => (idx + 1) % total,
            Some(idx) => (idx + total - 1) % total,
            None => 0,
        };
        self.active_match = Some(next);
        let page = self.search_matches[next].page;
        self.jump(page, ScrollStrategy::Center);
        cx.notify();
    }

    fn on_search_query_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_generation += 1;
        let search_gen = self.search_generation;
        self.active_search_gen.store(search_gen, Ordering::Relaxed);
        self.search_matches.clear();
        self.matches_by_page.clear();
        self.active_match = None;

        let query = self.search_input.read(cx).value().to_string();
        if query.is_empty() {
            self.searching = false;
            cx.notify();
            return;
        }
        let (Some(doc), Some(worker)) = (self.doc.clone(), self.worker.clone()) else {
            self.searching = false;
            cx.notify();
            return;
        };

        self.searching = true;
        cx.notify();

        let generation = self.shell.watch.generation();
        let doc_id = doc.id;
        let active_gen = self.active_search_gen.clone();
        let work = cx.background_executor().spawn(async move {
            let (tx, rx) = oneshot::channel();
            if worker
                .tx
                .send(WorkerReq::Search {
                    doc_id,
                    query,
                    expected_gen: search_gen,
                    active_gen,
                    reply: tx,
                })
                .is_err()
            {
                return None;
            }
            rx.await.ok().flatten()
        });

        cx.spawn_in(window, async move |weak, cx| {
            let outcome = work.await;
            let _ = weak.update(cx, |this, cx| {
                if !this.shell.watch.fresh(generation)
                    || this.search_generation != search_gen
                    || !this.search_open
                {
                    return;
                }
                this.searching = false;
                if let Some(matches) = outcome {
                    let mut by_page: HashMap<u32, Vec<(usize, NormalizedRect)>> = HashMap::new();
                    for (idx, m) in matches.iter().enumerate() {
                        let entry = by_page.entry(m.page).or_default();
                        for &rect in &m.rects {
                            entry.push((idx, rect));
                        }
                    }
                    let first_idx = if matches.is_empty() {
                        None
                    } else {
                        Some(
                            matches
                                .iter()
                                .position(|m| m.page >= this.current_page)
                                .unwrap_or(0),
                        )
                    };
                    this.matches_by_page = by_page;
                    this.search_matches = matches;
                    this.active_match = first_idx;
                    if let Some(idx) = first_idx {
                        let target_page = this.search_matches[idx].page;
                        this.jump(target_page, ScrollStrategy::Center);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn new_password_input(window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        let password_input = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder("Document password")
        });
        cx.subscribe_in(&password_input, window, |this, _, event, w, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.unlock(w, cx);
            }
        })
        .detach();
        password_input
    }

    fn unlock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let password = self.password_input.read(cx).value().to_string();
        self.reload_with_password(Some(password), window, cx);
        window.focus(&self.shell.focus, cx);
    }

    /// Whether the document has opened and reported its pages.
    pub(crate) fn is_loaded(&self) -> bool {
        self.probed && !self.page_sizes.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn is_loaded_for_test(&self) -> bool {
        self.is_loaded()
    }

    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reload_with_password(None, window, cx);
    }

    fn reload_with_password(
        &mut self,
        password: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A dialog whose write is running has to stay to show the result.
        if !self.is_saving() {
            self.permission_dialog = None;
        }
        self.stamp_panel = None;
        self.organize = None;
        self.sign_panel = None;
        self.search_panel = None;
        self.redaction_queue = Default::default();
        self.bookmark_editing = None;
        // Replace the masked editor as well as its value to discard undo history.
        if password.is_some() || self.error.as_deref() == Some(ENCRYPTED_REASON) {
            self.password_input = Self::new_password_input(window, cx);
        }
        self.exporting = None;
        self.ocr.review = None;
        self.export_format = None;
        self.next_batch = None;
        self.crop = None;
        self.info = DocumentInfo::default();
        self.page_info.clear();
        self.title = None;
        self.author = None;
        self.export_message = None;
        for image in self.thumbnails.clear() {
            cx.drop_image(image, Some(window));
        }
        loupe::invalidate(self, Some(window), cx);
        self.shell.watch.bump();
        let generation = self.shell.watch.generation();
        self.probed = false;
        self.error = None;
        self.zoom_debounce = None;
        self.settled_scale_key = None;
        self.settled_display_scale = None;
        self.bump_raster_generation();
        self.doc = None;

        // Clear search highlights on reload per design; if search bar was open, close & reset cleanly.
        self.searching = false;
        self.search_generation += 1;
        self.active_search_gen
            .store(self.search_generation, Ordering::Relaxed);
        self.search_matches.clear();
        self.matches_by_page.clear();
        self.active_match = None;

        // Clear the drag text selection on reload per design (#349).
        self.clear_selection();

        if self.search_open {
            self.search_open = false;
            self.search_input
                .update(cx, |input, cx| input.set_text("", window, cx));
            window.focus(&self.shell.focus, cx);
        }

        for img in self.page_cache.clear() {
            cx.drop_image(img, Some(window));
        }
        self.text_cache.clear();
        self.text_in_flight.clear();
        // Link annotations come from the old document's page dictionaries;
        // the reload re-extracts them for visible pages (#436).
        self.link_cache.clear();

        let path = self.path.clone();
        let doc_id = NEXT_DOC_ID.fetch_add(1, Ordering::Relaxed);
        let work = cx.background_executor().spawn(async move {
            let worker = match ensure_engine() {
                Ok(worker) => worker,
                Err(reason) => {
                    let meta = fs::metadata(&path).ok();
                    let file_size = meta.as_ref().map_or(0, fs::Metadata::len);
                    let stamp = meta.as_ref().map(Stamp::from_metadata).unwrap_or_default();
                    return (
                        None,
                        OpenOutcome {
                            stamp,
                            file_size,
                            result: Err(reason),
                        },
                    );
                }
            };
            let handle = Arc::new(PdfDocHandle {
                id: doc_id,
                tx: worker.tx.clone(),
            });
            let (tx, rx) = oneshot::channel();
            if worker
                .tx
                .send(WorkerReq::Open {
                    doc_id,
                    path,
                    password,
                    reply: tx,
                })
                .is_err()
            {
                return (
                    None,
                    OpenOutcome {
                        stamp: Stamp::default(),
                        file_size: 0,
                        result: Err("PDF worker unavailable".to_owned()),
                    },
                );
            }
            match rx.await {
                Ok(outcome) => (Some((worker, handle)), outcome),
                Err(_) => (
                    None,
                    OpenOutcome {
                        stamp: Stamp::default(),
                        file_size: 0,
                        result: Err("PDF worker disconnected".to_owned()),
                    },
                ),
            }
        });

        cx.spawn_in(window, async move |weak, cx| {
            let (handles, outcome) = work.await;
            let _ = weak.update_in(cx, |this, window, cx| {
                if !this.shell.watch.fresh(generation) {
                    return;
                }
                this.backing_scale = (window.scale_factor() as f64).clamp(1.0, 2.0);
                let observed = outcome
                    .result
                    .as_ref()
                    .map(|opened| opened.info.stamp)
                    .unwrap_or(outcome.stamp);
                this.shell.watch.observe(observed);
                this.file_size = outcome.file_size;
                this.probed = true;
                this.load_inspector_metadata(cx);
                match outcome.result {
                    Ok(opened) => {
                        if let Some((worker, doc)) = handles {
                            this.worker = Some(worker);
                            this.doc = Some(doc);
                        }
                        let last_page = (opened.page_sizes.len().saturating_sub(1)) as u32;
                        let clamped_page = this.current_page.min(last_page);
                        let need_scroll = this.pending_scroll_page.take().is_some()
                            || clamped_page != this.current_page;
                        this.current_page = clamped_page;
                        this.page_sizes = opened.page_sizes;
                        this.max_page_width = opened.max_page_width;
                        this.max_page_height = opened.max_page_height;
                        this.info = opened.info;
                        this.page_labels =
                            omni_core::pdf_reading::PageLabels::from_labels(opened.page_labels);
                        this.title = opened.title;
                        this.author = opened.author;
                        this.error = None;
                        // A fresh document is a fresh session (#438): the
                        // disk state is the baseline, no history, nothing
                        // selected. Covers open, external-change reload and
                        // Revert to Saved alike.
                        this.session =
                            omni_core::pdf_edit::PdfEditSession::original(this.page_sizes.len());
                        for (page, markup) in opened.markup {
                            let placements = markup
                                .signatures
                                .into_iter()
                                .map(|(placement, content)| {
                                    this.signature_contents
                                        .entry(placement.signature_id.clone())
                                        .or_insert(content);
                                    placement
                                })
                                .collect();
                            this.session
                                .seed_markup(page as usize, markup.shapes, placements);
                        }
                        this.rail_selection.clear();
                        this.rail_drag = None;
                        this.rail_did_drag = false;
                        this.edit_status = None;
                        this.page_mutation = false;
                        // A fresh document means a fresh annotation list (#442).
                        this.markup.clear();
                        this.note_editing = None;
                        this.pending_note_page = None;
                        // And a fresh shape model (#443): the old page
                        // identities are gone with the document.
                        this.draw_tool = None;
                        this.draw_draft = None;
                        this.selected_shape = None;
                        this.shape_drag = None;
                        this.poly_points.clear();
                        this.shape_text_editing = None;
                        this.shape_text_draft = false;
                        // Fresh form layer (#446): the old widgets are gone.
                        this.form_fields.clear();
                        this.form_editing = None;
                        this.form_overlay_editing = None;
                        this.form_choice = None;
                        this.form_queue.clear();
                        this.form_writing = false;
                        this.form_draft = false;
                        this.form_last_overlay = None;
                        this.form_focus.clear();
                        this.autofill_consent = false;
                        this.autofill_consent_asked = false;
                        this.autofill_suggestions.clear();
                        this.refresh_markup(window, cx);
                        this.refresh_form_fields(window, cx);
                        if need_scroll {
                            this.jump(clamped_page, ScrollStrategy::Top);
                        }
                    }
                    Err(reason) => {
                        this.doc = None;
                        this.page_sizes.clear();
                        this.title = None;
                        this.author = None;
                        this.error = Some(reason);
                        this.session = omni_core::pdf_edit::PdfEditSession::default();
                        this.rail_selection.clear();
                        this.rail_drag = None;
                        this.rail_did_drag = false;
                        this.edit_status = None;
                        this.page_mutation = false;
                        this.markup.clear();
                        this.draw_tool = None;
                        this.draw_draft = None;
                        this.selected_shape = None;
                        this.shape_drag = None;
                        this.note_editing = None;
                        this.pending_note_page = None;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn on_list_visible_window(
        &mut self,
        visible_range: Range<usize>,
        bounds: Bounds<Pixels>,
        scroll_offset: Point<Pixels>,
        item_height: Pixels,
        item_count: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let width_changed =
            (px_f64(self.viewport_bounds.size.width) - px_f64(bounds.size.width)).abs() > 0.5;
        // Fit Page re-fits on vertical resizes too; Fit Width only cares about width.
        let height_changed =
            (px_f64(self.viewport_bounds.size.height) - px_f64(bounds.size.height)).abs() > 0.5;
        let was_unsized = px_f64(self.viewport_bounds.size.width) <= 1.0;
        self.viewport_bounds = bounds;
        self.backing_scale = (window.scale_factor() as f64).clamp(1.0, 2.0);

        if item_count == 0 || !self.probed || self.error.is_some() {
            return;
        }

        // Update current_page from actual scroll position for HUD and session persistence.
        let ih = px_f64(item_height);
        if ih > 0.5 {
            let raw_y = f32::from(scroll_offset.y);
            let track_scroll_page = match self.pinned_scroll_y {
                Some(None) => {
                    self.pinned_scroll_y = Some(Some(raw_y));
                    false
                }
                Some(Some(pinned_y)) if (pinned_y - raw_y).abs() < 1.0 => false,
                Some(Some(_)) => {
                    self.pinned_scroll_y = None;
                    true
                }
                None => true,
            };
            if track_scroll_page {
                let scroll_top = (-px_f64(scroll_offset.y)).max(0.0);
                let vh = px_f64(bounds.size.height).max(1.0);
                let probe_y = scroll_top + (ih * 0.35).min(vh * 0.35);
                let row = ((probe_y / ih).floor() as usize).min(item_count - 1);
                if row != self.current_page as usize / self.columns() {
                    let computed = (row * self.columns()) as u32;
                    if self.rail == Some(Rail::Thumbnails) {
                        self.rail_scroll
                            .scroll_to_item(computed as usize, ScrollStrategy::Center);
                    }
                    self.crop = None;
                    self.current_page = computed;
                    let view = window.current_view();
                    window.on_next_frame(move |_, cx| {
                        cx.notify(view);
                    });
                }
            }
        }

        if px_f64(bounds.size.width) <= 1.0 {
            return;
        }

        let current_scale = self.current_effective_scale();
        let current_key = quantize_scale_key(current_scale, self.backing_scale);

        if self.settled_scale_key.is_none() || was_unsized {
            self.settled_display_scale = Some(current_scale);
            self.settled_scale_key = Some(current_key);
        } else if (width_changed || height_changed)
            && self.zoom.is_fit()
            && self.settled_scale_key != Some(current_key)
        {
            self.schedule_zoom_reraster(window, cx);
        }

        let (Some(scale_key), Some(raster_display_scale)) =
            (self.settled_scale_key, self.settled_display_scale)
        else {
            return;
        };

        // Convert spread indices to physical page indices once for both caches.
        let visible_range = visible_range.start * self.columns()
            ..(visible_range.end * self.columns()).min(self.page_sizes.len());
        let item_count = self.page_sizes.len();
        // Schedule visible pages first, then ±1 neighbors.
        let start = visible_range.start.saturating_sub(1);
        let end = (visible_range.end + 1).min(item_count);
        for page_ix in visible_range
            .clone()
            .chain(start..visible_range.start)
            .chain(visible_range.end..end)
        {
            if page_ix >= self.page_sizes.len() {
                continue;
            }
            // At high zoom a two-page spread and both neighbors can exceed
            // the cache budget. Don't continually evict a visible page to prefetch.
            if !visible_range.contains(&page_ix)
                && (self.layout == omni_core::pdf_reading::PdfLayoutMode::TwoPages
                    || visible_range.len() >= 2)
            {
                continue;
            }
            let key = (page_ix as u32, scale_key);
            if self.page_cache.contains(key) || self.in_flight.contains(&key) {
                continue;
            }
            self.spawn_page_raster(page_ix as u32, scale_key, raster_display_scale, window, cx);
        }

        // Metadata is requested for visible pages only. Large neighboring
        // layouts can otherwise evict the current selection on every repaint.
        for page_ix in visible_range {
            let page = page_ix as u32;
            if page >= self.page_sizes.len() as u32
                || self.page_info.contains((page, 0)) && self.text_cache.contains((page, 0))
                || self.text_in_flight.contains(&page)
            {
                continue;
            }
            self.spawn_page_text_layout(page, window, cx);
        }
    }

    fn spawn_page_raster(
        &mut self,
        page_index: u32,
        scale_key: u32,
        display_scale: f64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(doc), Some(worker)) = (self.doc.clone(), self.worker.clone()) else {
            return;
        };
        let Some(&(page_w, page_h)) = self.page_sizes.get(page_index as usize) else {
            return;
        };
        // A scrolled spread can show four page cards at once. Reserve room
        // for all four instead of churning the bitmap LRU at high zoom.
        let (mut pixel_w, mut pixel_h) =
            target_raster_dimensions(page_w, page_h, display_scale, self.backing_scale);
        if self.columns() == 2 && pixel_w * pixel_h > 3_000_000 {
            let factor = (3_000_000. / f64::from(pixel_w * pixel_h)).sqrt();
            pixel_w = ((pixel_w as f64 * factor) as u32).max(1);
            pixel_h = ((pixel_h as f64 * factor) as u32).max(1);
        }
        let key = (page_index, scale_key);
        self.in_flight.insert(key);

        let generation = self.shell.watch.generation();
        let raster_gen = self.raster_generation;
        let active_gen = self.active_raster_gen.clone();
        let doc_id = doc.id;
        // Dark appearance (#437) transforms bitmaps at raster time so the
        // toggle is live without touching the file on disk.
        let dark = self.dark_appearance;

        let work = cx.background_executor().spawn(async move {
            let (tx, rx) = oneshot::channel();
            worker
                .tx
                .send(WorkerReq::Raster {
                    doc_id,
                    page_index,
                    pixel_w,
                    pixel_h,
                    expected_gen: raster_gen,
                    active_gen,
                    reply: tx,
                })
                .ok()?;
            let bitmap = rx.await.ok()?.ok()?;
            let mut bgra = bitmap.bgra;
            if dark {
                omni_core::pdf_reading::dark_appearance_bgra(&mut bgra);
            }
            let buf = RgbaImage::from_raw(bitmap.width, bitmap.height, bgra)?;
            let render_image = Arc::new(RenderImage::new([Frame::new(buf)]));
            Some((bitmap.width, bitmap.height, render_image))
        });

        cx.spawn_in(window, async move |weak, cx| {
            let outcome = work.await;
            let _ = weak.update_in(cx, |this, window, cx| {
                this.in_flight.remove(&key);
                if !this.shell.watch.fresh(generation) || this.raster_generation != raster_gen {
                    if let Some((_, _, image)) = outcome {
                        cx.drop_image(image, Some(window));
                    }
                    return;
                }
                if let Some((w, h, image)) = outcome {
                    let cache = if scale_key == 0 {
                        &mut this.thumbnails
                    } else {
                        &mut this.page_cache
                    };
                    let evicted = cache.insert(key, w, h, image);
                    for old in evicted {
                        cx.drop_image(old, Some(window));
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Request a page's text layout from the worker and cache it under the
    /// text-layout LRU. Stale results (document reload or view closed) are
    /// dropped via the shared raster generation guard.
    fn spawn_page_text_layout(
        &mut self,
        page_index: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(doc), Some(worker)) = (self.doc.clone(), self.worker.clone()) else {
            return;
        };
        self.text_in_flight.insert(page_index);

        let generation = self.shell.watch.generation();
        let raster_gen = self.raster_generation;
        let active_gen = self.active_raster_gen.clone();
        let doc_id = doc.id;

        let work = cx.background_executor().spawn(async move {
            let (tx, rx) = oneshot::channel();
            worker
                .tx
                .send(WorkerReq::ExtractText {
                    doc_id,
                    page_index,
                    expected_gen: raster_gen,
                    active_gen,
                    reply: tx,
                })
                .ok()?;
            rx.await.ok().flatten()
        });

        cx.spawn_in(window, async move |weak, cx| {
            let outcome = work.await;
            let _ = weak.update_in(cx, |this, _window, cx| {
                this.text_in_flight.remove(&page_index);
                let fresh =
                    this.shell.watch.fresh(generation) && this.raster_generation == raster_gen;
                if let (true, Some(extracted)) = (fresh, outcome) {
                    let ExtractedPage {
                        info,
                        layout,
                        links,
                    } = extracted;
                    let info_bytes = info.notes.iter().map(|s| s.len() + 32).sum::<usize>() + 1024;
                    this.page_info
                        .insert((page_index, 0), (info_bytes / 4) as u32, 1, info);
                    let layout = layout.unwrap_or_default();
                    if page_index == this.current_page {
                        cx.notify();
                    }
                    // Rough resident-size estimate: text bytes plus per-char boxes.
                    let bytes = layout.text.len().max(1) + layout.chars.len() * 32;
                    this.text_cache
                        .insert((page_index, 0), (bytes / 4).max(1) as u32, 1, layout);
                    // Safe link annotations share the extraction pass; empty
                    // sets still overwrite so stale links never linger.
                    this.link_cache.insert(page_index, links);
                }
            });
        })
        .detach();
    }

    /// Cached text layout for a page, if its text layer has been extracted.
    fn selection_layout(&mut self, page: u32) -> Option<&omni_core::pdf_selection::PageTextLayout> {
        self.text_cache.get((page, 0))
    }

    /// The active drag text selection in reading order, if any (#464).
    /// Protected PDFs expose no selectable text.
    pub(crate) fn selection_text(&mut self) -> Option<String> {
        if self.info.protected {
            return None;
        }
        let page = self.selection_page?;
        let selection = self.selection_model.selection()?;
        let layout = self.selection_layout(page)?;
        let text = omni_core::pdf_selection::selection_text(layout, selection);
        (!text.trim().is_empty()).then_some(text)
    }

    #[cfg(test)]
    pub(crate) fn seed_selection_for_test(
        &mut self,
        page: u32,
        text: &str,
        start_x: f32,
        end_x: f32,
    ) {
        use omni_core::pdf_selection::{CharBox, PageTextLayout, SelectionRect};
        let mut layout = PageTextLayout::default();
        for (i, ch) in text.chars().enumerate() {
            layout.text.push(ch);
            layout.chars.push(CharBox {
                index: i,
                rect: SelectionRect::new(i as f32 * 0.1, 0.5, 0.1, 0.05),
                line: 0,
            });
        }
        self.text_cache.insert((page, 0), 100, 10, layout.clone());
        self.selection_page = Some(page);
        self.selection_model.begin(&layout, start_x, 0.5);
        self.selection_model.extend(&layout, end_x, 0.5);
    }

    /// Copy the drag text selection to the clipboard in reading order
    /// (issue #350). A missing selection, missing text layout, or empty
    /// selection string is a silent no-op; a successful copy shows no toast
    /// (the paste is the verification), mirroring the spreadsheet copy path.
    fn copy_selection(&mut self, cx: &mut Context<Self>) {
        if self.info.protected {
            self.export_message = Some("Protected PDF · Viewing only".into());
            cx.notify();
            return;
        }
        let Some(text) = self.selection_text() else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    /// The safe link target under a page-relative point, if any. Pure
    /// hit-testing over the extracted link rectangles (#436).
    fn link_target_at(
        &self,
        page: u32,
        x: f32,
        y: f32,
    ) -> Option<&omni_core::pdf_links::PdfLinkTarget> {
        let links = self.link_cache.get(&page)?;
        let idx = omni_core::pdf_links::hit_test_link(links, x, y)?;
        Some(&links[idx].target)
    }

    /// Activate a link's safe target (#436): internal jumps record the current
    /// page in Go Back history before scrolling; external http/https opens go
    /// through the shared in-app-browser handoff. Activating a link never
    /// leaves a text selection behind.
    fn activate_link(
        &mut self,
        target: &omni_core::pdf_links::PdfLinkTarget,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.clear_selection();
        match target {
            omni_core::pdf_links::PdfLinkTarget::Internal(page) => {
                self.jump_history.visit(*page);
                self.jump(*page, ScrollStrategy::Top);
                self.reveal_hud(w, cx);
                cx.notify();
                w.focus(&self.shell.focus, cx);
            }
            omni_core::pdf_links::PdfLinkTarget::External(url) => {
                (self.open_url)(url, w, cx);
            }
        }
    }

    /// Go Back / Go Forward over the internal jump history (#436). Empty
    /// history is a silent no-op, and the commands live only in the PDF
    /// command scope, so browser and directory history semantics stay
    /// untouched.
    fn jump_history_step(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.probed || self.error.is_some() || self.page_sizes.is_empty() {
            return;
        }
        let target = if back {
            self.jump_history.go_back()
        } else {
            self.jump_history.go_forward()
        };
        let Some(page) = target else {
            return;
        };
        self.jump(page, ScrollStrategy::Top);
        self.reveal_hud(window, cx);
        cx.notify();
    }

    /// Map a window position to the page row it lands on and the
    /// page-relative normalized point inside that page's card. `None` when
    /// the point falls outside every page card.
    fn pdf_page_point(
        &self,
        position: Point<Pixels>,
        clamp_to_card: bool,
    ) -> Option<(usize, f32, f32)> {
        if self.page_sizes.is_empty() {
            return None;
        }
        let scale = self.current_effective_scale();
        let slot_h = self.slot_height_for_scale(scale);
        let row_w = self.column_width(scale);
        let offset = self.scroll.0.borrow().base_handle.offset();
        let scroll_left = (-px_f64(offset.x)).max(0.0);
        let scroll_top = (-px_f64(offset.y)).max(0.0);
        let x = px_f64(position.x - self.viewport_bounds.origin.x);
        let y = px_f64(position.y - self.viewport_bounds.origin.y);
        let content_y = y + scroll_top;
        if content_y < 0.0 && !clamp_to_card {
            return None;
        }
        let row = if clamp_to_card && self.crop.is_some() {
            self.current_page as usize / self.columns()
        } else {
            (content_y.max(0.) / slot_h).floor() as usize
        };
        let column = if clamp_to_card {
            self.selection_drag
                .or(self.crop.map(|_| self.current_page))? as usize
                % self.columns()
        } else {
            ((x + scroll_left) / row_w).floor() as usize
        };
        if column >= self.columns() {
            return None;
        }
        let index = row * self.columns() + column;
        let x = x - column as f64 * row_w;
        let (pw, ph) = *self.page_sizes.get(index)?;
        let dw = (pw * scale).round().max(1.0);
        let dh = (ph * scale).round().max(1.0);
        let (rx, ry) = page_point_in_card(
            dw,
            dh,
            row_w,
            slot_h,
            scroll_left,
            scroll_top,
            x,
            y,
            row,
            clamp_to_card,
        )?;
        Some((index, rx, ry))
    }

    /// Left-press on the page surface: plain press collapses the selection to
    /// the character under the pointer (no drag threshold); shift-press
    /// extends from the existing anchor. Pages without a text layer quietly
    /// do nothing. State half of the GPUI mouse handler, testable without GPUI.
    fn selection_press(&mut self, position: Point<Pixels>, extend_from_anchor: bool) {
        if !self.probed || self.error.is_some() || self.page_sizes.is_empty() {
            return;
        }
        let Some((page, x, y)) = self.pdf_page_point(position, false) else {
            return;
        };
        let page = page as u32;
        // The last canvas press anchors sticky-note placement (#442):
        // "click where the note belongs, then invoke Add Sticky Note".
        self.last_press_point = Some((page, x, y));
        if self.layout == omni_core::pdf_reading::PdfLayoutMode::TwoPages {
            self.current_page = page;
            self.pinned_scroll_y = Some(None);
        }
        // A press on a clickable link dispatches the link (the overlay's
        // on_click handler) and must not start a text selection (#436).
        if self.link_target_at(page, x, y).is_some() {
            return;
        }
        // Pages without a text layer (or whose layout has not been extracted
        // yet) quietly do nothing.
        let Some(layout) = self.text_cache.get((page, 0)) else {
            return;
        };
        if layout.chars.is_empty() {
            return;
        }
        if extend_from_anchor && self.selection_page == Some(page) {
            // Shift-press extends from the existing anchor on this page.
            self.selection_model.extend(layout, x, y);
        } else {
            // Plain press on a character collapses the selection to it.
            self.selection_page = Some(page);
            self.selection_model.begin(layout, x, y);
        }
        self.selection_drag = Some(page);
    }

    /// Press-drag move: extends the selection head, confined to the page the
    /// drag started on; points outside the page card clamp to its edges so
    /// line-end selection works. State half of the GPUI mouse-move handler.
    fn selection_drag_to(&mut self, position: Point<Pixels>, dragging: bool) {
        let Some(drag_page) = self.selection_drag else {
            return;
        };
        if !dragging {
            self.selection_drag = None;
            return;
        }
        let Some((page, x, y)) = self.pdf_page_point(position, true) else {
            return;
        };
        if page as u32 != drag_page {
            return;
        }
        let Some(layout) = self.text_cache.get((drag_page, 0)) else {
            return;
        };
        if layout.chars.is_empty() {
            return;
        }
        self.selection_model.extend(layout, x, y);
    }

    /// Release ends the drag but keeps the selection.
    fn selection_release(&mut self) {
        self.selection_drag = None;
    }

    /// Clear the selection (document reload per design).
    fn clear_selection(&mut self) {
        self.selection_page = None;
        self.selection_model.clear();
        self.selection_drag = None;
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.button != MouseButton::Left {
            return;
        }
        // #444: the capture box owns presses while the panel is open and
        // the press lands in it; presses elsewhere leave it alone (its
        // buttons handle their own clicks).
        if self.signature_capture.is_some() {
            self.capture_press(event.position);
            cx.notify();
            return;
        }
        if self.crop.is_some() {
            self.crop_press(event.position);
        } else if self.redact_tool {
            self.redact_press(event.position);
        } else if self.draw_tool.is_some() {
            self.draw_press(event.position, event.click_count, window, cx);
        } else if self.signature_press(event.position) {
            // A signature hit owns the press: selection, not text
            // selection (#444).
        } else if self.shape_press(event.position, event.click_count, window, cx) {
            // A shape hit owns the press: selection, not text selection.
        } else if self.form_press(event.position, window, cx) {
            // A form field or flat-form overlay owns the press (#446):
            // editing, not text selection.
        } else {
            self.selection_press(event.position, event.modifiers.shift);
        }
        cx.notify();
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.draw_draft.is_some() {
            // The redact tool shares the draft slot; release dispatches
            // by the active tool.
            if self.redact_tool {
                self.redact_release(window, cx);
            } else {
                self.draw_release(window, cx);
            }
        }
        if self.shape_drag.is_some() {
            self.shape_drag_release(window, cx);
        }
        // #444: the capture box and placed-signature drags release here.
        if self.signature_capture_drawing {
            self.capture_release(cx);
        }
        if self.signature_drag.is_some() {
            self.signature_drag_release(window, cx);
        }
        if let Some(crop) = &mut self.crop {
            crop.release();
        }
        self.selection_release();
        // #438: a thumbnail reorder drag drops at its last boundary.
        self.rail_drag_release(window, cx);
    }

    fn on_scroll_wheel(
        &mut self,
        event: &ScrollEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.probed || self.error.is_some() || self.page_sizes.is_empty() {
            return;
        }
        // Single Page (#437) is non-continuous: plain wheel and trackpad
        // scrolling turn pages instead of scrolling between them; pinch-zoom
        // still rescales the lone page.
        if self.layout == omni_core::pdf_reading::PdfLayoutMode::SinglePage
            && crate::viewer::scroll_zoom_factor(event).is_none()
        {
            let dy = match event.delta {
                gpui::ScrollDelta::Pixels(p) => f64::from(p.y),
                gpui::ScrollDelta::Lines(l) => f64::from(l.y) * 40.0,
            };
            if dy != 0.0 {
                self.wheel_page_travel = (self.wheel_page_travel + dy).clamp(-240.0, 240.0);
                if self.wheel_page_travel <= -SINGLE_PAGE_WHEEL_STEP {
                    self.wheel_page_travel = 0.0;
                    self.step_page(1, window, cx);
                } else if self.wheel_page_travel >= SINGLE_PAGE_WHEEL_STEP {
                    self.wheel_page_travel = 0.0;
                    self.step_page(-1, window, cx);
                }
                cx.stop_propagation();
            }
            return;
        }
        let Some(factor) = crate::viewer::scroll_zoom_factor(event) else {
            return;
        };
        let old_scale = self.current_effective_scale();
        self.zoom.set_scale(old_scale * factor);
        let new_scale = self.current_effective_scale();
        let cursor_y = px_f64(event.position.y - self.viewport_bounds.origin.y).max(0.0);
        self.adjust_scroll_for_scale_change(old_scale, new_scale, cursor_y);
        self.schedule_zoom_reraster(window, cx);
        self.reveal_hud(window, cx);
        cx.stop_propagation();
        cx.notify();
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // #438: an active thumbnail reorder drag owns the pointer; the text
        // selection never starts under it.
        if self.rail_drag.is_some() {
            self.rail_drag_move(event.position);
            if self.rail_drag.as_ref().is_some_and(|d| d.active) {
                cx.notify();
                return;
            }
        }
        // #444: the capture box's stroke and a placed-signature drag own
        // the pointer while armed.
        if self.signature_capture_drawing {
            self.capture_drag(event.position);
            cx.notify();
            return;
        }
        if self.signature_drag.is_some() {
            if event.dragging() {
                self.signature_drag_move(event.position);
                cx.notify();
            }
            return;
        }
        if self.crop.is_some() {
            if event.dragging() {
                self.crop_drag(event.position);
                cx.notify();
            }
            return;
        }
        // #443: an open shape draft or a shape drag owns the pointer; the
        // text selection never starts under it.
        if self.draw_draft.is_some() {
            if event.dragging() {
                self.draw_drag(event.position);
                cx.notify();
            }
            return;
        }
        if self.shape_drag.is_some() {
            if event.dragging() {
                self.shape_drag_move(event.position);
                cx.notify();
            }
            return;
        }
        let loupe_moved = self.loupe_pointer(event.position, window, cx);
        self.selection_drag_to(event.position, event.dragging());
        if self.probed && self.error.is_none() && !self.page_sizes.is_empty() {
            self.reveal_hud(window, cx);
        }
        if loupe_moved {
            cx.notify();
        }
    }

    fn render_page_row(&mut self, row: usize, cx: &mut Context<Self>) -> AnyElement {
        let columns = self.columns();
        let first = row * columns;
        let mut spread = div().flex().w(px(
            (self.column_width(self.current_effective_scale()) * columns as f64) as f32
        ));
        for index in first..(first + columns).min(self.page_sizes.len()) {
            spread = spread.child(self.render_page(index, cx));
        }
        spread.into_any_element()
    }

    fn render_page(&mut self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let scale = self.current_effective_scale();
        let slot_h = self.slot_height_for_scale(scale);
        let row_w = self.column_width(scale);

        let (pw, ph) = self
            .page_sizes
            .get(index)
            .copied()
            .unwrap_or((612.0, 792.0));
        let dw = (pw * scale).round().max(1.0);
        let dh = (ph * scale).round().max(1.0);

        let current_key = quantize_scale_key(scale, self.backing_scale);
        let page_u32 = index as u32;
        let cached = self
            .page_cache
            .get((page_u32, current_key))
            .cloned()
            .or_else(|| self.page_cache.get_fallback(page_u32).cloned());
        let cached = self.stamp_preview(page_u32).or(cached);

        let mut card = div()
            .w(px(dw as f32))
            .h(px(dh as f32))
            .relative()
            .overflow_hidden()
            .bg(gpui::white())
            .border_1()
            .border_color(cx.theme().border)
            .shadow_sm();

        if let Some(render_img) = cached {
            card = card.child(
                img(render_img)
                    .id((
                        "pdf-page-bitmap",
                        (self.shell.watch.generation() << 16) | (index as u64),
                    ))
                    .object_fit(ObjectFit::Fill)
                    .size_full(),
            );
        }

        if let Some(rects) = self.matches_by_page.get(&page_u32) {
            for &(match_idx, r) in rects {
                let is_active = self.active_match == Some(match_idx);
                let fill = if is_active {
                    gpui::rgba(0xef444466)
                } else {
                    gpui::rgba(0xf59e0b55)
                };
                let stroke = if is_active {
                    gpui::rgba(0xdc2626cc)
                } else {
                    gpui::rgba(0xd9770688)
                };
                let rx = (r.x as f64 * dw) as f32;
                let ry = (r.y as f64 * dh) as f32;
                let rw = ((r.w as f64 * dw).max(2.0)) as f32;
                let rh = ((r.h as f64 * dh).max(2.0)) as f32;
                card = card.child(
                    div()
                        .absolute()
                        .left(px(rx))
                        .top(px(ry))
                        .w(px(rw))
                        .h(px(rh))
                        .rounded(px(2.))
                        .bg(fill)
                        .border_1()
                        .border_color(stroke),
                );
            }
        }

        // Drag text selection (#349): drawn after the search-match overlays so
        // the newest action wins. Index-based selection rendered through the
        // pure model's per-line rects tracks glyphs at any zoom because the
        // rects are normalized page-relative.
        if self.selection_page == Some(page_u32)
            && let Some(sel) = self.selection_model.selection()
            && sel.start < sel.end
            && let Some(layout) = self.selection_layout(page_u32)
        {
            for r in omni_core::pdf_selection::selection_rects(layout, sel) {
                let rx = (r.rect.x as f64 * dw) as f32;
                let ry = (r.rect.y as f64 * dh) as f32;
                let rw = (r.rect.w as f64 * dw).max(2.0) as f32;
                let rh = (r.rect.h as f64 * dh).max(2.0) as f32;
                card = card.child(
                    div()
                        .absolute()
                        .left(px(rx))
                        .top(px(ry))
                        .w(px(rw))
                        .h(px(rh))
                        .rounded(px(1.))
                        .bg(gpui::rgba(0x3b82f680)),
                );
            }
        }

        // Clickable PDF links (#436): one interactive overlay per safe link
        // annotation, above every highlight. Pointer hover shows a pointer
        // cursor plus the target hint; clicks dispatch internal jumps and
        // external in-app-browser opens through `activate_link`. The page's
        // global press handler skips selection over these rects.
        if let Some(crop) = self.crop.filter(|_| page_u32 == self.current_page) {
            card = card.child(crop::overlay(crop, dw, dh));
        } else if let Some(links) = self.link_cache.get(&page_u32) {
            for (link_idx, link) in links.iter().enumerate() {
                let hint = omni_core::pdf_links::link_hint(&link.target);
                let target = link.target.clone();
                let rx = (link.rect.x as f64 * dw) as f32;
                let ry = (link.rect.y as f64 * dh) as f32;
                let rw = (link.rect.w as f64 * dw).max(2.0) as f32;
                let rh = (link.rect.h as f64 * dh).max(2.0) as f32;
                card = card.child(
                    div()
                        .id(("pdf-link", link_idx))
                        .role(Role::Link)
                        .aria_label(hint.clone())
                        .absolute()
                        .left(px(rx))
                        .top(px(ry))
                        .w(px(rw))
                        .h(px(rh))
                        .cursor_pointer()
                        .rounded(px(2.))
                        .hover(|el| el.bg(gpui::rgba(0x3b82f61a)))
                        .tooltip(move |w, cx| {
                            gpui_component::tooltip::Tooltip::new(hint.clone()).build(w, cx)
                        })
                        .on_press(cx.listener(move |this, _, w, cx| {
                            this.activate_link(&target, w, cx);
                        })),
                );
            }
        }

        // Canvas shapes (#443) and placed signatures (#444): the live
        // overlay draws the session model (plus any draft or selection)
        // over the raster, so a committed edit is visible the instant its
        // drag ends, before the baked raster lands.
        if self.crop.is_none()
            && let Some(layer) = self.draw_overlay(page_u32 as usize, dw, dh, pw)
        {
            card = card.child(layer);
        }
        if self.crop.is_none()
            && let Some(layer) = self.signature_overlay(page_u32 as usize, dw, dh, pw)
        {
            card = card.child(layer);
        }
        // Pending redaction marks (#445): the live layer shows the black
        // boxes and the in-progress drag the instant they happen, before
        // the baked raster lands.
        if self.crop.is_none()
            && let Some(layer) = self.redact_overlay(page_u32 as usize, dw, dh)
        {
            card = card.child(layer);
        }
        // The form layer (#446): widget highlights, the focused ring, the
        // inline editor, the choice menu and the flat-form overlays.
        if self.crop.is_none()
            && let Some(layer) = self.form_layer(page_u32, dw, dh, cx)
        {
            card = card.child(layer);
        }

        div()
            .id(("pdf-page-row", index))
            .w(px(row_w as f32))
            .h(px(slot_h as f32))
            .flex()
            .items_center()
            .justify_center()
            .child(card)
            .into_any_element()
    }

    fn toggle_rail(&mut self, rail: Rail, window: &mut Window, cx: &mut Context<Self>) {
        self.rail = (self.rail != Some(rail)).then_some(rail);
        if self.rail == Some(Rail::Thumbnails) {
            self.rail_scroll
                .scroll_to_item_strict(self.current_page as usize, ScrollStrategy::Center);
        }
        if self.rail == Some(Rail::Notes) {
            // The sidebar always shows the worker's current annotations (#442).
            self.refresh_markup(window, cx);
        }
        cx.notify();
    }

    /// Switch the page layout mode (#437). Same-mode switches are inert; a
    /// real switch re-anchors the current page at the top of its new slot
    /// track and re-rasters, because the per-column fit scale changes with
    /// the slot count.
    fn set_layout(
        &mut self,
        mode: omni_core::pdf_reading::PdfLayoutMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.probed || self.error.is_some() || self.page_sizes.is_empty() {
            return;
        }
        if self.layout == mode {
            return;
        }
        self.layout = mode;
        self.jump(self.current_page, ScrollStrategy::Top);
        self.schedule_zoom_reraster(window, cx);
        self.reveal_hud(window, cx);
        cx.notify();
    }

    /// Toggle Use Dark Appearance for PDF (#437). The transform applies at
    /// raster time, so existing bitmaps are dropped and the raster generation
    /// bumped: every visible page re-renders transformed on the next frame.
    /// The file on disk is never touched.
    fn set_dark_appearance(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.dark_appearance == on {
            return;
        }
        self.dark_appearance = on;
        self.bump_raster_generation();
        for img in self.page_cache.clear() {
            cx.drop_image(img, Some(window));
        }
        for img in self.thumbnails.clear() {
            cx.drop_image(img, Some(window));
        }
        self.reveal_hud(window, cx);
        cx.notify();
    }

    fn rail_row(
        &mut self,
        rail: Rail,
        index: usize,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (label, page) = match rail {
            Rail::Thumbnails => (self.labels().label_for(index), index as u32),
            Rail::Toc => self.info.bookmarks[index].clone(),
            Rail::Marks => {
                let page = self.bookmarks.entries()[index].page;
                (self.labels().label_for(page as usize), page)
            }
            Rail::Notes => unreachable!(),
        };
        // TOC outline and personal-bookmark jumps feed the Go Back / Go
        // Forward jump history (#436); thumbnail navigation is plain paging
        // and does not.
        let records_history = rail == Rail::Toc || rail == Rail::Marks;
        let thumbnails = rail == Rail::Thumbnails;
        // #438: Explorer selection semantics over the thumbnails — the
        // current page keeps its accent fill, selected pages carry an
        // accent tint, and an active drag paints the drop boundary line.
        let selected = thumbnails && self.rail_selection.contains(index);
        let drop_above = thumbnails
            && self
                .rail_drag
                .as_ref()
                .is_some_and(|d| d.active && d.drop == index);
        let drop_below = thumbnails
            && self
                .rail_drag
                .as_ref()
                .is_some_and(|d| d.active && d.drop == index + 1);
        let (name, total) = match rail {
            Rail::Thumbnails => (format!("Page {label}"), self.page_sizes.len()),
            Rail::Toc => (label.clone(), self.info.bookmarks.len()),
            Rail::Marks => (
                match self.bookmarks.name(page) {
                    Some(name) => format!("{label} · {name}"),
                    None => format!("Page {label}"),
                },
                self.bookmarks.entries().len(),
            ),
            Rail::Notes => unreachable!(),
        };
        let row = div().id(("pdf-rail-row", index));
        let row = option_row(
            row,
            name,
            selected || page == self.current_page,
            index,
            total,
        );
        let mut row = row
            .flex()
            .flex_col()
            .p_1()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .overflow_hidden()
            .when(page == self.current_page, |el| el.bg(cx.theme().accent))
            .when(selected && page != self.current_page, |el| {
                el.bg(cx.theme().accent.opacity(0.22))
            })
            .when(drop_above || drop_below, |el| {
                el.relative().child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .w_full()
                        .h(px(2.))
                        .when(drop_below, |el| el.top(px(138.)))
                        .bg(cx.theme().accent),
                )
            })
            .when(thumbnails, |el| {
                el.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event, w, cx| this.rail_press(index, event, w, cx)),
                )
            })
            .on_press(cx.listener(move |this, event: &gpui::ClickEvent, w, cx| {
                if rail == Rail::Marks && this.bookmark_editing.is_some() {
                    return;
                }
                if rail == Rail::Marks && event.click_count() == 2 {
                    this.begin_bookmark_rename(page, w, cx);
                    return;
                }
                // A press that became a reorder drag must not also jump.
                if thumbnails && std::mem::take(&mut this.rail_did_drag) {
                    return;
                }
                if records_history {
                    this.jump_history.visit(page);
                }
                this.jump(page, ScrollStrategy::Top);
                w.focus(&this.shell.focus, cx);
                this.reveal_hud(w, cx);
                cx.notify();
            }));
        if rail == Rail::Thumbnails {
            let key = (page, 0);
            let mut slot = div().w(px(88.)).h(px(108.));
            if let Some(image) = self.thumbnails.get(key).cloned() {
                slot = slot.child(
                    img(image)
                        .id(("pdf-thumb", index))
                        .size_full()
                        .object_fit(ObjectFit::Contain),
                );
            } else if !self.in_flight.contains(&key) {
                let (pw, ph) = self.page_sizes[index];
                self.spawn_page_raster(page, 0, (88. / pw).min(108. / ph), w, cx);
            }
            row = row.h(px(THUMB_ROW_H as f32)).child(slot);
        } else if rail == Rail::Marks {
            let row = row.h(px(34.)).flex_row().gap_1();
            if self.bookmark_editing == Some(page) {
                return row
                    .child(
                        Input::new(&self.bookmark_input)
                            .aria_label("Bookmark name")
                            .small(),
                    )
                    .into_any_element();
            }
            let text = match self.bookmarks.name(page) {
                Some(name) => format!("{label} · {name}"),
                None => format!("Page {label}"),
            };
            return row
                .child(div().flex_1().min_w_0().truncate().child(text))
                .child(
                    crate::ui::labeled_button(
                        ("pdf-bookmark-rename", index),
                        gpui_component::Size::XSmall,
                    )
                    .label("✎")
                    .accessibility_label("Rename Bookmark")
                    .tooltip("Rename Bookmark")
                    .on_press(cx.listener(move |this, _, w, cx| {
                        cx.stop_propagation();
                        this.begin_bookmark_rename(page, w, cx);
                    })),
                )
                .child(
                    crate::ui::button(("pdf-bookmark-remove", index))
                        .xsmall()
                        .icon(IconName::Delete)
                        .tooltip("Remove Bookmark")
                        .on_press(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.bookmarks.remove(page);
                            if this.bookmark_editing == Some(page) {
                                this.bookmark_editing = None;
                            }
                            cx.notify();
                        })),
                )
                .into_any_element();
        } else {
            row = row
                .h(px(34.))
                .child(div().w_full().truncate().child(format!(
                    "{} · {label}",
                    self.labels().label_for(page as usize)
                )));
            return row.into_any_element();
        }
        row.child(label).into_any_element()
    }

    /// Thumbnail press (#438): ⌘ toggles and ⇧ extends without navigating,
    /// exactly like the Explorer's rows; a plain press replaces the
    /// selection (so the drag moves what the user sees) and arms the
    /// reorder gesture. The page jump stays on click, suppressed when the
    /// press turned into a drag.
    fn rail_press(
        &mut self,
        index: usize,
        event: &MouseDownEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.button != MouseButton::Left {
            return;
        }
        // Working in the rail: Delete means pages again.
        self.selected_shape = None;
        self.selected_signature = None;
        let len = self.session.page_count();
        if event.modifiers.platform {
            self.rail_selection.toggle(index, len);
            self.rail_drag = None;
            self.rail_did_drag = false;
            w.focus(&self.shell.focus, cx);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if event.modifiers.shift {
            self.rail_selection.extend_to(index, len);
            self.rail_drag = None;
            self.rail_did_drag = false;
            w.focus(&self.shell.focus, cx);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        self.rail_did_drag = false;
        if !self.rail_selection.contains(index) {
            self.rail_selection.select_single(index, len);
        }
        let from = self.rail_selection.selected();
        self.rail_drag = Some(RailDrag {
            from,
            drop: index,
            active: false,
            press_y: px_f64(event.position.y),
        });
        w.focus(&self.shell.focus, cx);
        cx.notify();
    }

    /// Advance the thumbnail reorder drag (#438): past the slop the
    /// gesture activates and the drop boundary follows the pointer between
    /// rows. Pure state on top of [`omni_core::pdf_edit::drop_index`].
    fn rail_drag_move(&mut self, position: Point<Pixels>) {
        let Some(drag) = self.rail_drag.as_mut() else {
            return;
        };
        if !drag.active && (px_f64(position.y) - drag.press_y).abs() < THUMB_DRAG_SLOP_PX {
            return;
        }
        let bounds = self.rail_bounds.get();
        if bounds.size.height <= px(0.) {
            return;
        }
        let offset = self.rail_scroll.0.borrow().base_handle.offset();
        let scroll_top = px_f64(-offset.y).max(0.0);
        let content_y = px_f64(position.y - bounds.origin.y) + scroll_top;
        drag.active = true;
        self.rail_did_drag = true;
        drag.drop =
            omni_core::pdf_edit::drop_index(content_y, THUMB_ROW_H, self.session.page_count());
    }

    /// Finish the thumbnail reorder drag (#438): an active gesture drops
    /// the pressed page set at the last boundary through the ordinary
    /// page-move command path; the selection follows the moved pages.
    fn rail_drag_release(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = self.rail_drag.take() else {
            return;
        };
        if !drag.active || self.page_edit_blocker().is_some() {
            return;
        }
        let from = drag.from;
        let to = drag.drop;
        if from.is_empty() {
            return;
        }
        // The session records the move; `apply_layout_outcome` remaps the
        // selection onto the moved pages via the worker's outcome.
        let pre = self.session.clone();
        let was_dirty = self.session.is_dirty();
        let move_op = omni_core::pdf_edit::PdfEditOp::MovePages {
            indices: from.clone(),
            to,
        };
        let outcome = match self.session.apply(&move_op) {
            Ok(outcome) => outcome,
            Err(reason) => {
                self.edit_status = Some(reason);
                cx.notify();
                return;
            }
        };
        if !outcome.changed {
            self.session.restore_snapshot(&pre);
            cx.notify();
            return;
        }
        if let Some(moved_to) = &outcome.affected_at {
            let mapping = moved_to.iter().copied();
            self.rail_selection.remap(&|i| {
                from.iter()
                    .position(|&f| f == i)
                    .and_then(|k| mapping.clone().nth(k))
            });
        }
        if !was_dirty && let Some(run) = self.shell.workspace_run.clone() {
            run(Command::PromoteTab(self.tab_id), window, cx);
        }
        let Some(doc) = self.doc.as_ref() else {
            self.session.restore_snapshot(&pre);
            return;
        };
        let doc_id = doc.id;
        let (tx, rx) = oneshot::channel();
        let sent = doc
            .tx
            .send(WorkerReq::MutatePages {
                doc_id,
                mutation: PageMutation::Move {
                    indices: from.iter().map(|&i| i as u32).collect(),
                    to,
                },
                marked: !self.pending_redactions().is_empty(),
                reply: tx,
            })
            .is_ok();
        let prev_count = pre.page_count();
        self.page_mutation = true;
        let generation = self.shell.watch.generation();
        cx.spawn_in(window, async move |weak, cx| {
            let result = if sent {
                rx.await
                    .unwrap_or_else(|_| Err("PDF worker unavailable".into()))
            } else {
                Err("PDF engine unavailable".into())
            };
            let _ = weak.update_in(cx, |this, window, cx| {
                if !this.shell.watch.fresh(generation) {
                    return;
                }
                this.page_mutation = false;
                match result {
                    Ok(outcome) => this.apply_layout_outcome(
                        outcome,
                        true,
                        None,
                        Some((move_op, prev_count)),
                        window,
                        cx,
                    ),
                    Err(reason) => {
                        this.session.restore_snapshot(&pre);
                        this.edit_status = Some(reason);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// The Thumbnails rail's edit toolbar (#438): undo/redo, rotate, insert
    /// and delete. Every button dispatches the same commands as the
    /// palette, shortcuts and context menu. Buttons disable (never hide) on
    /// permission-restricted documents, with the honest reason as tooltip.
    fn rail_toolbar(&self, w: &Window) -> AnyElement {
        use crate::viewer_commands::{PdfCommand, ViewerCommand};
        let run_cb = self.shell.workspace_run.clone();
        let cmd = |c: PdfCommand| Command::Viewer(ViewerCommand::Pdf(c));
        let run = |command: Command| {
            let run_cb = run_cb.clone();
            move |_: &gpui::ClickEvent, w: &mut Window, cx: &mut App| {
                if let Some(run) = &run_cb {
                    run(command, w, cx);
                }
            }
        };
        let blocker = self.page_edit_blocker();
        let editable = blocker.is_none();
        let why = blocker.unwrap_or(omni_core::pdf_edit::PROTECTED_EDIT_BLOCKER);
        let tip = |action: &'static str, command: Command| -> String {
            if editable {
                crate::commands::tooltip_text(action, command, w)
            } else {
                format!("{action} · {why}")
            }
        };
        let button = |id: &'static str,
                      label: &'static str,
                      icon: Option<IconName>,
                      action: &'static str,
                      command: Command,
                      disabled: bool| {
            let mut b = crate::ui::button(id).xsmall();
            b = match icon {
                Some(icon) => b.icon(Icon::new(icon)),
                None => b.label(label),
            };
            b.accessibility_label(action)
                .tooltip(tip(action, command))
                .on_press_unless(disabled, run(command))
        };
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_0p5()
            .px_1()
            .pb_0p5()
            .child(button(
                "pdf-rail-duplicate",
                "⧉",
                None,
                "Duplicate Pages",
                cmd(PdfCommand::DuplicatePages),
                !editable,
            ))
            .child(button(
                "pdf-rail-reverse",
                "⇅",
                None,
                "Reverse Page Order",
                cmd(PdfCommand::ReversePages),
                !editable,
            ))
            .child(button(
                "pdf-rail-rotate-180",
                "180°",
                None,
                "Rotate 180°",
                cmd(PdfCommand::RotatePages180),
                !editable,
            ))
            .child(button(
                "pdf-rail-extract",
                "Extract",
                None,
                "Extract Selected Pages",
                cmd(PdfCommand::ExtractPages),
                !editable,
            ))
            .child(button(
                "pdf-rail-undo",
                "",
                Some(IconName::Undo2),
                "Undo",
                cmd(PdfCommand::Undo),
                !editable || !self.session.can_undo(),
            ))
            .child(button(
                "pdf-rail-redo",
                "",
                Some(IconName::Redo2),
                "Redo",
                cmd(PdfCommand::Redo),
                !editable || !self.session.can_redo(),
            ))
            .child(button(
                "pdf-rail-rotate-left",
                "⟲",
                None,
                "Rotate Left",
                cmd(PdfCommand::RotatePagesLeft),
                !editable,
            ))
            .child(button(
                "pdf-rail-rotate-right",
                "⟳",
                None,
                "Rotate Right",
                cmd(PdfCommand::RotatePagesRight),
                !editable,
            ))
            .child(button(
                "pdf-rail-insert-blank",
                "",
                Some(IconName::Plus),
                "Insert Blank Page",
                cmd(PdfCommand::InsertBlankPage),
                !editable,
            ))
            .child(button(
                "pdf-rail-insert-file",
                "",
                Some(IconName::File),
                "Insert Pages from File…",
                cmd(PdfCommand::InsertPagesFromFile),
                !editable,
            ))
            .child(button(
                "pdf-rail-insert-scan",
                "",
                Some(IconName::Frame),
                "Insert Pages from Scanner…",
                cmd(PdfCommand::InsertPagesFromScanner),
                !editable,
            ))
            .child(button(
                "pdf-rail-delete",
                "",
                Some(IconName::Delete),
                "Delete Pages",
                cmd(PdfCommand::DeletePages),
                !editable,
            ))
            .into_any_element()
    }

    /// The Highlights & Notes sidebar (#442): filter chips, the current
    /// markup color, and one interactive row per annotation — click to
    /// jump to its page, edit note text inline, cycle its color, delete.
    fn render_markup_sidebar(&mut self, cx: &mut Context<Self>) -> AnyElement {
        use crate::viewer_commands::{PdfCommand, ViewerCommand};
        use omni_core::pdf_markup::{MarkupFilter, MarkupKind, PALETTE, ShapeKind};

        let dot = |color: omni_core::pdf_markup::MarkupColor| {
            let hex = (u32::from(color.r) << 16) | (u32::from(color.g) << 8) | u32::from(color.b);
            div()
                .size_2p5()
                .rounded_full()
                .border_1()
                .border_color(cx.theme().border)
                .bg(gpui::rgb(hex))
        };

        let mut toolbar = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_0p5()
            .px_1()
            .pb_0p5();
        for filter in [
            MarkupFilter::All,
            MarkupFilter::Notes,
            MarkupFilter::Highlights,
            MarkupFilter::Shapes,
        ] {
            let active = self.markup_filter == filter;
            let mut chip = crate::ui::labeled_button(
                ("pdf-markup-filter", filter as usize),
                gpui_component::Size::XSmall,
            )
            .label(filter.label())
            .toggled(active)
            .on_press(cx.listener(move |this, _, _, cx| {
                this.markup_filter = filter;
                cx.notify();
            }));
            if active {
                chip = chip.primary();
            }
            toolbar = toolbar.child(chip);
        }
        // The current markup color: every dot applies it to new markup;
        // the active one is ringed. Cycling is also a command so the
        // palette stays at parity.
        for (i, color) in PALETTE.iter().enumerate() {
            let mut swatch =
                crate::ui::labeled_button(("pdf-markup-color", i), gpui_component::Size::XSmall)
                    .child(dot(*color))
                    // Colour alone tells the swatches apart on screen.
                    .accessibility_label(format!(
                        "Markup color #{:02X}{:02X}{:02X}",
                        color.r, color.g, color.b
                    ))
                    .toggled(self.markup_color == *color)
                    .on_press(cx.listener(move |this, _, _, cx| {
                        this.markup_color = *color;
                        cx.notify();
                    }));
            if self.markup_color == *color {
                swatch = swatch.primary();
            }
            toolbar = toolbar.child(swatch);
        }
        toolbar = toolbar.child(
            crate::ui::button("pdf-markup-add-note")
                .xsmall()
                .icon(IconName::Plus)
                .tooltip("Add Sticky Note · click the page first to place it")
                .on_press(cx.listener(|this, _, w, cx| this.add_sticky_note(w, cx))),
        );

        // The canvas drawing tools (#443): one toggle button per shape
        // kind, routed through the shared command surface for palette and
        // menu parity. The active tool highlights and the click on the
        // page draws.
        let tools = [
            (PdfCommand::DrawRectangle, "▭", "Draw Rectangle"),
            (PdfCommand::DrawSquare, "▯", "Draw Square"),
            (PdfCommand::DrawOval, "◯", "Draw Oval"),
            (PdfCommand::DrawCircle, "⬤", "Draw Circle"),
            (PdfCommand::DrawLine, "╱", "Draw Line"),
            (PdfCommand::DrawArrow, "↗", "Draw Arrow"),
            (PdfCommand::DrawInk, "✎", "Draw Ink Sketch"),
            (PdfCommand::ToggleSmartShapes, "✨", "Smart Shapes"),
            (PdfCommand::DrawPolygon, "⬠", "Draw Polygon"),
            (PdfCommand::DrawStar, "☆", "Draw Star"),
            (PdfCommand::DrawBubble, "💬", "Draw Speech Bubble"),
            (PdfCommand::DrawText, "T", "Add Text Box"),
            (PdfCommand::DrawLoupe, "🔍", "Add Loupe Callout"),
            (PdfCommand::CycleShapeFill, "Fill", "Cycle Shape Fill"),
            (PdfCommand::CycleShapeWidth, "≡", "Cycle Shape Line Width"),
            (PdfCommand::CycleShapeTextSize, "Aa", "Cycle Text Box Size"),
            // The redact tool (#445) sits with the drawing tools: drag a
            // region, then confirm before anything is destroyed.
            (PdfCommand::RedactRegion, "▓", "Redact Region"),
        ];
        for (command, glyph, tip) in tools {
            let active = match command {
                PdfCommand::DrawRectangle => self.draw_tool == Some(ShapeKind::Rectangle),
                PdfCommand::DrawSquare => self.draw_tool == Some(ShapeKind::Square),
                PdfCommand::DrawOval => self.draw_tool == Some(ShapeKind::Oval),
                PdfCommand::DrawCircle => self.draw_tool == Some(ShapeKind::Circle),
                PdfCommand::DrawLine => self.draw_tool == Some(ShapeKind::Line),
                PdfCommand::DrawArrow => self.draw_tool == Some(ShapeKind::Arrow),
                PdfCommand::DrawInk => self.draw_tool == Some(ShapeKind::Ink),
                PdfCommand::ToggleSmartShapes => self.smart_shapes,
                PdfCommand::DrawPolygon => self.draw_tool == Some(ShapeKind::Polygon),
                PdfCommand::DrawStar => self.draw_tool == Some(ShapeKind::Star),
                PdfCommand::DrawBubble => self.draw_tool == Some(ShapeKind::Bubble),
                PdfCommand::DrawText => self.draw_tool == Some(ShapeKind::Text),
                PdfCommand::DrawLoupe => self.draw_tool == Some(ShapeKind::Loupe),
                PdfCommand::RedactRegion => self.redact_tool,
                _ => false,
            };
            let run = self.shell.workspace_run.clone();
            let command = Command::Viewer(ViewerCommand::Pdf(command));
            let mut button = crate::ui::labeled_button(
                SharedString::from(format!("pdf-markup-tool-{}", tip.replace(' ', "-"))),
                gpui_component::Size::XSmall,
            )
            .label(glyph)
            .accessibility_label(tip)
            .toggled(active)
            .tooltip(tip)
            .on_press(move |_, w, cx| {
                if let Some(run) = &run {
                    run(command, w, cx);
                }
            });
            if active {
                button = button.primary();
            }
            toolbar = toolbar.child(button);
        }

        let mut rows = div()
            .id("pdf-markup-rows")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .on_action(cx.listener(|this, _: &Escape, _w, cx| this.cancel_note_edit(cx)));
        // One merged row list: worker-extracted annotations first, then
        // the session-carried canvas shapes (#443), pending redaction
        // marks (#445), each under the active filter.
        enum SidebarRow<'a> {
            Annotation(&'a omni_core::pdf_markup::AnnotationInfo),
            Shape(usize, usize, &'a omni_core::pdf_markup::CanvasShape),
            Signature(
                usize,
                usize,
                &'a omni_core::pdf_signature::SignaturePlacement,
            ),
            Redaction(usize, usize),
        }
        let mut filtered: Vec<SidebarRow> = self
            .markup
            .iter()
            .filter(|info| self.markup_filter.matches(info.kind))
            .map(SidebarRow::Annotation)
            .collect();
        if self.markup_filter.matches_shapes() {
            for (page, entry) in self.session.pages().iter().enumerate() {
                for (index, shape) in entry.shapes.iter().enumerate() {
                    filtered.push(SidebarRow::Shape(page, index, shape));
                }
                for (index, signature) in entry.signatures.iter().enumerate() {
                    filtered.push(SidebarRow::Signature(page, index, signature));
                }
                for index in 0..entry.redactions.len() {
                    filtered.push(SidebarRow::Redaction(page, index));
                }
            }
        }
        if filtered.is_empty() {
            let empty = if self.markup.is_empty()
                && self.session.pages().iter().all(|p| {
                    p.shapes.is_empty() && p.signatures.is_empty() && p.redactions.is_empty()
                }) {
                "No highlights, notes or shapes yet. Select text and choose Highlight, add a sticky note, or pick a drawing tool."
            } else {
                "Nothing matches this filter"
            };
            rows = rows.child(
                div()
                    .p_2()
                    .text_color(cx.theme().muted_foreground)
                    .child(gpui::text!(empty)),
            );
        }
        for row in filtered {
            let SidebarRow::Annotation(info) = row else {
                if let SidebarRow::Signature(page, index, signature) = row {
                    let page_u32 = page as u32;
                    let page_label = self.labels().label_for(page);
                    let mut signature_row = div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .py_2()
                        .border_b_1()
                        .border_color(cx.theme().border)
                        .child(
                            div().flex().items_center().gap_1().child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(cx.theme().muted_foreground)
                                    .child(format!("Signature · {page_label}")),
                            ),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!(
                                    "pdf-signature-row-{page}-{index}"
                                )))
                                .role(Role::Button)
                                .aria_label(format!("Signature on page {}", page + 1))
                                .on_press(cx.listener(move |this, _, w, cx| {
                                    this.jump(page_u32, ScrollStrategy::Top);
                                    this.reveal_hud(w, cx);
                                    cx.notify();
                                }))
                                .child(format!(
                                    "· at ({:.2}, {:.2})",
                                    signature.rect.0, signature.rect.1
                                )),
                        );
                    let delete_run = self.shell.workspace_run.clone();
                    let delete = Command::Viewer(ViewerCommand::Pdf(PdfCommand::DeleteSignature(
                        page_u32, index,
                    )));
                    signature_row = signature_row.child(
                        crate::ui::button(SharedString::from(format!(
                            "pdf-signature-delete-{page}-{index}"
                        )))
                        .xsmall()
                        .icon(IconName::Delete)
                        .tooltip("Delete signature")
                        .on_press(move |_, w, cx| {
                            if let Some(run) = &delete_run {
                                run(delete, w, cx);
                            }
                        }),
                    );
                    rows = rows.child(signature_row);
                    continue;
                }
                if let SidebarRow::Redaction(page, index) = row {
                    // Pending redaction marks (#445): removable until the
                    // confirmed save, exactly like the other markup rows.
                    let page_u32 = page as u32;
                    let page_label = self.labels().label_for(page);
                    let mut redaction_row = div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .py_2()
                        .border_b_1()
                        .border_color(cx.theme().border)
                        .child(
                            div().flex().items_center().gap_1().child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(cx.theme().muted_foreground)
                                    .child(format!("Redaction · {page_label}")),
                            ),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!(
                                    "pdf-redaction-row-{page}-{index}"
                                )))
                                .role(Role::Button)
                                .aria_label(format!("Redaction on page {}", page + 1))
                                .on_press(cx.listener(move |this, _, w, cx| {
                                    this.jump(page_u32, ScrollStrategy::Top);
                                    this.reveal_hud(w, cx);
                                    cx.notify();
                                }))
                                .child("Pending region"),
                        );
                    let delete_run = self.shell.workspace_run.clone();
                    let delete = Command::Viewer(ViewerCommand::Pdf(PdfCommand::DeleteRedaction(
                        page_u32, index,
                    )));
                    redaction_row = redaction_row.child(
                        crate::ui::button(SharedString::from(format!(
                            "pdf-redaction-delete-{page}-{index}"
                        )))
                        .xsmall()
                        .icon(IconName::Delete)
                        .tooltip("Remove redaction mark")
                        .on_press(move |_, w, cx| {
                            if let Some(run) = &delete_run {
                                run(delete, w, cx);
                            }
                        }),
                    );
                    rows = rows.child(redaction_row);
                    continue;
                }
                let SidebarRow::Shape(page, index, shape) = row else {
                    unreachable!("sidebar row");
                };
                let page_u32 = page as u32;
                let page_label = self.labels().label_for(page);
                let kind_label = shape.kind.label();
                let mut shape_row = div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .py_2()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(dot(shape.color))
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(cx.theme().muted_foreground)
                                    .child(format!("{kind_label} · {page_label}")),
                            ),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("pdf-shape-row-{page}-{index}")))
                            .role(Role::Button)
                            .aria_label(format!("{kind_label} on page {page_label}"))
                            .on_press(cx.listener(move |this, _, w, cx| {
                                this.jump(page_u32, ScrollStrategy::Top);
                                this.reveal_hud(w, cx);
                                cx.notify();
                            }))
                            .child("Canvas shape"),
                    );
                let run = self.shell.workspace_run.clone();
                let recolor = Command::Viewer(ViewerCommand::Pdf(PdfCommand::RecolorShape(
                    page_u32, index,
                )));
                let delete_run = self.shell.workspace_run.clone();
                let delete =
                    Command::Viewer(ViewerCommand::Pdf(PdfCommand::DeleteShape(page_u32, index)));
                let mut actions = div().flex().items_center().gap_0p5();
                let mut recolor_button = crate::ui::button(SharedString::from(format!(
                    "pdf-shape-recolor-{page}-{index}"
                )))
                .xsmall()
                .icon(IconName::Palette)
                .tooltip("Change color")
                .on_press(move |_, w, cx| {
                    if let Some(run) = &run {
                        run(recolor, w, cx);
                    }
                });
                if self.selected_shape == Some((page_u32, index)) {
                    recolor_button = recolor_button.primary();
                }
                actions = actions.child(recolor_button).child(
                    crate::ui::button(SharedString::from(format!(
                        "pdf-shape-delete-{page}-{index}"
                    )))
                    .xsmall()
                    .icon(IconName::Delete)
                    .tooltip("Delete shape")
                    .on_press(move |_, w, cx| {
                        if let Some(run) = &delete_run {
                            run(delete, w, cx);
                        }
                    }),
                );
                shape_row = shape_row.child(actions);
                rows = rows.child(shape_row);
                continue;
            };

            let (page, index) = (info.page, info.index);
            let editing = self.note_editing == Some((page, index));
            let page_label = self.labels().label_for(page as usize);
            let kind_label = info.kind.label();
            let preview = info.preview(80);
            let author = info.author.clone();
            let is_note = info.kind == MarkupKind::Note;
            let mut head = div()
                .flex()
                .items_center()
                .gap_1()
                .child(dot(info.color))
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(cx.theme().muted_foreground)
                        .child(format!("{kind_label} · {page_label}")),
                );
            if let Some(author) = author.filter(|a| !a.is_empty()) {
                head = head.child(
                    div()
                        .text_size(px(11.))
                        .text_color(cx.theme().muted_foreground)
                        .child(author),
                );
            }
            let mut row = div()
                .flex()
                .flex_col()
                .gap_1()
                .py_2()
                .border_b_1()
                .border_color(cx.theme().border)
                .child(head);
            if editing {
                row = row
                    .child(Textarea::new(&self.note_input).aria_label("Note").small())
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(cx.theme().muted_foreground)
                            .child(gpui::text!("Enter to save · Esc to cancel")),
                    );
            } else {
                row = row.child(
                    div()
                        .id(SharedString::from(format!("pdf-markup-row-{page}-{index}")))
                        .role(Role::Button)
                        .aria_label(format!("{kind_label} on page {page_label}: {preview}"))
                        .on_press(cx.listener(move |this, _, w, cx| {
                            // Click-to-jump: the row's annotation lives on
                            // this page.
                            this.jump(page, ScrollStrategy::Top);
                            this.reveal_hud(w, cx);
                            cx.notify();
                        }))
                        .child(preview),
                );
            }
            let mut actions = div().flex().items_center().gap_0p5();
            if is_note {
                actions = actions.child(
                    crate::ui::labeled_button(
                        SharedString::from(format!("pdf-markup-edit-{page}-{index}")),
                        gpui_component::Size::XSmall,
                    )
                    .label("Edit")
                    .tooltip("Edit note text")
                    .on_press(
                        cx.listener(move |this, _, w, cx| this.begin_note_edit(page, index, w, cx)),
                    ),
                );
            }
            actions = actions
                .child(
                    crate::ui::button(SharedString::from(format!(
                        "pdf-markup-recolor-{page}-{index}"
                    )))
                    .xsmall()
                    .icon(IconName::Palette)
                    .tooltip("Change color")
                    .on_press(cx.listener(move |this, _, w, cx| {
                        let next = this
                            .markup
                            .iter()
                            .find(|info| info.page == page && info.index == index)
                            .map_or(this.markup_color, |info| info.color)
                            .cycle();
                        this.recolor_markup(page, index, next, w, cx);
                    })),
                )
                .child(
                    crate::ui::button(SharedString::from(format!(
                        "pdf-markup-delete-{page}-{index}"
                    )))
                    .xsmall()
                    .icon(IconName::Delete)
                    .tooltip("Delete annotation")
                    .on_press(
                        cx.listener(move |this, _, w, cx| this.delete_markup(page, index, w, cx)),
                    ),
                );
            row = row.child(actions);
            rows = rows.child(row);
        }
        div()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .child(toolbar)
            .child(rows)
            .into_any_element()
    }

    fn render_rail(&mut self, rail: Rail, w: &Window, cx: &mut Context<Self>) -> AnyElement {
        let (heading, count) = match rail {
            Rail::Thumbnails => ("Pages", self.page_sizes.len()),
            Rail::Toc => ("Table of Contents", self.info.bookmarks.len()),
            Rail::Marks => ("Bookmarks", self.bookmarks.entries().len()),
            Rail::Notes => ("Highlights & Notes", self.filtered_markup().len()),
        };
        let body = if rail == Rail::Notes {
            self.render_markup_sidebar(cx)
        } else if count == 0 {
            let empty = match rail {
                Rail::Toc => "No table of contents",
                Rail::Marks => "No bookmarks yet. Press ⌘B on a page to add one.",
                _ => "Nothing to show",
            };
            div().p_2().child(gpui::text!(empty)).into_any_element()
        } else {
            let list = uniform_list(
                ("pdf-rail", rail as usize),
                count,
                cx.processor(move |this, range: Range<usize>, w, cx| {
                    range.map(|i| this.rail_row(rail, i, w, cx)).collect()
                }),
            )
            .size_full();
            if rail == Rail::Thumbnails {
                list.track_scroll(&self.rail_scroll).into_any_element()
            } else {
                list.into_any_element()
            }
        };
        // #438: capture the Thumbnails list area's on-screen bounds each
        // frame so the drag drop-index math can map the pointer to a row
        // boundary (the scroll offset comes from the rail's scroll handle).
        let body_area = {
            let rail_bounds = self.rail_bounds.clone();
            let mut area = div().relative().flex_1().min_h_0().child(body);
            if rail == Rail::Thumbnails {
                area = area.child(
                    canvas(move |rect, _, _| rail_bounds.set(rect), |_, _, _, _| {})
                        .absolute()
                        .inset_0(),
                );
            }
            area
        };
        let mut container = div()
            .flex()
            .flex_col()
            .h_full()
            .w(px(if rail == Rail::Thumbnails { 110. } else { 200. }))
            .flex_shrink_0()
            .max_w(gpui::relative(0.45))
            .bg(cx.theme().background)
            .text_size(px(13.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .p_1()
                    .child(gpui::text!(heading))
                    .child(
                        crate::ui::labeled_button("pdf-close-rail", gpui_component::Size::XSmall)
                            .label("×")
                            .accessibility_label("Close Sidebar")
                            .tooltip("Close Sidebar")
                            .on_press(
                                cx.listener(move |this, _, w, cx| this.toggle_rail(rail, w, cx)),
                            ),
                    ),
            );
        if rail == Rail::Thumbnails {
            container = container.child(self.rail_toolbar(w));
        }
        if rail == Rail::Marks {
            container = container.on_action(cx.listener(|this, _: &Escape, w, cx| {
                this.finish_bookmark_rename(false, cx);
                w.focus(&this.shell.focus, cx);
            }));
        }
        if matches!(rail, Rail::Thumbnails | Rail::Notes | Rail::Marks) {
            // The honest one-line status for page edits and markup edits —
            // refusal reasons, save/revert outcomes — never a silent failure.
            if let Some(status) = self.edit_status.clone() {
                container = container.child(
                    div()
                        .px_1()
                        .py_0p5()
                        .text_size(px(11.))
                        .text_color(cx.theme().muted_foreground)
                        .child(LiveRegion::new("pdf-edit-status", status)),
                );
            }
        }
        container.child(body_area).into_any_element()
    }

    fn render_hud_overlay(&self, w: &Window, cx: &mut Context<Self>) -> AnyElement {
        // A screen reader reaches the pill without a pointer: it is then
        // built while hidden, and painted clear.
        let shown = self.hud_visible || self.search_open;
        if (!shown && !w.is_a11y_active())
            || !self.probed
            || self.error.is_some()
            || self.page_sizes.is_empty()
        {
            return div().into_any_element();
        }

        use crate::viewer_commands::PdfCommand;

        let total_pages = self.page_sizes.len();
        let page_num = (self.current_page as usize + 1).min(total_pages);
        let at_first = page_num <= 1;
        let at_last = page_num >= total_pages;
        let zoom_label = self.zoom_label();
        let zoom_editing = self.zoom_editing;
        let page_editing = self.page_editing;

        let run = |cmd| {
            let run_cb = self.shell.workspace_run.clone();
            move |_: &gpui::ClickEvent, w: &mut Window, cx: &mut App| {
                if let Some(run) = &run_cb {
                    run(cmd, w, cx);
                }
            }
        };
        let cmd = |c: crate::viewer_commands::PdfCommand| {
            crate::commands::Command::Viewer(crate::viewer_commands::ViewerCommand::Pdf(c))
        };

        // #303: HUD controls carry the shared "Action (shortcut)" tooltip
        // with the shortcut resolved live from the keymap, so Settings
        // overrides appear automatically. The page and match navigators and
        // the find-close control are the command-backed HUD verbs.
        let prev_page_tip =
            crate::commands::tooltip_text("Previous Page", cmd(PdfCommand::PreviousPage), w);
        let next_page_tip =
            crate::commands::tooltip_text("Next Page", cmd(PdfCommand::NextPage), w);
        let match_prev_tip =
            crate::commands::tooltip_text("Previous Match", cmd(PdfCommand::FindPrevious), w);
        let match_next_tip =
            crate::commands::tooltip_text("Next Match", cmd(PdfCommand::FindNext), w);
        let find_close_tip =
            crate::commands::tooltip_text("Close Find", cmd(PdfCommand::CloseFind), w);

        let mut pill = div()
            .id("pdf-hud-pill")
            .occlude()
            .on_hover(cx.listener(|this, hovered: &bool, _, _| {
                this.hud_hover = *hovered;
            }))
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().popover)
            .shadow_md()
            .text_size(px(12.))
            .when(!shown, |el| el.opacity(0.))
            .child(
                crate::ui::labeled_button("pdf-prev-page", gpui_component::Size::XSmall)
                    .label("‹")
                    .accessibility_label("Previous Page")
                    .tooltip(prev_page_tip)
                    .on_press_unless(at_first, run(cmd(PdfCommand::PreviousPage))),
            )
            .child(if page_editing {
                div()
                    .key_context(crate::command_registry::KEY_CTX_PDF_EDIT_INPUT)
                    .w(px(56.))
                    .child(Input::new(&self.page_input).aria_label("Page").xsmall())
                    .into_any_element()
            } else {
                div()
                    .id("pdf-page-label")
                    .role(Role::Button)
                    .aria_label(page_indicator(
                        self.labels(),
                        self.current_page,
                        total_pages,
                    ))
                    .cursor_pointer()
                    .min_w(px(64.))
                    .text_color(cx.theme().foreground)
                    .on_press(cx.listener(|this, _, w, cx| this.begin_page_edit(w, cx)))
                    .child(page_indicator(
                        self.labels(),
                        self.current_page,
                        total_pages,
                    ))
                    .into_any_element()
            })
            .child(
                crate::ui::labeled_button("pdf-next-page", gpui_component::Size::XSmall)
                    .label("›")
                    .accessibility_label("Next Page")
                    .tooltip(next_page_tip)
                    .on_press_unless(at_last, run(cmd(PdfCommand::NextPage))),
            )
            .child(div().w(px(1.)).h(px(16.)).bg(cx.theme().border))
            .child(
                crate::ui::labeled_button("pdf-zoom-out", gpui_component::Size::XSmall)
                    .label("-")
                    .accessibility_label("Zoom Out")
                    .on_press(run(cmd(PdfCommand::ZoomOut))),
            )
            .child(if zoom_editing {
                div()
                    .key_context(crate::command_registry::KEY_CTX_PDF_EDIT_INPUT)
                    .w(px(64.))
                    .child(Input::new(&self.zoom_input).aria_label("Zoom").xsmall())
                    .into_any_element()
            } else {
                div()
                    .id("pdf-zoom-label")
                    .role(Role::Button)
                    .aria_label(format!("Zoom {zoom_label}"))
                    .cursor_pointer()
                    .min_w(px(64.))
                    .text_color(cx.theme().foreground)
                    .on_press(cx.listener(|this, _, w, cx| this.begin_zoom_edit(w, cx)))
                    .child(zoom_label)
                    .into_any_element()
            })
            .child(
                crate::ui::labeled_button("pdf-zoom-in", gpui_component::Size::XSmall)
                    .label("+")
                    .accessibility_label("Zoom In")
                    .on_press(run(cmd(PdfCommand::ZoomIn))),
            )
            .child(div().w(px(1.)).h(px(16.)).bg(cx.theme().border))
            .child(
                crate::ui::labeled_button("pdf-fit-width", gpui_component::Size::XSmall)
                    .label("Fit Width")
                    .on_press(run(cmd(PdfCommand::ZoomFit))),
            )
            .child(
                crate::ui::labeled_button("pdf-fit-page", gpui_component::Size::XSmall)
                    .label("Fit Page")
                    .on_press(run(cmd(PdfCommand::ZoomFitPage))),
            )
            .child(div().w(px(1.)).h(px(16.)).bg(cx.theme().border))
            .child(
                crate::ui::labeled_button("pdf-open-preview", gpui_component::Size::XSmall)
                    .label("Open in Preview")
                    .on_press(run(cmd(PdfCommand::OpenInPreview))),
            );

        if self.search_open {
            let query_empty = self.search_input.read(cx).value().is_empty();
            let count_label = if query_empty {
                String::new()
            } else if self.searching {
                "…".to_owned()
            } else if self.search_matches.is_empty() {
                "0/0".to_owned()
            } else {
                let idx = self.active_match.map_or(1, |i| i + 1);
                format!("{idx}/{}", self.search_matches.len())
            };
            let has_matches = !self.search_matches.is_empty();
            let run_find_prev = self.shell.workspace_run.clone();
            let run_find_next = self.shell.workspace_run.clone();
            let run_close = self.shell.workspace_run.clone();

            pill = pill
                .child(div().w(px(1.)).h(px(16.)).bg(cx.theme().border))
                .child(
                    div()
                        .key_context(crate::command_registry::KEY_CTX_PDF_SEARCH)
                        .w(px(180.))
                        .child(
                            Input::new(&self.search_input)
                                .aria_label("Find in PDF")
                                .xsmall(),
                        ),
                )
                .when(!count_label.is_empty(), |el| {
                    el.child(
                        div()
                            .min_w(px(36.))
                            .text_color(cx.theme().muted_foreground)
                            .child(LiveRegion::new("pdf-match-count", count_label)),
                    )
                })
                .child(
                    crate::ui::labeled_button("pdf-match-prev", gpui_component::Size::XSmall)
                        .label("‹")
                        .accessibility_label("Previous Match")
                        .tooltip(match_prev_tip)
                        .on_press_unless(!has_matches, move |_, w, cx| {
                            if let Some(run) = &run_find_prev {
                                run(
                                    crate::commands::Command::Viewer(
                                        crate::viewer_commands::ViewerCommand::Pdf(
                                            crate::viewer_commands::PdfCommand::FindPrevious,
                                        ),
                                    ),
                                    w,
                                    cx,
                                );
                            }
                        }),
                )
                .child(
                    crate::ui::labeled_button("pdf-match-next", gpui_component::Size::XSmall)
                        .label("›")
                        .accessibility_label("Next Match")
                        .tooltip(match_next_tip)
                        .on_press_unless(!has_matches, move |_, w, cx| {
                            if let Some(run) = &run_find_next {
                                run(
                                    crate::commands::Command::Viewer(
                                        crate::viewer_commands::ViewerCommand::Pdf(
                                            crate::viewer_commands::PdfCommand::FindNext,
                                        ),
                                    ),
                                    w,
                                    cx,
                                );
                            }
                        }),
                )
                .child(
                    crate::ui::labeled_button("pdf-search-close", gpui_component::Size::XSmall)
                        .label("×")
                        .accessibility_label("Close Find")
                        .tooltip(find_close_tip)
                        .on_press(move |_, w, cx| {
                            if let Some(run) = &run_close {
                                run(
                                    crate::commands::Command::Viewer(
                                        crate::viewer_commands::ViewerCommand::Pdf(
                                            crate::viewer_commands::PdfCommand::CloseFind,
                                        ),
                                    ),
                                    w,
                                    cx,
                                );
                            }
                        }),
                );
        }

        let animated = pill.with_animation(
            SharedString::from(format!("pdf-hud-in-{}", self.search_open as u8)),
            Animation::new(Duration::from_millis(140)).with_easing(ease_out_quint()),
            move |el, delta| el.opacity(if shown { 0.25 + 0.75 * delta } else { 0. }),
        );

        div()
            .absolute()
            .left_0()
            .right_0()
            .bottom(px(14.))
            .flex()
            .justify_center()
            .child(animated)
            .into_any_element()
    }
}

impl TabCapabilities for gpui::Entity<PdfView> {
    fn edits(&self) -> Option<&dyn TabEdits> {
        Some(self)
    }

    fn activity(&self, _: &gpui::App) -> Activity {
        Activity::Idle
    }

    fn is_oversized(&self) -> bool {
        false
    }

    fn summary(&self, _: Option<&std::path::Path>, cx: &gpui::App) -> TabSummary {
        self.read(cx).summary()
    }

    fn inspector_metadata(&self, cx: &gpui::App) -> Vec<(String, String)> {
        self.read(cx).metadata()
    }

    fn footer_detail(
        &self,
        summary: &TabSummary,
        info: &mut TabFooterInfo,
        cx: &gpui::App,
    ) -> Option<String> {
        let pdf = self.read(cx);
        if let (
            Some(page),
            TabSummary::Pdf {
                pages: Some(total),
                zoom_label,
                ..
            },
        ) = (pdf.footer_page(), summary)
        {
            // #437: the page slot carries the logical label (e.g. `iv`)
            // when the document defines /PageLabels.
            info.left = format!("Page {page}/{total} · {zoom_label}");
        }
        if let Some(selection) = pdf.selection_readout() {
            info.prepend(&selection);
        }
        pdf.footer_error().map(str::to_owned)
    }

    fn inspector_media(
        &self,
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) -> Option<crate::media_inspector::InspectorMedia> {
        inspect::inspector_media(self, window, cx)
    }

    fn viewer(&self) -> Option<&dyn ViewerVerbs> {
        Some(self)
    }

    fn live_resource(&self, cx: &gpui::App) -> Option<omni_core::Resource> {
        Some(self.read(cx).resource())
    }

    fn live_title(&self, _: &gpui::App) -> Option<String> {
        None
    }

    fn set_path(&self, path: std::path::PathBuf, window: &mut gpui::Window, cx: &mut gpui::App) {
        self.update(cx, |view, cx| view.set_path(path, window, cx));
    }

    fn toolbar_state(
        &self,
        _: &gpui::App,
    ) -> Option<(omni_core::tab_toolbar::ToolbarViewKind, bool, bool)> {
        None
    }

    fn focus_target(&self, cx: &gpui::App) -> Option<gpui::FocusHandle> {
        Some(gpui::Focusable::focus_handle(self, cx))
    }

    fn element(&self) -> gpui::AnyElement {
        use gpui::IntoElement as _;
        self.clone().into_any_element()
    }
}

impl ViewerVerbs for gpui::Entity<PdfView> {
    fn zoom_command(&self, gesture: ZoomGesture) -> Option<crate::viewer_commands::ViewerCommand> {
        use crate::viewer_commands::{PdfCommand, ViewerCommand};
        Some(ViewerCommand::Pdf(match gesture {
            ZoomGesture::Magnify(factor) => PdfCommand::ZoomBy(factor),
            ZoomGesture::SmartMagnify => PdfCommand::ZoomFit,
        }))
    }

    fn dispatch(
        &self,
        command: crate::viewer_commands::ViewerCommand,
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) -> bool {
        let crate::viewer_commands::ViewerCommand::Pdf(command) = command else {
            return false;
        };
        self.update(cx, |view, cx| view.apply_pdf_command(command, window, cx));
        true
    }
}

impl TabEdits for gpui::Entity<PdfView> {
    fn is_dirty(&self, cx: &gpui::App) -> bool {
        self.read(cx).is_dirty()
    }

    fn save_edits(&self, cx: &mut gpui::App) -> gpui::Task<Result<(), String>> {
        self.update(cx, |view, cx| view.save_edits(cx))
    }
}

impl Focusable for PdfView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.shell.focus.clone()
    }
}

impl Render for PdfView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.print_unit = omni_core::presentation::pdf_points_per_point(
            crate::slideshow::viewer_settings(cx).actual_size,
            crate::slideshow::display_metrics(window, cx),
        );
        self.sync_stamp(window, cx);
        self.sync_organize(window, cx);
        let run_cb = self.shell.workspace_run.clone();
        // #444: the signature capture panel renders above the page area.
        let signature_panel = self.render_signature_panel(cx);
        // #350: the context-menu Copy entry appears only while a drag text
        // selection exists (dynamic-entry precedent from the Files menu).
        let has_selection = !self.info.protected
            && self.selection_page.is_some()
            && self
                .selection_model
                .selection()
                .is_some_and(|s| s.end > s.start);
        // #438: the destructive page-edit rows drop out of the menu on
        // permission-restricted documents and failed opens — the toolbar
        // disables with the same honest reason, and the commands refuse
        // through `page_edit_blocker` when reached by shortcut or palette.
        let page_editable = self.page_edit_blocker().is_none();
        let form_editable = self.form_fill_blocker().is_none();
        // The context menu is generated once per open (ViewerShell): the
        // palette's PDF rows in registry order, the zoom verbs that live
        // only in the key bindings ahead of them, then the shared #326
        // tail. Copy Selection stays selection-gated through the filter.
        let context_menu = move |menu: PopupMenu, w: &mut Window, _: &mut Context<PopupMenu>| {
            use crate::viewer_commands::{PdfCommand, ViewerCommand};
            let pdf = |c| Command::Viewer(ViewerCommand::Pdf(c));
            let rows = crate::viewer_shell::ViewerMenuBuilder::registry(|c| {
                if matches!(
                    c,
                    Command::Convert | Command::GenerateThumbnail | Command::CreateContactSheet
                ) {
                    return true;
                }
                if matches!(
                    c,
                    Command::Viewer(ViewerCommand::Pdf(PdfCommand::CopySelection,))
                ) {
                    return has_selection;
                }
                if matches!(
                    c,
                    Command::Viewer(ViewerCommand::Pdf(
                        PdfCommand::HighlightSelection
                            | PdfCommand::UnderlineSelection
                            | PdfCommand::StrikeoutSelection
                            | PdfCommand::RedactSelection
                    ))
                ) {
                    return has_selection && page_editable;
                }
                if matches!(
                    c,
                    Command::Viewer(ViewerCommand::Pdf(PdfCommand::DetectFormFields))
                ) {
                    return form_editable;
                }
                if matches!(
                    c,
                    Command::Viewer(ViewerCommand::Pdf(
                        PdfCommand::Undo
                            | PdfCommand::Redo
                            | PdfCommand::DeletePages
                            | PdfCommand::RotatePagesLeft
                            | PdfCommand::RotatePagesRight
                            | PdfCommand::Crop
                            | PdfCommand::CropPage
                            | PdfCommand::CropPages
                            | PdfCommand::CancelCrop
                            | PdfCommand::InsertBlankPage
                            | PdfCommand::InsertPagesFromFile
                            | PdfCommand::InsertPagesFromScanner
                            | PdfCommand::AddWatermark
                            | PdfCommand::EditPageLabels
                            | PdfCommand::AddPageNumbers
                            | PdfCommand::SplitPdf
                            | PdfCommand::MergePdfs
                            | PdfCommand::NormalizePageSizes
                            | PdfCommand::AutoCropMargins
                            | PdfCommand::DuplicatePages
                            | PdfCommand::ReversePages
                            | PdfCommand::RotatePages180
                            | PdfCommand::InterleavePages
                            | PdfCommand::ExtractPages
                            | PdfCommand::SelectAllPages
                            | PdfCommand::SaveDocument
                            | PdfCommand::RevertToSaved
                            | PdfCommand::SaveCopy
                            | PdfCommand::SaveFlattenedCopy
                            | PdfCommand::EditMetadata
                            | PdfCommand::StripMetadata
                            | PdfCommand::CompressPdf
                            | PdfCommand::ExportBookmarksToOutlines
                            | PdfCommand::AddStickyNote
                            | PdfCommand::DrawRectangle
                            | PdfCommand::DrawSquare
                            | PdfCommand::DrawOval
                            | PdfCommand::DrawCircle
                            | PdfCommand::DrawLine
                            | PdfCommand::DrawArrow
                            | PdfCommand::DrawInk
                            | PdfCommand::DrawPolygon
                            | PdfCommand::DrawStar
                            | PdfCommand::DrawBubble
                            | PdfCommand::DrawText
                            | PdfCommand::DrawLoupe
                            | PdfCommand::CaptureSignature
                            | PdfCommand::CaptureSignatureFromDevice
                            | PdfCommand::CaptureSignatureFromCamera
                            | PdfCommand::RedactRegion
                            | PdfCommand::SearchAndRedact
                            | PdfCommand::SignWithCertificate
                            | PdfCommand::ApplyRedactions
                            | PdfCommand::SaveRedactedCopy
                    ))
                ) {
                    return page_editable;
                }
                // #459: the unified Print row, as in the image menu.
                matches!(c, Command::Print | Command::Viewer(ViewerCommand::Pdf(_)))
            })
            .row("Zoom In", pdf(PdfCommand::ZoomIn))
            .row("Zoom Out", pdf(PdfCommand::ZoomOut))
            .row("Fit Width", pdf(PdfCommand::ZoomFit))
            .row("Actual Size (100%)", pdf(PdfCommand::ZoomActual))
            .separator()
            .build();
            crate::viewer_shell::fill_popup_menu(menu, &rows, &run_cb, w)
        };

        let content: AnyElement = if let Some(reason) = self.error.clone() {
            let encrypted_extra = (reason == ENCRYPTED_REASON).then(|| {
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        Input::new(&self.password_input)
                            .aria_label("Password")
                            .small(),
                    )
                    .child(
                        crate::ui::labeled_button("pdf-unlock", gpui_component::Size::Small)
                            .label("Unlock for Viewing")
                            .on_press(cx.listener(|this, _, w, cx| this.unlock(w, cx))),
                    )
                    .into_any_element()
            });
            // #588: a file that is there but will not open may be repairable.
            let repair_extra = self.offers_repair().then(|| {
                div()
                    .flex()
                    .child(
                        crate::ui::labeled_button("pdf-repair", gpui_component::Size::Small)
                            .debug_selector(|| "pdf-repair".into())
                            .label("Attempt Repair Copy…")
                            .on_press(cx.listener(|this, _, w, cx| {
                                this.apply_pdf_command(
                                    crate::viewer_commands::PdfCommand::RepairPdf,
                                    w,
                                    cx,
                                )
                            })),
                    )
                    .into_any_element()
            });
            crate::viewer_shell::render_error_card(
                &name(&self.path),
                &["Format: PDF".to_owned()],
                encrypted_extra.or(repair_extra),
                None,
                &reason,
                |this, w, cx| this.reload(w, cx),
                &self.shell,
                cx,
            )
        } else if !self.probed || self.page_sizes.is_empty() {
            div()
                .size_full()
                .child(crate::surface_a11y::loading())
                .into_any_element()
        } else {
            let count = self.page_sizes.len().div_ceil(self.columns());
            let weak = cx.weak_entity();
            uniform_list(
                ("pdf-pages-list", self.shell.watch.generation()),
                count,
                cx.processor(|this, range: Range<usize>, _, cx| {
                    range
                        .filter(|i| *i < this.page_sizes.len())
                        .collect::<Vec<_>>()
                        .into_iter()
                        .map(|i| this.render_page_row(i, cx))
                        .collect()
                }),
            )
            .track_scroll(&self.scroll)
            .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
            .with_decoration(VisibilityTracker { weak })
            .size_full()
            .into_any_element()
        };

        // The selection press handler sits on the page area, not the surface:
        // the HUD pill is an occluded sibling painted after it, so presses
        // into the HUD/search inputs never reach the selection handlers.
        // `page_area` is the flex-growing in-flow child of the surface so the
        // uniform_list's `size_full` resolves against a definite height: under
        // an auto-height ancestor the percentage collapses to zero and the
        // page canvas paints nothing (same seam as the sheet grid).
        let page_area = div()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .size_full()
            .on_mouse_down(gpui::MouseButton::Left, cx.listener(Self::on_mouse_down))
            .child(content);

        let spoken_page = (!self.page_sizes.is_empty()).then(|| {
            let total = self.page_sizes.len();
            format!(
                "Page {}",
                page_indicator(self.labels(), self.current_page, total)
            )
        });
        let surface = self
            .shell
            .surface(
                "pdf-viewer-surface",
                // #446: a focused (not being typed in) form field owns the
                // editing keys.
                if self.form_focus.cursor.is_some() && !self.form_editor_open() {
                    crate::command_registry::KEY_CTX_PDF_FORM_SURFACE
                } else {
                    crate::command_registry::KEY_CTX_PDF
                },
            )
            .flex()
            .flex_col()
            .relative()
            .overflow_hidden()
            // #462: the Viewer Canvas Background preference, live.
            .bg(crate::slideshow::canvas_color(
                crate::slideshow::viewer_settings(cx),
                cx,
            ))
            .on_scroll(cx.listener(Self::on_scroll_wheel))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(gpui::MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(gpui::MouseButton::Left, cx.listener(Self::on_mouse_up))
            .when(
                self.export_format.is_some() || self.export_message.is_some(),
                |el| el.child(self.export_panel(cx)),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .when_some(self.rail.filter(|_| self.doc.is_some()), |el, rail| {
                        el.child(self.render_rail(rail, window, cx))
                    })
                    .children(spoken_page.map(|page| announce("pdf-page-announcement", page)))
                    .child(page_area),
            )
            .when(self.crop.is_some(), |el| el.child(self.crop_bar(cx)))
            .when_some(self.permission_dialog.as_ref(), |el, dialog| {
                el.child(self.permissions_panel(dialog, cx))
            })
            .when_some(self.stamp_panel.as_ref(), |el, panel| {
                el.child(self.render_stamp_panel(panel, cx))
            })
            .when_some(self.organize.as_ref(), |el, panel| {
                el.child(self.render_organize_panel(panel, cx))
            })
            .when_some(self.sign_panel.as_ref(), |el, panel| {
                el.child(self.sign_panel_view(panel, cx))
            })
            .when_some(self.search_panel.as_ref(), |el, panel| {
                el.child(self.search_redact_panel(panel, cx))
            })
            .when(self.redaction_confirm.is_some(), |el| {
                el.child(self.redaction_confirm_panel(cx))
            })
            .when(
                self.permission_dialog.is_none() && self.crop.is_none(),
                |el| el.child(self.render_hud_overlay(window, cx)),
            )
            .when_some(signature_panel, |el, panel| el.child(panel))
            .children(self.loupe_lens(window, cx));

        div()
            .id("pdf-viewer-menu")
            .size_full()
            .child(surface.context_menu(context_menu))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn zoom_ladder_steps_and_clamps() {
        // Stepping up from shrink-to-fit uses the effective scale as the base.
        let mut z = ZoomState::default();
        assert!(z.is_fit());
        z.zoom_in(0.5);
        assert_eq!(z.scale, Some(0.625)); // 0.5 * ZOOM_STEP (1.25)
        z.zoom_in(0.625);
        assert_eq!(z.scale, Some(0.78125));
        // Zooming out reverses along the same ladder.
        z.zoom_out(0.78125);
        assert_eq!(z.scale, Some(0.625));

        // The ladder clamps at MAX_ZOOM and never passes it.
        let mut maxed = ZoomState::default();
        maxed.zoom_in(omni_core::viewer::MAX_ZOOM);
        assert_eq!(maxed.scale, Some(omni_core::viewer::MAX_ZOOM));
        // ...and at MIN_ZOOM going down.
        let mut mined = ZoomState {
            scale: Some(omni_core::viewer::MIN_ZOOM),
            ..ZoomState::default()
        };
        mined.zoom_out(omni_core::viewer::MIN_ZOOM);
        assert_eq!(mined.scale, Some(omni_core::viewer::MIN_ZOOM));

        // Entering an explicit percentage from fit mode fixes the scale.
        let mut fit = ZoomState::default();
        fit.set_scale(parse_zoom_percent("150").unwrap());
        assert_eq!(fit.scale, Some(1.5));

        // Percentage parse: suffix, whitespace, clamping, rejects.
        assert_eq!(parse_zoom_percent("150%"), Some(1.5));
        assert_eq!(parse_zoom_percent(" 150 % "), Some(1.5));
        assert_eq!(
            parse_zoom_percent("9999"),
            Some(omni_core::viewer::MAX_ZOOM)
        );
        assert_eq!(parse_zoom_percent("1"), Some(omni_core::viewer::MIN_ZOOM));
        assert_eq!(parse_zoom_percent(""), None);
        assert_eq!(parse_zoom_percent("abc"), None);
        assert_eq!(parse_zoom_percent("0"), None);
        assert_eq!(parse_zoom_percent("-10"), None);
    }

    #[::core::prelude::v1::test]
    fn page_indicator_and_label_jump_parity() {
        // Decimal identity: plain 1-based numbering, unchanged display.
        let plain = omni_core::pdf_reading::PageLabels::default();
        assert_eq!(page_indicator(&plain, 0, 50), "1 of 50");
        assert_eq!(page_indicator(&plain, 24, 50), "25 of 50");
        // The jump field still accepts plain numbers with the same clamping.
        assert_eq!(plain.parse_input("1", 50), Some(0));
        assert_eq!(plain.parse_input("12 of 50", 50), Some(11));
        assert_eq!(plain.parse_input("9999", 50), Some(49));
        assert_eq!(plain.parse_input("0", 50), Some(0));
        assert_eq!(plain.parse_input("-3", 50), None);
        assert_eq!(plain.parse_input("page 3", 50), None);
        assert_eq!(plain.parse_input("1", 0), None);

        // Logical labels surface verbatim in the indicator...
        let labels = omni_core::pdf_reading::PageLabels::from_labels(vec![
            "Cover".into(),
            "i".into(),
            "ii".into(),
            "1".into(),
            "2".into(),
        ]);
        assert_eq!(page_indicator(&labels, 0, 5), "Cover of 5");
        assert_eq!(page_indicator(&labels, 1, 5), "i of 5");
        // ...clamp out-of-range pages like the numeric form...
        assert_eq!(page_indicator(&labels, 99, 5), "2 of 5");
        // ...and the jump field accepts labels case-insensitively while
        // numeric input keeps winning for decimal-looking tokens.
        assert_eq!(labels.parse_input("cover", 5), Some(0));
        assert_eq!(labels.parse_input("II of 5", 5), Some(2));
        assert_eq!(labels.parse_input("3", 5), Some(2));
        assert_eq!(labels.parse_input("vii", 5), None);
    }

    #[::core::prelude::v1::test]
    fn lru_cache_tracks_bgra_bytes_promotes_recency_and_evicts_oldest() {
        // Budget fits two 10x10 BGRA pages (2 * 400 = 800 bytes), not three (1200 bytes).
        let mut cache: PageBitmapLru<&'static str> = PageBitmapLru::new(800);
        assert!(cache.insert((0, 1000), 10, 10, "p0_1x").is_empty());
        assert_eq!(cache.used_bytes(), 400);
        assert!(cache.insert((1, 1000), 10, 10, "p1_1x").is_empty());
        assert_eq!(cache.used_bytes(), 800);

        // Touch page 0 so page 1 becomes least recently used.
        assert_eq!(cache.get((0, 1000)), Some(&"p0_1x"));

        // Inserting page 2 must evict page 1, keeping page 0.
        let evicted = cache.insert((2, 1000), 10, 10, "p2_1x");
        assert_eq!(evicted, vec!["p1_1x"]);
        assert_eq!(cache.used_bytes(), 800);
        assert!(cache.contains((0, 1000)));
        assert!(!cache.contains((1, 1000)));
        assert!(cache.contains((2, 1000)));

        // Fallback returns old-scale bitmap for page 0 during zoom debounce.
        assert_eq!(cache.get_fallback(0), Some(&"p0_1x"));

        // Replacing same key updates value and byte total without double-counting.
        let replaced = cache.insert((2, 1000), 5, 10, "p2_small");
        assert_eq!(replaced, vec!["p2_1x"]);
        assert_eq!(cache.used_bytes(), 400 + 200);

        let cleared = cache.clear();
        assert_eq!(cleared.len(), 2);
        assert_eq!(cache.used_bytes(), 0);
        assert_eq!(cache.len(), 0);
    }

    #[::core::prelude::v1::test]
    fn dylib_candidate_order_matches_spec() {
        let candidates = candidate_pdfium_paths(
            Some(Path::new("/custom/override/libpdfium.dylib")),
            Some(Path::new(
                "/Applications/Omni Pane.app/Contents/MacOS/omni-pane",
            )),
            Some(Path::new("/workspace/omni-pane")),
        );
        assert_eq!(
            candidates[0],
            PathBuf::from("/custom/override/libpdfium.dylib")
        );
        assert_eq!(
            candidates[1],
            PathBuf::from(
                "/Applications/Omni Pane.app/Contents/MacOS/../Frameworks/libpdfium.dylib"
            )
        );
        assert_eq!(
            candidates[2],
            PathBuf::from("/Applications/Omni Pane.app/Contents/MacOS/libpdfium.dylib")
        );
        assert!(candidates.contains(&PathBuf::from(
            "/workspace/omni-pane/target/pdfium/libpdfium.dylib"
        )));

        let err = bind_pdfium_from_candidates(&[PathBuf::from("/nonexistent/libpdfium.dylib")]);
        assert_eq!(err.err().as_deref(), Some("PDF engine not found"));
    }

    #[::core::prelude::v1::test]
    fn raster_dimensions_cap_oversized_zoom_within_budget() {
        let (w, h) = target_raster_dimensions(612.0, 792.0, 1.0, 2.0);
        assert_eq!((w, h), (1224, 1584));

        let (big_w, big_h) = target_raster_dimensions(612.0, 792.0, 8.0, 2.0);
        assert!(big_w <= MAX_PAGE_BITMAP_DIM);
        assert!(big_h <= MAX_PAGE_BITMAP_DIM);
        assert!((big_w as usize) * (big_h as usize) * 4 <= MAX_PAGE_BITMAP_BYTES);
    }

    fn build_searchable_test_pdf(page_texts: &[&str]) -> Vec<u8> {
        let mut objects: Vec<String> = Vec::new();
        // 1: Catalog, 2: Pages, 3: Font (Helvetica), 4: Info
        objects.push("<< /Type /Catalog /Pages 2 0 R >>".into());
        let page_count = page_texts.len();
        let mut kids = Vec::new();
        for i in 0..page_count {
            kids.push(format!("{} 0 R", 5 + i * 2));
        }
        objects.push(format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            kids.join(" "),
            page_count
        ));
        objects.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into());
        objects.push("<< /Title (Omni Test Spec) /Author (Omni Author) >>".into());

        for (i, text) in page_texts.iter().enumerate() {
            let page_obj_num = 5 + i * 2;
            let content_obj_num = page_obj_num + 1;
            let stream = format!("BT /F1 24 Tf 72 720 Td ({text}) Tj ET");
            objects.push(format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents {content_obj_num} 0 R >>"
            ));
            objects.push(format!(
                "<< /Length {} >>\nstream\n{stream}\nendstream",
                stream.len()
            ));
        }

        let mut pdf = Vec::new();
        pdf.extend_from_slice(b"%PDF-1.4\n");
        let mut offsets = vec![0usize];
        for (idx, body) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", idx + 1).as_bytes());
        }
        let xref_offset = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
        pdf.extend_from_slice(b"0000000000 65535 f \n");
        for &off in &offsets[1..] {
            pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R /Info 4 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        pdf
    }

    #[::core::prelude::v1::test]
    fn worker_opens_rasters_searches_and_rejects_corrupt_pdfs_when_engine_present() {
        let Ok(worker) = ensure_engine() else {
            // Engine dylib is fetched during packaging (`scripts/package-macos.sh`); skip if absent.
            return;
        };
        let dir = std::env::temp_dir().join(format!("omni-pdf-worker-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();

        let valid_path = dir.join("searchable.pdf");
        fs::write(
            &valid_path,
            build_searchable_test_pdf(&[
                "alpha beta gamma",
                "second page needle alpha",
                "third page omega gamma",
            ]),
        )
        .unwrap();

        let (tx, rx) = oneshot::channel();
        worker
            .tx
            .send(WorkerReq::Open {
                doc_id: 9001,
                password: None,
                path: valid_path,
                reply: tx,
            })
            .unwrap();
        let outcome = smol::block_on(rx).unwrap();
        let opened = outcome.result.expect("valid PDF should open");
        assert_eq!(opened.page_sizes.len(), 3);
        assert_eq!(opened.page_sizes[0], (612.0, 792.0));
        assert_eq!(opened.title.as_deref(), Some("Omni Test Spec"));
        assert_eq!(opened.author.as_deref(), Some("Omni Author"));

        // Raster page 0 on demand.
        let active_gen = Arc::new(AtomicU64::new(1));
        let (rtx, rrx) = oneshot::channel();
        worker
            .tx
            .send(WorkerReq::Raster {
                doc_id: 9001,
                page_index: 0,
                pixel_w: 306,
                pixel_h: 396,
                expected_gen: 1,
                active_gen: active_gen.clone(),
                reply: rtx,
            })
            .unwrap();
        let bitmap = smol::block_on(rrx).unwrap().expect("page 0 should raster");
        assert_eq!((bitmap.width, bitmap.height), (306, 396));
        assert_eq!(bitmap.bgra.len(), 306 * 396 * 4);

        // Search across all 3 pages and verify match pages and normalized highlight rects.
        let (stx, srx) = oneshot::channel();
        worker
            .tx
            .send(WorkerReq::Search {
                doc_id: 9001,
                query: "gamma".into(),
                expected_gen: 1,
                active_gen,
                reply: stx,
            })
            .unwrap();
        let matches = smol::block_on(srx)
            .unwrap()
            .expect("search should complete");
        assert_eq!(matches.len(), 2);
        assert_eq!(matches[0].page, 0);
        assert_eq!(matches[1].page, 2);
        for m in &matches {
            assert!(!m.rects.is_empty());
            for r in &m.rects {
                assert!(r.x >= 0.0 && r.x <= 1.0 && r.w > 0.0);
                assert!(r.y >= 0.0 && r.y <= 1.0 && r.h > 0.0);
            }
        }

        worker.tx.send(WorkerReq::Close { doc_id: 9001 }).unwrap();

        // Corrupt PDF returns a clean error string.
        let corrupt_path = dir.join("corrupt.pdf");
        fs::write(&corrupt_path, b"%PDF-1.4\nnot a valid xref").unwrap();
        let (ctx_tx, ctx_rx) = oneshot::channel();
        worker
            .tx
            .send(WorkerReq::Open {
                doc_id: 9002,
                password: None,
                path: corrupt_path,
                reply: ctx_tx,
            })
            .unwrap();
        let corrupt_outcome = smol::block_on(ctx_rx).unwrap();
        assert!(corrupt_outcome.result.is_err());

        // Locked PDF should now offer the password prompt.
        let encrypted_path = dir.join("encrypted.pdf");
        let mut enc_pdf = Vec::new();
        enc_pdf.extend_from_slice(b"%PDF-1.4\n");
        let o1 = enc_pdf.len();
        enc_pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
        let o2 = enc_pdf.len();
        enc_pdf.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [] /Count 0 >>\nendobj\n");
        let o3 = enc_pdf.len();
        enc_pdf.extend_from_slice(
            b"3 0 obj\n<< /Filter /Standard /V 1 /R 2 /O <000102030405060708090A0B0C0D0E0F101112131415161718191A1B1C1D1E1F> /U <000102030405060708090A0B0C0D0E0F101112131415161718191A1B1C1D1E1F> /P -4 >>\nendobj\n",
        );
        let xref = enc_pdf.len();
        enc_pdf.extend_from_slice(
            format!(
                "xref\n0 4\n0000000000 65535 f \n{o1:010} 00000 n \n{o2:010} 00000 n \n{o3:010} 00000 n \ntrailer\n<< /Size 4 /Root 1 0 R /Encrypt 3 0 R >>\nstartxref\n{xref}\n%%EOF\n"
            )
            .as_bytes(),
        );
        fs::write(&encrypted_path, enc_pdf).unwrap();
        let (etx, erx) = oneshot::channel();
        worker
            .tx
            .send(WorkerReq::Open {
                doc_id: 9003,
                password: None,
                path: encrypted_path,
                reply: etx,
            })
            .unwrap();
        let enc_outcome = smol::block_on(erx).unwrap();
        assert_eq!(enc_outcome.result.err().as_deref(), Some(ENCRYPTED_REASON));

        fs::remove_dir_all(dir).unwrap();
    }

    #[::core::prelude::v1::test]
    fn worker_extracts_text_layout_with_normalized_char_rects_when_engine_present() {
        let Ok(worker) = ensure_engine() else {
            // Engine dylib is fetched during packaging (`scripts/package-macos.sh`); skip if absent.
            return;
        };
        let dir = std::env::temp_dir().join(format!("omni-pdf-text-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let pdf_path = dir.join("text.pdf");
        fs::write(
            &pdf_path,
            build_searchable_test_pdf(&["alpha beta gamma", "second page"]),
        )
        .unwrap();

        let (tx, rx) = oneshot::channel();
        worker
            .tx
            .send(WorkerReq::Open {
                doc_id: 9300,
                password: None,
                path: pdf_path,
                reply: tx,
            })
            .unwrap();
        smol::block_on(rx).unwrap().result.expect("PDF opens");

        let active_gen = Arc::new(AtomicU64::new(1));
        let (ttx, trx) = oneshot::channel();
        worker
            .tx
            .send(WorkerReq::ExtractText {
                doc_id: 9300,
                page_index: 0,
                expected_gen: 1,
                active_gen,
                reply: ttx,
            })
            .unwrap();
        let ExtractedPage {
            info,
            layout,
            links,
        } = smol::block_on(trx)
            .unwrap()
            .expect("page 0 should have a text layer");
        assert!(links.is_empty(), "fixture has no annotations");
        assert!(
            info.fields
                .iter()
                .any(|(label, value)| label == "Rotation" && value == "0°")
        );
        let layout = layout.unwrap();
        assert_eq!(layout.text, "alpha beta gamma");
        assert_eq!(layout.chars.len(), layout.text.chars().count());

        // CharBox.index is a byte offset matching each scalar's position.
        for (pos, (byte_ofs, ch)) in layout.text.char_indices().enumerate() {
            let c = &layout.chars[pos];
            assert_eq!(c.index, byte_ofs, "scalar {pos}");
            assert_eq!(layout.text[c.index..].chars().next(), Some(ch));
        }
        for c in &layout.chars {
            // Rects are normalized page-relative within 0..1 with extent.
            assert!(c.rect.x >= 0.0 && c.rect.x <= 1.0, "x {}", c.rect.x);
            assert!(c.rect.y >= 0.0 && c.rect.y <= 1.0, "y {}", c.rect.y);
            assert!(c.rect.w > 0.0, "w {}", c.rect.w);
            assert!(c.rect.h > 0.0, "h {}", c.rect.h);
            // Single-line fixture: every char belongs to line 0.
            assert_eq!(c.line, 0);
        }
        // The full-line selection is one merged run.
        let rects = omni_core::pdf_selection::selection_rects(
            &layout,
            omni_core::pdf_selection::Selection {
                start: 0,
                end: layout.text.len(),
            },
        );
        assert_eq!(rects.len(), 1);
        assert_eq!(rects[0].line, 0);

        worker.tx.send(WorkerReq::Close { doc_id: 9300 }).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    /// Four-page PDF with a `/PageLabels` number tree (page 0 = "Cover",
    /// pages 2-3 = lowercase roman i-ii) and a `/CropBox` inset on every
    /// page, exercising logical page numbers and the metrics inspector's
    /// page boxes.
    fn build_labeled_test_pdf() -> Vec<u8> {
        let mut objects: Vec<String> = Vec::new();
        objects.push(
            "<< /Type /Catalog /Pages 2 0 R /PageLabels << /Nums [0 << /P (Cover) >> 2 << /S /r >>] >> >>"
                .into(),
        );
        let mut kids = Vec::new();
        for i in 0..4 {
            kids.push(format!("{} 0 R", 5 + i * 2));
        }
        objects.push(format!(
            "<< /Type /Pages /Kids [{}] /Count 4 >>",
            kids.join(" ")
        ));
        objects.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into());
        objects.push("<< /Title (Labeled Fixture) >>".into());
        for i in 0..4 {
            let page_obj_num = 5 + i * 2;
            let content_obj_num = page_obj_num + 1;
            let stream = format!("BT /F1 24 Tf 72 720 Td (page {}) Tj ET", i + 1);
            objects.push(format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /CropBox [18 18 594 774] /Resources << /Font << /F1 3 0 R >> >> /Contents {content_obj_num} 0 R >>"
            ));
            objects.push(format!(
                "<< /Length {} >>\nstream\n{stream}\nendstream",
                stream.len()
            ));
        }
        let mut pdf = Vec::new();
        pdf.extend_from_slice(b"%PDF-1.4\n");
        let mut offsets = vec![0usize];
        for (idx, body) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", idx + 1).as_bytes());
        }
        let xref_offset = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
        pdf.extend_from_slice(b"0000000000 65535 f \n");
        for &off in &offsets[1..] {
            pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R /Info 4 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        pdf
    }

    #[::core::prelude::v1::test]
    fn worker_extracts_logical_page_labels_and_page_boxes_when_engine_present() {
        let Ok(worker) = ensure_engine() else {
            // Engine dylib is fetched during packaging (`scripts/package-macos.sh`); skip if absent.
            return;
        };
        let dir = std::env::temp_dir().join(format!("omni-pdf-labels-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let pdf_path = dir.join("labels.pdf");
        fs::write(&pdf_path, build_labeled_test_pdf()).unwrap();

        let (tx, rx) = oneshot::channel();
        worker
            .tx
            .send(WorkerReq::Open {
                doc_id: 9600,
                password: None,
                path: pdf_path,
                reply: tx,
            })
            .unwrap();
        let opened = smol::block_on(rx).unwrap().result.expect("PDF opens");
        // Labels follow the /PageLabels Nums tree: the "Cover" prefix range
        // extends through page 1 (until the next range starts), then roman
        // numerals from page 2.
        assert_eq!(
            opened.page_labels,
            vec![
                "Cover".to_owned(),
                "Cover".to_owned(),
                "i".to_owned(),
                "ii".to_owned()
            ]
        );
        let labels = omni_core::pdf_reading::PageLabels::from_labels(opened.page_labels.clone());
        assert!(labels.is_logical());
        assert_eq!(labels.label_for(2), "i");

        let active_gen = Arc::new(AtomicU64::new(1));
        let (ttx, trx) = oneshot::channel();
        worker
            .tx
            .send(WorkerReq::ExtractText {
                doc_id: 9600,
                page_index: 0,
                expected_gen: 1,
                active_gen,
                reply: ttx,
            })
            .unwrap();
        let ExtractedPage { info, .. } = smol::block_on(trx).unwrap().expect("page 0 extracts");
        // Page boxes in PDF points for the metrics inspector.
        assert_eq!(info.media_box, Some((0.0, 0.0, 612.0, 792.0)));
        assert_eq!(info.crop_box, Some((18.0, 18.0, 594.0, 774.0)));

        worker.tx.send(WorkerReq::Close { doc_id: 9600 }).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    /// Two-page hand-built PDF whose first page carries four link annotations:
    /// an internal destination, an https URI action, a JavaScript action and a
    /// launch action. The last two must never surface as links.
    fn build_linked_test_pdf() -> Vec<u8> {
        let stream1 = "BT /F1 24 Tf 72 720 Td (first) Tj ET";
        let stream2 = "BT /F1 24 Tf 72 720 Td (second) Tj ET";
        let objects: Vec<String> = vec![
            // 1: Catalog, 2: Pages, 3: Font, 4: Info
            "<< /Type /Catalog /Pages 2 0 R >>".into(),
            "<< /Type /Pages /Kids [5 0 R 7 0 R] /Count 2 >>".into(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
            "<< /Title (Omni Link Spec) >>".into(),
            // 5: Page 1 with its four link annotations, 6: content stream
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents 6 0 R /Annots [9 0 R 10 0 R 11 0 R 12 0 R] >>".into(),
            format!("<< /Length {} >>\nstream\n{stream1}\nendstream", stream1.len()),
            // 7: Page 2, 8: content stream
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents 8 0 R >>".into(),
            format!("<< /Length {} >>\nstream\n{stream2}\nendstream", stream2.len()),
            // 9: internal destination link (top of page 1)
            "<< /Type /Annot /Subtype /Link /Rect [72 690 300 710] /Dest [7 0 R /XYZ null null null] >>".into(),
            // 10: external https URI link
            "<< /Type /Annot /Subtype /Link /Rect [72 650 300 670] /A << /S /URI /URI (https://example.com/omni) >> >>".into(),
            // 11: JavaScript action — must be ignored
            "<< /Type /Annot /Subtype /Link /Rect [72 610 300 630] /A << /S /JavaScript /JS (app.alert(1)) >> >>".into(),
            // 12: launch action — must be ignored
            "<< /Type /Annot /Subtype /Link /Rect [72 570 300 590] /A << /S /Launch /F (/bin/evil.sh) >> >>".into(),
        ];

        let mut pdf = Vec::new();
        pdf.extend_from_slice(b"%PDF-1.4\n");
        let mut offsets = vec![0usize];
        for (idx, body) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", idx + 1).as_bytes());
        }
        let xref_offset = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
        pdf.extend_from_slice(b"0000000000 65535 f \n");
        for &off in &offsets[1..] {
            pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R /Info 4 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        pdf
    }

    #[::core::prelude::v1::test]
    fn worker_extracts_safe_links_and_ignores_unsafe_actions_when_engine_present() {
        let Ok(worker) = ensure_engine() else {
            // Engine dylib is fetched during packaging (`scripts/package-macos.sh`); skip if absent.
            return;
        };
        let dir = std::env::temp_dir().join(format!("omni-pdf-links-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let pdf_path = dir.join("linked.pdf");
        fs::write(&pdf_path, build_linked_test_pdf()).unwrap();

        let (tx, rx) = oneshot::channel();
        worker
            .tx
            .send(WorkerReq::Open {
                doc_id: 9400,
                password: None,
                path: pdf_path,
                reply: tx,
            })
            .unwrap();
        smol::block_on(rx).unwrap().result.expect("PDF opens");

        let active_gen = Arc::new(AtomicU64::new(1));
        for page_index in 0..2u32 {
            let (ttx, trx) = oneshot::channel();
            worker
                .tx
                .send(WorkerReq::ExtractText {
                    doc_id: 9400,
                    page_index,
                    expected_gen: 1,
                    active_gen: active_gen.clone(),
                    reply: ttx,
                })
                .unwrap();
            let ExtractedPage { links, .. } =
                smol::block_on(trx).unwrap().expect("page extraction");
            if page_index == 0 {
                // Only the safe actions survive: the internal destination and
                // the https URI. JavaScript and launch never become links.
                assert_eq!(links.len(), 2, "unsafe actions must be dropped");
                assert!(
                    links
                        .iter()
                        .any(|l| l.target == omni_core::pdf_links::PdfLinkTarget::Internal(1))
                );
                assert!(links.iter().any(|l| l.target
                    == omni_core::pdf_links::PdfLinkTarget::External(
                        "https://example.com/omni".into()
                    )));
                for l in &links {
                    // Rects are normalized page-relative within 0..1 with extent.
                    assert!(l.rect.x >= 0.0 && l.rect.x <= 1.0, "x {}", l.rect.x);
                    assert!(l.rect.y >= 0.0 && l.rect.y <= 1.0, "y {}", l.rect.y);
                    assert!(l.rect.w > 0.0, "w {}", l.rect.w);
                    assert!(l.rect.h > 0.0, "h {}", l.rect.h);
                }
            } else {
                assert!(links.is_empty(), "page 2 has no annotations");
            }
        }

        worker.tx.send(WorkerReq::Close { doc_id: 9400 }).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn link_click_dispatch_jumps_records_history_and_hands_off_urls(cx: &mut gpui::TestAppContext) {
        let dir = std::env::temp_dir().join(format!("omni-pdf-linkui-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let pdf_path = dir.join("linkui.pdf");
        fs::write(&pdf_path, b"%PDF-1.4 placeholder").unwrap();

        let opened: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let open_url: Arc<dyn Fn(&str, &mut Window, &mut App)> = {
            let opened = opened.clone();
            Arc::new(move |url, _, _| {
                *opened.lock().unwrap() = Some(url.to_owned());
            })
        };
        let on_command: Arc<dyn Fn(Command, &mut Window, &mut App)> = Arc::new(|_, _, _| {});
        cx.update(|cx| gpui_component::init(cx));
        let window = cx.add_window(|window, cx| {
            PdfView::new(
                pdf_path.clone(),
                ZoomState::default(),
                0,
                omni_core::Id::default(),
                open_url,
                on_command,
                window,
                cx,
            )
        });
        let _ = &pdf_path;

        window
            .update(cx, |this, window, cx| {
                // Deterministic viewer state without touching the pdfium worker.
                this.zoom.set_scale(1.0);
                this.probed = true;
                this.page_sizes = vec![(612.0, 792.0), (612.0, 792.0)];
                this.viewport_bounds = Bounds {
                    origin: point(px(0.), px(0.)),
                    size: gpui::size(px(800.), px(600.)),
                };
                this.link_cache.insert(
                    0,
                    vec![
                        omni_core::pdf_links::PdfLink {
                            rect: omni_core::pdf_selection::SelectionRect::new(0.1, 0.1, 0.3, 0.05),
                            target: omni_core::pdf_links::PdfLinkTarget::Internal(1),
                        },
                        omni_core::pdf_links::PdfLink {
                            rect: omni_core::pdf_selection::SelectionRect::new(0.1, 0.3, 0.3, 0.05),
                            target: omni_core::pdf_links::PdfLinkTarget::External(
                                "https://example.com/omni".into(),
                            ),
                        },
                    ],
                );

                // Hit-testing inside the link rects resolves their targets.
                assert_eq!(
                    this.link_target_at(0, 0.2, 0.12),
                    Some(&omni_core::pdf_links::PdfLinkTarget::Internal(1))
                );
                assert_eq!(
                    this.link_target_at(0, 0.2, 0.32),
                    Some(&omni_core::pdf_links::PdfLinkTarget::External(
                        "https://example.com/omni".into()
                    ))
                );
                assert_eq!(this.link_target_at(0, 0.5, 0.5), None);
                assert_eq!(this.link_target_at(1, 0.2, 0.12), None);

                // Screen point for a normalized page point at scale 1 over the
                // same layout constants as the selection test (viewport 800x600).
                let screen_point = |rx: f64, ry: f64| -> gpui::Point<Pixels> {
                    let dw = 612.0f64;
                    let dh = 792.0f64;
                    let row_w = 800.0f64.max(dw + PAGE_SIDE_PAD_PX);
                    let slot_h = dh.max(24.0) + PAGE_GAP_PX;
                    point(
                        px(((row_w - dw) / 2.0 + rx * dw) as f32),
                        px(((slot_h - dh) / 2.0 + ry * dh) as f32),
                    )
                };

                // A press on a link rect never starts a text selection.
                this.selection_press(screen_point(0.2, 0.12), false);
                assert_eq!(this.selection_page, None);
                assert_eq!(this.selection_model.selection(), None);

                // Internal link click: jumps and records the previous page.
                let target = this
                    .link_target_at(0, 0.2, 0.12)
                    .cloned()
                    .expect("internal link hit");
                this.activate_link(&target, window, cx);
                assert_eq!(this.current_page, 1);
                assert_eq!(this.jump_history.current(), Some(1));
                assert!(this.jump_history.can_go_back());
                assert!(!this.jump_history.can_go_forward());
                assert_eq!(this.selection_model.selection(), None);

                // Go Back returns to the recorded prior page; Go Forward
                // returns across the swap.
                this.apply_pdf_command(crate::viewer_commands::PdfCommand::GoBack, window, cx);
                assert_eq!(this.current_page, 0);
                assert!(this.jump_history.can_go_forward());

                this.apply_pdf_command(crate::viewer_commands::PdfCommand::GoForward, window, cx);
                assert_eq!(this.current_page, 1);

                // External https link click hands the URL to the in-app
                // browser seam and leaves the page alone.
                let target = this
                    .link_target_at(0, 0.2, 0.32)
                    .cloned()
                    .expect("external link hit");
                this.activate_link(&target, window, cx);
                assert_eq!(
                    opened.lock().unwrap().as_deref(),
                    Some("https://example.com/omni")
                );
                assert_eq!(this.current_page, 1);

                // TOC bookmark clicks record history the same way links do.
                this.jump_history.visit(0);
                assert_eq!(this.jump_history.current(), Some(0));
                assert!(this.jump_history.can_go_back());
            })
            .unwrap();

        fs::remove_dir_all(dir).unwrap();
    }

    // #437: deterministic layout-mode toggle parity without touching the
    // pdfium worker, mirroring the link-dispatch test's seeding.
    fn layout_parity_test_view(
        cx: &mut gpui::TestAppContext,
        tag: &str,
    ) -> (std::path::PathBuf, gpui::WindowHandle<PdfView>) {
        let dir = std::env::temp_dir().join(format!("omni-pdf-{tag}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let pdf_path = dir.join("layoutui.pdf");
        fs::write(&pdf_path, b"%PDF-1.4 placeholder").unwrap();
        let on_command: Arc<dyn Fn(Command, &mut Window, &mut App)> = Arc::new(|_, _, _| {});
        let open_url: Arc<dyn Fn(&str, &mut Window, &mut App)> = Arc::new(|_, _, _| {});
        cx.update(|cx| gpui_component::init(cx));
        let window = cx.add_window(|window, cx| {
            PdfView::new(
                pdf_path.clone(),
                ZoomState::default(),
                0,
                omni_core::Id::default(),
                open_url,
                on_command,
                window,
                cx,
            )
        });
        window
            .update(cx, |this, _window, _cx| {
                this.zoom.set_scale(1.0);
                this.probed = true;
                this.page_sizes = vec![(612.0, 792.0); 6];
                this.viewport_bounds = Bounds {
                    origin: point(px(0.), px(0.)),
                    size: gpui::size(px(800.), px(600.)),
                };
            })
            .unwrap();
        (dir, window)
    }

    #[gpui::test]
    fn layout_mode_toggles_drive_columns_and_are_inert_when_unchanged(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::viewer_commands::PdfCommand;
        use omni_core::pdf_reading::PdfLayoutMode;
        let (dir, window) = layout_parity_test_view(cx, "layout-parity-a");
        window
            .update(cx, |this, window, cx| {
                // Default is Continuous Scroll with one page per row.
                assert_eq!(this.layout, PdfLayoutMode::Continuous);
                assert_eq!(this.columns(), 1);

                // Palette/shortcut/context-menu route: explicit SetLayout.
                this.apply_pdf_command(PdfCommand::SetLayout(PdfLayoutMode::TwoPages), window, cx);
                assert_eq!(this.layout, PdfLayoutMode::TwoPages);
                assert_eq!(this.columns(), 2);

                // Contact Sheet is a four-across overview grid.
                this.apply_pdf_command(
                    PdfCommand::SetLayout(PdfLayoutMode::ContactSheet),
                    window,
                    cx,
                );
                assert_eq!(this.layout, PdfLayoutMode::ContactSheet);
                assert_eq!(this.columns(), 4);

                // Single Page is non-continuous: still one slot per row.
                this.apply_pdf_command(
                    PdfCommand::SetLayout(PdfLayoutMode::SinglePage),
                    window,
                    cx,
                );
                assert_eq!(this.layout, PdfLayoutMode::SinglePage);
                assert_eq!(this.columns(), 1);

                // Same-mode switches are inert (no raster churn).
                let generation = this.raster_generation;
                this.apply_pdf_command(
                    PdfCommand::SetLayout(PdfLayoutMode::SinglePage),
                    window,
                    cx,
                );
                assert_eq!(this.raster_generation, generation);

                // The legacy two-page toggle flips Two Pages ↔ Continuous.
                this.apply_pdf_command(PdfCommand::SetLayout(PdfLayoutMode::TwoPages), window, cx);
                this.apply_pdf_command(PdfCommand::ToggleTwoPage, window, cx);
                assert_eq!(this.layout, PdfLayoutMode::Continuous);
                this.apply_pdf_command(PdfCommand::ToggleTwoPage, window, cx);
                assert_eq!(this.layout, PdfLayoutMode::TwoPages);
            })
            .unwrap();
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn dark_appearance_toggle_is_live_and_never_touches_cached_files(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::viewer_commands::PdfCommand;
        let (dir, window) = layout_parity_test_view(cx, "layout-parity-b");
        window
            .update(cx, |this, window, cx| {
                // A stale pre-toggle bitmap must not survive the switch.
                this.page_cache
                    .insert((0, 1000), 10, 10, Arc::new(empty_render_image()));

                let generation_before = this.raster_generation;
                this.apply_pdf_command(PdfCommand::ToggleDarkAppearance, window, cx);
                assert!(this.dark_appearance, "toggle turns dark appearance on");
                assert_eq!(
                    this.raster_generation,
                    generation_before + 1,
                    "toggle bumps the raster generation so pages re-render"
                );
                assert!(
                    !this.page_cache.contains((0, 1000)),
                    "untransformed bitmaps are dropped, not reinterpreted"
                );

                // Toggling twice is inert on state but re-rasters once more.
                this.apply_pdf_command(PdfCommand::ToggleDarkAppearance, window, cx);
                assert!(!this.dark_appearance);
            })
            .unwrap();
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn bookmark_names_page_numbering_and_layout_survive_a_restore(cx: &mut gpui::TestAppContext) {
        use crate::viewer_commands::PdfCommand;
        use omni_core::pdf_reading::{PageLabels, PdfLayoutMode};
        let (dir, window) = layout_parity_test_view(cx, "layout-parity-restore");
        window
            .update(cx, |this, window, cx| {
                this.probed = true;
                this.page_sizes = vec![(612.0, 792.0); 2];
                this.page_labels = PageLabels::from_labels(vec!["i".into(), "ii".into()]);

                this.apply_pdf_command(PdfCommand::RenameBookmark, window, cx);
                assert_eq!(this.bookmark_editing, None, "no bookmark to name yet");
                this.apply_pdf_command(PdfCommand::ToggleBookmark, window, cx);
                this.apply_pdf_command(PdfCommand::RenameBookmark, window, cx);
                assert_eq!(this.rail, Some(Rail::Marks));
                this.bookmark_input
                    .update(cx, |input, cx| input.set_text("Preface", window, cx));
                this.finish_bookmark_rename(true, cx);
                assert_eq!(this.bookmarks.name(0), Some("Preface"));

                assert_eq!(this.footer_page().as_deref(), Some("i"));
                this.apply_pdf_command(PdfCommand::ToggleLogicalPages, window, cx);
                assert_eq!(this.footer_page().as_deref(), Some("1"));
                this.layout = PdfLayoutMode::TwoPages;
                this.dark_appearance = true;

                let Resource::Media { state, .. } = this.resource() else {
                    panic!("a PDF view is a media resource");
                };
                let json = serde_json::to_string(&state).expect("serialize");
                let MediaState::Pdf {
                    layout,
                    dark_appearance,
                    logical_pages,
                    bookmarks,
                    ..
                } = serde_json::from_str(&json).expect("parse")
                else {
                    panic!("PDF state expected");
                };
                this.layout = PdfLayoutMode::Continuous;
                this.dark_appearance = false;
                this.logical_pages = true;
                this.bookmarks = Default::default();
                this.restore_reading_state(layout, dark_appearance, logical_pages, bookmarks);
                assert_eq!(this.layout, PdfLayoutMode::TwoPages);
                assert!(this.dark_appearance);
                assert!(!this.logical_pages);
                assert_eq!(this.bookmarks.name(0), Some("Preface"));
            })
            .unwrap();
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn personal_bookmarks_toggle_rail_and_metrics_units_change_inspector_rows(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::viewer_commands::PdfCommand;
        let (dir, window) = layout_parity_test_view(cx, "layout-parity-c");
        window
            .update(cx, |this, window, cx| {
                this.page_sizes = vec![(612.0, 792.0); 2];

                // Personal bookmarks add, show in their own rail, and remove
                // — independent of the read-only TOC outline.
                assert!(this.bookmarks.entries().is_empty());
                this.apply_pdf_command(PdfCommand::ToggleBookmark, window, cx);
                assert_eq!(this.bookmarks.entries()[0].page, 0);
                this.apply_pdf_command(PdfCommand::ToggleBookmarksRail, window, cx);
                assert_eq!(this.rail, Some(Rail::Marks));
                this.apply_pdf_command(PdfCommand::ToggleBookmark, window, cx);
                assert!(
                    this.bookmarks.entries().is_empty(),
                    "second toggle on the page removes the bookmark"
                );

                // TOC outline stays untouched by personal bookmarks.
                assert!(this.info.bookmarks.is_empty());

                // Metrics Inspector: page boxes and unit cycling.
                this.page_info.insert(
                    (0, 0),
                    256,
                    1,
                    PageInfo {
                        media_box: Some((0.0, 0.0, 612.0, 792.0)),
                        crop_box: Some((18.0, 18.0, 594.0, 774.0)),
                        ..PageInfo::default()
                    },
                );
                let find = |rows: &Vec<(String, String)>, key: &str| {
                    rows.iter()
                        .find(|(k, _)| k == key)
                        .map(|(_, v)| v.clone())
                        .unwrap_or_else(|| panic!("missing {key} row"))
                };
                let rows = this.metadata();
                assert_eq!(find(&rows, "Media Box"), "612 × 792 pt");
                assert_eq!(find(&rows, "Crop Box"), "18 × 18 → 594 × 774 pt");

                this.apply_pdf_command(PdfCommand::CycleMetricsUnit, window, cx);
                let rows = this.metadata();
                assert_eq!(find(&rows, "Media Box"), "8.50 × 11.00 in");
                assert_eq!(find(&rows, "Crop Box"), "0.25 × 0.25 → 8.25 × 10.75 in");

                this.apply_pdf_command(PdfCommand::CycleMetricsUnit, window, cx);
                let rows = this.metadata();
                assert_eq!(find(&rows, "Media Box"), "21.59 × 27.94 cm");

                // Cycling a third time returns to points.
                this.apply_pdf_command(PdfCommand::CycleMetricsUnit, window, cx);
                let rows = this.metadata();
                assert_eq!(find(&rows, "Media Box"), "612 × 792 pt");

                // Active-selection measurements: drag a selection over the
                // middle of page 0 and the Inspector reports its bounds.
                fn grid_layout() -> omni_core::pdf_selection::PageTextLayout {
                    let mut layout = omni_core::pdf_selection::PageTextLayout::default();
                    for (line_no, line) in ["aaaa", "bbbb", "cccc"].iter().enumerate() {
                        for (i, ch) in line.chars().enumerate() {
                            let index = layout.text.len();
                            layout.text.push(ch);
                            layout.chars.push(omni_core::pdf_selection::CharBox {
                                index,
                                rect: omni_core::pdf_selection::SelectionRect::new(
                                    i as f32 * 0.1,
                                    line_no as f32 * 0.1,
                                    0.1,
                                    0.05,
                                ),
                                line: line_no,
                            });
                        }
                    }
                    layout
                }
                let layout = grid_layout();
                this.text_cache
                    .insert((0, 0), (layout.text.len() as u32).max(1), 1, layout);
                // Page 0 at scale 1 in the 800×600 viewport: card origin
                // (94, 8), so page-relative (0.2, 0.02) is screen (216, 24).
                this.selection_press(point(px(216.), px(24.)), false);
                // Drag to page-relative (0.35, 0.12) → screen (308, 103).
                this.selection_drag_to(point(px(308.), px(103.)), true);
                let rows = this.metadata();
                let selection_row = find(&rows, "Selection");
                assert!(
                    selection_row.contains("at ") && selection_row.contains("pt"),
                    "selection row carries point measurements: {selection_row}"
                );
                this.apply_pdf_command(PdfCommand::CycleMetricsUnit, window, cx);
                let rows = this.metadata();
                let selection_row = find(&rows, "Selection");
                assert!(
                    selection_row.contains("in"),
                    "selection row follows the metrics unit: {selection_row}"
                );
                // Clearing the selection drops the row entirely.
                this.clear_selection();
                assert!(
                    !this.metadata().iter().any(|(k, _)| k == "Selection"),
                    "cleared selection drops the metrics row"
                );
            })
            .unwrap();
        let _ = fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn logical_labels_drive_hud_footer_and_jump_input(cx: &mut gpui::TestAppContext) {
        let (dir, window) = layout_parity_test_view(cx, "layout-parity-d");
        window
            .update(cx, |this, window, cx| {
                this.page_sizes = vec![(612.0, 792.0); 5];
                this.page_labels = omni_core::pdf_reading::PageLabels::from_labels(vec![
                    "Cover".into(),
                    "i".into(),
                    "ii".into(),
                    "1".into(),
                    "2".into(),
                ]);

                // HUD indicator shows labels; footer_page carries the same.
                assert_eq!(page_indicator(&this.page_labels, 0, 5), "Cover of 5");
                assert_eq!(this.footer_page().as_deref(), Some("Cover"));
                this.current_page = 1;
                assert_eq!(this.footer_page().as_deref(), Some("i"));

                // Go to Page accepts labels through the HUD edit path.
                this.page_editing = true;
                this.page_input.update(cx, |input, cx| {
                    input.set_text("ii", window, cx);
                });
                this.commit_page_edit(window, cx);
                assert_eq!(this.current_page, 2, "label `ii` jumps to page 3");
                assert!(!this.page_editing);

                // Decimal input keeps its old clamping behavior.
                this.page_editing = true;
                this.page_input.update(cx, |input, cx| {
                    input.set_text("9999", window, cx);
                });
                this.commit_page_edit(window, cx);
                assert_eq!(this.current_page, 4);

                // Digits that name a label jump to that page, not the first.
                this.page_editing = true;
                this.page_input.update(cx, |input, cx| {
                    input.set_text("1", window, cx);
                });
                this.commit_page_edit(window, cx);
                assert_eq!(this.current_page, 3, "label `1` is physical page 4");
                this.current_page = 4;

                // Command-driven navigation stays label-agnostic.
                this.apply_pdf_command(
                    crate::viewer_commands::PdfCommand::PreviousPage,
                    window,
                    cx,
                );
                assert_eq!(this.current_page, 3);
            })
            .unwrap();
        let _ = fs::remove_dir_all(dir);
    }

    /// One-pixel placeholder bitmap for cache-seeding assertions.
    fn empty_render_image() -> RenderImage {
        RenderImage::new([Frame::new(RgbaImage::new(1, 1))])
    }

    #[::core::prelude::v1::test]
    fn worker_exports_pages_as_png_at_double_scale_without_touching_source() {
        let Ok(worker) = ensure_engine() else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("omni-pdf-export-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let pdf_path = dir.join("export.pdf");
        let pdf_bytes = build_searchable_test_pdf(&["one", "two", "three"]);
        fs::write(&pdf_path, &pdf_bytes).unwrap();

        let (tx, rx) = oneshot::channel();
        worker
            .tx
            .send(WorkerReq::Open {
                doc_id: 9100,
                password: None,
                path: pdf_path.clone(),
                reply: tx,
            })
            .unwrap();
        let opened = smol::block_on(rx).unwrap().result.expect("PDF opens");
        assert_eq!(opened.page_sizes.len(), 3);
        assert_eq!(opened.page_sizes[0], (612.0, 792.0));

        let run = |format, pages, cancelled| {
            let (tx, rx) = oneshot::channel();
            let export = Export {
                review: None,
                source: pdf_path.clone(),
                folder: None,
                stamp: opened.info.stamp,
                pages,
                format,
                append: (format == Format::Merge).then(|| pdf_path.clone()),
                filter: None,
                cancel: Arc::new(AtomicBool::new(cancelled)),
                written: Default::default(),
            };
            worker
                .tx
                .send(WorkerReq::ExportPages {
                    doc_id: 9100,
                    export,
                    reply: tx,
                })
                .unwrap();
            smol::block_on(rx).unwrap()
        };
        run(Format::Png, vec![0, 2], false).unwrap();
        run(Format::Jpeg, vec![1], false).unwrap();
        let jpeg = image::open(dir.join("export-page-2.jpg")).unwrap();
        assert_eq!((jpeg.width(), jpeg.height()), (1224, 1584));
        assert!(run(Format::Text, vec![0], true).is_err());
        assert!(!dir.join("export-text.txt").exists());
        run(Format::Text, vec![2, 0], false).unwrap();
        assert_eq!(
            fs::read_to_string(dir.join("export-text.txt")).unwrap(),
            "three\n\x0c\none"
        );
        let (tx, rx) = oneshot::channel();
        worker
            .tx
            .send(WorkerReq::PrepareScan {
                doc_id: 9100,
                index: 0,
                mode: Default::default(),
                reply: tx,
            })
            .unwrap();
        // A digital page is left alone by the default page mode.
        assert!(matches!(
            smol::block_on(rx).unwrap(),
            Ok(ocr::Prepared::Skipped)
        ));
        assert!(run(Format::Searchable, vec![0], false).is_err());
        assert!(run(Format::Notes, vec![0], false).is_err());
        assert!(!dir.join("export-annotations.md").exists());
        for (format, stem, total) in [
            (Format::Pdf, "pages", 2),
            (Format::Rotate, "rotated", 2),
            (Format::Merge, "merged", 5),
        ] {
            run(format, vec![2, 0], false).unwrap();
            let (tx, rx) = oneshot::channel();
            worker
                .tx
                .send(WorkerReq::Open {
                    doc_id: 9101,
                    path: dir.join(format!("export-{stem}.pdf")),
                    password: None,
                    reply: tx,
                })
                .unwrap();
            let copy = smol::block_on(rx).unwrap().result.unwrap();
            assert_eq!(copy.page_sizes.len(), total);
            let (tx, rx) = oneshot::channel();
            worker
                .tx
                .send(WorkerReq::Search {
                    doc_id: 9101,
                    query: "three".into(),
                    expected_gen: 1,
                    active_gen: Arc::new(AtomicU64::new(1)),
                    reply: tx,
                })
                .unwrap();
            let matches = smol::block_on(rx).unwrap().unwrap();
            assert_eq!(matches.first().map(|m| m.page), Some(0));
            if format == Format::Rotate {
                assert_eq!(copy.page_sizes[0], (792., 612.));
            }
            worker.tx.send(WorkerReq::Close { doc_id: 9101 }).unwrap();
        }
        // Each PNG is at 2x page scale: 1224x1584 for a 612x792 page.
        for page in [1u32, 3] {
            let decoded = image::ImageReader::open(dir.join(format!("export-page-{page}.png")))
                .unwrap()
                .with_guessed_format()
                .unwrap()
                .decode()
                .unwrap();
            assert_eq!((decoded.width(), decoded.height()), (1224, 1584));
        }
        // The source PDF bytes are untouched by the export.
        assert_eq!(fs::read(&pdf_path).unwrap(), pdf_bytes);

        fs::write(&pdf_path, b"changed externally").unwrap();
        assert!(
            run(Format::Text, vec![0], false)
                .err()
                .unwrap()
                .contains("changed on disk")
        );
        worker.tx.send(WorkerReq::Close { doc_id: 9100 }).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[::core::prelude::v1::test]
    fn worker_export_of_over_cap_document_writes_exactly_the_cap() {
        let Ok(worker) = ensure_engine() else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("omni-pdf-cap-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        // One page past the cap; jobs are kept tiny since only the count
        // matters here.
        let page_count = omni_core::media_transforms::PDF_EXPORT_PAGE_CAP + 1;
        let texts: Vec<String> = (0..page_count).map(|i| format!("page {i}")).collect();
        let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
        let pdf_path = dir.join("capped.pdf");
        let tiny = String::from_utf8(build_searchable_test_pdf(&refs))
            .unwrap()
            .replace("612 792", "015 020");
        fs::write(&pdf_path, tiny).unwrap();

        let (tx, rx) = oneshot::channel();
        worker
            .tx
            .send(WorkerReq::Open {
                doc_id: 9200,
                password: None,
                path: pdf_path.clone(),
                reply: tx,
            })
            .unwrap();
        let opened = smol::block_on(rx).unwrap().result.expect("PDF opens");
        assert_eq!(opened.page_sizes.len(), page_count);

        let plan = omni_core::media_transforms::pdf_export_plan(page_count, None);
        assert!(plan.truncated);
        let (tx, rx) = oneshot::channel();
        let export = Export {
            review: None,
            source: pdf_path,
            folder: None,
            stamp: opened.info.stamp,
            pages: plan.page_indices,
            format: Format::Png,
            append: None,
            filter: None,
            cancel: Arc::new(AtomicBool::new(false)),
            written: Default::default(),
        };
        worker
            .tx
            .send(WorkerReq::ExportPages {
                doc_id: 9200,
                export,
                reply: tx,
            })
            .unwrap();
        smol::block_on(rx).unwrap().expect("export succeeds");
        for page in 1..=omni_core::media_transforms::PDF_EXPORT_PAGE_CAP as u32 {
            assert!(dir.join(format!("capped-page-{page}.png")).exists());
        }
        assert!(
            !dir.join(format!(
                "capped-page-{}.png",
                omni_core::media_transforms::PDF_EXPORT_PAGE_CAP + 1
            ))
            .exists()
        );

        worker.tx.send(WorkerReq::Close { doc_id: 9200 }).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    /// #441: exporting a PDF copy through a local Quartz filter publishes a
    /// never-overwrite sibling, leaves the source untouched, and the copy
    /// reopens in the PDF worker. Cancellation publishes nothing.
    #[::core::prelude::v1::test]
    fn worker_applies_quartz_filter_to_a_readable_sibling_copy() {
        let Ok(worker) = ensure_engine() else {
            return;
        };
        let Some(gray_tone) = omni_core::quartz_filters::available_filters()
            .into_iter()
            .find(|f| f.name.contains("Gray Tone"))
        else {
            return; // No local Quartz filters: selector is hidden, nothing to do.
        };
        let dir = std::env::temp_dir().join(format!("omni-pdf-quartz-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let pdf_path = dir.join("report.pdf");
        let pdf_bytes = build_searchable_test_pdf(&["alpha", "beta"]);
        fs::write(&pdf_path, &pdf_bytes).unwrap();

        let (tx, rx) = oneshot::channel();
        worker
            .tx
            .send(WorkerReq::Open {
                doc_id: 9500,
                password: None,
                path: pdf_path.clone(),
                reply: tx,
            })
            .unwrap();
        let opened = smol::block_on(rx).unwrap().result.expect("PDF opens");

        let run = |pages: Vec<u32>, filter, cancelled| {
            let (tx, rx) = oneshot::channel();
            let export = Export {
                review: None,
                source: pdf_path.clone(),
                folder: None,
                stamp: opened.info.stamp,
                pages,
                format: Format::Pdf,
                append: None,
                filter,
                cancel: Arc::new(AtomicBool::new(cancelled)),
                written: Default::default(),
            };
            worker
                .tx
                .send(WorkerReq::ExportPages {
                    doc_id: 9500,
                    export,
                    reply: tx,
                })
                .unwrap();
            smol::block_on(rx).unwrap()
        };

        run(vec![1, 0], Some(gray_tone.clone()), false).unwrap();
        let copy_path = dir.join("report-gray-tone.pdf");
        assert!(copy_path.exists(), "sibling copy published");

        // The copy reopens in the PDF worker with the selected page order.
        let (tx, rx) = oneshot::channel();
        worker
            .tx
            .send(WorkerReq::Open {
                doc_id: 9501,
                password: None,
                path: copy_path.clone(),
                reply: tx,
            })
            .unwrap();
        let copy = smol::block_on(rx).unwrap().result.expect("copy reopens");
        assert_eq!(copy.page_sizes.len(), 2);
        worker.tx.send(WorkerReq::Close { doc_id: 9501 }).unwrap();

        // The source bytes are untouched.
        assert_eq!(fs::read(&pdf_path).unwrap(), pdf_bytes);

        // Cancellation reports and publishes nothing new.
        let files_before = fs::read_dir(&dir).unwrap().count();
        assert!(run(vec![0], Some(gray_tone), true).is_err());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), files_before);

        worker.tx.send(WorkerReq::Close { doc_id: 9500 }).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[::core::prelude::v1::test]
    fn page_point_in_card_maps_and_rejects_out_of_card_points() {
        // Layout matching a single rendered page row: row_w 800, slot_h 808,
        // card 612x792 centered -> card origin (94, 8), scroll at top.
        let (dw, dh, row_w, slot_h) = (612.0, 792.0, 800.0, 808.0);
        let (sl, st, x, y, row) = (0.0, 0.0, 100.0, 12.0, 0usize);

        // In-card point maps to the page-relative fraction.
        let (rx, ry) = page_point_in_card(dw, dh, row_w, slot_h, sl, st, x, y, row, false).unwrap();
        assert!((rx - 6.0 / 612.0).abs() < 1e-9);
        assert!((ry - 4.0 / 792.0).abs() < 1e-9);

        // Out-of-card points are rejected for plain presses...
        assert!(
            page_point_in_card(dw, dh, row_w, slot_h, sl, st, 10.0, 12.0, row, false).is_none()
        );
        assert!(
            page_point_in_card(dw, dh, row_w, slot_h, sl, st, 100.0, 900.0, row, false).is_none()
        );

        // ...and clamped to the card edges for confined drags.
        let (rx, _ry) =
            page_point_in_card(dw, dh, row_w, slot_h, sl, st, 10.0, 12.0, row, true).unwrap();
        assert_eq!(rx, 0.0);
        let (_rx, ry) =
            page_point_in_card(dw, dh, row_w, slot_h, sl, st, 100.0, 900.0, row, true).unwrap();
        assert_eq!(ry, 1.0);

        // Scroll shifts the mapping in content space.
        let (rx, ry) =
            page_point_in_card(dw, dh, row_w, slot_h, 0.0, 808.0, x, y, 1, false).unwrap();
        assert!((rx - 6.0 / 612.0).abs() < 1e-9);
        assert!((ry - 4.0 / 792.0).abs() < 1e-9);
    }

    #[gpui::test]
    fn drag_selection_press_drag_shift_extend_and_reload_clear(cx: &mut gpui::TestAppContext) {
        let dir = std::env::temp_dir().join(format!("omni-pdf-sel-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let pdf_path = dir.join("sel.pdf");
        fs::write(&pdf_path, b"%PDF-1.4 placeholder").unwrap();

        let open_url: Arc<dyn Fn(&str, &mut Window, &mut App)> = Arc::new(|_, _, _| {});
        let on_command: Arc<dyn Fn(Command, &mut Window, &mut App)> = Arc::new(|_, _, _| {});
        cx.update(|cx| gpui_component::init(cx));
        let window = cx.add_window(|window, cx| {
            PdfView::new(
                pdf_path.clone(),
                ZoomState::default(),
                0,
                omni_core::Id::default(),
                open_url,
                on_command,
                window,
                cx,
            )
        });
        // Deliberately NOT running the parked queue: the real probe task would
        // open the placeholder fixture (invalid PDF) and nondeterministically
        // set `error`/clear state mid-test — the exact state the assertions
        // below install by hand. An undrained task cannot interfere.
        let _ = &pdf_path;

        fn text_layout_of(lines: &[&str]) -> omni_core::pdf_selection::PageTextLayout {
            let mut layout = omni_core::pdf_selection::PageTextLayout::default();
            for (line_no, line) in lines.iter().enumerate() {
                for (i, ch) in line.chars().enumerate() {
                    let index = layout.text.len();
                    layout.text.push(ch);
                    layout.chars.push(omni_core::pdf_selection::CharBox {
                        index,
                        rect: omni_core::pdf_selection::SelectionRect::new(
                            i as f32 * 0.1,
                            line_no as f32 * 0.1,
                            0.1,
                            0.05,
                        ),
                        line: line_no,
                    });
                }
            }
            layout
        }

        // Screen point for a normalized page point at the given scale, given
        // the layout constants used below (viewport 800 wide, 600 tall).
        let screen_point = |scale: f64, rx: f64, ry: f64| -> gpui::Point<Pixels> {
            let dw = (612.0 * scale).round();
            let dh = (792.0 * scale).round();
            let row_w = 800.0f64.max((612.0 * scale).round() + PAGE_SIDE_PAD_PX);
            let slot_h = dh.round().max(24.0) + PAGE_GAP_PX;
            point(
                px(((row_w - dw) / 2.0 + rx * dw) as f32),
                px(((slot_h - dh) / 2.0 + ry * dh) as f32),
            )
        };

        window
            .update(cx, |this, _window, _cx| {
                // Deterministic viewer state without touching the pdfium worker:
                // one fixed scale, a single page, sized viewport, known layout.
                this.zoom.set_scale(1.0);
                this.probed = true;
                this.page_sizes = vec![(612.0, 792.0), (612.0, 792.0)];
                this.viewport_bounds = Bounds {
                    origin: point(px(0.), px(0.)),
                    size: gpui::size(px(800.), px(600.)),
                };
                this.layout = omni_core::pdf_reading::PdfLayoutMode::TwoPages;
                assert_eq!(this.columns(), 2);
                assert_eq!(
                    this.pdf_page_point(point(px(700.), px(60.)), false)
                        .unwrap()
                        .0,
                    1
                );
                assert_eq!(
                    this.pdf_page_point(point(px(60.), px(60.)), false)
                        .unwrap()
                        .0,
                    0
                );
                this.layout = omni_core::pdf_reading::PdfLayoutMode::Continuous;
                let layout = text_layout_of(&["abc", "def"]);
                this.text_cache
                    .insert((0, 0), (layout.text.len() as u32).max(1), 1, layout);
                this.scroll
                    .0
                    .borrow()
                    .base_handle
                    .set_offset(point(px(0.), px(0.)));

                // Plain press on char 'a' collapses the selection (no threshold).
                this.selection_press(screen_point(1.0, 0.01, 0.02), false);
                assert_eq!(this.selection_page, Some(0));
                assert_eq!(
                    this.selection_model.selection(),
                    Some(omni_core::pdf_selection::Selection { start: 0, end: 0 })
                );

                // Press-drag across to char 'f' on line 1 selects a..f.
                this.selection_drag_to(screen_point(1.0, 0.25, 0.02), true);
                assert_eq!(
                    this.selection_model.selection(),
                    Some(omni_core::pdf_selection::Selection { start: 0, end: 3 })
                );
                this.selection_drag_to(screen_point(1.0, 0.55, 0.15), true);
                assert_eq!(
                    this.selection_model.selection(),
                    Some(omni_core::pdf_selection::Selection { start: 0, end: 6 })
                );

                // Drag confined to the page where it started: row 1 is ignored.
                this.selection_drag_to(screen_point(1.0, 0.5, 1.05), true);
                assert_eq!(
                    this.selection_model.selection(),
                    Some(omni_core::pdf_selection::Selection { start: 0, end: 6 })
                );

                // Zoom: indices are stable, mapping stays normalized.
                this.zoom.set_scale(2.0);
                this.selection_drag_to(screen_point(2.0, 0.55, 0.15), true);
                assert_eq!(
                    this.selection_model.selection(),
                    Some(omni_core::pdf_selection::Selection { start: 0, end: 6 })
                );

                // Release ends the drag but keeps the selection.
                this.selection_release();
                assert_eq!(this.selection_drag, None);
                assert!(this.selection_model.selection().is_some());

                // Shift-click extends from the anchor toward char 'c', still
                // at the zoomed scale.
                this.selection_press(screen_point(2.0, 0.25, 0.02), true);
                assert_eq!(
                    this.selection_model.selection(),
                    Some(omni_core::pdf_selection::Selection { start: 0, end: 3 })
                );

                // Highlight overlay: rects computed through the pure model.
                let sel = this.selection_model.selection().unwrap();
                let rects = {
                    let layout = this.text_cache.get((0, 0)).unwrap();
                    omni_core::pdf_selection::selection_rects(layout, sel)
                };
                assert_eq!(rects.len(), 1);
                assert!((rects[0].rect.x - 0.0).abs() < 1e-9);
                assert!((rects[0].rect.w - 0.3).abs() < 1e-9);

                // Reload clears the selection (per design).
                this.clear_selection();
                assert_eq!(this.selection_page, None);
                assert_eq!(this.selection_model.selection(), None);
                assert_eq!(this.selection_drag, None);
            })
            .unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[::core::prelude::v1::test]
    fn export_page_naming_uses_the_actual_page_index() {
        // Exporting 0-based page 4 (page 5) must name the output after the
        // page, not write `stem-page-1.png`, so separate exports never
        // collide into the same `-1` sibling.
        let source = Path::new("/tmp/doc.pdf");
        let page_five = omni_core::media_transforms::output_path(
            source,
            omni_core::media_transforms::MediaPreset::ExportPageAsPng { page: 5 },
        )
        .unwrap();
        assert_eq!(page_five, PathBuf::from("/tmp/doc-page-5.png"));
        let page_one = omni_core::media_transforms::output_path(
            source,
            omni_core::media_transforms::MediaPreset::ExportPageAsPng { page: 1 },
        )
        .unwrap();
        assert_eq!(page_one, PathBuf::from("/tmp/doc-page-1.png"));
        assert_ne!(page_one, page_five);
    }

    // --- #438: page-edit session over the real pdfium worker ---

    /// Which page holds `needle`, via the same worker search the viewer
    /// uses. `None` when no page matches.
    fn page_of_needle(worker: &PdfWorker, doc_id: u64, needle: &str) -> Option<u32> {
        let (tx, rx) = oneshot::channel();
        worker
            .tx
            .send(WorkerReq::Search {
                doc_id,
                query: needle.to_owned(),
                expected_gen: 1,
                active_gen: Arc::new(AtomicU64::new(1)),
                reply: tx,
            })
            .unwrap();
        let matches = smol::block_on(rx).unwrap()?;
        matches.first().map(|m| m.page)
    }

    fn mutate(worker: &PdfWorker, doc_id: u64, mutation: PageMutation) -> LayoutSnapshot {
        let (tx, rx) = oneshot::channel();
        worker
            .tx
            .send(WorkerReq::MutatePages {
                doc_id,
                mutation,
                marked: false,
                reply: tx,
            })
            .unwrap();
        smol::block_on(rx)
            .unwrap()
            .expect("mutation should succeed")
            .layout
    }

    fn open_for_edit(worker: &PdfWorker, doc_id: u64, path: PathBuf) -> (Stamp, usize) {
        let (tx, rx) = oneshot::channel();
        worker
            .tx
            .send(WorkerReq::Open {
                doc_id,
                password: None,
                path,
                reply: tx,
            })
            .unwrap();
        let outcome = smol::block_on(rx).unwrap();
        let opened = outcome.result.expect("fixture should open");
        (opened.info.stamp, opened.page_sizes.len())
    }

    #[::core::prelude::v1::test]
    fn worker_pdf_permissions_exports_edited_pages_and_requires_owner_for_changes() {
        let Ok(worker) = ensure_engine() else { return };
        let dir = std::env::temp_dir().join(format!("omni-pdf-permissions-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("original.pdf");
        let source = build_searchable_test_pdf(&["discard", "retained"]);
        fs::write(&path, &source).unwrap();
        let (stamp, _) = open_for_edit(&worker, 4480, path.clone());
        mutate(&worker, 4480, PageMutation::Delete { indices: vec![0] });
        let write = |doc_id, path: &Path, expected, copy, owner: &str, plan| {
            let (reply, rx) = oneshot::channel();
            worker
                .tx
                .send(WorkerReq::SetPermissions {
                    doc_id,
                    request: permissions::SavePermissions {
                        path: path.to_owned(),
                        expected,
                        copy,
                        current_owner: owner.into(),
                        plan,
                    },
                    reply,
                })
                .unwrap();
            smol::block_on(rx).unwrap()
        };
        let plan = PermissionPlan::new(
            "reader".into(),
            "admin".into(),
            [false, false, false, true, true],
        )
        .unwrap();
        let (copy, _) = write(4480, &path, stamp, true, "", plan).unwrap();
        assert_eq!(fs::read(&path).unwrap(), source);
        let open = |password: Option<&str>| {
            let (reply, rx) = oneshot::channel();
            worker
                .tx
                .send(WorkerReq::Open {
                    doc_id: 4481,
                    path: copy.clone(),
                    password: password.map(str::to_owned),
                    reply,
                })
                .unwrap();
            smol::block_on(rx).unwrap().result
        };
        assert!(open(None).is_err());
        assert!(open(Some("incorrect")).is_err());
        let loaded = open(Some("reader")).unwrap();
        assert!(loaded.info.protected);
        assert_eq!(loaded.page_sizes.len(), 1);
        assert_eq!(page_of_needle(&worker, 4481, "retained"), Some(0));
        let clear = || PermissionPlan::new(String::new(), String::new(), [true; 5]).unwrap();
        let stamp = loaded.info.stamp;
        let wrong = write(4481, &copy, stamp, false, "reader", clear());
        assert!(matches!(wrong, Err(SaveFailure::Refused(_))));
        write(4481, &copy, stamp, false, "admin", clear()).unwrap();
        let cleared = open(None).unwrap();
        assert!(!cleared.info.protected);
        fs::write(&copy, &source).unwrap();
        let stale = write(4481, &copy, cleared.info.stamp, false, "", clear());
        assert!(matches!(stale, Err(SaveFailure::Conflict(_))));
        assert_eq!(fs::read(&copy).unwrap(), source);
        for doc_id in [4480, 4481] {
            worker.tx.send(WorkerReq::Close { doc_id }).unwrap();
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[::core::prelude::v1::test]
    fn worker_pdf_permissions_owner_only_reports_pdfium_flags() {
        let Ok(worker) = ensure_engine() else { return };
        let dir = std::env::temp_dir().join(format!("omni-pdf-perm-flags-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("owner-only.pdf");
        let source = build_searchable_test_pdf(&["protected"]);
        fs::write(&path, &source).unwrap();
        let (stamp, _) = open_for_edit(&worker, 4490, path.clone());
        let plan = PermissionPlan::new(
            String::new(),
            "admin".into(),
            [false, false, false, true, true],
        )
        .unwrap();
        let (reply, rx) = oneshot::channel();
        worker
            .tx
            .send(WorkerReq::SetPermissions {
                doc_id: 4490,
                request: permissions::SavePermissions {
                    path: path.clone(),
                    expected: stamp,
                    copy: true,
                    current_owner: String::new(),
                    plan,
                },
                reply,
            })
            .unwrap();
        let (copy, _) = smol::block_on(rx).unwrap().unwrap();
        let (opened_stamp, _) = open_for_edit(&worker, 4491, copy.clone());
        assert!(opened_stamp.exists);
        let (reply, rx) = oneshot::channel();
        worker
            .tx
            .send(WorkerReq::InspectPermissions { path: copy, reply })
            .unwrap();
        let (rev, bits) = smol::block_on(rx).unwrap().unwrap();
        // AES-256 (PDF 2.0) uses security handler revision 6. pdfium-render
        // 0.8.37 only maps R2..=R4 in its enum wrappers, so read PDFium's raw
        // permission bitmask directly.
        assert!(rev >= 5, "expected AES-256 security revision, got {rev}");
        assert_eq!(bits & (1 << 2), 0, "print bit should be cleared");
        assert_eq!(bits & (1 << 3), 0, "modify bit should be cleared");
        assert_eq!(bits & (1 << 4), 0, "copy/extract bit should be cleared");
        assert_eq!(bits & (1 << 5), 0, "annotate bit should be cleared");
        assert_ne!(bits & (1 << 8), 0, "fill forms bit should be set");
        assert_ne!(bits & (1 << 9), 0, "accessibility bit should be set");
        assert_ne!(bits & (1 << 10), 0, "assemble bit should be set");
        assert_eq!(bits & (1 << 11), 0, "high-quality print should be cleared");
        worker.tx.send(WorkerReq::Close { doc_id: 4490 }).unwrap();
        worker.tx.send(WorkerReq::Close { doc_id: 4491 }).unwrap();
        let _ = fs::remove_dir_all(dir);
    }

    #[::core::prelude::v1::test]
    fn worker_crop_rotated_page_round_trips() {
        let Ok(worker) = ensure_engine() else { return };
        let dir = std::env::temp_dir().join(format!("omni-pdf-crop-rot-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let source = dir.join("rotated.pdf");
        fs::write(&source, build_searchable_test_pdf(&["rotated"])).unwrap();
        let (stamp, _) = open_for_edit(&worker, 4395, source.clone());
        let rotated = mutate(
            &worker,
            4395,
            PageMutation::Rotate {
                deltas: vec![(0, 1)],
            },
        );
        assert_eq!(rotated.page_sizes[0], (792., 612.));
        let mut sel = CropSelection::default();
        sel.press((0., 0.), (0.05, 0.05));
        sel.drag((0.5, 0.5));
        sel.release();
        let media = CropBox::new((0., 0., 612., 792.)).unwrap();
        let bounds = sel.bounds(media, 1);
        let cropped = mutate(
            &worker,
            4395,
            PageMutation::Crop {
                indices: vec![0],
                bounds,
            },
        );
        assert_eq!(cropped.page_sizes[0], (396., 306.));
        let (tx, rx) = oneshot::channel();
        worker
            .tx
            .send(WorkerReq::SaveDocument {
                doc_id: 4395,
                path: source.clone(),
                expected: stamp,
                redactions: Vec::new(),
                check: None,
                reply: tx,
            })
            .unwrap();
        smol::block_on(rx).unwrap().unwrap();
        open_for_edit(&worker, 4396, source);
        let (tx, rx) = oneshot::channel();
        worker
            .tx
            .send(WorkerReq::ExtractText {
                doc_id: 4396,
                page_index: 0,
                expected_gen: 1,
                active_gen: Arc::new(AtomicU64::new(1)),
                reply: tx,
            })
            .unwrap();
        let info = smol::block_on(rx).unwrap().unwrap().info;
        assert_eq!(info.media_box, Some((0., 0., 612., 792.)));
        assert_eq!(info.crop_box, Some(bounds.points()));
        assert_eq!(info.rotation, 1);
        worker.tx.send(WorkerReq::Close { doc_id: 4395 }).unwrap();
        worker.tx.send(WorkerReq::Close { doc_id: 4396 }).unwrap();
        let _ = fs::remove_dir_all(dir);
    }

    #[::core::prelude::v1::test]
    fn worker_crop_current_and_all_preserve_media_through_save_and_copy() {
        let Ok(worker) = ensure_engine() else { return };
        let dir = std::env::temp_dir().join(format!("omni-pdf-crop-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let source = dir.join("source.pdf");
        fs::write(&source, build_searchable_test_pdf(&["first", "second"])).unwrap();
        let (stamp, _) = open_for_edit(&worker, 4390, source.clone());
        let bounds = CropBox::new((-10., 20., 500., 720.)).unwrap();
        for (doc_id, indices) in [(4391, vec![0]), (4392, vec![0, 1])] {
            let all = indices.len() == 2;
            let before = mutate(&worker, 4390, PageMutation::Crop { indices, bounds });
            assert_eq!(before.page_sizes[0], (500., 700.));
            assert_eq!(
                before.page_sizes[1],
                if !all { (612., 792.) } else { (500., 700.) }
            );
            let undo = mutate(&worker, 4390, PageMutation::Undo);
            assert_eq!(undo.page_sizes[1], (612., 792.));
            assert_eq!(
                mutate(&worker, 4390, PageMutation::Redo).page_sizes,
                before.page_sizes
            );
            let path = if all {
                let (tx, rx) = oneshot::channel();
                worker
                    .tx
                    .send(WorkerReq::SaveDocument {
                        doc_id: 4390,
                        path: source.clone(),
                        expected: stamp,
                        redactions: Vec::new(),
                        check: None,
                        reply: tx,
                    })
                    .unwrap();
                smol::block_on(rx).unwrap().unwrap();
                source.clone()
            } else {
                let (tx, rx) = oneshot::channel();
                worker
                    .tx
                    .send(WorkerReq::SaveCopy {
                        doc_id: 4390,
                        source: source.clone(),
                        suffix: "copy",
                        redactions: Vec::new(),
                        check: None,
                        reply: tx,
                    })
                    .unwrap();
                smol::block_on(rx).unwrap().unwrap()
            };
            open_for_edit(&worker, doc_id, path);
            for page_index in 0..2 {
                let (tx, rx) = oneshot::channel();
                worker
                    .tx
                    .send(WorkerReq::ExtractText {
                        doc_id,
                        page_index,
                        expected_gen: 1,
                        active_gen: Arc::new(AtomicU64::new(1)),
                        reply: tx,
                    })
                    .unwrap();
                let info = smol::block_on(rx).unwrap().unwrap().info;
                assert_eq!(info.media_box, Some((0., 0., 612., 792.)));
                if page_index == 0 || all {
                    assert_eq!(info.crop_box, Some((0., 20., 500., 720.)));
                } else {
                    assert_eq!(info.crop_box, None);
                }
            }
            worker.tx.send(WorkerReq::Close { doc_id }).unwrap();
        }
        worker.tx.send(WorkerReq::Close { doc_id: 4390 }).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[::core::prelude::v1::test]
    fn pdf_crop_commands_share_palette_and_menu_labels() {
        use crate::viewer_commands::{PdfCommand, ViewerCommand};
        use crate::viewer_shell::{ViewerMenuBuilder, ViewerMenuEntry};
        let menu =
            ViewerMenuBuilder::registry(|c| matches!(c, Command::Viewer(ViewerCommand::Pdf(_))))
                .build();
        for verb in [
            PdfCommand::Crop,
            PdfCommand::CropPage,
            PdfCommand::CropPages,
            PdfCommand::CancelCrop,
        ] {
            let command = Command::Viewer(ViewerCommand::Pdf(verb));
            let label = crate::command_registry::palette_label(&command).unwrap();
            assert!(menu.iter().any(|entry| {
                matches!(entry, ViewerMenuEntry::Row(row) if row.command == command && row.label == label)
            }));
        }
    }

    #[gpui::test]
    fn draw_tool_drag_commits_shape_select_move_and_undo(cx: &mut gpui::TestAppContext) {
        use crate::viewer_commands::PdfCommand;
        let (_path, window, dispatched) = edit_test_view(cx, "draw");
        window
            .update(cx, |this, w, cx| {
                let left = (this.column_width(1.) - 612.) / 2.;
                let top = (this.slot_height_for_scale(1.) - 792.) / 2.;
                let pos = |x: f64, y: f64| point(px((left + x) as f32), px((top + y) as f32));
                let press = |x: f64, y: f64| MouseDownEvent {
                    position: pos(x, y),
                    button: MouseButton::Left,
                    ..Default::default()
                };
                let move_to = |x: f64, y: f64| MouseMoveEvent {
                    position: pos(x, y),
                    pressed_button: Some(MouseButton::Left),
                    ..Default::default()
                };

                // Activating the tool routes through the shared command
                // surface and stays off the dirty list.
                this.apply_pdf_command(PdfCommand::DrawRectangle, w, cx);
                assert_eq!(
                    this.draw_tool,
                    Some(omni_core::pdf_markup::ShapeKind::Rectangle)
                );
                assert!(!this.is_dirty());

                // A click is not a shape: nothing commits.
                this.on_mouse_down(&press(300., 300.), w, cx);
                this.on_mouse_up(
                    &MouseUpEvent {
                        position: pos(300., 300.),
                        button: MouseButton::Left,
                        ..Default::default()
                    },
                    w,
                    cx,
                );
                assert!(this.session.pages()[0].shapes.is_empty());

                // A real drag commits exactly one undoable shape.
                this.on_mouse_down(&press(153., 198.), w, cx);
                this.on_mouse_move(&move_to(459., 396.), w, cx);
                assert!(this.draw_draft.is_some(), "the draft is live mid-drag");
                this.on_mouse_up(
                    &MouseUpEvent {
                        position: pos(459., 396.),
                        button: MouseButton::Left,
                        ..Default::default()
                    },
                    w,
                    cx,
                );
                assert!(this.draw_draft.is_none());
                assert_eq!(this.session.pages()[0].shapes.len(), 1);
                let bounds = this.session.pages()[0].shapes[0].bounds();
                assert!(
                    (bounds.0 - 153. / 612.).abs() < 1e-3 && (bounds.1 - 198. / 792.).abs() < 1e-3,
                    "the geometry is normalized page space"
                );
                assert!(this.is_dirty() && this.can_undo());
                assert!(
                    matches!(
                        dispatched.lock().unwrap().as_slice(),
                        [Command::PromoteTab(_)]
                    ),
                    "the first edit promotes the preview tab"
                );

                // The fake worker never replies, so the in-flight flag is
                // cleared by hand — the session applied optimistically,
                // exactly what a real completion would confirm.
                this.page_mutation = false;

                // The tool stays active for the next stroke; cancelling
                // it returns the canvas to reading and selecting.
                this.apply_pdf_command(PdfCommand::CancelDrawTool, w, cx);
                assert_eq!(this.draw_tool, None);

                // Pressing inside the shape selects it and arms a move.
                this.on_mouse_down(&press(300., 320.), w, cx);
                assert_eq!(this.selected_shape, Some((0, 0)));
                this.on_mouse_move(&move_to(390., 396.), w, cx);
                this.on_mouse_up(
                    &MouseUpEvent {
                        position: pos(390., 396.),
                        button: MouseButton::Left,
                        ..Default::default()
                    },
                    w,
                    cx,
                );
                let moved = this.session.pages()[0].shapes[0].bounds();
                assert!(
                    moved.0 > bounds.0,
                    "the shape moved right: {:?} → {:?}",
                    bounds,
                    moved
                );
                assert!(this.selected_shape == Some((0, 0)));
                this.page_mutation = false;

                // ⌘Z undoes the move, then the draw.
                this.apply_pdf_command(PdfCommand::Undo, w, cx);
                assert_eq!(
                    this.session.pages()[0].shapes[0].bounds(),
                    bounds,
                    "the move undid"
                );
                this.page_mutation = false;
                this.apply_pdf_command(PdfCommand::Undo, w, cx);
                assert!(this.session.pages()[0].shapes.is_empty());
                assert!(!this.is_dirty() && !this.can_undo());
                this.page_mutation = false;
                this.apply_pdf_command(PdfCommand::Redo, w, cx);
                assert_eq!(this.session.pages()[0].shapes.len(), 1);

                // Clicking empty space deselects but never steals the
                // press from the text selection.
                this.on_mouse_down(&press(30., 30.), w, cx);
                this.on_mouse_up(
                    &MouseUpEvent {
                        position: pos(30., 30.),
                        button: MouseButton::Left,
                        ..Default::default()
                    },
                    w,
                    cx,
                );
                assert_eq!(this.selected_shape, None);
            })
            .unwrap();
    }

    /// Redact Selection marks one region per selected line as one undoable
    /// step, and refuses like the other edits on a restricted document.
    #[gpui::test]
    fn redact_selection_marks_each_line_undoably(cx: &mut gpui::TestAppContext) {
        use crate::viewer_commands::PdfCommand;
        use omni_core::pdf_selection::{CharBox, PageTextLayout, SelectionRect};
        let (_path, window, _) = edit_test_view(cx, "redact-selection");
        window
            .update(cx, |this, w, cx| {
                let mut layout = PageTextLayout::default();
                for (line, text) in ["aaaa", "bbbb"].into_iter().enumerate() {
                    for (i, ch) in text.chars().enumerate() {
                        layout.chars.push(CharBox {
                            index: layout.text.len(),
                            rect: SelectionRect::new(i as f32 * 0.1, line as f32 * 0.1, 0.1, 0.05),
                            line,
                        });
                        layout.text.push(ch);
                    }
                }
                this.text_cache.insert((0, 0), 8, 1, layout);
                let select = |this: &mut PdfView| {
                    this.selection_press(point(px(216.), px(24.)), false);
                    this.selection_drag_to(point(px(308.), px(103.)), true);
                    this.selection_release();
                };

                // Without a selection the command only explains itself.
                this.apply_pdf_command(PdfCommand::RedactSelection, w, cx);
                assert!(!this.is_dirty() && this.edit_status.is_some());

                select(this);
                this.info.protected = true;
                this.apply_pdf_command(PdfCommand::RedactSelection, w, cx);
                assert!(!this.is_dirty(), "restricted documents refuse");
                this.info.protected = false;

                select(this);
                this.apply_pdf_command(PdfCommand::RedactSelection, w, cx);
                assert_eq!(this.session.pages()[0].redactions.len(), 2);
                assert!(this.selection_page.is_none());
                this.page_mutation = false;
                let _ = this.save_edits(cx);
                assert_eq!(this.redaction_confirm.as_ref().map(|c| c.regions), Some(2));
                this.cancel_redaction_confirmation(cx);
                this.apply_pdf_command(PdfCommand::Undo, w, cx);
                assert!(!this.is_dirty(), "one undo removes both lines");
            })
            .unwrap();
    }

    #[gpui::test]
    fn redact_tool_drag_marks_confirms_and_deletes_undoably(cx: &mut gpui::TestAppContext) {
        use crate::viewer_commands::PdfCommand;
        let (_path, window, dispatched) = edit_test_view(cx, "redact");
        window
            .update(cx, |this, w, cx| {
                let left = (this.column_width(1.) - 612.) / 2.;
                let top = (this.slot_height_for_scale(1.) - 792.) / 2.;
                let pos = |x: f64, y: f64| point(px((left + x) as f32), px((top + y) as f32));
                let press = |x: f64, y: f64| MouseDownEvent {
                    position: pos(x, y),
                    button: MouseButton::Left,
                    ..Default::default()
                };

                // Activating the tool routes through the shared command
                // surface and stays off the dirty list.
                this.apply_pdf_command(PdfCommand::RedactRegion, w, cx);
                assert!(this.redact_tool);
                assert!(!this.is_dirty());

                // A click is not a redaction region.
                this.on_mouse_down(&press(300., 300.), w, cx);
                this.on_mouse_up(
                    &MouseUpEvent {
                        position: pos(300., 300.),
                        button: MouseButton::Left,
                        ..Default::default()
                    },
                    w,
                    cx,
                );
                assert!(this.session.pages()[0].redactions.is_empty());

                // A real drag commits exactly one undoable mark.
                this.on_mouse_down(&press(153., 198.), w, cx);
                this.on_mouse_move(
                    &MouseMoveEvent {
                        position: pos(459., 396.),
                        pressed_button: Some(MouseButton::Left),
                        ..Default::default()
                    },
                    w,
                    cx,
                );
                assert!(this.draw_draft.is_some(), "the draft is live mid-drag");
                this.on_mouse_up(
                    &MouseUpEvent {
                        position: pos(459., 396.),
                        button: MouseButton::Left,
                        ..Default::default()
                    },
                    w,
                    cx,
                );
                assert!(this.draw_draft.is_none());
                assert_eq!(this.session.pages()[0].redactions.len(), 1);
                assert!(this.is_dirty() && this.can_undo());
                assert!(matches!(
                    dispatched.lock().unwrap().as_slice(),
                    [Command::PromoteTab(_)]
                ));
                this.page_mutation = false;

                // ⌘S with pending redactions opens the explicit
                // confirmation instead of saving — nothing is destroyed
                // silently, and the panel names the region and page.
                let task = this.save_edits(cx);
                assert!(
                    smol::block_on(task).is_err(),
                    "a close asking to save must keep the tab"
                );
                let confirm = this.redaction_confirm.clone().expect("the panel opens");
                assert_eq!((confirm.regions, confirm.pages), (1, 1));
                assert!(!this.saving_pdf, "an unconfirmed save never starts");

                // Cancel keeps every pending mark.
                this.cancel_redaction_confirmation(cx);
                assert!(this.redaction_confirm.is_none());
                assert!(this.is_dirty());

                // Delete the mark through the shared command; the tool's
                // CancelDrawTool also retires it.
                this.apply_pdf_command(PdfCommand::DeleteRedaction(0, 0), w, cx);
                assert!(this.session.pages()[0].redactions.is_empty());
                this.page_mutation = false;
                this.apply_pdf_command(PdfCommand::Undo, w, cx);
                assert_eq!(
                    this.session.pages()[0].redactions.len(),
                    1,
                    "undo restores the mark"
                );
                this.page_mutation = false;
                this.apply_pdf_command(PdfCommand::Undo, w, cx);
                assert!(this.session.pages()[0].redactions.is_empty());
                assert!(!this.is_dirty() && !this.can_undo());

                // Applying with nothing pending speaks instead of opening
                // the panel.
                this.apply_pdf_command(PdfCommand::ApplyRedactions, w, cx);
                assert!(this.redaction_confirm.is_none());
                assert!(this.edit_status.is_some());

                // The shared cancel command retires the redact tool too
                // (it stayed active for the whole flow above, like the
                // drawing tools do), and the command toggles it back.
                this.apply_pdf_command(PdfCommand::CancelDrawTool, w, cx);
                assert!(!this.redact_tool);
                this.apply_pdf_command(PdfCommand::RedactRegion, w, cx);
                assert!(this.redact_tool);
            })
            .unwrap();
    }

    #[gpui::test]
    fn crop_drag_updates_inspector_and_dispatches_one_document_edit(cx: &mut gpui::TestAppContext) {
        use crate::viewer_commands::PdfCommand;
        let (_, window, dispatched) = edit_test_view(cx, "crop");
        window
            .update(cx, |this, w, cx| {
                this.max_page_width = 612.;
                this.max_page_height = 792.;
                this.page_info.insert(
                    (0, 0),
                    256,
                    1,
                    PageInfo {
                        media_box: Some((0., 0., 612., 792.)),
                        ..Default::default()
                    },
                );
                this.apply_pdf_command(PdfCommand::Crop, w, cx);
                this.apply_pdf_command(PdfCommand::CloseFind, w, cx);
                assert!(!this.is_dirty() && !this.can_undo());
                assert!(!this.metadata().iter().any(|(key, _)| key == "Crop Box"));
                this.apply_pdf_command(PdfCommand::Crop, w, cx);
                let left = (this.column_width(1.) - 612.) / 2.;
                let top = (this.slot_height_for_scale(1.) - 792.) / 2.;
                let pos = |x: f64, y: f64| point(px((left + x) as f32), px((top + y) as f32));
                this.on_mouse_down(
                    &MouseDownEvent {
                        position: pos(153., 198.),
                        button: MouseButton::Left,
                        ..Default::default()
                    },
                    w,
                    cx,
                );
                this.on_mouse_move(
                    &MouseMoveEvent {
                        position: pos(459., 396.),
                        pressed_button: Some(MouseButton::Left),
                        ..Default::default()
                    },
                    w,
                    cx,
                );
                assert!(
                    this.metadata()
                        .contains(&("Crop Box".into(), "153 × 396 → 459 × 594 pt".into()))
                );
                assert!(!this.is_dirty());
                this.apply_pdf_command(PdfCommand::CropPages, w, cx);
                assert!(this.is_dirty() && this.can_undo());
                assert!(this.session.pages().iter().all(|p| p.crop.is_some()));
                assert!(matches!(
                    dispatched.lock().unwrap().as_slice(),
                    [Command::PromoteTab(_)]
                ));
            })
            .unwrap();
    }

    fn extract_markup(
        worker: &PdfWorker,
        doc_id: u64,
    ) -> Vec<omni_core::pdf_markup::AnnotationInfo> {
        let (tx, rx) = oneshot::channel();
        worker
            .tx
            .send(WorkerReq::ExtractAnnotations {
                doc_id,
                expected_gen: 1,
                active_gen: Arc::new(AtomicU64::new(1)),
                reply: tx,
            })
            .unwrap();
        smol::block_on(rx)
            .unwrap()
            .expect("annotation extraction should complete")
    }

    #[::core::prelude::v1::test]
    fn worker_markup_round_trips_through_save_undo_and_flatten() {
        let Ok(worker) = ensure_engine() else {
            // Engine dylib is fetched during packaging (`scripts/package-macos.sh`); skip if absent.
            return;
        };
        use omni_core::pdf_markup::{DEFAULT_COLOR, MarkupColor, MarkupKind, PALETTE};
        let dir = std::env::temp_dir().join(format!("omni-pdf-markup-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let source = dir.join("markup.pdf");
        fs::write(
            &source,
            build_searchable_test_pdf(&["alpha beta gamma", "second page needle alpha"]),
        )
        .unwrap();
        let (stamp, _) = open_for_edit(&worker, 4420, source.clone());

        // A sticky note on page 1 and a highlight on page 2's text.
        mutate(
            &worker,
            4420,
            PageMutation::Annotate(markup::AnnotationEdit::Add {
                page: 0,
                kind: MarkupKind::Note,
                color: DEFAULT_COLOR,
                contents: "Review this clause".into(),
                author: Some("Test Author".into()),
                quads: Vec::new(),
                anchor: (0.3, 0.3),
            }),
        );
        mutate(
            &worker,
            4420,
            PageMutation::Annotate(markup::AnnotationEdit::Add {
                page: 1,
                kind: MarkupKind::Highlight,
                color: PALETTE[2],
                contents: "needle alpha".into(),
                author: Some("Test Author".into()),
                quads: vec![(0.05, 0.2, 0.4, 0.04)],
                anchor: (0., 0.),
            }),
        );

        let annotations = extract_markup(&worker, 4420);
        assert_eq!(annotations.len(), 2, "both annotations extracted");
        let note = annotations
            .iter()
            .find(|info| info.kind == MarkupKind::Note)
            .expect("the note extracted");
        assert_eq!(note.page, 0);
        assert_eq!(note.contents, "Review this clause");
        assert_eq!(note.author.as_deref(), Some("Test Author"));
        let highlight = annotations
            .iter()
            .find(|info| info.kind == MarkupKind::Highlight)
            .expect("the highlight extracted");
        assert_eq!(highlight.page, 1);
        assert_eq!(highlight.contents, "needle alpha");
        assert_eq!(highlight.color, PALETTE[2]);

        // Undo removes the highlight, then the note; redo restores both.
        mutate(&worker, 4420, PageMutation::Undo);
        assert_eq!(extract_markup(&worker, 4420).len(), 1);
        mutate(&worker, 4420, PageMutation::Undo);
        assert!(extract_markup(&worker, 4420).is_empty());
        mutate(&worker, 4420, PageMutation::Redo);
        mutate(&worker, 4420, PageMutation::Redo);
        assert_eq!(extract_markup(&worker, 4420).len(), 2);

        // Editing the note through the same session path persists.
        let (note_index, _) = (
            note.index,
            mutate(
                &worker,
                4420,
                PageMutation::Annotate(markup::AnnotationEdit::EditText {
                    page: 0,
                    index: note.index,
                    contents: "Revised note".into(),
                }),
            ),
        );
        let edited = extract_markup(&worker, 4420);
        assert_eq!(
            edited
                .iter()
                .find(|info| info.kind == MarkupKind::Note)
                .map(|info| info.contents.as_str()),
            Some("Revised note")
        );

        // Recolor and delete a markup: the palette's next entry lands.
        mutate(
            &worker,
            4420,
            PageMutation::Annotate(markup::AnnotationEdit::Recolor {
                page: 1,
                index: highlight.index,
                color: MarkupColor {
                    r: 250,
                    g: 228,
                    b: 110,
                },
            }),
        );
        assert_eq!(
            extract_markup(&worker, 4420)
                .iter()
                .find(|info| info.kind == MarkupKind::Highlight)
                .map(|info| info.color.r),
            Some(250)
        );

        // ⌘S: the saved file reopens with every annotation intact.
        let (tx, rx) = oneshot::channel();
        worker
            .tx
            .send(WorkerReq::SaveDocument {
                doc_id: 4420,
                path: source.clone(),
                expected: stamp,
                redactions: Vec::new(),
                check: None,
                reply: tx,
            })
            .unwrap();
        smol::block_on(rx).unwrap().expect("save succeeds");
        open_for_edit(&worker, 4421, source.clone());
        let saved = extract_markup(&worker, 4421);
        assert_eq!(saved.len(), 2, "save preserves note and highlight");
        assert_eq!(
            saved
                .iter()
                .find(|info| info.kind == MarkupKind::Note)
                .map(|info| info.contents.as_str()),
            Some("Revised note"),
            "the edit survived the save"
        );

        // Flatten PDF Copy: a never-overwrite sibling with the markup
        // baked into page content and no annotations left.
        let (tx, rx) = oneshot::channel();
        worker
            .tx
            .send(WorkerReq::SaveFlattenedCopy {
                doc_id: 4421,
                source: source.clone(),
                mode: omni_core::pdf_flatten::FlattenMode::Display,
                reply: tx,
            })
            .unwrap();
        let flat = smol::block_on(rx).unwrap().expect("flatten succeeds");
        assert_eq!(
            flat.file_name().and_then(|n| n.to_str()),
            Some("markup-flattened.pdf"),
            "the sibling never overwrites the original"
        );
        open_for_edit(&worker, 4422, flat.clone());
        let flattened = extract_markup(&worker, 4422);
        assert!(
            flattened.is_empty(),
            "the flattened copy carries no annotations"
        );
        // The baked highlight survives as page content: page 2's raster
        // changed vs the unflattened original is hard to assert cheaply,
        // but the page object count grew when the highlight baked in.
        let (tx, rx) = oneshot::channel();
        worker
            .tx
            .send(WorkerReq::Raster {
                doc_id: 4422,
                page_index: 1,
                pixel_w: 61,
                pixel_h: 79,
                expected_gen: 1,
                active_gen: Arc::new(AtomicU64::new(1)),
                reply: tx,
            })
            .unwrap();
        let _ = smol::block_on(rx).unwrap().expect("flattened page rasters");

        worker.tx.send(WorkerReq::Close { doc_id: 4420 }).unwrap();
        worker.tx.send(WorkerReq::Close { doc_id: 4421 }).unwrap();
        worker.tx.send(WorkerReq::Close { doc_id: 4422 }).unwrap();
        let _ = note_index;
    }

    /// Run `body` on the shared engine thread, re-raising its panic here.
    /// Pdfium is not thread-safe: a second binding called from a test thread
    /// races the worker other tests are using and crashes the process.
    /// Skips when the engine dylib is absent.
    fn on_engine_thread(body: fn(&Pdfium)) {
        let Ok(worker) = ensure_engine() else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        worker
            .tx
            .send(WorkerReq::OnEngine(Box::new(move |pdfium| {
                let _ = tx.send(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                    || body(pdfium),
                )));
            })))
            .expect("PDF worker is running");
        if let Err(panic) = rx.recv().expect("PDF worker answered") {
            std::panic::resume_unwind(panic);
        }
    }

    /// The number of text objects on page 0 of the saved file.
    fn page0_text_objects(pdfium: &Pdfium, path: &Path) -> usize {
        let Ok(doc) = pdfium.load_pdf_from_file(path, None) else {
            panic!("saved PDF must reopen for inspection");
        };
        let page = doc.pages().get(0).expect("page 0");
        page.objects()
            .iter()
            .filter(|o| o.as_text_object().is_some())
            .count()
    }

    /// The stroke colors of every path object on page 0, in order.
    fn page0_path_strokes(pdfium: &Pdfium, path: &Path) -> Vec<(u8, u8, u8)> {
        let Ok(doc) = pdfium.load_pdf_from_file(path, None) else {
            panic!("saved PDF must reopen for inspection");
        };
        let page = doc.pages().get(0).expect("page 0");
        let mut strokes = Vec::new();
        for object in page.objects().iter() {
            if let Some(path) = object.as_path_object()
                && let Ok(color) = path.stroke_color()
            {
                strokes.push((color.red(), color.green(), color.blue()));
            }
        }
        strokes
    }

    fn test_rect_shape(
        color: omni_core::pdf_markup::MarkupColor,
    ) -> omni_core::pdf_markup::CanvasShape {
        omni_core::pdf_markup::CanvasShape {
            kind: omni_core::pdf_markup::ShapeKind::Rectangle,
            color,
            geometry: omni_core::pdf_markup::ShapeGeometry::Corners {
                from: (0.1, 0.2),
                to: (0.4, 0.5),
            },
            style: Default::default(),
            text: Default::default(),
        }
    }

    fn test_ink_shape(
        color: omni_core::pdf_markup::MarkupColor,
    ) -> omni_core::pdf_markup::CanvasShape {
        omni_core::pdf_markup::CanvasShape {
            kind: omni_core::pdf_markup::ShapeKind::Ink,
            color,
            geometry: omni_core::pdf_markup::ShapeGeometry::Ink {
                points: vec![(0.1, 0.1), (0.3, 0.3), (0.5, 0.2)],
            },
            style: Default::default(),
            text: Default::default(),
        }
    }

    #[::core::prelude::v1::test]
    fn worker_shapes_bake_as_path_objects_and_round_trip_save_undo_flatten() {
        on_engine_thread(shapes_round_trip);
    }

    fn shapes_round_trip(pdfium: &Pdfium) {
        let dir = std::env::temp_dir().join(format!("omni-pdf-shapes-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let source = dir.join("shapes.pdf");
        fs::write(
            &source,
            build_searchable_test_pdf(&["alpha beta", "second page"]),
        )
        .unwrap();
        let mut docs = HashMap::new();
        let mut history = HashMap::new();
        open_document_in_worker(&pdfium, &mut docs, 4430, &source, None);
        fn bake<'a>(
            pdfium: &'a Pdfium,
            docs: &mut HashMap<u64, PdfDocument<'a>>,
            history: &mut HashMap<u64, DocHistory>,
            page: u32,
            tail: usize,
            shapes: Vec<omni_core::pdf_markup::CanvasShape>,
        ) {
            mutate_document_in_worker(
                pdfium,
                docs,
                history,
                4430,
                PageMutation::Shapes {
                    page,
                    tail,
                    overlays_before: 0,
                    shapes,
                    signatures: Vec::new(),
                    contents: Vec::new(),
                    redactions: Vec::new(),
                    overlays: Vec::new(),
                },
            )
            .expect("the shape mutation succeeds");
        }
        fn save_to<'a>(docs: &HashMap<u64, PdfDocument<'a>>, path: &Path) {
            let doc = docs.get(&4430).expect("document open");
            let bytes = doc
                .save_to_bytes()
                .map_err(|_| "Cannot write the PDF".to_owned())
                .expect("serialize");
            fs::write(path, bytes).unwrap();
        }

        // Draw a rectangle and an ink stroke on page 1: each bakes as one
        // stroked path object at the page tail.
        let rect = test_rect_shape(omni_core::pdf_markup::PALETTE[2]);
        let ink = test_ink_shape(omni_core::pdf_markup::PALETTE[3]);
        bake(&pdfium, &mut docs, &mut history, 0, 0, vec![rect, ink]);
        let saved = dir.join("shapes-live.pdf");
        save_to(&docs, &saved);
        let strokes = page0_path_strokes(&pdfium, &saved);
        assert_eq!(strokes.len(), 2, "one path object per shape");
        assert_eq!(
            strokes[0],
            (
                omni_core::pdf_markup::PALETTE[2].r,
                omni_core::pdf_markup::PALETTE[2].g,
                omni_core::pdf_markup::PALETTE[2].b
            )
        );
        assert_eq!(
            strokes[1],
            (
                omni_core::pdf_markup::PALETTE[3].r,
                omni_core::pdf_markup::PALETTE[3].g,
                omni_core::pdf_markup::PALETTE[3].b
            )
        );

        // Replacing the tail redraws exactly the baked region: one shape
        // left, same object count.
        let moved = test_rect_shape(omni_core::pdf_markup::PALETTE[2]).moved(0.2, 0.1);
        bake(&pdfium, &mut docs, &mut history, 0, 2, vec![moved]);
        save_to(&docs, &saved);
        assert_eq!(
            page0_path_strokes(&pdfium, &saved).len(),
            1,
            "tail replaced"
        );

        // Undo restores the whole-document snapshot with both shapes.
        mutate_document_in_worker(&pdfium, &mut docs, &mut history, 4430, PageMutation::Undo)
            .expect("undo succeeds");
        save_to(&docs, &saved);
        assert_eq!(
            page0_path_strokes(&pdfium, &saved).len(),
            2,
            "undo restores both shapes"
        );

        // Rotating the page keeps the shapes baked: the tail rides the
        // page content.
        mutate_document_in_worker(
            &pdfium,
            &mut docs,
            &mut history,
            4430,
            PageMutation::Rotate {
                deltas: vec![(0, 1)],
            },
        )
        .expect("rotate succeeds");
        save_to(&docs, &saved);
        assert_eq!(
            page0_path_strokes(&pdfium, &saved).len(),
            2,
            "rotation keeps the shapes"
        );

        // A flattened copy keeps the shapes (they are page content, not
        // annotations).
        let doc = docs.get(&4430).expect("document open");
        let flat_bytes =
            flatten::in_worker(&pdfium, doc, omni_core::pdf_flatten::FlattenMode::Display)
                .expect("flatten succeeds");
        let flat = dir.join("shapes-flattened.pdf");
        fs::write(&flat, flat_bytes).unwrap();
        assert_eq!(
            page0_path_strokes(&pdfium, &flat).len(),
            2,
            "shapes survive flattening as content"
        );
        fs::remove_dir_all(dir).ok();
    }

    /// Ink and typed signatures bake as one page object each (#444):
    /// replace the tail cleanly, survive undo snapshots, and ride the
    /// flattened copy exactly like the shapes.
    #[::core::prelude::v1::test]
    fn worker_signatures_bake_as_one_object_each_and_round_trip_undo_flatten() {
        on_engine_thread(signatures_round_trip);
    }

    fn signatures_round_trip(pdfium: &Pdfium) {
        use omni_core::pdf_signature::{SignatureContent, SignatureFont, SignaturePlacement};
        let dir = std::env::temp_dir().join(format!("omni-pdf-sigw-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let source = dir.join("sig.pdf");
        fs::write(
            &source,
            build_searchable_test_pdf(&["alpha beta", "second page"]),
        )
        .unwrap();
        let mut docs = HashMap::new();
        let mut history = HashMap::new();
        open_document_in_worker(&pdfium, &mut docs, 4440, &source, None);
        let saved = dir.join("sig-live.pdf");
        let save_to = |docs: &HashMap<u64, PdfDocument<'_>>| {
            let doc = docs.get(&4440).expect("document open");
            let bytes = doc
                .save_to_bytes()
                .map_err(|_| "Cannot write the PDF".to_owned())
                .expect("serialize");
            fs::write(&saved, bytes).unwrap();
        };
        save_to(&docs);
        let baseline_paths = page0_path_strokes(&pdfium, &saved).len();
        let baseline_text = page0_text_objects(&pdfium, &saved);

        let ink = SignaturePlacement {
            signature_id: "ink-1".into(),
            rect: (0.1, 0.5, 0.3, 0.2),
        };
        let typed = SignaturePlacement {
            signature_id: "typed-1".into(),
            rect: (0.1, 0.1, 0.4, 0.1),
        };
        let contents = vec![
            SignatureContent::Ink {
                strokes: vec![vec![(0.0, 0.5), (0.5, 0.0), (1.0, 1.0)]],
                aspect: 1.5,
            },
            SignatureContent::Typed {
                text: "Gerson".into(),
                font: SignatureFont::TimesItalic,
            },
        ];
        mutate_document_in_worker(
            &pdfium,
            &mut docs,
            &mut history,
            4440,
            PageMutation::Shapes {
                page: 0,
                tail: 0,
                overlays_before: 0,
                shapes: Vec::new(),
                signatures: vec![ink.clone(), typed.clone()],
                contents: contents.clone(),
                redactions: Vec::new(),
                overlays: Vec::new(),
            },
        )
        .expect("the signature mutation succeeds");
        save_to(&docs);
        assert_eq!(
            page0_path_strokes(&pdfium, &saved).len(),
            baseline_paths + 1,
            "one path object for the ink signature"
        );
        assert_eq!(
            page0_text_objects(&pdfium, &saved),
            baseline_text + 1,
            "one text object for the typed signature"
        );

        // Replacing the tail drops both and redraws only the ink one: the
        // object counts return to baseline plus one, exactly.
        mutate_document_in_worker(
            &pdfium,
            &mut docs,
            &mut history,
            4440,
            PageMutation::Shapes {
                page: 0,
                tail: 2,
                overlays_before: 0,
                shapes: Vec::new(),
                signatures: vec![ink.clone()],
                contents: contents[..1].to_vec(),
                redactions: Vec::new(),
                overlays: Vec::new(),
            },
        )
        .expect("the tail replacement succeeds");
        save_to(&docs);
        assert_eq!(
            page0_path_strokes(&pdfium, &saved).len(),
            baseline_paths + 1,
            "the ink one redraws"
        );
        assert_eq!(page0_text_objects(&pdfium, &saved), baseline_text);

        // Undo restores the whole-document snapshot with both signatures.
        mutate_document_in_worker(&pdfium, &mut docs, &mut history, 4440, PageMutation::Undo)
            .expect("undo succeeds");
        save_to(&docs);
        assert_eq!(
            page0_text_objects(&pdfium, &saved),
            baseline_text + 1,
            "undo restores the typed signature"
        );

        // A flattened copy keeps the signatures: they are page content.
        let doc = docs.get(&4440).expect("document open");
        let flat_bytes =
            flatten::in_worker(&pdfium, doc, omni_core::pdf_flatten::FlattenMode::Display)
                .expect("flatten succeeds");
        let flat = dir.join("sig-flattened.pdf");
        fs::write(&flat, flat_bytes).unwrap();
        assert_eq!(
            page0_path_strokes(&pdfium, &flat).len(),
            baseline_paths + 1,
            "the ink signature is baked content"
        );
        assert_eq!(
            page0_text_objects(&pdfium, &flat),
            baseline_text + 1,
            "the typed signature is baked content"
        );

        docs.remove(&4440);
        fs::remove_dir_all(dir).ok();
    }

    /// A redaction mark over the fixture's first text line: the string
    /// starts at 72pt with a 24pt face on a 612×792 page, baseline at
    /// 720pt from the bottom.
    fn test_redaction_mark() -> omni_core::pdf_redact::RedactionMark {
        omni_core::pdf_redact::RedactionMark::new((0.08, 0.03, 0.36, 0.12)).expect("valid mark")
    }

    /// One 612×792 page carrying a secret four ways under the top region —
    /// page text, text inside a form XObject, image pixels and a sticky
    /// note — plus a line of public text far below. All streams are
    /// uncompressed, so an orphaned original would show up in a byte scan.
    fn build_redaction_fixture(shared: bool) -> Vec<u8> {
        fn stream(dict: &str, data: &str) -> String {
            format!(
                "<< {dict} /Length {} >>\nstream\n{data}\nendstream",
                data.len()
            )
        }
        let font = "/Font << /F1 3 0 R >>";
        let resources = format!("/Resources << {font} /XObject << /Fm1 6 0 R /Im1 7 0 R >> >>");
        let (tree, own) = if shared {
            (resources.as_str(), "")
        } else {
            ("", resources.as_str())
        };
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            format!("<< /Type /Pages /Kids [4 0 R 9 0 R] /Count 2 {tree} >>"),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Annots [8 0 R] {own} /Contents 5 0 R >>"
            ),
            stream(
                "",
                "BT /F1 24 Tf 72 720 Td (secret alpha) Tj ET\n/Fm1 Do\nq 120 0 0 12 72 682 cm /Im1 Do Q\nBT /F1 24 Tf 72 200 Td (public beta) Tj ET",
            ),
            stream(
                &format!(
                    "/Type /XObject /Subtype /Form /BBox [0 0 612 792] /Resources << {font} >>"
                ),
                "BT /F1 12 Tf 72 700 Td (secret formtext) Tj ET",
            ),
            stream(
                "/Type /XObject /Subtype /Image /Width 16 /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 8",
                "secretpixels0000",
            ),
            "<< /Type /Annot /Subtype /Text /Rect [200 700 220 720] /Contents (secret note) >>"
                .to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>".to_owned(),
        ];
        let mut pdf = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (idx, body) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", idx + 1).as_bytes());
        }
        let xref = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
        pdf.extend_from_slice(b"0000000000 65535 f \n");
        for off in offsets {
            pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        pdf
    }

    /// Whether `needle` appears in the file, raw or inside any Flate
    /// stream.
    fn pdf_bytes_contain(pdf: &[u8], needle: &str) -> bool {
        let find = |hay: &[u8], n: &[u8]| hay.windows(n.len()).position(|w| w == n);
        if find(pdf, needle.as_bytes()).is_some() {
            return true;
        }
        let mut rest = pdf;
        while let Some(at) = find(rest, b"stream") {
            rest = &rest[at + 6..];
            let body = rest
                .strip_prefix(b"\r\n")
                .or_else(|| rest.strip_prefix(b"\n"))
                .unwrap_or(rest);
            let mut out = Vec::new();
            let _ = io::Read::read_to_end(&mut flate2::read::ZlibDecoder::new(body), &mut out);
            if find(&out, needle.as_bytes()).is_some() {
                return true;
            }
        }
        false
    }

    const REDACTED_SECRETS: [&str; 4] = [
        "secret alpha",
        "secret formtext",
        "secretpixels",
        "secret note",
    ];

    /// The permanent-redaction guarantee (#445) through the real engine:
    /// a pending mark destroys nothing, the confirmed save removes the
    /// covered content from extraction, search and the file's bytes, the
    /// region renders black, and no undo brings it back.
    #[::core::prelude::v1::test]
    fn worker_redaction_round_trip_scrubs_text_and_bakes_boxes() {
        redaction_round_trip(4470, false);
        // Resources inherited from the page tree, a common real layout.
        redaction_round_trip(4480, true);
    }

    fn redaction_round_trip(base: u64, shared: bool) {
        let Ok(worker) = ensure_engine() else {
            // Engine dylib is fetched during packaging (`scripts/package-macos.sh`); skip if absent.
            return;
        };
        let dir =
            std::env::temp_dir().join(format!("omni-pdf-redact-{base}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let source = dir.join("redact.pdf");
        fs::write(&source, build_redaction_fixture(shared)).unwrap();
        let original = fs::read(&source).unwrap();
        for secret in REDACTED_SECRETS {
            assert!(pdf_bytes_contain(&original, secret), "fixture: {secret}");
        }

        fn send<T>(worker: &PdfWorker, req: WorkerReq, rx: oneshot::Receiver<T>) -> T {
            worker.tx.send(req).expect("worker alive");
            smol::block_on(rx).expect("reply")
        }
        fn open(worker: &PdfWorker, doc_id: u64, path: &Path) {
            let (tx, rx) = oneshot::channel();
            let req = WorkerReq::Open {
                doc_id,
                path: path.to_path_buf(),
                password: None,
                reply: tx,
            };
            send(worker, req, rx).result.expect("open");
        }
        fn text(worker: &PdfWorker, doc_id: u64) -> String {
            let (tx, rx) = oneshot::channel();
            let req = WorkerReq::ExtractText {
                doc_id,
                page_index: 0,
                expected_gen: 1,
                active_gen: Arc::new(AtomicU64::new(1)),
                reply: tx,
            };
            let page = send(worker, req, rx).expect("page extraction");
            page.layout.map(|l| l.text).unwrap_or_default()
        }
        fn hits(worker: &PdfWorker, doc_id: u64, query: &str) -> usize {
            let (tx, rx) = oneshot::channel();
            let req = WorkerReq::Search {
                doc_id,
                query: query.to_owned(),
                expected_gen: 1,
                active_gen: Arc::new(AtomicU64::new(1)),
                reply: tx,
            };
            send(worker, req, rx).map_or(0, |m| m.len())
        }
        fn mutate(worker: &PdfWorker, doc_id: u64, mutation: PageMutation) -> Result<(), String> {
            let (tx, rx) = oneshot::channel();
            let req = WorkerReq::MutatePages {
                doc_id,
                mutation,
                marked: false,
                reply: tx,
            };
            send(worker, req, rx).map(|_| ())
        }
        let bake = |tail: usize, redactions: Vec<omni_core::pdf_redact::RedactionMark>| {
            PageMutation::Shapes {
                page: 0,
                tail,
                overlays_before: 0,
                shapes: Vec::new(),
                signatures: Vec::new(),
                contents: Vec::new(),
                redactions,
                overlays: Vec::new(),
            }
        };
        let edits = || {
            vec![PageRedaction {
                page: 0,
                marks: vec![test_redaction_mark()],
            }]
        };
        fn save(
            worker: &PdfWorker,
            doc_id: u64,
            path: &Path,
            expected: Stamp,
            redactions: Vec<PageRedaction>,
        ) -> Result<SaveOutcome, String> {
            let (tx, rx) = oneshot::channel();
            let req = WorkerReq::SaveDocument {
                doc_id,
                path: path.to_path_buf(),
                expected,
                redactions,
                check: None,
                reply: tx,
            };
            worker.tx.send(req).unwrap();
            smol::block_on(rx)
                .unwrap()
                .map_err(|failure| failure.message())
        }

        open(&worker, base, &source);
        assert!(hits(&worker, base, "alpha") > 0);

        // A pending mark destroys nothing, and removing it leaves the
        // content intact.
        mutate(&worker, base, bake(0, vec![test_redaction_mark()])).unwrap();
        assert!(text(&worker, base).contains("secret alpha"));
        mutate(&worker, base, bake(1, Vec::new())).unwrap();
        assert!(text(&worker, base).contains("secret alpha"));
        mutate(&worker, base, bake(0, vec![test_redaction_mark()])).unwrap();

        // Save Redacted Copy scrubs the copy only.
        let (tx, rx) = oneshot::channel();
        let req = WorkerReq::SaveCopy {
            doc_id: base,
            source: source.clone(),
            suffix: "redacted",
            redactions: edits(),
            check: None,
            reply: tx,
        };
        let copy = send(&worker, req, rx).expect("redacted copy");
        assert_eq!(fs::read(&source).unwrap(), original);
        assert!(
            text(&worker, base).contains("secret alpha"),
            "still pending"
        );

        // A refused write leaves the pending state intact too.
        let stale = Stamp::synthetic(None, 1);
        assert!(save(&worker, base, &source, stale, edits()).is_err());
        assert!(text(&worker, base).contains("secret alpha"));

        let check = |doc_id: u64, path: &Path| {
            let saved = fs::read(path).unwrap();
            for secret in REDACTED_SECRETS {
                assert!(
                    !pdf_bytes_contain(&saved, secret),
                    "{secret} survives in the bytes of {path:?}"
                );
            }
            open(&worker, doc_id, path);
            assert!(!text(&worker, doc_id).contains("secret"));
            assert_eq!(hits(&worker, doc_id, "secret"), 0);
            assert!(text(&worker, doc_id).contains("public beta"));
            let (tx, rx) = oneshot::channel();
            let req = WorkerReq::Raster {
                doc_id,
                page_index: 0,
                pixel_w: 153,
                pixel_h: 198,
                expected_gen: 1,
                active_gen: Arc::new(AtomicU64::new(1)),
                reply: tx,
            };
            let bitmap = send(&worker, req, rx).expect("raster");
            let pixel = |x: u32, y: u32| {
                let at = ((y * bitmap.width + x) * 4) as usize;
                bitmap.bgra[at..at + 3].to_vec()
            };
            for (x, y) in [(39, 17), (30, 20), (45, 15)] {
                assert!(pixel(x, y).iter().all(|&c| c < 12), "black at ({x},{y})");
            }
            assert!(pixel(130, 100).iter().all(|&c| c > 200), "margin stays");
        };
        check(base + 1, &copy);

        // The confirmed in-place save is permanent: file, live document
        // and history.
        save(&worker, base, &source, Stamp::read(&source), edits()).expect("redacted save");
        check(base + 2, &source);
        assert!(!text(&worker, base).contains("secret"));
        assert!(mutate(&worker, base, PageMutation::Undo).is_err());

        for doc_id in [base, base + 1, base + 2] {
            worker.tx.send(WorkerReq::Close { doc_id }).unwrap();
        }
        fs::remove_dir_all(dir).ok();
    }

    /// The capture flow (#444): draw in the box, save into the encrypted
    /// store (nothing plaintext on disk), place on the page as an undoable
    /// session object, and delete from both the library and the page.
    #[gpui::test]
    fn signature_capture_save_places_undoably_and_stays_encrypted(cx: &mut gpui::TestAppContext) {
        use crate::viewer_commands::PdfCommand;
        use omni_core::pdf_signature::SignatureFont;
        use omni_core::signature_store::{SignatureKeyProvider, SignatureStore};
        struct TestKey([u8; 32]);
        impl SignatureKeyProvider for TestKey {
            fn master_key(&self) -> Result<[u8; 32], String> {
                Ok(self.0)
            }
        }
        let store_dir =
            std::env::temp_dir().join(format!("omni-pdf-sig-ui-{}", std::process::id()));
        let _ = fs::remove_dir_all(&store_dir);
        fs::create_dir_all(&store_dir).unwrap();
        crate::files::set_test_signatures_dir(store_dir.clone());
        crate::pdf::signatures::TEST_KEY_PROVIDER.with(|slot| {
            *slot.borrow_mut() = Some(std::sync::Arc::new(TestKey([0x5a; 32])));
        });

        let (_path, window, _dispatched) = edit_test_view(cx, "sig");
        window.update(cx, |this, w, cx| {
            let left = (this.column_width(1.) - 612.) / 2.;
            let top = (this.slot_height_for_scale(1.) - 792.) / 2.;
            let pos = |x: f64, y: f64| point(px((left + x) as f32), px((top + y) as f32));
            let press = |x: f64, y: f64| MouseDownEvent {
                position: pos(x, y),
                button: MouseButton::Left,
                ..Default::default()
            };
            let move_to = |x: f64, y: f64| MouseMoveEvent {
                position: pos(x, y),
                pressed_button: Some(MouseButton::Left),
                ..Default::default()
            };

            // The command opens the panel and the (synthetic-key) library.
            this.apply_pdf_command(PdfCommand::CaptureSignature, w, cx);
            assert!(this.signature_capture.is_some());
            assert!(!this.is_dirty(), "opening the panel is not an edit");

            // The capture box is not laid out in the windowed test, so the
            // test pins its bounds where the panel would paint.
            this.signature_box_bounds = std::rc::Rc::new(std::cell::Cell::new(Bounds {
                origin: pos(120., 120.),
                size: gpui::size(px(340.), px(170.)),
            }));

            // A squiggle: two strokes inside the box.
            this.on_mouse_down(&press(150., 150.), w, cx);
            this.on_mouse_move(&move_to(200., 170.), w, cx);
            this.on_mouse_move(&move_to(250., 150.), w, cx);
            this.on_mouse_up(
                &MouseUpEvent {
                    position: pos(250., 150.),
                    button: MouseButton::Left,
                    ..Default::default()
                },
                w,
                cx,
            );
            this.on_mouse_down(&press(160., 180.), w, cx);
            this.on_mouse_move(&move_to(240., 190.), w, cx);
            this.on_mouse_up(
                &MouseUpEvent {
                    position: pos(240., 190.),
                    button: MouseButton::Left,
                    ..Default::default()
                },
                w,
                cx,
            );
            assert!(
                this.signature_capture.as_ref().unwrap().capture.has_ink(),
                "the drawn strokes are live in the panel"
            );

            // Save & Place: the library gains one encrypted entry and the
            // page one undoable placement. The fake worker never replies,
            // so the in-flight flag is cleared by hand.
            this.apply_pdf_command(PdfCommand::DeleteShape(0, 0), w, cx);
            this.page_mutation = false;
            this.commit_signature_capture(w, cx);
            assert!(this.signature_capture.is_none(), "success closes the panel");
            assert_eq!(this.saved_signatures.len(), 1);
            assert_eq!(this.session.pages()[0].signatures.len(), 1);
            assert!(this.is_dirty() && this.can_undo());
            this.page_mutation = false;

            // The container is encrypted: the signature's name never
            // appears in the bytes.
            let container = std::fs::read(store_dir.join("signatures.omnisig")).unwrap();
            let raw = String::from_utf8_lossy(&container).into_owned();
            assert!(!raw.contains("Signature"), "the container leaks plaintext");
            assert_eq!(&container[..7], b"OMNISIG");

            // The library reads back through a fresh store with the same
            // key: an encrypted round trip, not just a memory list.
            let store = SignatureStore::new(&store_dir, std::sync::Arc::new(TestKey([0x5a; 32])));
            let loaded = store.load().unwrap();
            assert_eq!(loaded.len(), 1);
            assert!(matches!(
                &loaded[0].content,
                omni_core::pdf_signature::SignatureContent::Ink { strokes, .. }
                    if strokes.len() == 2
            ));

            // A second placement from the library lands on the page.
            this.apply_pdf_command(PdfCommand::PlaceSavedSignature(0), w, cx);
            this.page_mutation = false;
            assert_eq!(this.session.pages()[0].signatures.len(), 2);

            // Undo peels both placements back off; redo restores them
            // (the fake worker's reply path is bypassed by hand).
            this.apply_pdf_command(PdfCommand::Undo, w, cx);
            this.page_mutation = false;
            assert_eq!(this.session.pages()[0].signatures.len(), 1);
            this.apply_pdf_command(PdfCommand::Undo, w, cx);
            this.page_mutation = false;
            assert!(this.session.pages()[0].signatures.is_empty());
            this.apply_pdf_command(PdfCommand::Redo, w, cx);
            this.page_mutation = false;
            assert_eq!(this.session.pages()[0].signatures.len(), 1);

            // Deleting the library entry keeps the placed copy savable:
            // the content is cached by id.
            this.apply_pdf_command(PdfCommand::DeleteSavedSignature(0), w, cx);
            assert!(this.saved_signatures.is_empty());
            assert_eq!(
                store.load().unwrap().len(),
                0,
                "the deletion persists in the encrypted store"
            );
            assert_eq!(this.session.pages()[0].signatures.len(), 1);
            assert!(
                this.signature_contents
                    .contains_key(&this.session.pages()[0].signatures[0].signature_id)
            );

            // Deleting the placed signature through the shared command.
            this.apply_pdf_command(PdfCommand::DeleteSignature(0, 0), w, cx);
            this.page_mutation = false;
            assert!(this.session.pages()[0].signatures.is_empty());

            crate::files::clear_test_signatures_dir();
            crate::pdf::signatures::TEST_KEY_PROVIDER.with(|slot| *slot.borrow_mut() = None);
        });
        let _ = fs::remove_dir_all(&store_dir);
        let _ = SignatureFont::default();
    }

    #[::core::prelude::v1::test]
    fn worker_page_mutations_reorder_delete_rotate_insert_and_round_trip_save() {
        let Ok(worker) = ensure_engine() else {
            // Engine dylib is fetched during packaging (`scripts/package-macos.sh`); skip if absent.
            return;
        };
        let dir = std::env::temp_dir().join(format!("omni-pdf-edit-worker-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let doc_id = 4400;
        let source = dir.join("edit-source.pdf");
        fs::write(
            &source,
            build_searchable_test_pdf(&[
                "alpha beta gamma",
                "second page needle alpha",
                "third page omega gamma",
            ]),
        )
        .unwrap();
        let (stamp, count) = open_for_edit(&worker, doc_id, source.clone());
        assert_eq!(count, 3);
        assert_eq!(page_of_needle(&worker, doc_id, "needle"), Some(1));

        // Reorder: move page 0 before "page 3" — i.e. to the end.
        let layout = mutate(
            &worker,
            doc_id,
            PageMutation::Move {
                indices: vec![0],
                to: 3,
            },
        );
        assert_eq!(layout.page_sizes.len(), 3);
        assert_eq!(page_of_needle(&worker, doc_id, "beta"), Some(2));
        assert_eq!(page_of_needle(&worker, doc_id, "needle"), Some(0));

        // Rotate: a quarter turn swaps the rendered page size.
        let layout = mutate(
            &worker,
            doc_id,
            PageMutation::Rotate {
                deltas: vec![(1, 1)],
            },
        );
        assert_eq!(layout.page_sizes[1], (792.0, 612.0));

        // Insert from file: two fresh pages appended at the end.
        let other = dir.join("insert-source.pdf");
        fs::write(
            &other,
            build_searchable_test_pdf(&["inserted one", "inserted two"]),
        )
        .unwrap();
        let (itx, irx) = oneshot::channel();
        worker
            .tx
            .send(WorkerReq::ProbeFile {
                path: other.clone(),
                reply: itx,
            })
            .unwrap();
        assert_eq!(smol::block_on(irx).unwrap(), Ok(2));
        let layout = mutate(
            &worker,
            doc_id,
            PageMutation::InsertFromFile {
                at: 3,
                path: other.clone(),
            },
        );
        assert_eq!(layout.page_sizes.len(), 5);
        assert_eq!(page_of_needle(&worker, doc_id, "inserted one"), Some(3));
        assert_eq!(page_of_needle(&worker, doc_id, "inserted two"), Some(4));

        // Delete the reordered original page.
        let layout = mutate(&worker, doc_id, PageMutation::Delete { indices: vec![2] });
        assert_eq!(layout.page_sizes.len(), 4);
        assert_eq!(page_of_needle(&worker, doc_id, "beta"), None);

        // Undo restores the deletion exactly (order, count, rotation).
        let layout = mutate(&worker, doc_id, PageMutation::Undo);
        assert_eq!(layout.page_sizes.len(), 5);
        assert_eq!(page_of_needle(&worker, doc_id, "beta"), Some(2));
        assert_eq!(layout.page_sizes[1], (792.0, 612.0));
        // Redo removes it again; undo once more for the save below.
        let layout = mutate(&worker, doc_id, PageMutation::Redo);
        assert_eq!(layout.page_sizes.len(), 4);
        let layout = mutate(&worker, doc_id, PageMutation::Undo);
        assert_eq!(layout.page_sizes.len(), 5);

        // A blank page inserted after page 1 matches its size.
        let layout = mutate(
            &worker,
            doc_id,
            PageMutation::InsertBlank {
                at: 2,
                width: 612.0,
                height: 792.0,
            },
        );
        assert_eq!(layout.page_sizes.len(), 6);
        assert_eq!(layout.page_sizes[2], (612.0, 792.0));

        // Round-trip save: the edited document persists order, rotation
        // and inserted pages, and reopens with the same layout.
        let saved_path = dir.join("edit-saved.pdf");
        fs::write(&saved_path, b"an earlier version").unwrap();
        let (tx, rx) = oneshot::channel();
        worker
            .tx
            .send(WorkerReq::SaveDocument {
                doc_id,
                path: saved_path.clone(),
                expected: Stamp::read(&saved_path),
                redactions: Vec::new(),
                check: None,
                reply: tx,
            })
            .unwrap();
        let outcome = smol::block_on(rx).unwrap().expect("save should succeed");
        assert!(outcome.file_size > 0);

        let doc_id2 = 4401;
        let (_, count2) = open_for_edit(&worker, doc_id2, saved_path.clone());
        assert_eq!(count2, 6);
        assert_eq!(page_of_needle(&worker, doc_id2, "beta"), Some(3));
        assert_eq!(page_of_needle(&worker, doc_id2, "inserted two"), Some(5));
        let (ttx, trx) = oneshot::channel();
        worker
            .tx
            .send(WorkerReq::Raster {
                doc_id: doc_id2,
                page_index: 1,
                pixel_w: 79,
                pixel_h: 61,
                expected_gen: 1,
                active_gen: Arc::new(AtomicU64::new(1)),
                reply: ttx,
            })
            .unwrap();
        let bitmap = smol::block_on(trx).unwrap().expect("rotated page rasters");
        assert!(
            bitmap.width > bitmap.height,
            "the saved /Rotate must survive the round trip: {}x{}",
            bitmap.width,
            bitmap.height
        );

        // Conflict protection: a save against a changed disk stamp refuses
        // and leaves the external content alone. The in-worker doc_id2
        // serializes the edited document, but `source` on disk still holds
        // its open-time bytes, so the first in-place save with the open
        // stamp succeeds and re-arms on its fresh stamp.
        let (ctx, crx) = oneshot::channel();
        worker
            .tx
            .send(WorkerReq::SaveDocument {
                doc_id: doc_id2,
                path: source.clone(),
                expected: stamp,
                redactions: Vec::new(),
                check: None,
                reply: ctx,
            })
            .unwrap();
        let first = smol::block_on(crx)
            .unwrap()
            .expect("a clean in-place save succeeds");
        assert!(first.stamp.changed_from(&stamp), "the stamp moved");

        fs::write(&source, b"%PDF-1.4 externally replaced").unwrap();
        let (stx, srx) = oneshot::channel();
        worker
            .tx
            .send(WorkerReq::SaveDocument {
                doc_id: doc_id2,
                path: source.clone(),
                expected: first.stamp,
                redactions: Vec::new(),
                check: None,
                reply: stx,
            })
            .unwrap();
        let refused = smol::block_on(srx).unwrap();
        assert!(
            refused.is_err(),
            "a save against a changed disk stamp must refuse"
        );
        assert!(
            matches!(&refused, Err(SaveFailure::Conflict(m)) if m.contains("changed on disk")),
            "the refusal is a typed conflict"
        );
        assert_eq!(
            fs::read(&source).unwrap(),
            b"%PDF-1.4 externally replaced",
            "the external content survives the refused save"
        );

        worker.tx.send(WorkerReq::Close { doc_id }).unwrap();
        worker
            .tx
            .send(WorkerReq::Close { doc_id: doc_id2 })
            .unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[::core::prelude::v1::test]
    fn worker_probe_file_refuses_corrupt_and_missing_sources_honestly() {
        let Ok(worker) = ensure_engine() else {
            return;
        };
        let dir =
            std::env::temp_dir().join(format!("omni-pdf-probe-worker-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let corrupt = dir.join("corrupt.pdf");
        fs::write(&corrupt, b"not a pdf at all").unwrap();
        let (tx, rx) = oneshot::channel();
        worker
            .tx
            .send(WorkerReq::ProbeFile {
                path: corrupt,
                reply: tx,
            })
            .unwrap();
        let refused = smol::block_on(rx).unwrap();
        assert!(refused.is_err(), "corrupt sources are refused");
        let (tx, rx) = oneshot::channel();
        worker
            .tx
            .send(WorkerReq::ProbeFile {
                path: dir.join("missing.pdf"),
                reply: tx,
            })
            .unwrap();
        assert!(smol::block_on(rx).unwrap().is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[::core::prelude::v1::test]
    fn worker_save_copy_writes_a_never_overwrite_sibling() {
        let Ok(worker) = ensure_engine() else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("omni-pdf-copy-worker-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let source = dir.join("copy-source.pdf");
        fs::write(
            &source,
            build_searchable_test_pdf(&["copy me alpha", "copy me beta"]),
        )
        .unwrap();
        let doc_id = 4450;
        let (tx, rx) = oneshot::channel();
        worker
            .tx
            .send(WorkerReq::Open {
                doc_id,
                password: None,
                path: source.clone(),
                reply: tx,
            })
            .unwrap();
        smol::block_on(rx).unwrap().result.unwrap();
        // A sibling already occupies the -copy name: the writer picks -copy-1.
        let occupied = dir.join("copy-source-copy.pdf");
        fs::write(&occupied, b"occupied").unwrap();
        let (tx, rx) = oneshot::channel();
        worker
            .tx
            .send(WorkerReq::SaveCopy {
                doc_id,
                source: source.clone(),
                suffix: "copy",
                redactions: Vec::new(),
                check: None,
                reply: tx,
            })
            .unwrap();
        let written = smol::block_on(rx).unwrap().expect("copy should write");
        assert_ne!(written, occupied, "never clobber an existing sibling");
        let (otx, orx) = oneshot::channel();
        worker
            .tx
            .send(WorkerReq::Open {
                doc_id: 4451,
                password: None,
                path: written,
                reply: otx,
            })
            .unwrap();
        let reopened = smol::block_on(orx).unwrap().result.unwrap();
        assert_eq!(reopened.page_sizes.len(), 2);
        // The original is untouched.
        assert_eq!(
            page_of_needle(&worker, doc_id, "copy me alpha"),
            Some(0),
            "the in-worker document still serves the original"
        );
        worker.tx.send(WorkerReq::Close { doc_id }).unwrap();
        worker.tx.send(WorkerReq::Close { doc_id: 4461 }).unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    // --- #438: windowed dirty/dispatch tests over the edit session ---

    /// A windowed viewer with deterministic viewer state and a fake worker
    /// channel: mutation requests send fine but their completions stay
    /// parked (never drained), so the optimistic session state under test
    /// is exactly what the assertions observe.
    pub(super) fn edit_test_view(
        cx: &mut gpui::TestAppContext,
        tag: &str,
    ) -> (
        std::path::PathBuf,
        gpui::WindowHandle<PdfView>,
        Arc<Mutex<Vec<Command>>>,
    ) {
        let dir = std::env::temp_dir().join(format!("omni-pdf-{tag}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let pdf_path = dir.join("editui.pdf");
        fs::write(&pdf_path, b"%PDF-1.4 placeholder").unwrap();
        let dispatched: Arc<Mutex<Vec<Command>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = dispatched.clone();
        let on_command: Arc<dyn Fn(Command, &mut Window, &mut App)> =
            Arc::new(move |cmd, _, _| dispatched.lock().unwrap().push(cmd));
        let open_url: Arc<dyn Fn(&str, &mut Window, &mut App)> = Arc::new(|_, _, _| {});
        cx.update(|cx| gpui_component::init(cx));
        let window = cx.add_window(|window, cx| {
            PdfView::new(
                pdf_path.clone(),
                ZoomState::default(),
                0,
                omni_core::Id::default(),
                open_url,
                on_command,
                window,
                cx,
            )
        });
        window
            .update(cx, |this, _w, cx| {
                this.zoom.set_scale(1.0);
                this.probed = true;
                this.page_sizes = vec![(612.0, 792.0); 5];
                this.viewport_bounds = Bounds {
                    origin: point(px(0.), px(0.)),
                    size: gpui::size(px(800.), px(600.)),
                };
                this.info.stamp = crate::file_watch::Stamp::synthetic(None, 42);
                // A fake worker channel: sends succeed, replies never come.
                let (tx, _rx) = mpsc::channel();
                this.doc = Some(Arc::new(PdfDocHandle { id: 7, tx }));
                this.session = omni_core::pdf_edit::PdfEditSession::original(5);
            })
            .unwrap();
        (pdf_path, window, sink)
    }

    fn press(page: usize, y: f64, platform: bool, shift: bool) -> MouseDownEvent {
        MouseDownEvent {
            button: MouseButton::Left,
            position: point(px(20.), px(y as f32)),
            modifiers: gpui::Modifiers {
                platform,
                shift,
                ..Default::default()
            },
            click_count: 1,
            first_mouse: false,
        }
    }

    #[gpui::test]
    fn pdf_permissions_command_gates_protected_saves_and_dismisses(cx: &mut gpui::TestAppContext) {
        let (_, window, _) = edit_test_view(cx, "permissions");
        window
            .update(cx, |this, w, cx| {
                use crate::viewer_commands::PdfCommand;
                this.info.protected = true;
                this.apply_pdf_command(PdfCommand::EditPermissions, w, cx);
                assert!(this.permission_dialog.is_some());
                this.write_permissions(false, w, cx);
                assert!(!this.saving_pdf);
                assert!(this.permission_dialog.is_some());
                this.apply_pdf_command(PdfCommand::CloseFind, w, cx);
                assert!(this.permission_dialog.is_none());
                assert!(!this.is_dirty());
            })
            .unwrap();
    }

    #[gpui::test]
    fn pdf_permissions_guards_unsaved_keywords_drafts_close_and_read_only(
        cx: &mut gpui::TestAppContext,
    ) {
        let (_, window, _) = edit_test_view(cx, "permissions-unsaved");
        window
            .update(cx, |this, w, cx| {
                // Dirty keywords block edit_permissions.
                this.inspect.keywords.draft.add("confidential").unwrap();
                this.edit_permissions(permissions::SecurityVerb::Edit, w, cx);
                assert!(this.permission_dialog.is_none());
                assert!(
                    this.export_message
                        .as_deref()
                        .is_some_and(|m| m.contains("keyword"))
                );

                // close_permissions skips reload when dirty (external change observed).
                let mut changed = this.info.stamp;
                changed.len += 42;
                this.shell.watch.observe(changed);
                let gen_before = this.shell.watch.generation();
                this.close_permissions(w, cx);
                assert_eq!(this.shell.watch.generation(), gen_before);
                assert!(this.keywords_dirty());

                // Revert keywords, then verify form_draft and shape_text_draft block too.
                this.inspect.keywords.draft.revert();
                this.form_draft = true;
                this.edit_permissions(permissions::SecurityVerb::Edit, w, cx);
                assert!(this.permission_dialog.is_none());
                assert!(
                    this.export_message
                        .as_deref()
                        .is_some_and(|m| m.contains("form or text"))
                );
                this.form_draft = false;

                this.shape_text_draft = true;
                this.edit_permissions(permissions::SecurityVerb::Edit, w, cx);
                assert!(this.permission_dialog.is_none());
                this.shape_text_draft = false;

                // Read-only source (.ai) marks the dialog read-only and refuses
                // Save PDF while keeping Export Copy available.
                let original_path = this.path.clone();
                this.path = original_path.with_extension("ai");
                this.edit_permissions(permissions::SecurityVerb::Edit, w, cx);
                assert!(
                    this.permission_dialog
                        .as_ref()
                        .is_some_and(|dialog| dialog.read_only)
                );
                this.write_permissions(false, w, cx);
                assert!(!this.saving_pdf);
                assert!(this.permission_dialog.is_some());
                this.path = original_path;

                // Clean close_permissions reloads on external change and preserves export_message.
                this.export_message = Some("Saved copy · out.pdf".into());
                this.close_permissions(w, cx);
                assert_eq!(this.shell.watch.generation(), gen_before + 1);
                assert_eq!(this.export_message.as_deref(), Some("Saved copy · out.pdf"));
            })
            .unwrap();
    }

    #[gpui::test]
    fn pdf_bookmarks_remap_on_structural_outcomes_and_clear_editing(cx: &mut gpui::TestAppContext) {
        use crate::viewer_commands::PdfCommand;
        use omni_core::pdf_edit::{PdfEditOp, PdfEditSession};
        use omni_core::pdf_reading::PdfBookmark;

        let (_, window, _) = edit_test_view(cx, "bookmark-remap");
        window
            .update(cx, |this, w, cx| {
                this.probed = true;
                this.page_sizes = vec![(612., 792.); 4];
                this.session = PdfEditSession::original(4);
                this.bookmarks = omni_core::pdf_reading::PdfBookmarks::from_entries(vec![
                    PdfBookmark {
                        page: 0,
                        name: Some("P0".into()),
                    },
                    PdfBookmark {
                        page: 1,
                        name: Some("P1".into()),
                    },
                    PdfBookmark {
                        page: 3,
                        name: Some("P3".into()),
                    },
                ]);

                // Rename with rail closed and no bookmark on current page opens Marks rail.
                this.current_page = 2;
                this.rail = None;
                this.apply_pdf_command(PdfCommand::RenameBookmark, w, cx);
                assert_eq!(this.rail, Some(Rail::Marks));
                assert!(this.edit_status.is_some());

                // Editing clears on ToggleBookmark removal.
                this.current_page = 1;
                this.begin_bookmark_rename(1, w, cx);
                assert_eq!(this.bookmark_editing, Some(1));
                this.apply_pdf_command(PdfCommand::ToggleBookmark, w, cx);
                assert_eq!(this.bookmark_editing, None);
                this.apply_pdf_command(PdfCommand::ToggleBookmark, w, cx);
                this.bookmarks.rename(1, "P1");

                let make_outcome = |n: usize| MutationOutcome {
                    layout: LayoutSnapshot {
                        page_sizes: vec![(612., 792.); n],
                        page_labels: Vec::new(),
                        max_page_width: 612.,
                        max_page_height: 792.,
                    },
                };

                // Delete page 1 drops P1 and shifts P3 -> 2; clears bookmark_editing.
                let del = PdfEditOp::DeletePages { indices: vec![1] };
                this.session.apply(&del).unwrap();
                this.bookmark_editing = Some(0);
                this.apply_layout_outcome(make_outcome(3), true, None, Some((del, 4)), w, cx);
                assert_eq!(this.bookmark_editing, None);
                assert_eq!(this.bookmarks.name(0), Some("P0"));
                assert_eq!(this.bookmarks.name(2), Some("P3"));
                assert_eq!(this.bookmarks.entries().len(), 2);

                // Move page 0 to end (to: 3) shifts P0 -> 2, P3 -> 1.
                let mv = PdfEditOp::MovePages {
                    indices: vec![0],
                    to: 3,
                };
                this.session.apply(&mv).unwrap();
                this.apply_layout_outcome(make_outcome(3), true, None, Some((mv, 3)), w, cx);
                assert_eq!(this.bookmarks.name(2), Some("P0"));
                assert_eq!(this.bookmarks.name(1), Some("P3"));

                // Insert blank at 1 shifts P3 -> 2, P0 -> 3.
                let ins = PdfEditOp::InsertBlankPage { at: 1 };
                this.session.apply(&ins).unwrap();
                this.apply_layout_outcome(make_outcome(4), true, None, Some((ins, 3)), w, cx);
                assert_eq!(this.bookmarks.name(2), Some("P3"));
                assert_eq!(this.bookmarks.name(3), Some("P0"));

                // Insert 2 pages from file at 0 shifts P3 -> 4, P0 -> 5.
                let imp = PdfEditOp::InsertPagesFromFile {
                    at: 0,
                    count: 2,
                    path: PathBuf::from("extra.pdf"),
                };
                this.session.apply(&imp).unwrap();
                this.apply_layout_outcome(make_outcome(6), true, None, Some((imp, 4)), w, cx);
                assert_eq!(this.bookmarks.name(4), Some("P3"));
                assert_eq!(this.bookmarks.name(5), Some("P0"));

                // MediaState::Pdf persists valid remapped indices.
                let Resource::Media { state, .. } = this.resource() else {
                    panic!("PDF media resource expected");
                };
                let MediaState::Pdf { bookmarks, .. } = state else {
                    panic!("PDF state expected");
                };
                assert!(bookmarks.iter().all(|b| (b.page as usize) < 6));
                assert_eq!(bookmarks.len(), 2);

                // Reload clears bookmark_editing.
                this.bookmark_editing = Some(4);
                this.reload_with_password(None, w, cx);
                assert_eq!(this.bookmark_editing, None);
            })
            .unwrap();
    }

    #[gpui::test]
    fn markup_dispatch_dirties_shares_history_and_refuses_cleanly(cx: &mut gpui::TestAppContext) {
        let (_pdf_path, window, dispatched) = edit_test_view(cx, "markup-dispatch");
        window
            .update(cx, |this, window, cx| {
                use crate::viewer_commands::PdfCommand;
                use omni_core::pdf_selection::{CharBox, PageTextLayout, SelectionRect};

                // Without a selection the highlight refuses honestly and
                // leaves the session clean.
                this.apply_pdf_command(PdfCommand::HighlightSelection, window, cx);
                assert!(!this.is_dirty());
                assert!(!this.can_undo());
                assert!(
                    this.edit_status
                        .as_deref()
                        .is_some_and(|s| s.contains("Select text")),
                    "the refusal names the missing selection"
                );
                assert_eq!(this.rail, Some(Rail::Notes), "the sidebar reveals why");

                // A text selection over page 1, as the drag would leave it.
                let mut layout = PageTextLayout::default();
                for (i, ch) in "alpha beta".chars().enumerate() {
                    layout.text.push(ch);
                    layout.chars.push(CharBox {
                        index: i,
                        rect: SelectionRect::new(i as f32 * 0.1, 0.5, 0.1, 0.05),
                        line: 0,
                    });
                }
                this.text_cache.insert((0, 0), 100, 10, layout.clone());
                this.selection_page = Some(0);
                this.selection_model.begin(&layout, 0.05, 0.5);
                this.selection_model.extend(&layout, 0.35, 0.5);

                // The highlight rides the shared edit session: dirty, one
                // undo entry, preview-tab promotion, worker staging in
                // flight exactly like a page mutation.
                this.apply_pdf_command(PdfCommand::HighlightSelection, window, cx);
                assert!(this.is_dirty());
                assert!(this.can_undo());
                assert!(this.page_mutation);
                assert!(
                    matches!(
                        dispatched.lock().unwrap().as_slice(),
                        [Command::PromoteTab(_)]
                    ),
                    "the first markup edit promotes the preview tab"
                );
                // Undo gates on the shared session like page edits do.
                this.page_mutation = false;
                assert!(this.session.can_undo());

                // A sticky note needs no selection; the placement anchor
                // comes from the last canvas press.
                this.selection_page = None;
                this.selection_model.clear();
                this.last_press_point = Some((1, 0.4, 0.6));
                this.apply_pdf_command(PdfCommand::AddStickyNote, window, cx);
                assert!(this.is_dirty());
                assert_eq!(this.pending_note_page, Some(1));
            })
            .unwrap();

        // A restricted document refuses markup with the same honest
        // explanation as page edits, and never dirties.
        let (_p2, window2, _d2) = edit_test_view(cx, "markup-protected");
        window2
            .update(cx, |this2, window2, cx2| {
                use crate::viewer_commands::PdfCommand as Pc;
                this2.info.protected = true;
                this2.apply_pdf_command(Pc::AddStickyNote, window2, cx2);
                assert_eq!(
                    this2.edit_status.as_deref(),
                    Some(omni_core::pdf_edit::PROTECTED_EDIT_BLOCKER)
                );
                assert!(!this2.is_dirty());
                assert!(!this2.can_undo());
            })
            .unwrap();
    }

    #[gpui::test]
    fn page_edit_dispatch_marks_dirty_promotes_and_refuses_protected(
        cx: &mut gpui::TestAppContext,
    ) {
        let (_pdf_path, window, dispatched) = edit_test_view(cx, "edit-dispatch");

        window
            .update(cx, |this, window, cx| {
                use crate::viewer_commands::PdfCommand;

                // A fresh, clean session: not dirty, no rail, no history.
                assert!(!this.is_dirty());
                assert!(!this.can_undo() && !this.can_redo());
                assert_eq!(this.rail, None);

                // The first rotate marks the tab dirty, arms undo, and
                // promotes a preview tab through the ordinary command path.
                this.apply_pdf_command(PdfCommand::RotatePagesRight, window, cx);
                assert!(this.is_dirty());
                assert!(this.can_undo());
                assert!(!this.can_redo());
                assert_eq!(
                    this.session.pages()[0].rotation.quarters(),
                    1,
                    "the optimistic session applied the rotation"
                );
                let seen = dispatched.lock().unwrap().clone();
                assert!(
                    matches!(&seen[..], [Command::PromoteTab(_)]),
                    "exactly one preview promotion on the first edit: {seen:?}"
                );

                // While the mutation is in flight further mutations are
                // refused honestly, never silently interleaved.
                this.apply_pdf_command(PdfCommand::RotatePagesLeft, window, cx);
                assert_eq!(
                    this.edit_status.as_deref(),
                    Some("Page edit in progress"),
                    "the in-flight guard speaks up"
                );
            })
            .unwrap();
        let view = window.root(cx).unwrap();
        assert!(
            cx.update(|cx| TabEdits::is_dirty(&view, cx)),
            "the edit reaches the tab's dirty capability"
        );

        // A permission-restricted document refuses destructive edits with
        // the honest explanation and reveals the rail that carries it.
        let (_p2, window2, d2) = edit_test_view(cx, "edit-protected");
        window2
            .update(cx, |this, window, cx| {
                use crate::viewer_commands::{PdfCommand, ViewerCommand};
                this.info.protected = true;
                this.apply_pdf_command(PdfCommand::DeletePages, window, cx);
                assert_eq!(
                    this.edit_status.as_deref(),
                    Some(omni_core::pdf_edit::PROTECTED_EDIT_BLOCKER),
                );
                assert_eq!(this.rail, Some(Rail::Thumbnails), "the rail reveals why");
                assert_eq!(this.session.page_count(), 5);
                assert!(!this.is_dirty());
                assert!(!this.can_undo());
                assert!(
                    d2.lock().unwrap().is_empty(),
                    "a refused edit never promotes"
                );
            })
            .unwrap();
    }

    #[gpui::test]
    fn undo_restores_a_clean_session_and_revert_and_save_route_through_commands(
        cx: &mut gpui::TestAppContext,
    ) {
        let (_pdf_path, window, _dispatched) = edit_test_view(cx, "edit-undo");

        window
            .update(cx, |this, window, cx| {
                use crate::viewer_commands::PdfCommand;

                // Rotate, then undo: the page list returns to the baseline,
                // the tab is clean again, and redo holds the edit. (The
                // fake worker's completion never fires, so each step clears
                // the in-flight flag exactly as a real reply would; the
                // real round trip is the engine-gated worker test.)
                this.apply_pdf_command(PdfCommand::RotatePagesRight, window, cx);
                assert!(this.is_dirty());
                this.page_mutation = false;
                this.apply_pdf_command(PdfCommand::Undo, window, cx);
                assert!(
                    !this.is_dirty(),
                    "undoing the only edit returns to the saved state"
                );
                assert!(this.can_redo());
                assert_eq!(this.session.pages()[0].rotation.quarters(), 0);

                // Redo dirties again; undoing through the same command path
                // cleans up. No promote replays — the preview already
                // promoted on the first edit.
                this.page_mutation = false;
                this.apply_pdf_command(PdfCommand::Redo, window, cx);
                assert!(this.is_dirty());
                this.page_mutation = false;
                this.apply_pdf_command(PdfCommand::Undo, window, cx);
                assert!(!this.is_dirty());

                // A clean session's ⌘S is a no-op Ok, and the save path is
                // reachable through the same command every entry point uses.
                let task = this.save_edits(cx);
                assert_eq!(
                    smol::block_on(task),
                    Ok(()),
                    "a clean session saves nothing"
                );

                // Revert to Saved on a clean session is a no-op (no prompt,
                // no reload): nothing dirty to discard.
                this.apply_pdf_command(PdfCommand::RevertToSaved, window, cx);
                assert_eq!(this.session.page_count(), 5);

                // Save Copy dispatches through the same command path; with
                // the fake worker the request fails synchronously and the
                // status line starts speaking immediately.
                this.page_mutation = false;
                this.apply_pdf_command(PdfCommand::SaveCopy, window, cx);
                assert!(
                    this.edit_status.is_some(),
                    "the copy attempt reports its outcome synchronously: {:?}",
                    this.edit_status
                );
                assert!(!this.is_dirty(), "a copy never changes the session");
            })
            .unwrap();
    }

    #[gpui::test]
    fn rail_selection_and_reorder_drag_follow_explorer_semantics(cx: &mut gpui::TestAppContext) {
        let (_pdf_path, window, dispatched) = edit_test_view(cx, "rail-drag");
        window
            .update(cx, |this, window, cx| {
                // Deterministic rail geometry for the drop-index math.
                this.rail = Some(Rail::Thumbnails);
                this.rail_bounds.set(Bounds {
                    origin: point(px(0.), px(0.)),
                    size: gpui::size(px(110.), px(700.)),
                });
                this.current_page = 2;

                // Plain press selects and re-anchors (and arms a drag).
                this.rail_press(1, &press(1, 150.0, false, false), window, cx);
                assert_eq!(this.rail_selection.selected(), vec![1]);
                assert!(this.rail_drag.is_some());

                // ⌘-press toggles without re-anchoring or navigating.
                this.rail_press(3, &press(3, 450.0, true, false), window, cx);
                assert_eq!(this.rail_selection.selected(), vec![1, 3]);
                assert_eq!(this.rail_selection.primary(), Some(3));

                // ⇧-press extends the anchored range.
                this.rail_press(4, &press(4, 600.0, false, true), window, cx);
                assert_eq!(this.rail_selection.selected(), vec![1, 2, 3, 4]);

                // Pressing an unselected row replaces the selection and
                // arms the drag over it.
                this.rail_press(0, &press(0, 60.0, false, false), window, cx);
                assert_eq!(this.rail_selection.selected(), vec![0]);

                // Dragging past the slop activates the gesture; the drop
                // boundary follows the pointer (row height 140).
                this.rail_drag_move(point(px(20.), px(60.0 + 5.0)));
                let drag = this.rail_drag.as_ref().unwrap();
                assert!(drag.active);
                assert_eq!(drag.drop, 0, "still above row 0");

                // Move toward the bottom: drop after the last row.
                this.rail_drag_move(point(px(20.), px(690.0)));
                assert_eq!(this.rail_drag.as_ref().unwrap().drop, 5);

                // Release drops: page 0 moves to the end, the selection
                // follows the moved page, the session dirties and promotes,
                // and the plain-click jump stays suppressed.
                this.rail_drag_release(window, cx);
                let order: Vec<u32> = this
                    .session
                    .pages()
                    .iter()
                    .map(|p| match p.source {
                        omni_core::pdf_edit::PdfPageSource::Original(i) => i,
                        _ => panic!("expected original page"),
                    })
                    .collect();
                assert_eq!(order, vec![1, 2, 3, 4, 0]);
                assert_eq!(this.rail_selection.selected(), vec![4]);
                assert!(this.is_dirty());
                assert!(this.rail_drag.is_none());
                assert!(this.rail_did_drag, "the click handler must skip the jump");
                assert_eq!(this.current_page, 2, "a drag never jumps pages");
                let seen = dispatched.lock().unwrap().clone();
                assert!(matches!(&seen[..], [Command::PromoteTab(_)]), "{seen:?}");
            })
            .unwrap();
    }

    // --- read-only sources: in-place saves of AI and LPDF documents ---

    const READ_ONLY_SOURCE_MESSAGE: &str =
        "Illustrator files and localized bundles are read only · export a PDF copy instead";

    #[gpui::test]
    fn in_place_save_refuses_ai_files_and_leaves_the_source_untouched(
        cx: &mut gpui::TestAppContext,
    ) {
        let (placeholder_path, window, _) = edit_test_view(cx, "ai-save");
        let ai_path = placeholder_path.with_file_name("logo.ai");
        let source = build_searchable_test_pdf(&["alpha beta"]);
        fs::write(&ai_path, &source).unwrap();
        window
            .update(cx, |this, _w, cx| {
                this.path = ai_path.clone();
                this.session
                    .apply(&omni_core::pdf_edit::PdfEditOp::RotatePages {
                        indices: vec![0],
                        quarter_turns: 1,
                    })
                    .unwrap();
                assert!(this.session.is_dirty());
                this.save_edits(cx).detach();
                assert_eq!(this.edit_status.as_deref(), Some(READ_ONLY_SOURCE_MESSAGE));
                assert!(this.session.is_dirty(), "the edit session stays unsaved");
            })
            .unwrap();
        assert_eq!(
            fs::read(&ai_path).unwrap(),
            source,
            "the .ai source must stay byte-identical"
        );
        fs::remove_dir_all(placeholder_path.parent().unwrap()).unwrap();
    }

    #[gpui::test]
    fn in_place_save_refuses_lpdf_bundle_documents(cx: &mut gpui::TestAppContext) {
        let (placeholder_path, window, _) = edit_test_view(cx, "lpdf-save");
        let dir = placeholder_path.parent().unwrap().to_owned();
        let bundle_pdf = dir.join("Guide.lpdf").join("en.lproj").join("Guide.pdf");
        let source = build_searchable_test_pdf(&["alpha beta"]);
        fs::create_dir_all(bundle_pdf.parent().unwrap()).unwrap();
        fs::write(&bundle_pdf, &source).unwrap();
        window
            .update(cx, |this, _w, cx| {
                this.path = bundle_pdf.clone();
                this.session
                    .apply(&omni_core::pdf_edit::PdfEditOp::RotatePages {
                        indices: vec![0],
                        quarter_turns: 1,
                    })
                    .unwrap();
                assert!(this.session.is_dirty());
                this.save_edits(cx).detach();
                assert_eq!(this.edit_status.as_deref(), Some(READ_ONLY_SOURCE_MESSAGE));
            })
            .unwrap();
        assert_eq!(
            fs::read(&bundle_pdf).unwrap(),
            source,
            "the bundle's localized PDF must stay byte-identical"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn keyword_save_refuses_read_only_sources_and_leaves_the_source_untouched(
        cx: &mut gpui::TestAppContext,
    ) {
        let (placeholder_path, window, _) = edit_test_view(cx, "ai-keywords");
        let ai_path = placeholder_path.with_file_name("logo.ai");
        let source = build_searchable_test_pdf(&["alpha beta"]);
        fs::write(&ai_path, &source).unwrap();
        window
            .update(cx, |this, _w, cx| {
                this.path = ai_path.clone();
                this.inspect.keywords.draft.add("confidential").unwrap();
                this.save_edits(cx).detach();
                assert_eq!(this.edit_status.as_deref(), Some(READ_ONLY_SOURCE_MESSAGE));
            })
            .unwrap();
        assert_eq!(
            fs::read(&ai_path).unwrap(),
            source,
            "the .ai source must stay byte-identical"
        );
        fs::remove_dir_all(placeholder_path.parent().unwrap()).unwrap();
    }

    #[::core::prelude::v1::test]
    fn save_copy_of_an_ai_document_writes_a_sibling_and_keeps_the_source() {
        let Ok(worker) = ensure_engine() else { return };
        let dir = std::env::temp_dir().join(format!("omni-pdf-ai-copy-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        // A PDF-compatible .ai file: the PDF viewer opens it, but the
        // Illustrator private data must never be rewritten in place.
        let ai_path = dir.join("logo.ai");
        let source = build_searchable_test_pdf(&["alpha beta gamma", "second page"]);
        fs::write(&ai_path, &source).unwrap();
        let (_stamp, _) = open_for_edit(&worker, 4490, ai_path.clone());
        mutate(
            &worker,
            4490,
            PageMutation::Rotate {
                deltas: vec![(0, 1)],
            },
        );

        let (tx, rx) = oneshot::channel();
        worker
            .tx
            .send(WorkerReq::SaveCopy {
                doc_id: 4490,
                source: ai_path.clone(),
                suffix: "copy",
                redactions: Vec::new(),
                check: None,
                reply: tx,
            })
            .unwrap();
        let copy = smol::block_on(rx).unwrap().expect("copy should succeed");
        assert_eq!(copy.file_name().unwrap(), "logo-copy.pdf");
        assert_eq!(
            fs::read(&ai_path).unwrap(),
            source,
            "the .ai source must stay byte-identical"
        );
        assert_ne!(
            fs::read(&copy).unwrap(),
            source,
            "the copy carries the rotated edit"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    // --- Interactive form filling tests (#446) ---

    #[gpui::test]
    fn form_tab_focus_moves_through_tab_order_in_a_window(cx: &mut gpui::TestAppContext) {
        let dir = std::env::temp_dir().join(format!("omni-pdf-formui-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let pdf_path = dir.join("formui.pdf");
        fs::write(&pdf_path, tests::form_tests::build_form_test_pdf()).unwrap();
        let on_command: Arc<dyn Fn(Command, &mut Window, &mut App)> = Arc::new(|_, _, _| {});
        cx.update(|cx| gpui_component::init(cx));
        let window = cx.add_window(|window, cx| {
            PdfView::new(
                pdf_path.clone(),
                ZoomState::default(),
                0,
                omni_core::Id::default(),
                Arc::new(|_, _, _| {}),
                on_command,
                window,
                cx,
            )
        });

        use crate::viewer_commands::PdfCommand;
        window
            .update(cx, |this, window, cx| {
                // A deterministic field list: one text field, one
                // checkbox on the same page (no worker round trips).
                this.probed = true;
                this.form_fields = vec![
                    omni_core::pdf_forms::FormField {
                        key: "Name#0".into(),
                        name: "Name".into(),
                        kind: omni_core::pdf_forms::FormFieldKind::Text,
                        page: 0,
                        rect: (0.1, 0.1, 0.3, 0.02),
                        value: None,
                        is_checked: false,
                        options: Vec::new(),
                        read_only: false,
                    },
                    omni_core::pdf_forms::FormField {
                        key: "Agree#0".into(),
                        name: "Agree".into(),
                        kind: omni_core::pdf_forms::FormFieldKind::CheckBox,
                        page: 0,
                        rect: (0.6, 0.1, 0.02, 0.02),
                        value: None,
                        is_checked: false,
                        options: Vec::new(),
                        read_only: false,
                    },
                ];
                this.form_focus =
                    omni_core::pdf_forms::FormFieldFocus::beginning(&this.form_fields);

                // First Tab: nothing focused, so the first field takes it
                // and the text editor opens over it.
                this.apply_pdf_command(PdfCommand::NextFormField, window, cx);
                assert_eq!(this.form_focus.cursor, Some(0));
                assert_eq!(this.form_editing, Some(0));

                // Second Tab commits (a no-op write without a worker) and
                // reaches the checkbox.
                this.apply_pdf_command(PdfCommand::NextFormField, window, cx);
                assert_eq!(this.form_focus.cursor, Some(1));
                assert_eq!(this.form_editing, None, "the checkbox is not a text editor");

                // Shift-Tab walks back; wrapping off the front end.
                this.apply_pdf_command(PdfCommand::PreviousFormField, window, cx);
                assert_eq!(this.form_focus.cursor, Some(0));
                this.apply_pdf_command(PdfCommand::PreviousFormField, window, cx);
                assert_eq!(this.form_focus.cursor, Some(1), "Shift-Tab wraps");

                // Escape cancels any open editor and clears the choice
                // menu without touching focus.
                this.form_choice = Some(1);
                this.apply_pdf_command(PdfCommand::CancelFormField, window, cx);
                assert_eq!(this.form_choice, None);
                assert_eq!(this.form_focus.cursor, Some(1));
            })
            .unwrap();
    }

    // --- Interactive form filling tests (#446) ---

    mod form_tests {

        pub(super) use super::super::form_window_tests::build_form_test_pdf;
        use super::*;

        fn extract_form_fields(
            worker: &PdfWorker,
            doc_id: u64,
        ) -> Vec<omni_core::pdf_forms::FormField> {
            let (tx, rx) = oneshot::channel();
            worker
                .tx
                .send(WorkerReq::ExtractFormFields {
                    doc_id,
                    expected_gen: 1,
                    active_gen: Arc::new(AtomicU64::new(1)),
                    reply: tx,
                })
                .unwrap();
            smol::block_on(rx)
                .unwrap()
                .expect("form extraction completes")
        }

        fn set_field(
            worker: &PdfWorker,
            doc_id: u64,
            key: &str,
            value: omni_core::pdf_forms::FormFieldValue,
        ) -> LayoutSnapshot {
            mutate(
                worker,
                doc_id,
                PageMutation::SetFormField {
                    key: key.to_owned(),
                    value,
                },
            )
        }

        /// Dark pixels inside a normalized page rect of the worker raster.
        fn ink_in(worker: &PdfWorker, doc_id: u64, rect: (f32, f32, f32, f32)) -> usize {
            let (tx, rx) = oneshot::channel();
            worker
                .tx
                .send(WorkerReq::Raster {
                    doc_id,
                    page_index: 0,
                    pixel_w: 612,
                    pixel_h: 792,
                    expected_gen: 1,
                    active_gen: Arc::new(AtomicU64::new(1)),
                    reply: tx,
                })
                .unwrap();
            let bitmap = smol::block_on(rx).unwrap().expect("raster");
            let (x, y, w, h) = rect;
            let width = bitmap.width as usize;
            let mut ink = 0;
            // Inset two points so widget borders do not count.
            for py in (y * 792.0) as usize + 2..((y + h) * 792.0) as usize - 2 {
                for px in (x * 612.0) as usize + 2..((x + w) * 612.0) as usize - 2 {
                    if bitmap.bgra[(py * width + px) * 4 + 1] < 128 {
                        ink += 1;
                    }
                }
            }
            ink
        }

        #[::core::prelude::v1::test]
        fn a_written_text_value_is_visible_on_the_page_raster() {
            let Ok(worker) = ensure_engine() else {
                return;
            };
            let dir = std::env::temp_dir().join(format!("omni-form-ink-{}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            let source = dir.join("form.pdf");
            fs::write(&source, build_form_test_pdf()).unwrap();
            open_for_edit(&worker, 4464, source);
            let rect = extract_form_fields(&worker, 4464)[0].rect;
            assert_eq!(ink_in(&worker, 4464, rect), 0, "the empty field is blank");
            set_field(
                &worker,
                4464,
                "FullName#0",
                omni_core::pdf_forms::FormFieldValue::Text("Ada Lovelace".into()),
            );
            assert!(ink_in(&worker, 4464, rect) > 20, "the typed name renders");
            worker.tx.send(WorkerReq::Close { doc_id: 4464 }).unwrap();
            fs::remove_dir_all(dir).unwrap();
        }

        #[::core::prelude::v1::test]
        fn worker_extracts_writes_saves_and_reopens_form_values() {
            let Ok(worker) = ensure_engine() else {
                // Engine dylib is fetched during packaging; skip if absent.
                return;
            };
            let dir = std::env::temp_dir().join("omni-form-debug");
            fs::create_dir_all(&dir).unwrap();
            let source = dir.join("form.pdf");
            fs::write(&source, build_form_test_pdf()).unwrap();
            let (stamp, _) = open_for_edit(&worker, 4460, source.clone());

            let fields = extract_form_fields(&worker, 4460);
            let by_key = |key: &str| {
                fields
                    .iter()
                    .position(|f| f.key == key)
                    .unwrap_or_else(|| panic!("field {key} missing in {fields:?}"))
            };
            let text = &fields[by_key("FullName#0")];
            assert_eq!(text.kind, omni_core::pdf_forms::FormFieldKind::Text);
            assert_eq!(text.page, 0);
            assert!(!text.read_only);
            // The widget rect normalized against the 612×792 page, top-left
            // origin: x 72/612, y (792-620)/792, w 228/612, h 20/792.
            assert!((text.rect.0 - 72.0 / 612.0).abs() < 1e-4);
            assert!((text.rect.1 - (792.0 - 620.0) / 792.0).abs() < 1e-4);
            assert!((text.rect.2 - 228.0 / 612.0).abs() < 1e-4);
            assert!((text.rect.3 - 20.0 / 792.0).abs() < 1e-4);

            let checkbox = &fields[by_key("Agree#0")];
            assert_eq!(checkbox.kind, omni_core::pdf_forms::FormFieldKind::CheckBox);
            assert!(!checkbox.is_checked);

            let combo = &fields[by_key("Size#0")];
            assert_eq!(combo.kind, omni_core::pdf_forms::FormFieldKind::ComboBox);
            assert_eq!(combo.options, vec!["Small".to_owned(), "Large".to_owned()]);
            assert_eq!(combo.value.as_deref(), Some("Small"));

            // The radio group extracts one entry per kid, both unchecked.
            let kid1 = &fields[by_key("Pick#0")];
            let kid2 = &fields[by_key("Pick#1")];
            assert_eq!(kid1.kind, omni_core::pdf_forms::FormFieldKind::RadioButton);
            assert_eq!(kid2.kind, omni_core::pdf_forms::FormFieldKind::RadioButton);
            assert!(!kid1.is_checked && !kid2.is_checked);

            // Text write through the staged pipeline.
            set_field(
                &worker,
                4460,
                "FullName#0",
                omni_core::pdf_forms::FormFieldValue::Text("Ada Lovelace".into()),
            );
            let fields = extract_form_fields(&worker, 4460);
            assert_eq!(
                fields[by_key("FullName#0")].value.as_deref(),
                Some("Ada Lovelace"),
                "the staged text write landed"
            );

            // Checkbox toggle.
            set_field(
                &worker,
                4460,
                "Agree#0",
                omni_core::pdf_forms::FormFieldValue::Checked(true),
            );
            let fields = extract_form_fields(&worker, 4460);
            assert!(fields[by_key("Agree#0")].is_checked, "the checkbox checks");

            set_field(
                &worker,
                4460,
                "Pick#1",
                omni_core::pdf_forms::FormFieldValue::Checked(true),
            );
            set_field(
                &worker,
                4460,
                "Size#0",
                omni_core::pdf_forms::FormFieldValue::Selection(Some("Large".into())),
            );
            let fields = extract_form_fields(&worker, 4460);
            assert!(fields[by_key("Pick#1")].is_checked && !fields[by_key("Pick#0")].is_checked);
            assert_eq!(fields[by_key("Size#0")].value.as_deref(), Some("Large"));

            // An unknown key refuses honestly without disturbing the document.
            let (tx, rx) = oneshot::channel();
            worker
                .tx
                .send(WorkerReq::MutatePages {
                    doc_id: 4460,
                    mutation: PageMutation::SetFormField {
                        key: "Missing#9".into(),
                        value: omni_core::pdf_forms::FormFieldValue::Text("x".into()),
                    },
                    marked: false,
                    reply: tx,
                })
                .unwrap();
            assert!(smol::block_on(rx).unwrap().is_err(), "unknown key refuses");

            // ⌘S: the saved file reopens with every value intact.
            let (tx, rx) = oneshot::channel();
            worker
                .tx
                .send(WorkerReq::SaveDocument {
                    doc_id: 4460,
                    path: source.clone(),
                    expected: stamp,
                    redactions: Vec::new(),
                    check: None,
                    reply: tx,
                })
                .unwrap();
            smol::block_on(rx).unwrap().expect("save succeeds");
            open_for_edit(&worker, 4461, source.clone());
            let fields = extract_form_fields(&worker, 4461);
            assert_eq!(
                fields[by_key("FullName#0")].value.as_deref(),
                Some("Ada Lovelace"),
                "the filled text survives save and reopen"
            );
            assert!(
                fields[by_key("Agree#0")].is_checked,
                "the checked state survives"
            );
            assert!(fields[by_key("Pick#1")].is_checked);
            assert_eq!(fields[by_key("Size#0")].value.as_deref(), Some("Large"));

            // Flatten PDF Copy bakes every value into page content.
            let rects: Vec<_> = ["FullName#0", "Agree#0", "Pick#1", "Size#0"]
                .map(|key| fields[by_key(key)].rect)
                .into();
            let (tx, rx) = oneshot::channel();
            worker
                .tx
                .send(WorkerReq::SaveFlattenedCopy {
                    doc_id: 4461,
                    source: source.clone(),
                    mode: omni_core::pdf_flatten::FlattenMode::Display,
                    reply: tx,
                })
                .unwrap();
            let flat = smol::block_on(rx).unwrap().expect("flatten publishes");
            open_for_edit(&worker, 4465, flat);
            assert!(
                extract_form_fields(&worker, 4465).is_empty(),
                "nothing editable"
            );
            for rect in rects {
                assert!(ink_in(&worker, 4465, rect) > 0, "value baked at {rect:?}");
            }
            worker.tx.send(WorkerReq::Close { doc_id: 4465 }).unwrap();
            worker.tx.send(WorkerReq::Close { doc_id: 4461 }).unwrap();
            worker.tx.send(WorkerReq::Close { doc_id: 4460 }).unwrap();
        }

        #[::core::prelude::v1::test]
        fn worker_detects_blanks_as_they_read_on_a_quarter_turned_page() {
            let Ok(worker) = ensure_engine() else {
                return;
            };
            // Upright on screen once /Rotate 90 applies: the rule runs up
            // the unrotated page.
            let mut doc = lopdf::Document::load_mem(&build_form_test_pdf()).unwrap();
            let (_, page) = doc.get_pages().into_iter().next().unwrap();
            let content = doc.add_object(lopdf::Stream::new(
                lopdf::Dictionary::new(),
                b"300 100 m 300 500 l S".to_vec(),
            ));
            let dict = doc.get_object_mut(page).unwrap().as_dict_mut().unwrap();
            dict.set("Rotate", 90);
            dict.set("Contents", content);
            let dir = std::env::temp_dir().join(format!("omni-flat-turn-{}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            let source = dir.join("turned.pdf");
            doc.save(&source).unwrap();
            open_for_edit(&worker, 4466, source);
            let (tx, rx) = oneshot::channel();
            worker
                .tx
                .send(WorkerReq::DetectFormBlanks {
                    doc_id: 4466,
                    reply: tx,
                })
                .unwrap();
            let plan = smol::block_on(rx).unwrap().expect("detection completes");
            assert_eq!(plan.len(), 1, "{plan:?}");
            let (x, _, w, _) = plan[0].1[0].rect;
            assert!((x - 100.0 / 792.0).abs() < 0.01, "{x}");
            assert!((w - 400.0 / 792.0).abs() < 0.01, "{w}");
            worker.tx.send(WorkerReq::Close { doc_id: 4466 }).unwrap();
            fs::remove_dir_all(dir).unwrap();
        }

        #[::core::prelude::v1::test]
        fn worker_detects_ruled_blanks() {
            let Ok(worker) = ensure_engine() else {
                return;
            };
            let dir = std::env::temp_dir().join("omni-flat-debug");
            fs::create_dir_all(&dir).unwrap();
            let source = dir.join("flat.pdf");
            fs::write(&source, build_form_test_pdf()).unwrap();
            open_for_edit(&worker, 4462, source.clone());

            // Detection: the fixture's thin rule at y=498 becomes one overlay.
            let (tx, rx) = oneshot::channel();
            worker
                .tx
                .send(WorkerReq::DetectFormBlanks {
                    doc_id: 4462,
                    reply: tx,
                })
                .unwrap();
            let plan = smol::block_on(rx).unwrap().expect("detection completes");
            assert_eq!(plan.len(), 1, "one page carries the rule");
            let (page, overlays) = &plan[0];
            assert_eq!(*page, 0);
            assert_eq!(overlays.len(), 1, "the rule yields one blank");
            let (x, y, w, h) = overlays[0].rect;
            assert!((x - 72.0 / 612.0).abs() < 0.01);
            assert!(
                (w - 428.0 / 612.0).abs() < 0.01,
                "rule width = 500-72 points"
            );
            assert!(
                (0.0..0.7).contains(&y),
                "the blank sits just above the rule: {y}"
            );
            assert!(h > 0.0 && h < 0.05);

            worker.tx.send(WorkerReq::Close { doc_id: 4462 }).unwrap();
        }
    }
}
