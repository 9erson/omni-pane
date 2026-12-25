//! `Repair PDF…` (#588) over the real `Workspace` window and pdfium worker.
//! Tests skip without the engine.

use super::form_window_tests::{Harness, build_form_test_pdf};
use super::{PdfView, ensure_engine};
use gpui::TestAppContext;
use std::fs;

/// pdfium only looks for the header in the first kilobyte.
fn buried(pdf: &[u8]) -> Vec<u8> {
    [vec![b'x'; 4096], pdf.to_vec()].concat()
}

#[test]
fn every_recovered_copy_reopens_in_pdfium_and_garbage_is_refused() {
    if ensure_engine().is_err() {
        return;
    }
    let good = build_form_test_pdf();
    let cut = good.windows(5).rposition(|w| w == b"xref\n").unwrap();
    for damaged in [
        buried(&good),
        good[..cut].to_vec(),
        good[..good.len() - 6].to_vec(),
    ] {
        let (bytes, message) = super::repair::recover(damaged).unwrap();
        let pages = super::thumbs::on_engine(move |pdfium| {
            Ok(super::repair::verified_pages(pdfium, &bytes))
        });
        assert_eq!(pages, Ok(Some(1)), "{message}");
        assert_eq!(message, "Recovered 1 page");
    }
    assert!(super::repair::recover(b"%PDF-1.7\nnothing here".to_vec()).is_err());
}

#[gpui::test]
fn the_error_card_repairs_a_sibling_and_offers_to_open_it(cx: &mut TestAppContext) {
    let damaged = buried(&build_form_test_pdf());
    let Some(mut h) = Harness::open(cx, "repair", &damaged) else {
        return;
    };
    assert!(h.read(PdfView::offers_repair));
    h.update(|view, window, cx| {
        view.apply_pdf_command(crate::viewer_commands::PdfCommand::RepairPdf, window, cx)
    });
    for _ in 0..500 {
        h.cx.run_until_parked();
        if h.cx.has_pending_prompt() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let stem = h.path.file_stem().unwrap().to_string_lossy().into_owned();
    let output = h.path.with_file_name(format!("{stem}-repaired.pdf"));
    assert!(output.exists());
    assert_eq!(fs::read(&h.path).unwrap(), damaged);
    h.cx.simulate_prompt_answer("Open Repaired Copy");
    h.cx.run_until_parked();
    let workspace = h.cx.update(|window, cx| {
        let root = window.root::<gpui_component::Root>().flatten().unwrap();
        let view = root.read(cx).view().clone();
        view.downcast::<crate::Workspace>().unwrap()
    });
    let opened = h.cx.update(|_, cx| {
        workspace
            .read(cx)
            .path(workspace.read(cx).state.current())
            .cloned()
    });
    assert_eq!(opened, Some(output));

    // The file is gone: nothing left to repair.
    fs::remove_file(&h.path).unwrap();
    assert!(!h.read(PdfView::offers_repair));
}

#[gpui::test]
fn a_password_prompt_offers_no_repair(cx: &mut TestAppContext) {
    let locked =
        omni_core::pdf_permissions::PermissionPlan::new("open".into(), "owner".into(), [true; 5])
            .unwrap()
            .apply(&build_form_test_pdf(), None)
            .unwrap();
    let Some(mut h) = Harness::open(cx, "repair-locked", &locked) else {
        return;
    };
    assert!(h.read(|view| view.error.is_some()));
    assert!(!h.read(PdfView::offers_repair));
}
