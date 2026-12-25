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
    use crate::viewer_commands::PdfCommand;
    use gpui::{TestAppContext, WindowHandle};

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
