//! One row at any width, reached and read without a pointer (#715).

use gpui::{Role, TestAppContext, VisualTestContext, px, size};
use omni_core::Id;
use omni_core::pane_menu::{MenuDescriptor, MenuEntry};

use super::row::Stop;
use crate::accessibility_tree::AccessibilityTree;
use crate::command_offer_test::{Harness, folder, open};
use crate::commands::Command;

fn markdown(cx: &mut TestAppContext, tag: &str) -> Harness {
    let dir = folder(tag, &[("a.md", b"# One\n\ntext\n")]);
    let h = open(cx, vec![dir.join("a.md")]);
    h.run(cx, Command::EditMarkdownSource);
    h
}

fn resize(h: &Harness, cx: &mut TestAppContext, width: f32) {
    let visual = VisualTestContext::from_window(h.window.into(), cx);
    visual.simulate_resize(size(px(width), px(600.)));
    visual.run_until_parked();
}

fn keys(h: &Harness, cx: &mut TestAppContext, keys: &str) {
    let mut visual = VisualTestContext::from_window(h.window.into(), cx);
    visual.simulate_keystrokes(keys);
    visual.run_until_parked();
}

fn stops(h: &Harness, cx: &mut TestAppContext, tab: Id) -> Vec<Stop> {
    cx.update(|cx| {
        let nav = h.workspace.read(cx).toolbar_nav.borrow()[&tab].clone();
        nav.stops.borrow().clone()
    })
}

fn current(h: &Harness, cx: &mut TestAppContext, tab: Id) -> Option<Stop> {
    cx.update(|cx| {
        h.workspace.read(cx).toolbar_nav.borrow()[&tab]
            .current
            .get()
    })
}

fn menu(h: &Harness, cx: &mut TestAppContext, tab: Id, id: &str) -> MenuDescriptor<Command> {
    h.window
        .update(cx, |_, window, cx| {
            h.workspace.read(cx).tool_menu(tab, id, window, cx).unwrap()
        })
        .unwrap()
}

const MORE: Stop = Stop::Group("more");
const TRANSFORM: Stop = Stop::Group("transform");
const UNDO: Stop = Stop::Tool(Command::Undo);
/// #733: the wrap control sits between Redo and the groups.
const WRAP: Stop = Stop::Tool(Command::ToggleWordWrap);

#[gpui::test]
fn a_narrow_pane_moves_tools_into_the_more_menu_and_back(cx: &mut TestAppContext) {
    let h = markdown(cx, "tb-narrow");
    let tab = h.current(cx);
    resize(&h, cx, 1200.);
    let wide = stops(&h, cx, tab);
    assert!(wide.contains(&TRANSFORM) && !wide.contains(&MORE));

    let trailing = [
        Stop::Save,
        Stop::Group("save"),
        Stop::View(0),
        Stop::View(1),
        Stop::View(2),
    ];
    resize(&h, cx, 390.);
    let narrow = stops(&h, cx, tab);
    assert!(
        narrow.contains(&UNDO) && narrow.contains(&MORE),
        "{narrow:?}"
    );
    assert!(!narrow.contains(&TRANSFORM));
    let hidden = menu(&h, cx, tab, "more");
    let group = hidden.submenus().next().expect("Transform as a submenu");
    assert_eq!(group.label, "Transform");
    assert_eq!(group.items.len(), 8);

    // Too narrow for any tool: Undo and Redo keep their state in the menu.
    resize(&h, cx, 200.);
    let tiny = stops(&h, cx, tab);
    assert_eq!(tiny[0], MORE);
    assert_eq!(tiny[1..], trailing);
    let hidden = menu(&h, cx, tab, "more");
    let undo = hidden.items().next().unwrap();
    assert_eq!(undo.command, Command::Undo);
    assert_eq!(undo.reason.as_deref(), Some("Nothing to undo"));
    assert_eq!(undo.shortcut.as_deref(), Some("⌘Z"));
    assert!(hidden.entries.contains(&MenuEntry::Separator));

    resize(&h, cx, 1200.);
    assert_eq!(stops(&h, cx, tab), wide);
}

#[gpui::test]
fn the_row_never_wraps_or_runs_past_the_pane(cx: &mut TestAppContext) {
    let h = markdown(cx, "tb-split");
    h.run(cx, Command::SplitRight);
    let tab = h.current(cx);
    for width in [1400., 700., 520., 420.] {
        resize(&h, cx, width);
        let last = stops(&h, cx, tab).len();
        assert!(last >= 5, "Save, its menu and the view switch stay");
        let mut visual = VisualTestContext::from_window(h.window.into(), cx);
        let bar = visual
            .debug_bounds(Box::leak(format!("tab-toolbar-{tab}").into_boxed_str()))
            .expect("the toolbar");
        assert_eq!(bar.size.height, px(28.), "{width}");
        for name in ["Save", "view-Preview", "view-Edit", "view-Split"] {
            let button = visual
                .debug_bounds(Box::leak(format!("toolbar-{name}-{tab}").into_boxed_str()))
                .unwrap_or_else(|| panic!("{name} at {width}"));
            assert!(
                button.left() >= bar.left() && button.right() <= bar.right(),
                "{name} at {width}: {button:?} in {bar:?}"
            );
        }
    }
}

#[gpui::test]
fn arrow_keys_move_along_the_bar_and_return_presses(cx: &mut TestAppContext) {
    let h = markdown(cx, "tb-arrows");
    let tab = h.current(cx);
    resize(&h, cx, 1200.);
    h.run(cx, Command::FocusToolbar);
    assert_eq!(current(&h, cx, tab), Some(UNDO));
    keys(&h, cx, "right right");
    assert_eq!(current(&h, cx, tab), Some(WRAP));
    keys(&h, cx, "end");
    assert_eq!(current(&h, cx, tab), Some(Stop::View(2)));
    keys(&h, cx, "right");
    assert_eq!(current(&h, cx, tab), Some(UNDO), "wraps around");
    keys(&h, cx, "left");
    assert_eq!(current(&h, cx, tab), Some(Stop::View(2)));

    keys(&h, cx, "left left enter");
    assert_eq!(h.toolbar(cx).unwrap().view(), Some("Preview"));
}

#[gpui::test]
fn escape_returns_to_the_text_and_a_click_does_not_take_the_keyboard(cx: &mut TestAppContext) {
    let h = markdown(cx, "tb-focus");
    let tab = h.current(cx);
    resize(&h, cx, 1200.);
    let editing = |cx: &mut TestAppContext| {
        h.window
            .update(cx, |_, window, cx| {
                let view = &h.workspace.read(cx).views[&tab];
                view.focus_handle(cx).unwrap().is_focused(window)
            })
            .unwrap()
    };
    assert!(editing(cx));
    h.run(cx, Command::FocusToolbar);
    assert!(!editing(cx));
    keys(&h, cx, "escape");
    assert!(editing(cx));

    keys(&h, cx, "cmd-k");
    cx.simulate_input(h.window.into(), "Focus Toolbar");
    keys(&h, cx, "enter");
    assert!(!editing(cx), "the palette leaves it on the toolbar");
    keys(&h, cx, "right");
    assert_ne!(current(&h, cx, tab), Some(UNDO));
    keys(&h, cx, "escape");
    assert!(editing(cx));

    let mut visual = VisualTestContext::from_window(h.window.into(), cx);
    let undo = visual
        .debug_bounds(Box::leak(format!("toolbar-Undo-{tab}").into_boxed_str()))
        .unwrap();
    visual.simulate_click(undo.center(), Default::default());
    visual.run_until_parked();
    assert!(editing(cx));
}

#[gpui::test]
fn a_screen_reader_gets_a_name_role_and_state_for_every_control(cx: &mut TestAppContext) {
    let h = markdown(cx, "tb-a11y");
    resize(&h, cx, 1200.);
    h.run(cx, Command::SplitMarkdown);
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(300));
    AccessibilityTree::connect(h.window, cx);
    let tree = AccessibilityTree::read(h.window, cx);
    let bar = tree.within(Role::Toolbar, "Tools");
    bar.assert_actionable_nodes_are_named();
    bar.assert_sibling_controls_are_distinct();
    let undo = bar.node(Role::Button, "Undo");
    // The dump leaves out the disabled state itself.
    assert!(!undo.offers(gpui::AccessibleAction::Click));
    assert_eq!(undo.property("description"), "Undo (⌘Z) · Nothing to undo");
    assert_eq!(
        bar.node(Role::Button, "Toggle Markdown Outline")
            .property("toggled"),
        "False"
    );
    assert_eq!(
        bar.node(Role::Button, "Toggle Markdown Heading Follow")
            .property("toggled"),
        "True"
    );
    assert_eq!(
        bar.node(Role::Button, "Transform").property("expanded"),
        false
    );
    assert_eq!(
        bar.node(Role::RadioButton, "Split").property("toggled"),
        "True"
    );

    h.run(cx, Command::FocusToolbar);
    keys(&h, cx, "right");
    let tree = AccessibilityTree::read(h.window, cx);
    assert_eq!(tree.focused().unwrap().name().as_deref(), Some("Redo"));

    resize(&h, cx, 220.);
    let tree = AccessibilityTree::read(h.window, cx);
    let bar = tree.within(Role::Toolbar, "Tools");
    bar.node(Role::Button, "More Tools");
    bar.node(Role::Button, "Save");
    bar.node(Role::RadioButton, "Edit");
}
