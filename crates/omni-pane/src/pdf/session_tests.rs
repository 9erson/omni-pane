//! The document session against a worker that answers as told (#693),
//! without a window.

use super::client::ENGINE_STOPPED;
use super::fake_worker::FakeWorker;
use super::session::*;
use super::*;
use omni_core::pdf_edit::{PdfEditOp, PdfPageEntry};
use omni_core::pdf_forms::{FormFieldOverlay, FormFieldValue};

fn open(pages: usize) -> (DocumentSession, FakeWorker) {
    let worker = FakeWorker::new();
    let mut session = DocumentSession::default();
    session.open(Some(handle(&worker)), pages);
    (session, worker)
}

fn handle(worker: &FakeWorker) -> Arc<PdfDocHandle> {
    Arc::new(PdfDocHandle {
        id: 1,
        worker: worker.client(),
    })
}

fn rotate() -> (PdfEditOp, PageMutation) {
    (
        PdfEditOp::RotatePages {
            indices: vec![0],
            quarter_turns: 1,
        },
        PageMutation::Rotate {
            deltas: vec![(0, 1)],
        },
    )
}

fn delete() -> (PdfEditOp, PageMutation) {
    (
        PdfEditOp::DeletePages { indices: vec![1] },
        PageMutation::Delete { indices: vec![1] },
    )
}

fn move_first_to_end(pages: usize) -> (PdfEditOp, PageMutation) {
    (
        PdfEditOp::MovePages {
            indices: vec![0],
            to: pages,
        },
        PageMutation::Move {
            indices: vec![0],
            to: pages,
        },
    )
}

fn insert() -> (PdfEditOp, PageMutation) {
    (
        PdfEditOp::InsertBlankPage { at: 1 },
        PageMutation::InsertBlank {
            at: 1,
            width: 612.,
            height: 792.,
        },
    )
}

fn crop() -> (PdfEditOp, PageMutation) {
    let bounds = CropBox::new((10., 10., 200., 200.)).unwrap();
    (
        PdfEditOp::CropPages {
            indices: vec![0],
            bounds,
        },
        PageMutation::Crop {
            indices: vec![0],
            bounds,
        },
    )
}

fn fill(value: &str) -> (PdfEditOp, PageMutation) {
    let (key, value) = ("Name#0".to_owned(), FormFieldValue::Text(value.to_owned()));
    (
        PdfEditOp::SetFormField {
            page: 0,
            key: key.clone(),
            value: value.clone(),
        },
        PageMutation::SetFormField { key, value },
    )
}

fn begin(session: &mut DocumentSession, (op, mutation): (PdfEditOp, PageMutation)) -> RunningEdit {
    session
        .edit(&op, mutation)
        .expect("the document is free")
        .expect("a change")
}

fn settle(session: &mut DocumentSession, edit: RunningEdit) -> EditEnd {
    session.finish(smol::block_on(edit.answer()))
}

/// Run an edit the worker accepts.
fn apply(session: &mut DocumentSession, worker: &FakeWorker, edit: (PdfEditOp, PageMutation)) {
    let edit = begin(session, edit);
    let pages = session.page_count();
    worker.next_edit().expect("the edit").apply(pages);
    assert!(matches!(
        settle(session, edit),
        EditEnd::Applied {
            diverged: false,
            ..
        }
    ));
}

fn reason(end: EditEnd) -> String {
    match end {
        EditEnd::RolledBack { reason, .. } => reason,
        EditEnd::Applied { .. } => panic!("applied"),
        EditEnd::Superseded => panic!("superseded"),
    }
}

/// Everything about the document a user could notice.
fn state(session: &DocumentSession) -> (Vec<PdfPageEntry>, bool, bool, bool) {
    (
        session.pages().to_vec(),
        session.is_dirty(),
        session.can_undo(),
        session.can_redo(),
    )
}

#[test]
fn every_kind_of_edit_shows_at_once_and_sticks_when_applied() {
    for edit in [rotate(), delete(), move_first_to_end(3), insert(), crop()] {
        let (mut session, worker) = open(3);
        let before = state(&session);
        let running = begin(&mut session, edit);
        let shown = state(&session);
        assert_ne!(shown.0, before.0);
        assert!(shown.1 && shown.2, "unsaved and undoable");
        let pages = session.page_count();
        worker.next_edit().expect("the edit").apply(pages);
        assert!(matches!(
            settle(&mut session, running),
            EditEnd::Applied { .. }
        ));
        assert_eq!(state(&session), shown);
        assert!(!session.is_busy());
    }
}

#[test]
fn every_kind_of_failed_edit_puts_pages_and_history_back() {
    for edit in [rotate(), delete(), move_first_to_end(3), insert(), crop()] {
        let (mut session, worker) = open(3);
        apply(&mut session, &worker, insert());
        apply(&mut session, &worker, delete());
        let before = state(&session);
        let running = begin(&mut session, edit);
        worker.next_edit().expect("the edit").refuse("No room");
        assert_eq!(reason(settle(&mut session, running)), "No room");
        assert_eq!(state(&session), before);
        assert!(!session.is_busy(), "the next edit may start");
    }
}

#[test]
fn undo_and_redo_restore_exact_pages_and_survive_a_failure() {
    let (mut session, worker) = open(3);
    let original = session.pages().to_vec();
    apply(&mut session, &worker, delete());
    let edited = state(&session);

    let undo = session.step(false).unwrap().expect("a step");
    worker.next_edit().expect("undo").refuse("Cannot restore");
    assert_eq!(reason(settle(&mut session, undo)), "Cannot restore");
    assert_eq!(state(&session), edited);

    let undo = session.step(false).unwrap().expect("a step");
    let held = worker.next_edit().expect("undo");
    assert!(matches!(held.mutation, PageMutation::Undo));
    held.apply(3);
    settle(&mut session, undo);
    assert_eq!(state(&session), (original.clone(), false, false, true));

    let redo = session.step(true).unwrap().expect("a step");
    worker.next_edit().expect("redo").refuse("Cannot restore");
    settle(&mut session, redo);
    assert_eq!(state(&session), (original, false, false, true));

    let redo = session.step(true).unwrap().expect("a step");
    let held = worker.next_edit().expect("redo");
    assert!(matches!(held.mutation, PageMutation::Redo));
    held.apply(2);
    settle(&mut session, redo);
    assert_eq!(state(&session), edited);
    assert!(session.step(true).unwrap().is_none(), "nothing to redo");
}

#[test]
fn a_second_edit_is_refused_with_a_reason_and_changes_nothing() {
    let (mut session, worker) = open(3);
    let running = begin(&mut session, rotate());
    let shown = state(&session);
    let (op, mutation) = delete();
    assert_eq!(session.edit(&op, mutation).err().as_deref(), Some(EDITING));
    assert_eq!(session.step(false).err().as_deref(), Some(EDITING));
    assert_eq!(session.measure(vec![0], 0.).err().as_deref(), Some(EDITING));
    assert_eq!(state(&session), shown);
    worker.next_edit().expect("the first edit").apply(3);
    assert!(worker.next_edit().is_none(), "nothing else was sent");
    settle(&mut session, running);
}

#[test]
fn an_edit_that_changes_nothing_sends_nothing() {
    let (mut session, worker) = open(3);
    let op = PdfEditOp::MovePages {
        indices: vec![0],
        to: 0,
    };
    let stay = PageMutation::Move {
        indices: vec![0],
        to: 0,
    };
    assert!(session.edit(&op, stay).unwrap().is_none());
    assert!(!session.is_busy() && !session.can_undo());
    assert!(worker.next_edit().is_none());
}

#[test]
fn measuring_holds_the_turn_under_its_own_name() {
    let (mut session, worker) = open(3);
    let measure = session.measure(vec![0, 1], 4.).expect("a free document");
    let (op, mutation) = rotate();
    assert_eq!(
        session.edit(&op, mutation).err().as_deref(),
        Some(MEASURING)
    );
    assert!(!session.is_dirty(), "measuring is not an edit");
    let bounds = CropBox::new((1., 2., 3., 4.)).unwrap();
    worker
        .next_measure()
        .expect("the measurement")
        .answer(Ok(vec![(0, bounds)]));
    let measured = smol::block_on(measure.answer());
    assert_eq!(
        session.finish_measure(measured),
        Some(Ok(vec![(0, bounds)]))
    );
    assert!(!session.is_busy());
}

#[test]
fn an_answer_for_a_replaced_document_is_ignored() {
    let (mut session, worker) = open(3);
    let old = begin(&mut session, delete());
    session.open(Some(handle(&worker)), 7);
    let new = begin(&mut session, rotate());
    let shown = state(&session);
    worker.next_edit().expect("the old edit").apply(2);
    assert!(matches!(settle(&mut session, old), EditEnd::Superseded));
    assert_eq!(state(&session), shown);
    assert!(session.is_busy(), "the new edit is still running");
    worker.next_edit().expect("the new edit").apply(7);
    assert!(matches!(settle(&mut session, new), EditEnd::Applied { .. }));

    let measure = session.measure(vec![0], 0.).unwrap();
    session.reset();
    worker.next_measure().unwrap().answer(Ok(Vec::new()));
    let measured = smol::block_on(measure.answer());
    assert_eq!(session.finish_measure(measured), None);
}

#[test]
fn form_writes_wait_for_an_edit_and_go_in_order() {
    let (mut session, worker) = open(3);
    let running = begin(&mut session, rotate());
    for value in ["a", "ab", "abc"] {
        session.queue_form_write(fill(value).0);
    }
    assert!(session.next_form_write().is_none(), "not their turn yet");
    worker.next_edit().expect("the rotation").refuse("No room");
    let EditEnd::RolledBack { form_write, .. } = settle(&mut session, running) else {
        panic!("a refused edit");
    };
    assert!(!form_write);

    for value in ["a", "ab", "abc"] {
        let op = session.next_form_write().expect("a waiting write");
        assert_eq!(op, fill(value).0, "typed order survives a failed edit");
        let write = begin(&mut session, (op, fill(value).1));
        assert!(session.next_form_write().is_none(), "one at a time");
        worker.next_edit().expect("the write").apply(3);
        settle(&mut session, write);
    }
    assert!(session.next_form_write().is_none());
    assert!(!session.form_writes_pending());
}

#[test]
fn a_failed_form_write_drops_what_was_queued_behind_it() {
    let (mut session, worker) = open(3);
    session.queue_form_write(fill("a").0);
    session.queue_form_write(fill("ab").0);
    let op = session.next_form_write().unwrap();
    let write = begin(&mut session, (op, fill("a").1));
    worker.next_edit().unwrap().refuse("Cannot write");
    assert!(matches!(
        settle(&mut session, write),
        EditEnd::RolledBack {
            form_write: true,
            ..
        }
    ));
    assert!(!session.form_writes_pending() && !session.is_dirty());
}

fn blank(at: f64) -> FormFieldOverlay {
    FormFieldOverlay::new((0.1, at, 0.3, 0.05)).unwrap()
}

fn detected(page: usize, overlays: Vec<FormFieldOverlay>) -> PdfEditOp {
    PdfEditOp::AddFormOverlays { page, overlays }
}

fn overlay_text(page: usize, text: &str) -> PdfEditOp {
    PdfEditOp::SetFormOverlayText {
        page,
        index: 0,
        text: text.into(),
    }
}

/// Three pages with one blank each.
fn open_flat_form() -> (DocumentSession, FakeWorker) {
    let (mut session, worker) = open(3);
    for page in 0..3 {
        // The fake does not look at what an overlay write bakes.
        apply(
            &mut session,
            &worker,
            (detected(page, vec![blank(0.1)]), rotate().1),
        );
    }
    (session, worker)
}

/// Fail the running edit, then list the writes left and how many went.
fn refuse(
    session: &mut DocumentSession,
    worker: &FakeWorker,
    running: RunningEdit,
) -> (Vec<PdfEditOp>, usize) {
    worker.next_edit().expect("the edit").refuse("No room");
    let EditEnd::RolledBack { discarded, .. } = settle(session, running) else {
        panic!("a refused edit");
    };
    let left = std::iter::from_fn(|| session.next_form_write()).collect();
    (left, discarded)
}

#[test]
fn overlay_writes_follow_their_page_back_when_a_page_edit_fails() {
    // The page shown second during each edit, and where it really is.
    for (edit, home) in [(delete(), 2), (move_first_to_end(3), 2), (rotate(), 1)] {
        let (mut session, worker) = open_flat_form();
        let running = begin(&mut session, edit);
        session.queue_form_write(overlay_text(1, "Ada"));
        session.queue_form_write(PdfEditOp::DeleteFormOverlay { page: 1, index: 0 });
        let left = refuse(&mut session, &worker, running);
        let removal = PdfEditOp::DeleteFormOverlay {
            page: home,
            index: 0,
        };
        assert_eq!(left, (vec![overlay_text(home, "Ada"), removal], 0));
    }
}

#[test]
fn writes_without_a_certain_page_are_dropped_and_counted() {
    let (mut session, worker) = open_flat_form();
    let running = begin(&mut session, insert());
    // Page 1 is the blank page that never came to be.
    session.queue_form_write(overlay_text(1, "lost"));
    session.queue_form_write(detected(2, vec![blank(0.5)]));
    session.queue_form_write(detected(0, vec![blank(0.5)]));
    session.queue_form_write(fill("kept").0);
    let left = refuse(&mut session, &worker, running);
    assert_eq!(
        left,
        (vec![detected(0, vec![blank(0.5)]), fill("kept").0], 2)
    );

    let (mut session, worker) = open_flat_form();
    apply(&mut session, &worker, delete());
    let undo = session.step(false).unwrap().expect("a step");
    session.queue_form_write(overlay_text(1, "lost"));
    session.queue_form_write(fill("kept").0);
    let left = refuse(&mut session, &worker, undo);
    assert_eq!(left, (vec![fill("kept").0], 1));
}

#[test]
fn the_workers_page_count_wins_over_the_model() {
    let (mut session, worker) = open(3);
    let running = begin(&mut session, delete());
    session.queue_form_write(fill("a").0);
    worker.next_edit().unwrap().apply(9);
    let EditEnd::Applied {
        layout,
        diverged,
        discarded,
    } = settle(&mut session, running)
    else {
        panic!("applied");
    };
    assert!(diverged && layout.page_sizes.len() == 9);
    assert_eq!(discarded, 1, "the waiting write is counted");
    assert_eq!(session.page_count(), 9);
    assert!(!session.can_undo() && !session.is_dirty());
}

#[test]
fn a_worker_that_disappears_rolls_back_with_its_message() {
    let (mut session, worker) = open(3);
    let before = state(&session);
    let running = begin(&mut session, delete());
    drop(worker);
    assert_eq!(reason(settle(&mut session, running)), ENGINE_STOPPED);
    let late = begin(&mut session, delete());
    assert_eq!(reason(settle(&mut session, late)), ENGINE_STOPPED);
    assert_eq!(state(&session), before);
}

#[test]
fn an_edit_in_one_document_leaves_another_free() {
    let (mut one, first) = open(3);
    let (mut two, second) = open(5);
    let running = begin(&mut one, delete());
    apply(&mut two, &second, rotate());
    assert!(one.is_busy() && !two.is_busy());
    first.next_edit().unwrap().refuse("No room");
    settle(&mut one, running);
    assert!(two.is_dirty() && !one.is_dirty());
}

#[test]
fn a_reset_leaves_nothing_behind() {
    let (mut session, worker) = open(3);
    apply(&mut session, &worker, delete());
    let _running = begin(&mut session, rotate());
    session.queue_form_write(fill("a").0);
    session.reset();
    assert!(session.doc().is_none() && session.page_count() == 0);
    assert_eq!(state(&session), (Vec::new(), false, false, false));
    assert!(!session.is_busy() && !session.form_writes_pending());
}
