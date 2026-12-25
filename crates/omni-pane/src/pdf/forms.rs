//! Interactive PDF form filling (#446): AcroForm extraction and flat-form
//! blank detection on the pdfium worker, and the viewer's form layer.
//!
//! Values are written by `omni_core::pdf_form_write` (lopdf), which also
//! generates each widget's appearance; PDFium's own setters leave the value
//! invisible and have no choice or radio write. Field identity
//! (`FormField::key`) is the full field name plus the control index, so it
//! survives page moves. The pure model, tab order, validation and AutoFill
//! classification live in `omni_core::pdf_forms`.

use super::*;
use crate::text_input::SetText as _;
use gpui::Role;
use gpui::StatefulInteractiveElement as _;
use gpui_base::A11yDisabledExt as _;
use omni_core::pdf_edit::PdfEditOp;
use omni_core::pdf_forms::{
    self, FormField, FormFieldKind, FormFieldValue, MAX_FORM_OVERLAYS_PER_PAGE,
};

/// The extracted per-page widget cap, matching the markup sidebar's
/// honesty about pathological documents.
const PAGE_CAP: usize = 512;
const PER_PAGE_CAP: usize = 256;
const TOTAL_CAP: usize = 1024;

/// The overlay box height a detected rule produces, in normalized page
/// height (~16pt on a US Letter page).
const OVERLAY_HEIGHT_FRACTION: f64 = 0.02;

/// Extract every editable AcroForm widget in the document, in document
/// order (the tab-order fallback). Long documents are honestly truncated
/// like the markup extraction.
pub(super) fn extract_fields_in_worker(doc: &PdfDocument<'_>) -> Vec<FormField> {
    let mut out = Vec::new();
    let count = usize::from(doc.pages().len()).min(PAGE_CAP);
    for i in 0..count {
        let Ok(page) = doc.pages().get(u16::try_from(i).unwrap_or(u16::MAX)) else {
            continue;
        };
        let quarters = rotation_quarters(page.rotation().unwrap_or(PdfPageRenderRotation::None));
        let Ok(visible) = markup::visible_box(&page) else {
            continue;
        };
        for (_index, annotation) in page.annotations().iter().enumerate().take(PER_PAGE_CAP) {
            if annotation.annotation_type() != PdfPageAnnotationType::Widget {
                continue;
            }
            let Some(field) = annotation.as_form_field() else {
                continue;
            };
            let kind = match field.field_type() {
                PdfFormFieldType::Text => FormFieldKind::Text,
                PdfFormFieldType::Checkbox => FormFieldKind::CheckBox,
                PdfFormFieldType::RadioButton => FormFieldKind::RadioButton,
                PdfFormFieldType::ComboBox => FormFieldKind::ComboBox,
                PdfFormFieldType::ListBox => FormFieldKind::ListBox,
                // Push buttons carry no value; signature widgets are
                // cryptographic placeholders, not form entries.
                _ => continue,
            };
            let Ok(bounds) = annotation.bounds() else {
                continue;
            };
            let Some(rect) =
                pdf_forms::form_rect_normalized(box_points(&bounds), visible, quarters)
            else {
                continue;
            };
            let name = field.name().unwrap_or_default();
            let read_only = field.is_read_only();
            let kid = kid_index(&kind, field);
            let (value, is_checked, options) = match kind {
                FormFieldKind::Text => {
                    let text = field
                        .as_text_field()
                        .and_then(|text| text.value())
                        .filter(|v| !v.is_empty());
                    (text, false, Vec::new())
                }
                FormFieldKind::CheckBox => {
                    let checked = field
                        .as_checkbox_field()
                        .and_then(|box_field| box_field.is_checked().ok())
                        .unwrap_or(false);
                    (None, checked, Vec::new())
                }
                FormFieldKind::RadioButton => {
                    // pdfium's IsChecked over-reports for radio kids whose
                    // group value is explicitly off (observed against
                    // /V /Off groups): the honest state is "pdfium says
                    // checked AND the group names a real on-value".
                    let radio = field.as_radio_button_field();
                    let group_off = radio
                        .and_then(|r| r.group_value())
                        .map(|value| value.is_empty() || value == "Off" || value == "No")
                        .unwrap_or(true);
                    let checked = radio
                        .and_then(|radio| radio.is_checked().ok())
                        .unwrap_or(false)
                        && !group_off;
                    (None, checked, Vec::new())
                }
                FormFieldKind::ComboBox => {
                    let (value, options) = choice_state(field);
                    (value.filter(|v| !v.is_empty()), false, options)
                }
                FormFieldKind::ListBox => {
                    let (value, options) = choice_state(field);
                    (value.filter(|v| !v.is_empty()), false, options)
                }
            };
            out.push(FormField {
                key: format!("{name}#{kid}"),
                name,
                kind,
                page: i as u32,
                rect,
                value,
                is_checked,
                options,
                read_only,
            });
            if out.len() >= TOTAL_CAP {
                return out;
            }
        }
    }
    out
}

/// The kid index that disambiguates widgets of one checkbox or radio
/// group; plain fields use 0.
fn kid_index(kind: &FormFieldKind, field: &PdfFormField<'_>) -> u32 {
    match kind {
        FormFieldKind::CheckBox => field
            .as_checkbox_field()
            .map(|b| b.index_in_group())
            .unwrap_or(0),
        FormFieldKind::RadioButton => field
            .as_radio_button_field()
            .map(|r| r.index_in_group())
            .unwrap_or(0),
        _ => 0,
    }
}

/// The selected value and the full option label list of a choice field.
fn choice_state(field: &PdfFormField<'_>) -> (Option<String>, Vec<String>) {
    let combo = field.as_combo_box_field();
    let list = field.as_list_box_field();
    let value = combo
        .and_then(|c| c.value())
        .or_else(|| list.and_then(|l| l.value()));
    let options_field = combo.map(|c| c.options()).or(list.map(|l| l.options()));
    let options = options_field
        .map(|opts| {
            (0..opts.len())
                .filter_map(|i| opts.get(i).ok().and_then(|o| o.label().cloned()))
                .collect()
        })
        .unwrap_or_default();
    (value, options)
}

/// Detect probable blank form slots on a flat page (#446): path objects
/// whose bounds are a wide, thin horizontal rule — the underline a flat
/// form draws for each blank — become an editable overlay box sitting on
/// the rule. A pure heuristic, honestly documented: it finds ruled blanks,
/// not every conceivable flat form layout. Returns normalized rects,
/// capped at [`MAX_FORM_OVERLAYS_PER_PAGE`].
pub(super) fn detect_blank_overlays_in_worker(
    doc: &PdfDocument<'_>,
    page_index: u32,
) -> Result<Vec<omni_core::pdf_forms::FormFieldOverlay>, String> {
    let idx = u16::try_from(page_index).map_err(|_| "Page index out of bounds".to_owned())?;
    let page = doc
        .pages()
        .get(idx)
        .map_err(|_| "Cannot open the page".to_owned())?;
    let quarters = rotation_quarters(page.rotation().map_err(|_| "Invalid page rotation")?);
    let visible = markup::visible_box(&page)?;
    // The rendered page's height in points (rotation applied).
    let page_height = f64::from(page.height().value);
    let mut out = Vec::new();
    for object in page.objects().iter() {
        // Object bounds arrive as quad points; the quad's frame is the
        // rule's rectangle.
        let Ok(quad) = object.bounds() else {
            continue;
        };
        let (l, b, r, t) = (
            f64::from(quad.left().value),
            f64::from(quad.bottom().value),
            f64::from(quad.right().value),
            f64::from(quad.top().value),
        );
        // Bounds are unrotated page points; turn the rule first and judge
        // it as it reads on screen.
        let Some((x, y, w, h)) = pdf_forms::form_rect_normalized(
            (l, b, r.max(l + 0.01), t.max(b + 0.01)),
            visible,
            quarters,
        ) else {
            continue;
        };
        // A rule: at least 4% of the page wide and at most ~4pt thick.
        if w < 0.04 || f64::from(h) * page_height > 4.0 {
            continue;
        }
        // The blank sits just above the rule.
        let box_height = OVERLAY_HEIGHT_FRACTION;
        let bottom = f64::from(y + h);
        let y = (bottom - box_height).clamp(0.0, 1.0 - box_height);
        let x = f64::from(x).clamp(0.0, 1.0);
        let w = f64::from(w).min(1.0 - x);
        let Some(overlay) = omni_core::pdf_forms::FormFieldOverlay::new((x, y, w, box_height))
        else {
            continue;
        };
        // Skip rules that duplicate an overlay already planned (table
        // rules stack tightly).
        let duplicate = out
            .iter()
            .any(|existing: &omni_core::pdf_forms::FormFieldOverlay| {
                let (ex, ey, _, _) = existing.rect;
                let (x, y, _, _) = overlay.rect;
                (ex - x).abs() < 0.01 && (ey - y).abs() < 0.012
            });
        if !duplicate {
            out.push(overlay);
        }
        if out.len() >= MAX_FORM_OVERLAYS_PER_PAGE {
            break;
        }
    }
    Ok(out)
}

// --- Viewer-side form layer (#446): pressing, editing, tabbing, detecting ---

/// How long a deferred save or export waits for queued form writes.
const FORM_WAIT_STEP: std::time::Duration = std::time::Duration::from_millis(5);

impl PdfView {
    /// Why forms cannot be filled right now, if they cannot.
    pub(super) fn form_fill_blocker(&self) -> Option<String> {
        if self.error.is_some() || !self.probed {
            return Some("Open a readable PDF before filling forms".to_owned());
        }
        if self.info.protected {
            return Some(
                "Locked PDF · form filling is disabled for permission-restricted documents"
                    .to_owned(),
            );
        }
        if read_only_source(&self.path) {
            return Some(
                "Illustrator files and localized bundles are read only · form filling is disabled"
                    .to_owned(),
            );
        }
        None
    }

    /// Whether an inline editor (widget or flat-form overlay) is open.
    pub(super) fn form_editor_open(&self) -> bool {
        self.form_editing.is_some() || self.form_overlay_editing.is_some()
    }

    /// Whether form input has not yet reached the document.
    pub(super) fn form_busy(&self) -> bool {
        self.form_editor_open()
            || self.shape_text_editing.is_some()
            || !self.form_queue.is_empty()
            || self.form_writing
    }

    /// The stored text of whatever the open editor is editing.
    fn form_editor_original(&self) -> Option<String> {
        if let Some(index) = self.form_editing {
            let field = self.form_fields.get(index)?;
            return Some(field.value.clone().unwrap_or_default());
        }
        let (page, index) = self.form_overlay_editing?;
        let entry = self.session.pages().get(page as usize)?;
        Some(entry.form_overlays.get(index)?.text.clone())
    }

    /// Typed-but-uncommitted text is unsaved content: it dirties the tab
    /// (and promotes a preview tab) before the first commit.
    pub(super) fn form_draft_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let draft = self
            .form_editor_original()
            .is_some_and(|original| self.form_input.read(cx).value().as_ref() != original);
        if draft
            && !self.is_dirty()
            && let Some(run) = self.shell.workspace_run.clone()
        {
            run(Command::PromoteTab(self.tab_id), window, cx);
        }
        self.form_draft = draft;
        cx.notify();
    }

    fn close_form_editor(&mut self, cx: &mut Context<Self>) {
        self.form_editing = None;
        self.form_overlay_editing = None;
        self.form_draft = false;
        cx.notify();
    }

    /// Commit the open editor, if any. Text the form cannot hold keeps the
    /// editor open with the reason, and returns `false`.
    pub(super) fn commit_form_editor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        // An open text box (#443) commits wherever a form field would.
        if !self.commit_shape_text(window, cx) {
            return false;
        }
        if !self.form_editor_open() {
            return true;
        }
        let text = self.form_input.read(cx).value().to_string();
        if let Err(reason) = omni_core::pdf_form_write::require_encodable(&text) {
            self.edit_status = Some(reason);
            cx.notify();
            return false;
        }
        let widget = self.form_editing;
        let overlay = self.form_overlay_editing;
        self.close_form_editor(cx);
        if let Some(index) = widget {
            self.set_form_value(index, FormFieldValue::Text(text), window, cx);
        } else if let Some((page, index)) = overlay {
            self.queue_form_op(
                PdfEditOp::SetFormOverlayText {
                    page: page as usize,
                    index,
                    text,
                },
                window,
                cx,
            );
        }
        true
    }

    /// The form field under a normalized page point, topmost-first.
    pub(super) fn form_field_at(&self, page: u32, x: f32, y: f32) -> Option<usize> {
        self.form_fields.iter().rposition(|field| {
            let (fx, fy, fw, fh) = field.rect;
            let pad = 0.002;
            field.page == page
                && x >= fx - pad
                && x <= fx + fw + pad
                && y >= fy - pad
                && y <= fy + fh + pad
        })
    }

    /// The flat-form overlay under a normalized page point.
    pub(super) fn form_overlay_at(&self, page: u32, x: f32, y: f32) -> Option<usize> {
        let (x, y) = (f64::from(x), f64::from(y));
        self.session
            .pages()
            .get(page as usize)?
            .form_overlays
            .iter()
            .rposition(|overlay| {
                let (fx, fy, fw, fh) = overlay.rect;
                x >= fx && x <= fx + fw && y >= fy && y <= fy + fh
            })
    }

    /// A plain canvas press over the form layer. Returns `true` when the
    /// press was consumed so the text selection never starts; a press
    /// anywhere else commits the open editor and drops form focus.
    pub(super) fn form_press(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.crop.is_some() || self.draw_tool.is_some() || self.redact_tool {
            return false;
        }
        if let Some((page, x, y)) = self.pdf_page_point(position, false) {
            let page = page as u32;
            if let Some(index) = self.form_field_at(page, x, y) {
                self.begin_form_interaction(index, window, cx);
                // The press must not take focus back from the editor.
                window.prevent_default();
                return true;
            }
            if let Some(index) = self.form_overlay_at(page, x, y) {
                self.begin_overlay_edit(page, index, window, cx);
                window.prevent_default();
                return true;
            }
        }
        if self.commit_form_editor(window, cx) {
            self.form_choice = None;
            self.form_last_overlay = None;
            self.form_focus.clear();
        }
        false
    }

    /// Start interacting with one field: text fields open the inline
    /// editor, buttons toggle, choices open the option menu.
    pub(super) fn begin_form_interaction(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(reason) = self.form_fill_blocker() {
            self.edit_status = Some(reason);
            cx.notify();
            return;
        }
        if self.form_editing == Some(index) || !self.commit_form_editor(window, cx) {
            return;
        }
        let Some(field) = self.form_fields.get(index) else {
            return;
        };
        if !field.editable() {
            self.edit_status = Some("This form field is read-only".to_owned());
            cx.notify();
            return;
        }
        let (kind, checked) = (field.kind, field.is_checked);
        self.form_focus.focus(index);
        self.form_choice = None;
        if kind == FormFieldKind::Text {
            self.begin_form_edit(index, window, cx);
            return;
        }
        window.focus(&self.shell.focus, cx);
        match kind {
            FormFieldKind::CheckBox => {
                self.set_form_value(index, FormFieldValue::Checked(!checked), window, cx);
            }
            // A chosen radio button stays chosen.
            FormFieldKind::RadioButton => {
                self.set_form_value(index, FormFieldValue::Checked(true), window, cx);
            }
            _ => self.form_choice = Some(index),
        }
        cx.notify();
    }

    /// Open the inline text editor over field `index`.
    pub(super) fn begin_form_edit(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(field) = self.form_fields.get(index) else {
            return;
        };
        let value = field.value.clone().unwrap_or_default();
        if self.autofill_pending_consent(field, cx) {
            self.ask_autofill_consent(window, cx);
        }
        self.form_editing = Some(index);
        self.form_input.update(cx, |input, cx| {
            input.set_text(&value, window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    /// Write one field value: the view shows it at once, the document and
    /// the undo history follow through the queue.
    pub(super) fn set_form_value(
        &mut self,
        index: usize,
        value: FormFieldValue,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(reason) = self.form_fill_blocker() {
            self.edit_status = Some(reason);
            cx.notify();
            return;
        }
        let Some(field) = self.form_fields.get(index) else {
            return;
        };
        if !value.is_valid_for(field) {
            self.edit_status = Some(format!(
                "That value does not fit the {} \"{}\"",
                field.kind.label(),
                field.name
            ));
            cx.notify();
            return;
        }
        let unchanged = match &value {
            FormFieldValue::Text(text) => field.value.as_deref().unwrap_or_default() == text,
            FormFieldValue::Checked(checked) => field.is_checked == *checked,
            FormFieldValue::Selection(label) => field.value == *label,
        };
        if unchanged {
            return;
        }
        let (page, key, name) = (field.page as usize, field.key.clone(), field.name.clone());
        match &value {
            FormFieldValue::Text(text) => {
                self.form_fields[index].value = Some(text.clone()).filter(|t| !t.is_empty());
            }
            FormFieldValue::Selection(label) => self.form_fields[index].value = label.clone(),
            FormFieldValue::Checked(checked) => {
                if self.form_fields[index].kind == FormFieldKind::RadioButton {
                    for other in self.form_fields.iter_mut().filter(|f| f.name == name) {
                        other.is_checked = false;
                    }
                }
                self.form_fields[index].is_checked = *checked;
            }
        }
        // An extraction already in flight predates this write.
        self.form_extraction += 1;
        self.queue_form_op(PdfEditOp::SetFormField { page, key, value }, window, cx);
    }

    pub(super) fn queue_form_op(
        &mut self,
        op: PdfEditOp,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.form_queue.push_back(op);
        self.drain_form_queue(window, cx);
    }

    /// Start the next queued form write once the worker is free, so quick
    /// input never loses a value to "Page edit in progress".
    pub(super) fn drain_form_queue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        while !self.page_mutation {
            let Some(op) = self.form_queue.pop_front() else {
                self.form_writing = false;
                return;
            };
            self.form_writing = true;
            match op {
                PdfEditOp::SetFormField {
                    ref key, ref value, ..
                } => {
                    let mutation = PageMutation::SetFormField {
                        key: key.clone(),
                        value: value.clone(),
                    };
                    self.apply_page_op(op, mutation, false, window, cx);
                }
                op => self.apply_baked_markup_op(op, window, cx),
            }
        }
    }

    /// A failed write: drop what was queued behind it and show the truth.
    pub(super) fn abandon_form_writes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.form_queue.clear();
        self.form_writing = false;
        self.refresh_form_fields(window, cx);
    }

    /// Run `then` once every pending form write has reached the worker.
    pub(super) fn after_form_writes<R: 'static>(
        &mut self,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) -> R + 'static,
    ) -> gpui::Task<Result<R, String>> {
        let handle = self.window_handle;
        cx.spawn(async move |weak, cx| {
            let gone = |_| "The PDF tab closed".to_owned();
            let committed = handle
                .update(cx, |_, window, cx| {
                    weak.update(cx, |this, cx| this.commit_form_editor(window, cx))
                })
                .map_err(gone)?
                .map_err(gone)?;
            if !committed {
                return Err("Fix the open form field first".to_owned());
            }
            while weak
                .update(cx, |this, _| {
                    !this.form_queue.is_empty() || this.page_mutation
                })
                .map_err(gone)?
            {
                cx.background_executor().timer(FORM_WAIT_STEP).await;
            }
            handle
                .update(cx, |_, window, cx| {
                    weak.update(cx, |this, cx| then(this, window, cx))
                })
                .map_err(gone)?
                .map_err(gone)
        })
    }

    /// Tab / Shift-Tab: commit the open editor, then move focus along the
    /// document's fields (or the flat-form overlays).
    pub(super) fn form_tab(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let overlay = self.form_overlay_editing;
        if !self.commit_form_editor(window, cx) {
            return;
        }
        self.form_choice = None;
        if overlay.is_some() || self.form_focus.order.is_empty() {
            self.overlay_tab(overlay, step, window, cx);
            return;
        }
        let Some(index) = self.form_focus.step(step) else {
            return;
        };
        let Some(field) = self.form_fields.get(index) else {
            return;
        };
        let (page, kind) = (field.page, field.kind);
        if page != self.current_page {
            self.jump(page, ScrollStrategy::Top);
        }
        if kind == FormFieldKind::Text && self.form_fill_blocker().is_none() {
            self.begin_form_edit(index, window, cx);
        } else {
            window.focus(&self.shell.focus, cx);
        }
        cx.notify();
    }

    fn overlay_tab(
        &mut self,
        from: Option<(u32, usize)>,
        step: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let all: Vec<(u32, usize)> = self
            .session
            .pages()
            .iter()
            .enumerate()
            .flat_map(|(page, entry)| {
                (0..entry.form_overlays.len()).map(move |index| (page as u32, index))
            })
            .collect();
        if all.is_empty() {
            return;
        }
        let len = all.len() as isize;
        let at = match from.and_then(|from| all.iter().position(|&o| o == from)) {
            Some(at) => (at as isize + step).rem_euclid(len),
            None if step >= 0 => 0,
            None => len - 1,
        };
        let (page, index) = all[at as usize];
        if page != self.current_page {
            self.jump(page, ScrollStrategy::Top);
        }
        self.begin_overlay_edit(page, index, window, cx);
    }

    /// Space / Enter on the focused field: toggle buttons, open choices,
    /// reopen a text editor.
    pub(super) fn activate_focused_form_field(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(index) = self.form_focus.cursor
            && !self.form_editor_open()
        {
            self.begin_form_interaction(index, window, cx);
        }
    }

    /// Arrow keys on a focused dropdown or list step its selection.
    pub(super) fn step_form_choice(
        &mut self,
        step: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(field) = self.form_focus.current(&self.form_fields) else {
            return;
        };
        if !matches!(field.kind, FormFieldKind::ComboBox | FormFieldKind::ListBox)
            || field.options.is_empty()
        {
            return;
        }
        let last = field.options.len() as isize - 1;
        let at = field
            .value
            .as_ref()
            .and_then(|value| field.options.iter().position(|o| o == value));
        let next = at.map_or(0, |at| (at as isize + step).clamp(0, last));
        let label = field.options[next as usize].clone();
        if let Some(index) = self.form_focus.cursor {
            self.set_form_value(index, FormFieldValue::Selection(Some(label)), window, cx);
        }
    }

    /// Escape: close the editor or menu without writing; with neither
    /// open, leave form focus.
    pub(super) fn cancel_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.form_editor_open() || self.form_choice.is_some() {
            self.close_form_editor(cx);
            self.form_choice = None;
        } else {
            self.form_focus.clear();
        }
        window.focus(&self.shell.focus, cx);
        cx.notify();
    }

    /// Edit one flat-form overlay: opens the shared text editor over it.
    pub(super) fn begin_overlay_edit(
        &mut self,
        page: u32,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(reason) = self.form_fill_blocker() {
            self.edit_status = Some(reason);
            cx.notify();
            return;
        }
        if self.form_overlay_editing == Some((page, index)) || !self.commit_form_editor(window, cx)
        {
            return;
        }
        let Some(overlay) = self
            .session
            .pages()
            .get(page as usize)
            .and_then(|entry| entry.form_overlays.get(index))
        else {
            return;
        };
        let text = overlay.text.clone();
        self.form_choice = None;
        self.form_focus.clear();
        self.form_overlay_editing = Some((page, index));
        self.form_last_overlay = Some((page, index));
        self.form_input.update(cx, |input, cx| {
            input.set_text(&text, window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    /// Delete the flat-form overlay being edited.
    pub(super) fn delete_form_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.form_overlay_editing.or(self.form_last_overlay);
        let Some((page, index)) = target else {
            return;
        };
        self.form_last_overlay = None;
        self.close_form_editor(cx);
        window.focus(&self.shell.focus, cx);
        self.queue_form_op(
            PdfEditOp::DeleteFormOverlay {
                page: page as usize,
                index,
            },
            window,
            cx,
        );
    }

    /// Detect Form Fields: the worker scans every page for ruled blanks and
    /// the overlays land in the session, one undoable op per page.
    pub(super) fn detect_form_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let refusal = self.form_fill_blocker().or_else(|| {
            (!self.form_fields.is_empty())
                .then(|| "This PDF already has fillable form fields".to_owned())
        });
        if let Some(reason) = refusal {
            self.edit_status = Some(reason);
            cx.notify();
            return;
        }
        let Some(doc) = self.doc.as_ref() else {
            return;
        };
        let doc_id = doc.id;
        let (tx, rx) = oneshot::channel();
        let sent = doc
            .worker
            .tx
            .send(WorkerReq::DetectFormBlanks { doc_id, reply: tx })
            .is_ok();
        let generation = self.shell.watch.generation();
        cx.spawn_in(window, async move |weak, cx| {
            let result = if sent {
                rx.await
                    .unwrap_or_else(|_| Err("PDF worker unavailable".into()))
            } else {
                Err("PDF engine unavailable".into())
            };
            let _ = weak.update_in(cx, |this, window, cx| {
                if !this.shell.watch.fresh(generation) {
                    return;
                }
                match result {
                    Ok(plan) if !plan.is_empty() => {
                        for (page, overlays) in plan {
                            this.queue_form_op(
                                PdfEditOp::AddFormOverlays {
                                    page: page as usize,
                                    overlays,
                                },
                                window,
                                cx,
                            );
                        }
                    }
                    Ok(_) => {
                        this.edit_status =
                            Some("No ruled blanks were detected on any page".to_owned());
                    }
                    Err(reason) => this.edit_status = Some(reason),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Extract the document's AcroForm widgets; only the newest request's
    /// answer lands, and focus and the open editor follow their field.
    pub(super) fn refresh_form_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(doc) = self.doc.as_ref() else {
            return;
        };
        let doc_id = doc.id;
        let expected_gen = self.active_raster_gen.load(Ordering::Relaxed);
        let active_gen = self.active_raster_gen.clone();
        let (tx, rx) = oneshot::channel();
        if doc
            .worker
            .tx
            .send(WorkerReq::ExtractFormFields {
                doc_id,
                expected_gen,
                active_gen,
                reply: tx,
            })
            .is_err()
        {
            return;
        }
        self.form_extraction += 1;
        let request = self.form_extraction;
        cx.spawn_in(window, async move |weak, cx| {
            let Ok(Some(fields)) = rx.await else {
                return;
            };
            let _ = weak.update(cx, |this, cx| {
                if this.form_extraction == request {
                    this.adopt_form_fields(fields);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn adopt_form_fields(&mut self, fields: Vec<omni_core::pdf_forms::FormField>) {
        let key =
            |index: Option<usize>| index.and_then(|i| self.form_fields.get(i)).map(|f| &f.key);
        let find = |key: Option<&String>| fields.iter().position(|f| Some(&f.key) == key);
        let focused = find(key(self.form_focus.cursor));
        let editing = find(key(self.form_editing));
        let choice = find(key(self.form_choice));
        self.form_focus = omni_core::pdf_forms::FormFieldFocus::beginning(&fields);
        self.form_focus.cursor = focused;
        self.form_editing = editing;
        self.form_choice = choice;
        self.form_fields = fields;
    }

    // --- Opt-in local Contacts AutoFill (#446) ---

    /// Whether the consent question still needs asking for this field.
    pub(super) fn autofill_pending_consent(
        &self,
        field: &omni_core::pdf_forms::FormField,
        cx: &App,
    ) -> bool {
        self.autofill_setting_enabled(cx)
            && !self.autofill_consent_asked
            && omni_core::pdf_forms::classify_field_name(&field.name).is_some()
    }

    /// The Settings toggle (default off).
    pub(super) fn autofill_setting_enabled(&self, cx: &App) -> bool {
        cx.try_global::<crate::Preferences>()
            .is_some_and(|prefs| prefs.0.pdf_contacts_autofill)
    }

    /// Ask before anything reads Contacts.
    fn ask_autofill_consent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.autofill_consent_asked = true;
        let answer = window.prompt(
            gpui::PromptLevel::Info,
            "Fill forms from your Contacts card?",
            Some(
                "Omni Pane can suggest your name, email, phone and address from your own card in \
                 this Mac's Contacts while you fill PDF form fields. The data stays on this Mac — \
                 it is never sent anywhere or logged.",
            ),
            &["Allow", "Not now"],
            cx,
        );
        cx.spawn(async move |weak, cx| {
            if let Ok(0) = answer.await {
                let _ = weak.update(cx, |this, cx| {
                    this.autofill_consent = true;
                    this.load_autofill_suggestions(cx);
                });
            }
        })
        .detach();
    }

    /// Read the user's card once, after consent; suggestions stay in memory.
    fn load_autofill_suggestions(&mut self, cx: &mut Context<Self>) {
        // Tests never touch the real Contacts store.
        if cfg!(test) || !autofill::can_request_authorization() {
            return;
        }
        let (tx, rx) = smol::channel::bounded(1);
        autofill::fetch_suggestions(tx);
        cx.spawn(async move |weak, cx| {
            if let Ok(Ok(suggestions)) = rx.recv().await {
                let _ = weak.update(cx, |this, cx| {
                    this.autofill_suggestions = suggestions;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// The AutoFill suggestions that apply to field `index`, after consent
    /// and only while the setting stays on.
    pub(super) fn autofill_candidates(&self, index: usize, cx: &App) -> Vec<String> {
        if !self.autofill_consent || !self.autofill_setting_enabled(cx) {
            return Vec::new();
        }
        let Some(field) = self.form_fields.get(index) else {
            return Vec::new();
        };
        omni_core::pdf_forms::suggestions_for_field(field, &self.autofill_suggestions)
            .into_iter()
            .map(|s| s.value.clone())
            .collect()
    }

    /// Accept one suggestion into the open field and commit it.
    pub(super) fn apply_autofill_suggestion(
        &mut self,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.form_editing.is_none() {
            return;
        }
        self.form_input
            .update(cx, |input, cx| input.set_text(&value, window, cx));
        if self.commit_form_editor(window, cx) {
            window.focus(&self.shell.focus, cx);
        }
    }
}

impl PdfView {
    /// What a field is called: its name in the document, with its place in
    /// the group where several share one.
    fn form_field_name(&self, index: usize) -> String {
        let field = &self.form_fields[index];
        let name = if field.name.is_empty() {
            field.kind.label()
        } else {
            &field.name
        };
        let group: Vec<_> = (self.form_fields.iter().enumerate())
            .filter(|(_, other)| other.name == field.name)
            .map(|(at, _)| at)
            .collect();
        match group.iter().position(|at| *at == index) {
            Some(at) if group.len() > 1 => format!("{name}, {} of {}", at + 1, group.len()),
            _ => name.to_owned(),
        }
    }

    /// The form layer for one page card: field outlines and the focus ring,
    /// overlay boxes, the open inline editor with its AutoFill chips, and
    /// the open choice menu. Values themselves come from the page raster.
    pub(super) fn form_layer(
        &mut self,
        page: u32,
        width: f64,
        height: f64,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let overlays = self.overlay_list(page as usize);
        if self.crop.is_some()
            || (overlays.is_empty() && !self.form_fields.iter().any(|f| f.page == page))
        {
            return None;
        }
        let place = |(x, y, w, h): (f64, f64, f64, f64)| {
            (
                (x * width).max(0.0) as f32,
                (y * height).max(0.0) as f32,
                (w * width).max(2.0) as f32,
                (h * height).max(2.0) as f32,
            )
        };
        let wide = |(x, y, w, h): (f32, f32, f32, f32)| {
            (f64::from(x), f64::from(y), f64::from(w), f64::from(h))
        };
        let mut layer = div().absolute().inset_0();
        for (index, field) in self.form_fields.iter().enumerate() {
            if field.page != page {
                continue;
            }
            let (x, y, w, h) = place(wide(field.rect));
            let focused = self.form_focus.cursor == Some(index);
            let editing = self.form_editor_open() || self.form_choice.is_some();
            let role = match field.kind {
                FormFieldKind::Text => Role::TextInput,
                FormFieldKind::CheckBox => Role::CheckBox,
                FormFieldKind::RadioButton => Role::RadioButton,
                FormFieldKind::ComboBox | FormFieldKind::ListBox => Role::ComboBox,
            };
            let view = cx.weak_entity();
            layer = layer.child(
                // The page is a picture, and its own press handler serves
                // the pointer; this is the field for a screen reader.
                div()
                    .id(("form-field", index))
                    .role(role)
                    .aria_label(self.form_field_name(index))
                    .map(|el| match field.kind {
                        FormFieldKind::CheckBox | FormFieldKind::RadioButton => {
                            el.aria_toggled(field.is_checked.into())
                        }
                        _ => el.aria_value(field.value.clone().unwrap_or_default()),
                    })
                    .when(focused && !editing, |el| el.aria_active_descendant())
                    .on_a11y_action(gpui::AccessibleAction::Click, move |_, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.begin_form_interaction(index, window, cx)
                        });
                    })
                    .absolute()
                    .left(px(x))
                    .top(px(y))
                    .w(px(w))
                    .h(px(h))
                    .border_1()
                    .border_color(gpui::rgba(0x93a4bc40))
                    .when(focused, |el| {
                        el.border_2()
                            .border_color(gpui::rgba(0x3b82f6cc))
                            .bg(gpui::rgba(0x3b82f610))
                    })
                    .a11y_disabled(field.read_only),
            );
        }
        for overlay in &overlays {
            let (x, y, w, h) = place(overlay.rect);
            layer = layer.child(
                div()
                    .absolute()
                    .left(px(x))
                    .top(px(y))
                    .w(px(w))
                    .h(px(h))
                    .border_1()
                    .border_color(gpui::rgba(0x3b82f655)),
            );
        }

        // The one shared input mounts over whatever is being edited, only
        // in that page's card.
        let editor_rect = match (self.form_editing, self.form_overlay_editing) {
            (Some(index), _) => self
                .form_fields
                .get(index)
                .filter(|field| field.page == page)
                .map(|field| wide(field.rect)),
            (None, Some((on, index))) if on == page => overlays.get(index).map(|o| o.rect),
            _ => None,
        };
        if let Some(rect) = editor_rect {
            let (x, y, w, h) = place(rect);
            let (w, h) = (w.max(60.0), h.max(24.0));
            layer = layer.child(
                div()
                    .absolute()
                    .left(px(x - 2.))
                    .top(px(y - 2.))
                    .w(px(w + 4.))
                    .h(px(h + 4.))
                    .bg(gpui::white())
                    .border_2()
                    .border_color(gpui::rgba(0x3b82f6ff))
                    .shadow_sm()
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .key_context(crate::command_registry::KEY_CTX_PDF_FORM_EDIT)
                    .child(
                        Input::new(&self.form_input)
                            .aria_label(self.form_editing.map_or_else(
                                || "Form field".into(),
                                |index| self.form_field_name(index),
                            ))
                            .small(),
                    ),
            );
            let candidates = self
                .form_editing
                .map(|index| self.autofill_candidates(index, cx))
                .unwrap_or_default();
            if !candidates.is_empty() {
                let mut chips = div()
                    .absolute()
                    .left(px(x))
                    .top(px(y + h + 4.))
                    .flex()
                    .gap_1()
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        // Keep the editor focused until the click lands.
                        window.prevent_default();
                        cx.stop_propagation();
                    });
                for (at, value) in candidates.into_iter().take(4).enumerate() {
                    chips = chips.child(
                        div()
                            .id(("form-autofill-chip", at))
                            .role(Role::Button)
                            .aria_label(value.clone())
                            .px(px(6.))
                            .py(px(2.))
                            .rounded(px(4.))
                            .text_xs()
                            .bg(gpui::white())
                            .border_1()
                            .border_color(gpui::rgba(0x3b82f688))
                            .cursor_pointer()
                            .child(SharedString::from(value.clone()))
                            .on_press(cx.listener(move |this, _, window, cx| {
                                this.apply_autofill_suggestion(value.clone(), window, cx);
                            })),
                    );
                }
                layer = layer.child(chips);
            }
        }

        if let Some(index) = self.form_choice
            && let Some(field) = self.form_fields.get(index)
            && field.page == page
        {
            let (x, y, w, h) = place(wide(field.rect));
            let mut menu = div()
                .absolute()
                .left(px(x))
                .top(px(y + h + 2.))
                .w(px(w.max(140.)))
                .bg(gpui::white())
                .text_color(gpui::black())
                .border_1()
                .border_color(gpui::rgba(0x94a3b8aa))
                .rounded(px(4.))
                .shadow_md()
                .py(px(2.))
                .occlude()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
            let options = field
                .options
                .iter()
                .map(|option| Some(option.clone()))
                .chain([None]);
            for (at, option) in options.enumerate() {
                let chosen = field.value == option;
                let label = option.clone().unwrap_or_else(|| "(none)".to_owned());
                menu = menu.child(
                    div()
                        .id(("form-choice-row", at))
                        .role(Role::ListBoxOption)
                        .aria_label(label.clone())
                        .aria_selected(chosen)
                        .aria_position_in_set(at + 1)
                        .aria_size_of_set(field.options.len() + 1)
                        .px(px(8.))
                        .py(px(3.))
                        .text_sm()
                        .cursor_pointer()
                        .when(chosen, |el| el.bg(gpui::rgba(0x3b82f633)))
                        .hover(|el| el.bg(gpui::rgba(0x94a3b833)))
                        .child(SharedString::from(label))
                        .on_press(cx.listener(move |this, _, window, cx| {
                            if let Some(index) = this.form_choice.take() {
                                let value = FormFieldValue::Selection(option.clone());
                                this.set_form_value(index, value, window, cx);
                            }
                            cx.notify();
                        })),
                );
            }
            layer = layer.child(menu);
        }

        Some(layer.into_any_element())
    }
}
