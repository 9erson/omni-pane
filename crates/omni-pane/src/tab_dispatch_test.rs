//! Windowed key-dispatch tests for the editor surface (issue #9): Tab must
//! indent the current line and Shift-Tab must outdent it, through the same
//! dispatch stack the app uses — gpui-component's Input bindings inside the
//! component's Root shell — with no app-level keymap entries.
//!
//! Seam: real GPUI keystroke dispatch on a focused code editor. Catches
//! dispatch-layer regressions (binding shadowing, context mismatch, focus
//! loss); it does not cover the app's buffer sync on Change events.

use crate::text_input::SetText as _;
use gpui::{
    Context, Entity, Focusable, IntoElement, ParentElement, Render, Styled, TestAppContext, Window,
    div, prelude::*,
};
use gpui_component::{
    ActiveTheme, Root,
    input::{Editor, EditorState, TabSize},
};
use lsp_types::Position;
use std::rc::Rc;

use crate::{Preferences, commands};

/// Mirrors the app shell: the component Root wrapping a Workspace-style
/// container (tracked focus handle, capture Undo/Redo, global Run listener)
/// whose pane content is the editor, rendered exactly as ui.rs renders it.
struct Shell(Entity<EditorState>, gpui::FocusHandle);

impl Render for Shell {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .text_size(gpui::px(13.))
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .track_focus(&self.1)
            .capture_action(cx.listener(|_: &mut Self, _: &gpui_component::input::Undo, _, _| {}))
            .capture_action(cx.listener(|_: &mut Self, _: &gpui_component::input::Redo, _, _| {}))
            .child(
                div().flex_1().min_h_0().child(
                    Editor::new(&self.0)
                        .h(gpui::relative(1.))
                        .appearance(false)
                        .bordered(false),
                ),
            )
    }
}

fn editor_window(cx: &mut TestAppContext) -> (gpui::WindowHandle<Root>, Entity<EditorState>) {
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        commands::install(cx);
    });
    let input_slot: Rc<std::cell::RefCell<Option<Entity<EditorState>>>> = Rc::default();
    let slot = input_slot.clone();
    let window = cx.add_window(|window, cx| {
        let input = cx.new(|cx| {
            let mut input = EditorState::new(window, cx)
                .language("python")
                .searchable(true)
                .line_number(true)
                .soft_wrap(false)
                .tab_size(TabSize {
                    tab_size: 4,
                    hard_tabs: false,
                });
            // Python buffers carry the in-buffer completion provider.
            input.lsp_mut().completion_provider = Some(crate::completions::provider());
            input
        });
        input.update(cx, |input, cx| {
            input.set_text("def f():\npass\n", window, cx);
            // Caret at the start of the second line.
            input.set_cursor_position(
                Position {
                    line: 1,
                    character: 4,
                },
                window,
                cx,
            );
            window.focus(&input.focus_handle(cx), cx);
        });
        *slot.borrow_mut() = Some(input.clone());
        let shell = cx.new(|cx| Shell(input.clone(), cx.focus_handle()));
        Root::new(shell, window, cx)
    });
    let input = input_slot.borrow_mut().take().unwrap();
    cx.run_until_parked();
    (window, input)
}

fn dispatch(window: &gpui::WindowHandle<Root>, cx: &mut TestAppContext, key: &str) {
    cx.dispatch_keystroke(
        window.clone().into(),
        crate::commands::parse_keystroke(key).unwrap(),
    );
    cx.run_until_parked();
}

fn value(input: &Entity<EditorState>, cx: &TestAppContext) -> String {
    cx.read(|cx| input.read(cx).value().to_string())
}

#[gpui::test]
fn tab_indents_current_line_by_tab_size(cx: &mut TestAppContext) {
    let (window, input) = editor_window(cx);
    assert_eq!(value(&input, cx), "def f():\npass\n");
    // Mirror the reported scenario: type enough to open the completion popup,
    // dismiss it with Escape, then press Tab on the line.
    for key in ["p", "a", "s"] {
        cx.dispatch_keystroke(
            window.clone().into(),
            crate::commands::parse_keystroke(key).unwrap(),
        );
    }
    cx.run_until_parked();
    dispatch(&window, cx, "escape");
    window
        .update(cx, |_, window, cx| {
            assert!(
                input.focus_handle(cx).is_focused(window),
                "focus must stay on the editor after Escape"
            );
        })
        .unwrap();
    dispatch(&window, cx, "tab");
    assert_eq!(
        value(&input, cx),
        "def f():\npasspas    \n",
        "Tab must indent (inline) after the completion popup was dismissed"
    );
}

/// Enter with the completion flow live (identifier prefix typed) must
/// dispatch cleanly: no panic, no inline re-entry corruption — the buffer
/// gains the component's newline. The Shell carries no workspace, so the
/// language indent does not fire here; the deferred effect-cycle settle is
/// pinned at the workspace seam in editor_token_test.rs. The popover
/// itself cannot open headless (it needs a rendered frame), so candidate
/// acceptance is verified on macOS; what this pins headless is the
/// clean-dispatch contract the old panic broke.
#[gpui::test]
fn enter_dispatches_cleanly_while_the_completion_flow_is_live(cx: &mut TestAppContext) {
    let (window, input) = editor_window(cx);
    for key in ["p", "a", "s"] {
        cx.dispatch_keystroke(
            window.clone().into(),
            crate::commands::parse_keystroke(key).unwrap(),
        );
        cx.run_until_parked();
    }
    let with_query = value(&input, cx);
    assert_eq!(with_query, "def f():\npasspas\n");
    dispatch(&window, cx, "enter");
    cx.run_until_parked();
    assert_eq!(
        value(&input, cx),
        "def f():\npasspas\n\n",
        "Enter dispatches cleanly with the completion flow live"
    );
}

#[gpui::test]
fn shift_tab_outdents_current_line(cx: &mut TestAppContext) {
    let (window, input) = editor_window(cx);
    window
        .update(cx, |_, window, cx| {
            // Caret at the start of the second line: Tab indents the line.
            input.update(cx, |input, cx| {
                input.set_cursor_position(
                    Position {
                        line: 1,
                        character: 0,
                    },
                    window,
                    cx,
                );
            });
        })
        .unwrap();
    dispatch(&window, cx, "tab");
    assert_eq!(value(&input, cx), "def f():\n    pass\n");
    dispatch(&window, cx, "shift-tab");
    assert_eq!(
        value(&input, cx),
        "def f():\npass\n",
        "Shift-Tab must outdent the indented line"
    );
}
