//! Windowed GPUI test for edge jumps and go-to navigation (#531).
//! Seam: the real `Workspace` window and dispatched keystrokes, so the
//! registry bindings and the go-to field's key context are exercised.

use gpui::TestAppContext;

use crate::sheet_test_support::{sheet_view, type_key, workspace_window};

#[gpui::test]
fn go_to_from_the_palette_keeps_the_field_focused(cx: &mut TestAppContext) {
    let (window, _path, workspace) = workspace_window(cx, "palette.csv", b"A,B\n1,2\n");
    let sheet = sheet_view(cx, &workspace);
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.run_palette_command(
                    crate::commands::Command::Viewer(crate::viewer_commands::ViewerCommand::Sheet(
                        crate::viewer_commands::SheetCommand::GoToCell,
                    )),
                    window,
                    cx,
                );
            });
        })
        .unwrap();
    cx.run_until_parked();
    for key in ["b", "2", "enter"] {
        type_key(cx, &window, key);
    }
    assert_eq!(
        cx.update(|cx| sheet.read(cx).selection_source_for_test()),
        Some((1, 1))
    );
}

#[gpui::test]
fn edge_jumps_and_go_to_navigate_the_grid(cx: &mut TestAppContext) {
    let (window, _path, workspace) =
        workspace_window(cx, "goto.csv", b"A,B,C\n1,2,3\n4,5,6\n7,8,9\n");
    let sheet = sheet_view(cx, &workspace);
    window
        .update(cx, |_, window, cx| {
            window.focus(&sheet.read(cx).grid_focus_for_test(), cx);
        })
        .unwrap();
    cx.run_until_parked();
    let at = |cx: &mut TestAppContext| cx.update(|cx| sheet.read(cx).selection_source_for_test());

    for (key, cell) in [
        ("end", (0, 2)),
        ("cmd-down", (3, 2)),
        ("home", (3, 0)),
        ("cmd-right", (3, 2)),
        ("cmd-up", (0, 2)),
        ("cmd-left", (0, 0)),
    ] {
        type_key(cx, &window, key);
        assert_eq!(at(cx), Some(cell), "{key}");
    }

    // ⌘G focuses the field; typing and arrows stay in it.
    type_key(cx, &window, "cmd-g");
    for key in ["b", "3"] {
        type_key(cx, &window, key);
    }
    type_key(cx, &window, "left");
    assert_eq!(at(cx), Some((0, 0)), "typing never moves the selection");
    type_key(cx, &window, "enter");
    assert_eq!(at(cx), Some((2, 1)), "B3 is source row 2, column 1");
    window
        .update(cx, |_, window, cx| {
            assert!(
                sheet.read(cx).grid_focus_for_test().is_focused(window),
                "Enter returns focus to the grid"
            );
        })
        .unwrap();

    // Out of range clamps into the used range.
    type_key(cx, &window, "cmd-g");
    for key in ["z", "9", "9"] {
        type_key(cx, &window, key);
    }
    type_key(cx, &window, "enter");
    assert_eq!(at(cx), Some((3, 2)));
}

#[gpui::test]
fn detail_strip_follows_the_selection_with_full_content(cx: &mut TestAppContext) {
    let (window, _path, workspace) =
        workspace_window(cx, "detail.csv", b"A,B\n\"line one\nline two\",x\n");
    let sheet = sheet_view(cx, &workspace);
    window
        .update(cx, |_, window, cx| {
            window.focus(&sheet.read(cx).grid_focus_for_test(), cx);
        })
        .unwrap();
    cx.run_until_parked();
    let detail =
        |cx: &mut TestAppContext| cx.update(|cx| sheet.read(cx).active_cell_detail_for_test());
    type_key(cx, &window, "down");
    type_key(cx, &window, "down");
    assert_eq!(detail(cx), Some(("A2".into(), "line one\nline two".into())));
    type_key(cx, &window, "right");
    assert_eq!(detail(cx), Some(("B2".into(), "x".into())));
}

#[gpui::test]
fn leading_column_stays_pinned_while_panning_a_wide_sheet(cx: &mut TestAppContext) {
    let wide = (0..60)
        .map(|c| format!("c{c}"))
        .collect::<Vec<_>>()
        .join(",");
    let (window, _path, workspace) =
        workspace_window(cx, "wide.csv", format!("{wide}\n{wide}\n").as_bytes());
    let sheet = sheet_view(cx, &workspace);
    window
        .update(cx, |_, window, cx| {
            window.focus(&sheet.read(cx).grid_focus_for_test(), cx);
        })
        .unwrap();
    cx.run_until_parked();
    let x = |cx: &mut TestAppContext, col| cx.update(|cx| sheet.read(cx).screen_x_for_test(col));
    let (first, second) = (x(cx, 0), x(cx, 1));
    type_key(cx, &window, "end");
    // Let the scrolled offset reach the view.
    window.update(cx, |_, window, _| window.refresh()).unwrap();
    cx.run_until_parked();
    assert!(x(cx, 1) < second, "the other columns panned");
    assert_eq!(x(cx, 0), first, "the leading column stayed put");

    // A click on the pinned column still selects it.
    let point = cx
        .update(|cx| sheet.read(cx).cell_point_for_test(1, 0))
        .unwrap();
    let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
    visual.simulate_event(gpui::MouseDownEvent {
        position: point,
        button: gpui::MouseButton::Left,
        click_count: 1,
        first_mouse: false,
        modifiers: gpui::Modifiers::none(),
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|cx| sheet.read(cx).selection_source_for_test()),
        Some((1, 0))
    );

    // A click on a scrolled column lands on the cell under the pointer.
    let point = cx
        .update(|cx| sheet.read(cx).cell_point_for_test(1, 58))
        .unwrap();
    visual.simulate_event(gpui::MouseDownEvent {
        position: point,
        button: gpui::MouseButton::Left,
        click_count: 1,
        first_mouse: false,
        modifiers: gpui::Modifiers::none(),
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|cx| sheet.read(cx).selection_source_for_test()),
        Some((1, 58))
    );
}
