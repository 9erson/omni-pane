//! Windowed GPUI test for column drag-resize and autofit (#528). Seam: a
//! real `Workspace` window where synthesized mouse gestures on a column
//! header's border resize the column, and a double-click autofits it
//! within the bounded widths. Widths are viewer runtime state — a reopen
//! resets them.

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
        "omni-sheet-col-resize-{}-{}-{}",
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

fn col_width(cx: &TestAppContext, workspace: &Entity<Workspace>, col: usize) -> f64 {
    let sheet = sheet_view(cx, workspace);
    cx.update(|cx| sheet.read(cx).col_width_for_test(col))
}

/// Synthesize a drag: down at `from`, move to `to`, up.
fn drag(
    cx: &mut TestAppContext,
    window: &RootHandle,
    from: gpui::Point<gpui::Pixels>,
    to: gpui::Point<gpui::Pixels>,
) {
    let mut vtc = gpui::VisualTestContext::from_window((*window).into(), cx);
    vtc.simulate_event(gpui::MouseDownEvent {
        position: from,
        button: gpui::MouseButton::Left,
        click_count: 1,
        first_mouse: false,
        modifiers: gpui::Modifiers::none(),
    });
    vtc.simulate_event(gpui::MouseMoveEvent {
        position: to,
        pressed_button: Some(gpui::MouseButton::Left),
        modifiers: gpui::Modifiers::none(),
    });
    vtc.simulate_event(gpui::MouseUpEvent {
        position: to,
        button: gpui::MouseButton::Left,
        click_count: 1,
        modifiers: gpui::Modifiers::none(),
    });
    cx.run_until_parked();
}

#[gpui::test]
fn border_drag_resizes_and_double_click_autofits(cx: &mut TestAppContext) {
    let (window, _path, workspace) =
        workspace_window(cx, "wide.csv", b"Short,VeryLongColumnHeaderName\nx,y\n");
    let sheet = sheet_view(cx, &workspace);

    let default = col_width(cx, &workspace, 0);
    let border = cx.update(|cx| {
        sheet
            .read(cx)
            .header_border_point_for_test(0)
            .expect("border point")
    });

    // Drag the border 90 px right: column 0 widens by ~90.
    let target = gpui::point(border.x + gpui::px(90.), border.y);
    drag(cx, &window, border, target);
    let resized = col_width(cx, &workspace, 0);
    assert!(
        (resized - (default + 90.0)).abs() < 2.0,
        "the drag widens the column by the pointer delta: {resized} vs default {default}"
    );
    // Other columns keep the default.
    assert_eq!(col_width(cx, &workspace, 1), default);

    // Double-click the border: autofit clamps into the bounded widths.
    let border2 = cx.update(|cx| {
        sheet
            .read(cx)
            .header_border_point_for_test(0)
            .expect("border point")
    });
    let mut vtc = gpui::VisualTestContext::from_window((*window).into(), cx);
    for (count, press) in [(1, true), (2, true)] {
        let _ = press;
        vtc.simulate_event(gpui::MouseDownEvent {
            position: border2,
            button: gpui::MouseButton::Left,
            click_count: count,
            first_mouse: false,
            modifiers: gpui::Modifiers::none(),
        });
        cx.run_until_parked();
    }
    let autofit = col_width(cx, &workspace, 0);
    assert!(
        autofit < resized,
        "autofit fits the short content instead of keeping the wide drag: {autofit} < {resized}"
    );
    assert!(
        autofit >= omni_core::sheet_edit::SHEET_COL_MIN_WIDTH
            && autofit <= omni_core::sheet_edit::SHEET_COL_MAX_WIDTH,
        "autofit stays within the bounds"
    );

    // Reload resets every width to the default (#528): never persisted.
    cx.update(|cx| {
        sheet.update(cx, |sheet, _| sheet.resize_column_for_test(0, 250.0));
    });
    window
        .update(cx, |_, window, cx| {
            sheet.update(cx, |sheet, cx| sheet.reload(window, cx));
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(
        col_width(cx, &workspace, 0),
        default,
        "reopening the sheet resets widths"
    );
    assert_eq!(col_width(cx, &workspace, 1), default);
}
