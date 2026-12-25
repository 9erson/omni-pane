//! Escape cancels a live tab drag (#675), driven by real mouse and key events
//! over the workspace's own tab strip.

use gpui::{AppContext as _, MouseButton, TestAppContext, VisualTestContext, point, px};
use gpui_component::Root;
use omni_core::Store;

use crate::{Database, Preferences, Workspace};

#[gpui::test]
fn escape_cancels_a_tab_drag_and_leaves_the_tabs_in_place(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let paths = vec![dir.path().join("a.txt"), dir.path().join("b.txt")];
    for path in &paths {
        std::fs::write(path, "x").unwrap();
    }
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(
            Store::open(std::path::Path::new(":memory:")).unwrap(),
        ));
        crate::commands::install(cx);
    });
    let mut slot = None;
    let window = cx.add_window(|window, cx| {
        let workspace =
            cx.new(|cx| Workspace::new(1, omni_core::Session::default(), paths, window, cx));
        slot = Some(workspace.clone());
        Root::new(workspace, window, cx)
    });
    let workspace = slot.expect("workspace captured");
    cx.run_until_parked();
    let mut visual = VisualTestContext::from_window(window.into(), cx);
    let (tabs, start) = workspace.read_with(&visual, |ws, _| {
        let pane = ws.state.active();
        let frames = ws.drag_ui.borrow().tab_frames[&pane].clone();
        let start = frames.borrow()[0].1.get().center();
        (ws.state.layout().pane(pane).tabs.clone(), start)
    });
    let none = gpui::Modifiers::default();
    visual.simulate_mouse_down(start, MouseButton::Left, none);
    // Past the start threshold, then once more so the live drag has a target.
    visual.simulate_mouse_move(start + point(px(40.), px(0.)), MouseButton::Left, none);
    visual.simulate_mouse_move(start + point(px(60.), px(0.)), MouseButton::Left, none);
    cx.run_until_parked();
    assert!(visual.update(|_, cx| cx.has_active_drag()), "dragging");

    visual.simulate_keystrokes("escape");
    cx.run_until_parked();

    assert!(!visual.update(|_, cx| cx.has_active_drag()));
    visual.simulate_mouse_up(start + point(px(60.), px(0.)), MouseButton::Left, none);
    cx.run_until_parked();
    workspace.read_with(&visual, |ws, _| {
        assert_eq!(ws.drag_target, None);
        assert_eq!(ws.state.layout().pane(ws.state.active()).tabs, tabs);
    });
}
