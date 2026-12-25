//! What a screen reader finds in a window: its title and main regions, and
//! that connecting one leaves the user's work alone.

use gpui::{AccessibleAction, Focusable as _, Role, TestAppContext, prelude::*};

use crate::accessibility_tree::{AccessibilityTree, open_workspace};
use crate::commands::Command;

fn text_file(dir: &tempfile::TempDir, name: &str) -> std::path::PathBuf {
    let path = dir.path().canonicalize().unwrap().join(name);
    std::fs::write(&path, "hello\n").unwrap();
    path
}

#[gpui::test]
fn a_window_exposes_its_title_and_main_regions(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (window, workspace) = open_workspace(vec![text_file(&dir, "notes.txt")], cx);
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| {
                for (open, command) in [
                    (ws.state.explorer(), Command::Explorer),
                    (ws.state.inspector(), Command::Inspector),
                ] {
                    if !open {
                        ws.run(command, w, cx);
                    }
                }
            })
        })
        .unwrap();
    let tree = AccessibilityTree::connect(window, cx);
    assert_eq!(tree.root().name().as_deref(), Some("notes.txt — Omni Pane"));
    let regions: Vec<_> = tree
        .all(Role::Region)
        .iter()
        .map(|region| region.name().unwrap())
        .collect();
    assert_eq!(
        regions,
        ["Title Strip", "Explorer", "Pane", "Footer", "Inspector"]
    );
}

#[gpui::test]
fn split_panes_are_separate_regions(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (window, workspace) = open_workspace(vec![text_file(&dir, "notes.txt")], cx);
    run(window, &workspace, Command::SplitRight, cx);
    let tree = AccessibilityTree::connect(window, cx);
    for pane in ["Pane 1 of 2", "Pane 2 of 2"] {
        tree.within(Role::Region, pane).node(Role::Region, "Footer");
    }
}

#[gpui::test]
fn no_tree_is_built_until_a_screen_reader_connects(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (window, workspace) = open_workspace(vec![text_file(&dir, "notes.txt")], cx);
    run(window, &workspace, Command::SplitRight, cx);
    assert!(AccessibilityTree::built(window, cx).is_none());
    AccessibilityTree::connect(window, cx);
    assert!(AccessibilityTree::built(window, cx).is_some());
}

#[gpui::test]
fn connecting_a_screen_reader_keeps_focus_draft_and_layout(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = text_file(&dir, "notes.txt");
    let (window, workspace) = open_workspace(vec![path.clone()], cx);
    run(window, &workspace, Command::SplitRight, cx);
    let state = |cx: &mut TestAppContext| {
        window
            .update(cx, |_, w, cx| {
                let ws = workspace.read(cx);
                let editor = ws.active_view().unwrap().as_editor().unwrap().read(cx);
                (
                    editor.focus_handle(cx).is_focused(w),
                    editor.value().to_string(),
                    ws.dirty(ws.state.current(), cx),
                    format!("{:?}", ws.state.layout()),
                )
            })
            .unwrap()
    };
    window
        .update(cx, |_, w, cx| {
            let ws = workspace.read(cx);
            let editor = ws.active_view().unwrap().as_editor().unwrap().clone();
            w.focus(&editor.read(cx).focus_handle(cx), cx);
        })
        .unwrap();
    cx.simulate_input(window.into(), "draft ");
    let before = state(cx);
    assert!(
        before.0 && before.2 && before.1.contains("draft "),
        "{before:?}"
    );
    let tree = AccessibilityTree::connect(window, cx);
    assert_eq!(state(cx), before);
    assert!(tree.focused().unwrap().is(Role::MultilineTextInput));
    cx.simulate_input(window.into(), "more ");
    assert!(state(cx).1.contains("draft more "));
    assert_eq!(std::fs::read_to_string(path).unwrap(), "hello\n");
}

/// The check the surface tickets rely on fails for a nameless control, and
/// accepts the names controls get from a label or from their text.
#[gpui::test]
fn the_name_check_finds_a_nameless_control(cx: &mut TestAppContext) {
    struct Controls;
    impl Render for Controls {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            _: &mut gpui::Context<Self>,
        ) -> impl IntoElement {
            let control =
                |id: &'static str| gpui::div().id(id).role(Role::Button).on_click(|_, _, _| {});
            let group =
                |name: &'static str| gpui::div().id(name).role(Role::Group).aria_label(name);
            gpui::div()
                .child(
                    group("named")
                        .child(control("label").aria_label("Close"))
                        .child(
                            control("text")
                                .child(gpui::Text::new("save-text".into(), "Save".into())),
                        ),
                )
                .child(group("nameless").child(control("nothing").child("×")))
        }
    }
    let window = cx.add_window(|_, _| Controls);
    let tree = AccessibilityTree::connect(window, cx);
    let named = tree.within(Role::Group, "named");
    named.assert_actionable_nodes_are_named();
    assert!(
        named
            .node(Role::Button, "Save")
            .offers(AccessibleAction::Click)
    );
    let nameless = tree.within(Role::Group, "nameless");
    let check = std::panic::AssertUnwindSafe(|| nameless.assert_actionable_nodes_are_named());
    assert!(std::panic::catch_unwind(check).is_err());
}

fn run(
    window: gpui::WindowHandle<gpui_component::Root>,
    workspace: &gpui::Entity<crate::Workspace>,
    command: Command,
    cx: &mut TestAppContext,
) {
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| ws.run(command, w, cx))
        })
        .unwrap();
    cx.run_until_parked();
}
