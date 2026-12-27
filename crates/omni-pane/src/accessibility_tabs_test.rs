//! What a screen reader finds on the tab strips, split panes and title strip.

use crate::accessibility_tree::Opened;
use gpui::{AccessibleAction, Focusable as _, Role, TestAppContext};

use crate::accessibility_tree::{AccessibilityTree, open_workspace};
use crate::commands::Command;

fn open(names: &[&str], cx: &mut TestAppContext) -> Opened {
    let dir = tempfile::tempdir().unwrap();
    let paths = names
        .iter()
        .map(|name| {
            let path = dir.path().canonicalize().unwrap().join(name);
            std::fs::write(&path, "hello\n").unwrap();
            path
        })
        .collect();
    let (window, workspace) = open_workspace(paths, cx);
    (dir, window, workspace)
}

fn update(
    opened: &Opened,
    cx: &mut TestAppContext,
    f: impl FnOnce(&mut crate::Workspace, &mut gpui::Window, &mut gpui::Context<crate::Workspace>),
) {
    opened
        .1
        .update(cx, |_, w, cx| opened.2.update(cx, |ws, cx| f(ws, w, cx)))
        .unwrap();
    cx.run_until_parked();
}

#[gpui::test]
fn tabs_report_title_position_count_and_selection(cx: &mut TestAppContext) {
    let opened = open(&["a.txt", "b.txt"], cx);
    let tree = AccessibilityTree::connect(opened.1, cx);
    let list = tree.within(Role::TabList, "Tabs");
    let tabs: Vec<_> = list
        .all(Role::Tab)
        .iter()
        .map(|tab| {
            (
                tab.name().unwrap(),
                tab.property("position_in_set").as_u64().unwrap(),
                tab.property("size_of_set").as_u64().unwrap(),
                tab.property("selected").as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        tabs,
        [
            ("a.txt".to_string(), 1, 2, false),
            ("b.txt".to_string(), 2, 2, true)
        ]
    );
    assert!(
        list.node(Role::Tab, "a.txt")
            .offers(AccessibleAction::Click)
    );
}

#[gpui::test]
fn unsaved_and_pinned_are_said_in_words(cx: &mut TestAppContext) {
    let opened = open(&["a.txt"], cx);
    opened
        .1
        .update(cx, |_, w, cx| {
            let ws = opened.2.read(cx);
            let editor = ws.active_view().unwrap().as_editor().unwrap().clone();
            w.focus(&editor.read(cx).focus_handle(cx), cx);
        })
        .unwrap();
    cx.simulate_input(opened.1.into(), "draft ");
    let tree = AccessibilityTree::connect(opened.1, cx);
    tree.node(Role::Tab, "a.txt, unsaved");
    update(&opened, cx, |ws, w, cx| ws.run(Command::Pin, w, cx));
    let tree = AccessibilityTree::read(opened.1, cx);
    tree.node(Role::Tab, "a.txt, unsaved, pinned");
}

#[gpui::test]
fn tab_and_title_strip_buttons_are_named_after_their_commands(cx: &mut TestAppContext) {
    let opened = open(&["a.txt"], cx);
    let tree = AccessibilityTree::connect(opened.1, cx);
    let strip = tree.within(Role::Region, "Title Strip");
    strip.node(Role::Button, "Toggle Explorer (⌘B)");
    strip.node(Role::Button, "Toggle Inspector (⌥⌘B)");
    strip.assert_actionable_nodes_are_named();
    let list = tree.within(Role::TabList, "Tabs");
    for name in ["Close Tab (⌘W)", "Pin Tab", "Rename"] {
        assert!(
            list.node(Role::Button, name)
                .offers(AccessibleAction::Click),
            "{name}"
        );
    }
    list.assert_actionable_nodes_are_named();
    let pane = tree.within(Role::Region, "Pane");
    for name in ["New Tab (⌘T)", "New Tab Menu", "Tab Actions"] {
        pane.node(Role::Button, name);
    }
}

#[gpui::test]
fn split_panes_report_which_one_has_focus(cx: &mut TestAppContext) {
    let opened = open(&["a.txt"], cx);
    update(&opened, cx, |ws, w, cx| ws.run(Command::SplitRight, w, cx));
    let tree = AccessibilityTree::connect(opened.1, cx);
    let focused = |tree: &AccessibilityTree| {
        ["Pane 1 of 2", "Pane 2 of 2"].map(|name| tree.node(Role::Region, name).contains_focus())
    };
    assert_eq!(focused(&tree), [false, true]);
    update(&opened, cx, |ws, w, cx| {
        ws.run(Command::FocusPreviousPane, w, cx)
    });
    let tree = AccessibilityTree::read(opened.1, cx);
    assert_eq!(focused(&tree), [true, false]);
}

#[gpui::test]
fn inline_tab_rename_is_a_named_text_field(cx: &mut TestAppContext) {
    let opened = open(&["a.txt"], cx);
    update(&opened, cx, |ws, w, cx| {
        let id = ws.state.current();
        let path = ws.path(id).unwrap().clone();
        ws.start_inline_rename(crate::RenameTarget::Tab(id), path, w, cx);
    });
    let tree = AccessibilityTree::connect(opened.1, cx);
    let field = tree
        .within(Role::TabList, "Tabs")
        .node(Role::TextInput, "Rename")
        .property("value")
        .clone();
    assert_eq!(field, "a.txt");
}

#[gpui::test]
fn resize_handles_are_named_splitters(cx: &mut TestAppContext) {
    let opened = open(&["a.txt"], cx);
    update(&opened, cx, |ws, w, cx| {
        if !ws.state.explorer() {
            ws.run(Command::Explorer, w, cx);
        }
        if !ws.state.inspector() {
            ws.run(Command::Inspector, w, cx);
        }
        ws.run(Command::SplitDown, w, cx);
    });
    let tree = AccessibilityTree::connect(opened.1, cx);
    for (name, orientation) in [
        ("Resize Explorer", "Vertical"),
        ("Resize Inspector", "Vertical"),
        ("Resize Panes", "Horizontal"),
    ] {
        let handle = tree.node(Role::Splitter, name);
        assert_eq!(handle.property("orientation"), orientation, "{name}");
    }
}

#[gpui::test]
fn back_and_forward_are_named_buttons(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let (window, _workspace) = open_workspace(vec![dir.path().canonicalize().unwrap()], cx);
    let tree = AccessibilityTree::connect(window, cx);
    let pane = tree.within(Role::Region, "Pane");
    for name in ["Back (⌘[)", "Forward (⌘])"] {
        pane.node(Role::Button, name);
    }
    assert!(
        pane.node(Role::Button, "Enclosing Folder (⌘↑)")
            .offers(AccessibleAction::Click)
    );
}

/// Which tab's focus indicator is drawn: exactly the current tab's.
fn assert_indicator_on_current(opened: &Opened, cx: &mut TestAppContext) {
    let (tabs, current) = opened.2.update(cx, |ws, _| {
        let tabs: Vec<_> = ws.state.tabs().keys().copied().collect();
        (tabs, ws.state.current())
    });
    let mut window = gpui::VisualTestContext::from_window(opened.1.into(), cx);
    let drawn: Vec<_> = tabs
        .into_iter()
        .filter(|tab| {
            let selector = Box::leak(format!("tab-focus-{tab}").into_boxed_str());
            window.debug_bounds(selector).is_some()
        })
        .collect();
    assert_eq!(drawn, [current]);
}

#[gpui::test]
fn only_the_focused_panes_active_tab_carries_the_indicator(cx: &mut TestAppContext) {
    let opened = open(&["a.txt", "b.txt"], cx);
    for command in [
        Command::SplitRight,
        Command::FocusPreviousPane,
        Command::SplitDown,
        Command::Close,
        Command::Inspector,
    ] {
        update(&opened, cx, |ws, w, cx| ws.run(command, w, cx));
        assert_indicator_on_current(&opened, cx);
    }
}
