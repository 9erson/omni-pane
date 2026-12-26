//! Windowed GPUI test for column drag-resize and autofit (#528). Seam: a
//! real `Workspace` window where synthesized mouse gestures on a column
//! header's border resize the column, and a double-click autofits it
//! within the bounded widths. Widths are viewer runtime state — a reopen
//! resets them.

use gpui::{Entity, TestAppContext};

use crate::Workspace;
use crate::sheet_test_support::{RootHandle, sheet_view, workspace_window};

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
    for count in [1, 2] {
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
