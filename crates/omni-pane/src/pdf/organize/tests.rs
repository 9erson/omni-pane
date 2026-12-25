//! Windowed tests with the real pdfium worker. They skip when the engine dylib
//! is absent.

use super::super::form_window_tests::Harness;
use super::super::stamp::tests::{rotated_pages, text_of};
use super::Organize;
use crate::text_input::SetText as _;
use crate::viewer_commands::PdfCommand;
use gpui::TestAppContext;
use std::path::{Path, PathBuf};

/// PDFium's page count of `path`.
pub(super) fn pages_of(h: &mut Harness, path: PathBuf) -> u16 {
    let (tx, rx) = std::sync::mpsc::channel();
    h.read(|view| {
        view.doc
            .as_ref()
            .expect("open document")
            .worker
            .tx
            .send(super::super::WorkerReq::OnEngine(Box::new(move |pdfium| {
                let doc = pdfium.load_pdf_from_file(&path, None).expect("PDF");
                let _ = tx.send(doc.pages().len());
            })))
            .ok()
            .expect("worker");
    });
    rx.recv().expect("pages")
}

/// Wait for the job's `count` outputs to appear in `folder`.
pub(super) fn outputs(h: &mut Harness, folder: &Path, count: usize) -> Vec<PathBuf> {
    let listed = |folder: &Path| -> Vec<PathBuf> {
        let mut files: Vec<_> = std::fs::read_dir(folder)
            .into_iter()
            .flatten()
            .map(|e| e.unwrap().path())
            .filter(|p| p.is_file() && !p.ends_with("form.pdf"))
            .collect();
        files.sort();
        files
    };
    h.settle(|_| listed(folder).len() >= count);
    listed(folder)
}

#[gpui::test]
fn split_panel_writes_pdfium_readable_parts_for_each_mode(cx: &mut TestAppContext) {
    let Some(mut h) = Harness::open(cx, "split", &rotated_pages(&[0; 5])) else {
        return;
    };
    let folder = h.path.parent().unwrap().to_path_buf();
    let original = std::fs::read(&h.path).unwrap();
    let run = |h: &mut Harness, mode: usize, value: &'static str| {
        h.update(|view, window, cx| {
            view.apply_pdf_command(PdfCommand::SplitPdf, window, cx);
            let Some(Organize::Split(panel)) = &mut view.organize else {
                panic!("panel");
            };
            panel.mode = mode;
            panel.folder = true;
            panel
                .value
                .update(cx, |input, cx| input.set_text(value, window, cx));
        });
        h.update(|view, window, cx| view.submit_split(window, cx));
    };

    // Mode, entry, page counts of the outputs.
    for (i, (mode, value, expected)) in [
        (0, "1-2, 4-5", vec![2, 2]),
        (1, "3", vec![3, 2]),
        (2, "", vec![1; 5]),
        (3, "10 MB", vec![5]),
    ]
    .into_iter()
    .enumerate()
    {
        run(&mut h, mode, value);
        assert!(h.read(|view| view.organize.is_none()));
        let out = match i {
            0 => folder.join("form-split"),
            n => folder.join(format!("form-split-{n}")),
        };
        let files = outputs(&mut h, &out, expected.len());
        let counts: Vec<_> = files.into_iter().map(|f| pages_of(&mut h, f)).collect();
        assert_eq!(counts, expected, "mode {mode}");
    }

    // No bookmarks: the panel stays and explains.
    h.update(|view, window, cx| view.apply_pdf_command(PdfCommand::SplitPdf, window, cx));
    h.settle(
        |view| matches!(&view.organize, Some(Organize::Split(p)) if p.bookmarks == Some(false)),
    );
    h.update(|view, window, cx| {
        let Some(Organize::Split(panel)) = &mut view.organize else {
            panic!("panel");
        };
        panel.mode = 4;
        view.submit_split(window, cx);
        assert!(view.organize.is_some());
        view.apply_pdf_command(PdfCommand::CancelHudEdit, window, cx);
        assert!(view.organize.is_none());
    });
    assert_eq!(std::fs::read(&h.path).unwrap(), original);
    let path = h.path.clone();
    assert!(text_of(&mut h, path, 0).is_empty());
}

#[gpui::test]
fn merge_panel_refuses_bad_inputs_then_merges_in_the_chosen_order(cx: &mut TestAppContext) {
    let Some(mut h) = Harness::open(cx, "merge", &rotated_pages(&[0; 2])) else {
        return;
    };
    let folder = h.path.parent().unwrap().to_path_buf();
    let (two, bad) = (folder.join("two.pdf"), folder.join("bad.pdf"));
    std::fs::write(&two, rotated_pages(&[0; 3])).unwrap();
    std::fs::write(&bad, b"not a pdf").unwrap();
    h.update(|view, _, cx| view.merge_batch(vec![two.clone(), bad.clone()], cx));
    h.settle(|view| {
        matches!(&view.organize, Some(Organize::Merge(p))
            if p.rows.len() == 3 && p.rows.iter().all(|r| r.pages.is_some()))
    });
    h.update(|view, window, cx| {
        view.submit_merge(window, cx);
        let Some(Organize::Merge(panel)) = &mut view.organize else {
            panic!("panel stays");
        };
        assert!(
            panel
                .error
                .as_deref()
                .unwrap()
                .starts_with("Remove bad.pdf")
        );
        panel.rows.pop();
        panel.shift(1, false);
        panel.rows[0]
            .range
            .update(cx, |input, cx| input.set_text("2-3", window, cx));
        view.submit_merge(window, cx);
        assert!(view.organize.is_none());
    });
    let merged = folder.join("two-merged.pdf");
    h.settle(|_| merged.exists());
    assert_eq!(pages_of(&mut h, merged), 4);
}

/// `(width, height, visible width, visible height)` of each page of `path`.
fn boxes_of(h: &mut Harness, path: PathBuf) -> Vec<[f32; 4]> {
    let (tx, rx) = std::sync::mpsc::channel();
    h.read(|view| {
        view.doc
            .as_ref()
            .expect("open document")
            .worker
            .tx
            .send(super::super::WorkerReq::OnEngine(Box::new(move |pdfium| {
                let doc = pdfium.load_pdf_from_file(&path, None).expect("PDF");
                let boxes = doc
                    .pages()
                    .iter()
                    .map(|page| {
                        let b = page.boundaries();
                        let media = b.media().expect("media").bounds;
                        let shown = b.crop().map_or(media, |c| c.bounds);
                        [
                            media.width().value,
                            media.height().value,
                            shown.width().value,
                            shown.height().value,
                        ]
                    })
                    .collect();
                let _ = tx.send(boxes);
            })))
            .ok()
            .expect("worker");
    });
    rx.recv().expect("boxes")
}

/// A Letter page and a square page, each with one 100 pt black square.
fn inked_pages() -> Vec<u8> {
    use lopdf::{Object, Stream, dictionary};
    let mut doc = lopdf::Document::with_version("1.7");
    let tree = doc.new_object_id();
    let kids: Vec<Object> = [(612, 792), (300, 300)]
        .into_iter()
        .map(|(w, h)| {
            let content = doc.add_object(Stream::new(
                dictionary! {},
                b"0 0 0 rg 100 100 100 100 re f".to_vec(),
            ));
            doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => tree,
                "MediaBox" => vec![0.into(), 0.into(), w.into(), h.into()],
                "Contents" => content,
            })
            .into()
        })
        .collect();
    doc.objects.insert(
        tree,
        Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => 2 }),
    );
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => tree });
    doc.trailer.set("Root", catalog);
    let mut out = Vec::new();
    doc.save_to(&mut out).unwrap();
    out
}

#[gpui::test]
fn auto_crop_and_normalize_are_undoable_and_save(cx: &mut TestAppContext) {
    let Some(mut h) = Harness::open(cx, "resize", &inked_pages()) else {
        return;
    };
    let idle = |view: &super::super::PdfView| !view.page_mutation && !view.is_saving();
    let run = |h: &mut Harness, command| {
        h.update(|view, window, cx| view.apply_pdf_command(command, window, cx));
        h.update(|view, window, cx| {
            let Some(Organize::Resize(panel)) = &mut view.organize else {
                panic!("panel");
            };
            panel.selected_only = false;
            view.submit_resize(window, cx);
        });
    };

    run(&mut h, PdfCommand::AutoCropMargins);
    h.settle(|view| idle(view) && view.is_dirty());
    h.update(|view, _, cx| view.save_edits(cx).detach());
    h.settle(|view| idle(view) && !view.is_dirty());
    let path = h.path.clone();
    let boxes = boxes_of(&mut h, path.clone());
    for (page, media) in boxes.iter().zip([(612., 792.), (300., 300.)]) {
        assert_eq!((page[0], page[1]), media, "MediaBox is untouched");
        // 100 pt of ink, 6 pt padding, and about a pixel of slack.
        assert!((112.0..115.0).contains(&page[2]), "{page:?}");
        assert!((112.0..115.0).contains(&page[3]), "{page:?}");
    }

    run(&mut h, PdfCommand::NormalizePageSizes);
    h.settle(|view| idle(view) && view.is_dirty());
    h.update(|view, window, cx| view.apply_pdf_command(PdfCommand::Undo, window, cx));
    h.settle(|view| idle(view) && !view.is_dirty());
    h.update(|view, window, cx| view.apply_pdf_command(PdfCommand::Redo, window, cx));
    h.settle(|view| idle(view) && view.is_dirty());
    h.update(|view, _, cx| view.save_edits(cx).detach());
    h.settle(|view| idle(view) && !view.is_dirty());
    let normalized = boxes_of(&mut h, path);
    // Match First: both pages take the first page's shown size.
    assert!(
        (normalized[0][2] - normalized[1][2]).abs() < 0.1,
        "{normalized:?}"
    );
    assert!(
        (normalized[0][3] - normalized[1][3]).abs() < 0.1,
        "{normalized:?}"
    );
    assert!(
        (normalized[0][2] - boxes[0][2]).abs() < 0.1,
        "{normalized:?}"
    );
}

#[gpui::test]
fn rail_actions_edit_undo_save_and_extract(cx: &mut TestAppContext) {
    let Some(mut h) = Harness::open(cx, "rail", &rotated_pages(&[0, 90, 0])) else {
        return;
    };
    let folder = h.path.parent().unwrap().to_path_buf();
    let (backs, bad) = (folder.join("backs.pdf"), folder.join("bad.pdf"));
    std::fs::write(&backs, rotated_pages(&[180, 270])).unwrap();
    std::fs::write(&bad, b"not a pdf").unwrap();
    let idle = |view: &super::super::PdfView| !view.page_mutation && !view.is_saving();
    let turns = |h: &mut Harness| {
        h.read(|view| {
            view.page_sizes
                .iter()
                .map(|&(w, height)| w > height)
                .collect::<Vec<_>>()
        })
    };
    let command = |h: &mut Harness, command| {
        h.update(|view, window, cx| view.apply_pdf_command(command, window, cx));
    };

    command(&mut h, PdfCommand::DuplicatePages);
    h.settle(|view| idle(view) && view.page_sizes.len() == 4);
    command(&mut h, PdfCommand::Undo);
    h.settle(|view| idle(view) && view.page_sizes.len() == 3 && !view.is_dirty());

    command(&mut h, PdfCommand::ReversePages);
    h.settle(|view| idle(view) && view.is_dirty());
    assert_eq!(turns(&mut h), [false, true, false]);
    command(&mut h, PdfCommand::RotatePages180);
    h.settle(idle);

    // A corrupt second stack is refused and changes nothing.
    command(&mut h, PdfCommand::InterleavePages);
    h.update(|view, window, cx| view.interleave_with(bad.clone(), window, cx));
    h.settle(|view| {
        matches!(
            &view.organize,
            Some(Organize::Pages(super::pages::PagesPanel::Interleave {
                error: Some(_),
                ..
            }))
        )
    });
    assert_eq!(h.read(|view| view.page_sizes.len()), 3);
    h.update(|view, window, cx| view.interleave_with(backs.clone(), window, cx));
    h.settle(|view| idle(view) && view.page_sizes.len() == 5);
    assert_eq!(turns(&mut h), [false, false, true, true, false]);

    // Extract takes the unsaved state.
    command(&mut h, PdfCommand::ToggleThumbnails);
    command(&mut h, PdfCommand::SelectAllPages);
    command(&mut h, PdfCommand::ExtractPages);
    h.update(|view, window, cx| view.submit_extract(window, cx));
    let extracted = folder.join("form-pages.pdf");
    h.settle(|_| extracted.exists());
    assert_eq!(pages_of(&mut h, extracted), 5);

    h.update(|view, _, cx| view.save_edits(cx).detach());
    h.settle(|view| idle(view) && !view.is_dirty());
    let path = h.path.clone();
    assert_eq!(pages_of(&mut h, path), 5);
}

#[gpui::test]
fn extract_refuses_redactions_marked_while_the_panel_is_open(cx: &mut TestAppContext) {
    let Some(mut h) = Harness::open(cx, "extract-redact", &rotated_pages(&[0; 2])) else {
        return;
    };
    let folder = h.path.parent().unwrap().to_path_buf();
    h.update(|view, window, cx| view.apply_pdf_command(PdfCommand::ExtractPages, window, cx));
    h.update(|view, window, cx| {
        let mark = omni_core::pdf_redact::RedactionMark::new((0.1, 0.1, 0.3, 0.1)).unwrap();
        view.apply_baked_markup_op(
            omni_core::pdf_edit::PdfEditOp::AddRedaction {
                page: 0,
                marks: vec![mark],
            },
            window,
            cx,
        );
    });
    h.settle(|view| !view.page_mutation);
    h.update(|view, window, cx| view.submit_extract(window, cx));
    h.settle(|view| view.export_message.is_some());
    let message = h.read(|view| view.export_message.clone()).unwrap();
    assert!(message.contains("redactions"), "{message}");
    assert!(!folder.join("form-pages.pdf").exists());
}
