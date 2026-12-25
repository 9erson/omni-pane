//! Test bodies that need the process's main thread, where AppKit insists on
//! living. The test harness gives every test a thread of its own, so such a
//! test starts this binary again with its name in the environment; a static
//! initializer sees the name and runs the body before the harness starts.

use objc2::MainThreadMarker;
use std::time::{Duration, Instant};

const NAME: &str = "OMNI_MAIN_THREAD_TEST";
const LIMIT: Duration = Duration::from_secs(60);

type Body = fn(MainThreadMarker);

const BODIES: &[(&str, Body)] = &[
    (
        "native_accessibility",
        crate::native_accessibility::tests::embedded_views,
    ),
    ("print_layout", crate::print::tests::print_layout),
    ("print_paper", crate::print::tests::print_paper),
    ("print_accessory", crate::print::tests::print_accessory),
    ("print_unreadable", crate::print::tests::print_unreadable),
    ("share_picker_init", crate::share::tests::picker_init),
    ("web_pdf_paginated", crate::web_pdf::tests::paginated),
    ("web_pdf_offline", crate::web_pdf::tests::offline),
    ("web_pdf_long_page", crate::web_pdf::tests::long_page),
    ("web_pdf_live_page", crate::web_pdf::tests::live_page),
    ("web_pdf_job", crate::web_pdf::tests::job_publishes),
    ("web_pdf_epub", crate::web_pdf::tests::epub_book),
    ("images_pdf_pdfium", crate::images_pdf_test::reopened),
    ("export_pdf_render", crate::export_pdf_test::rendered),
    ("website_job", crate::web_capture::tests::website_job),
    (
        "website_screenshots",
        crate::web_pdf::remote::tests::screenshots,
    ),
    ("website_pdfs", crate::web_pdf::remote::tests::pdfs),
    (
        "website_unreachable",
        crate::web_pdf::remote::tests::unreachable,
    ),
    (
        "web_capture_document",
        crate::web_capture::tests::document_shots,
    ),
    ("web_capture_live", crate::web_capture::tests::live_page),
    ("web_capture_job", crate::web_capture::tests::job_publishes),
];

/// Run the body listed as `name` in a child process and pass its verdict on.
pub(crate) fn on_main_thread(name: &str) {
    assert!(std::env::var_os(NAME).is_none(), "a child never gets here");
    assert!(BODIES.iter().any(|(listed, _)| *listed == name));
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .env(NAME, name)
        // AppKit's print spooling fails when TMPDIR is not the user's own
        // temp folder, which is where Rust looks once it is unset.
        .env_remove("TMPDIR")
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if started.elapsed() > LIMIT {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{name} timed out");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(status.success(), "{name} failed: {status}");
}

extern "C" fn run_requested_body() {
    let Ok(name) = std::env::var(NAME) else {
        return;
    };
    let passed = std::panic::catch_unwind(|| {
        let body = BODIES.iter().find(|(listed, _)| *listed == name).unwrap().1;
        body(MainThreadMarker::new().unwrap());
    })
    .is_ok();
    std::process::exit(if passed { 0 } else { 1 });
}

#[used]
#[unsafe(link_section = "__DATA,__mod_init_func")]
static RUN_REQUESTED_BODY: extern "C" fn() = run_requested_body;
