//! Every way to leave a document leaves nothing of it behind (#711).

use super::fake_worker::FakeWorker;
use super::*;
use crate::viewer_commands::PdfCommand;
use gpui::{TestAppContext, WindowHandle};
use omni_core::pdf_forms::{FormField, FormFieldKind, FormFieldValue};
use omni_core::pdf_markup::{AnnotationInfo, DEFAULT_COLOR, MarkupKind};

type View = WindowHandle<PdfView>;

fn field(name: &str) -> FormField {
    FormField {
        key: format!("{name}#0"),
        name: name.into(),
        kind: FormFieldKind::Text,
        page: 0,
        rect: (0.1, 0.1, 0.3, 0.05),
        value: None,
        is_checked: false,
        options: Vec::new(),
        read_only: false,
    }
}

fn note() -> AnnotationInfo {
    AnnotationInfo {
        page: 0,
        index: 0,
        kind: MarkupKind::Note,
        contents: "old".into(),
        author: None,
        color: DEFAULT_COLOR,
    }
}

/// Answer the document's first reads with one form field and one note.
fn answer_reads(cx: &mut TestAppContext, worker: &FakeWorker) {
    worker
        .next_form_fields()
        .expect("a form read")
        .answer(Some(vec![field("Name")]));
    worker
        .next_annotations()
        .expect("an annotation read")
        .answer(Some(vec![note()]));
    cx.run_until_parked();
}

/// A document with history, an edit on the worker, form writes behind it,
/// an open field, a selection and a search.
fn busy_document(cx: &mut TestAppContext, tag: &str) -> (View, FakeWorker) {
    let (_, window, _, worker) = super::tests::edit_test_view(cx, tag);
    answer_reads(cx, &worker);
    window
        .update(cx, |view, w, cx| {
            view.apply_pdf_command(PdfCommand::RotatePagesRight, w, cx);
        })
        .unwrap();
    super::tests::apply_held_edit(cx, window, &worker);
    answer_reads(cx, &worker);
    window
        .update(cx, |view, w, cx| {
            view.open_search(w, cx);
            view.search_matches = vec![SearchMatch {
                page: 0,
                rects: Vec::new(),
            }];
            view.rail_selection.select_single(1, 5);
            view.selection_page = Some(0);
            view.apply_pdf_command(PdfCommand::DrawRectangle, w, cx);
            view.apply_pdf_command(PdfCommand::RotatePagesRight, w, cx);
            view.set_form_value(0, FormFieldValue::Text("typed".into()), w, cx);
            view.begin_form_edit(0, w, cx);
            assert!(view.is_dirty() && view.can_undo() && view.form_busy());
            assert!(view.session.form_writes_pending());
            assert_eq!((view.forms.fields().len(), view.markup.len()), (1, 1));
        })
        .unwrap();
    (window, worker)
}

fn assert_nothing_left(cx: &mut TestAppContext, window: View) {
    window
        .update(cx, |view, _, _| {
            assert!(!view.is_dirty() && !view.can_undo() && !view.can_redo());
            assert!(!view.session.is_busy() && !view.form_busy());
            assert!(view.forms.fields().is_empty() && view.markup.is_empty());
            assert!(!view.forms.has_tab_order());
            assert!(view.rail_selection.is_empty());
            assert!(view.selection_page.is_none() && view.search_matches.is_empty());
            assert!(!view.search_open && view.draw_tool.is_none());
            assert_eq!(view.edit_status, None);
        })
        .unwrap();
}

/// Answer everything still open for the old document.
fn late_answers(cx: &mut TestAppContext, worker: &FakeWorker) {
    while let Some(edit) = worker.next_edit() {
        edit.apply(2);
    }
    while let Some(read) = worker.next_form_fields() {
        read.answer(Some(vec![field("Late")]));
    }
    while let Some(read) = worker.next_annotations() {
        read.answer(Some(vec![note()]));
    }
    cx.run_until_parked();
}

fn reload(cx: &mut TestAppContext, window: View) {
    window.update(cx, |view, w, cx| view.reload(w, cx)).unwrap();
    cx.run_until_parked();
}

#[gpui::test]
fn a_reload_starts_clean_and_ignores_late_answers(cx: &mut TestAppContext) {
    let (window, worker) = busy_document(cx, "reset-reload");
    reload(cx, window);
    assert_nothing_left(cx, window);
    late_answers(cx, &worker);
    assert_nothing_left(cx, window);

    worker.next_open().expect("the reload").open(7);
    cx.run_until_parked();
    assert_nothing_left(cx, window);
    // The new document is read even though the old read never finished.
    answer_reads(cx, &worker);
    window
        .update(cx, |view, _, _| {
            assert_eq!((view.page_sizes.len(), view.session.page_count()), (7, 7));
            assert_eq!((view.forms.fields().len(), view.markup.len()), (1, 1));
        })
        .unwrap();
}

#[gpui::test]
fn a_failed_reload_leaves_nothing_and_a_retry_opens(cx: &mut TestAppContext) {
    let (window, worker) = busy_document(cx, "reset-failed");
    reload(cx, window);
    worker.next_open().expect("the reload").refuse("Corrupt");
    cx.run_until_parked();
    assert_nothing_left(cx, window);
    late_answers(cx, &worker);
    assert_nothing_left(cx, window);
    window
        .update(cx, |view, w, cx| {
            assert_eq!(view.error.as_deref(), Some("Corrupt"));
            assert!(view.page_sizes.is_empty() && view.session.doc().is_none());
            view.apply_pdf_command(PdfCommand::RotatePagesRight, w, cx);
            assert!(!view.is_dirty(), "nothing is there to edit");
        })
        .unwrap();

    reload(cx, window);
    worker.next_open().expect("the retry").open(3);
    cx.run_until_parked();
    window
        .update(cx, |view, _, _| {
            assert!(view.is_loaded() && view.error.is_none());
            assert_eq!(view.session.page_count(), 3);
        })
        .unwrap();
}

#[gpui::test]
fn revert_to_saved_clears_edits_history_and_form_entries(cx: &mut TestAppContext) {
    let (window, worker) = busy_document(cx, "reset-revert");
    // Revert waits for the running edit; the field stays open and typed in.
    while let Some(edit) = worker.next_edit() {
        edit.apply(5);
        cx.run_until_parked();
    }
    window
        .update(cx, |view, w, cx| {
            assert!(view.is_dirty() && view.can_undo());
            view.apply_pdf_command(PdfCommand::RevertToSaved, w, cx);
        })
        .unwrap();
    cx.simulate_prompt_answer("Revert");
    cx.run_until_parked();
    worker.next_open().expect("the revert").open(5);
    cx.run_until_parked();
    assert_nothing_left(cx, window);
    assert!(worker.next_edit().is_none(), "no old entry is written");
}

#[gpui::test]
fn closing_during_an_edit_closes_the_document(cx: &mut TestAppContext) {
    let (window, worker) = busy_document(cx, "reset-close");
    let doc_id = window
        .update(cx, |view, w, _| {
            let id = view.session.doc().unwrap().id;
            w.remove_window();
            id
        })
        .unwrap();
    cx.run_until_parked();
    assert!(worker.closed(doc_id), "the worker lets the document go");
    late_answers(cx, &worker);
}
