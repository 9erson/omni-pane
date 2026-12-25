//! Windowed GPUI test for find count, stepping and wrap-around (#530).
//! Seam: the real `Workspace` window and dispatched keystrokes, so the
//! registry's find-field and grid bindings are what step the selection.

use gpui::{AppContext, Entity, TestAppContext};
use omni_core::Store;
use std::path::PathBuf;

use crate::{Database, Preferences, Workspace};

type WorkspaceSlot = std::rc::Rc<std::cell::RefCell<Option<Entity<Workspace>>>>;
type RootHandle = gpui::WindowHandle<gpui_component::Root>;

fn workspace_window(
    cx: &mut TestAppContext,
    tag: &'static str,
    contents: &[u8],
) -> (RootHandle, PathBuf, Entity<Workspace>) {
    let dir = std::env::temp_dir().join(format!(
        "omni-sheet-find-{}-{}-{}",
        tag,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(tag);
    std::fs::write(&path, contents).unwrap();
    let path = path.canonicalize().unwrap();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        let db = Store::open(std::path::Path::new(":memory:")).unwrap();
        cx.set_global(Database(db));
        crate::commands::install(cx);
    });
    let slot: WorkspaceSlot = Default::default();
    let slot_for_window = slot.clone();
    let window = cx.add_window(|window, cx| {
        let workspace = cx.new(|cx| {
            Workspace::new(
                1,
                omni_core::Session::default(),
                vec![path.clone()],
                window,
                cx,
            )
        });
        *slot_for_window.borrow_mut() = Some(workspace.clone());
        gpui_component::Root::new(workspace, window, cx)
    });
    cx.run_until_parked();
    let workspace = slot.borrow().clone().expect("workspace captured");
    (window, path, workspace)
}

fn sheet_view(
    cx: &TestAppContext,
    workspace: &Entity<Workspace>,
) -> Entity<crate::xlsx::SheetView> {
    let id = cx.update(|cx| workspace.read(cx).state.current());
    cx.update(|cx| {
        workspace.read(cx).views[&id]
            .as_sheet()
            .expect("sheet view")
            .clone()
    })
}

fn type_key(cx: &mut TestAppContext, window: &RootHandle, key: &str) {
    crate::untyped(window)
        .update(cx, |_, window, cx| {
            window.dispatch_keystroke(crate::commands::parse_keystroke(key).unwrap(), cx);
        })
        .unwrap();
    cx.run_until_parked();
}

#[gpui::test]
fn find_counts_steps_both_ways_and_wraps(cx: &mut TestAppContext) {
    let (window, _path, workspace) =
        workspace_window(cx, "find.csv", b"A,B\nhit,x\ny,HIT\nhit,z\n");
    let sheet = sheet_view(cx, &workspace);
    window
        .update(cx, |_, window, cx| {
            sheet.update(cx, |sheet, cx| sheet.open_find_for_test("hit", window, cx));
        })
        .unwrap();
    cx.run_until_parked();
    let count = |cx: &mut TestAppContext| cx.update(|cx| sheet.read(cx).find_count_for_test(cx));
    let at = |cx: &mut TestAppContext| cx.update(|cx| sheet.read(cx).selection_source_for_test());
    assert_eq!(count(cx).as_deref(), Some("3 matches"));

    for (key, cell, label) in [
        ("enter", (1, 0), "1 of 3"),
        ("enter", (2, 1), "2 of 3"),
        ("enter", (3, 0), "3 of 3"),
        ("enter", (1, 0), "1 of 3"),
        ("shift-enter", (3, 0), "3 of 3"),
        ("cmd-shift-g", (2, 1), "2 of 3"),
    ] {
        type_key(cx, &window, key);
        assert_eq!(at(cx), Some(cell), "{key} lands on {label}");
        assert_eq!(count(cx).as_deref(), Some(label));
    }

    // With the grid focused the backward bindings still step.
    window
        .update(cx, |_, window, cx| {
            window.focus(&sheet.read(cx).grid_focus_for_test(), cx);
        })
        .unwrap();
    cx.run_until_parked();
    type_key(cx, &window, "shift-enter");
    assert_eq!(at(cx), Some((1, 0)));
}
