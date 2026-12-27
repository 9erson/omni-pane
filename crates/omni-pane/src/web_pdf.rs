//! The one WebKit print-to-PDF seam (#595), shared by every "to PDF" export
//! that starts from HTML.
//!
//! Callers hand [`job`] either a [`Document`] (HTML built or read off the UI
//! thread) or a live web view, and get a managed job that publishes beside
//! the wanted name. WebKit only runs on the main thread, so the job asks a
//! foreground task to render and waits for the bytes. That task drives a
//! [`Render`] by polling it, never blocking the UI.
//!
//! A document loads through a private URL scheme that serves only its own
//! HTML and the files under its folder, with page scripts off, the offline
//! content policy as a response header and every other navigation refused.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use block2::{DynBlock, RcBlock};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, NSObject, ProtocolObject};
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel,
};
use objc2_app_kit::{
    NSBackingStoreType, NSPaperOrientation, NSPrintInfo, NSPrintJobSavingURL, NSPrintOperation,
    NSPrintSaveJob, NSPrintingPaginationMode, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{
    NSData, NSDictionary, NSError, NSHTTPURLResponse, NSObjectProtocol, NSPoint, NSRect, NSSize,
    NSString, NSURL, NSURLRequest,
};
use objc2_web_kit::{
    WKContentWorld, WKNavigation, WKNavigationAction, WKNavigationActionPolicy,
    WKNavigationDelegate, WKPDFConfiguration, WKURLSchemeHandler, WKURLSchemeTask, WKWebView,
    WKWebViewConfiguration, WKWebsiteDataStore,
};

use omni_core::capture::website::WebsitePage;
use omni_core::convert::{FormatId, SourceInfo};
use omni_core::jobs::{Collision, ConcurrencyClass, Job, JobKind, JobStage};
use omni_core::web_pdf::{
    OFFLINE_CSP, PageMode, PageSetup, SCHEME, frame_long_page, markdown_document, source_document,
};

use crate::convert_sheet::ConvertSource;

pub(crate) mod remote;

/// A page as a browser tab or an HTML preview shows it.
pub(crate) type LivePage = Retained<WKWebView>;

/// Which tab an Export as PDF row belongs to. Each row has its own scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Deserialize)]
pub(crate) enum Surface {
    Page,
    Html,
    Markdown,
    Text,
}

/// HTML to render offline.
pub(crate) struct Document {
    pub(crate) html: Vec<u8>,
    /// The bytes are known to be UTF-8; otherwise the page's own declaration
    /// decides.
    pub(crate) utf8: bool,
    /// The folder relative pictures and stylesheets may be read from.
    pub(crate) root: Option<PathBuf>,
    /// A page the document chose for itself, over the job's.
    pub(crate) setup: Option<PageSetup>,
}

/// What a job renders.
pub(crate) enum Input {
    /// Builds the document on the job's thread, again on each retry.
    Document(Box<dyn Fn() -> Result<Document, String> + Send + Sync>),
    /// The page as a browser tab shows it now.
    Live,
    /// An address loaded in its own isolated view (#642).
    Website(WebsitePage),
}

/// An [`Input`] with its document built, as the main thread receives it.
pub(crate) enum Page {
    Document(Document),
    Live,
    Website(WebsitePage),
}

impl Input {
    pub(crate) fn page(&self) -> Result<Page, String> {
        Ok(match self {
            Self::Document(build) => Page::Document(build()?),
            Self::Live => Page::Live,
            Self::Website(page) => Page::Website(page.clone()),
        })
    }
}

struct Request {
    page: Page,
    cancelled: Arc<AtomicBool>,
    reply: mpsc::SyncSender<Result<Vec<u8>, String>>,
}

const DOCUMENT_PATH: &str = "/.omni-document";
const SOURCE_LIMIT: u64 = 16 * 1024 * 1024;
const ASSET_LIMIT: u64 = 50 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(120);
/// The least height, so a short page is not padded to a window's height.
const VIEW_HEIGHT: f64 = 100.0;
/// The tallest page drawn as one sheet, in CSS pixels.
const MAX_CONTENT_HEIGHT: f64 = 200_000.0;

/// The sheet's source for a browser tab: the file lands in Downloads under the
/// page's title.
pub(crate) fn page_source(title: &str, page: Retained<WKWebView>) -> ConvertSource {
    let name: String = title
        .chars()
        .map(|c| {
            if c.is_control() || "/:\\".contains(c) {
                ' '
            } else {
                c
            }
        })
        .take(80)
        .collect();
    let name = match name.trim().trim_start_matches('.') {
        "" => "Page",
        name => name,
    };
    let downloads = crate::home().join("Downloads");
    let folder = if downloads.is_dir() {
        downloads
    } else {
        crate::home()
    };
    ConvertSource {
        info: SourceInfo::new(FormatId::Html),
        display_name: title.to_owned(),
        // The extension is replaced by `.pdf`; it keeps dots in titles whole.
        base_path: folder.join(format!("{name}.html")),
        editor_snapshot: None,
        prefill: Default::default(),
        page: Some(page),
    }
}

/// The job input for one source. `draft` is the editor's live text with its
/// extension; without it the file at `path` is read.
pub(crate) fn input(
    format: FormatId,
    path: PathBuf,
    draft: Option<(String, String)>,
    live: bool,
) -> Input {
    if live {
        return Input::Live;
    }
    Input::Document(Box::new(move || {
        build_document(format, &path, draft.as_ref().map(|(_, text)| text.as_str()))
    }))
}

/// The offline document for a source file or editor draft.
pub(crate) fn build_document(
    format: FormatId,
    path: &Path,
    draft: Option<&str>,
) -> Result<Document, String> {
    if matches!(format, FormatId::Epub | FormatId::Fb2) {
        // Self-contained: pictures travel inside the page.
        let html = omni_core::epub_rich::document(path).map_err(|e| format!("{e:#}"))?;
        return Ok(Document {
            html: html.into_bytes(),
            utf8: true,
            root: None,
            setup: None,
        });
    }
    let bytes = match draft {
        Some(text) => text.as_bytes().to_vec(),
        None => {
            let size = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
            if size > SOURCE_LIMIT {
                return Err("File is too large to export as PDF".into());
            }
            std::fs::read(path).map_err(|e| e.to_string())?
        }
    };
    let title = crate::name(path);
    let text = || String::from_utf8_lossy(&bytes);
    let (html, utf8) = match format {
        FormatId::Html => {
            let utf8 = draft.is_some();
            (bytes, utf8)
        }
        FormatId::Markdown => (markdown_document(&title, &text()).into_bytes(), true),
        _ => (source_document(&title, &text()).into_bytes(), true),
    };
    Ok(Document {
        html,
        utf8,
        root: path
            .is_file()
            .then(|| path.parent().map(Path::to_path_buf))
            .flatten(),
        setup: None,
    })
}

/// The export as a managed job plus the foreground loop serving it. `live`
/// is the browser tab's view for [`Input::Live`]. Spawn the returned future
/// on the main thread.
pub(crate) fn job(
    title: String,
    source: PathBuf,
    wanted: PathBuf,
    setup: PageSetup,
    input: Input,
    live: Option<Retained<WKWebView>>,
    executor: gpui::BackgroundExecutor,
) -> (Job, impl Future<Output = ()>) {
    let (job, incoming) = render_job(title, source, wanted, setup, input);
    (job, serve(incoming, setup, live, executor))
}

/// The job alone, with the requests it makes of the main thread.
fn render_job(
    title: String,
    source: PathBuf,
    wanted: PathBuf,
    setup: PageSetup,
    input: Input,
) -> (Job, smol::channel::Receiver<Request>) {
    let (requests, incoming) = smol::channel::unbounded::<Request>();
    let job = Job::new(
        JobKind::Convert,
        ConcurrencyClass::CpuBounded,
        title,
        vec![source],
        move |ctx, _| {
            ctx.check()?;
            ctx.step("Rendering");
            let page = input.page()?;
            let cancelled = Arc::new(AtomicBool::new(false));
            let (reply, answer) = mpsc::sync_channel(1);
            requests
                .send_blocking(Request {
                    page,
                    cancelled: cancelled.clone(),
                    reply,
                })
                .map_err(|_| "The window that started this export is gone")?;
            let pdf = loop {
                match answer.recv_timeout(Duration::from_millis(50)) {
                    Ok(result) => break result?,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if let Err(reason) = ctx.check() {
                            cancelled.store(true, Ordering::Relaxed);
                            return Err(reason);
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        return Err("The export was interrupted".into());
                    }
                }
            };
            let pdf = match setup.mode {
                PageMode::Paginated => pdf,
                PageMode::SingleLong => frame_long_page(&pdf, &setup)?,
            };
            ctx.check()?;
            let stage = JobStage::beside(&wanted).map_err(|e| e.to_string())?;
            let staged = stage.file("export.pdf");
            std::fs::write(&staged, pdf).map_err(|e| e.to_string())?;
            let output = ctx.publish(&staged, &wanted, Collision::NumberFrom(1))?;
            ctx.completion_message(format!("Wrote {}", crate::name(&output)));
            Ok(())
        },
    );
    (job, incoming)
}

#[cfg(not(test))]
async fn serve(
    incoming: smol::channel::Receiver<Request>,
    setup: PageSetup,
    live: Option<Retained<WKWebView>>,
    executor: gpui::BackgroundExecutor,
) {
    while let Ok(request) = incoming.recv().await {
        let pause = || executor.timer(Duration::from_millis(16));
        answer(request, setup, live.as_ref(), pause).await;
    }
}

/// Render one request on the main thread, pausing between polls so the run
/// loop turns.
async fn answer<F: Future>(
    request: Request,
    setup: PageSetup,
    live: Option<&Retained<WKWebView>>,
    pause: impl Fn() -> F,
) {
    let started = MainThreadMarker::new()
        .ok_or_else(|| "WebKit needs the main thread".to_owned())
        .and_then(|mtm| {
            let setup = match &request.page {
                Page::Document(document) => document.setup.unwrap_or(setup),
                _ => setup,
            };
            Render::open(request.page, setup, live, mtm)
        });
    let result = match started {
        Err(reason) => Err(reason),
        Ok(mut render) => loop {
            if let Some(result) = render.poll() {
                break result;
            }
            // A print operation cannot be stopped, so let it finish.
            if request.cancelled.load(Ordering::Relaxed) && !render.printing() {
                break Err("Cancelled".into());
            }
            pause().await;
        },
    };
    let _ = request.reply.send(result);
}

/// Windowed tests have no main thread for WebKit: they see each request and
/// get a placeholder back. `main_thread_test` renders for real.
#[cfg(test)]
pub(crate) mod seen {
    use super::*;
    pub(crate) static DOCUMENTS: std::sync::Mutex<Vec<(PathBuf, String)>> =
        std::sync::Mutex::new(Vec::new());
}

/// The stub answers from its own thread: the test executor runs jobs on the
/// thread a foreground task would need.
#[cfg(test)]
fn serve(
    incoming: smol::channel::Receiver<Request>,
    _: PageSetup,
    _: Option<Retained<WKWebView>>,
    _: gpui::BackgroundExecutor,
) -> std::future::Ready<()> {
    std::thread::spawn(move || {
        while let Ok(request) = incoming.recv_blocking() {
            if let Page::Document(document) = request.page {
                seen::DOCUMENTS.lock().unwrap().push((
                    document.root.unwrap_or_default(),
                    String::from_utf8_lossy(&document.html).into_owned(),
                ));
            }
            let _ = request.reply.send(Ok(b"%PDF-stub".to_vec()));
        }
    });
    std::future::ready(())
}

type Slot<T> = Rc<RefCell<Option<T>>>;

enum Step {
    Loading,
    Measuring(Slot<Result<String, String>>),
    Capturing(Slot<Result<Vec<u8>, String>>),
    Printing {
        done: Retained<PrintDone>,
        /// Kept alive until AppKit reports back.
        _operation: Retained<NSPrintOperation>,
        /// Removes the printed file's folder when the render goes.
        _stage: JobStage,
        output: PathBuf,
    },
}

/// One render in progress. Main thread only; call [`Render::poll`] until it
/// answers, letting the run loop turn in between.
pub(crate) struct Render {
    web: Retained<WKWebView>,
    setup: PageSetup,
    step: Step,
    /// Set for an offscreen document, which owns its window and delegates.
    offscreen: Option<Offscreen>,
    started: Instant,
}

struct Offscreen {
    window: Retained<NSWindow>,
    /// The load's outcome once there is one; owns the view's delegate.
    loaded: Box<dyn Fn() -> Option<Result<(), String>>>,
}

impl Drop for Render {
    fn drop(&mut self) {
        if let Some(offscreen) = &self.offscreen {
            unsafe {
                self.web.stopLoading();
                self.web.setNavigationDelegate(None);
            }
            offscreen.window.setContentView(None);
        }
    }
}

impl Render {
    pub(crate) fn open(
        page: Page,
        setup: PageSetup,
        live: Option<&Retained<WKWebView>>,
        mtm: MainThreadMarker,
    ) -> Result<Self, String> {
        match (page, live) {
            (Page::Document(document), _) => Self::document(document, setup, mtm),
            (Page::Website(page), _) => Self::website(&page, setup, mtm),
            (Page::Live, Some(web)) => Self::live(web.clone(), setup),
            (Page::Live, None) => Err("The page is no longer open".into()),
        }
    }

    pub(crate) fn document(
        document: Document,
        setup: PageSetup,
        mtm: MainThreadMarker,
    ) -> Result<Self, String> {
        // One CSS pixel prints as one point.
        let width = setup
            .viewport
            .map_or(setup.printable_width(), f64::from)
            .max(1.0);
        let frame = NSRect::new(NSPoint::ZERO, NSSize::new(width, VIEW_HEIGHT));
        let utf8 = document.utf8;
        let loader = Loader::new(document, utf8, mtm);
        let (web, window) = unsafe {
            let configuration = WKWebViewConfiguration::new(mtm);
            configuration.setWebsiteDataStore(&WKWebsiteDataStore::nonPersistentDataStore(mtm));
            configuration
                .defaultWebpagePreferences()
                .setAllowsContentJavaScript(false);
            let preferences = configuration.preferences();
            if preferences.respondsToSelector(sel!(setShouldPrintBackgrounds:)) {
                preferences.setShouldPrintBackgrounds(true);
            }
            configuration.setURLSchemeHandler_forURLScheme(
                Some(ProtocolObject::from_ref(&*loader)),
                &NSString::from_str(SCHEME),
            );
            let web = WKWebView::initWithFrame_configuration(
                WKWebView::alloc(mtm),
                frame,
                &configuration,
            );
            web.setNavigationDelegate(Some(ProtocolObject::from_ref(&*loader)));
            let window = NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                frame,
                NSWindowStyleMask::Borderless,
                NSBackingStoreType::Buffered,
                false,
            );
            window.setReleasedWhenClosed(false);
            window.setContentView(Some(&web));
            let url = NSURL::URLWithString(&NSString::from_str(&format!(
                "{SCHEME}://document{DOCUMENT_PATH}"
            )))
            .ok_or("Could not address the document")?;
            web.loadRequest(&NSURLRequest::requestWithURL(&url));
            (web, window)
        };
        Ok(Self {
            web,
            setup,
            step: Step::Loading,
            offscreen: Some(Offscreen {
                window,
                loaded: Box::new(move || loader.ivars().loaded.borrow().clone()),
            }),
            started: Instant::now(),
        })
    }

    /// Render a page that is already on screen, without loading it again.
    pub(crate) fn live(web: Retained<WKWebView>, setup: PageSetup) -> Result<Self, String> {
        Ok(Self {
            web,
            setup,
            step: Step::Loading,
            offscreen: None,
            started: Instant::now(),
        })
    }

    pub(crate) fn web(&self) -> &WKWebView {
        &self.web
    }

    /// Whether the page is ready to draw: a live one already is.
    pub(crate) fn loaded(&self) -> Option<Result<(), String>> {
        match &self.offscreen {
            Some(offscreen) => (offscreen.loaded)(),
            None => Some(Ok(())),
        }
    }

    /// Give an offscreen document a window size; a live view keeps its own.
    pub(crate) fn resize(&self, width: f64, height: f64) {
        if let Some(offscreen) = &self.offscreen {
            offscreen.window.setContentSize(NSSize::new(width, height));
        }
    }

    pub(crate) fn printing(&self) -> bool {
        matches!(self.step, Step::Printing { .. })
    }

    pub(crate) fn poll(&mut self) -> Option<Result<Vec<u8>, String>> {
        if self.started.elapsed() > TIMEOUT {
            return Some(Err("WebKit took too long to render the page".into()));
        }
        match &self.step {
            Step::Loading => {
                if let Err(reason) = self.loaded()? {
                    return Some(Err(reason));
                }
                self.step = Step::Measuring(self.measure());
            }
            Step::Measuring(slot) => {
                let answer = slot.borrow_mut().take()?;
                let size = match answer.and_then(|json| {
                    serde_json::from_str::<(bool, f64, f64)>(&json).map_err(|e| e.to_string())
                }) {
                    Ok(size) => size,
                    Err(reason) => return Some(Err(reason)),
                };
                match size {
                    (false, ..) => self.step = Step::Measuring(self.measure()),
                    (true, width, height) => match self.setup.mode {
                        PageMode::SingleLong => self.step = self.capture(width, height),
                        PageMode::Paginated => match self.print() {
                            Ok(step) => self.step = step,
                            Err(reason) => return Some(Err(reason)),
                        },
                    },
                }
            }
            Step::Capturing(slot) => return slot.borrow_mut().take(),
            Step::Printing { done, output, .. } => {
                let success = done.ivars().get()?;
                return Some(match std::fs::read(output) {
                    Ok(pdf) if success && !pdf.is_empty() => Ok(pdf),
                    _ => Err("WebKit could not print the page".into()),
                });
            }
        }
        None
    }

    /// Whether pictures have arrived, and the content's size in CSS pixels.
    fn measure(&self) -> Slot<Result<String, String>> {
        let slot: Slot<Result<String, String>> = Default::default();
        let answer = slot.clone();
        let done = RcBlock::new(move |value: *mut AnyObject, error: *mut NSError| {
            // SAFETY: WebKit passes a live object or null for each.
            let text = unsafe { value.as_ref() }.and_then(|v| v.downcast_ref::<NSString>());
            *answer.borrow_mut() = Some(match text {
                Some(text) => Ok(text.to_string()),
                None => Err(unsafe { error.as_ref() }.map_or_else(
                    || "WebKit could not read the page".into(),
                    |e| e.localizedDescription().to_string(),
                )),
            });
        });
        let script = "JSON.stringify([\
document.readyState === 'complete' && \
Array.from(document.images).every(i => i.complete || i.loading === 'lazy'),\
Math.max(document.documentElement.scrollWidth, window.innerWidth),\
Math.max(document.documentElement.scrollHeight, document.body ? document.body.scrollHeight : 0)])";
        // The app's own world: page scripts cannot answer for it.
        unsafe {
            self.web
                .evaluateJavaScript_inFrame_inContentWorld_completionHandler(
                    &NSString::from_str(script),
                    None,
                    &WKContentWorld::defaultClientWorld(self.web.mtm()),
                    Some(&done),
                );
        }
        slot
    }

    fn capture(&self, width: f64, height: f64) -> Step {
        // An endless page would exhaust memory drawing one sheet.
        if height > MAX_CONTENT_HEIGHT {
            let refused = Err("The page is too tall for one long page".into());
            return Step::Capturing(Rc::new(RefCell::new(Some(refused))));
        }
        let slot: Slot<Result<Vec<u8>, String>> = Default::default();
        let answer = slot.clone();
        let done = RcBlock::new(move |data: *mut NSData, error: *mut NSError| {
            // SAFETY: WebKit passes a live object or null for each.
            *answer.borrow_mut() = Some(match unsafe { data.as_ref() } {
                Some(data) => Ok(data.to_vec()),
                None => Err(unsafe { error.as_ref() }.map_or_else(
                    || "WebKit could not draw the page".into(),
                    |e| e.localizedDescription().to_string(),
                )),
            });
        });
        unsafe {
            let configuration = WKPDFConfiguration::new(self.web.mtm());
            configuration.setRect(NSRect::new(NSPoint::ZERO, NSSize::new(width, height)));
            self.web
                .createPDFWithConfiguration_completionHandler(Some(&configuration), &done);
        }
        Step::Capturing(slot)
    }

    /// WebKit's own print pagination, saved to a file with no panels.
    fn print(&self) -> Result<Step, String> {
        let mtm = self.web.mtm();
        let window = match &self.offscreen {
            Some(offscreen) => offscreen.window.clone(),
            None => self.web.window().ok_or("The page is no longer on screen")?,
        };
        let stage = JobStage::beside(&std::env::temp_dir().join("omni-print.pdf"))
            .map_err(|e| e.to_string())?;
        let output = stage.file("print.pdf");
        let info = NSPrintInfo::new();
        let (width, height) = self.setup.page_size();
        info.setOrientation(if self.setup.landscape {
            NSPaperOrientation::Landscape
        } else {
            NSPaperOrientation::Portrait
        });
        info.setPaperSize(NSSize::new(width, height));
        info.setTopMargin(self.setup.margin);
        info.setBottomMargin(self.setup.margin);
        info.setLeftMargin(self.setup.margin);
        info.setRightMargin(self.setup.margin);
        info.setHorizontallyCentered(false);
        info.setVerticallyCentered(false);
        info.setHorizontalPagination(NSPrintingPaginationMode::Fit);
        info.setVerticalPagination(NSPrintingPaginationMode::Automatic);
        // A wider viewport lays out wide and shrinks onto the sheet.
        if let Some(viewport) = self.setup.viewport {
            info.setScalingFactor(self.setup.printable_width() / f64::from(viewport));
        }
        // SAFETY: the disposition and saving-URL keys take these types.
        unsafe {
            info.setJobDisposition(NSPrintSaveJob);
            let url = NSURL::fileURLWithPath(&NSString::from_str(&output.to_string_lossy()));
            let settings = info.dictionary();
            let _: () = msg_send![&*settings, setObject: &*url, forKey: NSPrintJobSavingURL];
        }
        let done = PrintDone::new(mtm);
        let operation = unsafe { self.web.printOperationWithPrintInfo(&info) };
        operation.setShowsPrintPanel(false);
        operation.setShowsProgressPanel(false);
        // WebKit paginates on a second thread; run on this one it deadlocks.
        operation.setCanSpawnSeparateThread(true);
        // SAFETY: WebKit's print view starts with no size and prints blank.
        unsafe {
            if let Some(view) = operation.view() {
                view.setFrame(self.web.bounds());
            }
            operation.runOperationModalForWindow_delegate_didRunSelector_contextInfo(
                &window,
                Some(&done),
                Some(sel!(printOperationDidRun:success:contextInfo:)),
                std::ptr::null_mut(),
            );
        }
        Ok(Step::Printing {
            done,
            _operation: operation,
            _stage: stage,
            output,
        })
    }
}

define_class!(
    // SAFETY: a plain NSObject whose one method matches AppKit's didRun
    // signature.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "OmniPanePrintToPdfDone"]
    #[ivars = Cell<Option<bool>>]
    struct PrintDone;

    impl PrintDone {
        #[unsafe(method(printOperationDidRun:success:contextInfo:))]
        fn did_run(&self, _: &NSPrintOperation, success: Bool, _: *mut std::ffi::c_void) {
            self.ivars().set(Some(success.as_bool()));
        }
    }
);

impl PrintDone {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Cell::new(None));
        unsafe { msg_send![super(this), init] }
    }
}

struct LoaderState {
    document: Document,
    utf8: bool,
    loaded: RefCell<Option<Result<(), String>>>,
}

define_class!(
    // SAFETY: both protocols are main-thread ones and every method matches
    // the protocol's signature.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "OmniPanePrintToPdfLoader"]
    #[ivars = LoaderState]
    struct Loader;

    unsafe impl NSObjectProtocol for Loader {}

    unsafe impl WKURLSchemeHandler for Loader {
        #[unsafe(method(webView:startURLSchemeTask:))]
        fn start(&self, _: &WKWebView, task: &ProtocolObject<dyn WKURLSchemeTask>) {
            self.serve(task);
        }

        // Every task is answered before `start` returns.
        #[unsafe(method(webView:stopURLSchemeTask:))]
        fn stop(&self, _: &WKWebView, _: &ProtocolObject<dyn WKURLSchemeTask>) {}
    }

    unsafe impl WKNavigationDelegate for Loader {
        /// Only the document itself: no refresh or link may leave it.
        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        fn decide(
            &self,
            _: &WKWebView,
            action: &WKNavigationAction,
            decide: &DynBlock<dyn Fn(WKNavigationActionPolicy)>,
        ) {
            let url = unsafe { action.request() }.URL();
            let local = url.and_then(|u| u.scheme()).is_some_and(|scheme| {
                let scheme = scheme.to_string();
                scheme == SCHEME || scheme == "about"
            });
            decide.call((if local {
                WKNavigationActionPolicy::Allow
            } else {
                WKNavigationActionPolicy::Cancel
            },));
        }

        #[unsafe(method(webView:didFinishNavigation:))]
        fn finished(&self, _: &WKWebView, _: Option<&WKNavigation>) {
            self.ivars().loaded.borrow_mut().get_or_insert(Ok(()));
        }

        #[unsafe(method(webView:didFailNavigation:withError:))]
        fn failed(&self, _: &WKWebView, _: Option<&WKNavigation>, error: &NSError) {
            self.fail(error);
        }

        #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
        fn failed_early(&self, _: &WKWebView, _: Option<&WKNavigation>, error: &NSError) {
            self.fail(error);
        }
    }
);

impl Loader {
    fn new(document: Document, utf8: bool, mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(LoaderState {
            document,
            utf8,
            loaded: RefCell::new(None),
        });
        unsafe { msg_send![super(this), init] }
    }

    fn fail(&self, error: &NSError) {
        let reason = format!(
            "WebKit could not load the page: {}",
            error.localizedDescription()
        );
        self.ivars().loaded.borrow_mut().get_or_insert(Err(reason));
    }

    fn serve(&self, task: &ProtocolObject<dyn WKURLSchemeTask>) {
        let state = self.ivars();
        let Some(url) = unsafe { task.request() }.URL() else {
            return;
        };
        let path = url.path().map(|p| p.to_string()).unwrap_or_default();
        let (status, mime, body) = if path == DOCUMENT_PATH {
            let mime = if state.utf8 {
                "text/html; charset=utf-8"
            } else {
                "text/html"
            };
            (200, mime, state.document.html.clone())
        } else {
            match state
                .document
                .root
                .as_deref()
                .and_then(|root| asset(root, &path))
            {
                Some((mime, bytes)) => (200, mime, bytes),
                None => (404, "text/plain", Vec::new()),
            }
        };
        let header = |s: &str| NSString::from_str(s);
        let headers = NSDictionary::from_slices(
            &[
                &*header("Content-Type"),
                &*header("Content-Security-Policy"),
            ],
            &[&*header(mime), &*header(OFFLINE_CSP)],
        );
        let response = NSHTTPURLResponse::initWithURL_statusCode_HTTPVersion_headerFields(
            NSHTTPURLResponse::alloc(),
            &url,
            status,
            Some(&header("HTTP/1.1")),
            Some(&headers),
        );
        let Some(response) = response else {
            return;
        };
        unsafe {
            task.didReceiveResponse(&response);
            task.didReceiveData(&NSData::with_bytes(&body));
            task.didFinish();
        }
    }
}

/// A picture, stylesheet or font inside `root`; links out of it are refused.
fn asset(root: &Path, path: &str) -> Option<(&'static str, Vec<u8>)> {
    let root = root.canonicalize().ok()?;
    let file = root
        .join(path.trim_start_matches('/'))
        .canonicalize()
        .ok()?;
    if !file.starts_with(&root) {
        return None;
    }
    let mime = match file.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "css" => "text/css",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        _ => return None,
    };
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > ASSET_LIMIT {
        return None;
    }
    Some((mime, std::fs::read(file).ok()?))
}

#[cfg(test)]
pub(crate) mod tests;
