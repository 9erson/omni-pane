//! Windowed tests with the real pdfium worker: preview, Apply and Undo, save,
//! and Export Copy. Tests skip when the engine dylib is absent.

use super::super::form_window_tests::{Harness, build_form_test_pdf};
use super::super::{PdfView, WorkerReq};
use super::Kind;
use crate::viewer_commands::PdfCommand;
use gpui::TestAppContext;
use std::path::PathBuf;

fn idle(view: &PdfView) -> bool {
    !view.page_mutation && !view.is_saving()
}

/// Page `page` of the file at `path`, as PDFium extracts its text.
pub(in super::super) fn text_of(h: &mut Harness, path: PathBuf, page: u16) -> String {
    let (tx, rx) = std::sync::mpsc::channel();
    h.read(|view| {
        view.doc
            .as_ref()
            .expect("open document")
            .worker
            .tx
            .send(WorkerReq::OnEngine(Box::new(move |pdfium| {
                let doc = pdfium.load_pdf_from_file(&path, None).expect("PDF");
                let page = doc.pages().get(page).expect("page");
                // Not `all()`: it clips to a box at the origin.
                let text = page.text().expect("text");
                let chars = text.chars();
                let _ = tx.send(chars.iter().filter_map(|c| c.unicode_char()).collect());
            })))
            .ok()
            .expect("worker");
    });
    rx.recv().expect("text")
}

fn open(h: &mut Harness, kind: Kind) {
    h.update(|view, window, cx| view.open_stamp(kind, window, cx));
}

#[gpui::test]
fn watermark_previews_applies_undoes_saves_and_exports(cx: &mut TestAppContext) {
    let Some(mut h) = Harness::open(cx, "watermark", &build_form_test_pdf()) else {
        return;
    };
    let original = std::fs::read(&h.path).unwrap();
    h.update(|view, window, cx| view.apply_pdf_command(PdfCommand::AddWatermark, window, cx));
    h.settle(|view| view.stamp_preview(0).is_some());
    assert!(!h.read(|view| view.is_dirty()), "a preview changes nothing");

    h.update(|view, window, cx| view.export_stamp(window, cx));
    h.settle(|view| view.stamp_panel.is_none());
    let copy = h.path.with_file_name(format!(
        "{}-watermarked.pdf",
        h.path.file_stem().unwrap().to_string_lossy()
    ));
    assert!(text_of(&mut h, copy, 0).contains("CONFIDENTIAL"));
    assert_eq!(std::fs::read(&h.path).unwrap(), original);

    open(&mut h, Kind::Watermark);
    h.update(|view, window, cx| {
        let panel = view.stamp_panel.as_mut().unwrap();
        panel.form.set("text", "Entwürf © 机密", window, cx);
        view.apply_stamp(window, cx);
    });
    h.settle(|view| idle(view) && view.stamp_panel.is_none());
    assert!(h.read(|view| view.is_dirty() && view.can_undo()));

    h.update(|view, window, cx| view.apply_pdf_command(PdfCommand::Undo, window, cx));
    h.settle(|view| idle(view) && !view.is_dirty());
    h.update(|view, window, cx| view.apply_pdf_command(PdfCommand::Redo, window, cx));
    h.settle(|view| idle(view) && view.is_dirty());

    h.update(|view, _, cx| view.save_edits(cx).detach());
    h.settle(|view| idle(view) && !view.is_dirty());
    let path = h.path.clone();
    let text = text_of(&mut h, path, 0);
    assert!(text.contains("Entwürf © 机密"), "{text:?}");
}

#[gpui::test]
fn a_bad_form_shows_its_reason_and_writes_nothing(cx: &mut TestAppContext) {
    let Some(mut h) = Harness::open(cx, "stamp-invalid", &build_form_test_pdf()) else {
        return;
    };
    open(&mut h, Kind::Watermark);
    h.update(|view, window, cx| {
        let panel = view.stamp_panel.as_mut().unwrap();
        panel.form.set("opacity", "0", window, cx);
        view.apply_stamp(window, cx);
    });
    h.settle(|view| view.stamp_panel.as_ref().is_some_and(|p| p.error.is_some()));
    assert!(!h.read(|view| view.is_dirty()));
}

/// Blank pages with the given `/Rotate`, each cropped off-origin.
pub(in super::super) fn rotated_pages(turns: &[i64]) -> Vec<u8> {
    use lopdf::{Object, dictionary};
    let mut doc = lopdf::Document::with_version("1.7");
    let tree = doc.new_object_id();
    let kids: Vec<Object> = turns
        .iter()
        .map(|&turn| {
            doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => tree,
                "MediaBox" => vec![0.into(), 0.into(), 700.into(), 900.into()],
                "CropBox" => vec![50.into(), 60.into(), 450.into(), 660.into()],
                "Rotate" => turn,
            })
            .into()
        })
        .collect();
    let count = kids.len() as i64;
    doc.objects.insert(
        tree,
        Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => count }),
    );
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => tree });
    doc.trailer.set("Root", catalog);
    let mut out = Vec::new();
    doc.save_to(&mut out).unwrap();
    out
}

/// The inked box `(left, top, right, bottom)` of each rendered page, as
/// fractions of the page as displayed.
pub(super) fn ink(h: &mut Harness, bytes: Vec<u8>) -> Vec<(f64, f64, f64, f64)> {
    let (tx, rx) = std::sync::mpsc::channel();
    h.read(|view| {
        view.doc
            .as_ref()
            .expect("open document")
            .worker
            .tx
            .send(WorkerReq::OnEngine(Box::new(move |pdfium| {
                let doc = pdfium.load_pdf_from_byte_vec(bytes, None).expect("PDF");
                let boxes: Vec<_> = (0..doc.pages().len())
                    .map(|index| {
                        let page = doc.pages().get(index).expect("page");
                        let (w, h) = (page.width().value as u32, page.height().value as u32);
                        drop(page);
                        let bitmap = super::super::raster_page_in_worker(&doc, index.into(), w, h)
                            .expect("render");
                        let mut found = (1f64, 1f64, 0f64, 0f64);
                        for (i, pixel) in bitmap.bgra.chunks(4).enumerate() {
                            if pixel[0] < 128 {
                                let x = (i as u32 % bitmap.width) as f64 / bitmap.width as f64;
                                let y = (i as u32 / bitmap.width) as f64 / bitmap.height as f64;
                                found = (
                                    found.0.min(x),
                                    found.1.min(y),
                                    found.2.max(x),
                                    found.3.max(y),
                                );
                            }
                        }
                        found
                    })
                    .collect();
                let _ = tx.send(boxes);
            })))
            .ok()
            .expect("worker");
    });
    rx.recv().expect("boxes")
}

#[gpui::test]
fn stamps_stay_upright_in_the_visible_box_of_turned_pages(cx: &mut TestAppContext) {
    use omni_core::pdf_stamp::{FontChoice, Layer, Mark, Rewrite, Watermark};
    use omni_core::watermark::{Anchor, Placement};
    let Some(mut h) = Harness::open(cx, "stamp-turned", &build_form_test_pdf()) else {
        return;
    };
    let rewrite = Rewrite::Watermark(Watermark {
        mark: Mark::Text {
            content: "HHHHHHHH".into(),
            font: FontChoice::default(),
            size: 24.,
            color: [0, 0, 0],
        },
        placement: Placement::Anchor(Anchor::TopLeft),
        opacity: 1.,
        rotation_deg: 0.,
        margin: 20.,
        layer: Layer::Over,
        pages: String::new(),
    });
    let stamped =
        omni_core::pdf_stamp::apply(&rotated_pages(&[0, 90, 180, 270]), &rewrite).unwrap();
    for (turn, (left, top, right, bottom)) in ink(&mut h, stamped).into_iter().enumerate() {
        assert!(left < 0.1 && top < 0.1, "turn {turn}: {left} {top}");
        assert!(
            right < 0.6 && bottom < 0.15,
            "turn {turn}: {right} {bottom}"
        );
    }
}

#[gpui::test]
fn page_labels_reorder_apply_to_the_hud_undo_and_save(cx: &mut TestAppContext) {
    let Some(mut h) = Harness::open(cx, "page-labels", &rotated_pages(&[0, 0, 0])) else {
        return;
    };
    let labels = |view: &PdfView| -> Vec<String> {
        (0..3)
            .map(|page| view.page_labels.label_for(page))
            .collect()
    };
    let rows = |view: &PdfView| {
        view.stamp_panel
            .as_ref()
            .and_then(|p| p.form.rows.as_ref())
            .map(Vec::len)
    };
    let apply = |h: &mut Harness| {
        h.update(|view, window, cx| view.apply_stamp(window, cx));
        h.settle(|view| idle(view) && view.stamp_panel.is_none());
    };

    h.update(|view, window, cx| view.apply_pdf_command(PdfCommand::EditPageLabels, window, cx));
    h.settle(move |view| rows(view) == Some(0));
    h.update(|view, window, cx| {
        view.add_label_row(window, cx);
        view.current_page = 1;
        view.add_label_row(window, cx);
        let rows = view
            .stamp_panel
            .as_mut()
            .unwrap()
            .form
            .rows
            .as_mut()
            .unwrap();
        rows[1].style = omni_core::pdf_stamp::LabelStyle::RomanLower;
        // Roman numbering moves to the first range.
        view.move_label_row(1, false, cx);
    });
    apply(&mut h);
    assert_eq!(h.read(|view| labels(view)), ["i", "1", "2"]);
    assert_eq!(h.read(|view| view.page_labels.parse_input("i", 3)), Some(0));
    assert!(h.read(|view| view.is_dirty()));

    h.update(|view, window, cx| view.apply_pdf_command(PdfCommand::Undo, window, cx));
    h.settle(|view| idle(view) && !view.is_dirty());
    assert_eq!(h.read(|view| labels(view)), ["1", "2", "3"]);
    h.update(|view, window, cx| view.apply_pdf_command(PdfCommand::Redo, window, cx));
    h.settle(|view| idle(view) && view.is_dirty());
    h.update(|view, _, cx| view.save_edits(cx).detach());
    h.settle(|view| idle(view) && !view.is_dirty());
    h.update(|view, window, cx| view.reload(window, cx));
    h.settle(|view| view.probed && view.doc.is_some() && !view.page_sizes.is_empty());
    assert_eq!(h.read(|view| labels(view)), ["i", "1", "2"]);

    // Reopening the dialog starts from the document's ranges.
    open(&mut h, Kind::Labels);
    h.settle(move |view| rows(view) == Some(2));
}

#[gpui::test]
fn headers_and_numbers_apply_in_one_pass(cx: &mut TestAppContext) {
    let Some(mut h) = Harness::open(cx, "numbers", &rotated_pages(&[0, 90, 180])) else {
        return;
    };
    open(&mut h, Kind::Numbers);
    h.settle(|view| view.stamp_preview(0).is_some());
    h.update(|view, window, cx| {
        let form = &mut view.stamp_panel.as_mut().unwrap().form;
        form.set("tl", "{filename}", window, cx);
        form.set("bc", "Page {n} of {total}", window, cx);
        form.set("skip", "yes", window, cx);
        view.apply_stamp(window, cx);
    });
    h.settle(|view| idle(view) && view.stamp_panel.is_none());
    h.update(|view, _, cx| view.save_edits(cx).detach());
    h.settle(|view| idle(view) && !view.is_dirty());
    let path = h.path.clone();
    assert!(!text_of(&mut h, path.clone(), 0).contains("Page"));
    let second = text_of(&mut h, path.clone(), 1);
    let stem = path.file_stem().unwrap().to_string_lossy().into_owned();
    assert!(
        second.contains("Page 1 of 2") && second.contains(&stem),
        "{second:?}"
    );
    let third = text_of(&mut h, path, 2);
    assert!(third.contains("Page 2 of 2"), "{third:?}");
}

#[gpui::test]
fn bates_runs_on_through_the_selected_files(cx: &mut TestAppContext) {
    let Some(mut h) = Harness::open(cx, "bates", &rotated_pages(&[0, 0])) else {
        return;
    };
    let first = h.path.clone();
    let second = first.with_file_name("second.pdf");
    std::fs::write(&second, rotated_pages(&[0])).unwrap();
    let files = vec![first.clone(), second.clone()];
    h.update(|view, _, cx| view.number_batch(files, cx));
    h.settle(|view| view.stamp_panel.is_some());
    h.update(|view, window, cx| view.export_stamp(window, cx));
    let numbered = second.with_file_name("second-bates.pdf");
    let wanted = numbered.clone();
    h.settle(move |view| view.stamp_panel.is_none() && wanted.exists());
    let text = text_of(&mut h, numbered, 0);
    assert!(text.contains("EXHIBIT-000003"), "{text:?}");
    let own = first.with_file_name(format!(
        "{}-bates.pdf",
        first.file_stem().unwrap().to_string_lossy()
    ));
    assert!(text_of(&mut h, own, 1).contains("EXHIBIT-000002"));
}
