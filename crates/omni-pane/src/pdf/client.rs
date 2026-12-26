//! The one way to reach the PDF worker (#693). Each request is a typed call
//! that owns its reply channel, and a worker that is missing or stops
//! answers every call the same way. Nothing here needs a window.

use super::*;
use std::pin::Pin;
use std::task::{Context as TaskContext, Poll};

/// What a call answers when the worker is gone.
pub(super) const ENGINE_STOPPED: &str = "The PDF engine stopped · reload the PDF to try again";

/// A reply type that can say the worker is gone.
pub(crate) trait Answer {
    fn stopped() -> Self;
}

impl<T> Answer for Result<T, String> {
    fn stopped() -> Self {
        Err(ENGINE_STOPPED.to_owned())
    }
}

impl<T> Answer for Result<T, SaveFailure> {
    fn stopped() -> Self {
        Err(SaveFailure::failed(ENGINE_STOPPED))
    }
}

/// Background reads that simply have nothing to show.
impl<T> Answer for Option<T> {
    fn stopped() -> Self {
        None
    }
}

impl Answer for OpenOutcome {
    fn stopped() -> Self {
        Self::failed(ENGINE_STOPPED.to_owned())
    }
}

/// The worker's answer to one request, whenever it comes.
#[must_use = "a dropped reply is a lost result"]
pub(crate) struct Reply<T>(Option<oneshot::Receiver<T>>);

impl<T: Answer> Future for Reply<T> {
    type Output = T;

    fn poll(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<T> {
        match &mut self.0 {
            None => Poll::Ready(T::stopped()),
            Some(rx) => Pin::new(rx)
                .poll(cx)
                .map(|answer| answer.unwrap_or_else(|_| T::stopped())),
        }
    }
}

/// A connection to a worker: the shared Pdfium thread, or a test's fake.
#[derive(Clone)]
pub(super) struct WorkerClient {
    tx: mpsc::Sender<WorkerReq>,
}

impl WorkerClient {
    pub(super) fn new(tx: mpsc::Sender<WorkerReq>) -> Self {
        Self { tx }
    }

    fn call<T: Answer>(&self, request: impl FnOnce(oneshot::Sender<T>) -> WorkerReq) -> Reply<T> {
        let (reply, answer) = oneshot::channel();
        Reply(self.tx.send(request(reply)).is_ok().then_some(answer))
    }

    /// A hand-built request, for tests that drive the worker itself.
    #[cfg(test)]
    pub(super) fn request<T>(
        &self,
        request: impl FnOnce(oneshot::Sender<T>) -> WorkerReq,
    ) -> oneshot::Receiver<T> {
        let (reply, answer) = oneshot::channel();
        assert!(self.send(request(reply)), "the PDF worker is running");
        answer
    }

    /// Pass on a request made elsewhere; `false` when the worker is gone.
    pub(super) fn send(&self, request: WorkerReq) -> bool {
        self.tx.send(request).is_ok()
    }

    /// Whether the worker still takes requests.
    pub(super) fn is_running(&self) -> bool {
        self.send(WorkerReq::OnEngine(Box::new(|_| {})))
    }

    /// Run `body` on the engine thread: pdfium is not thread-safe, so
    /// nothing may call it beside the shared worker.
    pub(super) fn on_engine<T: Send + 'static>(
        &self,
        body: impl FnOnce(&Pdfium) -> Result<T, String> + Send + 'static,
    ) -> Reply<Result<T, String>> {
        self.call(|reply| {
            WorkerReq::OnEngine(Box::new(move |pdfium| {
                let _ = reply.send(body(pdfium));
            }))
        })
    }

    pub(super) fn open(
        &self,
        doc_id: u64,
        path: PathBuf,
        password: Option<String>,
    ) -> Reply<OpenOutcome> {
        self.call(|reply| WorkerReq::Open {
            doc_id,
            path,
            password,
            reply,
        })
    }

    /// How many pages another PDF has, or why its pages cannot be used.
    pub(super) fn probe(&self, path: PathBuf) -> Reply<Result<u32, String>> {
        self.call(|reply| WorkerReq::ProbeFile { path, reply })
    }

    /// Thumbnail-job page count against the worker's cached thumbnail
    /// document, so a rail build opens the file once instead of per page.
    pub(super) fn thumb_pages(&self, path: PathBuf) -> Reply<Result<u32, String>> {
        self.call(|reply| WorkerReq::ThumbPages { path, reply })
    }

    /// One thumbnail page through the worker's cached thumbnail document.
    pub(super) fn thumb_render(
        &self,
        path: PathBuf,
        page: u32,
        longest_px: u32,
    ) -> Reply<Result<RgbaImage, String>> {
        self.call(|reply| WorkerReq::ThumbRender {
            path,
            page,
            longest_px,
            reply,
        })
    }
}

/// Lets a request lapse once the view has moved past `expected`.
#[derive(Clone)]
pub(super) struct Current {
    expected: u64,
    active: Arc<AtomicU64>,
}

impl Current {
    pub(super) fn new(expected: u64, active: &Arc<AtomicU64>) -> Self {
        Self {
            expected,
            active: active.clone(),
        }
    }

    /// A request that is always wanted.
    pub(super) fn always() -> Self {
        Self::new(0, &Default::default())
    }
}

/// One open document on the worker, closed there when dropped.
pub(super) struct PdfDocHandle {
    pub(super) id: u64,
    pub(super) worker: WorkerClient,
}

impl Drop for PdfDocHandle {
    fn drop(&mut self) {
        self.worker.send(WorkerReq::Close { doc_id: self.id });
    }
}

impl PdfDocHandle {
    pub(super) fn raster(
        &self,
        page_index: u32,
        (pixel_w, pixel_h): (u32, u32),
        current: Current,
    ) -> Reply<Result<RasterBitmap, String>> {
        self.worker.call(|reply| WorkerReq::Raster {
            doc_id: self.id,
            page_index,
            pixel_w,
            pixel_h,
            expected_gen: current.expected,
            active_gen: current.active,
            reply,
        })
    }

    pub(super) fn search(
        &self,
        query: String,
        current: Current,
    ) -> Reply<Option<Vec<SearchMatch>>> {
        self.worker.call(|reply| WorkerReq::Search {
            doc_id: self.id,
            query,
            expected_gen: current.expected,
            active_gen: current.active,
            reply,
        })
    }

    pub(super) fn text(&self, page_index: u32, current: Current) -> Reply<Option<ExtractedPage>> {
        self.worker.call(|reply| WorkerReq::ExtractText {
            doc_id: self.id,
            page_index,
            expected_gen: current.expected,
            active_gen: current.active,
            reply,
        })
    }

    pub(super) fn annotations(
        &self,
        current: Current,
    ) -> Reply<Option<Vec<omni_core::pdf_markup::AnnotationInfo>>> {
        self.worker.call(|reply| WorkerReq::ExtractAnnotations {
            doc_id: self.id,
            expected_gen: current.expected,
            active_gen: current.active,
            reply,
        })
    }

    pub(super) fn form_fields(
        &self,
        current: Current,
    ) -> Reply<Option<Vec<omni_core::pdf_forms::FormField>>> {
        self.worker.call(|reply| WorkerReq::ExtractFormFields {
            doc_id: self.id,
            expected_gen: current.expected,
            active_gen: current.active,
            reply,
        })
    }

    /// Ruled blanks on every page, ready to become form overlays.
    #[allow(clippy::type_complexity)]
    pub(super) fn form_blanks(
        &self,
    ) -> Reply<Result<Vec<(u32, Vec<omni_core::pdf_forms::FormFieldOverlay>)>, String>> {
        self.worker.call(|reply| WorkerReq::DetectFormBlanks {
            doc_id: self.id,
            reply,
        })
    }

    pub(super) fn prepare_scan(
        &self,
        index: u32,
        mode: omni_core::pdf_ocr::OcrPageMode,
    ) -> Reply<Result<ocr::Prepared, String>> {
        self.worker.call(|reply| WorkerReq::PrepareScan {
            doc_id: self.id,
            index,
            mode,
            reply,
        })
    }

    pub(super) fn export(&self, export: Export) -> Reply<Result<export::Output, String>> {
        self.worker.call(|reply| WorkerReq::ExportPages {
            doc_id: self.id,
            export,
            reply,
        })
    }

    /// Apply one page mutation. `marked` says whether redaction marks are
    /// pending once it has applied.
    pub(super) fn mutate(
        &self,
        mutation: PageMutation,
        marked: bool,
    ) -> Reply<Result<MutationOutcome, String>> {
        self.worker.call(|reply| WorkerReq::MutatePages {
            doc_id: self.id,
            mutation,
            marked,
            reply,
        })
    }

    /// The live document's bytes, unsaved edits included.
    pub(super) fn serialize(&self) -> Reply<Result<Vec<u8>, String>> {
        self.worker.call(|reply| WorkerReq::Serialize {
            doc_id: self.id,
            reply,
        })
    }

    pub(super) fn print_bytes(&self) -> Reply<Result<Vec<u8>, String>> {
        self.worker.call(|reply| WorkerReq::PrintBytes {
            doc_id: self.id,
            reply,
        })
    }

    pub(super) fn measure_ink(
        &self,
        indices: Vec<usize>,
        padding: f64,
    ) -> Reply<Result<Vec<(usize, CropBox)>, String>> {
        self.worker.call(|reply| WorkerReq::MeasureInk {
            doc_id: self.id,
            indices,
            padding,
            reply,
        })
    }

    pub(super) fn find_redactions(
        &self,
        matcher: omni_core::pdf_redact_patterns::Matcher,
        cancel: Arc<std::sync::atomic::AtomicBool>,
    ) -> Option<futures::channel::mpsc::UnboundedReceiver<search_redact::ScanUpdate>> {
        let (reply, updates) = futures::channel::mpsc::unbounded();
        self.worker
            .send(WorkerReq::FindRedactions {
                doc_id: self.id,
                matcher,
                cancel,
                reply,
            })
            .then_some(updates)
    }

    pub(super) fn set_permissions(
        &self,
        request: permissions::SavePermissions,
    ) -> Reply<Result<(PathBuf, Stamp), SaveFailure>> {
        self.worker.call(|reply| WorkerReq::SetPermissions {
            doc_id: self.id,
            request,
            reply,
        })
    }

    /// Replace `path`, last seen as `expected`, scrubbing `redactions`.
    pub(super) fn save(
        &self,
        path: PathBuf,
        expected: Stamp,
        redactions: Vec<PageRedaction>,
        check: Option<search_redact::RedactionCheck>,
    ) -> Reply<Result<SaveOutcome, SaveFailure>> {
        self.worker.call(|reply| WorkerReq::SaveDocument {
            doc_id: self.id,
            path,
            expected,
            redactions,
            check,
            reply,
        })
    }

    /// Write a new sibling of `source`, scrubbing `redactions`.
    pub(super) fn save_copy(
        &self,
        source: PathBuf,
        suffix: &'static str,
        redactions: Vec<PageRedaction>,
        check: Option<search_redact::RedactionCheck>,
    ) -> Reply<Result<PathBuf, String>> {
        self.worker.call(|reply| WorkerReq::SaveCopy {
            doc_id: self.id,
            source,
            suffix,
            redactions,
            check,
            reply,
        })
    }

    pub(super) fn save_flattened(
        &self,
        source: PathBuf,
        mode: omni_core::pdf_flatten::FlattenMode,
    ) -> Reply<Result<PathBuf, String>> {
        self.worker.call(|reply| WorkerReq::SaveFlattenedCopy {
            doc_id: self.id,
            source,
            mode,
            reply,
        })
    }

    pub(super) fn label_ranges(
        &self,
    ) -> Reply<Result<Vec<omni_core::pdf_stamp::PageLabelRange>, String>> {
        self.worker.call(|reply| {
            WorkerReq::Stamp(stamp::Request::ReadLabels {
                doc_id: self.id,
                reply,
            })
        })
    }

    /// Page `page` of `count` as it would look stamped.
    pub(super) fn stamp_preview(
        &self,
        page: u32,
        count: usize,
        size: (u32, u32),
        rewrite: omni_core::pdf_stamp::Rewrite,
    ) -> Reply<Result<RasterBitmap, String>> {
        self.worker.call(|reply| {
            WorkerReq::Stamp(stamp::Request::Preview {
                doc_id: self.id,
                page,
                count,
                size,
                rewrite,
                reply,
            })
        })
    }

    pub(super) fn stamped_copy(
        &self,
        source: PathBuf,
        rewrite: omni_core::pdf_stamp::Rewrite,
    ) -> Reply<Result<PathBuf, String>> {
        self.worker.call(|reply| {
            WorkerReq::Stamp(stamp::Request::Copy {
                doc_id: self.id,
                source,
                rewrite,
                reply,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_save_keeps_its_failure_type_and_a_vanished_worker_fails_it() {
        let (tx, requests) = mpsc::channel();
        let worker = WorkerClient::new(tx);
        let doc = PdfDocHandle { id: 1, worker };
        let save = || doc.save(PathBuf::new(), Stamp::default(), Vec::new(), None);
        let (conflicting, vanishing) = (save(), save());
        let Ok(WorkerReq::SaveDocument { reply, .. }) = requests.recv() else {
            panic!("a save request");
        };
        let _ = reply.send(Err(SaveFailure::Conflict("changed on disk".into())));
        drop(requests);
        assert!(matches!(
            smol::block_on(conflicting),
            Err(SaveFailure::Conflict(m)) if m == "changed on disk"
        ));
        for gone in [vanishing, save()] {
            assert!(matches!(
                smol::block_on(gone),
                Err(SaveFailure::Failed(m)) if m == ENGINE_STOPPED
            ));
        }
    }

    #[test]
    fn a_stopped_engine_is_replaced_on_the_next_open() {
        let connect = |kept: &RefCellRequests| {
            let (tx, requests) = mpsc::channel();
            kept.borrow_mut().push(requests);
            Ok(WorkerClient::new(tx))
        };
        let kept = RefCellRequests::default();
        let mut current = None;
        running_or_new(&mut current, || connect(&kept)).unwrap();
        running_or_new(&mut current, || connect(&kept)).unwrap();
        assert_eq!(kept.borrow().len(), 1, "a running engine is shared");
        kept.borrow_mut().clear();
        let worker = running_or_new(&mut current, || connect(&kept)).unwrap();
        assert!(worker.is_running());
        kept.borrow_mut().clear();
        let failed = running_or_new(&mut current, || Err("not found".to_owned()));
        assert_eq!(failed.err().as_deref(), Some("not found"));
    }

    type RefCellRequests = std::cell::RefCell<Vec<mpsc::Receiver<WorkerReq>>>;
}
