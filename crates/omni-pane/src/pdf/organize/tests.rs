//! Windowed tests with the real pdfium worker. They skip when the engine dylib
//! is absent.

use super::super::form_window_tests::Harness;
use super::super::stamp::tests::{rotated_pages, text_of};
use super::Organize;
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
                .update(cx, |input, cx| input.set_value(value, window, cx));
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
            .update(cx, |input, cx| input.set_value("2-3", window, cx));
        view.submit_merge(window, cx);
        assert!(view.organize.is_none());
    });
    let merged = folder.join("two-merged.pdf");
    h.settle(|_| merged.exists());
    assert_eq!(pages_of(&mut h, merged), 4);
}
