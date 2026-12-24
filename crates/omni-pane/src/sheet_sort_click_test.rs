//! Windowed GPUI test for header-click sort (#525). Seam: a real
//! `Workspace` window where a synthesized mouse click on a spreadsheet
//! column header toggles the typed sort — first click ascending, second
//! click on the same header reversed — with the rendered row order
//! asserted through the visual order.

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
        "omni-sheet-sort-click-{}-{}-{}",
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

fn visual_order(cx: &TestAppContext, workspace: &Entity<Workspace>) -> Vec<usize> {
    let sheet = sheet_view(cx, workspace);
    cx.update(|cx| sheet.read(cx).visual_order_for_test())
}

/// Synthesize a full mouse click (down then up) at the given window point.
fn click(cx: &mut TestAppContext, window: &RootHandle, point: gpui::Point<gpui::Pixels>) {
    let mut vtc = gpui::VisualTestContext::from_window((*window).into(), cx);
    vtc.simulate_event(gpui::MouseDownEvent {
        position: point,
        button: gpui::MouseButton::Left,
        click_count: 1,
        first_mouse: false,
        modifiers: gpui::Modifiers::none(),
    });
    vtc.simulate_event(gpui::MouseUpEvent {
        position: point,
        button: gpui::MouseButton::Left,
        click_count: 1,
        modifiers: gpui::Modifiers::none(),
    });
    cx.run_until_parked();
}

#[gpui::test]
fn header_click_sorts_typed_then_same_click_reverses(cx: &mut TestAppContext) {
    // Numeric column: with no header flag the text row "Num" sorts after
    // the numbers, so ascending is rows [3, 2, 1, 0] (values 1, 2, 10,
    // "Num") — lexical order would interleave "10" between "1" and "2".
    let (window, _path, workspace) =
        workspace_window(cx, "sorted.csv", b"Num,Val\n10,a\n2,b\n1,c\n");

    let sheet = sheet_view(cx, &workspace);
    let header = cx.update(|cx| {
        sheet
            .read(cx)
            .header_point_for_test(0)
            .expect("header cell")
    });

    click(cx, &window, header);
    assert_eq!(
        visual_order(cx, &workspace),
        [3, 2, 1, 0],
        "first header click sorts ascending numerically: 1, 2, 10, then the text row"
    );

    click(cx, &window, header);
    assert_eq!(
        visual_order(cx, &workspace),
        [0, 1, 2, 3],
        "clicking the same header reverses to descending"
    );

    click(cx, &window, header);
    assert_eq!(
        visual_order(cx, &workspace),
        [3, 2, 1, 0],
        "a third click returns to ascending"
    );

    // A click on a different header starts ascending on that column
    // (text column: "a" < "b" < "c" case-insensitively, header "Val" last).
    let other = cx.update(|cx| {
        sheet
            .read(cx)
            .header_point_for_test(1)
            .expect("header cell")
    });
    click(cx, &window, other);
    assert_eq!(visual_order(cx, &workspace), [1, 2, 3, 0]);
}
