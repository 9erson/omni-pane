//! Flatten PDF Copy over the real window and PDFium worker (#590). Tests
//! skip without the engine.

use super::super::form_window_tests::{Harness, build_form_test_pdf};
use super::*;
use crate::text_input::SetText as _;
use crate::viewer_commands::PdfCommand;
use gpui::TestAppContext;
use lopdf::{Document, Object, dictionary};

/// One page with a highlight saved without an appearance, a printable
/// square and a screen-only square.
fn annotated() -> Vec<u8> {
    let mut doc = Document::with_version("1.7");
    let pages = doc.new_object_id();
    let square = |x: i64, flags: i64| {
        dictionary! {
            "Type" => "Annot", "Subtype" => "Square", "F" => flags,
            "Rect" => vec![x.into(), 10.into(), (x + 30).into(), 40.into()],
            "C" => vec![0.into(), 0.into(), 1.into()],
            "IC" => vec![0.into(), 0.into(), 1.into()],
        }
    };
    let highlight = dictionary! {
        "Type" => "Annot", "Subtype" => "Highlight", "F" => 4,
        "Rect" => vec![10.into(), 60.into(), 90.into(), 80.into()],
        "QuadPoints" => [10, 80, 90, 80, 10, 60, 90, 60].map(Object::from).to_vec(),
        "C" => vec![1.into(), 0.into(), 0.into()],
    };
    let annots: Vec<Object> = [highlight, square(10, 4), square(60, 0)]
        .into_iter()
        .map(|a| doc.add_object(a).into())
        .collect();
    let page = doc.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages,
        "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
        "Annots" => annots,
    });
    doc.objects.insert(
        pages,
        dictionary! { "Type" => "Pages", "Count" => 1, "Kids" => vec![page.into()] }.into(),
    );
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    doc.trailer.set("Root", catalog);
    let mut out = Vec::new();
    doc.save_to(&mut out).unwrap();
    out
}

fn flatten(h: &mut Harness, answer: &str) -> Vec<u8> {
    h.update(|view, window, cx| {
        view.edit_status = None;
        view.apply_pdf_command(PdfCommand::SaveFlattenedCopy, window, cx)
    });
    assert!(h.cx.has_pending_prompt(), "the mode is asked first");
    h.cx.simulate_prompt_answer(answer);
    h.settle(|view| {
        view.edit_status
            .as_deref()
            .is_some_and(|s| s.starts_with("Saved flattened copy ·"))
    });
    let status = h.read(|view| view.edit_status.clone()).unwrap();
    let file = status.rsplit(" · ").next().unwrap().to_owned();
    fs::read(h.path.with_file_name(file)).unwrap()
}

/// The pixel under a point in PDF space of a 100×100 page.
fn pixel(bytes: &[u8], x: u32, y: u32) -> [u8; 4] {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("out.pdf");
    fs::write(&path, bytes).unwrap();
    let worker = ensure_engine().unwrap();
    static SERIAL: AtomicU64 = AtomicU64::new(590_000);
    let doc_id = SERIAL.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = oneshot::channel();
    worker
        .tx
        .send(WorkerReq::Open {
            doc_id,
            path,
            password: None,
            reply: tx,
        })
        .unwrap();
    smol::block_on(rx).unwrap().result.expect("reopens");
    let (tx, rx) = oneshot::channel();
    worker
        .tx
        .send(WorkerReq::Raster {
            doc_id,
            page_index: 0,
            pixel_w: 100,
            pixel_h: 100,
            expected_gen: 1,
            active_gen: Arc::new(AtomicU64::new(1)),
            reply: tx,
        })
        .unwrap();
    let raster = smol::block_on(rx).unwrap().unwrap();
    worker.tx.send(WorkerReq::Close { doc_id }).unwrap();
    let at = (((100 - y) * raster.width + x) * 4) as usize;
    raster.bgra[at..at + 4].try_into().unwrap()
}

fn annotation_count(bytes: &[u8]) -> usize {
    let doc = Document::load_mem(bytes).unwrap();
    assert!(doc.catalog().unwrap().get(b"AcroForm").is_err());
    doc.objects
        .values()
        .filter_map(|o| o.as_dict().ok())
        .filter(|d| d.get(b"Type").and_then(Object::as_name).ok() == Some(b"Annot"))
        .count()
}

#[gpui::test]
fn display_and_print_modes_bake_what_each_shows(cx: &mut TestAppContext) {
    let Some(mut h) = Harness::open(cx, "flatten-modes", &annotated()) else {
        return;
    };
    let before = fs::read(&h.path).unwrap();
    const WHITE: [u8; 4] = [255; 4];

    let shown = flatten(&mut h, "Display");
    assert_eq!(annotation_count(&shown), 0);
    for (x, y) in [(50, 70), (25, 25), (75, 25)] {
        assert_ne!(pixel(&shown, x, y), WHITE, "baked at {x},{y}");
    }

    let printed = flatten(&mut h, "Print");
    assert_eq!(annotation_count(&printed), 0);
    assert_ne!(pixel(&printed, 25, 25), WHITE);
    assert_eq!(pixel(&printed, 75, 25), WHITE, "not flagged for print");

    assert_eq!(fs::read(&h.path).unwrap(), before, "the original is intact");
    assert!(h.path.with_file_name("form-flattened.pdf").exists());
    assert_ne!(shown, printed);
}

#[gpui::test]
fn form_widgets_become_page_content(cx: &mut TestAppContext) {
    let Some(mut h) = Harness::open(cx, "flatten-form", &build_form_test_pdf()) else {
        return;
    };
    let flat = flatten(&mut h, "Display");
    assert_eq!(annotation_count(&flat), 0);
}

#[gpui::test]
fn protect_then_unlock_round_trips_a_utf8_password(cx: &mut TestAppContext) {
    let Some(mut h) = Harness::open(cx, "protect-unlock", &annotated()) else {
        return;
    };
    let typed = |h: &mut Harness, texts: [&'static str; 3]| {
        h.update(|view, window, cx| {
            let dialog = view.permission_dialog.as_ref().expect("dialog");
            let fields = [
                dialog.current.clone(),
                Some(dialog.open.clone()),
                Some(dialog.owner.clone()),
            ];
            for (field, text) in fields.into_iter().zip(texts) {
                if let Some(field) = field {
                    field.update(cx, |input, cx| input.set_text(text, window, cx));
                }
            }
        })
    };
    h.update(|view, window, cx| view.apply_pdf_command(PdfCommand::UnlockPdf, window, cx));
    assert!(h.read(|view| view.permission_dialog.is_none()));

    h.update(|view, window, cx| view.apply_pdf_command(PdfCommand::ProtectPdf, window, cx));
    h.update(|view, window, cx| view.write_permissions(false, window, cx));
    assert!(h.read(|view| !view.is_saving()), "a password is required");
    typed(&mut h, ["", "", "Cafe\u{301}-пароль"]);
    h.update(|view, window, cx| view.write_permissions(false, window, cx));
    h.settle(|view| !view.is_saving() && view.probed && view.info.protected && view.doc.is_some());
    let locked = fs::read(&h.path).unwrap();
    assert!(Document::load_mem(&locked).unwrap().was_encrypted());

    h.update(|view, window, cx| view.apply_pdf_command(PdfCommand::UnlockPdf, window, cx));
    typed(&mut h, ["Café-пароль", "", ""]);
    h.update(|view, window, cx| view.write_permissions(false, window, cx));
    h.settle(|view| !view.is_saving() && view.probed && !view.info.protected && view.doc.is_some());
    let plain = Document::load_mem(&fs::read(&h.path).unwrap()).unwrap();
    assert!(!plain.was_encrypted() && !plain.is_encrypted());
}

#[gpui::test]
fn an_open_password_typed_decomposed_still_opens(cx: &mut TestAppContext) {
    let plan =
        omni_core::pdf_permissions::PermissionPlan::new("Café".into(), "owner".into(), [true; 5])
            .unwrap();
    let locked = plan.apply(&annotated(), None).unwrap();
    let Some(mut h) = Harness::open(cx, "protect-nfd", &locked) else {
        return;
    };
    h.update(|view, window, cx| {
        view.password_input
            .update(cx, |input, cx| input.set_text("Cafe\u{301}", window, cx));
        view.unlock(window, cx);
    });
    h.settle(|view| view.doc.is_some() && view.error.is_none());
}

#[test]
fn pipeline_flatten_refuses_owner_restricted_pdfs() {
    if ensure_engine().is_err() {
        return;
    }
    let restricted =
        omni_core::pdf_permissions::PermissionPlan::new(String::new(), "owner".into(), [false; 5])
            .unwrap()
            .apply(&annotated(), None)
            .unwrap();
    let flatten = crate::pdf::pipeline_flattener();
    let result = flatten(&restricted, omni_core::pdf_flatten::FlattenMode::Display);
    assert!(result.is_err_and(|e| e.contains("Protected PDF")));
}
