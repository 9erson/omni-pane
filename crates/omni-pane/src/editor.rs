mod watch;
use super::*;

pub(super) struct Buffer {
    text: String,
    saved: String,
    scratch: bool,
    undo: Vec<String>,
    redo: Vec<String>,
}

impl Buffer {
    pub(super) fn recovery(&self) -> Option<(String, String)> {
        if self.scratch || self.text != self.saved {
            Some((self.text.clone(), self.saved.clone()))
        } else {
            None
        }
    }

    /// The document's live buffer text, when one exists.
    pub(super) fn text(&self) -> &str {
        &self.text
    }
}

impl Buffer {
    /// The reload buffer transition: saved snapshot and text set to the
    /// disk content, undo and redo history cleared.
    fn apply_reload(&mut self, disk: &str) {
        self.saved = disk.to_owned();
        self.text = disk.to_owned();
        self.undo.clear();
        self.redo.clear();
    }

    /// Replace the buffer text, pushing the previous text as one undo entry
    /// and bounding the undo stack (entry count and total size).
    fn apply_edit(&mut self, text: String) {
        self.undo.push(std::mem::replace(&mut self.text, text));
        self.redo.clear();
        while self.undo.len() > 1
            && (self.undo.len() > 100
                || self.undo.iter().map(String::len).sum::<usize>() > 8 * 1024 * 1024)
        {
            self.undo.remove(0);
        }
    }
}

impl Workspace {
    /// The editor language id for the document's current path: the single
    /// path-derived derivation in the codebase, reading omni-core's
    /// accessor (path-less scratch documents resolve to plain text).
    pub(super) fn editor_language(&self, doc: Id) -> String {
        self.doc_path(doc)
            .map(|p| omni_core::languages::current_language(Some(p)).into_owned())
            .unwrap_or_else(|| "text".to_owned())
    }

    /// The document's current buffer text, when a live buffer exists.
    pub(super) fn editor_text(&self, doc: Id) -> Option<String> {
        self.buffers.get(&doc).map(|b| b.text.clone())
    }

    /// Whether the document's live buffer holds unsaved edits.
    pub(super) fn buffer_is_dirty(&self, doc: Id) -> bool {
        self.buffers.get(&doc).is_some_and(|b| b.text != b.saved)
    }

    /// Stage a replacement for a document without a live buffer: the
    /// buffer holds the replaced text over the disk text as its saved
    /// baseline, so it is dirty until the user saves explicitly through
    /// the ordinary save path. A later view construction reuses this
    /// buffer instead of re-reading the file.
    pub(super) fn stage_replacement(&mut self, doc: Id, replaced: String, baseline: String) {
        self.buffers.insert(
            doc,
            Buffer {
                text: replaced,
                saved: baseline,
                scratch: false,
                undo: Vec::new(),
                redo: Vec::new(),
            },
        );
    }

    /// Whether the document's current path edits as Python: the accessor's
    /// id resolved through the table's Enter-intercepted flag. Derived live
    /// so Save As flips gating on live views without rebuilding them.
    pub(super) fn python_doc(&self, doc: Id) -> bool {
        omni_core::languages::language_by_id(&self.editor_language(doc))
            .is_some_and(|l| l.enter_intercepted)
    }

    fn doc_path(&self, doc: Id) -> Option<&std::path::Path> {
        self.state.docs.get(&doc).and_then(|d| d.path.as_deref())
    }

    pub(super) fn editor(
        &mut self,
        tab: Id,
        doc: Id,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> View {
        if !self.buffers.contains_key(&doc) {
            let document = &self.state.docs[&doc];
            let (text, saved) = if let Some(recovery) = document.recovery.clone() {
                recovery
            } else {
                let disk = match &document.path {
                    Some(path) => match omni_core::read_text(path) {
                        Ok(text) => text,
                        Err(error) => {
                            return View::Error(format!("Cannot open {}: {error}", path.display()));
                        }
                    },
                    None => String::new(),
                };
                (disk.clone(), disk)
            };
            self.buffers.insert(
                doc,
                Buffer {
                    text,
                    saved,
                    scratch: document.path.is_none(),
                    undo: Vec::new(),
                    redo: Vec::new(),
                },
            );
            self.watch_document(doc, w, cx);
        }
        let text = self.buffers[&doc].text.clone();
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
                .searchable(true)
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
            let Some(buffer) = this.buffers.get_mut(&doc) else {
                return;
            };
            if buffer.text == text {
                return;
            }
            buffer.apply_edit(text.clone());
            this.state.promote_tab(tab);
            let others: Vec<_> = this
                .views
                .iter()
                .filter_map(|(&id, view)| {
                    if id != tab
                        && this
                            .state
                            .tabs
                            .get(&id)
                            .is_some_and(|t| t.resource == Resource::Editor(doc))
                    {
                        if let View::Editor(input) = view {
                            return Some(input.clone());
                        }
                    }
                    None
                })
                .collect();
            set_editor_values(others, &text, w, cx);
            this.changed(cx);
        })
        .detach();
        View::Editor(input)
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
        let Some(buffer) = self.buffers.get_mut(&doc) else {
            return false;
        };
        if buffer.text == text {
            return false;
        }
        buffer.apply_edit(text.clone());
        self.state.promote_document(doc);
        let views: Vec<_> = self
            .views
            .iter()
            .filter_map(|(&id, view)| {
                if self
                    .state
                    .tabs
                    .get(&id)
                    .is_some_and(|t| t.resource == Resource::Editor(doc))
                {
                    if let View::Editor(input) = view {
                        return Some(input.clone());
                    }
                }
                None
            })
            .collect();
        set_editor_values(views, &text, w, cx);
        self.changed(cx);
        true
    }

    pub(super) fn editor_history(&mut self, redo: bool, w: &mut Window, cx: &mut Context<Self>) {
        let tab = self.state.layout.pane(self.state.active).active;
        let Some(Tab {
            resource: Resource::Editor(doc),
            ..
        }) = self.state.tabs.get(&tab)
        else {
            return;
        };
        let doc = *doc;
        let Some(buffer) = self.buffers.get_mut(&doc) else {
            return;
        };
        let (source, destination) = if redo {
            (&mut buffer.redo, &mut buffer.undo)
        } else {
            (&mut buffer.undo, &mut buffer.redo)
        };
        let Some(text) = source.pop() else {
            return;
        };
        destination.push(std::mem::replace(&mut buffer.text, text.clone()));
        let views: Vec<_> = self
            .views
            .iter()
            .filter_map(|(id, view)| {
                if self
                    .state
                    .tabs
                    .get(id)
                    .is_some_and(|tab| tab.resource == Resource::Editor(doc))
                {
                    if let View::Editor(input) = view {
                        return Some(input.clone());
                    }
                }
                None
            })
            .collect();
        set_editor_values(views, &text, w, cx);
        self.changed(cx);
    }

    pub(super) fn dirty(&self, tab: Id) -> bool {
        let Some(Tab {
            resource: Resource::Editor(doc),
            ..
        }) = self.state.tabs.get(&tab)
        else {
            return false;
        };
        self.buffers
            .get(doc)
            .map(|b| b.text != b.saved || (b.scratch && !b.text.is_empty()))
            .unwrap_or_else(|| {
                self.state.docs[doc]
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
        let Some(Tab {
            resource: Resource::Editor(doc),
            ..
        }) = self.state.tabs.get(&tab)
        else {
            return;
        };
        let doc = *doc;
        let path = self.state.docs[&doc].path.clone();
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
        let Some(buffer) = self.buffers.get_mut(&doc) else {
            return;
        };
        let same_path = self.state.docs[&doc].path.as_ref() == Some(&path);
        let expected = if !save_as || same_path {
            Some(buffer.saved.as_str())
        } else {
            None
        };
        match omni_core::save_text(&path, expected, &buffer.text) {
            Ok(()) => {
                buffer.saved = buffer.text.clone();
                buffer.scratch = false;
                if let Some(document) = self.state.docs.get_mut(&doc) {
                    document.path = Some(path);
                    document.recovery = None;
                }
                // The document became a different file type: re-derive
                // language-derived behavior on every open view in place, so
                // Python gating (completions, Enter interception) follows the
                // new path immediately without closing or reopening the tab.
                let views: Vec<_> = self
                    .views
                    .iter()
                    .filter_map(|(id, view)| {
                        if self
                            .state
                            .tabs
                            .get(id)
                            .is_some_and(|t| t.resource == Resource::Editor(doc))
                        {
                            if let View::Editor(input) = view {
                                return Some(input.clone());
                            }
                        }
                        None
                    })
                    .collect();
                let language = self.editor_language(doc);
                for view in &views {
                    apply_language(view, &language, cx);
                }
                if close && self.state.tabs.contains_key(&tab) {
                    self.finish_close(tab, w, cx);
                } else {
                    self.changed(cx);
                }
            }
            Err(error) => {
                self.message = Some(format!(
                    "Cannot save {}: {error}. The file may have changed or already exist; choose a new name to preserve your changes.",
                    path.display()
                ));
                cx.notify();
            }
        }
    }

    pub(super) fn apply_editor_settings(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        for view in self.views.values() {
            if let View::Editor(input) = view {
                input.update(cx, |input, cx| {
                    input.set_line_number(self.settings.line_numbers, w, cx);
                    input.set_soft_wrap(self.settings.wrap, w, cx);
                });
            }
        }
        cx.notify();
    }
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
            Some(completions::provider())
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
