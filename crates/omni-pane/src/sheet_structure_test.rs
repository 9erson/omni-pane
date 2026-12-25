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
            workspace.update(cx, |ws, cx| {
                let id = ws.state.current();
                let sheet = ws.views[&id].as_sheet().expect("sheet").clone();
                let focus = sheet.read(cx).grid_focus_for_test();
                window.focus(&focus, cx);
            });
        })
        .unwrap();
    crate::untyped(window)
        .update(cx, |_, window, cx| {
            window.dispatch_keystroke(gpui::Keystroke::parse("Z").unwrap(), cx);
        })
        .unwrap();
    cx.run_until_parked();
    crate::untyped(window)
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

fn key(cx: &mut TestAppContext, window: &RootHandle, keys: &[&str]) {
    for key in keys {
        crate::untyped(window)
            .update(cx, |_, window, cx| {
                window.dispatch_keystroke(crate::commands::parse_keystroke(key).unwrap(), cx);
            })
            .unwrap();
        cx.run_until_parked();
    }
}

fn focus_grid(
    cx: &mut TestAppContext,
    window: &RootHandle,
    sheet: &Entity<crate::xlsx::SheetView>,
) {
    window
        .update(cx, |_, window, cx| {
            window.focus(&sheet.read(cx).grid_focus_for_test(), cx);
        })
        .unwrap();
    cx.run_until_parked();
}

async fn save(
    cx: &mut TestAppContext,
    sheet: &Entity<crate::xlsx::SheetView>,
    path: &PathBuf,
) -> String {
    let task = cx.update(|cx| sheet.update(cx, |sheet, cx| sheet.save_edits(cx)));
    task.await.expect("save");
    cx.run_until_parked();
    std::fs::read_to_string(path).unwrap()
}

#[gpui::test]
async fn structural_edits_save_and_cmd_z_redo_round_trip(cx: &mut TestAppContext) {
    let original = "id,name\r\n1,\"Ann, B\"\r\n2,Cy";
    let (window, path, workspace) = workspace_window(cx, "save.csv", original.as_bytes());
    let sheet = sheet_view(cx, &workspace);
    focus_grid(cx, &window, &sheet);

    // Insert above row 2, fill it, insert a column, drop the last row.
    key(cx, &window, &["down", "down"]);
    sheet_cmd(cx, &window, &workspace, SheetCommand::InsertRow);
    key(cx, &window, &["9", "enter", "up"]);
    sheet_cmd(cx, &window, &workspace, SheetCommand::InsertColumn);
    key(cx, &window, &["cmd-down"]);
    sheet_cmd(cx, &window, &workspace, SheetCommand::DeleteRow);
    let edited = ",id,name\r\n,1,\"Ann, B\"\r\n,9,";
    assert_eq!(save(cx, &sheet, &path).await, edited);
    assert!(!cx.update(|cx| sheet.read(cx).is_dirty()));

    // The Source panel reads through the same mapping.
    window
        .update(cx, |_, window, cx| {
            sheet.update(cx, |sheet, cx| sheet.toggle_source_for_test(window, cx));
        })
        .unwrap();
    key(cx, &window, &["cmd-up", "down", "down"]);

    // ⌘Z on the grid walks all four steps back to the loaded bytes.
    key(cx, &window, &["cmd-z", "cmd-z", "cmd-z", "cmd-z"]);
    assert!(!cx.update(|cx| sheet.read(cx).can_undo()));
    assert_eq!(cx.update(|cx| sheet.read(cx).grid_shape_for_test()), (3, 2));
    assert_eq!(save(cx, &sheet, &path).await, original);

    // ⌘⇧Z applies every step exactly once.
    key(
        cx,
        &window,
        &["cmd-shift-z", "cmd-shift-z", "cmd-shift-z", "cmd-shift-z"],
    );
    assert_eq!(cx.update(|cx| sheet.read(cx).undo_step_count_for_test()), 4);
    assert_eq!(cx.update(|cx| sheet.read(cx).grid_shape_for_test()), (3, 3));
    assert_eq!(save(cx, &sheet, &path).await, edited);
}

#[gpui::test]
fn structural_verbs_follow_the_sorted_row_and_protect_open_edits(cx: &mut TestAppContext) {
    let (window, _path, workspace) = workspace_window(cx, "sorted.csv", b"3\n1\n2\n");
    let sheet = sheet_view(cx, &workspace);
    focus_grid(cx, &window, &sheet);
    let value = |cx: &TestAppContext, r| cx.update(|cx| sheet.read(cx).cell_value_for_test(r, 0));
    let at = |cx: &TestAppContext| cx.update(|cx| sheet.read(cx).selection_source_for_test());

    // Nothing selected: nothing is deleted.
    sheet_cmd(cx, &window, &workspace, SheetCommand::DeleteRow);
    assert_eq!(cx.update(|cx| sheet.read(cx).grid_shape_for_test()), (3, 1));

    // Sorted 1,2,3: deleting the first visible row moves on to 2.
    cx.update(|cx| sheet.update(cx, |sheet, _| sheet.sort_column_for_test(0, false)));
    key(cx, &window, &["cmd-up"]);
    assert_eq!(at(cx), Some((1, 0)));
    sheet_cmd(cx, &window, &workspace, SheetCommand::DeleteRow);
    assert_eq!((value(cx, 0), value(cx, 1)), ("3".into(), "2".into()));
    assert_eq!(at(cx), Some((1, 0)), "the selection sits on 2");

    // The last column and row stay.
    sheet_cmd(cx, &window, &workspace, SheetCommand::DeleteColumn);
    sheet_cmd(cx, &window, &workspace, SheetCommand::DeleteRow);
    sheet_cmd(cx, &window, &workspace, SheetCommand::DeleteRow);
    assert_eq!(cx.update(|cx| sheet.read(cx).grid_shape_for_test()), (1, 1));

    // An open cell edit commits before the structure changes.
    key(cx, &window, &["7"]);
    sheet_cmd(cx, &window, &workspace, SheetCommand::InsertRow);
    assert_eq!(value(cx, 1), "7");
}

#[gpui::test]
async fn structural_edits_on_a_refused_workbook_leave_it_untouched(cx: &mut TestAppContext) {
    let mut book = rust_xlsxwriter::Workbook::new();
    let ws = book.add_worksheet();
    ws.write_string(0, 0, "a").unwrap();
    ws.write_string(1, 0, "b").unwrap();
    let bytes = book.save_to_buffer().unwrap();
    let (window, path, workspace) = workspace_window(cx, "book.xlsx", &bytes);
    let sheet = sheet_view(cx, &workspace);
    window
        .update(cx, |_, window, cx| {
            let ws = workspace.read(cx);
            assert!(
                !ws.palette_matches(window, cx)
                    .iter()
                    .any(|(_, c)| *c
                        == Command::Viewer(ViewerCommand::Sheet(SheetCommand::InsertRow))),
                "InsertRow is gated out on a refused workbook"
            );
            sheet.update(cx, |sheet, cx| {
                sheet.apply_sheet_command(SheetCommand::InsertRow, window, cx)
            });
        })
        .unwrap();
    cx.run_until_parked();
    let task = cx.update(|cx| sheet.update(cx, |sheet, cx| sheet.save_edits(cx)));
    assert!(task.await.is_err());
    cx.run_until_parked();
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert!(cx.update(|cx| sheet.read(cx).is_dirty()));

    // Discarding exported edits brings the original structure back too.
    window
        .update(cx, |_, window, cx| {
            sheet.update(cx, |sheet, cx| sheet.discard_exported_for_test(window, cx));
        })
        .unwrap();
    assert_eq!(cx.update(|cx| sheet.read(cx).grid_shape_for_test()), (2, 1));
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(0, 0)),
        "a"
    );
    assert!(!cx.update(|cx| sheet.read(cx).is_dirty()));
}
