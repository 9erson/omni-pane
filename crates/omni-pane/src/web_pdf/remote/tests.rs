//! Real WebKit loads of a local server on the main thread.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use image::RgbaImage;
use objc2::MainThreadMarker;
use objc2::rc::autoreleasepool;
use objc2_foundation::{NSDate, NSRunLoop};
use omni_core::capture::website::WebsitePage;
use omni_core::capture::{Area, CaptureSetup, compose};
use omni_core::image_export::ExportFormat;
use omni_core::web_pdf::PageSetup;

use crate::main_thread_test::on_main_thread;
use crate::web_capture::Capture;
use crate::web_pdf::Page;

/// Red, turned green by the page's own script a second after loading. It also
/// keeps calling home, tries to leave for a file, and sets a cookie.
const PAGE: &str = "<body style='margin:0;height:1800px;background:#f00'>\
<img loading='lazy' src='/late.png' style='position:absolute;top:1700px'><script>\
setTimeout(() => document.body.style.background = '#0f0', 1000);\
setTimeout(() => location.href = 'file:///etc/hosts', 100);\
setInterval(() => fetch('/ping'), 100);</script>";

/// One request line and its `Cookie` header.
type Seen = Arc<Mutex<Vec<(String, String)>>>;

pub(crate) struct Server {
    pub(crate) url: String,
    seen: Seen,
}

impl Server {
    pub(crate) fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let seen: Seen = Default::default();
        let log = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let log = log.clone();
                std::thread::spawn(move || answer(stream, &log));
            }
        });
        Self { url, seen }
    }

    fn requests(&self, path: &str) -> Vec<String> {
        let line = format!("GET {path} ");
        let seen = self.seen.lock().unwrap();
        let matching = seen.iter().filter(|(l, _)| l.starts_with(&line));
        matching.map(|(_, cookie)| cookie.clone()).collect()
    }
}

fn answer(stream: std::net::TcpStream, log: &Seen) {
    let mut lines = BufReader::new(&stream).lines().map_while(Result::ok);
    let Some(request) = lines.next() else { return };
    let cookie = lines
        .take_while(|l| !l.is_empty())
        .find_map(|l| l.strip_prefix("Cookie: ").map(str::to_owned))
        .unwrap_or_default();
    let (status, body) = match request.split(' ').nth(1) {
        Some("/") => ("200 OK", PAGE),
        Some("/download") => ("200 OK", "PK"),
        _ => ("404 Not Found", ""),
    };
    let kind = if request.contains("/download") {
        "application/zip"
    } else {
        "text/html"
    };
    log.lock().unwrap().push((request, cookie));
    let _ = write!(
        &stream,
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nSet-Cookie: seen=1; Max-Age=600\r\n\
Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

fn turn() {
    NSRunLoop::currentRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.02));
}

fn page(server: &Server, wait_ms: u64) -> WebsitePage {
    WebsitePage {
        url: server.url.clone(),
        viewport: (400, 300),
        wait_ms,
    }
}

fn shoot(page: WebsitePage, area: Area, mtm: MainThreadMarker) -> RgbaImage {
    let setup = CaptureSetup {
        format: ExportFormat::Png,
        quality: 90,
        area,
        scale: 1,
        window: page.viewport,
    };
    // The pool lets the view go as soon as the capture does.
    autoreleasepool(|_| {
        let mut capture = Capture::open(Page::Website(page), setup, None, mtm).unwrap();
        let (plan, tiles) = loop {
            if let Some(result) = capture.poll() {
                break result.unwrap();
            }
            turn();
        };
        compose(&plan, 1, tiles).unwrap()
    })
}

fn colour(image: &RgbaImage) -> [bool; 3] {
    let p = image.get_pixel(200, 150).0;
    [p[0] > 200, p[1] > 200, p[2] > 200]
}

pub(crate) fn screenshots(mtm: MainThreadMarker) {
    let server = Server::start();
    let early = shoot(page(&server, 0), Area::Viewport, mtm);
    assert_eq!(early.dimensions(), (400, 300));
    assert_eq!(colour(&early), [true, false, false]);

    // After the delay the page's script has run, and it never left for a file.
    let started = Instant::now();
    let settled = shoot(page(&server, 2000), Area::Viewport, mtm);
    assert!(started.elapsed() >= Duration::from_secs(2));
    assert_eq!(colour(&settled), [false, true, false]);

    // A lazy picture below the fold does not hold the capture up.
    let full = shoot(page(&server, 0), Area::FullPage, mtm);
    assert_eq!(full.dimensions(), (400, 1800));

    // Every capture starts without the cookies of the one before.
    let cookies = server.requests("/");
    assert_eq!(cookies, ["", "", ""], "a cookie was carried over");

    // The view is gone: its script has stopped calling.
    for _ in 0..25 {
        turn();
    }
    let calls = server.requests("/ping").len();
    assert!(calls > 0, "the page never ran its timer");
    for _ in 0..100 {
        turn();
    }
    assert_eq!(server.requests("/ping").len(), calls);
}

fn print(setup: PageSetup, page: WebsitePage, mtm: MainThreadMarker) -> Vec<u8> {
    let mut render = crate::web_pdf::Render::open(Page::Website(page), setup, None, mtm).unwrap();
    loop {
        if let Some(result) = render.poll() {
            return result.unwrap();
        }
        turn();
    }
}

pub(crate) fn pdfs(mtm: MainThreadMarker) {
    let server = Server::start();
    let pages = |bytes: &[u8]| lopdf::Document::load_mem(bytes).unwrap().get_pages().len();
    let setup = PageSetup {
        viewport: Some(400),
        ..PageSetup::default()
    };
    assert!(pages(&print(setup, page(&server, 0), mtm)) > 1);
    let long = PageSetup {
        mode: omni_core::web_pdf::PageMode::SingleLong,
        ..setup
    };
    assert_eq!(pages(&print(long, page(&server, 0), mtm)), 1);
}

fn refusal(url: String, mtm: MainThreadMarker) -> String {
    let target = WebsitePage {
        url,
        viewport: (400, 300),
        wait_ms: 0,
    };
    let mut render =
        crate::web_pdf::Render::open(Page::Website(target), PageSetup::default(), None, mtm)
            .unwrap();
    loop {
        if let Some(result) = render.poll() {
            break result.unwrap_err();
        }
        turn();
    }
}

/// A download, or a port nothing listens on, is reported, not captured.
pub(crate) fn unreachable(mtm: MainThreadMarker) {
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let reason = refusal(format!("http://127.0.0.1:{port}/"), mtm);
    assert!(reason.contains("could not load"), "{reason}");
    let server = Server::start();
    let reason = refusal(format!("{}download", server.url), mtm);
    assert!(reason.contains("is a download"), "{reason}");
}

#[test]
fn website_capture_shoots_an_isolated_page() {
    on_main_thread("website_screenshots");
}

#[test]
fn website_capture_prints_a_page() {
    on_main_thread("website_pdfs");
}

#[test]
fn website_capture_reports_an_unreachable_address() {
    on_main_thread("website_unreachable");
}
