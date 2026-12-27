//! App-level find bar for text editors (#502). Match state is per-tab,
//! runtime-only, and recomputed from the live buffer; the literal matcher is
//! the find-across-roots engine's.

use crate::text_input::{MatchHighlights, SetText as _, reveal_offset};
use std::ops::Range;

use gpui::{AnyElement, AppContext as _, Context, Entity, Subscription, Window, prelude::*};
use gpui_component::input::{EditorState, Input, InputEvent, InputState};
use gpui_component::live_region::LiveRegion;
use gpui_component::{ActiveTheme as _, IconName, Sizable as _};
use omni_core::{Id, Resource};

use crate::Workspace;
use crate::command_registry::{KEY_CTX_EDITOR_FIND, KEY_CTX_EDITOR_REPLACE, palette_label};
use crate::commands::Command;
use crate::find_roots::{FindQuery, apply_replacements, match_offsets};

/// The find command family, dispatched through the workspace funnel.
#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize)]
pub(crate) enum FindVerb {
    Open,
    Next,
    Previous,
    ToggleCase,
    Replace,
    ReplaceAll,
    Close,
}

pub(crate) struct FindBar {
    pub(crate) query: Entity<InputState>,
    pub(crate) replacement: Entity<InputState>,
    pub(crate) exact_case: bool,
    /// Byte offsets into the live buffer, ascending.
    pub(crate) matches: Vec<usize>,
    pub(crate) current: usize,
    /// The query text and buffer the matches were computed from.
    seen: (String, bool, String),
    pub(crate) highlights: MatchHighlights,
    _subscription: Subscription,
}

/// The window's last search, which ⌘G repeats once the bar is closed.
pub(crate) struct LastFind {
    query: FindQuery,
    /// The bar closed on this match, with the editor selection it left. The
    /// search goes on from the match until the selection moves.
    closed_at: Option<(Id, Range<usize>, usize)>,
}

/// The match after `from`'s end, or before its start, wrapping around.
fn step_match(matches: &[usize], from: Range<usize>, len: usize, forward: bool) -> Option<usize> {
    if forward {
        let next = matches.iter().find(|&&at| at >= from.end);
        next.or(matches.first()).copied()
    } else {
        let previous = matches.iter().rfind(|&&at| at + len <= from.start);
        previous.or(matches.last()).copied()
    }
}

impl FindBar {
    pub(crate) fn status(&self) -> String {
        if self.matches.is_empty() {
            "0 of 0".into()
        } else {
            format!("{} of {}", self.current + 1, self.matches.len())
        }
    }

    fn ranges(&self) -> Vec<Range<usize>> {
        let len = self.seen.0.len();
        self.matches.iter().map(|&at| at..at + len).collect()
    }

    /// Recompute against `text`; `anchor` picks the active match (the first
    /// at or after it, wrapping). Returns false when nothing changed.
    fn recompute(&mut self, query: String, text: &str, anchor: Option<usize>) -> bool {
        if anchor.is_none()
            && self.seen.0 == query
            && self.seen.1 == self.exact_case
            && self.seen.2 == text
        {
            return false;
        }
        let anchor = anchor.or_else(|| self.matches.get(self.current).copied());
        self.matches = match_offsets(
            text,
            &FindQuery {
                text: query.clone(),
                exact_case: self.exact_case,
            },
        );
        self.current = anchor
            .and_then(|at| self.matches.iter().position(|&m| m >= at))
            .unwrap_or(0);
        self.seen = (query, self.exact_case, text.to_owned());
        true
    }
}

impl Workspace {
    /// The editor tab's input and document.
    pub(crate) fn editor_tab(&self, tab: Id) -> Option<(Entity<EditorState>, Id)> {
        let input = self.views.get(&tab)?.as_editor()?.clone();
        match self.state.tab(tab)?.resource {
            Resource::Editor(doc) => Some((input, doc)),
            _ => None,
        }
    }

    pub(crate) fn find_verb(&mut self, verb: FindVerb, w: &mut Window, cx: &mut Context<Self>) {
        let tab = self.state.current();
        let Some((input, _)) = self.editor_tab(tab) else {
            return;
        };
        match verb {
            FindVerb::Open => self.open_find(tab, w, cx),
            FindVerb::Next | FindVerb::Previous if !self.find_bars.contains_key(&tab) => {
                self.repeat_find(tab, verb == FindVerb::Next, w, cx)
            }
            FindVerb::Next | FindVerb::Previous => {
                if let Some(bar) = self.find_bars.get_mut(&tab)
                    && !bar.matches.is_empty()
                {
                    let count = bar.matches.len();
                    bar.current = if verb == FindVerb::Next {
                        (bar.current + 1) % count
                    } else {
                        (bar.current + count - 1) % count
                    };
                    self.show_find_match(tab, true, cx);
                }
            }
            FindVerb::Replace | FindVerb::ReplaceAll if !self.find_bars.contains_key(&tab) => {
                self.open_find(tab, w, cx)
            }
            FindVerb::Replace => self.replace_matches(tab, false, w, cx),
            FindVerb::ReplaceAll => self.replace_matches(tab, true, w, cx),
            FindVerb::ToggleCase => {
                if let Some(bar) = self.find_bars.get_mut(&tab) {
                    bar.exact_case = !bar.exact_case;
                    self.refresh_find(tab, None, true, cx);
                }
            }
            FindVerb::Close => {
                if let Some(bar) = self.find_bars.remove(&tab) {
                    if let Some(last) = &mut self.last_find
                        && last.query.text == bar.seen.0
                        && let Some(&at) = bar.matches.get(bar.current)
                    {
                        let selection = input.read(cx).selected_range();
                        last.closed_at = Some((tab, selection, at));
                    }
                    bar.highlights.remove(cx);
                    input.update(cx, |input, cx| input.focus(w, cx));
                    cx.notify();
                }
            }
        }
    }

    /// Select the last search's next or previous match without the bar. With
    /// nothing to repeat, or no match here, the bar opens and says so.
    fn repeat_find(&mut self, tab: Id, forward: bool, w: &mut Window, cx: &mut Context<Self>) {
        let Some((input, doc)) = self.editor_tab(tab) else {
            return;
        };
        let Some(last) = &self.last_find else {
            return self.open_find(tab, w, cx);
        };
        let len = last.query.text.len();
        let selection = input.read(cx).selected_range();
        let from = match &last.closed_at {
            Some((closed, left, at)) if *closed == tab && *left == selection => *at..*at + len,
            _ => selection,
        };
        let matches = match_offsets(self.buffers.text(doc).unwrap_or_default(), &last.query);
        let Some(at) = step_match(&matches, from, len, forward) else {
            let (text, exact_case) = (last.query.text.clone(), last.query.exact_case);
            self.open_find(tab, w, cx);
            if let Some(bar) = self.find_bars.get_mut(&tab) {
                bar.exact_case = exact_case;
                let query = bar.query.clone();
                query.update(cx, |field, cx| field.set_text(text, w, cx));
                self.refresh_find(tab, None, true, cx);
            }
            return;
        };
        input.update(cx, |input, cx| {
            input.set_selected_range(at..at + len, cx);
            reveal_offset(input, at + len, cx);
            input.focus(w, cx);
        });
        cx.notify();
    }

    /// Open (or refocus) the tab's find bar, seeding it from a one-line
    /// editor selection.
    fn open_find(&mut self, tab: Id, w: &mut Window, cx: &mut Context<Self>) {
        let Some((input, _)) = self.editor_tab(tab) else {
            return;
        };
        let cursor = input.read(cx).cursor();
        let selected = if gpui::Focusable::focus_handle(input.read(cx), cx).is_focused(w) {
            use gpui::EntityInputHandler as _;
            input.update(cx, |input, cx| {
                let range = input.selected_text_range(true, w, cx)?.range;
                input.text_for_range(range, &mut None, w, cx)
            })
        } else {
            None
        }
        .filter(|text| !text.is_empty() && !text.contains('\n'));
        if !self.find_bars.contains_key(&tab) {
            let query = cx.new(|cx| InputState::new(w, cx).placeholder("Find"));
            let subscription =
                cx.subscribe_in(&query, w, move |this, _, event: &InputEvent, _, cx| {
                    if matches!(event, InputEvent::Change) {
                        let anchor = this.editor_tab(tab).map(|(i, _)| i.read(cx).cursor());
                        this.refresh_find(tab, anchor, true, cx);
                    }
                });
            let replacement = cx.new(|cx| InputState::new(w, cx).placeholder("Replace with"));
            self.find_bars.insert(
                tab,
                FindBar {
                    query,
                    replacement,
                    exact_case: false,
                    matches: Vec::new(),
                    current: 0,
                    seen: Default::default(),
                    highlights: MatchHighlights::new(&input, cx),
                    _subscription: subscription,
                },
            );
        }
        let query = self.find_bars[&tab].query.clone();
        query.update(cx, |field, cx| {
            if let Some(selected) = selected {
                field.set_text(selected, w, cx);
            }
            field.focus(w, cx);
        });
        self.refresh_find(tab, Some(cursor), true, cx);
        cx.notify();
    }

    /// Substitute the active match (then advance) or every match, as one
    /// shared-history rewrite of the live buffer.
    fn replace_matches(&mut self, tab: Id, all: bool, w: &mut Window, cx: &mut Context<Self>) {
        // Matches must describe the buffer being rewritten.
        self.refresh_find(tab, None, false, cx);
        let Some((input, doc)) = self.editor_tab(tab) else {
            return;
        };
        let Some(bar) = self.find_bars.get(&tab) else {
            return;
        };
        let Some(&at) = bar.matches.get(bar.current) else {
            return;
        };
        let replacement = bar.replacement.read(cx).value().to_string();
        let targets = if all { bar.matches.clone() } else { vec![at] };
        let length = bar.seen.0.len();
        let Some(text) = self
            .buffers
            .text(doc)
            .and_then(|text| apply_replacements(text, &targets, length, &replacement))
        else {
            return;
        };
        self.rewrite_editor_buffer(doc, text, w, cx);
        if all {
            // Focus returns to the text so one ⌘Z reverts the substitution.
            input.update(cx, |input, cx| input.focus(w, cx));
        }
        // Advance past the inserted text, which may itself match the query.
        self.refresh_find(tab, Some(at + replacement.len()), true, cx);
        cx.notify();
    }

    /// Recompute one bar's matches from the live buffer and repaint.
    pub(crate) fn refresh_find(
        &mut self,
        tab: Id,
        anchor: Option<usize>,
        reveal: bool,
        cx: &mut Context<Self>,
    ) {
        let Some((_, doc)) = self.editor_tab(tab) else {
            return;
        };
        let Some(bar) = self.find_bars.get_mut(&tab) else {
            return;
        };
        let query = bar.query.read(cx).value().to_string();
        let text = self.buffers.text(doc).unwrap_or_default();
        // Only what the user did in a bar is a search, not a buffer edit.
        if reveal && !query.is_empty() {
            self.last_find = Some(LastFind {
                query: FindQuery {
                    text: query.clone(),
                    exact_case: bar.exact_case,
                },
                closed_at: None,
            });
        }
        if bar.recompute(query, text, anchor) {
            self.show_find_match(tab, reveal, cx);
        }
    }

    /// Buffer edits land here (through `changed`): drop bars whose tab is
    /// gone and discard stale offsets.
    pub(crate) fn refresh_find_bars(&mut self, cx: &mut Context<Self>) {
        if self.find_bars.is_empty() {
            return;
        }
        let tabs: Vec<Id> = self.find_bars.keys().copied().collect();
        for tab in tabs {
            if self.state.tab(tab).is_none() {
                self.find_bars.remove(&tab);
            } else {
                self.refresh_find(tab, None, false, cx);
            }
        }
    }

    pub(crate) fn show_find_match(&mut self, tab: Id, reveal: bool, cx: &mut Context<Self>) {
        let Some((input, _)) = self.editor_tab(tab) else {
            return;
        };
        let Some(bar) = self.find_bars.get_mut(&tab) else {
            return;
        };
        let ranges = bar.ranges();
        let active = (!ranges.is_empty()).then_some(bar.current);
        if reveal && let Some(range) = active.and_then(|i| ranges.get(i)) {
            input.update(cx, |input, cx| reveal_offset(input, range.end, cx));
        }
        bar.highlights.set(&input, ranges, active, cx);
        cx.notify();
    }

    /// The bar above an editor, when open.
    pub(crate) fn find_bar(&self, tab: Id, cx: &mut Context<Self>) -> Option<AnyElement> {
        let bar = self.find_bars.get(&tab)?;
        let button = |id: &'static str, verb: FindVerb, cx: &mut Context<Self>| {
            crate::ui::chrome_button(id, cx)
                .xsmall()
                .border_1()
                .border_color(gpui::transparent_black())
                .when_some(palette_label(&Command::EditorFind(verb)), |button, name| {
                    button.accessibility_label(name)
                })
                .on_click(cx.listener(move |this, _, w, cx| {
                    this.activate(tab, w, cx);
                    this.run(Command::EditorFind(verb), w, cx);
                }))
        };
        let row = || gpui::div().flex().items_center().gap_1();
        let replace_row = row()
            .key_context(KEY_CTX_EDITOR_REPLACE)
            .child(
                gpui::div()
                    .w(gpui::px(240.))
                    .debug_selector(|| "editor-replace".into())
                    .child(
                        Input::new(&bar.replacement)
                            .aria_label("Replace with")
                            .small(),
                    ),
            )
            .child(button("find-replace", FindVerb::Replace, cx).label("Replace"))
            .child(button("find-replace-all", FindVerb::ReplaceAll, cx).label("Replace All"));
        let find_row = row()
            .key_context(KEY_CTX_EDITOR_FIND)
            .child(
                gpui::div()
                    .w(gpui::px(240.))
                    .child(Input::new(&bar.query).aria_label("Find").small()),
            )
            .child(
                LiveRegion::new("find-status", bar.status())
                    .min_w(gpui::px(64.))
                    .text_color(cx.theme().foreground),
            )
            .child(button("find-prev", FindVerb::Previous, cx).icon(IconName::ChevronUp))
            .child(button("find-next", FindVerb::Next, cx).icon(IconName::ChevronDown))
            .child({
                use gpui_component::Selectable as _;
                button("find-case", FindVerb::ToggleCase, cx)
                    .label("Aa")
                    .selected(bar.exact_case)
                    .toggled(bar.exact_case)
                    .when(bar.exact_case, |b| crate::ui::selected_surface(b, cx))
            })
            .child(button("find-close", FindVerb::Close, cx).icon(IconName::Close));
        Some(
            gpui::div()
                .flex()
                .flex_col()
                .flex_none()
                .gap_1()
                .px_2()
                .py_1()
                .bg(cx.theme().muted)
                .border_b_1()
                .border_color(cx.theme().border)
                // The pane body's mouse-down refocuses the editor, which
                // would take focus back from a clicked find field.
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        if let Some(pane) = this
                            .state
                            .layout()
                            .panes()
                            .into_iter()
                            .find(|p| p.tabs.contains(&tab))
                            .map(|p| p.id)
                        {
                            this.state.activate(pane, tab);
                            this.changed(cx);
                        }
                        cx.stop_propagation();
                    }),
                )
                .child(find_row)
                .child(replace_row)
                .into_any_element(),
        )
    }
}
