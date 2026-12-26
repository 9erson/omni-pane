//! Real WebKit renders on the main thread, reopened in PDFium.

use super::*;
use crate::main_thread_test::on_main_thread;
use objc2_foundation::{NSDate, NSRunLoop};
use omni_core::web_pdf::PaperSize;
use pdfium_render::prelude::*;

pub(crate) fn turn() {
    NSRunLoop::currentRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.02));
}

fn finish(mut render: Render, setup: PageSetup) -> Vec<u8> {
    let pdf = loop {
        if let Some(result) = render.poll() {
            break result.unwrap();
        }
        turn();
    };
    match setup.mode {
        PageMode::Paginated => pdf,
        PageMode::SingleLong => frame_long_page(&pdf, &setup).unwrap(),
    }
}

pub(crate) fn render(document: Document, setup: PageSetup, mtm: MainThreadMarker) -> Vec<u8> {
    finish(Render::document(document, setup, mtm).unwrap(), setup)
}

pub(crate) struct Page {
    pub(crate) width: f32,
    pub(crate) height: f32,
    pub(crate) text: String,
    /// The leftmost and topmost ink of the text, from the page's left and top.
    left: f32,
    top: f32,
}

/// PDFium for a main-thread child; `None` without the library.
pub(crate) fn pdfium() -> Option<&'static Pdfium> {
    let exe = std::env::current_exe().ok();
    let cwd = std::env::current_dir().ok();
    let bindings = crate::pdf::candidate_pdfium_paths(None, exe.as_deref(), cwd.as_deref())
        .iter()
        .find_map(|path| Pdfium::bind_to_library(path).ok())?;
    // Bindings are process-wide; each child binds once and keeps them.
    static PDFIUM: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let pdfium =
        *PDFIUM.get_or_init(|| Box::leak(Box::new(Pdfium::new(bindings))) as *mut _ as usize);
    Some(unsafe { &*(pdfium as *const Pdfium) })
}

/// `None` without the PDFium library, which `scripts/fetch-pdfium.sh` fetches.
pub(crate) fn pages(pdf: &[u8]) -> Option<Vec<Page>> {
    let pdfium = pdfium()?;
    let document = pdfium.load_pdf_from_byte_slice(pdf, None).unwrap();
    Some(
        document
            .pages()
            .iter()
            .map(|page| {
                let text = page.text().unwrap();
                let height = page.height().value;
                let boxes: Vec<PdfRect> = text
                    .chars()
                    .iter()
                    .filter(|c| c.unicode_char().is_some_and(|c| !c.is_whitespace()))
                    .filter_map(|c| c.tight_bounds().ok())
                    .collect();
                Page {
                    width: page.width().value,
                    height,
                    text: text.all(),
                    left: boxes
                        .iter()
                        .map(|b| b.left().value)
                        .fold(f32::MAX, f32::min),
                    top: height - boxes.iter().map(|b| b.top().value).fold(0.0, f32::max),
                }
            })
            .collect(),
    )
}

fn close(a: f32, b: f64) -> bool {
    (f64::from(a) - b).abs() < 1.5
}

fn lines(count: usize) -> String {
    (1..=count).map(|n| format!("line number {n}\n")).collect()
}

pub(crate) fn paginated(mtm: MainThreadMarker) {
    let text = lines(200);
    let setup = PageSetup {
        paper: PaperSize::A4,
        margin: 72.0,
        ..PageSetup::default()
    };
    let document =
        |text: &str| build_document(FormatId::PlainText, Path::new("/n/a.txt"), Some(text));
    let pdf = render(document(&text).unwrap(), setup, mtm);
    let Some(found) = pages(&pdf) else { return };
    assert!(found.len() > 1, "200 lines need several sheets");
    for page in &found {
        assert!(
            close(page.width, 595.28) && close(page.height, 841.89),
            "{}x{}",
            page.width,
            page.height
        );
        assert!(
            page.left >= 70.0 && page.top >= 70.0,
            "{} {}",
            page.left,
            page.top
        );
        assert!(page.left < 90.0, "{}", page.left);
    }
    let all: String = found.iter().map(|p| p.text.as_str()).collect();
    assert!(
        all.contains("line number 1") && all.contains("line number 200"),
        "{all}"
    );

    let wide = PageSetup {
        landscape: true,
        margin: 0.0,
        ..PageSetup::default()
    };
    let found = pages(&render(document("sideways").unwrap(), wide, mtm)).unwrap();
    assert_eq!(found.len(), 1);
    assert!(close(found[0].width, 792.0) && close(found[0].height, 612.0));
    assert!(found[0].left < 8.0, "no margin: {}", found[0].left);

    // A wider viewport lays out wide, so the same type prints smaller.
    let html = "<body style='margin:0'><style>p{display:none}@media(min-width:1000px){p{display:block}}</style><p>desktop only</p><div>always</div>";
    let html = |viewport| {
        let setup = PageSetup {
            viewport,
            ..PageSetup::default()
        };
        let document = build_document(FormatId::Html, Path::new("/n/a.html"), Some(html)).unwrap();
        pages(&render(document, setup, mtm)).unwrap().remove(0).text
    };
    assert!(html(Some(1440)).contains("desktop only"));
    assert!(!html(Some(320)).contains("desktop only"));
}

pub(crate) fn offline(mtm: MainThreadMarker) {
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    server.set_nonblocking(true).unwrap();
    let remote = format!("http://{}", server.local_addr().unwrap());
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().canonicalize().unwrap().join("site");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(
        folder.join("style.css"),
        ".styled::after{content:'from stylesheet'}",
    )
    .unwrap();
    std::fs::write(
        folder.join("../secret.css"),
        ".secret::after{content:'escaped folder'}",
    )
    .unwrap();
    std::os::unix::fs::symlink(folder.join("../secret.css"), folder.join("link.css")).unwrap();
    image::RgbaImage::from_pixel(40, 40, image::Rgba([255, 0, 0, 255]))
        .save(folder.join("dot.png"))
        .unwrap();
    let page = folder.join("page.html");
    std::fs::write(
        &page,
        format!(
            "<!doctype html><meta http-equiv=refresh content='0;url={remote}/refresh'>\
<link rel=stylesheet href='{remote}/a.css'><link rel=stylesheet href=style.css>\
<link rel=stylesheet href=link.css><link rel=stylesheet href='../secret.css'>\
<style>@import '{remote}/import.css'; body{{background:url({remote}/bg.png)}}</style>\
<script src='{remote}/s.js'></script><script>document.body.textContent='scripted'</script>\
<body><img src='{remote}/i.png'><img src=dot.png><iframe src='{remote}/frame'></iframe>\
<iframe src='file:///etc/hosts'></iframe><p>kept text</p><p class=styled></p><p class=secret></p>"
        ),
    )
    .unwrap();
    let document = build_document(FormatId::Html, &page, None).unwrap();
    let pdf = render(document, PageSetup::default(), mtm);
    for _ in 0..25 {
        turn();
    }
    assert!(server.accept().is_err(), "the export reached the network");
    assert!(
        pdf.windows(6).any(|w| w == b"/Image"),
        "the local picture is embedded"
    );
    let Some(found) = pages(&pdf) else { return };
    let text: String = found.iter().map(|p| p.text.as_str()).collect();
    assert!(
        text.contains("kept text") && text.contains("from stylesheet"),
        "{text}"
    );
    for absent in ["scripted", "escaped folder", "localhost"] {
        assert!(!text.contains(absent), "{text}");
    }
}

pub(crate) fn long_page(mtm: MainThreadMarker) {
    let setup = PageSetup {
        mode: PageMode::SingleLong,
        margin: 18.0,
        ..PageSetup::default()
    };
    let markdown = format!("# Title\n\n- [x] task\n\n```\n{}```\n", lines(150));
    let document =
        build_document(FormatId::Markdown, Path::new("/n/a.md"), Some(&markdown)).unwrap();
    let Some(found) = pages(&render(document, setup, mtm)) else {
        return;
    };
    assert_eq!(found.len(), 1);
    let page = &found[0];
    assert!(close(page.width, 612.0), "{}", page.width);
    assert!(page.height > 1500.0, "{}", page.height);
    assert!(
        page.left >= 17.0 && page.top >= 17.0,
        "{} {}",
        page.left,
        page.top
    );
    assert!(page.text.contains("Title") && page.text.contains("line number 150"));

    let short = build_document(FormatId::PlainText, Path::new("/n/a.txt"), Some("short")).unwrap();
    let found = pages(&render(short, setup, mtm)).unwrap();
    assert!(found[0].height < 200.0, "no padding: {}", found[0].height);
}

pub(crate) fn live_page(mtm: MainThreadMarker) {
    let frame = NSRect::new(NSPoint::ZERO, NSSize::new(500.0, 400.0));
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
        web.loadHTMLString_baseURL(
            &NSString::from_str("<body><script>document.body.textContent='live state'</script>"),
            None,
        );
        (web, window)
    };
    for _ in 0..500 {
        turn();
        if !unsafe { web.isLoading() } {
            break;
        }
    }
    for mode in [PageMode::Paginated, PageMode::SingleLong] {
        let setup = PageSetup {
            mode,
            ..PageSetup::default()
        };
        let pdf = finish(Render::live(web.clone(), setup).unwrap(), setup);
        let Some(found) = pages(&pdf) else { return };
        assert!(close(found[0].width, 612.0), "{}", found[0].width);
        assert!(found[0].text.contains("live state"), "{}", found[0].text);
    }
}

#[test]
fn web_pdf_paginates_on_the_chosen_paper() {
    on_main_thread("web_pdf_paginated");
}

#[test]
fn web_pdf_local_html_stays_offline_and_in_its_folder() {
    on_main_thread("web_pdf_offline");
}

#[test]
fn web_pdf_single_long_page() {
    on_main_thread("web_pdf_long_page");
}

#[test]
fn web_pdf_captures_a_live_page() {
    on_main_thread("web_pdf_live_page");
}

/// The whole job, its worker on another thread as in the app.
pub(crate) fn job_publishes(_: MainThreadMarker) {
    use omni_core::jobs::{JobQueue, JobState, SchedulerPolicy};
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().canonicalize().unwrap().join("a.txt");
    let wanted = source.with_extension("pdf");
    std::fs::write(&source, "from disk").unwrap();
    std::fs::write(&wanted, "keep me").unwrap();
    let mut queue = JobQueue::new(SchedulerPolicy::for_cores(2));
    for cancel in [false, true] {
        let setup = PageSetup::default();
        let input = input(FormatId::PlainText, source.clone(), None, false);
        let (job, requests) = render_job(
            "Export".into(),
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
            futures::executor::block_on(answer(request, setup, None, || {
                turn();
                std::future::ready(())
            }));
        }
        queue.finish(id, worker.join().unwrap(), 0);
        let state = queue.get(id).unwrap().state();
        let expected = if cancel {
            JobState::Cancelled
        } else {
            JobState::Succeeded
        };
        assert_eq!(state, expected);
    }
    assert_eq!(std::fs::read_to_string(&wanted).unwrap(), "keep me");
    assert_eq!(std::fs::read_to_string(&source).unwrap(), "from disk");
    let written = std::fs::read(source.with_file_name("a-1.pdf")).unwrap();
    assert!(!source.with_file_name("a-2.pdf").exists());
    if let Some(found) = pages(&written) {
        assert!(found[0].text.contains("from disk"));
    }
}

#[test]
fn web_pdf_job_publishes_without_clobbering_and_cancels() {
    on_main_thread("web_pdf_job");
}

/// #635: the formatted book keeps non-Latin text, headings and pictures.
pub(crate) fn epub_book(mtm: MainThreadMarker) {
    use omni_core::epub_write::{Metadata, markdown_source, write_epub};
    let dir = tempfile::tempdir().unwrap();
    image::RgbImage::from_pixel(64, 64, image::Rgb([200, 30, 30]))
        .save(dir.path().join("p.png"))
        .unwrap();
    let source = markdown_source(
        "# Chapitre éàü\n\n漢字テキスト\n\n![p](p.png)\n\n# Second\n\nend\n",
        Some(dir.path()),
    );
    let book = dir.path().join("b.epub");
    let bytes = write_epub(&source, &Metadata::default(), None).unwrap();
    std::fs::write(&book, bytes).unwrap();
    let setup = PageSetup::default();
    let document = build_document(FormatId::Epub, &book, None).unwrap();
    let pdf = render(document, setup, mtm);
    let loaded = lopdf::Document::load_mem(&pdf).unwrap();
    assert!(
        loaded.objects.values().any(|object| {
            object.as_stream().is_ok_and(|s| {
                s.dict.get(b"Subtype").and_then(|v| v.as_name()).ok() == Some(b"Image".as_slice())
            })
        }),
        "no picture in the PDF"
    );
    let Some(found) = pages(&pdf) else { return };
    assert_eq!(found.len(), 2, "each chapter starts its own page");
    assert!(found[0].text.contains("Chapitre éàü"), "{}", found[0].text);
    assert!(found[0].text.contains("漢字"), "{}", found[0].text);
    assert!(found[1].text.contains("Second"));
}

#[test]
fn web_pdf_epub_keeps_unicode_and_pictures() {
    on_main_thread("web_pdf_epub");
}
