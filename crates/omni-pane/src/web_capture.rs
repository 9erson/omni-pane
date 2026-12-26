//! Page screenshots (#633) with WebKit's `takeSnapshot`, on the offscreen or
//! live views of [`crate::web_pdf::Render`].
//!
//! A full page is shot one window at a time and stitched: the view is
//! scrolled, shot and finally put back. Fixed elements show in the first row
//! only and sticky ones sit in their natural place. The app's scripts run in
//! their own content world, which page scripts cannot see.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use block2::RcBlock;
use gpui::{Context, Window};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{NSBitmapImageRep, NSColorRenderingIntent, NSColorSpace, NSImage};
use objc2_foundation::{NSError, NSNumber, NSString};
use objc2_web_kit::{WKContentWorld, WKSnapshotConfiguration, WKWebView};

use omni_core::capture::{Area, CaptureSetup, Plan, Tile, compose, encode, plan, targets};
use omni_core::convert::{FormatId, OperationKind};
use omni_core::jobs::{Collision, ConcurrencyClass, Job, JobKind, JobStage};
use omni_core::web_pdf::PageSetup;

use crate::Workspace;
use crate::web_pdf::{Document, Input, Page, Render};

mod sheet;

const TIMEOUT: Duration = Duration::from_secs(120);

/// The page's size, its window in CSS pixels, and where it is scrolled.
const MEASURE: &str = "(() => { const d = document.documentElement, b = document.body;
return JSON.stringify([
document.readyState === 'complete' && Array.from(document.images).every(i => i.complete || i.loading === 'lazy'),
Math.max(d.scrollWidth, b ? b.scrollWidth : 0),
Math.max(d.scrollHeight, b ? b.scrollHeight : 0),
window.innerWidth, window.innerHeight, window.scrollX, window.scrollY]); })()";

/// Remember the reader's place and every style about to change.
const PREPARE: &str =
    "window.omniShot = {x: window.scrollX, y: window.scrollY, old: [], fixed: []};
for (const el of [document.documentElement, ...document.querySelectorAll('*')]) {
  const position = getComputedStyle(el).position;
  const root = el === document.documentElement || el === document.body;
  if (position !== 'fixed' && position !== 'sticky' && !root) continue;
  window.omniShot.old.push([el, el.getAttribute('style')]);
  if (root) el.style.setProperty('scroll-behavior', 'auto', 'important');
  if (position === 'sticky') el.style.setProperty('position', 'static', 'important');
  if (position === 'fixed') window.omniShot.fixed.push(el);
}";

const RESTORE: &str = "if (window.omniShot) {
  for (const [el, style] of window.omniShot.old)
    style === null ? el.removeAttribute('style') : el.setAttribute('style', style);
  window.scrollTo(window.omniShot.x, window.omniShot.y);
  delete window.omniShot;
}";

type Slot<T> = Rc<RefCell<Option<Result<T, String>>>>;

enum Step {
    Loading,
    Measuring(Slot<String>),
    Scrolling(Slot<String>),
    Shooting(Slot<Vec<u8>>, (f64, f64)),
}

/// One screenshot in progress. Main thread only; call [`Capture::poll`] until
/// it answers, letting the run loop turn in between.
pub(crate) struct Capture {
    render: Render,
    setup: CaptureSetup,
    step: Step,
    plan: Option<Plan>,
    /// Window size in points, and points per CSS pixel.
    view: (f64, f64),
    zoom: f64,
    tiles: Vec<Tile>,
    /// The page's styles and scroll position need putting back.
    changed: bool,
    started: Instant,
}

impl Drop for Capture {
    fn drop(&mut self) {
        if self.changed {
            drop(evaluate(self.render.web(), RESTORE));
        }
    }
}

/// Run `script` in the app's own world; its value arrives as a string.
fn evaluate(web: &WKWebView, script: &str) -> Slot<String> {
    let slot: Slot<String> = Default::default();
    let answer = slot.clone();
    let done = RcBlock::new(move |value: *mut AnyObject, error: *mut NSError| {
        // SAFETY: WebKit passes a live object or null for each.
        let text = unsafe { value.as_ref() }.and_then(|v| v.downcast_ref::<NSString>());
        *answer.borrow_mut() = Some(match unsafe { error.as_ref() } {
            Some(error) => Err(error.localizedDescription().to_string()),
            None => Ok(text.map(|t| t.to_string()).unwrap_or_default()),
        });
    });
    // SAFETY: the handler takes the types WebKit documents.
    unsafe {
        web.evaluateJavaScript_inFrame_inContentWorld_completionHandler(
            &NSString::from_str(script),
            None,
            &WKContentWorld::defaultClientWorld(web.mtm()),
            Some(&done),
        );
    }
    slot
}

/// The picture as sRGB TIFF bytes, which decode off the main thread.
fn tiff(image: &NSImage) -> Option<Vec<u8>> {
    let rep = NSBitmapImageRep::imageRepWithData(&*image.TIFFRepresentation()?)?;
    let srgb = rep.bitmapImageRepByConvertingToColorSpace_renderingIntent(
        &NSColorSpace::sRGBColorSpace(),
        NSColorRenderingIntent::Default,
    )?;
    Some(srgb.TIFFRepresentation()?.to_vec())
}

impl Capture {
    pub(crate) fn document(
        document: Document,
        setup: CaptureSetup,
        mtm: MainThreadMarker,
    ) -> Result<Self, String> {
        let (width, height) = setup.window;
        let page = PageSetup {
            viewport: Some(width),
            ..PageSetup::default()
        };
        let render = Render::document(document, page, mtm)?;
        render.resize(width.into(), height.into());
        Ok(Self::new(render, setup))
    }

    /// Load whatever a job asks for and shoot it.
    pub(crate) fn open(
        page: Page,
        setup: CaptureSetup,
        live: Option<&Retained<WKWebView>>,
        mtm: MainThreadMarker,
    ) -> Result<Self, String> {
        match (page, live) {
            (Page::Document(document), _) => Self::document(document, setup, mtm),
            (Page::Website(page), _) => {
                let render = Render::website(&page, PageSetup::default(), mtm)?;
                Ok(Self::new(render, setup))
            }
            (Page::Live, Some(web)) => Self::live(web.clone(), setup),
            (Page::Live, None) => Err("The page is no longer open".into()),
        }
    }

    /// Shoot a page that is already on screen, without loading it again.
    pub(crate) fn live(web: Retained<WKWebView>, setup: CaptureSetup) -> Result<Self, String> {
        Ok(Self::new(Render::live(web, PageSetup::default())?, setup))
    }

    fn new(render: Render, setup: CaptureSetup) -> Self {
        Self {
            render,
            setup,
            step: Step::Loading,
            plan: None,
            view: (0.0, 0.0),
            zoom: 1.0,
            tiles: Vec::new(),
            changed: false,
            started: Instant::now(),
        }
    }

    pub(crate) fn poll(&mut self) -> Option<Result<(Plan, Vec<Tile>), String>> {
        if self.started.elapsed() > TIMEOUT {
            return Some(Err("WebKit took too long to capture the page".into()));
        }
        match self.advance() {
            Ok(done) => done.map(Ok),
            Err(reason) => Some(Err(reason)),
        }
    }

    fn advance(&mut self) -> Result<Option<(Plan, Vec<Tile>)>, String> {
        match &self.step {
            Step::Loading => match self.render.loaded() {
                None => {}
                Some(loaded) => {
                    loaded?;
                    self.step = Step::Measuring(evaluate(self.render.web(), MEASURE));
                }
            },
            Step::Measuring(slot) => {
                let Some(answer) = slot.borrow_mut().take() else {
                    return Ok(None);
                };
                type Size = (bool, f64, f64, f64, f64, f64, f64);
                let (ready, width, height, inner_w, _, x, y) =
                    serde_json::from_str::<Size>(&answer?).map_err(|e| e.to_string())?;
                if !ready {
                    self.step = Step::Measuring(evaluate(self.render.web(), MEASURE));
                    return Ok(None);
                }
                let bounds = self.render.web().bounds().size;
                self.view = (bounds.width.floor(), bounds.height.floor());
                self.zoom = if inner_w > 0.0 {
                    bounds.width / inner_w
                } else {
                    1.0
                };
                let content = ((width * self.zoom).floor(), (height * self.zoom).floor());
                let plan = plan(content, self.view, &self.setup)?;
                let full = self.setup.area == Area::FullPage;
                self.plan = Some(plan);
                if full {
                    self.changed = true;
                    drop(evaluate(self.render.web(), PREPARE));
                    self.step = self.scroll();
                } else {
                    self.step = self.shoot((x * self.zoom, y * self.zoom));
                }
            }
            Step::Scrolling(slot) => {
                let Some(answer) = slot.borrow_mut().take() else {
                    return Ok(None);
                };
                let (ready, x, y) = serde_json::from_str::<(bool, f64, f64)>(&answer?)
                    .map_err(|e| e.to_string())?;
                // Pictures that load on scroll get to arrive.
                self.step = if ready {
                    self.shoot((x * self.zoom, y * self.zoom))
                } else {
                    self.scroll()
                };
            }
            Step::Shooting(slot, at) => {
                let at = *at;
                let Some(answer) = slot.borrow_mut().take() else {
                    return Ok(None);
                };
                let full = self.setup.area == Area::FullPage;
                self.tiles.push(Tile {
                    x: if full { at.0 } else { 0.0 },
                    y: if full { at.1 } else { 0.0 },
                    width: self.view.0,
                    height: self.view.1,
                    bytes: answer?,
                });
                let plan = self.plan.as_ref().ok_or("The capture lost its plan")?;
                if full && self.tiles.len() < plan.xs.len() * plan.ys.len() {
                    self.step = self.scroll();
                } else {
                    let plan = self.plan.take().ok_or("The capture lost its plan")?;
                    return Ok(Some((plan, std::mem::take(&mut self.tiles))));
                }
            }
        }
        Ok(None)
    }

    /// Move to the next tile, row by row.
    fn scroll(&self) -> Step {
        let Some(plan) = &self.plan else {
            return Step::Loading;
        };
        let index = self.tiles.len();
        let x = plan.xs[index % plan.xs.len()] / self.zoom;
        let y = plan.ys[index / plan.xs.len()] / self.zoom;
        let hide = index > 0;
        let script = format!(
            "if ({hide}) for (const el of window.omniShot.fixed)
  el.style.setProperty('visibility', 'hidden', 'important');
window.scrollTo({x}, {y});
JSON.stringify([Array.from(document.images).every(i => i.complete || i.loading === 'lazy'),
window.scrollX, window.scrollY])"
        );
        Step::Scrolling(evaluate(self.render.web(), &script))
    }

    fn shoot(&self, at: (f64, f64)) -> Step {
        let web = self.render.web();
        let slot: Slot<Vec<u8>> = Default::default();
        let answer = slot.clone();
        let done = RcBlock::new(move |image: *mut NSImage, error: *mut NSError| {
            // SAFETY: WebKit passes a live object or null for each.
            *answer.borrow_mut() = Some(match unsafe { image.as_ref() } {
                Some(image) => tiff(image).ok_or_else(|| "Could not read the screenshot".into()),
                None => Err(unsafe { error.as_ref() }.map_or_else(
                    || "WebKit could not capture the page".into(),
                    |e| e.localizedDescription().to_string(),
                )),
            });
        });
        // SAFETY: the configuration takes a rect in view points and a width.
        unsafe {
            let configuration = WKSnapshotConfiguration::new(web.mtm());
            let mut rect = web.bounds();
            rect.size.width = self.view.0;
            rect.size.height = self.view.1;
            configuration.setRect(rect);
            configuration.setSnapshotWidth(Some(&NSNumber::new_f64(
                self.view.0 * f64::from(self.setup.scale),
            )));
            configuration.setAfterScreenUpdates(true);
            web.takeSnapshotWithConfiguration_completionHandler(Some(&configuration), &done);
        }
        Step::Shooting(slot, at)
    }
}

impl Workspace {
    /// The options sheet for Capture Page Screenshot (#633).
    pub(crate) fn open_capture_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut source) = self.web_source(cx) else {
            self.report_toast("Nothing to capture in the active tab", cx);
            return;
        };
        // A rendered HTML preview is shot as it stands.
        if source.info.format == FormatId::Html && source.page.is_none() {
            source.page = self.current_html_page(self.state.current(), cx);
        }
        let targets = targets(source.page.is_none());
        if let Some(reason) = targets.first().and_then(|t| t.availability.reason()) {
            let reason = reason.to_owned();
            self.report_toast(reason, cx);
            return;
        }
        self.present_convert_sheet(OperationKind::Convert, source, targets, None, window, cx);
    }
}

type Shots = Result<(Plan, Vec<Tile>), String>;

struct Request {
    page: Page,
    // Only the real `serve` reads this; the windowed-test one does not.
    #[cfg_attr(test, allow(dead_code))]
    cancelled: Arc<AtomicBool>,
    reply: mpsc::SyncSender<Shots>,
}

/// The screenshot as a managed job plus the foreground loop serving it, as in
/// [`crate::web_pdf::job`].
pub(crate) fn job(
    title: String,
    source: PathBuf,
    wanted: PathBuf,
    setup: CaptureSetup,
    input: Input,
    live: Option<Retained<WKWebView>>,
    executor: gpui::BackgroundExecutor,
) -> (Job, impl Future<Output = ()>) {
    let (job, incoming) = capture_job(title, source, wanted, setup, input);
    (job, serve(incoming, setup, live, executor))
}

fn capture_job(
    title: String,
    source: PathBuf,
    wanted: PathBuf,
    setup: CaptureSetup,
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
            ctx.step("Capturing");
            let page = input.page()?;
            let cancelled = Arc::new(AtomicBool::new(false));
            let (reply, answer) = mpsc::sync_channel(1);
            requests
                .send_blocking(Request {
                    page,
                    cancelled: cancelled.clone(),
                    reply,
                })
                .map_err(|_| "The window that started this capture is gone")?;
            let (plan, tiles) = loop {
                match answer.recv_timeout(Duration::from_millis(50)) {
                    Ok(result) => break result?,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if let Err(reason) = ctx.check() {
                            cancelled.store(true, Ordering::Relaxed);
                            return Err(reason);
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        return Err("The capture was interrupted".into());
                    }
                }
            };
            ctx.step("Encoding");
            let pixels = compose(&plan, setup.scale, tiles)?;
            ctx.check()?;
            let bytes = encode(pixels, &setup)?;
            ctx.check()?;
            let stage = JobStage::beside(&wanted).map_err(|e| e.to_string())?;
            let staged = stage.file("capture");
            std::fs::write(&staged, bytes).map_err(|e| e.to_string())?;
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
    setup: CaptureSetup,
    live: Option<Retained<WKWebView>>,
    executor: gpui::BackgroundExecutor,
) {
    while let Ok(request) = incoming.recv().await {
        let started = MainThreadMarker::new()
            .ok_or_else(|| "WebKit needs the main thread".to_owned())
            .and_then(|mtm| Capture::open(request.page, setup, live.as_ref(), mtm));
        let result = match started {
            Err(reason) => Err(reason),
            Ok(mut capture) => loop {
                if let Some(result) = capture.poll() {
                    break result;
                }
                // Dropping the capture stops the load and restores the page.
                if request.cancelled.load(Ordering::Relaxed) {
                    break Err("Cancelled".into());
                }
                executor.timer(Duration::from_millis(16)).await;
            },
        };
        let _ = request.reply.send(result);
    }
}

/// Windowed tests have no main thread for WebKit: they record the document and
/// get one blank shot back. `main_thread_test` captures for real.
#[cfg(test)]
fn serve(
    incoming: smol::channel::Receiver<Request>,
    _: CaptureSetup,
    _: Option<Retained<WKWebView>>,
    _: gpui::BackgroundExecutor,
) -> std::future::Ready<()> {
    std::thread::spawn(move || {
        while let Ok(request) = incoming.recv_blocking() {
            if let Page::Document(document) = request.page {
                crate::web_pdf::seen::DOCUMENTS.lock().unwrap().push((
                    document.root.unwrap_or_default(),
                    String::from_utf8_lossy(&document.html).into_owned(),
                ));
            }
            let mut bytes = std::io::Cursor::new(Vec::new());
            image::RgbaImage::new(1, 1)
                .write_to(&mut bytes, image::ImageFormat::Tiff)
                .unwrap();
            let plan = Plan {
                width: 1,
                height: 1,
                xs: Vec::new(),
                ys: Vec::new(),
            };
            let tile = Tile {
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 1.0,
                bytes: bytes.into_inner(),
            };
            let _ = request.reply.send(Ok((plan, vec![tile])));
        }
    });
    std::future::ready(())
}

#[cfg(test)]
pub(crate) mod tests;
