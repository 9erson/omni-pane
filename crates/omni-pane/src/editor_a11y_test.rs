//! What a screen reader is given for editor tabs, their view modes, the find
//! bar, completions, the JSON tree and read-only files (#682).

use gpui::{AccessibleAction, Focusable as _, Role, TestAppContext};

use crate::accessibility_tree::{AccessibilityTree, open_workspace};
use crate::command_registry::palette_label;
use crate::commands::Command;
use crate::editor_find::FindVerb;

fn file(dir: &tempfile::TempDir, name: &str, text: &str) -> std::path::PathBuf {
    let path = dir.path().canonicalize().unwrap().join(name);
    std::fs::write(&path, text).unwrap();
    path
}

type Window = gpui::WindowHandle<gpui_component::Root>;
type Workspace = gpui::Entity<crate::Workspace>;

fn run(window: Window, workspace: &Workspace, command: Command, cx: &mut TestAppContext) {
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| ws.run(command, w, cx))
        })
        .unwrap();
    cx.run_until_parked();
}

fn focus_editor(window: Window, workspace: &Workspace, cx: &mut TestAppContext) {
    window
        .update(cx, |_, w, cx| {
            let editor = workspace
                .read(cx)
                .active_view()
                .unwrap()
                .as_editor()
                .unwrap()
                .clone();
            w.focus(&editor.read(cx).focus_handle(cx), cx);
        })
        .unwrap();
    cx.run_until_parked();
}

#[gpui::test]
fn the_editor_is_a_text_area_named_after_its_document(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (window, workspace) = open_workspace(vec![file(&dir, "notes.txt", "one\ntwo\n")], cx);
    focus_editor(window, &workspace, cx);
    let tree = AccessibilityTree::connect(window, cx);
    let editor = tree.node(Role::MultilineTextInput, "notes.txt");
    assert_eq!(editor.property("value"), "one\ntwo\n");
    assert!(editor.offers(AccessibleAction::SetValue));
    let runs: Vec<_> = tree
        .within(Role::MultilineTextInput, "notes.txt")
        .all(Role::TextRun)
        .iter()
        .map(|run| run.property("value").as_str().unwrap().to_owned())
        .collect();
    assert_eq!(runs, ["one\n", "two\n", ""]);
    assert!(tree.focused().unwrap().is(Role::MultilineTextInput));
    tree.within(Role::Region, "Pane")
        .assert_actionable_nodes_are_named();
}

#[gpui::test]
fn above_one_mebibyte_only_an_excerpt_is_read_and_it_cannot_be_replaced(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let text = "line of text\n".repeat(90_000);
    assert!(text.len() > 1024 * 1024);
    let (window, _) = open_workspace(vec![file(&dir, "big.txt", &text)], cx);
    let tree = AccessibilityTree::connect(window, cx);
    let editor = tree.node(Role::MultilineTextInput, "big.txt");
    assert!(editor.property("value").is_null());
    assert!(!editor.offers(AccessibleAction::SetValue));
    let exposed: usize = tree
        .within(Role::MultilineTextInput, "big.txt")
        .all(Role::TextRun)
        .iter()
        .map(|run| run.property("value").as_str().unwrap().len())
        .sum();
    assert!(exposed > 0 && exposed <= 4 * 1024, "{exposed}");
}

#[gpui::test]
fn view_modes_are_named_and_report_the_selected_one(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (window, workspace) = open_workspace(vec![file(&dir, "readme.md", "# Title\n")], cx);
    let selected = |tree: &AccessibilityTree| {
        tree.all(Role::RadioButton)
            .iter()
            .map(|mode| (mode.name().unwrap(), mode.property("toggled") == "True"))
            .collect::<Vec<_>>()
    };
    let tree = AccessibilityTree::connect(window, cx);
    let before = selected(&tree);
    assert_eq!(before.len(), 3, "{}", tree.outline());
    assert!(before[0].1 && !before[2].1, "{before:?}");
    tree.within(Role::Region, "Pane")
        .assert_actionable_nodes_are_named();
    run(window, &workspace, Command::SplitMarkdown, cx);
    let after = selected(&AccessibilityTree::read(window, cx));
    assert!(!after[0].1 && after[2].1, "{after:?}");
}

#[gpui::test]
fn the_json_tree_reports_level_and_expanded_state(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = file(&dir, "data.json", r#"{"outer":{"inner":1}}"#);
    let (window, workspace) = open_workspace(vec![path], cx);
    run(window, &workspace, Command::ShowJsonTree, cx);
    AccessibilityTree::connect(window, cx);
    // The preview parses a moment after the text settles.
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(500));
    let tree = AccessibilityTree::read(window, cx);
    tree.node(Role::Tree, "data.json");
    let rows = tree.all(Role::TreeItem);
    assert!(!rows.is_empty(), "{}", tree.outline());
    assert!(rows.iter().all(|row| !row.property("level").is_null()));
    assert!(rows.iter().any(|row| !row.property("expanded").is_null()));
    tree.within(Role::Region, "Pane")
        .assert_actionable_nodes_are_named();
}

#[gpui::test]
fn the_find_bar_is_named_and_states_the_current_match(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (window, workspace) = open_workspace(vec![file(&dir, "a.txt", "ab ab ab\n")], cx);
    focus_editor(window, &workspace, cx);
    run(window, &workspace, Command::EditorFind(FindVerb::Open), cx);
    cx.simulate_input(window.into(), "ab");
    let tree = AccessibilityTree::connect(window, cx);
    tree.node(Role::TextInput, "Find");
    tree.node(Role::TextInput, "Replace with");
    for verb in [
        FindVerb::Previous,
        FindVerb::Next,
        FindVerb::ToggleCase,
        FindVerb::Replace,
        FindVerb::ReplaceAll,
        FindVerb::Close,
    ] {
        tree.node(
            Role::Button,
            palette_label(&Command::EditorFind(verb)).unwrap(),
        );
    }
    tree.node(Role::Status, "1 of 3");
    let case = palette_label(&Command::EditorFind(FindVerb::ToggleCase)).unwrap();
    assert_eq!(tree.node(Role::Button, case).property("toggled"), "False");
    tree.within(Role::Region, "Pane")
        .assert_actionable_nodes_are_named();

    run(window, &workspace, Command::EditorFind(FindVerb::Next), cx);
    run(
        window,
        &workspace,
        Command::EditorFind(FindVerb::ToggleCase),
        cx,
    );
    let tree = AccessibilityTree::read(window, cx);
    assert!(
        tree.find(Role::Status, "1 of 3").is_none() || tree.find(Role::Status, "2 of 3").is_none()
    );
    assert_eq!(tree.node(Role::Button, case).property("toggled"), "True");
}

#[gpui::test]
fn completions_report_the_highlighted_item_and_position(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (window, workspace) = open_workspace(vec![file(&dir, "a.py", "")], cx);
    focus_editor(window, &workspace, cx);
    let tree = AccessibilityTree::connect(window, cx);
    assert!(tree.all(Role::ListItem).is_empty());
    for letter in ["r", "e", "t"] {
        cx.simulate_input(window.into(), letter);
        cx.run_until_parked();
    }
    let tree = AccessibilityTree::read(window, cx);
    let items = tree.all(Role::ListItem);
    assert!(!items.is_empty(), "{}", tree.outline());
    assert_eq!(items[0].property("selected"), true, "{}", tree.outline());
    assert_eq!(items[0].property("position_in_set"), 1);
    assert_eq!(items[0].property("size_of_set"), items.len());
    assert_eq!(tree.all(Role::List).len(), 1);
    let editor_is_focused = window
        .update(cx, |_, w, cx| {
            let ws = workspace.read(cx);
            let editor = ws.active_view().unwrap().as_editor().unwrap();
            editor.read(cx).focus_handle(cx).is_focused(w)
        })
        .unwrap();
    assert!(editor_is_focused);
    tree.within(Role::Region, "Pane")
        .assert_actionable_nodes_are_named();
}

#[gpui::test]
fn a_large_file_says_it_is_read_only(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join("data.bin");
    std::fs::write(&path, [0u8, 159, 146, 150].repeat(64)).unwrap();
    let (window, _) = open_workspace(vec![path], cx);
    cx.run_until_parked();
    let tree = AccessibilityTree::connect(window, cx);
    tree.node(Role::MultilineTextInput, "data.bin, read-only");
}

/// GPUI gives tests no way to send `SetValue`; this is the call the
/// component makes for it.
#[gpui::test]
fn text_replaced_by_assistive_technology_is_unsaved_and_undoable(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = file(&dir, "notes.txt", "before\n");
    let (window, workspace) = open_workspace(vec![path.clone()], cx);
    focus_editor(window, &workspace, cx);
    AccessibilityTree::connect(window, cx);
    let state = |cx: &mut TestAppContext| {
        workspace.read_with(cx, |ws, cx| {
            let tab = ws.state.current();
            let (input, doc) = ws.editor_tab(tab).unwrap();
            (
                input.read(cx).value().to_string(),
                ws.buffers.text(doc).unwrap().to_owned(),
                ws.dirty(tab, cx),
            )
        })
    };
    window
        .update(cx, |_, w, cx| {
            let input = workspace.read(cx).active_view().unwrap().as_editor();
            input
                .unwrap()
                .clone()
                .update(cx, |input, cx| input.replace_all("after\n", w, cx));
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(state(cx), ("after\n".into(), "after\n".into(), true));
    let tree = AccessibilityTree::read(window, cx);
    assert_eq!(
        tree.node(Role::MultilineTextInput, "notes.txt")
            .property("value"),
        "after\n"
    );
    cx.simulate_keystrokes(window.into(), "cmd-z");
    cx.run_until_parked();
    assert_eq!(state(cx), ("before\n".into(), "before\n".into(), false));
    assert_eq!(std::fs::read_to_string(path).unwrap(), "before\n");
}

/// Prints what a keystroke costs, with and without a screen reader, either side
/// of the 1 MiB limit:
/// `cargo test --release -p omni-pane typing_timings -- --ignored --nocapture`.
#[gpui::test]
#[ignore = "prints timings"]
fn typing_timings(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    for (name, bytes) in [("under.txt", 1_000_000), ("over.txt", 4_000_000)] {
        for connected in [false, true] {
            let text = "line of text to type in\n".repeat(bytes / 24);
            let (window, workspace) = open_workspace(vec![file(&dir, name, &text)], cx);
            focus_editor(window, &workspace, cx);
            if connected {
                AccessibilityTree::connect(window, cx);
            }
            let mut samples: Vec<_> = (0..30)
                .map(|_| {
                    let start = std::time::Instant::now();
                    cx.simulate_input(window.into(), "x");
                    cx.run_until_parked();
                    start.elapsed()
                })
                .collect();
            samples.sort();
            eprintln!(
                "{name} {} bytes, screen reader {connected}: median {:?}, p95 {:?}",
                text.len(),
                samples[15],
                samples[28]
            );
        }
    }
}

/// A long outline scrolls. Its rows once shrank to their padding instead.
#[gpui::test]
fn a_long_markdown_outline_keeps_its_row_height(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let text = "# Heading\n\n- [ ] task\n\n".repeat(60);
    let (window, workspace) = open_workspace(vec![file(&dir, "long.md", &text)], cx);
    run(window, &workspace, Command::SplitMarkdown, cx);
    // The preview parses a moment after the text settles.
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(500));
    cx.run_until_parked();
    workspace.update(cx, |ws, cx| ws.toggle_markdown_outline(cx));
    cx.run_until_parked();
    let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
    for row in ["md-heading-row", "md-task-row"] {
        let height = visual.debug_bounds(row).expect(row).size.height;
        assert!(height > gpui::px(15.), "{row} is {height:?} high");
    }
}
