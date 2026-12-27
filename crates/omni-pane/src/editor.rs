mod watch;
// Targeted imports (replacing the crate-root glob).
use super::{TabView, Workspace, home};
use crate::tab_capabilities::{Activity, TabCapabilities, TabEdits, ViewerVerbs};
use crate::tab_view::ErrorTab;
use crate::text_input::{
    DEFAULT_INDENT, PendingScroll, SetText as _, editor_state, fit_tabs, restore_position,
};
use gpui::{
    App, AppContext, Context, Entity, EntityInputHandler, PromptLevel, Task, Window, point, px,
};
use gpui_component::input::{EditorState, InputEvent};
use omni_core::buffers::Buffer;
use omni_core::tab_footer::{TabFooterInfo, TabSummary};
use omni_core::{EditorView, Id, Resource, Tab};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Single path-derived language accessor in `omni-pane`, wrapping
/// `omni_core::languages::current_language`.
pub(super) fn language_for_path(path: Option<&Path>) -> std::borrow::Cow<'static, str> {
    omni_core::languages::current_language(path)
}

impl TabCapabilities for gpui::Entity<EditorState> {
    fn edits(&self) -> Option<&dyn TabEdits> {
        None
    }

    fn offers(&self, _: &crate::commands::Command, _: &gpui::App) -> bool {
        true
    }

    fn activity(&self, _: &gpui::App) -> Activity {
        Activity::Idle
    }

    fn is_oversized(&self) -> bool {
        false
    }

    fn summary(&self, path: Option<&std::path::Path>, cx: &gpui::App) -> TabSummary {
        TabSummary::Editor {
            language: language_for_path(path).into_owned(),
            metrics: omni_core::tab_footer::TextMetrics::from_text(self.read(cx).value().as_ref()),
        }
    }

    fn inspector_metadata(&self, _: &gpui::App) -> Vec<(String, String)> {
        Vec::new()
    }

    fn footer_detail(
        &self,
        _: &TabSummary,
        _: &mut TabFooterInfo,
        _: &gpui::App,
    ) -> Option<String> {
        None
    }

    fn viewer(&self) -> Option<&dyn ViewerVerbs> {
        None
    }

    fn live_resource(&self, _: &gpui::App) -> Option<omni_core::Resource> {
        None
    }

    fn live_title(&self, _: &gpui::App) -> Option<String> {
        None
    }

    fn set_path(&self, _: std::path::PathBuf, _: &mut gpui::Window, _: &mut gpui::App) {}

    fn toolbar(&self, _: &gpui::App) -> Option<crate::toolbar::ToolbarLive> {
        None
    }

    fn focus_target(&self, cx: &gpui::App) -> Option<gpui::FocusHandle> {
        Some(gpui::Focusable::focus_handle(self, cx))
    }

    fn element(&self) -> gpui::AnyElement {
        use gpui::IntoElement as _;
        gpui_component::input::Editor::new(self)
            .h(gpui::relative(1.))
            .appearance(false)
            .bordered(false)
            .into_any_element()
    }
}

/// One attempt to write an editor's document to disk.
struct EditorSave {
    tab: Id,
    doc: Id,
    path: PathBuf,
    /// Close the tab once the text is written.
    close: bool,
    agreed: Agreed,
    /// The user agreed to overwrite a read-only file.
    read_only: bool,
}

/// What on disk the save may replace.
enum Agreed {
    /// The version the document was read from or last saved as.
    Baseline,
    /// The version the user was told about and chose to replace.
    Version(Vec<u8>),
    Anything,
}

impl Workspace {
    /// The editor language id for the document's current path: the single
    /// path-derived derivation in the codebase, reading omni-core's
    /// accessor (path-less scratch documents resolve to plain text).
    pub(super) fn editor_language(&self, doc: Id) -> String {
        self.doc_path(doc)
            .map(|p| language_for_path(Some(p)).into_owned())
            .unwrap_or_else(|| "text".to_owned())
    }

    /// The document's current buffer text, when a live buffer exists.
    pub(super) fn editor_text(&self, doc: Id) -> Option<String> {
        self.buffers.text(doc).map(str::to_owned)
    }

    /// Whether the document's live buffer holds unsaved edits.
    pub(super) fn buffer_is_dirty(&self, doc: Id) -> bool {
        self.buffers.is_dirty(doc)
    }

    /// Stage a replacement for a document without a live buffer: the
    /// buffer holds the replaced text over the disk text as its saved
    /// baseline, so it is dirty until the user saves explicitly through
    /// the ordinary save path. A later view construction reuses this
    /// buffer instead of re-reading the file.
    pub(super) fn stage_replacement(&mut self, doc: Id, replaced: String, baseline: String) {
        self.buffers.stage_replacement(doc, replaced, baseline);
    }

    /// Whether the document's current path edits as Python: the accessor's
    /// id resolved through the table's Enter-intercepted flag. Derived live
    /// so Save As flips gating on live views without rebuilding them.
    pub(super) fn python_doc(&self, doc: Id) -> bool {
        omni_core::languages::language_by_id(&self.editor_language(doc))
            .is_some_and(|l| l.enter_intercepted)
    }

    fn doc_path(&self, doc: Id) -> Option<&std::path::Path> {
        self.state.doc(doc).and_then(|d| d.path.as_deref())
    }

    pub(super) fn editor(
        &mut self,
        tab: Id,
        doc: Id,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> TabView {
        if !self.buffers.contains(doc) {
            let document = &self.state.docs()[&doc];
            let mut missing = false;
            let (text, saved) = if let Some(recovery) = document.recovery.clone() {
                missing = document.path.as_ref().is_some_and(|path| !path.exists());
                recovery
            } else {
                let disk = match &document.path {
                    Some(path) => match omni_core::read_text(path) {
                        Ok(text) => text,
                        Err(error) => {
                            return TabView::Error(ErrorTab {
                                path: Some(path.clone()),
                                reason: format!("Cannot open {}: {error}", path.display()),
                                // Spec #776: retry re-materializes this tab
                                // from its resource, so a file that became
                                // readable opens here once it is.
                                retry: Arc::new({
                                    let weak = cx.weak_entity();
                                    move |w, cx| {
                                        let _ = weak.update(cx, |this, cx| {
                                            this.views.remove(&tab);
                                            this.ensure_visible(w, cx);
                                            this.changed(cx);
                                        });
                                    }
                                }),
                                run: crate::tab_view::command_callback(cx.weak_entity(), tab),
                            });
                        }
                    },
                    None => String::new(),
                };
                (disk.clone(), disk)
            };
            let mut buffer = Buffer::new(text, saved, document.path.is_none());
            buffer.set_file_missing(missing);
            self.buffers.insert(doc, buffer);
            self.watch_document(doc, w, cx);
        }
        let text = self.buffers.text(doc).unwrap_or_default().to_owned();
        let language = self.editor_language(doc);
        let settings = self.settings.clone();
        let python =
            omni_core::languages::language_by_id(&language).is_some_and(|l| l.enter_intercepted);
        // Python indent levels are four spaces. A language change keeps the
        // indent this view was built with.
        let indent = if python { 4 } else { DEFAULT_INDENT };
        self.editor_indents.insert(tab, indent);
        let wrapped = self.tab_wrapped(tab);
        let input = cx.new(|cx| {
            // The language application itself (highlighter + provider) goes
            // through apply_language below.
            let mut input = editor_state(language.clone(), w, cx)
                // #502: the app find bar replaces the component's panel.
                .searchable(false)
                .line_number(settings.line_numbers)
                // #733: wrapping is per-tab runtime state, on by default.
                .soft_wrap(wrapped);
            input.set_text(text, w, cx);
            fit_tabs(&mut input, indent, cx);
            input
        });
        // The one apply function makes the fresh view consistent with the
        // language, exactly as Save As will later.
        apply_language(&input, &language, cx);
        if let Some(view) = self.state.doc(doc).and_then(|d| d.view) {
            input.update(cx, |input, cx| {
                restore_view(input, view.clamped(&input.value()), cx);
            });
            self.editor_positions.insert(
                tab,
                EditorPosition::Restoring(PendingScroll::new(view.scroll_x, view.scroll_y)),
            );
        }
        input.update(cx, step_over_mark);
        // Cursor and selection changes do not emit InputEvent::Change.
        cx.observe(&input, |_, input, cx| {
            input.update(cx, step_over_mark);
            cx.notify();
        })
        .detach();
        cx.subscribe_in(&input, w, move |this, source, event: &InputEvent, w, cx| {
            // Re-derive Python-ness from the document's current path so Save
            // As refreshes gating on live views without rebuilding them.
            let python = this.python_doc(doc);
            if python && matches!(event, InputEvent::PressEnter { .. }) {
                // The component can emit PressEnter while its own update is
                // still on the stack (an open completion menu accepts on
                // Enter). The token makes inline re-entry into this input
                // state unrepresentable: only this arm can mint one, and
                // the adjustment consumes it on the effect cycle.
                EnterToken::from_enter(&source).settle_on_effects(w, cx);
                return;
            }
            if !matches!(event, InputEvent::Change) {
                return;
            }
            source.update(cx, |input, cx| fit_tabs(input, indent, cx));
            let text = this.keep_file_encoding(doc, source, w, cx);
            if !this.buffers.apply_edit(doc, text.clone()) {
                return;
            }
            this.state.promote_preview(tab);
            // The typing view already carries the text: sync every other
            // open view of the document.
            let others: Vec<_> = this
                .editor_views_of(doc)
                .into_iter()
                .filter(|view| view.entity_id() != source.entity_id())
                .collect();
            set_editor_values(others, &text, w, cx);
            this.changed(cx);
        })
        .detach();
        TabView::Editor(input)
    }

    /// The view's text after an edit, corrected in the view first where the
    /// edit broke the file's CRLF line ends or byte order mark. The buffer
    /// then takes the corrected text as the one edit.
    fn keep_file_encoding(
        &self,
        doc: Id,
        source: &Entity<EditorState>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> String {
        let text = source.read(cx).value().to_string();
        let Some(old) = self.buffers.text(doc) else {
            return text;
        };
        source.update(cx, |input, cx| {
            // Touching the text would end an input method's composition.
            if input.marked_text_range(w, cx).is_some() {
                return text;
            }
            let selection = input.selected_range();
            let Some((fixed, selection)) = omni_core::buffers::keep_encoding(old, &text, selection)
            else {
                return text;
            };
            let (at, removed, inserted) = omni_core::buffers::changed_span(&text, &fixed);
            let start = text[..at].encode_utf16().count();
            let end = start + text[at..at + removed].encode_utf16().count();
            input.replace_text_in_range(Some(start..end), &fixed[at..at + inserted], w, cx);
            input.set_selected_range(selection, cx);
            fixed
        })
    }

    /// Replace a document's buffer text as ONE logical edit: a single undo
    /// entry (one undo reverts the whole rewrite), redo cleared, all editor
    /// views for the document synced through the same set_editor_values path
    /// the edit/reload flow uses (cursor preservation included), and recovery
    /// captured by `changed` from the buffer. Other views' Change handlers
    /// see the already-updated buffer text and no-op, so nothing stacks.
    /// Returns false when the document has no live buffer or is unchanged.
    pub(super) fn rewrite_editor_buffer(
        &mut self,
        doc: Id,
        text: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.buffers.apply_rewrite(doc, text.clone()) {
            return false;
        }
        self.state.promote_document(doc);
        let views = self.editor_views_of(doc);
        set_editor_values(views, &text, w, cx);
        self.changed(cx);
        true
    }

    pub(super) fn editor_history(&mut self, redo: bool, w: &mut Window, cx: &mut Context<Self>) {
        let tab = self.state.current();
        let Some(Tab {
            resource: Resource::Editor(doc),
            ..
        }) = self.state.tab(tab)
        else {
            return;
        };
        let doc = *doc;
        let Some(before) = self.buffers.text(doc).map(str::to_owned) else {
            return;
        };
        let next = if redo {
            self.buffers.redo(doc)
        } else {
            self.buffers.undo(doc)
        };
        let Some(text) = next.map(str::to_owned) else {
            return;
        };
        let views = self.editor_views_of(doc);
        set_editor_values(views, &text, w, cx);
        // The caret follows the change in the editor that asked; other views
        // of the document stay where they were reading.
        if let Some(input) = self.views.get(&tab).and_then(TabView::as_editor) {
            let caret = omni_core::buffers::caret_after_change(&before, &text);
            let focused = w.focused(cx);
            input.update(cx, |input, cx| {
                input.set_selected_range(caret..caret, cx);
                // Also scrolls the caret into view, and takes focus.
                let position = input.cursor_position();
                input.set_cursor_position(position, w, cx);
            });
            if let Some(focused) = focused {
                w.focus(&focused, cx);
            }
        }
        self.changed(cx);
    }

    pub(super) fn dirty(&self, tab: Id, cx: &App) -> bool {
        let Some(entry) = self.state.tab(tab) else {
            return false;
        };
        let Resource::Editor(doc) = entry.resource else {
            // #460: an unsaved clipboard import is dirty from birth — the
            // strip dot, the close prompt and Save As all key off this
            // judgment before any viewer edit session exists.
            if self.is_import(tab) {
                return true;
            }
            return self.views.get(&tab).is_some_and(|v| v.is_dirty(cx));
        };
        self.buffers
            .get(doc)
            .map(Buffer::is_close_dirty)
            .unwrap_or_else(|| self.state.docs()[&doc].has_unsaved_recovery())
    }

    /// The task ends once the save, and any Save panel or question it led to,
    /// is over. Dropping it abandons the save, so detach it if not awaited.
    pub(super) fn save(
        &mut self,
        tab: Id,
        save_as: bool,
        close: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let Some(entry) = self.state.tab(tab) else {
            return Task::ready(());
        };
        // #460: an unsaved clipboard import has no user-owned path yet, so
        // every save — ⌘S, ⌘⇧S, or a close-prompt Save — is Save As: the
        // panel picks the destination, the tab is promoted to a normal
        // file-backed tab, and its ordinary save (if any edits are
        // recorded) runs against the promoted path.
        if self.is_import(tab) {
            self.save_import_as(tab, close, w, cx);
            return Task::ready(());
        }
        let doc = match entry.resource {
            Resource::Editor(doc) => doc,
            _ => {
                if !save_as && let Some(task) = self.views.get(&tab).and_then(|v| v.save_edits(cx))
                {
                    return cx.spawn_in(w, async move |weak, cx| {
                        let result = task.await;
                        let _ = weak.update_in(cx, |this, w, cx| match result {
                            Ok(()) => {
                                if close && this.state.tab(tab).is_some() && !this.dirty(tab, cx) {
                                    this.finish_close(tab, w, cx);
                                } else {
                                    this.changed(cx);
                                }
                            }
                            Err(error) => {
                                this.report_failure(error, cx);
                            }
                        });
                    });
                }
                return Task::ready(());
            }
        };
        let path = self.state.docs()[&doc].path.clone();
        if save_as || path.is_none() {
            let directory = path
                .as_ref()
                .and_then(|p| p.parent())
                .map(Path::to_owned)
                .unwrap_or_else(home);
            let answer = crate::file_dialog::new_path(
                cx,
                &directory,
                path.as_ref()
                    .and_then(|p| p.file_name())
                    .and_then(|s| s.to_str()),
            );
            cx.spawn_in(w, async move |weak, cx| {
                if let Ok(Ok(Some(path))) = answer.await {
                    let written = weak.update_in(cx, |this, w, cx| {
                        // Saving under its own name replaces the version the
                        // document knows. For any other, the panel asked.
                        let own = this.doc_path(doc).filter(|own| {
                            *own == path
                                || omni_core::file_ops::canonical(&own).is_ok_and(|own| {
                                    omni_core::file_ops::canonical(&path).is_ok_and(|p| p == own)
                                })
                        });
                        let (path, agreed) = match own {
                            Some(own) => (own.to_owned(), Agreed::Baseline),
                            None => (path, Agreed::Anything),
                        };
                        this.write_editor(
                            EditorSave {
                                tab,
                                doc,
                                path,
                                close,
                                agreed,
                                read_only: false,
                            },
                            w,
                            cx,
                        )
                    });
                    if let Ok(written) = written {
                        written.await;
                    }
                }
            })
        } else if let Some(path) = path {
            self.write_editor(
                EditorSave {
                    tab,
                    doc,
                    path,
                    close,
                    agreed: Agreed::Baseline,
                    read_only: false,
                },
                w,
                cx,
            )
        } else {
            Task::ready(())
        }
    }

    /// Write a scratch to the path its Save panel gave, then close its tab.
    pub(super) fn save_scratch_and_close(
        &mut self,
        tab: Id,
        doc: Id,
        path: PathBuf,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        self.write_editor(
            EditorSave {
                tab,
                doc,
                path,
                close: true,
                // The panel asked about an existing file.
                agreed: Agreed::Anything,
                read_only: false,
            },
            w,
            cx,
        )
    }

    fn write_editor(
        &mut self,
        save: EditorSave,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        use omni_core::{Replace, SaveRefusal};

        let Some(buffer) = self.buffers.get(save.doc) else {
            return Task::ready(());
        };
        let replace = match &save.agreed {
            Agreed::Baseline => Replace::Version(buffer.saved().as_bytes()),
            Agreed::Version(disk) => Replace::Version(disk),
            Agreed::Anything => Replace::Anything,
        };
        let result = omni_core::save_text(&save.path, replace, save.read_only, buffer.text());
        let result = match result.map_err(|error| error.downcast::<SaveRefusal>()) {
            Err(Ok(refusal)) => {
                return self.ask_to_replace(save, refusal, w, cx);
            }
            Err(Err(error)) => Err(error),
            Ok(()) => Ok(()),
        };
        let EditorSave {
            tab,
            doc,
            path,
            close,
            ..
        } = save;
        match result {
            Ok(()) => {
                if self.doc_path(doc) != Some(&path) {
                    // Save As pointing the editor at a new path is a
                    // user-initiated open and records — canonicalized so the
                    // entry matches walked paths (macOS /tmp vs /private/tmp).
                    self.state.record_recent(
                        &omni_core::file_ops::canonical(&path).unwrap_or_else(|_| path.clone()),
                    );
                }
                self.buffers.mark_saved(doc);
                self.state.mark_doc_saved(doc, path);
                // The document became a different file type: re-derive
                // language-derived behavior on every open view in place, so
                // Python gating (completions, Enter interception) follows the
                // new path immediately without closing or reopening the tab.
                let views = self.editor_views_of(doc);
                let language = self.editor_language(doc);
                for view in &views {
                    apply_language(view, &language, cx);
                }
                if close && self.state.tab(tab).is_some() {
                    self.finish_close(tab, w, cx);
                } else {
                    self.changed(cx);
                }
            }
            Err(error) => {
                omni_core::observability::error(
                    "omni_pane::editor",
                    "editor_save_error",
                    format!("Failed to save editor document: {error}"),
                    Some(serde_json::json!({
                        "path": path.display().to_string(),
                        "error": error.to_string(),
                    })),
                );
                let error = error.to_string();
                let mut message = format!(
                    "Cannot save {}: {}.",
                    crate::name(&path),
                    error.trim_end_matches('.')
                );
                if !error.contains("Save As") {
                    message.push_str(" Save As to keep your changes under a new name.");
                }
                self.report_failure(message, cx);
            }
        }
        Task::ready(())
    }

    /// Ask before a save replaces what the user has not agreed to replace.
    fn ask_to_replace(
        &mut self,
        mut save: EditorSave,
        refusal: omni_core::SaveRefusal,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        use omni_core::SaveRefusal;

        if self.editor_prompt {
            return Task::ready(());
        }
        let (name, path) = (crate::name(&save.path), save.path.display());
        let (title, detail, replace) = match &refusal {
            SaveRefusal::Changed(_) => (
                format!("“{name}” changed on disk"),
                format!(
                    "{path} was changed outside this editor. Replacing it discards those changes."
                ),
                "Replace",
            ),
            SaveRefusal::ReadOnly => (
                format!("“{name}” is read-only"),
                format!("{path} is protected against changes. Overwrite it anyway?"),
                "Overwrite",
            ),
        };
        match refusal {
            SaveRefusal::Changed(disk) => save.agreed = Agreed::Version(disk),
            SaveRefusal::ReadOnly => save.read_only = true,
        }
        self.activate_document(save.doc, w, cx);
        self.editor_prompt = true;
        let answer = w.prompt(
            PromptLevel::Warning,
            &title,
            Some(&detail),
            &[replace, "Save As", "Cancel"],
            cx,
        );
        cx.spawn_in(w, async move |weak, cx| {
            let choice = answer.await;
            let next = weak.update_in(cx, |this, w, cx| {
                this.editor_prompt = false;
                match choice {
                    Ok(0) => this.write_editor(save, w, cx),
                    Ok(1) => this.save(save.tab, true, save.close, w, cx),
                    _ => Task::ready(()),
                }
            });
            if let Ok(next) = next {
                next.await;
            }
        })
    }

    /// Bring a tab of the document to the front, so that a question about it
    /// is asked over its text.
    fn activate_document(&mut self, doc: Id, w: &mut Window, cx: &mut Context<Self>) {
        let shows = |tab: &Tab| tab.resource == Resource::Editor(doc);
        if self.state.tab(self.state.current()).is_some_and(shows) {
            return;
        }
        let tab = self
            .state
            .tabs()
            .iter()
            .find_map(|(&id, tab)| shows(tab).then_some(id));
        if let Some(tab) = tab {
            self.activate(tab, w, cx);
        }
    }

    pub(super) fn apply_editor_settings(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        for view in self.views.values() {
            if let Some(input) = view.as_editor() {
                input.update(cx, |input, cx| {
                    input.set_line_number(self.settings.line_numbers, w, cx);
                    // #733: other editor settings never touch wrapping — it
                    // is each tab's own runtime state.
                });
            }
        }
        cx.notify();
    }
}

impl Workspace {
    /// #507: give a typed bracket or quote its pair before the input sees
    /// the key. The pair is one replacement, so one change and one undo
    /// entry. Returns true when the keystroke was consumed.
    pub(super) fn auto_pair(
        &mut self,
        tab: Id,
        key: &gpui::Keystroke,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if key.modifiers.platform || key.modifiers.control || self.has_overlay() {
            return false;
        }
        let Some(typed) = key.key_char.as_deref().and_then(|s| {
            let mut chars = s.chars();
            chars.next().filter(|_| chars.next().is_none())
        }) else {
            return false;
        };
        // Everything else skips the whole-text read below.
        if !omni_core::auto_pair::is_pair_char(typed) {
            return false;
        }
        let Some((input, _)) = self.editor_tab(tab) else {
            return false;
        };
        // The find fields share the editor wrapper; only the text pairs.
        if !gpui::Focusable::focus_handle(input.read(cx), cx).is_focused(w) {
            return false;
        }
        let pairs = self.auto_pairs.entry(tab).or_default();
        input.update(cx, |input, cx| {
            if input.marked_text_range(w, cx).is_some() {
                return false;
            }
            let Some(selected) = input.selected_text_range(true, w, cx) else {
                return false;
            };
            let text = input.value();
            let byte = |utf16: usize| {
                let mut units = 0;
                text.char_indices()
                    .find(|(_, c)| {
                        let found = units >= utf16;
                        units += c.len_utf16();
                        found
                    })
                    .map_or(text.len(), |(at, _)| at)
            };
            let selection = byte(selected.range.start)..byte(selected.range.end);
            let Some(edit) = pairs.type_char(&text, selection, typed) else {
                return false;
            };
            if !edit.insert.is_empty() {
                input.replace_text_in_range(Some(selected.range), &edit.insert, w, cx);
            }
            input.set_selected_range(edit.select, cx);
            true
        })
    }
}

/// What the session knows about one editor tab's cursor and scroll.
#[derive(Debug)]
pub(super) enum EditorPosition {
    /// The saved position is still being applied, so it stands.
    Restoring(PendingScroll),
    /// The position last drawn.
    Drawn(EditorView),
}

impl Workspace {
    /// #504: note where a just-drawn editor is, so a moved caret or scroll
    /// joins the debounced session save. The component settles its scroll
    /// while drawing and tells no one, so this is asked after each draw.
    pub(super) fn editor_drawn(&mut self, tab: Id, cx: &mut Context<Self>) {
        let Some((input, doc)) = self.editor_tab(tab) else {
            return;
        };
        if let Some(EditorPosition::Restoring(scroll)) = self.editor_positions.get_mut(&tab)
            && scroll.settle(&input, cx)
        {
            return;
        }
        let position = view_of(input.read(cx));
        self.editor_positions
            .insert(tab, EditorPosition::Drawn(position));
        if self
            .state
            .doc(doc)
            .is_some_and(|d| d.path.is_some() && d.view.unwrap_or_default() != position)
        {
            self.state.set_doc_view(doc, position);
            self.changed(cx);
        }
    }

    /// Columns the Tab key indents by in an editor tab.
    pub(super) fn editor_indent(&self, tab: Id) -> usize {
        self.editor_indents
            .get(&tab)
            .copied()
            .unwrap_or(DEFAULT_INDENT)
    }

    /// Whether [`Self::editor_drawn`] has anything to do. Two tabs may show
    /// one document at different places, so each is compared with itself.
    pub(super) fn editor_moved(&self, tab: Id, cx: &App) -> bool {
        match self.editor_positions.get(&tab) {
            Some(EditorPosition::Drawn(last)) => self
                .editor_tab(tab)
                .is_some_and(|(input, _)| view_of(input.read(cx)) != *last),
            _ => true,
        }
    }
}

/// The position an editor view would be restored to.
pub(super) fn view_of(input: &EditorState) -> EditorView {
    let scroll = input.scroll_offset();
    EditorView {
        cursor: input.cursor() as u64,
        scroll_x: scroll.x.into(),
        scroll_y: scroll.y.into(),
    }
}

/// Keep the caret from standing before a byte order mark: it cannot be seen,
/// and what is typed there would come before it.
fn step_over_mark(input: &mut EditorState, cx: &mut Context<EditorState>) {
    const BOM: char = '\u{feff}';
    if input.selected_range() == (0..0) && input.text().chars().next() == Some(BOM) {
        let after = BOM.len_utf8();
        input.set_selected_range(after..after, cx);
    }
}

pub(super) fn restore_view(
    input: &mut EditorState,
    view: EditorView,
    cx: &mut Context<EditorState>,
) {
    restore_position(
        input,
        view.cursor as usize,
        point(px(view.scroll_x), px(view.scroll_y)),
        cx,
    );
}

/// Typed proof that a language Enter event arrived on this view. Only the
/// language Enter dispatch arm can mint one and its only ability is
/// scheduling the indent adjustment on the effect cycle, so an Enter
/// emitted while the component's update is still on the stack (an open
/// completion menu accepting) can never re-enter the input inline.
pub(super) struct EnterToken {
    view: Entity<EditorState>,
}

impl EnterToken {
    fn from_enter(view: &Entity<EditorState>) -> Self {
        Self { view: view.clone() }
    }

    /// Hand the token to the effect cycle; the adjustment runs there and
    /// consumes it.
    fn settle_on_effects(self, w: &mut Window, cx: &mut Context<Workspace>) {
        cx.defer_in(w, move |_, window, cx| {
            adjust_python_indent(self, window, cx);
        });
    }
}

/// Python-aware Enter: the component already inserted `\n` plus the previous
/// line's indent as its baseline; nudge it to the level omni-core computes so
/// the baseline and the rule never stack.
fn adjust_python_indent(token: EnterToken, w: &mut Window, cx: &mut Context<Workspace>) {
    let view = token.view;
    view.update(cx, |input, cx| {
        let value = input.value().to_string();
        let position = input.cursor_position();
        let lines: Vec<&str> = value.split('\n').collect();
        let Some(current) = lines.get(position.line as usize) else {
            return;
        };
        let computed =
            omni_core::python_indent::newline_indent(&lines[..position.line as usize], 4);
        let baseline = current
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .count();
        let delta = computed.chars().count() as isize - baseline as isize;
        if delta > 0 {
            input.insert(" ".repeat(delta as usize), w, cx);
        } else if delta < 0 {
            let end = value[..input.cursor()].encode_utf16().count();
            let start = end.saturating_sub((-delta) as usize);
            input.replace_text_in_range(Some(start..end), "", w, cx);
        }
    });
}

/// Make one editor view consistent with `language`: set the highlighter id
/// and attach or detach the completion provider. Editor construction and
/// Save As both call this — no other site sets the highlighter or the
/// provider directly. The indent is never touched here: a view keeps the one
/// it was built with, so a change lands when it is next constructed.
pub(super) fn apply_language(view: &Entity<EditorState>, language: &str, cx: &mut App) {
    let completions_enabled =
        omni_core::languages::language_by_id(language).is_some_and(|l| l.completions);
    view.update(cx, |input, cx| {
        input.set_highlighter(language.to_owned(), cx);
        input.lsp_mut().completion_provider = if completions_enabled {
            Some(crate::completions::provider())
        } else {
            None
        };
    });
}

fn set_editor_values(
    views: Vec<Entity<EditorState>>,
    text: &str,
    w: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let focused = w.focused(cx);
    for view in views {
        view.update(cx, |input, cx| {
            let position = input.cursor_position();
            input.set_text(text.to_owned(), w, cx);
            if focused.is_some() {
                input.set_cursor_position(position, w, cx);
            }
        });
    }
    if let Some(handle) = focused {
        w.focus(&handle, cx);
    }
}
