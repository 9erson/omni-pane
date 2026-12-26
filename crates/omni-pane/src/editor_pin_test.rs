//! Editor behaviour pinned before the GPUI upgrade (#675): pairing, indent,
//! history, completions, line numbers and soft wrap, driven by real
//! keystrokes and read back through the live editor.

use std::ops::Range;

use gpui::{AppContext as _, Bounds, Entity, EntityInputHandler as _, TestAppContext};
use gpui_component::{
    Root,
    input::{EditorState, Enter},
};
use omni_core::{Settings, Store};

use crate::{Database, Preferences, Workspace};

struct Editor {
    window: gpui::WindowHandle<Root>,
    workspace: Entity<Workspace>,
    input: Entity<EditorState>,
    _dir: tempfile::TempDir,
}

/// A focused editor on a file called `name`, with the caret at the start.
fn editor(name: &str, text: &str, settings: Settings, cx: &mut TestAppContext) -> Editor {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    std::fs::write(&path, text).unwrap();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(settings));
        cx.set_global(Database(
            Store::open(std::path::Path::new(":memory:")).unwrap(),
        ));
        crate::commands::install(cx);
    });
    let mut slot = None;
    let window = cx.add_window(|window, cx| {
        let workspace =
            cx.new(|cx| Workspace::new(1, omni_core::Session::default(), vec![path], window, cx));
        slot = Some(workspace.clone());
        Root::new(workspace, window, cx)
    });
    let workspace = slot.expect("workspace captured");
    cx.run_until_parked();
    let input = window
        .update(cx, |_, w, cx| {
            let ws = workspace.read(cx);
            let (input, _) = ws.editor_tab(ws.state.current()).expect("editor tab");
            input.update(cx, |input, cx| input.focus(w, cx));
            input
        })
        .unwrap();
    cx.run_until_parked();
    Editor {
        window,
        workspace,
        input,
        _dir: dir,
    }
}

impl Editor {
    fn keys(&self, keys: &str, cx: &mut TestAppContext) {
        cx.simulate_keystrokes(self.window.into(), keys);
        cx.run_until_parked();
    }

    fn select(&self, bytes: Range<usize>, cx: &mut TestAppContext) {
        self.input
            .update(cx, |input, cx| input.set_selected_range(bytes, cx));
    }

    fn text(&self, cx: &mut TestAppContext) -> String {
        self.input
            .read_with(cx, |input, _| input.value().to_string())
    }

    /// The selection in UTF-16 units; the fixtures here are ASCII.
    fn selection(&self, cx: &mut TestAppContext) -> Range<usize> {
        self.window
            .update(cx, |_, w, cx| {
                self.input.update(cx, |input, cx| {
                    input.selected_text_range(true, w, cx).unwrap().range
                })
            })
            .unwrap()
    }

    /// Where the character at `offset` is drawn, relative to the text area.
    fn position(&self, offset: usize, cx: &mut TestAppContext) -> (f32, f32) {
        self.window.update(cx, |_, w, _| w.refresh()).unwrap();
        cx.run_until_parked();
        self.window
            .update(cx, |_, w, cx| {
                self.input.update(cx, |input, cx| {
                    let origin = input
                        .bounds_for_range(offset..offset, Bounds::default(), w, cx)
                        .expect("laid out")
                        .origin;
                    (origin.x.into(), origin.y.into())
                })
            })
            .unwrap()
    }
}

#[gpui::test]
fn each_typed_opener_gets_exactly_one_closer(cx: &mut TestAppContext) {
    let editor = editor("note.txt", "", Settings::default(), cx);
    editor.keys("( [ { \" '", cx);
    assert_eq!(editor.text(cx), "([{\"''\"}])");
    assert_eq!(
        editor.selection(cx),
        5..5,
        "the caret is inside the last pair"
    );
}

#[gpui::test]
fn typing_an_opener_over_a_selection_keeps_the_inner_text_selected(cx: &mut TestAppContext) {
    let editor = editor("note.txt", "abc", Settings::default(), cx);
    editor.select(0..3, cx);
    editor.keys("(", cx);
    assert_eq!(editor.text(cx), "(abc)");
    assert_eq!(editor.selection(cx), 1..4);
}

#[gpui::test]
fn tab_indents_by_two_spaces_and_shift_tab_removes_them(cx: &mut TestAppContext) {
    let editor = editor("note.txt", "one\ntwo\n", Settings::default(), cx);
    editor.keys("tab", cx);
    assert_eq!(editor.text(cx), "  one\ntwo\n");
    editor.keys("shift-tab", cx);
    assert_eq!(editor.text(cx), "one\ntwo\n");
}

#[gpui::test]
fn tab_in_a_python_file_indents_by_four_spaces(cx: &mut TestAppContext) {
    let editor = editor("note.py", "x", Settings::default(), cx);
    editor.keys("tab", cx);
    assert_eq!(editor.text(cx), "    x");
}

#[gpui::test]
fn tab_characters_show_wide_without_widening_the_indent(cx: &mut TestAppContext) {
    let editor = editor("note.txt", "a\tb\n", Settings::default(), cx);
    let start = editor.position(0, cx).0;
    let letter = editor.position(1, cx).0 - start;
    let after_tab = editor.position(2, cx).0 - start;
    assert!(after_tab > 3.0 * letter, "{after_tab} is not a wide tab");
    editor.keys("tab", cx);
    assert_eq!(editor.text(cx), "  a\tb\n");
    editor.keys("shift-tab", cx);
    assert_eq!(editor.text(cx), "a\tb\n");
}

#[gpui::test]
fn return_keeps_the_previous_indent(cx: &mut TestAppContext) {
    let editor = editor("note.txt", "  a", Settings::default(), cx);
    editor.select(3..3, cx);
    editor.keys("enter b", cx);
    assert_eq!(editor.text(cx), "  a\n  b");
}

#[gpui::test]
fn command_return_breaks_the_line_too(cx: &mut TestAppContext) {
    let editor = editor("note.txt", "  a", Settings::default(), cx);
    editor.select(3..3, cx);
    editor.keys("cmd-enter b", cx);
    assert_eq!(editor.text(cx), "  a\n  b");
}

/// The component binds ⌘⇧F to its own Replace in every text field.
#[gpui::test]
fn find_across_roots_keeps_its_key_in_an_editor(cx: &mut TestAppContext) {
    let editor = editor("note.txt", "a", Settings::default(), cx);
    editor.keys("cmd-shift-f", cx);
    editor.workspace.read_with(cx, |ws, _| {
        assert!(matches!(
            ws.overlay,
            Some(crate::commands::Overlay::FindRoots(_))
        ));
    });
}

#[gpui::test]
fn an_editor_has_one_caret(cx: &mut TestAppContext) {
    let editor = editor("note.txt", "one\ntwo\nthree\n", Settings::default(), cx);
    editor.keys("cmd-alt-down ctrl-alt-down", cx);
    let bounds = editor.input.read_with(cx, |input, _| input.input_bounds());
    let mut visual = gpui::VisualTestContext::from_window(editor.window.into(), cx);
    visual.simulate_click(
        bounds.origin + gpui::point(gpui::px(90.), gpui::px(40.)),
        gpui::Modifiers::alt(),
    );
    cx.run_until_parked();
    let carets = editor.input.read_with(cx, |input, _| input.selections());
    assert_eq!(carets.len(), 1);
    assert!(carets[0].0.start > 0, "the click moved it: {carets:?}");
}

#[gpui::test]
fn undo_and_redo_keys_step_through_an_edit(cx: &mut TestAppContext) {
    let editor = editor("note.txt", "base", Settings::default(), cx);
    editor.keys("x", cx);
    assert_eq!(editor.text(cx), "xbase");
    editor.keys("cmd-z", cx);
    assert_eq!(editor.text(cx), "base");
    editor.keys("cmd-shift-z", cx);
    assert_eq!(editor.text(cx), "xbase");
}

/// Dispatches Return's action rather than the keystroke: the component lets
/// the event propagate, and the test platform (unlike AppKit) then types a
/// newline after the accepted word.
#[gpui::test]
fn return_accepts_a_python_completion(cx: &mut TestAppContext) {
    let editor = editor("note.py", "", Settings::default(), cx);
    editor.keys("r e t", cx);
    cx.dispatch_action(
        editor.window.into(),
        Enter {
            secondary: false,
            shift: false,
        },
    );
    cx.run_until_parked();
    assert_eq!(editor.text(cx), "return");
}

#[gpui::test]
fn plain_text_offers_no_completion(cx: &mut TestAppContext) {
    let editor = editor("note.txt", "", Settings::default(), cx);
    editor.keys("r e t", cx);
    editor.keys("enter", cx);
    assert_eq!(editor.text(cx), "ret\n");
}

#[gpui::test]
fn the_line_number_setting_shows_and_hides_the_gutter(cx: &mut TestAppContext) {
    let settings = Settings {
        line_numbers: true,
        ..Default::default()
    };
    let editor = editor("note.txt", "a\n", settings, cx);
    assert!(
        editor.position(0, cx).0 > 0.0,
        "text starts after the gutter"
    );
    set_view_options(&editor, false, cx);
    assert_eq!(editor.position(0, cx).0, 0.0);
}

/// #733: every tab starts wrapped, and the one command the toolbar and ⌘K
/// run folds and unfolds this tab's long line.
#[gpui::test]
fn toggle_word_wrap_folds_and_unfolds_a_long_line(cx: &mut TestAppContext) {
    let line = "word ".repeat(200);
    let editor = editor("note.txt", &line, Settings::default(), cx);
    let (start, end) = (editor.position(0, cx), editor.position(1000, cx));
    assert!(end.1 > start.1, "the end of the line is on a later row");

    editor
        .window
        .update(cx, |_, w, cx| {
            editor.workspace.update(cx, |ws, cx| {
                ws.run(crate::commands::Command::ToggleWordWrap, w, cx)
            });
        })
        .unwrap();
    cx.run_until_parked();
    let (start, end) = (editor.position(0, cx), editor.position(1000, cx));
    assert_eq!(end.1, start.1, "one row without wrap");

    // Unrelated editor settings never touch the tab's wrapping choice.
    set_view_options(&editor, true, cx);
    let (start, end) = (editor.position(0, cx), editor.position(1000, cx));
    assert_eq!(end.1, start.1, "line numbers do not re-wrap");
}

fn set_view_options(editor: &Editor, line_numbers: bool, cx: &mut TestAppContext) {
    editor
        .window
        .update(cx, |_, w, cx| {
            editor.workspace.update(cx, |ws, cx| {
                ws.settings.line_numbers = line_numbers;
                ws.apply_editor_settings(w, cx);
            })
        })
        .unwrap();
    cx.run_until_parked();
}
