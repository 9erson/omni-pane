//! The PDF document session (#693): the open document, its page model and
//! the whole life of an edit, from request to result. Page edits, undo,
//! redo, moves and form writes take turns here; measuring margins holds the
//! turn without being an edit. Nothing here needs a window: the view awaits
//! the worker's answers and hands them back.

use super::client::Reply;
use super::*;
use omni_core::pdf_edit::{PdfEditOp, PdfEditOutcome, PdfEditSession, PdfPageEntry};

pub(super) const EDITING: &str = "Page edit in progress";
pub(super) const MEASURING: &str = "Measuring margins · try again when it finishes";

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Activity {
    #[default]
    Idle,
    Editing,
    Measuring,
}

#[derive(Default)]
pub(super) struct DocumentSession {
    doc: Option<Arc<PdfDocHandle>>,
    model: PdfEditSession,
    activity: Activity,
    /// Counts resets, so an answer for an earlier document is recognized.
    epoch: u64,
    /// Form writes waiting for their turn.
    form_queue: VecDeque<PdfEditOp>,
    /// The edit under way came from that queue.
    form_writing: bool,
}

/// An edit that shows in the model and is with the worker.
pub(super) struct RunningEdit {
    pub(super) outcome: PdfEditOutcome,
    epoch: u64,
    before: PdfEditSession,
    reply: Reply<Result<MutationOutcome, String>>,
}

/// The worker's answer to an edit, ready for [`DocumentSession::finish`].
pub(super) struct AnsweredEdit {
    epoch: u64,
    before: PdfEditSession,
    result: Result<MutationOutcome, String>,
}

impl RunningEdit {
    pub(super) async fn answer(self) -> AnsweredEdit {
        AnsweredEdit {
            epoch: self.epoch,
            before: self.before,
            result: self.reply.await,
        }
    }
}

/// How an edit ended.
pub(super) enum EditEnd {
    /// `diverged`: the worker's page count disagreed with the model, which
    /// now holds the worker's pages and no history.
    Applied {
        layout: LayoutSnapshot,
        diverged: bool,
    },
    /// The model is as it was before the edit.
    RolledBack { reason: String, form_write: bool },
    /// The document was replaced meanwhile; nothing changed.
    Superseded,
}

type InkBoxes = Vec<(usize, CropBox)>;

pub(super) struct RunningMeasure {
    epoch: u64,
    reply: Reply<Result<InkBoxes, String>>,
}

pub(super) struct AnsweredMeasure {
    epoch: u64,
    result: Result<InkBoxes, String>,
}

impl RunningMeasure {
    pub(super) async fn answer(self) -> AnsweredMeasure {
        AnsweredMeasure {
            epoch: self.epoch,
            result: self.reply.await,
        }
    }
}

impl DocumentSession {
    /// Drop everything that belonged to the document. Answers still on
    /// their way are ignored from here on.
    pub(super) fn reset(&mut self) {
        *self = Self {
            epoch: self.epoch + 1,
            ..Default::default()
        };
    }

    /// Start on a freshly opened document: no edits, no history.
    pub(super) fn open(&mut self, doc: Option<Arc<PdfDocHandle>>, pages: usize) {
        self.reset();
        self.doc = doc;
        self.model = PdfEditSession::original(pages);
    }

    /// Markup the file already carries, as part of its saved state.
    pub(super) fn seed_markup(
        &mut self,
        page: usize,
        shapes: Vec<omni_core::pdf_markup::CanvasShape>,
        signatures: Vec<omni_core::pdf_signature::SignaturePlacement>,
    ) {
        self.model.seed_markup(page, shapes, signatures);
    }

    pub(super) fn doc(&self) -> Option<&Arc<PdfDocHandle>> {
        self.doc.as_ref()
    }

    /// Put another connection in front of the document, for tests that
    /// hold requests back.
    #[cfg(test)]
    pub(super) fn replace_doc(&mut self, doc: Arc<PdfDocHandle>) -> Option<Arc<PdfDocHandle>> {
        self.doc.replace(doc)
    }

    pub(super) fn pages(&self) -> &[PdfPageEntry] {
        self.model.pages()
    }

    pub(super) fn page_count(&self) -> usize {
        self.model.page_count()
    }

    pub(super) fn is_dirty(&self) -> bool {
        self.model.is_dirty()
    }

    pub(super) fn can_undo(&self) -> bool {
        self.model.can_undo()
    }

    pub(super) fn can_redo(&self) -> bool {
        self.model.can_redo()
    }

    /// The document was written as it is now; history survives.
    pub(super) fn commit_saved(&mut self) {
        self.model.commit_saved();
    }

    /// The worker reopened its scrubbed bytes: no edits and no way back.
    pub(super) fn forget_history(&mut self) {
        self.model = PdfEditSession::original(self.model.page_count());
        self.drop_form_writes();
    }

    /// Why nothing else can start now.
    pub(super) fn busy(&self) -> Option<&'static str> {
        match self.activity {
            Activity::Idle => None,
            Activity::Editing => Some(EDITING),
            Activity::Measuring => Some(MEASURING),
        }
    }

    pub(super) fn is_busy(&self) -> bool {
        self.activity != Activity::Idle
    }

    /// The document, if it is free for one more request that needs a turn.
    fn turn(&self) -> Result<Arc<PdfDocHandle>, String> {
        if let Some(reason) = self.busy() {
            return Err(reason.to_owned());
        }
        self.doc.clone().ok_or_else(|| {
            omni_core::pdf_edit::page_edit_blocker(false, false)
                .unwrap_or_default()
                .to_owned()
        })
    }

    /// Show `op` at once and send its `mutation`. `None` when it would
    /// change nothing.
    pub(super) fn edit(
        &mut self,
        op: &PdfEditOp,
        mutation: PageMutation,
    ) -> Result<Option<RunningEdit>, String> {
        let doc = self.turn()?;
        let before = self.model.clone();
        let outcome = self.model.apply(op)?;
        if !outcome.changed {
            self.model = before;
            return Ok(None);
        }
        Ok(Some(self.send(&doc, before, outcome, mutation)))
    }

    /// Undo, or redo when `forward`. `None` when there is nothing to step to.
    pub(super) fn step(&mut self, forward: bool) -> Result<Option<RunningEdit>, String> {
        let doc = self.turn()?;
        let before = self.model.clone();
        let (moved, mutation) = if forward {
            (self.model.redo(), PageMutation::Redo)
        } else {
            (self.model.undo(), PageMutation::Undo)
        };
        let outcome = PdfEditOutcome {
            changed: moved,
            affected_at: None,
        };
        Ok(moved.then(|| self.send(&doc, before, outcome, mutation)))
    }

    fn send(
        &mut self,
        doc: &PdfDocHandle,
        before: PdfEditSession,
        outcome: PdfEditOutcome,
        mutation: PageMutation,
    ) -> RunningEdit {
        let marked = self.pages().iter().any(|page| !page.redactions.is_empty());
        self.activity = Activity::Editing;
        RunningEdit {
            outcome,
            epoch: self.epoch,
            before,
            reply: doc.mutate(mutation, marked),
        }
    }

    /// Settle an edit with the worker's answer. The worker is the authority
    /// on layout.
    pub(super) fn finish(&mut self, edit: AnsweredEdit) -> EditEnd {
        if edit.epoch != self.epoch {
            return EditEnd::Superseded;
        }
        self.activity = Activity::Idle;
        let form_write = std::mem::take(&mut self.form_writing);
        let layout = match edit.result {
            Ok(outcome) => outcome.layout,
            Err(reason) => {
                self.model = edit.before;
                if form_write {
                    // Later entries were typed over a value that never landed.
                    self.drop_form_writes();
                }
                return EditEnd::RolledBack { reason, form_write };
            }
        };
        let pages = layout.page_sizes.len();
        let diverged = pages != self.model.page_count();
        if diverged {
            omni_core::observability::warn(
                "omni_pane::pdf",
                "page_edit_divergence",
                "Worker layout disagrees with the edit session; resetting the session",
                Some(serde_json::json!({
                    "worker_pages": pages,
                    "session_pages": self.model.page_count(),
                })),
            );
            self.model = PdfEditSession::original(pages);
            self.drop_form_writes();
        }
        EditEnd::Applied { layout, diverged }
    }

    /// Measure the ink on `indices`. Edits wait until it finishes.
    pub(super) fn measure(
        &mut self,
        indices: Vec<usize>,
        padding: f64,
    ) -> Result<RunningMeasure, String> {
        let doc = self.turn()?;
        self.activity = Activity::Measuring;
        Ok(RunningMeasure {
            epoch: self.epoch,
            reply: doc.measure_ink(indices, padding),
        })
    }

    /// The measured boxes, or `None` if the document was replaced.
    pub(super) fn finish_measure(
        &mut self,
        measured: AnsweredMeasure,
    ) -> Option<Result<InkBoxes, String>> {
        if measured.epoch != self.epoch {
            return None;
        }
        self.activity = Activity::Idle;
        Some(measured.result)
    }

    pub(super) fn queue_form_write(&mut self, op: PdfEditOp) {
        self.form_queue.push_back(op);
    }

    /// The oldest waiting form write, once it is its turn.
    pub(super) fn next_form_write(&mut self) -> Option<PdfEditOp> {
        if self.is_busy() {
            return None;
        }
        let next = self.form_queue.pop_front();
        self.form_writing = next.is_some();
        next
    }

    /// Whether a form write has yet to reach the document.
    pub(super) fn form_writes_pending(&self) -> bool {
        self.form_writing || !self.form_queue.is_empty()
    }

    fn drop_form_writes(&mut self) {
        self.form_queue.clear();
        self.form_writing = false;
    }
}
