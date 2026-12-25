//! Spreadsheet toolbar behavior (#726).

use std::time::Duration;

use gpui::{TestAppContext, VisualTestContext};

use super::test_support::ToolbarExt as _;
use crate::command_offer_test::{Harness, folder, open};
use crate::commands::Command;
use crate::viewer_commands::{SheetCommand, ViewerCommand};

const fn sheet(command: SheetCommand) -> Command {
    Command::Viewer(ViewerCommand::Sheet(command))
}

fn settle(cx: &mut TestAppContext) {
    for _ in 0..30 {
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn inspector_rows(h: &Harness, cx: &mut TestAppContext) -> Vec<Command> {
    h.window
        .update(cx, |_, window, cx| {
            h.workspace
                .read(cx)
                .inspector_transform_rows(window, cx)
                .into_iter()
                .map(|(_, cmd)| cmd)
                .collect()
        })
        .unwrap()
}

#[gpui::test]
fn spreadsheet_toolbar_view_and_edit_match_the_spec(cx: &mut TestAppContext) {
    let dir = folder(
        "tb-sheet",
        &[("data.csv", b"Name,Qty\nWidget,4\nGadget,9\n")],
    );
    cx.executor().allow_parking();
    let h = open(cx, vec![dir.join("data.csv")]);
    settle(cx);
    let tab = h.current(cx);

    let view = h.toolbar(cx).unwrap();
    assert_eq!(view.view(), Some("View"));
    assert_eq!(view.reason(sheet(SheetCommand::FindAndSort)), None);
    assert!(!view.commands().contains(&sheet(SheetCommand::PasteTsv)));
    assert!(view.group("rows-columns").is_none());
    let last_group = view.controls.iter().rev().find_map(|c| match &c.kind {
        omni_core::tab_toolbar::ControlKind::Group(g) => Some(g.id),
        _ => None,
    });
    assert_eq!(last_group, Some("convert"));
    assert!(inspector_rows(&h, cx).is_empty());
    h.assert_toolbar_agrees(cx);

    // Find & Sort works in View too.
    assert!(
        h.offered(cx, tab)
            .contains(&sheet(SheetCommand::FindAndSort))
    );
    assert!(!h.offered(cx, tab).contains(&sheet(SheetCommand::PasteTsv)));
    h.press_tool(cx, tab, sheet(SheetCommand::FindAndSort));

    h.run(cx, sheet(SheetCommand::ToggleEdit));
    settle(cx);
    let edit = h.toolbar(cx).unwrap();
    assert_eq!(edit.view(), Some("Edit"));
    for cmd in [
        sheet(SheetCommand::Undo),
        sheet(SheetCommand::Redo),
        sheet(SheetCommand::FindAndSort),
        sheet(SheetCommand::PasteTsv),
    ] {
        assert!(edit.commands().contains(&cmd), "missing {cmd:?}");
    }
    let rows_cols: Vec<_> = edit
        .group("rows-columns")
        .unwrap()
        .tools()
        .map(|t| t.command)
        .collect();
    assert_eq!(
        rows_cols,
        [
            sheet(SheetCommand::InsertRow),
            sheet(SheetCommand::DeleteRow),
            sheet(SheetCommand::InsertColumn),
            sheet(SheetCommand::DeleteColumn),
        ]
    );
    let offered = h.offered(cx, tab);
    for cmd in [
        sheet(SheetCommand::Redo),
        sheet(SheetCommand::FindAndSort),
        sheet(SheetCommand::PasteTsv),
    ] {
        assert!(offered.contains(&cmd), "⌘K offers {cmd:?}");
    }
    assert!(edit.reason(sheet(SheetCommand::Undo)).is_some());
    assert!(edit.reason(sheet(SheetCommand::Redo)).is_some());
    assert!(inspector_rows(&h, cx).is_empty());
    h.assert_toolbar_agrees(cx);

    // Verify InsertRow works from the toolbar and updates Undo/Redo.
    h.press_tool(cx, tab, sheet(SheetCommand::InsertRow));
    cx.run_until_parked();
    assert_eq!(
        h.toolbar(cx).unwrap().reason(sheet(SheetCommand::Undo)),
        None
    );
    h.press_tool(cx, tab, sheet(SheetCommand::Undo));
    cx.run_until_parked();
    assert_eq!(
        h.toolbar(cx).unwrap().reason(sheet(SheetCommand::Redo)),
        None
    );
}

#[gpui::test]
fn rows_and_columns_are_grayed_out_on_refused_workbook_with_reason(cx: &mut TestAppContext) {
    let mut book = rust_xlsxwriter::Workbook::new();
    let ws = book.add_worksheet();
    ws.write_string(0, 0, "a").unwrap();
    let bytes = book.save_to_buffer().unwrap();
    let dir = folder("tb-sheet-refused", &[("book.xlsx", &bytes)]);
    cx.executor().allow_parking();
    let h = open(cx, vec![dir.join("book.xlsx")]);
    settle(cx);
    let tab = h.current(cx);

    h.run(cx, sheet(SheetCommand::ToggleEdit));
    settle(cx);
    let toolbar = h.toolbar(cx).unwrap();
    let offered = h.offered(cx, tab);
    for cmd in [
        sheet(SheetCommand::InsertRow),
        sheet(SheetCommand::DeleteRow),
        sheet(SheetCommand::InsertColumn),
        sheet(SheetCommand::DeleteColumn),
    ] {
        let reason = toolbar.reason(cmd);
        assert!(reason.is_some(), "{cmd:?} should be unavailable");
        assert!(!offered.contains(&cmd), "⌘K omits {cmd:?}");
    }
    h.assert_toolbar_agrees(cx);
}

#[gpui::test]
fn entering_and_leaving_cell_edit_does_not_shift_the_grid(cx: &mut TestAppContext) {
    let dir = folder("tb-sheet-shift", &[("grid.csv", b"A,B\n1,2\n3,4\n")]);
    cx.executor().allow_parking();
    let h = open(cx, vec![dir.join("grid.csv")]);
    settle(cx);
    h.run(cx, sheet(SheetCommand::ToggleEdit));
    settle(cx);

    let edit_bar_bounds = |cx: &mut TestAppContext| {
        let mut visual = VisualTestContext::from_window(h.window.into(), cx);
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.debug_bounds("sheet-edit")
    };
    let before = edit_bar_bounds(cx);
    h.run(cx, sheet(SheetCommand::FocusFormulaBar));
    cx.run_until_parked();
    let during = edit_bar_bounds(cx);
    h.run(cx, sheet(SheetCommand::CancelCellEdit));
    cx.run_until_parked();
    let after = edit_bar_bounds(cx);
    assert!(before.is_some(), "sheet-edit bar is rendered");
    assert_eq!(before, during);
    assert_eq!(before, after);
}
