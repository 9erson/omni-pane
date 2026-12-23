mod export;
mod ocr;
use super::{Command, name};
use crate::file_watch::Stamp;
use export::{Export, Format};
use futures::channel::oneshot;
use gpui::{
    Animation, AnimationExt, AnyElement, App, Bounds, ClipboardItem, Context, Entity, FocusHandle,
    Focusable, ListHorizontalSizingBehavior, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ObjectFit, Pixels, Point, Render, RenderImage, ScrollStrategy, ScrollWheelEvent,
    SharedString, Task, Timer, UniformListDecoration, UniformListScrollHandle, WeakEntity, Window,
    div, ease_out_quint, img, point, prelude::*, px, uniform_list,
};
use gpui_component::{
    ActiveTheme, Disableable, Sizable,
    button::{Button, ButtonVariants},
    input::{Input, InputEvent, InputState},
    menu::{ContextMenuExt, PopupMenu},
};
use image::{Frame, RgbaImage};
use omni_core::pdf_export::{batch_range, page_indices};
use omni_core::{MediaState, Resource, ZoomState};
use pdfium_render::prelude::*;
use std::sync::atomic::AtomicBool;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs,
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
const PAGE_GAP_PX: f64 = 16.0;
const PAGE_SIDE_PAD_PX: f64 = 24.0;
/// Wheel travel (approx px) that turns one page in Single Page mode (#437).
const SINGLE_PAGE_WHEEL_STEP: f64 = 80.0;
const ZOOM_DEBOUNCE_MS: u64 = 400;
const HUD_FADE_DELAY_MS: u64 = 2000;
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

struct RasterBitmap {
    width: u32,
    height: u32,
    bgra: Vec<u8>,
}

enum WorkerReq {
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
        reply: oneshot::Sender<Result<(Vec<u8>, bool), String>>,
    },
    ExportPages {
        doc_id: u64,
        export: Export,
        reply: oneshot::Sender<Result<export::Output, String>>,
    },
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

fn run_pdfium_worker<'a>(pdfium: &'a Pdfium, rx: mpsc::Receiver<WorkerReq>) {
    let mut docs: HashMap<u64, PdfDocument<'a>> = HashMap::new();
    while let Ok(req) = rx.recv() {
        match req {
            WorkerReq::Open {
                doc_id,
                path,
                password,
                reply,
            } => {
                docs.remove(&doc_id);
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
                reply,
            } => {
                let result = docs
                    .get(&doc_id)
                    .ok_or_else(|| "PDF document closed".to_string())
                    .and_then(|doc| ocr::prepare(doc, index));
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
        }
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
            Ok(n) if n as u64 == file_size => pdfium.load_pdf_from_byte_vec(bytes, Some(password)),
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

    let mut page_sizes = Vec::with_capacity(count as usize);
    let mut max_w = 1.0_f64;
    let mut max_h = 1.0_f64;
    for i in 0..count {
        // `page_size(i)` uses `FPDF_GetPageSizeByIndexF`, reading page box dimensions
        // directly from the page dictionary without loading or rastering page contents.
        let rect = match doc.pages().page_size(i) {
            Ok(rect) => rect,
            Err(err) => {
                return OpenOutcome {
                    stamp,
                    file_size,
                    result: Err(format_pdfium_open_error(err)),
                };
            }
        };
        let w = (rect.width().value as f64).max(1.0);
        let h = (rect.height().value as f64).max(1.0);
        if !w.is_finite() || !h.is_finite() {
            return OpenOutcome {
                stamp,
                file_size,
                result: Err("PDF page has invalid dimensions".to_owned()),
            };
        }
        max_w = max_w.max(w);
        max_h = max_h.max(h);
        page_sizes.push((w, h));
    }

    let title = clean_meta_value(&doc, PdfDocumentMetadataTagType::Title);
    let author = clean_meta_value(&doc, PdfDocumentMetadataTagType::Author);
    // Logical page labels (#437): one label per page straight from the
    // document's /PageLabels tree via pdfium. Capped so a pathological
    // catalog never stalls the open; past the cap the decimal identity is
    // used, which PageLabels treats as "no logical numbering".
    const LABEL_EXTRACTION_PAGE_CAP: i32 = 4096;
    let page_labels: Vec<String> = if count as i64 <= i64::from(LABEL_EXTRACTION_PAGE_CAP) {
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

fn target_raster_dimensions(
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

fn quantize_scale_key(display_scale: f64, backing_scale: f64) -> u32 {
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
    password_input: Entity<InputState>,
    range_input: Entity<InputState>,
    export_format: Option<Format>,
    /// Local Quartz filters (#441) for plain PDF copies, scanned from the
    /// system and per-user `.qfilter` domains when a copy export opens.
    /// Empty off macOS or with none installed: the selector stays hidden.
    quartz_filters: Vec<omni_core::quartz_filters::QuartzFilter>,
    selected_quartz: Option<String>,
    scans: Option<Arc<Vec<ocr::Scan>>>,
    exporting: Option<Arc<AtomicBool>>,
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
}

impl PdfView {
    pub fn new(
        path: PathBuf,
        zoom: ZoomState,
        page: u32,
        open_url: Arc<dyn Fn(&str, &mut Window, &mut App)>,
        on_command: Arc<dyn Fn(Command, &mut Window, &mut App)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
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
            password_input,
            range_input,
            export_format: None,
            quartz_filters: Vec::new(),
            selected_quartz: None,
            scans: None,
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
            selection_model: omni_core::pdf_selection::SelectionModel::default(),
            selection_drag: None,
            link_cache: HashMap::new(),
            jump_history: omni_core::pdf_links::JumpHistory::new(page),
            open_url,
        };
        cx.on_release(|this, cx| {
            this.cancel_export();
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
            |this, w, cx| this.reload(w, cx),
        );
        this
    }

    pub fn set_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.path != path {
            self.shell.watch.set_path(path.clone());
            self.path = path;
            self.reload(window, cx);
        }
    }

    pub fn resource(&self) -> Resource {
        Resource::Media {
            path: self.path.clone(),
            state: MediaState::Pdf {
                zoom: self.zoom,
                page: self.current_page,
            },
        }
    }

    fn zoom_label(&self) -> String {
        let scale = self.current_effective_scale();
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
            self.page_labels.label_for(clamped as usize)
        })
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
            if let Some(&(w, h)) = self.page_sizes.get(self.current_page as usize) {
                rows.push(("Media Box".into(), unit.format_size(w, h)));
            }
            if let Some(entry) = self.page_info.entries.get(&(self.current_page, 0))
                && let Some((l, b, r, t)) = entry.value.crop_box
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
                .scans
                .as_ref()
                .and_then(|scans| scans.iter().find(|s| s.page == self.current_page))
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
            Timer::after(Duration::from_millis(ZOOM_DEBOUNCE_MS)).await;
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
                Timer::after(Duration::from_millis(HUD_FADE_DELAY_MS)).await;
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
        let pct = (self.current_effective_scale() * 100.0).round() as i64;
        self.zoom_input.update(cx, |input, cx| {
            input.set_value(&pct.to_string(), window, cx);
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
            self.zoom.set_scale(scale);
            let new_scale = self.current_effective_scale();
            let anchor_y = px_f64(self.viewport_bounds.size.height).max(1.0) * 0.5;
            self.adjust_scroll_for_scale_change(old_scale, new_scale, anchor_y);
            self.schedule_zoom_reraster(window, cx);
        }
        window.focus(&self.shell.focus);
        self.reveal_hud(window, cx);
        cx.notify();
    }

    /// Cancel the zoom-percentage edit (Esc or blur): revert and refocus.
    fn cancel_zoom_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.zoom_editing {
            return;
        }
        self.zoom_editing = false;
        window.focus(&self.shell.focus);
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
            input.set_value(&self.page_labels.label_for(page_num as usize), window, cx);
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
        if let Some(page_index) = self.page_labels.parse_input(&text, self.page_sizes.len()) {
            let page = page_index as u32;
            if page != self.current_page {
                self.jump(page, ScrollStrategy::Top);
            }
        }
        window.focus(&self.shell.focus);
        self.reveal_hud(window, cx);
        cx.notify();
    }

    /// Cancel the page-jump edit (Esc or blur): revert and refocus.
    fn cancel_page_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.page_editing {
            return;
        }
        self.page_editing = false;
        window.focus(&self.shell.focus);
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

    /// The PDF viewer's own command surface, matched exhaustively over its
    /// sub-enum — no wildcard fallthrough over foreign viewer verbs.
    pub fn apply_pdf_command(
        &mut self,
        cmd: crate::viewer_commands::PdfCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::viewer_commands::PdfCommand;
        match cmd {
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
                    PdfCommand::ZoomActual => self.zoom.set_actual_size(),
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
            PdfCommand::ToggleThumbnails => self.toggle_rail(Rail::Thumbnails, cx),
            PdfCommand::ToggleBookmarks => self.toggle_rail(Rail::Toc, cx),
            PdfCommand::ToggleNotes => self.toggle_rail(Rail::Notes, cx),
            PdfCommand::ToggleBookmarksRail => self.toggle_rail(Rail::Marks, cx),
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
                    self.bookmarks.toggle(self.current_page);
                    if self.rail == Some(Rail::Marks) {
                        self.rail_scroll.scroll_to_item(
                            self.bookmarks.pages().len().saturating_sub(1),
                            ScrollStrategy::Bottom,
                        );
                    }
                    self.reveal_hud(window, cx);
                }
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
            PdfCommand::ExportAllPagesAsPng => {
                let plan =
                    omni_core::media_transforms::pdf_export_plan(self.page_sizes.len(), None);
                self.start_export(Format::Png, plan.page_indices, None, window, cx);
            }
            PdfCommand::ExportPdf => self.edit_export(Format::Pdf, 1, window, cx),
            PdfCommand::ExportRotated => self.edit_export(Format::Rotate, 1, window, cx),
            PdfCommand::MergePdf => self.edit_export(Format::Merge, 1, window, cx),
            PdfCommand::ExportPng => self.edit_export(Format::Png, 1, window, cx),
            PdfCommand::ExportJpeg => self.edit_export(Format::Jpeg, 1, window, cx),
            PdfCommand::ExportText => self.edit_export(Format::Text, 1, window, cx),
            PdfCommand::ExportNotes => self.edit_export(Format::Notes, 1, window, cx),
            PdfCommand::RecognizeText => self.edit_export(
                Format::Recognize,
                self.current_page as usize + 1,
                window,
                cx,
            ),
            PdfCommand::OpenFind => self.open_search(window, cx),
            PdfCommand::FindNext => self.cycle_search(true, cx),
            PdfCommand::FindPrevious => self.cycle_search(false, cx),
            PdfCommand::CloseFind => {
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
        self.scans = None;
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
            input.set_value(range, w, cx);
            input.focus(w, cx);
        });
        cx.notify();
    }

    fn confirm_export(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(format) = self.export_format else {
            return;
        };
        let pages = match page_indices(&self.range_input.read(cx).value(), self.page_sizes.len()) {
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
        if !self.can_export(cx) {
            return;
        }
        let Some(doc) = self.doc.as_ref() else {
            return;
        };
        let doc_id = doc.id;
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = oneshot::channel();
        let next = pages.last().map(|&p| p as usize + 2).filter(|&n| {
            n <= self.page_sizes.len()
                && pages.len() == omni_core::media_transforms::PDF_EXPORT_PAGE_CAP
                && pages.windows(2).all(|p| p[1] == p[0] + 1)
                && format != Format::Merge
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
        let export = Export {
            scans: self.scans.take(),
            source: self.path.clone(),
            stamp: self.info.stamp,
            pages,
            format,
            append,
            filter,
            cancel: cancel.clone(),
        };
        if format == Format::Recognize {
            // Cold-starting Vision may take seconds. Keep the PDFium thread
            // available to render, search, or close documents during OCR.
            let sender = doc.tx.clone();
            cx.background_executor()
                .spawn(async move {
                    let _ = tx.send(export.recognize(doc_id, sender).await);
                })
                .detach();
        } else if doc
            .tx
            .send(WorkerReq::ExportPages {
                doc_id,
                export,
                reply: tx,
            })
            .is_err()
        {
            self.export_message = Some("PDF engine unavailable".into());
            cx.notify();
            return;
        }
        self.exporting = Some(cancel);
        self.export_format = None;
        self.selected_quartz = None;
        self.next_batch = None;
        self.export_message = Some(if format == Format::Recognize {
            format!("Recognizing {range}…")
        } else {
            format!("Exporting {range}…")
        });
        w.focus(&self.shell.focus);
        cx.notify();
        let generation = self.shell.watch.generation();
        cx.spawn(async move |weak, cx| {
            let result = rx
                .await
                .unwrap_or_else(|_| Err("PDF engine unavailable".into()));
            let _ = weak.update(cx, |this, cx| {
                if !this.shell.watch.fresh(generation) {
                    return;
                }
                this.exporting = None;
                this.export_message = Some(match result {
                    Ok(export::Output::Review(scans)) => {
                        this.scans = Some(scans);
                        "Check OCR accuracy before saving. Searchable copies may lose forms, links and signatures.".into()
                    }
                    Ok(export::Output::Saved(message)) => {
                        this.next_batch = next.map(|first| (format, first));
                        format!("{message} · {range}")
                    }
                    Err(reason) => reason,
                });
                cx.notify();
            });
        })
        .detach();
    }

    fn cancel_export(&mut self) {
        if let Some(cancel) = self.exporting.take() {
            cancel.store(true, Ordering::Relaxed);
        }
    }

    fn dismiss_export(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(cancel) = &self.exporting {
            cancel.store(true, Ordering::Relaxed);
            self.export_message = Some("Cancelling…".into());
        } else {
            self.export_message = None;
            self.scans = None;
            self.export_format = None;
            self.next_batch = None;
        }
        w.focus(&self.shell.focus);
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
                .child(format!(
                    "{} · New copy beside original · Up to {} pages",
                    name(&self.path),
                    if format == Format::Recognize { 10 } else { 100 }
                ))
                .child(format.description())
                .child(
                    div()
                        .text_color(cx.theme().muted_foreground)
                        .child("Enter pages in order, e.g. 3, 1-2"),
                );
            controls = controls
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Input::new(&self.range_input).small()),
                )
                .child(
                    Button::new("pdf-save-copy")
                        .small()
                        .label(if format == Format::Recognize {
                            "Recognize"
                        } else if format == Format::Merge {
                            "Choose PDF…"
                        } else {
                            "Export"
                        })
                        .on_click(cx.listener(|this, _, w, cx| this.confirm_export(w, cx))),
                );
            // Quartz filter selector (#441): plain PDF copies only, and only
            // when the machine has local filters. Off macOS this stays hidden.
            if format == Format::Pdf && !self.quartz_filters.is_empty() {
                panel = panel
                    .child("Quartz filter · restyles a copy, original untouched")
                    .child(
                        div().flex().items_center().gap_1().flex_wrap().child(
                            Button::new("pdf-quartz-none")
                                .small()
                                .label("None")
                                .when(self.selected_quartz.is_none(), |b| b.primary())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.selected_quartz = None;
                                    cx.notify();
                                })),
                        ),
                    );
                let mut options = div().flex().items_center().gap_1().flex_wrap();
                for (index, filter) in self.quartz_filters.iter().enumerate() {
                    let selected = self.selected_quartz.as_deref() == Some(filter.name.as_str());
                    options = options.child(
                        Button::new(("pdf-quartz", index))
                            .small()
                            .label(filter.name.clone())
                            .when(selected, |b| b.primary())
                            .on_click(cx.listener({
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
        if let Some(scans) = &self.scans {
            let mut review = div().id("pdf-ocr-review").h(px(148.)).overflow_y_scroll();
            for scan in scans.iter() {
                review = review
                    .child(
                        div()
                            .py_1()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(format!("Page {} · {}", scan.page + 1, scan.summary())),
                    )
                    .child(scan.text());
            }
            panel = panel.child(review);
            for (id, label, format) in [
                ("pdf-ocr-text", "Save TXT", Format::OcrText),
                ("pdf-ocr-pdf", "Searchable PDF", Format::Searchable),
            ] {
                if format == Format::Searchable && !scans.iter().all(ocr::Scan::searchable) {
                    panel = panel.child("Searchable PDF needs upright pages with ASCII text.");
                    continue;
                }
                controls = controls.child(Button::new(id).small().label(label).on_click(
                    cx.listener(move |this, _, w, cx| {
                        if let Some(scans) = &this.scans {
                            let pages = scans.iter().map(|s| s.page).collect();
                            this.start_export(format, pages, None, w, cx);
                        }
                    }),
                ));
            }
        }
        if let Some(message) = &self.export_message {
            panel = panel.child(message.clone());
        }
        if let Some((format, first)) = self.next_batch {
            controls = controls.child(
                Button::new("pdf-next-batch")
                    .small()
                    .label(format!(
                        "Pages {}…",
                        batch_range(first, self.page_sizes.len())
                    ))
                    .on_click(
                        cx.listener(move |this, _, w, cx| this.edit_export(format, first, w, cx)),
                    ),
            );
        }
        panel
            .child(
                controls.child(
                    Button::new("pdf-dismiss-export")
                        .small()
                        .label(
                            if self.export_format.is_some() || self.exporting.is_some() {
                                "Cancel"
                            } else {
                                "Dismiss"
                            },
                        )
                        .on_click(cx.listener(|this, _, w, cx| this.dismiss_export(w, cx))),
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
        window.focus(&self.shell.focus);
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
        window.focus(&self.shell.focus);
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
        // Replace the masked editor as well as its value to discard undo history.
        if password.is_some() || self.error.as_deref() == Some(ENCRYPTED_REASON) {
            self.password_input = Self::new_password_input(window, cx);
        }
        self.cancel_export();
        self.scans = None;
        self.export_format = None;
        self.next_batch = None;
        self.info = DocumentInfo::default();
        self.page_info.clear();
        self.title = None;
        self.author = None;
        self.export_message = None;
        for image in self.thumbnails.clear() {
            cx.drop_image(image, Some(window));
        }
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
                .update(cx, |input, cx| input.set_value("", window, cx));
            window.focus(&self.shell.focus);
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
        let Some(page) = self.selection_page else {
            return;
        };
        let Some(selection) = self.selection_model.selection() else {
            return;
        };
        let Some(layout) = self.selection_layout(page) else {
            return;
        };
        let text = omni_core::pdf_selection::selection_text(layout, selection);
        if text.is_empty() {
            return;
        }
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
                w.focus(&self.shell.focus);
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
        let row = (content_y.max(0.) / slot_h).floor() as usize;
        let column = if clamp_to_card {
            self.selection_drag? as usize % self.columns()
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

    fn on_mouse_down(&mut self, event: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.button != MouseButton::Left {
            return;
        }
        self.selection_press(event.position, event.modifiers.shift);
        cx.notify();
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.selection_release();
    }

    fn on_scroll_wheel(
        &mut self,
        event: &ScrollWheelEvent,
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
        self.selection_drag_to(event.position, event.dragging());
        if self.probed && self.error.is_none() && !self.page_sizes.is_empty() {
            self.reveal_hud(window, cx);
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
        if let Some(links) = self.link_cache.get(&page_u32) {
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
                        .on_click(cx.listener(move |this, _, w, cx| {
                            this.activate_link(&target, w, cx);
                        })),
                );
            }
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

    fn toggle_rail(&mut self, rail: Rail, cx: &mut Context<Self>) {
        self.rail = (self.rail != Some(rail)).then_some(rail);
        if self.rail == Some(Rail::Thumbnails) {
            self.rail_scroll
                .scroll_to_item_strict(self.current_page as usize, ScrollStrategy::Center);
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
            Rail::Thumbnails => (self.page_labels.label_for(index), index as u32),
            Rail::Toc => self.info.bookmarks[index].clone(),
            Rail::Marks => {
                let page = self.bookmarks.pages()[index];
                (self.page_labels.label_for(page as usize), page)
            }
            Rail::Notes => unreachable!(),
        };
        // TOC outline and personal-bookmark jumps feed the Go Back / Go
        // Forward jump history (#436); thumbnail navigation is plain paging
        // and does not.
        let records_history = rail == Rail::Toc || rail == Rail::Marks;
        let mut row = div()
            .id(("pdf-rail-row", index))
            .flex()
            .flex_col()
            .p_1()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .overflow_hidden()
            .when(page == self.current_page, |el| el.bg(cx.theme().accent))
            .on_click(cx.listener(move |this, _, w, cx| {
                if records_history {
                    this.jump_history.visit(page);
                }
                this.jump(page, ScrollStrategy::Top);
                w.focus(&this.shell.focus);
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
            row = row.h(px(140.)).child(slot);
        } else {
            row = row
                .h(px(34.))
                .child(div().w_full().truncate().child(format!(
                    "{} · {label}",
                    self.page_labels.label_for(page as usize)
                )));
            return row.into_any_element();
        }
        row.child(label).into_any_element()
    }

    fn render_rail(&mut self, rail: Rail, cx: &mut Context<Self>) -> AnyElement {
        let (heading, count) = match rail {
            Rail::Thumbnails => ("Pages", self.page_sizes.len()),
            Rail::Toc => ("Table of Contents", self.info.bookmarks.len()),
            Rail::Marks => ("Bookmarks", self.bookmarks.pages().len()),
            Rail::Notes => ("Annotations and forms", 0),
        };
        let body = if rail == Rail::Notes {
            let mut notes = div()
                .id("pdf-notes")
                .size_full()
                .overflow_y_scroll()
                .p_2()
                .child(format!("Page {} · Read only", self.current_page + 1));
            if let Some(info) = self.page_info.get((self.current_page, 0)) {
                if info.notes.is_empty() {
                    notes = notes.child("No annotations");
                }
                for text in &info.notes {
                    notes = notes.child(
                        div()
                            .py_2()
                            .border_b_1()
                            .border_color(cx.theme().border)
                            .child(text.clone()),
                    );
                }
            }
            notes.into_any_element()
        } else if count == 0 {
            let empty = match rail {
                Rail::Toc => "No table of contents",
                Rail::Marks => "No bookmarks yet. Press ⌘B on a page to add one.",
                _ => "Nothing to show",
            };
            div().p_2().child(empty).into_any_element()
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
                list.track_scroll(self.rail_scroll.clone())
                    .into_any_element()
            } else {
                list.into_any_element()
            }
        };
        div()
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
                    .child(heading)
                    .child(
                        Button::new("pdf-close-rail")
                            .xsmall()
                            .label("×")
                            .tooltip("Close Sidebar")
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.toggle_rail(rail, cx)),
                            ),
                    ),
            )
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    fn render_hud_overlay(&self, w: &Window, cx: &mut Context<Self>) -> AnyElement {
        if (!self.hud_visible && !self.search_open)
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
            .child(
                Button::new("pdf-prev-page")
                    .xsmall()
                    .label("‹")
                    .disabled(at_first)
                    .tooltip(prev_page_tip)
                    .on_click(run(cmd(PdfCommand::PreviousPage))),
            )
            .child(if page_editing {
                div()
                    .key_context(crate::command_registry::KEY_CTX_PDF_EDIT_INPUT)
                    .w(px(56.))
                    .child(Input::new(&self.page_input).xsmall())
                    .into_any_element()
            } else {
                div()
                    .id("pdf-page-label")
                    .cursor_pointer()
                    .min_w(px(64.))
                    .text_color(cx.theme().foreground)
                    .on_click(cx.listener(|this, _, w, cx| this.begin_page_edit(w, cx)))
                    .child(page_indicator(
                        &self.page_labels,
                        self.current_page,
                        total_pages,
                    ))
                    .into_any_element()
            })
            .child(
                Button::new("pdf-next-page")
                    .xsmall()
                    .label("›")
                    .disabled(at_last)
                    .tooltip(next_page_tip)
                    .on_click(run(cmd(PdfCommand::NextPage))),
            )
            .child(div().w(px(1.)).h(px(16.)).bg(cx.theme().border))
            .child(
                Button::new("pdf-zoom-out")
                    .xsmall()
                    .label("-")
                    .on_click(run(cmd(PdfCommand::ZoomOut))),
            )
            .child(if zoom_editing {
                div()
                    .key_context(crate::command_registry::KEY_CTX_PDF_EDIT_INPUT)
                    .w(px(64.))
                    .child(Input::new(&self.zoom_input).xsmall())
                    .into_any_element()
            } else {
                div()
                    .id("pdf-zoom-label")
                    .cursor_pointer()
                    .min_w(px(64.))
                    .text_color(cx.theme().foreground)
                    .on_click(cx.listener(|this, _, w, cx| this.begin_zoom_edit(w, cx)))
                    .child(zoom_label)
                    .into_any_element()
            })
            .child(
                Button::new("pdf-zoom-in")
                    .xsmall()
                    .label("+")
                    .on_click(run(cmd(PdfCommand::ZoomIn))),
            )
            .child(div().w(px(1.)).h(px(16.)).bg(cx.theme().border))
            .child(
                Button::new("pdf-fit-width")
                    .xsmall()
                    .label("Fit Width")
                    .on_click(run(cmd(PdfCommand::ZoomFit))),
            )
            .child(
                Button::new("pdf-fit-page")
                    .xsmall()
                    .label("Fit Page")
                    .on_click(run(cmd(PdfCommand::ZoomFitPage))),
            )
            .child(div().w(px(1.)).h(px(16.)).bg(cx.theme().border))
            .child(
                Button::new("pdf-open-preview")
                    .xsmall()
                    .label("Open in Preview")
                    .on_click(run(cmd(PdfCommand::OpenInPreview))),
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
                        .child(Input::new(&self.search_input).xsmall()),
                )
                .when(!count_label.is_empty(), |el| {
                    el.child(
                        div()
                            .min_w(px(36.))
                            .text_color(cx.theme().muted_foreground)
                            .child(count_label),
                    )
                })
                .child(
                    Button::new("pdf-match-prev")
                        .xsmall()
                        .label("‹")
                        .disabled(!has_matches)
                        .tooltip(match_prev_tip)
                        .on_click(move |_, w, cx| {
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
                    Button::new("pdf-match-next")
                        .xsmall()
                        .label("›")
                        .disabled(!has_matches)
                        .tooltip(match_next_tip)
                        .on_click(move |_, w, cx| {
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
                    Button::new("pdf-search-close")
                        .xsmall()
                        .label("×")
                        .tooltip(find_close_tip)
                        .on_click(move |_, w, cx| {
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
            |el, delta| el.opacity(0.25 + 0.75 * delta),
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

impl Focusable for PdfView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.shell.focus.clone()
    }
}

impl Render for PdfView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let run_cb = self.shell.workspace_run.clone();
        // #350: the context-menu Copy entry appears only while a drag text
        // selection exists (dynamic-entry precedent from the Files menu).
        let has_selection = !self.info.protected
            && self.selection_page.is_some()
            && self
                .selection_model
                .selection()
                .is_some_and(|s| s.end > s.start);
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
                    Command::Viewer(ViewerCommand::Pdf(PdfCommand::CopySelection,))
                ) {
                    return has_selection;
                }
                matches!(c, Command::Viewer(ViewerCommand::Pdf(_)))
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
                    .child(Input::new(&self.password_input).small())
                    .child(
                        Button::new("pdf-unlock")
                            .small()
                            .label("Unlock for Viewing")
                            .on_click(cx.listener(|this, _, w, cx| this.unlock(w, cx))),
                    )
                    .into_any_element()
            });
            crate::viewer_shell::render_error_card(
                &name(&self.path),
                &["Format: PDF".to_owned()],
                encrypted_extra,
                None,
                &reason,
                |this, w, cx| this.reload(w, cx),
                &self.shell,
                cx,
            )
        } else if !self.probed || self.page_sizes.is_empty() {
            div().size_full().into_any_element()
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
            .track_scroll(self.scroll.clone())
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

        let surface = self
            .shell
            .surface("pdf-viewer-surface", crate::command_registry::KEY_CTX_PDF)
            .flex()
            .flex_col()
            .relative()
            .overflow_hidden()
            .bg(cx.theme().muted)
            .on_scroll_wheel(cx.listener(Self::on_scroll_wheel))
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
                        el.child(self.render_rail(rail, cx))
                    })
                    .child(page_area),
            )
            .child(self.render_hud_overlay(window, cx));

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
                doc_id: 9500,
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
                doc_id: 9500,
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

        worker.tx.send(WorkerReq::Close { doc_id: 9500 }).unwrap();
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
                assert!(this.bookmarks.pages().is_empty());
                this.apply_pdf_command(PdfCommand::ToggleBookmark, window, cx);
                assert_eq!(this.bookmarks.pages(), &[0]);
                this.apply_pdf_command(PdfCommand::ToggleBookmarksRail, window, cx);
                assert_eq!(this.rail, Some(Rail::Marks));
                this.apply_pdf_command(PdfCommand::ToggleBookmark, window, cx);
                assert!(
                    this.bookmarks.pages().is_empty(),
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
                    input.set_value("ii", window, cx);
                });
                this.commit_page_edit(window, cx);
                assert_eq!(this.current_page, 2, "label `ii` jumps to page 3");
                assert!(!this.page_editing);

                // Decimal input keeps its old clamping behavior.
                this.page_editing = true;
                this.page_input.update(cx, |input, cx| {
                    input.set_value("9999", window, cx);
                });
                this.commit_page_edit(window, cx);
                assert_eq!(this.current_page, 4);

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
                scans: None,
                source: pdf_path.clone(),
                stamp: opened.info.stamp,
                pages,
                format,
                append: (format == Format::Merge).then(|| pdf_path.clone()),
                filter: None,
                cancel: Arc::new(AtomicBool::new(cancelled)),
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
                reply: tx,
            })
            .unwrap();
        assert!(
            smol::block_on(rx)
                .unwrap()
                .unwrap_err()
                .contains("already contains text")
        );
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
            scans: None,
            source: pdf_path,
            stamp: opened.info.stamp,
            pages: plan.page_indices,
            format: Format::Png,
            append: None,
            filter: None,
            cancel: Arc::new(AtomicBool::new(false)),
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
                scans: None,
                source: pdf_path.clone(),
                stamp: opened.info.stamp,
                pages,
                format: Format::Pdf,
                append: None,
                filter,
                cancel: Arc::new(AtomicBool::new(cancelled)),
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
}
