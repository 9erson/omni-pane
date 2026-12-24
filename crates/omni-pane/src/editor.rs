mod watch;
// Targeted imports (replacing the crate-root glob).
use super::{TabView, Workspace, home};
use crate::tab_capabilities::{Activity, TabCapabilities, TabEdits, ViewerVerbs};
use crate::tab_view::ErrorTab;
use gpui::{App, AppContext, Context, Entity, EntityInputHandler, Window, point, px};
use gpui_component::input::{InputEvent, InputState, TabSize};
use omni_core::buffers::Buffer;
use omni_core::tab_footer::{TabFooterInfo, TabSummary};
use omni_core::{EditorView, Id, Resource, Tab};
use std::path::{Path, PathBuf};

/// Single path-derived language accessor in `omni-pane`, wrapping
/// `omni_core::languages::current_language`.
pub(super) fn language_for_path(path: Option<&Path>) -> std::borrow::Cow<'static, str> {
    omni_core::languages::current_language(path)
}

impl TabCapabilities for gpui::Entity<InputState> {
    fn edits(&self) -> Option<&dyn TabEdits> {
        None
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

    fn toolbar_state(
        &self,
        _: &gpui::App,
    ) -> Option<(omni_core::tab_toolbar::ToolbarViewKind, bool, bool)> {
        None
    }

    fn focus_target(&self, cx: &gpui::App) -> Option<gpui::FocusHandle> {
        Some(gpui::Focusable::focus_handle(self, cx))
    }

    fn element(&self) -> gpui::AnyElement {
        use gpui::IntoElement as _;
        gpui::Styled::h_full(gpui_component::input::Input::new(self))
            .appearance(false)
            .bordered(false)
            .into_any_element()
    }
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
            let (text, saved) = if let Some(recovery) = document.recovery.clone() {
                recovery
            } else {
                let disk = match &document.path {
                    Some(path) => match omni_core::read_text(path) {
                        Ok(text) => text,
                        Err(error) => {
                            return TabView::Error(ErrorTab(format!(
                                "Cannot open {}: {error}",
                                path.display()
                            )));
                        }
                    },
                    None => String::new(),
                };
                (disk.clone(), disk)
            };
            self.buffers
                .insert(doc, Buffer::new(text, saved, document.path.is_none()));
            self.watch_document(doc, w, cx);
        }
        let text = self.buffers.text(doc).unwrap_or_default().to_owned();
        let language = self.editor_language(doc);
        let settings = self.settings.clone();
        let python =
            omni_core::languages::language_by_id(&language).is_some_and(|l| l.enter_intercepted);
        let input = cx.new(|cx| {
            // code_editor selects the component's code mode; the language
            // application itself (highlighter + provider) goes through
            // apply_language below.
            let mut input = InputState::new(w, cx)
                .code_editor(language.clone())
                // #502: the app find bar replaces the component's panel.
                .searchable(false)
                .line_number(settings.line_numbers)
                .soft_wrap(settings.wrap);
            if python {
                // Python indent levels are four spaces; the component defaults to two.
                // Tab size is construction-time: the component exposes it only as a
                // builder option (documented constraint).
                input = input.tab_size(TabSize {
                    tab_size: 4,
                    hard_tabs: false,
                });
            }
            input.set_value(text, w, cx);
            input
        });
        // The one apply function makes the fresh view consistent with the
        // language, exactly as Save As will later.
        apply_language(&input, &language, cx);
        if let Some(view) = self.state.doc(doc).and_then(|d| d.view) {
            input.update(cx, |input, cx| {
                restore_view(input, view.clamped(&input.value()), cx);
            });
        }
        // Cursor and selection changes do not emit InputEvent::Change.
        cx.observe(&input, move |this, input, cx| {
            // #504: a moved caret or scroll joins the debounced session save.
            let position = view_of(input.read(cx));
            let stale = this
                .state
                .doc(doc)
                .is_some_and(|d| d.path.is_some() && d.view.unwrap_or_default() != position);
            if stale {
                this.state.set_doc_view(doc, position);
                this.changed(cx);
            } else {
                cx.notify();
            }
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
            let text = source.read(cx).value().to_string();
            if !this.buffers.apply_edit(doc, text.clone()) {
                return;
            }
            this.state.promote_tab(tab);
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
        if !self.buffers.apply_edit(doc, text.clone()) {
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
            if self.clipboard_imports.contains_key(&tab) {
                return true;
            }
            return self.views.get(&tab).is_some_and(|v| v.is_dirty(cx));
        };
        self.buffers
            .get(doc)
            .map(Buffer::is_close_dirty)
            .unwrap_or_else(|| {
                self.state.docs()[&doc]
                    .recovery
                    .as_ref()
                    .is_some_and(|(text, saved)| text != saved)
            })
    }

    pub(super) fn save(
        &mut self,
        tab: Id,
        save_as: bool,
        close: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.state.tab(tab) else {
            return;
        };
        // #460: an unsaved clipboard import has no user-owned path yet, so
        // every save — ⌘S, ⌘⇧S, or a close-prompt Save — is Save As: the
        // panel picks the destination, the tab is promoted to a normal
        // file-backed tab, and its ordinary save (if any edits are
        // recorded) runs against the promoted path.
        if self.clipboard_imports.contains_key(&tab) {
            self.save_import_as(tab, close, w, cx);
            return;
        }
        let doc = match entry.resource {
            Resource::Editor(doc) => doc,
            _ => {
                if !save_as && let Some(task) = self.views.get(&tab).and_then(|v| v.save_edits(cx))
                {
                    cx.spawn_in(w, async move |weak, cx| {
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
                                this.report_toast(error, cx);
                            }
                        });
                    })
                    .detach();
                }
                return;
            }
        };
        let path = self.state.docs()[&doc].path.clone();
        if save_as || path.is_none() {
            let directory = path
                .as_ref()
                .and_then(|p| p.parent())
                .map(Path::to_owned)
                .unwrap_or_else(home);
            let answer = cx.prompt_for_new_path(
                &directory,
                path.as_ref()
                    .and_then(|p| p.file_name())
                    .and_then(|s| s.to_str()),
            );
            cx.spawn_in(w, async move |weak, cx| {
                if let Ok(Ok(Some(path))) = answer.await {
                    let _ = weak.update_in(cx, |this, w, cx| {
                        this.write_editor(tab, doc, path, true, close, w, cx)
                    });
                }
            })
            .detach();
        } else if let Some(path) = path {
            self.write_editor(tab, doc, path, false, close, w, cx);
        }
    }

    fn write_editor(
        &mut self,
        tab: Id,
        doc: Id,
        path: PathBuf,
        save_as: bool,
        close: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let same_path = self.state.docs()[&doc].path.as_ref() == Some(&path);
        if save_as && !same_path {
            // Save As pointing the editor at a new path is a user-initiated
            // open and records — canonicalized so the entry matches walked
            // paths (macOS /tmp vs /private/tmp).
            self.state
                .record_recent(&path.canonicalize().unwrap_or_else(|_| path.clone()));
        }
        let Some(buffer) = self.buffers.get(doc) else {
            return;
        };
        let expected = if !save_as || same_path {
            Some(buffer.saved())
        } else {
            None
        };
        let save_result = omni_core::save_text(&path, expected, buffer.text());
        match save_result {
            Ok(()) => {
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
                self.report_toast(
                    format!(
                        "Cannot save {}: {error}. The file may have changed or already exist; choose a new name to preserve your changes.",
                        path.display()
                    ),
                    cx,
                );
            }
        }
    }

    pub(super) fn apply_editor_settings(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        for view in self.views.values() {
            if let Some(input) = view.as_editor() {
                input.update(cx, |input, cx| {
                    input.set_line_number(self.settings.line_numbers, w, cx);
                    input.set_soft_wrap(self.settings.wrap, w, cx);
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
            input.restore_selection(edit.select, cx);
            true
        })
    }
}

/// The position an editor view would be restored to.
pub(super) fn view_of(input: &InputState) -> EditorView {
    let scroll = input.scroll_offset();
    EditorView {
        cursor: input.cursor() as u64,
        scroll_x: scroll.x.into(),
        scroll_y: scroll.y.into(),
    }
}

pub(super) fn restore_view(input: &mut InputState, view: EditorView, cx: &mut Context<InputState>) {
    input.restore_cursor(view.cursor as usize, cx);
    input.restore_scroll_offset(point(px(view.scroll_x), px(view.scroll_y)), cx);
}

/// Python-aware Enter: the component already inserted `\n` plus the previous
/// line's indent as its baseline; nudge it to the level omni-core computes so
/// the baseline and the rule never stack.
/// Typed proof that a language Enter event arrived on this view. The
/// component may emit its Enter while its own update is still on the
/// stack (an open completion menu accepts on Enter), so the indent
/// adjustment must never re-enter the input state inline. Only the
/// language Enter dispatch arm can mint a token, and a token's only
/// ability is scheduling the adjustment on the effect cycle — the
/// adjustment consumes it there. The panic class of bug (inline re-entry
/// during the component's update) is unrepresentable by construction.
pub(super) struct EnterToken {
    view: Entity<InputState>,
}

impl EnterToken {
    fn from_enter(view: &Entity<InputState>) -> Self {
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

/// Re-derive language-derived behavior on live editor views, in place: the
/// Make one editor view consistent with `language`: set the highlighter id
/// and attach or detach the completion provider. Editor construction and
/// Save As both call this — no other site sets the highlighter or the
/// provider directly. Tab size is never touched here: the component
/// (gpui-component 0.5.1) exposes `tab_size` only as a builder option
/// (documented constraint, not an omission), so a tab size change lands
/// when the view is next constructed.
pub(super) fn apply_language(view: &Entity<InputState>, language: &str, cx: &mut App) {
    let completions_enabled =
        omni_core::languages::language_by_id(language).is_some_and(|l| l.completions);
    view.update(cx, |input, cx| {
        input.set_highlighter(language.to_owned(), cx);
        input.lsp.completion_provider = if completions_enabled {
            Some(crate::completions::provider())
        } else {
            None
        };
    });
}

fn set_editor_values(
    views: Vec<Entity<InputState>>,
    text: &str,
    w: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let focused = w.focused(cx);
    for view in views {
        view.update(cx, |input, cx| {
            let position = input.cursor_position();
            input.set_value(text.to_owned(), w, cx);
            if focused.is_some() {
                input.set_cursor_position(position, w, cx);
            }
        });
    }
    if let Some(handle) = focused {
        w.focus(&handle);
    }
}
