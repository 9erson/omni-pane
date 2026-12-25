//! What form filling remembers (#712): the document's fields, focus, the
//! open editor or choice menu, and AutoFill. Only this module touches the
//! fields below; the rest of the viewer goes through the methods, and the
//! document itself changes only through the document session.

use gpui::Entity;
use gpui_component::input::InputState;
use omni_core::pdf_forms::{
    AutofillSuggestion, FormField, FormFieldFocus, FormFieldKind, FormFieldValue,
};

/// What the shared inline editor is open over.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Editing {
    /// An AcroForm field, by its place in the field list.
    Field(usize),
    /// A flat-form overlay: its page and its place on that page.
    Overlay(u32, usize),
}

pub(super) struct FormState {
    /// Every AcroForm widget in the document (#446), re-read after each
    /// change.
    fields: Vec<FormField>,
    /// Counts reads and local writes, so only an answer newer than both
    /// lands.
    revision: u64,
    /// The tab order and the focused field.
    focus: FormFieldFocus,
    editing: Option<Editing>,
    /// The open editor holds text the document does not.
    draft: bool,
    /// The overlay last edited, which the palette's delete still reaches
    /// after opening blurred its editor.
    last_overlay: Option<(u32, usize)>,
    /// The choice field whose option menu is open.
    choice: Option<usize>,
    /// The one inline editor, mounted over whatever is being edited.
    input: Entity<InputState>,
    /// The per-document AutoFill consent: given, and asked for.
    autofill_allowed: bool,
    autofill_asked: bool,
    /// The mapped contact suggestions; in memory only, never persisted and
    /// never logged.
    suggestions: Vec<AutofillSuggestion>,
}

impl FormState {
    pub(super) fn new(input: Entity<InputState>) -> Self {
        Self {
            fields: Vec::new(),
            revision: 0,
            focus: FormFieldFocus::default(),
            editing: None,
            draft: false,
            last_overlay: None,
            choice: None,
            input,
            autofill_allowed: false,
            autofill_asked: false,
            suggestions: Vec::new(),
        }
    }

    /// Drop the fields and whatever was open over them. A read still on its
    /// way is out of date.
    pub(super) fn clear_fields(&mut self) {
        self.revision += 1;
        self.fields.clear();
        self.focus = FormFieldFocus::default();
        self.close();
    }

    /// Forget the document, AutoFill consent included.
    pub(super) fn reset(&mut self) {
        self.clear_fields();
        self.autofill_allowed = false;
        self.autofill_asked = false;
        self.suggestions.clear();
    }

    /// Close the editor and menu: what they were open over has moved.
    pub(super) fn close(&mut self) {
        self.close_editor();
        self.choice = None;
        self.last_overlay = None;
    }

    /// Keep the overlay editor on its overlay after a rollback, asking
    /// `place` where it is now. Returns whether typed text was lost with an
    /// overlay that has no place.
    pub(super) fn follow_overlay(
        &mut self,
        place: impl Fn(u32, usize) -> Option<(u32, usize)>,
    ) -> bool {
        self.last_overlay = self
            .last_overlay
            .and_then(|(page, index)| place(page, index));
        let Some(Editing::Overlay(page, index)) = self.editing else {
            return false;
        };
        if let Some((page, index)) = place(page, index) {
            self.editing = Some(Editing::Overlay(page, index));
            return false;
        }
        let lost = self.draft;
        self.close_editor();
        lost
    }

    // --- Fields ---

    pub(super) fn fields(&self) -> &[FormField] {
        &self.fields
    }

    pub(super) fn field(&self, index: usize) -> Option<&FormField> {
        self.fields.get(index)
    }

    /// The field under a normalized page point, topmost first.
    pub(super) fn field_at(&self, page: u32, x: f32, y: f32) -> Option<usize> {
        self.fields.iter().rposition(|field| {
            let (fx, fy, fw, fh) = field.rect;
            let pad = 0.002;
            field.page == page
                && x >= fx - pad
                && x <= fx + fw + pad
                && y >= fy - pad
                && y <= fy + fh + pad
        })
    }

    /// What a field is called: its name in the document, with its place in
    /// the group where several share one.
    pub(super) fn field_name(&self, index: usize) -> String {
        let field = &self.fields[index];
        let name = if field.name.is_empty() {
            field.kind.label()
        } else {
            &field.name
        };
        let group: Vec<_> = (self.fields.iter().enumerate())
            .filter(|(_, other)| other.name == field.name)
            .map(|(at, _)| at)
            .collect();
        match group.iter().position(|at| *at == index) {
            Some(at) if group.len() > 1 => format!("{name}, {} of {}", at + 1, group.len()),
            _ => name.to_owned(),
        }
    }

    /// Show a value the document is about to hold.
    pub(super) fn show_value(&mut self, index: usize, value: &FormFieldValue) {
        let Some(field) = self.fields.get_mut(index) else {
            return;
        };
        match value {
            FormFieldValue::Text(text) => {
                field.value = Some(text.clone()).filter(|t| !t.is_empty());
            }
            FormFieldValue::Selection(label) => field.value = label.clone(),
            FormFieldValue::Checked(checked) => {
                if field.kind == FormFieldKind::RadioButton {
                    let name = field.name.clone();
                    for other in self.fields.iter_mut().filter(|f| f.name == name) {
                        other.is_checked = false;
                    }
                }
                self.fields[index].is_checked = *checked;
            }
        }
        // A read already on its way predates this value.
        self.revision += 1;
    }

    /// Start a read; its number goes back to [`Self::adopt`].
    pub(super) fn begin_read(&mut self) -> u64 {
        self.revision += 1;
        self.revision
    }

    /// Take the fields read as `read`, unless something newer happened.
    /// Focus, the open editor and the open menu follow their field.
    pub(super) fn adopt(&mut self, read: u64, fields: Vec<FormField>) -> bool {
        if read != self.revision {
            return false;
        }
        let find = |index: Option<usize>| {
            let key = &self.fields.get(index?)?.key;
            fields.iter().position(|field| field.key == *key)
        };
        let focused = find(self.focus.cursor);
        let choice = find(self.choice);
        let editing = match self.editing {
            Some(Editing::Field(index)) => find(Some(index)).map(Editing::Field),
            overlay => overlay,
        };
        self.focus = FormFieldFocus::beginning(&fields);
        self.focus.cursor = focused;
        self.editing = editing;
        self.choice = choice;
        self.fields = fields;
        true
    }

    // --- Focus ---

    pub(super) fn focused(&self) -> Option<usize> {
        self.focus.cursor
    }

    pub(super) fn focused_field(&self) -> Option<&FormField> {
        self.focus.current(&self.fields)
    }

    pub(super) fn focus(&mut self, index: usize) {
        self.focus.focus(index);
    }

    pub(super) fn clear_focus(&mut self) {
        self.focus.clear();
    }

    pub(super) fn has_tab_order(&self) -> bool {
        !self.focus.order.is_empty()
    }

    /// Move focus along the tab order, wrapping around.
    pub(super) fn step_focus(&mut self, step: isize) -> Option<usize> {
        self.focus.step(step)
    }

    // --- The open editor and menu ---

    pub(super) fn input(&self) -> &Entity<InputState> {
        &self.input
    }

    pub(super) fn editing(&self) -> Option<Editing> {
        self.editing
    }

    pub(super) fn editing_field(&self) -> Option<usize> {
        match self.editing {
            Some(Editing::Field(index)) => Some(index),
            _ => None,
        }
    }

    pub(super) fn open_editor(&mut self, over: Editing) {
        self.editing = Some(over);
        if let Editing::Overlay(page, index) = over {
            self.choice = None;
            self.focus.clear();
            self.last_overlay = Some((page, index));
        }
    }

    pub(super) fn close_editor(&mut self) {
        self.editing = None;
        self.draft = false;
    }

    /// Whether typed text has not been committed yet.
    pub(super) fn has_draft(&self) -> bool {
        self.draft
    }

    pub(super) fn set_draft(&mut self, draft: bool) {
        self.draft = draft;
    }

    pub(super) fn choice(&self) -> Option<usize> {
        self.choice
    }

    pub(super) fn open_choice(&mut self, index: usize) {
        self.choice = Some(index);
    }

    pub(super) fn close_choice(&mut self) -> Option<usize> {
        self.choice.take()
    }

    /// The overlay a delete acts on: the one being edited, else the last
    /// one that was. It is forgotten.
    pub(super) fn take_overlay(&mut self) -> Option<(u32, usize)> {
        let last = self.last_overlay.take();
        match self.editing {
            Some(Editing::Overlay(page, index)) => Some((page, index)),
            _ => last,
        }
    }

    /// A press elsewhere: no menu, no focus, nothing for a delete to reach.
    pub(super) fn leave(&mut self) {
        self.choice = None;
        self.last_overlay = None;
        self.focus.clear();
    }

    // --- AutoFill ---

    /// Whether the consent question still needs asking for this field.
    pub(super) fn needs_consent(&self, field: &FormField) -> bool {
        !self.autofill_asked && omni_core::pdf_forms::classify_field_name(&field.name).is_some()
    }

    pub(super) fn consent_asked(&mut self) {
        self.autofill_asked = true;
    }

    pub(super) fn allow_autofill(&mut self) {
        self.autofill_allowed = true;
    }

    pub(super) fn set_suggestions(&mut self, suggestions: Vec<AutofillSuggestion>) {
        self.suggestions = suggestions;
    }

    /// The suggestions that fit a field, once consent was given.
    pub(super) fn suggestions_for(&self, index: usize) -> Vec<String> {
        let Some(field) = self.fields.get(index).filter(|_| self.autofill_allowed) else {
            return Vec::new();
        };
        omni_core::pdf_forms::suggestions_for_field(field, &self.suggestions)
            .into_iter()
            .map(|suggestion| suggestion.value.clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::super::fake_worker::FakeWorker;
    use super::super::tests::{apply_held_edit, edit_test_view};
    use super::super::{PageMutation, PdfView};
    use super::*;
    use crate::text_input::SetText as _;
    use crate::viewer_commands::PdfCommand;
    use gpui::{TestAppContext, WindowHandle};
    use omni_core::pdf_edit::PdfEditOp;

    fn text_field(name: &str) -> FormField {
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

    fn form(cx: &mut TestAppContext, tag: &str) -> (WindowHandle<PdfView>, FakeWorker) {
        let (_, window, _, worker) = edit_test_view(cx, tag);
        let fields = vec![text_field("Name"), text_field("City")];
        let read = worker.next_form_fields().expect("a form read");
        read.answer(Some(fields));
        cx.run_until_parked();
        (window, worker)
    }

    fn fill(cx: &mut TestAppContext, window: WindowHandle<PdfView>, index: usize, text: &str) {
        window
            .update(cx, |view, w, cx| {
                view.set_form_value(index, FormFieldValue::Text(text.into()), w, cx)
            })
            .unwrap();
        cx.run_until_parked();
    }

    fn value(
        cx: &mut TestAppContext,
        window: WindowHandle<PdfView>,
        index: usize,
    ) -> Option<String> {
        window
            .update(cx, |view, _, _| view.forms.field(index)?.value.clone())
            .unwrap()
    }

    #[gpui::test]
    fn entries_show_at_once_and_wait_behind_a_page_edit(cx: &mut TestAppContext) {
        let (window, worker) = form(cx, "form-turns");
        window
            .update(cx, |view, w, cx| {
                view.apply_pdf_command(PdfCommand::RotatePagesRight, w, cx)
            })
            .unwrap();
        fill(cx, window, 0, "Ada");
        fill(cx, window, 1, "London");
        assert_eq!(value(cx, window, 0).as_deref(), Some("Ada"));
        assert_eq!(value(cx, window, 1).as_deref(), Some("London"));
        apply_held_edit(cx, window, &worker);
        for key in ["Name#0", "City#0"] {
            let write = worker.next_edit().expect("a form write");
            assert!(worker.next_edit().is_none(), "one at a time");
            assert!(matches!(
                &write.mutation,
                PageMutation::SetFormField { key: k, .. } if k == key
            ));
            write.apply(5);
            cx.run_until_parked();
        }
    }

    #[gpui::test]
    fn a_refused_entry_shows_what_the_document_holds(cx: &mut TestAppContext) {
        let (window, worker) = form(cx, "form-refused");
        fill(cx, window, 0, "Ada");
        worker
            .next_edit()
            .expect("the write")
            .refuse("Cannot write");
        cx.run_until_parked();
        let read = worker.next_form_fields().expect("a fresh read");
        read.answer(Some(vec![text_field("Name"), text_field("City")]));
        cx.run_until_parked();
        assert_eq!(value(cx, window, 0), None);
        window
            .update(cx, |view, _, _| {
                assert_eq!(view.edit_status.as_deref(), Some("Cannot write"));
                assert!(!view.is_dirty());
            })
            .unwrap();
    }

    /// Two blanks on each of the five pages, already in the document.
    fn flat_form(cx: &mut TestAppContext, tag: &str) -> (WindowHandle<PdfView>, FakeWorker) {
        let (window, worker) = form(cx, tag);
        for page in 0..5 {
            let overlays = [0.2, 0.4]
                .map(|y| omni_core::pdf_forms::FormFieldOverlay::new((0.1, y, 0.3, 0.05)).unwrap())
                .to_vec();
            window
                .update(cx, |view, w, cx| {
                    view.queue_form_op(PdfEditOp::AddFormOverlays { page, overlays }, w, cx)
                })
                .unwrap();
            apply_held_edit(cx, window, &worker);
        }
        (window, worker)
    }

    fn run(cx: &mut TestAppContext, window: WindowHandle<PdfView>, command: PdfCommand) {
        window
            .update(cx, |view, w, cx| view.apply_pdf_command(command, w, cx))
            .unwrap();
        cx.run_until_parked();
    }

    /// Type into an overlay without leaving it.
    fn type_over(cx: &mut TestAppContext, window: WindowHandle<PdfView>, page: u32, text: &str) {
        window
            .update(cx, |view, w, cx| {
                view.begin_overlay_edit(page, 0, w, cx);
                let input = view.forms.input().clone();
                input.update(cx, |input, cx| input.set_text(text, w, cx));
                view.form_draft_changed(w, cx);
                assert!(view.forms.has_draft());
            })
            .unwrap();
    }

    fn refuse(cx: &mut TestAppContext, worker: &FakeWorker) {
        worker.next_edit().expect("the edit").refuse("No room");
        cx.run_until_parked();
    }

    fn status(cx: &mut TestAppContext, window: WindowHandle<PdfView>) -> Option<String> {
        window
            .update(cx, |view, _, _| view.edit_status.clone())
            .unwrap()
    }

    #[gpui::test]
    fn an_open_overlay_editor_follows_its_page_when_a_page_edit_fails(cx: &mut TestAppContext) {
        let (window, worker) = flat_form(cx, "overlay-follow");
        run(cx, window, PdfCommand::DeletePages);
        type_over(cx, window, 0, "Ada");
        refuse(cx, &worker);
        window
            .update(cx, |view, w, cx| {
                assert_eq!(view.forms.editing(), Some(Editing::Overlay(1, 0)));
                assert_eq!(view.edit_status.as_deref(), Some("No room"));
                assert!(view.commit_form_editor(w, cx));
                let texts: Vec<_> = (view.session.pages().iter())
                    .map(|page| page.form_overlays[0].text.as_str())
                    .collect();
                assert_eq!(texts, ["", "Ada", "", "", ""]);
            })
            .unwrap();
    }

    #[gpui::test]
    fn typed_text_that_has_no_page_left_is_reported(cx: &mut TestAppContext) {
        let (window, worker) = flat_form(cx, "overlay-lost");
        run(cx, window, PdfCommand::DeletePages);
        apply_held_edit(cx, window, &worker);
        window
            .update(cx, |view, w, cx| view.page_undo(false, w, cx))
            .unwrap();
        type_over(cx, window, 0, "Ada");
        refuse(cx, &worker);
        assert_eq!(
            status(cx, window).as_deref(),
            Some("No room · 1 waiting form change was discarded")
        );
        window
            .update(cx, |view, _, _| {
                assert_eq!(view.forms.editing(), None);
                assert!(!view.form_busy());
            })
            .unwrap();
    }

    #[gpui::test]
    fn an_old_rollback_reason_does_not_come_back(cx: &mut TestAppContext) {
        let (window, worker) = flat_form(cx, "reason-stale");
        run(cx, window, PdfCommand::RotatePagesRight);
        window
            .update(cx, |view, w, cx| {
                // The overlay is empty already, so this writes nothing.
                let op = PdfEditOp::SetFormOverlayText {
                    page: 0,
                    index: 0,
                    text: String::new(),
                };
                view.queue_form_op(op, w, cx);
            })
            .unwrap();
        refuse(cx, &worker);
        assert_eq!(status(cx, window).as_deref(), Some("No room"));
        assert!(worker.next_edit().is_none());
        run(cx, window, PdfCommand::RotatePagesRight);
        apply_held_edit(cx, window, &worker);
        assert_eq!(status(cx, window), None);
    }

    #[gpui::test]
    fn entries_dropped_with_a_page_reset_are_reported(cx: &mut TestAppContext) {
        let (window, worker) = form(cx, "diverged-entries");
        run(cx, window, PdfCommand::RotatePagesRight);
        fill(cx, window, 0, "Ada");
        fill(cx, window, 1, "London");
        worker.next_edit().expect("the rotation").apply(4);
        cx.run_until_parked();
        assert_eq!(
            status(cx, window).as_deref(),
            Some("Pages were reset to the document · 2 waiting form changes were discarded")
        );
    }

    #[gpui::test]
    fn a_new_read_keeps_the_editor_on_its_field_and_an_old_one_is_ignored(cx: &mut TestAppContext) {
        let (window, _worker) = form(cx, "form-follow");
        window
            .update(cx, |view, _, _| {
                let forms = &mut view.forms;
                forms.focus(1);
                forms.open_editor(Editing::Field(1));
                let old = forms.begin_read();
                let new = forms.begin_read();
                assert!(!forms.adopt(old, Vec::new()));
                let moved = vec![text_field("New"), text_field("Name"), text_field("City")];
                assert!(forms.adopt(new, moved));
                assert_eq!(forms.editing(), Some(Editing::Field(2)));
                assert_eq!(forms.focused(), Some(2));
                let gone = forms.begin_read();
                assert!(forms.adopt(gone, vec![text_field("Name")]));
                assert_eq!((forms.editing(), forms.focused()), (None, None));
            })
            .unwrap();
    }
}
