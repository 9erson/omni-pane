//! Windowed GPUI test for structural row/column insert and delete (#529).
//! Seam: the real `Workspace` window; the registry verbs dispatch through
//! `Workspace::run` exactly as the palette, context menu and shortcuts
//! would, and the toolbar Undo folds the structural change back.

use gpui::{AppContext, Entity, TestAppContext};
use omni_core::Store;
use std::path::PathBuf;

use crate::commands::Command;
use crate::viewer_commands::{SheetCommand, ViewerCommand};
use crate::{Database, Preferences, Workspace};

type WorkspaceSlot = std::rc::Rc<std::cell::RefCell<Option<Entity<Workspace>>>>;
type RootHandle = gpui::WindowHandle<gpui_component::Root>;

fn workspace_window(
    cx: &mut TestAppContext,
    tag: &'static str,
    contents: &[u8],
) -> (RootHandle, PathBuf, Entity<Workspace>) {
    let dir = std::env::temp_dir().join(format!(
        "omni-sheet-structure-{}-{}-{}",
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

fn run(
    cx: &mut TestAppContext,
    window: &RootHandle,
    workspace: &Entity<Workspace>,
    command: Command,
) {
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| workspace.run(command, window, cx));
        })
        .unwrap();
    cx.run_until_parked();
}

fn sheet_cmd(
    cx: &mut TestAppContext,
    window: &RootHandle,
    workspace: &Entity<Workspace>,
    cmd: SheetCommand,
) {
    run(
        cx,
        window,
        workspace,
        Command::Viewer(ViewerCommand::Sheet(cmd)),
    );
}

#[gpui::test]
fn insert_and_delete_shift_structure_and_undo_restores(cx: &mut TestAppContext) {
    let (window, _path, workspace) =
        workspace_window(cx, "struct.csv", b"A,B\nleft,right\nmore,rows\n");

    let sheet = sheet_view(cx, &workspace);
    assert_eq!(cx.update(|cx| sheet.read(cx).grid_shape_for_test()), (3, 2));

    // Insert a row above the head cell (0,0): the sheet grows a blank row.
    sheet_cmd(cx, &window, &workspace, SheetCommand::InsertRow);
    assert_eq!(cx.update(|cx| sheet.read(cx).grid_shape_for_test()), (4, 2));
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(1, 0)),
        "A",
        "the old row 0 shifted down to row 1"
    );
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(2, 0)),
        "left",
        "the old row 1 shifted down to row 2"
    );
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(0, 0)),
        "",
        "the inserted row is blank"
    );

    // Insert a column at the head: the sheet grows a blank column.
    sheet_cmd(cx, &window, &workspace, SheetCommand::InsertColumn);
    assert_eq!(cx.update(|cx| sheet.read(cx).grid_shape_for_test()), (4, 3));
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(1, 1)),
        "A",
        "the old column A shifted to column B"
    );
    assert_eq!(cx.update(|cx| sheet.read(cx).cell_value_for_test(1, 0)), "");

    // Delete the head column: it disappears and the rest shifts left.
    sheet_cmd(cx, &window, &workspace, SheetCommand::DeleteColumn);
    assert_eq!(cx.update(|cx| sheet.read(cx).grid_shape_for_test()), (4, 2));
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(1, 0)),
        "A"
    );

    // Delete the head row: the sheet shrinks.
    sheet_cmd(cx, &window, &workspace, SheetCommand::DeleteRow);
    assert_eq!(cx.update(|cx| sheet.read(cx).grid_shape_for_test()), (3, 2));
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(0, 0)),
        "A"
    );

    // One toolbar Undo per structural step: shape and values come back.
    window
        .update(cx, |_, window, cx| {
            sheet.update(cx, |sheet, cx| sheet.run_undo_for_test(window, cx));
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| sheet.read(cx).grid_shape_for_test()), (4, 2));
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(0, 0)),
        "",
        "undo of the row delete restores the blank inserted row"
    );
    window
        .update(cx, |_, window, cx| {
            sheet.update(cx, |sheet, cx| sheet.run_undo_for_test(window, cx));
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| sheet.read(cx).grid_shape_for_test()), (4, 3));
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(1, 1)),
        "A",
        "undo of the column delete restores column A"
    );
    window
        .update(cx, |_, window, cx| {
            sheet.update(cx, |sheet, cx| sheet.run_undo_for_test(window, cx));
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(
        cx.update(|cx| sheet.read(cx).grid_shape_for_test()),
        (4, 2),
        "undo of the column insert shrinks back"
    );
    window
        .update(cx, |_, window, cx| {
            sheet.update(cx, |sheet, cx| sheet.run_undo_for_test(window, cx));
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(
        cx.update(|cx| sheet.read(cx).grid_shape_for_test()),
        (3, 2),
        "undo of the row insert shrinks back to the loaded sheet"
    );
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(1, 0)),
        "left",
        "fully reverted to the loaded sheet"
    );
}

#[gpui::test]
fn structural_delete_captures_edited_cells_and_undo_restores_them(cx: &mut TestAppContext) {
    let (window, _path, workspace) =
        workspace_window(cx, "edited.csv", b"A,B\nkeep,gone\nlast,row\n");
    let sheet = sheet_view(cx, &workspace);

    run(
        cx,
        &window,
        &workspace,
        Command::Viewer(ViewerCommand::Sheet(SheetCommand::ToggleEdit)),
    );
    // Select row 1 and edit it (unsaved overlay).
    sheet_cmd(cx, &window, &workspace, SheetCommand::MoveSelection(1, 0));
    run(
        cx,
        &window,
        &workspace,
        Command::Viewer(ViewerCommand::Sheet(SheetCommand::SaveEdits)),
    );
    // Type-to-edit then commit.
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |ws, _cx| {
                let id = ws.state.current();
                let sheet = ws.views[&id].as_sheet().expect("sheet").clone();
                let focus = sheet.read(_cx).grid_focus_for_test();
                window.focus(&focus);
            });
        })
        .unwrap();
    window
        .update(cx, |_, window, cx| {
            window.dispatch_keystroke(gpui::Keystroke::parse("Z").unwrap(), cx);
        })
        .unwrap();
    cx.run_until_parked();
    window
        .update(cx, |_, window, cx| {
            window.dispatch_keystroke(gpui::Keystroke::parse("enter").unwrap(), cx);
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(1, 0)),
        "Z",
        "the edit landed"
    );

    // Delete the edited row; undo restores both structure and the overlay.
    sheet_cmd(cx, &window, &workspace, SheetCommand::DeleteRow);
    assert_eq!(cx.update(|cx| sheet.read(cx).grid_shape_for_test()), (2, 2));
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(1, 0)),
        "Z",
        "the edited row survives; the row below it was deleted"
    );

    window
        .update(cx, |_, window, cx| {
            sheet.update(cx, |sheet, cx| sheet.run_undo_for_test(window, cx));
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| sheet.read(cx).grid_shape_for_test()), (3, 2));
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(2, 0)),
        "last",
        "undo restores the deleted row"
    );
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(1, 0)),
        "Z"
    );
    assert!(
        cx.update(|cx| sheet.read(cx).is_dirty()),
        "the restored edit keeps the sheet dirty"
    );
}
