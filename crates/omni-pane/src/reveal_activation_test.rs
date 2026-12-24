//! #506: every tab-activation route keeps flowing through the Explorer
//! reveal, which never touches the hidden-files preference. Sidebar opens
//! keep their deliberate skip.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{AppContext as _, Entity, TestAppContext};
use gpui_component::Root;
use omni_core::{Id, Store};

use crate::commands::Command;
use crate::{Database, Preferences, Workspace};

fn selected(workspace: &Entity<Workspace>, cx: &mut TestAppContext) -> Option<PathBuf> {
    workspace.read_with(cx, |ws, cx| {
        ws.explorer.read(cx).selected().map(Path::to_owned)
    })
}

#[gpui::test]
fn every_activation_route_reveals_and_sidebar_opens_skip(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("omni-reveal-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    let dir = dir.canonicalize().unwrap();
    let [a, b, c] = ["sub/a.txt", "sub/b.txt", "sub/c.txt"].map(|name| dir.join(name));
    for path in [&a, &b, &c] {
        std::fs::write(path, "x").unwrap();
    }
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(Store::open(Path::new(":memory:")).unwrap()));
        crate::commands::install(cx);
    });
    let slot: Rc<RefCell<Option<Entity<Workspace>>>> = Default::default();
    let captured = slot.clone();
    let window = cx.add_window(move |window, cx| {
        let workspace =
            cx.new(|cx| Workspace::new(1, omni_core::Session::default(), Vec::new(), window, cx));
        *captured.borrow_mut() = Some(workspace.clone());
        Root::new(workspace, window, cx)
    });
    let workspace = slot.borrow().clone().expect("workspace captured");
    cx.run_until_parked();
    macro_rules! act {
        (|$ws:ident, $w:ident, $cx:ident| $body:expr) => {{
            window
                .update(cx, |_, $w, app| workspace.update(app, |$ws, $cx| $body))
                .unwrap();
            cx.run_until_parked();
        }};
    }
    act!(|ws, w, cx| {
        ws.explorer
            .update(cx, |files, cx| files.add_root(dir.clone(), cx));
        if !ws.state.explorer() {
            ws.run(Command::Explorer, w, cx);
        }
        ws.open_paths(vec![a.clone(), b.clone()], w, cx);
    });
    let id = |cx: &mut TestAppContext, path: &Path| -> Id {
        workspace.read_with(cx, |ws, _| ws.state.tab_for_path(path).expect("tab"))
    };
    let (tab_a, tab_b) = (id(cx, &a), id(cx, &b));
    assert_eq!(selected(&workspace, cx), Some(b.clone()), "open");

    // Each route lands on the other file, so a skipped reveal shows.
    for (route, command, expected) in [
        ("activate", Command::Activate(tab_a), &a),
        ("next tab", Command::NextTab, &b),
        ("previous tab", Command::PreviousTab, &a),
        ("jump to tab", Command::JumpToTab(2), &b),
        ("jump first", Command::JumpToTab(1), &a),
        ("jump to last", Command::JumpToLastTab, &b),
        ("close neighbor", Command::Close, &a),
        ("reopen closed", Command::ReopenClosedTab, &b),
    ] {
        act!(|ws, w, cx| ws.run(command, w, cx));
        assert_eq!(selected(&workspace, cx).as_ref(), Some(expected), "{route}");
    }
    let _ = tab_b;

    // Pane focus: split the other file out, then move between panes.
    act!(|ws, w, cx| ws.run(Command::SplitRight, w, cx));
    act!(|ws, w, cx| ws.open_paths(vec![c.clone()], w, cx));
    assert_eq!(selected(&workspace, cx), Some(c.clone()), "open in split");
    act!(|ws, w, cx| ws.run(Command::FocusPaneLeft, w, cx));
    assert_eq!(selected(&workspace, cx), Some(b.clone()), "pane focus left");
    act!(|ws, w, cx| ws.run(Command::FocusNextPane, w, cx));
    assert_eq!(selected(&workspace, cx), Some(c.clone()), "next pane");

    // Sidebar-originated activation leaves the tree as the user arranged it.
    act!(|ws, w, cx| ws.open_from_sidebar(a.clone(), false, w, cx));
    assert_eq!(selected(&workspace, cx), Some(c.clone()), "sidebar skip");
    workspace.read_with(cx, |ws, cx| {
        assert_eq!(ws.state.current(), tab_a);
        assert!(!cx.global::<Preferences>().0.show_hidden_files);
    });
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn revealing_a_hidden_file_keeps_the_hidden_preference(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("omni-reveal-dot-{}", std::process::id()));
    std::fs::create_dir_all(dir.join(".hidden")).unwrap();
    let dir = dir.canonicalize().unwrap();
    let path = dir.join(".hidden/note.txt");
    std::fs::write(&path, "x").unwrap();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(Store::open(Path::new(":memory:")).unwrap()));
        crate::commands::install(cx);
    });
    let window = cx.add_window(|window, cx| {
        let workspace = cx.new(|cx| {
            let mut ws = Workspace::new(1, omni_core::Session::default(), Vec::new(), window, cx);
            ws.explorer
                .update(cx, |files, cx| files.add_root(dir.clone(), cx));
            ws.run(Command::Explorer, window, cx);
            ws.open_paths(vec![path.clone()], window, cx);
            ws
        });
        Root::new(workspace, window, cx)
    });
    cx.run_until_parked();
    window.update(cx, |_, _, _| {}).unwrap();
    cx.update(|cx| assert!(!cx.global::<Preferences>().0.show_hidden_files));
    let _ = std::fs::remove_dir_all(&dir);
}
