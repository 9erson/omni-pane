use super::{Command, name};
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
    button::Button,
    input::{Input, InputEvent, InputState},
    menu::{ContextMenuExt, PopupMenu, PopupMenuItem},
};
use image::{Frame, RgbaImage};
use omni_core::{MediaState, Resource, ZoomState};
use pdfium_render::prelude::*;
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
    time::{Duration, SystemTime},
};

pub const PAGE_CACHE_BUDGET_BYTES: usize = 48 * 1024 * 1024;
/// Byte budget for the per-page text-layout LRU (separate from the bitmap LRU).
const TEXT_LAYOUT_BUDGET_BYTES: usize = 4 * 1024 * 1024;
const MAX_PAGE_BITMAP_BYTES: usize = 16 * 1024 * 1024;
const MAX_PAGE_BITMAP_DIM: u32 = 4096;
const PAGE_GAP_PX: f64 = 16.0;
const PAGE_SIDE_PAD_PX: f64 = 24.0;
const ZOOM_DEBOUNCE_MS: u64 = 400;
const HUD_FADE_DELAY_MS: u64 = 2000;
const ENGINE_NOT_FOUND_REASON: &str = "PDF engine not found";
const ENCRYPTED_REASON: &str = "Encrypted PDFs are not supported yet";

type FileStamp = Option<(SystemTime, u64)>;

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

fn shared_stamp(stamp: FileStamp) -> crate::file_watch::Stamp {
    crate::file_watch::Stamp::from_tuple(stamp)
}

fn short_io_error(err: &std::io::Error) -> String {
    crate::file_watch::short_error(&err.to_string(), "Unable to read PDF")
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

struct OpenedPdf {
    page_sizes: Vec<(f64, f64)>,
    max_page_width: f64,
    max_page_height: f64,
    title: Option<String>,
    author: Option<String>,
}

struct OpenOutcome {
    stamp: FileStamp,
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
        reply: oneshot::Sender<Option<omni_core::pdf_selection::PageTextLayout>>,
    },
    Close {
        doc_id: u64,
    },
    ExportPages {
        doc_id: u64,
        jobs: Vec<ExportJob>,
        reply: oneshot::Sender<Result<usize, String>>,
    },
}

/// One page raster job of a PNG page export: rasterize `page_index` at
/// `pixel_w` x `pixel_h` and write it to `path`.
struct ExportJob {
    page_index: u32,
    pixel_w: u32,
    pixel_h: u32,
    path: PathBuf,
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
        PdfiumError::IoError(io) => short_io_error(&io),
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
                reply,
            } => {
                docs.remove(&doc_id);
                let outcome = open_document_in_worker(pdfium, &mut docs, doc_id, &path);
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
                    Some(doc) => extract_page_text_in_worker(doc, page_index),
                    None => None,
                };
                if active_gen.load(Ordering::Relaxed) == expected_gen {
                    let _ = reply.send(result);
                }
            }
            WorkerReq::Close { doc_id } => {
                docs.remove(&doc_id);
            }
            WorkerReq::ExportPages {
                doc_id,
                jobs,
                reply,
            } => {
                let result = match docs.get(&doc_id) {
                    Some(doc) => export_pages_in_worker(doc, &jobs),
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
) -> OpenOutcome {
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(err) => {
            return OpenOutcome {
                stamp: None,
                file_size: 0,
                result: Err(short_io_error(&err)),
            };
        }
    };
    if !meta.is_file() {
        return OpenOutcome {
            stamp: None,
            file_size: 0,
            result: Err("Not a regular file".to_owned()),
        };
    }
    let file_size = meta.len();
    let stamp = meta.modified().ok().map(|m| (m, file_size));
    if file_size == 0 {
        return OpenOutcome {
            stamp,
            file_size,
            result: Err("File is empty".to_owned()),
        };
    }

    let doc = match pdfium.load_pdf_from_file(path, None) {
        Ok(doc) => doc,
        Err(err) => {
            return OpenOutcome {
                stamp,
                file_size,
                result: Err(format_pdfium_open_error(err)),
            };
        }
    };

    // Any standard security handler revision other than Unprotected (-1) indicates encryption.
    if !matches!(
        doc.permissions().security_handler_revision(),
        Ok(PdfSecurityHandlerRevision::Unprotected)
    ) {
        return OpenOutcome {
            stamp,
            file_size,
            result: Err(ENCRYPTED_REASON.to_owned()),
        };
    }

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
    docs.insert(doc_id, doc);

    OpenOutcome {
        stamp,
        file_size,
        result: Ok(OpenedPdf {
            page_sizes,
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

/// Rasterize each export job's page at its fixed pixel size and write it as a
/// sibling PNG, stopping at the first failure. Returns the number of pages
/// written when every job succeeded.
fn export_pages_in_worker(doc: &PdfDocument<'_>, jobs: &[ExportJob]) -> Result<usize, String> {
    for job in jobs {
        let idx =
            u16::try_from(job.page_index).map_err(|_| "Page index out of bounds".to_owned())?;
        let page = doc
            .pages()
            .get(idx)
            .map_err(|_| format!("Unable to load page {}", job.page_index + 1))?;
        let config = PdfRenderConfig::new()
            .set_fixed_size(job.pixel_w.max(1) as i32, job.pixel_h.max(1) as i32)
            .set_format(PdfBitmapFormat::BGRA)
            .set_reverse_byte_order(false);
        let bitmap = page
            .render_with_config(&config)
            .map_err(|_| format!("Unable to render page {}", job.page_index + 1))?;
        let width = bitmap.width().max(1) as u32;
        let height = bitmap.height().max(1) as u32;
        // The raster is BGRA for GPUI; PNG wants RGBA, so swap R and B.
        let mut rgba = bitmap.as_raw_bytes().to_vec();
        for pixel in rgba.chunks_exact_mut(4) {
            pixel.swap(0, 2);
        }
        let img = RgbaImage::from_raw(width, height, rgba)
            .ok_or_else(|| "Invalid raster buffer".to_owned())?;
        // Exclusive create: a raced second export fails instead of
        // overwriting the first run's PNG (the planned paths are only
        // collision-checked at plan time, which is TOCTOU-racy).
        omni_core::media_transforms::write_png_exclusive(img, &job.path)
            .map_err(|err| format!("Unable to write PNG: {err}"))?;
    }
    Ok(jobs.len())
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

/// Parse a HUD page-jump field (`"12"`, `"12 of 50"`) into a clamped zero-based
/// page index. The leading integer wins; out-of-range pages clamp to the ends.
fn parse_page_number(text: &str, total_pages: usize) -> Option<usize> {
    if total_pages == 0 {
        return None;
    }
    let token = text.trim().split_whitespace().next()?;
    let page: u64 = token.parse().ok()?;
    Some((page.max(1) as usize).min(total_pages) - 1)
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

pub struct PdfView {
    path: PathBuf,
    zoom: ZoomState,
    current_page: u32,
    pending_scroll_page: Option<u32>,
    pinned_scroll_y: Option<Option<f32>>,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    viewport_bounds: Bounds<Pixels>,
    backing_scale: f64,

    doc: Option<Arc<PdfDocHandle>>,
    worker: Option<PdfWorker>,
    page_sizes: Vec<(f64, f64)>,
    max_page_width: f64,
    max_page_height: f64,
    title: Option<String>,
    author: Option<String>,
    file_size: u64,
    probed: bool,
    watch: crate::file_watch::FileWatch,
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
    /// Transient pill message (e.g. PNG export completion), shown while the
    /// HUD is visible.
    hud_message: Option<String>,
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

    /// The owning tab's dispatch path: activation-before-dispatch on this
    /// tab, so surface menus act on their own tab in background panes.
    pub(crate) workspace_run: Option<Arc<dyn Fn(Command, &mut Window, &mut App)>>,
}

impl PdfView {
    pub fn new(
        path: PathBuf,
        zoom: ZoomState,
        page: u32,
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

        let watch = crate::file_watch::FileWatch::for_path(path.clone());
        let mut this = Self {
            path,
            zoom,
            current_page: page,
            pending_scroll_page: (page > 0).then_some(page),
            pinned_scroll_y: (page > 0).then_some(None),
            focus: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            viewport_bounds: Bounds::default(),
            backing_scale: (window.scale_factor() as f64).clamp(1.0, 2.0),
            doc: None,
            worker: None,
            page_sizes: Vec::new(),
            max_page_width: 612.0,
            max_page_height: 792.0,
            title: None,
            author: None,
            file_size: 0,
            probed: false,
            watch,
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
            hud_message: None,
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
            workspace_run: Some(on_command),
        };
        cx.on_release(|this, cx| {
            this.doc = None;
            for img in this.page_cache.clear() {
                cx.drop_image(img, None);
            }
        })
        .detach();
        this.reload(window, cx);
        crate::file_watch::poll_loop(window, cx);
        this
    }

    pub fn set_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.path != path {
            self.watch.set_path(path.clone());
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

    pub(super) fn footer_page(&self) -> Option<usize> {
        (self.probed && !self.page_sizes.is_empty())
            .then(|| (self.current_page as usize + 1).min(self.page_sizes.len()))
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

    fn fit_available_width(&self) -> f64 {
        let vw = px_f64(self.viewport_bounds.size.width);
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
        let generation = self.watch.generation();
        self.zoom_debounce = Some(cx.spawn_in(window, async move |weak, cx| {
            Timer::after(Duration::from_millis(ZOOM_DEBOUNCE_MS)).await;
            let _ = weak.update_in(cx, |this, window, cx| {
                if !this.watch.fresh(generation) {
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

    fn step_page(&mut self, delta: i32, window: &mut Window, cx: &mut Context<Self>) {
        if !self.probed || self.error.is_some() || self.page_sizes.is_empty() {
            return;
        }
        let last = (self.page_sizes.len() - 1) as i64;
        let next = ((self.current_page as i64) + (delta as i64)).clamp(0, last) as u32;
        self.current_page = next;
        self.pinned_scroll_y = Some(None);
        self.scroll
            .scroll_to_item_strict(next as usize, ScrollStrategy::Top);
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
        window.focus(&self.focus);
        self.reveal_hud(window, cx);
        cx.notify();
    }

    /// Cancel the zoom-percentage edit (Esc or blur): revert and refocus.
    fn cancel_zoom_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.zoom_editing {
            return;
        }
        self.zoom_editing = false;
        window.focus(&self.focus);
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
        let page_num = (self.current_page + 1).min(self.page_sizes.len() as u32);
        self.page_input.update(cx, |input, cx| {
            input.set_value(&page_num.to_string(), window, cx);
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
        if let Some(page_index) = parse_page_number(&text, self.page_sizes.len()) {
            let page = page_index as u32;
            if page != self.current_page {
                self.current_page = page;
                self.pinned_scroll_y = Some(None);
                self.scroll
                    .scroll_to_item_strict(page_index, ScrollStrategy::Top);
            }
        }
        window.focus(&self.focus);
        self.reveal_hud(window, cx);
        cx.notify();
    }

    /// Cancel the page-jump edit (Esc or blur): revert and refocus.
    fn cancel_page_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.page_editing {
            return;
        }
        self.page_editing = false;
        window.focus(&self.focus);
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
            PdfCommand::ExportCurrentPageAsPng => self.export_pages(false, cx),
            PdfCommand::ExportAllPagesAsPng => self.export_pages(true, cx),
            PdfCommand::OpenFind => self.open_search(window, cx),
            PdfCommand::FindNext => self.cycle_search(true, cx),
            PdfCommand::FindPrevious => self.cycle_search(false, cx),
            PdfCommand::CloseFind => {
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

    /// Export pages as sibling PNGs on the pdfium worker thread. `all` false
    /// rasterizes only the page being viewed; true rasterizes the whole
    /// document capped at [`omni_core::media_transforms::PDF_EXPORT_PAGE_CAP`]
    /// pages. The completion (or failure) is reported in the HUD pill.
    fn export_pages(&mut self, all: bool, cx: &mut Context<Self>) {
        if !self.probed || self.error.is_some() {
            // A failed-open tab has nothing to export; say so instead of
            // silently no-oping.
            self.hud_message = Some("PDF failed to open; export unavailable".to_owned());
            self.reveal_hud_in(cx);
            cx.notify();
            return;
        }
        if self.page_sizes.is_empty() {
            return;
        }
        let (Some(doc), Some(worker)) = (self.doc.clone(), self.worker.clone()) else {
            return;
        };
        let plan = omni_core::media_transforms::pdf_export_plan(
            self.page_sizes.len(),
            (!all).then_some(self.current_page),
        );
        // Per-page naming from the actual page index (1-based), so exporting
        // page k writes `stem-page-k.png` and separate exports never collide.
        let mut jobs = Vec::with_capacity(plan.page_indices.len());
        for &page_index in &plan.page_indices {
            let Some(path) = omni_core::media_transforms::output_path(
                &self.path,
                omni_core::media_transforms::MediaPreset::ExportPageAsPng {
                    page: page_index as usize + 1,
                },
            ) else {
                self.hud_message = Some("PNG export failed: unreadable file name".to_owned());
                self.reveal_hud_in(cx);
                cx.notify();
                return;
            };
            let (page_w, page_h) = self.page_sizes[page_index as usize];
            jobs.push(ExportJob {
                page_index,
                // 2x page scale: page points rounded to whole pixels, doubled.
                pixel_w: (page_w * 2.0).round().max(1.0) as u32,
                pixel_h: (page_h * 2.0).round().max(1.0) as u32,
                path,
            });
        }
        let truncated = plan.truncated;
        let doc_id = doc.id;
        let out_dir = self
            .path
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_default();

        let work = cx.background_executor().spawn(async move {
            let (tx, rx) = oneshot::channel();
            worker
                .tx
                .send(WorkerReq::ExportPages {
                    doc_id,
                    jobs,
                    reply: tx,
                })
                .err()?;
            rx.await.ok()
        });

        cx.spawn(async move |weak, cx| {
            let outcome = work.await;
            let _ = weak.update(cx, |this, cx| {
                this.hud_message = Some(match outcome {
                    Some(Ok(written)) => omni_core::media_transforms::pdf_export_summary(
                        &out_dir, written, truncated,
                    ),
                    Some(Err(reason)) => format!("PNG export failed: {reason}"),
                    None => "PNG export failed: PDF engine unavailable".to_owned(),
                });
                this.reveal_hud_in(cx);
                cx.notify();
            });
        })
        .detach();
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
        window.focus(&self.focus);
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
        self.current_page = page;
        self.pinned_scroll_y = Some(None);
        self.scroll
            .scroll_to_item_strict(page as usize, ScrollStrategy::Center);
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

        let generation = self.watch.generation();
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
                if !this.watch.fresh(generation)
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
                        this.current_page = target_page;
                        this.pinned_scroll_y = Some(None);
                        this.scroll
                            .scroll_to_item_strict(target_page as usize, ScrollStrategy::Center);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.watch.bump();
        let generation = self.watch.generation();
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
            window.focus(&self.focus);
        }

        for img in self.page_cache.clear() {
            cx.drop_image(img, Some(window));
        }
        self.text_cache.clear();
        self.text_in_flight.clear();

        let path = self.path.clone();
        let doc_id = NEXT_DOC_ID.fetch_add(1, Ordering::Relaxed);
        let work = cx.background_executor().spawn(async move {
            let worker = match ensure_engine() {
                Ok(worker) => worker,
                Err(reason) => {
                    let meta = fs::metadata(&path).ok();
                    let file_size = meta.as_ref().map_or(0, fs::Metadata::len);
                    let stamp = meta.and_then(|m| Some((m.modified().ok()?, file_size)));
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
                    reply: tx,
                })
                .is_err()
            {
                return (
                    None,
                    OpenOutcome {
                        stamp: None,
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
                        stamp: None,
                        file_size: 0,
                        result: Err("PDF worker disconnected".to_owned()),
                    },
                ),
            }
        });

        cx.spawn_in(window, async move |weak, cx| {
            let (handles, outcome) = work.await;
            let _ = weak.update_in(cx, |this, window, cx| {
                if !this.watch.fresh(generation) {
                    return;
                }
                this.backing_scale = (window.scale_factor() as f64).clamp(1.0, 2.0);
                this.watch.observe(shared_stamp(outcome.stamp));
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
                        this.title = opened.title;
                        this.author = opened.author;
                        this.error = None;
                        if need_scroll {
                            this.pinned_scroll_y = Some(None);
                            this.scroll
                                .scroll_to_item_strict(clamped_page as usize, ScrollStrategy::Top);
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
                let computed = ((probe_y / ih).floor() as usize).min(item_count - 1) as u32;
                if computed != self.current_page {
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
            let key = (page_ix as u32, scale_key);
            if self.page_cache.contains(key) || self.in_flight.contains(&key) {
                continue;
            }
            self.spawn_page_raster(page_ix as u32, scale_key, raster_display_scale, window, cx);
        }

        // Schedule text-layout extraction for the same visible window ±1.
        for page_ix in visible_range
            .clone()
            .chain(start..visible_range.start)
            .chain(visible_range.end..end)
        {
            let page = page_ix as u32;
            if page >= self.page_sizes.len() as u32
                || self.text_cache.contains((page, 0))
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
        let (pixel_w, pixel_h) =
            target_raster_dimensions(page_w, page_h, display_scale, self.backing_scale);
        let key = (page_index, scale_key);
        self.in_flight.insert(key);

        let generation = self.watch.generation();
        let raster_gen = self.raster_generation;
        let active_gen = self.active_raster_gen.clone();
        let doc_id = doc.id;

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
            let buf = RgbaImage::from_raw(bitmap.width, bitmap.height, bitmap.bgra)?;
            let render_image = Arc::new(RenderImage::new([Frame::new(buf)]));
            Some((bitmap.width, bitmap.height, render_image))
        });

        cx.spawn_in(window, async move |weak, cx| {
            let outcome = work.await;
            let _ = weak.update_in(cx, |this, window, cx| {
                this.in_flight.remove(&key);
                if !this.watch.fresh(generation) || this.raster_generation != raster_gen {
                    if let Some((_, _, image)) = outcome {
                        cx.drop_image(image, Some(window));
                    }
                    return;
                }
                if let Some((w, h, image)) = outcome {
                    let evicted = this.page_cache.insert(key, w, h, image);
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

        let generation = self.watch.generation();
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
            let _ = weak.update_in(cx, |this, _window, _cx| {
                this.text_in_flight.remove(&page_index);
                let fresh = this.watch.fresh(generation) && this.raster_generation == raster_gen;
                if let (true, Some(layout)) = (fresh, outcome) {
                    // Rough resident-size estimate: text bytes plus per-char boxes.
                    let bytes = layout.text.len().max(1) + layout.chars.len() * 32;
                    this.text_cache
                        .insert((page_index, 0), (bytes / 4).max(1) as u32, 1, layout);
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
        let vw = px_f64(self.viewport_bounds.size.width).max(1.0);
        let row_w = vw.max((self.max_page_width * scale).round() + PAGE_SIDE_PAD_PX);
        let offset = self.scroll.0.borrow().base_handle.offset();
        let scroll_left = (-px_f64(offset.x)).max(0.0);
        let scroll_top = (-px_f64(offset.y)).max(0.0);
        let x = px_f64(position.x - self.viewport_bounds.origin.x);
        let y = px_f64(position.y - self.viewport_bounds.origin.y);
        let content_y = y + scroll_top;
        if content_y < 0.0 {
            if !clamp_to_card {
                return None;
            }
            // Above the first page: clamped drags snap to its top edge.
            let (pw, ph) = self.page_sizes[0];
            let dw = (pw * scale).round().max(1.0);
            let dh = (ph * scale).round().max(1.0);
            return page_point_in_card(
                dw,
                dh,
                row_w,
                slot_h,
                scroll_left,
                scroll_top,
                x,
                y,
                0,
                clamp_to_card,
            )
            .map(|(rx, ry)| (0, rx, ry));
        }
        let row = (content_y / slot_h).floor() as usize;
        let (pw, ph) = *self.page_sizes.get(row)?;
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
        Some((row, rx, ry))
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

    fn render_page_row(&mut self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let scale = self.current_effective_scale();
        let slot_h = self.slot_height_for_scale(scale);
        let vw = px_f64(self.viewport_bounds.size.width).max(1.0);
        let row_w = vw.max((self.max_page_width * scale).round() + PAGE_SIDE_PAD_PX);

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
                        (self.watch.generation() << 16) | (index as u64),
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
            let run_cb = self.workspace_run.clone();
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
                    .child(format!("{page_num} of {total_pages}"))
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

        if let Some(message) = self.hud_message.clone() {
            pill = pill
                .child(div().w(px(1.)).h(px(16.)).bg(cx.theme().border))
                .child(div().text_color(cx.theme().muted_foreground).child(message));
        }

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
            let run_find_prev = self.workspace_run.clone();
            let run_find_next = self.workspace_run.clone();
            let run_close = self.workspace_run.clone();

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

    fn render_error_card(&self, reason: &str, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let card_bg = cx.theme().muted;
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .p_6()
            .child(
                div()
                    .max_w(px(420.))
                    .p_4()
                    .rounded_md()
                    .border_1()
                    .border_color(border)
                    .bg(card_bg)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(name(&self.path)),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(muted)
                            .child("Format: PDF"),
                    )
                    .child(div().text_color(cx.theme().danger).child(reason.to_owned()))
                    .child(
                        div()
                            .mt_1()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("pdf-retry")
                                    .small()
                                    .label("Retry")
                                    .on_click(cx.listener(|this, _, w, cx| this.reload(w, cx))),
                            )
                            .child(
                                Button::new("pdf-reveal")
                                    .small()
                                    .label("Show in Finder")
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        if let Some(run) = &this.workspace_run {
                                            run(Command::ShowInFinder, w, cx);
                                        }
                                    })),
                            )
                            .child(
                                Button::new("pdf-open-with")
                                    .small()
                                    .label("Open With…")
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        if let Some(run) = &this.workspace_run {
                                            run(Command::OpenWith, w, cx);
                                        }
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }
}

impl crate::file_watch::Watched for PdfView {
    fn watch(&self) -> &crate::file_watch::FileWatch {
        &self.watch
    }
    fn watch_mut(&mut self) -> &mut crate::file_watch::FileWatch {
        &mut self.watch
    }
    fn changed_on_disk(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.reload(w, cx);
    }
}

impl Focusable for PdfView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for PdfView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let run_cb = self.workspace_run.clone();
        // #350: the context-menu Copy entry appears only while a drag text
        // selection exists (dynamic-entry precedent from the Files menu).
        let has_selection = self.selection_page.is_some()
            && self
                .selection_model
                .selection()
                .is_some_and(|s| s.end > s.start);
        let context_menu =
            move |mut menu: PopupMenu, w: &mut Window, _: &mut Context<PopupMenu>| {
                use crate::viewer_commands::{PdfCommand, ViewerCommand};
                let pdf = |c| Command::Viewer(ViewerCommand::Pdf(c));
                for (label, cmd) in [
                    ("Zoom In", pdf(PdfCommand::ZoomIn)),
                    ("Zoom Out", pdf(PdfCommand::ZoomOut)),
                    ("Fit Width", pdf(PdfCommand::ZoomFit)),
                    ("Fit Page", pdf(PdfCommand::ZoomFitPage)),
                    ("Actual Size (100%)", pdf(PdfCommand::ZoomActual)),
                ] {
                    let run_cb = run_cb.clone();
                    menu = menu.item(
                        PopupMenuItem::new(super::commands::shortcut_label(label, cmd, w))
                            .on_click(move |_, w, cx| {
                                if let Some(run) = &run_cb {
                                    run(cmd, w, cx);
                                }
                            }),
                    );
                }
                menu = menu.separator();
                for (label, cmd) in [
                    ("Next Page", pdf(PdfCommand::NextPage)),
                    ("Previous Page", pdf(PdfCommand::PreviousPage)),
                ] {
                    let run_cb = run_cb.clone();
                    menu = menu.item(
                        PopupMenuItem::new(super::commands::shortcut_label(label, cmd, w))
                            .on_click(move |_, w, cx| {
                                if let Some(run) = &run_cb {
                                    run(cmd, w, cx);
                                }
                            }),
                    );
                }
                let run_open = run_cb.clone();
                if has_selection {
                    let run_copy = run_cb.clone();
                    menu = menu.separator().item(
                        PopupMenuItem::new(super::commands::shortcut_label(
                            "Copy",
                            pdf(PdfCommand::CopySelection),
                            w,
                        ))
                        .on_click(move |_, w, cx| {
                            if let Some(run) = &run_copy {
                                run(pdf(PdfCommand::CopySelection), w, cx);
                            }
                        }),
                    );
                }
                menu = menu
                    .separator()
                    .item(
                        PopupMenuItem::new("Open in Preview").on_click(move |_, w, cx| {
                            if let Some(run) = &run_open {
                                run(pdf(PdfCommand::OpenInPreview), w, cx);
                            }
                        }),
                    );
                // #326: standardized unified external-handoff commands; every
                // item rides the owning tab's dispatch path
                // (activation-before-dispatch) so a background pane's menu
                // acts on its own tab.
                let run_reveal = run_cb.clone();
                let run_open_with = run_cb.clone();
                menu = menu
                    .separator()
                    .item(
                        PopupMenuItem::new("Show in Finder").on_click(move |_, w, cx| {
                            if let Some(run) = &run_reveal {
                                run(Command::ShowInFinder, w, cx);
                            }
                        }),
                    );
                menu.item(PopupMenuItem::new("Open With…").on_click(move |_, w, cx| {
                    if let Some(run) = &run_open_with {
                        run(Command::OpenWith, w, cx);
                    }
                }))
            };

        let content: AnyElement = if let Some(reason) = self.error.clone() {
            self.render_error_card(&reason, cx)
        } else if !self.probed || self.page_sizes.is_empty() {
            div().size_full().into_any_element()
        } else {
            let count = self.page_sizes.len();
            let weak = cx.weak_entity();
            uniform_list(
                ("pdf-pages-list", self.watch.generation()),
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
            .on_mouse_down(gpui::MouseButton::Left, cx.listener(Self::on_mouse_down))
            .child(content);

        let surface = div()
            .id("pdf-viewer-surface")
            .key_context(crate::command_registry::KEY_CTX_PDF)
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .relative()
            .overflow_hidden()
            .bg(cx.theme().muted)
            .on_scroll_wheel(cx.listener(Self::on_scroll_wheel))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(gpui::MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(gpui::MouseButton::Left, cx.listener(Self::on_mouse_up))
            .child(page_area)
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
    fn page_jump_parses_and_clamps() {
        // 1-based page numbers map to zero-based indices.
        assert_eq!(parse_page_number("1", 50), Some(0));
        assert_eq!(parse_page_number("25", 50), Some(24));
        assert_eq!(parse_page_number("50", 50), Some(49));
        // "N of M" form keeps the leading integer.
        assert_eq!(parse_page_number("12 of 50", 50), Some(11));
        assert_eq!(parse_page_number("  12  ", 50), Some(11));
        // Out-of-range pages clamp to the ends.
        assert_eq!(parse_page_number("0", 50), Some(0));
        assert_eq!(parse_page_number("9999", 50), Some(49));
        // Negative numbers are invalid input: revert, like garbage text.
        assert_eq!(parse_page_number("-3", 50), None);
        // Unparseable and empty documents revert.
        assert_eq!(parse_page_number("", 50), None);
        assert_eq!(parse_page_number("page 3", 50), None);
        assert_eq!(parse_page_number("1", 0), None);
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
                path: corrupt_path,
                reply: ctx_tx,
            })
            .unwrap();
        let corrupt_outcome = smol::block_on(ctx_rx).unwrap();
        assert!(corrupt_outcome.result.is_err());

        // Encrypted PDF (Standard security handler /Encrypt dictionary) -> explicit v1 error reason.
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
                path: encrypted_path,
                reply: etx,
            })
            .unwrap();
        let enc_outcome = smol::block_on(erx).unwrap();
        assert_eq!(
            enc_outcome.result.err().as_deref(),
            Some("Encrypted PDFs are not supported yet")
        );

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
        let layout = smol::block_on(trx)
            .unwrap()
            .expect("page 0 should have a text layer");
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
                path: pdf_path.clone(),
                reply: tx,
            })
            .unwrap();
        let opened = smol::block_on(rx).unwrap().result.expect("PDF opens");
        assert_eq!(opened.page_sizes.len(), 3);
        assert_eq!(opened.page_sizes[0], (612.0, 792.0));

        // Export pages 0 and 2 the way `export_pages` plans them: 2x page
        // scale (page points rounded and doubled) and page-numbered names.
        let jobs: Vec<ExportJob> = [0u32, 2]
            .iter()
            .map(|&page_index| ExportJob {
                page_index,
                pixel_w: (612.0f64 * 2.0).round() as u32,
                pixel_h: (792.0f64 * 2.0).round() as u32,
                path: dir.join(format!("export-page-{}.png", page_index + 1)),
            })
            .collect();
        let (etx, erx) = oneshot::channel();
        worker
            .tx
            .send(WorkerReq::ExportPages {
                doc_id: 9100,
                jobs,
                reply: etx,
            })
            .unwrap();
        let written = smol::block_on(erx).unwrap().expect("export succeeds");
        assert_eq!(written, 2);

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
        fs::write(&pdf_path, build_searchable_test_pdf(&refs)).unwrap();

        let (tx, rx) = oneshot::channel();
        worker
            .tx
            .send(WorkerReq::Open {
                doc_id: 9200,
                path: pdf_path,
                reply: tx,
            })
            .unwrap();
        let opened = smol::block_on(rx).unwrap().result.expect("PDF opens");
        assert_eq!(opened.page_sizes.len(), page_count);

        let plan = omni_core::media_transforms::pdf_export_plan(page_count, None);
        assert!(plan.truncated);
        let jobs: Vec<ExportJob> = plan
            .page_indices
            .iter()
            .map(|&page_index| ExportJob {
                page_index,
                pixel_w: 30,
                pixel_h: 40,
                path: dir.join(format!("capped-page-{}.png", page_index + 1)),
            })
            .collect();
        let (etx, erx) = oneshot::channel();
        worker
            .tx
            .send(WorkerReq::ExportPages {
                doc_id: 9200,
                jobs,
                reply: etx,
            })
            .unwrap();
        let written = smol::block_on(erx).unwrap().expect("export succeeds");
        assert_eq!(written, omni_core::media_transforms::PDF_EXPORT_PAGE_CAP);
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
        let (rx, ry) =
            page_point_in_card(dw, dh, row_w, slot_h, sl, st, 10.0, 12.0, row, true).unwrap();
        assert_eq!(rx, 0.0);
        let (rx, ry) =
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

        let on_command: Arc<dyn Fn(Command, &mut Window, &mut App)> = Arc::new(|_, _, _| {});
        cx.update(|cx| gpui_component::init(cx));
        let window = cx.add_window(|window, cx| {
            PdfView::new(
                pdf_path.clone(),
                ZoomState::default(),
                0,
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
