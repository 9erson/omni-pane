//! Real WebKit snapshots on the main thread.

use super::*;
use crate::main_thread_test::on_main_thread;
use image::RgbaImage;
use objc2::{MainThreadOnly, msg_send};
use objc2_app_kit::{NSBackingStoreType, NSWindow, NSWindowStyleMask};
use objc2_foundation::{NSDate, NSPoint, NSRect, NSRunLoop, NSSize};
use objc2_web_kit::WKWebViewConfiguration;
use omni_core::image_export::ExportFormat;

fn turn() {
    NSRunLoop::currentRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.02));
}

/// Red, then green, then blue, each as tall as the window, under a fixed black
/// bar that a stitched page must show once.
const PAGE: &str = "<body style='margin:0'>\
<div style='position:fixed;top:0;left:0;width:100%;height:20px;background:#000'></div>\
<div style='height:300px;background:#f00'></div>\
<div style='height:300px;background:#0f0'></div>\
<div style='height:300px;background:#00f'></div>";

fn setup(area: Area, scale: u32) -> CaptureSetup {
    CaptureSetup {
        format: ExportFormat::Png,
        quality: 90,
        area,
        scale,
        window: (400, 300),
    }
}

fn finish(mut capture: Capture) -> RgbaImage {
    let scale = capture.setup.scale;
    let (plan, tiles) = loop {
        if let Some(result) = capture.poll() {
            break result.unwrap();
        }
        turn();
    };
    compose(&plan, scale, tiles).unwrap()
}

#[track_caller]
fn is(image: &RgbaImage, x: u32, y: u32, expected: [u8; 3]) {
    let found = image.get_pixel(x, y).0;
    let near = |i: usize| found[i].abs_diff(expected[i]) < 40;
    assert!(
        near(0) && near(1) && near(2),
        "({x}, {y}): {found:?} is not {expected:?}"
    );
}

fn stitched(image: &RgbaImage) {
    assert_eq!(image.dimensions(), (800, 1800));
    is(image, 400, 10, [0, 0, 0]);
    is(image, 400, 300, [255, 0, 0]);
    // Where the fixed bar would repeat on the second and third shots.
    is(image, 400, 610, [0, 255, 0]);
    is(image, 400, 1210, [0, 0, 255]);
    is(image, 400, 1790, [0, 0, 255]);
}

pub(crate) fn document_shots(mtm: MainThreadMarker) {
    let document = || Document {
        html: PAGE.into(),
        utf8: true,
        root: None,
        setup: None,
    };
    let shot = finish(Capture::document(document(), setup(Area::Viewport, 1), mtm).unwrap());
    assert_eq!(shot.dimensions(), (400, 300));
    is(&shot, 200, 150, [255, 0, 0]);
    stitched(&finish(
        Capture::document(document(), setup(Area::FullPage, 2), mtm).unwrap(),
    ));
}

fn scroll_of(web: &WKWebView) -> String {
    let slot = evaluate(web, "String(window.scrollY)");
    loop {
        if let Some(answer) = slot.borrow_mut().take() {
            return answer.unwrap();
        }
        turn();
    }
}

/// A live view, hidden as it is under the options sheet, keeps what its
/// scripts drew and the reader's place.
pub(crate) fn live_page(mtm: MainThreadMarker) {
    let frame = NSRect::new(NSPoint::ZERO, NSSize::new(400.0, 300.0));
    let (web, _window) = unsafe {
        let web = WKWebView::initWithFrame_configuration(
            WKWebView::alloc(mtm),
            frame,
            &WKWebViewConfiguration::new(mtm),
        );
        let window = NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            frame,
            NSWindowStyleMask::Borderless,
            NSBackingStoreType::Buffered,
            false,
        );
        window.setReleasedWhenClosed(false);
        window.setContentView(Some(&web));
        let html = format!("{PAGE}<script>scrollTo(0, 300)</script>");
        web.loadHTMLString_baseURL(&NSString::from_str(&html), None);
        (web, window)
    };
    for _ in 0..500 {
        turn();
        if !unsafe { web.isLoading() } {
            break;
        }
    }
    let _: () = unsafe { msg_send![&*web, setHidden: true] };
    let shot = finish(Capture::live(web.clone(), setup(Area::Viewport, 1)).unwrap());
    assert_eq!(shot.dimensions(), (400, 300));
    is(&shot, 200, 150, [0, 255, 0]);
    stitched(&finish(
        Capture::live(web.clone(), setup(Area::FullPage, 2)).unwrap(),
    ));
    assert_eq!(scroll_of(&web), "300");
}

/// The website job loads its address, writes beside an existing file, and a
/// cancellation during the settle delay tears the view down with nothing
/// written.
pub(crate) fn website_job(mtm: MainThreadMarker) {
    use omni_core::capture::website::WebsitePage;
    use omni_core::jobs::{JobQueue, JobState, SchedulerPolicy};
    let server = crate::web_pdf::remote::tests::Server::start();
    let dir = tempfile::tempdir().unwrap();
    let wanted = dir.path().canonicalize().unwrap().join("site.png");
    std::fs::write(&wanted, "keep me").unwrap();
    let mut queue = JobQueue::new(SchedulerPolicy::for_cores(2));
    let setup = setup(Area::Viewport, 1);
    for cancel in [true, false] {
        let input = Input::Website(WebsitePage {
            url: server.url.clone(),
            viewport: (400, 300),
            wait_ms: if cancel { 15_000 } else { 0 },
        });
        let (job, requests) = capture_job(
            "Capture".into(),
            wanted.clone(),
            wanted.clone(),
            setup,
            input,
        );
        let id = queue.enqueue(job, 0);
        let run = queue.start_ready(0).remove(0);
        let worker = std::thread::spawn(move || run.run());
        let request = requests.recv_blocking().unwrap();
        let mut capture = Capture::open(request.page, setup, None, mtm).unwrap();
        if cancel {
            for _ in 0..25 {
                assert!(capture.poll().is_none());
                turn();
            }
            assert!(queue.cancel(id, 0));
            drop(capture);
        } else {
            let shots = loop {
                if let Some(result) = capture.poll() {
                    break result;
                }
                turn();
            };
            request.reply.send(shots).unwrap();
        }
        queue.finish(id, worker.join().unwrap(), 0);
        let expected = if cancel {
            JobState::Cancelled
        } else {
            JobState::Succeeded
        };
        assert_eq!(queue.get(id).unwrap().state(), expected);
        assert_eq!(wanted.with_file_name("site-1.png").exists(), !cancel);
    }
    assert_eq!(std::fs::read_to_string(&wanted).unwrap(), "keep me");
}

/// The job writes beside an existing file, never over it, and a cancelled one
/// writes nothing.
pub(crate) fn job_publishes(mtm: MainThreadMarker) {
    use omni_core::jobs::{JobQueue, JobState, SchedulerPolicy};
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().canonicalize().unwrap().join("page.html");
    let wanted = source.with_extension("png");
    std::fs::write(&wanted, "keep me").unwrap();
    let mut queue = JobQueue::new(SchedulerPolicy::for_cores(2));
    let setup = setup(Area::Viewport, 1);
    for cancel in [false, true] {
        let input = Input::Document(Box::new(|| {
            Ok(Document {
                html: PAGE.into(),
                utf8: true,
                root: None,
                setup: None,
            })
        }));
        let (job, requests) = capture_job(
            "Capture".into(),
            source.clone(),
            wanted.clone(),
            setup,
            input,
        );
        let id = queue.enqueue(job, 0);
        let run = queue.start_ready(0).remove(0);
        let worker = std::thread::spawn(move || run.run());
        let request = requests.recv_blocking().unwrap();
        if cancel {
            assert!(queue.cancel(id, 0));
        } else {
            let mut capture = Capture::open(request.page, setup, None, mtm).unwrap();
            let shots = loop {
                if let Some(result) = capture.poll() {
                    break result;
                }
                turn();
            };
            request.reply.send(shots).unwrap();
        }
        queue.finish(id, worker.join().unwrap(), 0);
        let expected = if cancel {
            JobState::Cancelled
        } else {
            JobState::Succeeded
        };
        assert_eq!(queue.get(id).unwrap().state(), expected);
    }
    assert_eq!(std::fs::read_to_string(&wanted).unwrap(), "keep me");
    let written = image::open(source.with_file_name("page-1.png")).unwrap();
    assert_eq!((written.width(), written.height()), (400, 300));
    assert!(!source.with_file_name("page-2.png").exists());
}

#[test]
fn web_capture_shoots_the_window_and_stitches_the_page() {
    on_main_thread("web_capture_document");
}

#[test]
fn web_capture_keeps_a_live_pages_state() {
    on_main_thread("web_capture_live");
}

#[test]
fn web_capture_publishes_without_clobbering() {
    on_main_thread("web_capture_job");
}

#[test]
fn web_capture_publishes_a_website() {
    on_main_thread("website_job");
}
