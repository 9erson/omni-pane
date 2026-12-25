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

/// A read the worker has not answered.
pub(super) struct HeldRead<T>(oneshot::Sender<T>);

impl<T> HeldRead<T> {
    pub(super) fn answer(self, value: T) {
        let _ = self.0.send(value);
    }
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

    /// The oldest unanswered page drawing.
    pub(super) fn next_raster(&self) -> Option<HeldRead<Result<RasterBitmap, String>>> {
        self.take(|request| match request {
            WorkerReq::Raster { reply, .. } => Ok(HeldRead(reply)),
            other => Err(other),
        })
    }

    pub(super) fn next_text(&self) -> Option<HeldRead<Option<ExtractedPage>>> {
        self.take(|request| match request {
            WorkerReq::ExtractText { reply, .. } => Ok(HeldRead(reply)),
            other => Err(other),
        })
    }

    pub(super) fn next_search(&self) -> Option<HeldRead<Option<Vec<SearchMatch>>>> {
        self.take(|request| match request {
            WorkerReq::Search { reply, .. } => Ok(HeldRead(reply)),
            other => Err(other),
        })
    }

    #[allow(clippy::type_complexity)]
    pub(super) fn next_measure(&self) -> Option<HeldRead<Result<Vec<(usize, CropBox)>, String>>> {
        self.take(|request| match request {
            WorkerReq::MeasureInk { reply, .. } => Ok(HeldRead(reply)),
            other => Err(other),
        })
    }

    pub(super) fn next_annotations(
        &self,
    ) -> Option<HeldRead<Option<Vec<omni_core::pdf_markup::AnnotationInfo>>>> {
        self.take(|request| match request {
            WorkerReq::ExtractAnnotations { reply, .. } => Ok(HeldRead(reply)),
            other => Err(other),
        })
    }

    pub(super) fn next_form_fields(
        &self,
    ) -> Option<HeldRead<Option<Vec<omni_core::pdf_forms::FormField>>>> {
        self.take(|request| match request {
            WorkerReq::ExtractFormFields { reply, .. } => Ok(HeldRead(reply)),
            other => Err(other),
        })
    }

    /// Whether the document with `doc_id` was closed on the worker.
    pub(super) fn closed(&self, doc_id: u64) -> bool {
        self.take(|request| match request {
            WorkerReq::Close { doc_id: id } if id == doc_id => Ok(()),
            other => Err(other),
        })
        .is_some()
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
    pub(super) fn refuse(self, reason: &str) {
        let _ = self.0.send(OpenOutcome {
            stamp: Stamp::synthetic(None, 42),
            ..OpenOutcome::failed(reason.to_owned())
        });
    }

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

    #[gpui::test]
    fn late_reads_of_an_old_document_are_dropped(cx: &mut TestAppContext) {
        use crate::text_input::SetText as _;
        let (_, window, _, worker) = crate::pdf::tests::edit_test_view(cx, "late-reads");
        window
            .update(cx, |view, w, cx| {
                view.open_search(w, cx);
                let input = view.search_input.clone();
                input.update(cx, |input, cx| input.set_text("alpha", w, cx));
                view.on_search_query_changed(w, cx);
                view.spawn_page_raster(0, 100, 1., w, cx);
                view.spawn_page_text_layout(0, w, cx);
            })
            .unwrap();
        cx.run_until_parked();
        let mut rasters: Vec<_> = std::iter::from_fn(|| worker.next_raster()).collect();
        let mut texts: Vec<_> = std::iter::from_fn(|| worker.next_text()).collect();
        let mut searches: Vec<_> = std::iter::from_fn(|| worker.next_search()).collect();
        assert!(!rasters.is_empty() && !texts.is_empty() && !searches.is_empty());

        window.update(cx, |view, w, cx| view.reload(w, cx)).unwrap();
        cx.run_until_parked();
        worker.next_open().expect("the reload").open(5);
        cx.run_until_parked();
        for raster in rasters.drain(..) {
            raster.answer(Ok(RasterBitmap {
                width: 1,
                height: 1,
                bgra: vec![0; 4],
            }));
        }
        for text in texts.drain(..) {
            text.answer(Some(ExtractedPage {
                info: PageInfo::default(),
                layout: None,
                links: Vec::new(),
            }));
        }
        for search in searches.drain(..) {
            search.answer(Some(vec![SearchMatch {
                page: 3,
                rects: Vec::new(),
            }]));
        }
        cx.run_until_parked();
        window
            .update(cx, |view, _, _| {
                assert_eq!(view.page_cache.len() + view.thumbnails.len(), 0);
                assert!(!view.text_cache.contains((0, 0)));
                assert!(view.search_matches.is_empty());
                assert_eq!(view.current_page, 0);
            })
            .unwrap();
    }

    #[gpui::test]
    fn a_stopped_engine_says_so_and_a_reload_recovers(cx: &mut TestAppContext) {
        let (_, window, _, worker) = crate::pdf::tests::edit_test_view(cx, "stopped-engine");
        drop(worker);
        window
            .update(cx, |view, w, cx| view.spawn_page_raster(0, 100, 1., w, cx))
            .unwrap();
        cx.run_until_parked();
        let replacement = FakeWorker::new();
        let next = replacement.client();
        window
            .update(cx, |view, w, cx| {
                assert_eq!(view.export_message.as_deref(), Some(client::ENGINE_STOPPED));
                assert_eq!(view.page_sizes.len(), 5, "the tab keeps its document");
                view.connect = Arc::new(move || Ok(next.clone()));
                view.reload(w, cx);
            })
            .unwrap();
        cx.run_until_parked();
        replacement.next_open().expect("the reload").open(5);
        cx.run_until_parked();
        window
            .update(cx, |view, _, _| {
                assert!(view.is_loaded() && view.export_message.is_none());
            })
            .unwrap();
    }

    #[gpui::test]
    fn a_failed_thumbnail_move_puts_the_order_and_selection_back(cx: &mut TestAppContext) {
        let (_, window, _, worker) = crate::pdf::tests::edit_test_view(cx, "failed-move");
        let original = shown(cx, window).0;
        window
            .update(cx, |view, w, cx| {
                view.rail_selection.select_single(0, 5);
                view.rail_drag = Some(RailDrag {
                    from: vec![0],
                    press_y: 0.,
                    active: true,
                    drop: 5,
                });
                view.rail_drag_release(w, cx);
                assert_eq!(view.rail_selection.selected(), [4]);
            })
            .unwrap();
        assert_ne!(shown(cx, window).0, original);
        worker.next_edit().expect("the move").refuse("No room");
        cx.run_until_parked();
        assert_eq!(shown(cx, window), (original, Some("No room".into())));
        window
            .update(cx, |view, _, _| {
                assert_eq!(view.rail_selection.selected(), [0]);
            })
            .unwrap();
    }

    #[gpui::test]
    fn measuring_margins_refuses_edits_and_says_why(cx: &mut TestAppContext) {
        use crate::viewer_commands::PdfCommand;
        let (_, window, _, worker) = crate::pdf::tests::edit_test_view(cx, "measuring");
        let measure = window
            .update(cx, |view, _, _| view.session.measure(vec![0], 0.))
            .unwrap()
            .expect("a free document");
        let original = shown(cx, window).0;
        run(cx, window, PdfCommand::RotatePagesRight);
        assert_eq!(
            shown(cx, window),
            (original, Some(session::MEASURING.into()))
        );
        assert!(worker.next_edit().is_none());
        drop(measure);
    }

    #[gpui::test]
    fn form_entries_behind_a_failed_edit_still_land_under_its_reason(cx: &mut TestAppContext) {
        use crate::viewer_commands::PdfCommand;
        use omni_core::pdf_edit::PdfEditOp;
        use omni_core::pdf_forms::FormFieldValue;
        let (_, window, _, worker) = crate::pdf::tests::edit_test_view(cx, "queued-forms");
        run(cx, window, PdfCommand::DeletePages);
        window
            .update(cx, |view, w, cx| {
                for text in ["a", "ab"] {
                    let op = PdfEditOp::SetFormField {
                        page: 0,
                        key: "Name#0".into(),
                        value: FormFieldValue::Text(text.into()),
                    };
                    view.queue_form_op(op, w, cx);
                }
            })
            .unwrap();
        worker.next_edit().expect("the delete").refuse("No room");
        cx.run_until_parked();
        for text in ["a", "ab"] {
            let write = worker.next_edit().expect("a form write");
            assert!(matches!(
                &write.mutation,
                PageMutation::SetFormField { value: FormFieldValue::Text(t), .. } if t == text
            ));
            write.apply(5);
            cx.run_until_parked();
        }
        assert!(worker.next_edit().is_none());
        assert_eq!(shown(cx, window).1.as_deref(), Some("No room"));
    }
}
