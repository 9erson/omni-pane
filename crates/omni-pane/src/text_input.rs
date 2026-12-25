//! The app's use of the component library's text inputs: how its editors are
//! set up, and the positions and highlights it puts on them from outside.

use std::ops::Range;

use gpui::{
    App, Context, Div, Entity, EntityId, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, Pixels, PlatformInput, Point, SharedString, Styled as _, Window, div,
    point, px, rems,
};
use gpui_component::ActiveTheme as _;
use gpui_component::input::{
    Editor, EditorState, GutterStyle, Indent, IndentInline, InputEvent, InputState, Outdent,
    OutdentInline, RangeDecoration, RangeDecorationCollection, RangeDecorationStyle, TabSize,
    TextareaState,
};

/// Clearance the component keeps between the caret and the sides of the text.
const SIDE_MARGIN: Pixels = px(10.);

/// A source editor. The app pairs brackets itself (#507) and computes its own
/// indents, so the component's versions stay off, as does folding.
pub(crate) fn editor_state(
    language: impl Into<SharedString>,
    window: &mut Window,
    cx: &mut Context<EditorState>,
) -> EditorState {
    EditorState::new(window, cx)
        .language(language)
        .auto_close(false)
        .smart_indent(false)
        .folding(false)
}

/// The frameless element every editor pane renders, at `size`. It keeps the
/// window's font; the component would switch to its monospaced one.
/// `line_numbers` says whether the state shows them.
pub(crate) fn editor(
    state: &Entity<EditorState>,
    line_numbers: bool,
    size: Pixels,
    cx: &App,
) -> Editor {
    // The gutter keeps room for four digits and the text's distance from it.
    let gap = if line_numbers {
        px(16.) + size * 1.25
    } else {
        px(0.)
    };
    Editor::new(state)
        .h(gpui::relative(1.))
        .appearance(false)
        .bordered(false)
        .font_family(cx.theme().font_family.clone())
        .text_size(size)
        .line_height(rems(1.25))
        .gutter_style(GutterStyle::default().with_gap(gap))
        .pl(px(6.))
}

/// The text size of an editor that does not follow the editor font setting.
pub(crate) const SOURCE_TEXT_SIZE: Pixels = px(14.);

/// Columns a tab character spans on screen.
const TAB_COLUMNS: usize = 8;

/// An indent of `columns` spaces.
pub(crate) fn spaces(columns: usize) -> TabSize {
    TabSize {
        tab_size: columns,
        hard_tabs: false,
    }
}

/// Multi-line input states, for the tab handling both kinds share.
pub(crate) trait Tabbed: Sized + 'static {
    fn has_tabs(&self) -> bool;
    fn columns(&self) -> usize;
    fn set_columns(&mut self, columns: usize, cx: &mut Context<Self>);
}

macro_rules! impl_tabbed {
    ($($state:ty),*) => {$(
        impl Tabbed for $state {
            fn has_tabs(&self) -> bool {
                self.text().chunks().any(|chunk| chunk.contains('\t'))
            }

            fn columns(&self) -> usize {
                self.indent_tab_size().tab_size
            }

            fn set_columns(&mut self, columns: usize, cx: &mut Context<Self>) {
                self.set_tab_size(spaces(columns), cx);
            }
        }
    )*};
}

impl_tabbed!(TextareaState, EditorState);

/// Show tab characters at [`TAB_COLUMNS`] while the text has any. One
/// component setting is both that width and the indent, so an input without
/// tabs keeps `indent`, which also spaces its indent guides. Call this
/// whenever the text changes.
pub(crate) fn fit_tabs<S: Tabbed>(state: &mut S, indent: usize, cx: &mut Context<S>) {
    let columns = if state.has_tabs() {
        TAB_COLUMNS
    } else {
        indent
    };
    if state.columns() != columns {
        state.set_columns(columns, cx);
    }
}

/// The indent of every multi-line input but a Python editor.
pub(crate) const DEFAULT_INDENT: usize = 2;

/// Frames a multi-line input.
///
/// Tab and Shift-Tab indent by `indent`, whatever width [`fit_tabs`] shows
/// tabs at. An Option-click places the one caret: the component would add a
/// second, which pairing (#507) and the shared undo history cannot follow, so
/// the press is sent again without the modifier.
pub(crate) fn frame<S: Tabbed>(state: &Entity<S>, indent: usize, input: impl IntoElement) -> Div {
    fn indents<A: gpui::Action, S: Tabbed>(frame: Div, state: &Entity<S>, indent: usize) -> Div {
        let state = state.clone();
        frame.capture_action(move |_: &A, _, cx| {
            if state.read(cx).columns() == indent {
                return;
            }
            state.update(cx, |state, cx| state.set_columns(indent, cx));
            let state = state.clone();
            // Runs once the action has been handled, before the next draw.
            cx.defer(move |cx| state.update(cx, |state, cx| fit_tabs(state, indent, cx)));
        })
    }
    let frame = div()
        .size_full()
        .capture_any_mouse_down(|event, window, cx| {
            if event.button == MouseButton::Left && event.modifiers.alt {
                cx.stop_propagation();
                let mut event = event.clone();
                event.modifiers.alt = false;
                window.defer(cx, move |window, cx| {
                    window.dispatch_event(PlatformInput::MouseDown(event), cx);
                });
            }
        });
    let frame = indents::<Indent, S>(frame, state, indent);
    let frame = indents::<IndentInline, S>(frame, state, indent);
    let frame = indents::<Outdent, S>(frame, state, indent);
    indents::<OutdentInline, S>(frame, state, indent).child(input)
}

pub(crate) trait SetText {
    /// Replace the whole text and report it as a change. The component's own
    /// `set_value` is silent, and the app's fields react to `Change` whether
    /// the text was typed or set.
    fn set_text(
        &mut self,
        text: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) where
        Self: Sized;
}

macro_rules! impl_set_text {
    ($($state:ty),*) => {$(
        impl SetText for $state {
            fn set_text(
                &mut self,
                text: impl Into<SharedString>,
                window: &mut Window,
                cx: &mut Context<Self>,
            ) {
                self.set_value(text.into(), window, cx);
                cx.emit(InputEvent::Change);
            }
        }
    )*};
}

impl_set_text!(InputState, TextareaState, EditorState);

/// Scroll a byte offset into view without moving the caret or taking focus.
/// Does nothing before the first layout.
pub(crate) fn reveal_offset(input: &mut EditorState, offset: usize, cx: &mut Context<EditorState>) {
    let (Some(line_height), Some(text)) = (input.line_height(), input.text_bounds()) else {
        return;
    };
    let offset = offset.min(input.text().len());
    let mut scroll = input.scroll_offset();
    let top = line_height * input.display_map().offset_to_display_row(offset, false) as f32;
    let height = input.input_bounds().size.height;
    if top < -scroll.y {
        scroll.y = -top;
    } else if top + line_height > height - scroll.y {
        scroll.y = height - top - line_height;
    }
    // Only a line already laid out knows where its columns are.
    if let Some(at) = input.range_to_bounds(&(offset..offset)) {
        let view = input.input_bounds();
        let left = text.origin.x - scroll.x;
        let width = view.right() - left;
        let x = at.origin.x - text.origin.x;
        if x - SIDE_MARGIN < -scroll.x {
            scroll.x = SIDE_MARGIN - x;
        } else if x + SIDE_MARGIN > width - scroll.x {
            scroll.x = width - x - SIDE_MARGIN;
        }
    }
    scroll.x = scroll.x.min(px(0.));
    scroll.y = scroll.y.min(px(0.));
    input.set_scroll_offset(scroll, cx);
}

/// Place the caret and scroll position without taking focus. The component
/// applies the scroll at its next layout, clamped to the text.
pub(crate) fn restore_position(
    input: &mut EditorState,
    cursor: usize,
    scroll: Point<Pixels>,
    cx: &mut Context<EditorState>,
) {
    input.set_selected_range(cursor..cursor, cx);
    input.set_scroll_offset(scroll, cx);
}

/// A restored scroll that the first layouts may cut short: a wrapped document
/// has its full height only once every line has been measured.
#[derive(Debug)]
pub(crate) struct PendingScroll {
    offset: Point<Pixels>,
    rows: Option<usize>,
}

impl PendingScroll {
    pub(crate) fn new(x: f32, y: f32) -> Self {
        Self {
            offset: point(px(x), px(y)),
            rows: None,
        }
    }

    /// Apply the offset again if the text was measured since the last call.
    /// Returns false once the measurements have settled.
    pub(crate) fn settle(&mut self, input: &Entity<EditorState>, cx: &mut App) -> bool {
        let state = input.read(cx);
        if state.line_height().is_none() {
            return true;
        }
        let rows = state.display_map().version();
        if self.rows == Some(rows) {
            return false;
        }
        self.rows = Some(rows);
        let offset = self.offset;
        input.update(cx, |input, cx| input.set_scroll_offset(offset, cx));
        true
    }
}

/// The find bar's highlights on one editor.
#[derive(Clone)]
pub(crate) struct MatchHighlights {
    input: EntityId,
    ranges: RangeDecorationCollection,
    active: Option<usize>,
}

impl MatchHighlights {
    pub(crate) fn new(input: &Entity<EditorState>, cx: &mut App) -> Self {
        Self {
            input: input.entity_id(),
            ranges: input.update(cx, |input, cx| {
                input.create_range_decorations_collection(Vec::new(), cx)
            }),
            active: None,
        }
    }

    /// Highlight `ranges` (UTF-8 bytes), the active one more strongly.
    pub(crate) fn set(
        &mut self,
        input: &Entity<EditorState>,
        ranges: Vec<Range<usize>>,
        active: Option<usize>,
        cx: &mut App,
    ) {
        if self.input != input.entity_id() {
            // The tab's editor was rebuilt; its highlights went with it.
            *self = Self::new(input, cx);
        }
        // The theme's selection colour nearly vanishes on light themes.
        let color = cx.theme().warning;
        let decorations = ranges
            .into_iter()
            .enumerate()
            .map(|(index, range)| {
                let strength = if active == Some(index) { 0.6 } else { 0.25 };
                RangeDecoration::new(range)
                    .with_style(RangeDecorationStyle::Fill)
                    .with_color(color.opacity(strength))
            })
            .collect();
        self.active = active;
        self.ranges.set(decorations, cx);
    }

    /// The highlighted ranges and the active one's index.
    #[cfg(test)]
    pub(crate) fn get(&self, cx: &App) -> (Vec<Range<usize>>, Option<usize>) {
        (self.ranges.get_ranges(cx), self.active)
    }

    pub(crate) fn remove(self, cx: &mut App) {
        self.ranges.dispose(cx);
    }
}
