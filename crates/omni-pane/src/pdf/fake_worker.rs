//! A PDF worker for tests that answers only when, and how, the test says.
//! Dropping it is a worker that disappears. It needs no window.

use super::*;
use std::cell::RefCell;

pub(super) struct FakeWorker {
    client: WorkerClient,
    requests: mpsc::Receiver<WorkerReq>,
    held: RefCell<VecDeque<WorkerReq>>,
}

/// A page edit the worker has received and not answered.
pub(super) struct HeldEdit {
    pub(super) mutation: PageMutation,
    reply: oneshot::Sender<Result<MutationOutcome, String>>,
}

/// An open request the worker has not answered.
pub(super) struct HeldOpen(oneshot::Sender<OpenOutcome>);

/// `count` letter pages.
pub(super) fn letter_pages(count: usize) -> LayoutSnapshot {
    LayoutSnapshot {
        page_sizes: vec![(612., 792.); count],
        page_labels: Vec::new(),
        max_page_width: 612.,
        max_page_height: 792.,
    }
}

impl FakeWorker {
    pub(super) fn new() -> Self {
        let (tx, requests) = mpsc::channel();
        Self {
            client: WorkerClient::new(tx),
            requests,
            held: Default::default(),
        }
    }

    pub(super) fn client(&self) -> WorkerClient {
        self.client.clone()
    }

    /// The oldest unanswered request `wanted` picks; the others wait.
    fn take<T>(&self, wanted: impl Fn(WorkerReq) -> Result<T, WorkerReq>) -> Option<T> {
        let mut held = self.held.borrow_mut();
        held.extend(self.requests.try_iter());
        for _ in 0..held.len() {
            match wanted(held.pop_front()?) {
                Ok(found) => return Some(found),
                Err(other) => held.push_back(other),
            }
        }
        None
    }

    pub(super) fn next_edit(&self) -> Option<HeldEdit> {
        self.take(|request| match request {
            WorkerReq::MutatePages {
                mutation, reply, ..
            } => Ok(HeldEdit { mutation, reply }),
            other => Err(other),
        })
    }

    pub(super) fn next_open(&self) -> Option<HeldOpen> {
        self.take(|request| match request {
            WorkerReq::Open { reply, .. } => Ok(HeldOpen(reply)),
            other => Err(other),
        })
    }
}

impl HeldEdit {
    /// The edit worked and the document now has `pages` pages.
    pub(super) fn apply(self, pages: usize) {
        let _ = self.reply.send(Ok(MutationOutcome {
            layout: letter_pages(pages),
        }));
    }

    pub(super) fn refuse(self, reason: &str) {
        let _ = self.reply.send(Err(reason.to_owned()));
    }
}

impl HeldOpen {
    pub(super) fn open(self, pages: usize) {
        let layout = letter_pages(pages);
        let stamp = Stamp::synthetic(None, 42);
        let _ = self.0.send(OpenOutcome {
            stamp,
            file_size: 42,
            result: Ok(OpenedPdf {
                info: DocumentInfo {
                    stamp,
                    ..Default::default()
                },
                markup: Vec::new(),
                page_sizes: layout.page_sizes,
                page_labels: layout.page_labels,
                max_page_width: layout.max_page_width,
                max_page_height: layout.max_page_height,
                title: None,
                author: None,
            }),
        });
    }
}

mod tests {
    use super::*;
    use gpui::TestAppContext;

    fn doc(worker: &FakeWorker) -> PdfDocHandle {
        PdfDocHandle {
            id: 1,
            worker: worker.client(),
        }
    }

    #[::core::prelude::v1::test]
    fn a_call_carries_the_workers_answer() {
        let worker = FakeWorker::new();
        let applied = doc(&worker).mutate(PageMutation::Undo, false);
        let refused = doc(&worker).mutate(PageMutation::Redo, false);
        let undo = worker.next_edit().expect("undo");
        assert!(matches!(undo.mutation, PageMutation::Undo));
        undo.apply(3);
        worker.next_edit().expect("redo").refuse("Nothing to redo");
        let layout = smol::block_on(applied).ok().expect("applied").layout;
        assert_eq!(layout.page_sizes.len(), 3);
        assert_eq!(
            smol::block_on(refused).err().as_deref(),
            Some("Nothing to redo")
        );
    }

    #[::core::prelude::v1::test]
    fn a_missing_or_vanished_worker_reads_the_same() {
        let worker = FakeWorker::new();
        let doc = doc(&worker);
        let waiting = doc.mutate(PageMutation::Undo, false);
        drop(worker);
        let late = doc.mutate(PageMutation::Undo, false);
        for reply in [waiting, late] {
            assert_eq!(
                smol::block_on(reply).err().as_deref(),
                Some(client::ENGINE_STOPPED)
            );
        }
    }

    /// The page order, rotations and status on screen.
    fn shown(
        cx: &mut TestAppContext,
        window: gpui::WindowHandle<PdfView>,
    ) -> (Vec<omni_core::pdf_edit::PdfPageEntry>, Option<String>) {
        window
            .update(cx, |view, _, _| {
                (view.session.pages().to_vec(), view.edit_status.clone())
            })
            .unwrap()
    }

    fn run(
        cx: &mut TestAppContext,
        window: gpui::WindowHandle<PdfView>,
        command: crate::viewer_commands::PdfCommand,
    ) {
        window
            .update(cx, |view, w, cx| {
                view.apply_pdf_command(command, w, cx);
            })
            .unwrap();
    }

    #[gpui::test]
    fn a_refused_edit_or_undo_is_put_back_with_its_reason(cx: &mut TestAppContext) {
        use crate::viewer_commands::PdfCommand;
        let (_, window, _, worker) = crate::pdf::tests::edit_test_view(cx, "refused-edit");
        let original = shown(cx, window).0;

        run(cx, window, PdfCommand::DeletePages);
        assert_eq!(shown(cx, window).0.len(), 4, "the edit shows at once");
        worker.next_edit().expect("the delete").refuse("No room");
        cx.run_until_parked();
        assert_eq!(shown(cx, window), (original, Some("No room".into())));

        run(cx, window, PdfCommand::DeletePages);
        worker.next_edit().expect("the delete").apply(4);
        cx.run_until_parked();
        let deleted = shown(cx, window).0;
        assert_eq!(deleted.len(), 4);
        run(cx, window, PdfCommand::Undo);
        assert_eq!(shown(cx, window).0.len(), 5);
        worker
            .next_edit()
            .expect("the undo")
            .refuse("Cannot restore");
        cx.run_until_parked();
        assert_eq!(shown(cx, window), (deleted, Some("Cannot restore".into())));
        window
            .update(cx, |view, _, _| {
                assert!(view.can_undo() && !view.can_redo())
            })
            .unwrap();
    }

    #[gpui::test]
    fn an_answer_after_a_reload_never_touches_the_new_document(cx: &mut TestAppContext) {
        use crate::viewer_commands::PdfCommand;
        let (_, window, _, worker) = crate::pdf::tests::edit_test_view(cx, "late-answer");
        run(cx, window, PdfCommand::DeletePages);
        let late = worker.next_edit().expect("the delete");
        window.update(cx, |view, w, cx| view.reload(w, cx)).unwrap();
        cx.run_until_parked();
        worker.next_open().expect("the reload").open(7);
        cx.run_until_parked();
        late.apply(4);
        cx.run_until_parked();
        window
            .update(cx, |view, _, _| {
                assert_eq!((view.session.page_count(), view.page_sizes.len()), (7, 7));
                assert!(!view.is_dirty() && !view.can_undo());
            })
            .unwrap();
        run(cx, window, PdfCommand::RotatePagesRight);
        assert!(worker.next_edit().is_some(), "the new document takes edits");
    }

    #[gpui::test]
    fn a_vanished_worker_rolls_the_edit_back_and_keeps_the_tab(cx: &mut TestAppContext) {
        use crate::viewer_commands::PdfCommand;
        let (_, window, _, worker) = crate::pdf::tests::edit_test_view(cx, "gone-worker");
        let original = shown(cx, window).0;
        run(cx, window, PdfCommand::DeletePages);
        drop(worker);
        cx.run_until_parked();
        assert_eq!(
            shown(cx, window),
            (original, Some(client::ENGINE_STOPPED.into()))
        );
    }
}
