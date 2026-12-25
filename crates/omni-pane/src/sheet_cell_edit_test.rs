//! Windowed GPUI tests for type-to-edit on the sheet grid (#417). Seam:
//! the real `Workspace` window driven through registry commands and
//! dispatched keystrokes — typing on a selected cell opens the shared
//! per-target input seeded with the keystroke, Enter commits and moves
//! down, Tab commits and moves right through the sorted visual order,
//! Escape restores and refocuses the grid, and clicking another cell
//! commits the open edit.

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
        "omni-cell-edit-{}-{}-{}",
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

/// Focus the sheet surface so grid bindings and the type-to-edit listener
/// are live, then put the selection head on `(visual_row, col)` through
/// the move command (as the arrow keys would).
fn focus_and_select(
    cx: &mut TestAppContext,
    window: &RootHandle,
    workspace: &Entity<Workspace>,
    visual_row: usize,
    col: usize,
) {
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |ws, cx| {
                let id = ws.state.current();
                let sheet = ws.views[&id].as_sheet().expect("sheet view").clone();
                let focus = sheet.read(cx).grid_focus_for_test();
                window.focus(&focus, cx);
            });
        })
        .unwrap();
    // From the implicit first cell (0, 0) step to the requested head.
    for _ in 0..visual_row {
        run(
            cx,
            window,
            workspace,
            Command::Viewer(ViewerCommand::Sheet(SheetCommand::MoveSelection(1, 0))),
        );
    }
    for _ in 0..col {
        run(
            cx,
            window,
            workspace,
            Command::Viewer(ViewerCommand::Sheet(SheetCommand::MoveSelection(0, 1))),
        );
    }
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
    // Each keystroke in its own update: key events draw synchronously and
    // drawing inside an update double-leases the Root (path-bar prior art).
    crate::untyped(window)
        .update(cx, |_, window, cx| {
            window.dispatch_keystroke(crate::commands::parse_keystroke(key).unwrap(), cx);
        })
        .unwrap();
    cx.run_until_parked();
}

fn edit_state(
    cx: &TestAppContext,
    workspace: &Entity<Workspace>,
) -> Option<((usize, usize, usize), String)> {
    let sheet = sheet_view(cx, workspace);
    cx.update(|cx| sheet.read(cx).cell_edit_draft_for_test(cx))
}

#[gpui::test]
fn typing_seeds_editor_and_enter_commits_moving_down(cx: &mut TestAppContext) {
    let (window, _path, workspace) =
        workspace_window(cx, "cells.csv", b"Name,Qty\nWidget,4\nGadget,7\n");

    run(
        cx,
        &window,
        &workspace,
        Command::Viewer(ViewerCommand::Sheet(SheetCommand::ToggleEdit)),
    );
    focus_and_select(cx, &window, &workspace, 0, 1);

    // Typing a printable character opens the editor seeded with the
    // keystroke on the selected source cell, and the input holds focus.
    type_key(cx, &window, "x");
    assert_eq!(
        edit_state(cx, &workspace),
        Some(((0, 0, 1), "x".to_string())),
        "type-to-edit seeds the session with the keystroke"
    );
    let sheet = sheet_view(cx, &workspace);
    window
        .update(cx, |_, window, cx| {
            assert!(
                sheet.read(cx).editor_focus_for_test(cx).is_focused(window),
                "the editor takes focus so typing lands"
            );
        })
        .unwrap();

    // Typing continues into the seeded editor.
    type_key(cx, &window, "y");
    assert_eq!(
        edit_state(cx, &workspace),
        Some(((0, 0, 1), "xy".to_string()))
    );

    // Enter commits and moves the selection down, closing the session.
    type_key(cx, &window, "enter");
    assert_eq!(edit_state(cx, &workspace), None, "Enter closes the edit");
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(0, 1)),
        "xy",
        "Enter applies the value"
    );
    assert_eq!(
        cx.update(|cx| sheet.read(cx).selection_source_for_test()),
        Some((1, 1)),
        "Enter moves the selection down"
    );
    window
        .update(cx, |_, window, cx| {
            assert!(
                sheet.read(cx).grid_focus_for_test().is_focused(window),
                "focus returns to the grid so typing starts the next edit"
            );
        })
        .unwrap();

    // The flow chains: type on the moved-to cell, Enter again.
    type_key(cx, &window, "9");
    assert_eq!(
        edit_state(cx, &workspace),
        Some(((0, 1, 1), "9".to_string()))
    );
    type_key(cx, &window, "enter");
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(1, 1)),
        "9"
    );
    assert_eq!(
        cx.update(|cx| sheet.read(cx).selection_source_for_test()),
        Some((2, 1))
    );
}

#[gpui::test]
fn tab_commits_and_moves_right_through_sorted_order(cx: &mut TestAppContext) {
    // Sorting column 1 ascending: the header text row ("Key") sorts after
    // the digits, so the visual order is [1, 2, 3, 4, 0].
    let (window, _path, workspace) =
        workspace_window(cx, "sorted.csv", b"Val,Key\nm,1\nb,2\na,3\nc,4\n");

    run(
        cx,
        &window,
        &workspace,
        Command::Viewer(ViewerCommand::Sheet(SheetCommand::ToggleEdit)),
    );
    let sheet = sheet_view(cx, &workspace);
    cx.update(|cx| sheet.update(cx, |sheet, _| sheet.sort_column_for_test(1, false)));
    cx.run_until_parked();
    focus_and_select(cx, &window, &workspace, 0, 0);
    // Visual row 0 is source row 1 ("b,2").
    assert_eq!(
        cx.update(|cx| sheet.read(cx).selection_source_for_test()),
        Some((1, 0)),
        "sorted view: visual row 0 resolves to source row 1"
    );

    // Tab on the sorted head commits and moves right, same visual row.
    type_key(cx, &window, "q");
    assert_eq!(
        edit_state(cx, &workspace),
        Some(((0, 1, 0), "q".to_string()))
    );
    type_key(cx, &window, "tab");
    // Source row 1 is the "m,1" data row (the header row sits at the end
    // of the visual order): the commit lands there, not in the header.
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(1, 0)),
        "q",
        "the edit lands on the correct source cell in the sorted view"
    );
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(0, 0)),
        "Val",
        "the header row is untouched"
    );
    assert_eq!(
        cx.update(|cx| sheet.read(cx).selection_source_for_test()),
        Some((1, 1)),
        "Tab moves right within the visual row"
    );

    // Tab on the last column wraps to the next visual row's first cell:
    // visual row 1 is source row 2 ("a,3").
    type_key(cx, &window, "r");
    assert_eq!(
        edit_state(cx, &workspace),
        Some(((0, 1, 1), "r".to_string()))
    );
    type_key(cx, &window, "tab");
    assert_eq!(
        cx.update(|cx| sheet.read(cx).selection_source_for_test()),
        Some((2, 0)),
        "Tab wraps to the next visual row's first cell"
    );

    // Enter follows the visual order too: the wrap left the selection on
    // source row 2 (visual row 1, "a,3"); Enter commits there and steps
    // down to visual row 2 — source row 3 ("c,4") in sorted order.
    type_key(cx, &window, "s");
    assert_eq!(
        edit_state(cx, &workspace),
        Some(((0, 2, 0), "s".to_string())),
        "the selection after the wrap is source row 2"
    );
    type_key(cx, &window, "enter");
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(2, 0)),
        "s",
        "Enter applies on the sorted source cell"
    );
    assert_eq!(
        cx.update(|cx| sheet.read(cx).selection_source_for_test()),
        Some((3, 0)),
        "Enter steps down in visual order"
    );
}

#[gpui::test]
fn escape_restores_value_and_grid_bindings_resume(cx: &mut TestAppContext) {
    let (window, _path, workspace) = workspace_window(cx, "cancel.csv", b"A,B\nkeep,1\nrow,2\n");

    run(
        cx,
        &window,
        &workspace,
        Command::Viewer(ViewerCommand::Sheet(SheetCommand::ToggleEdit)),
    );
    focus_and_select(cx, &window, &workspace, 0, 0);

    type_key(cx, &window, "w");
    assert_eq!(
        edit_state(cx, &workspace),
        Some(((0, 0, 0), "w".to_string()))
    );

    // Escape cancels: value unchanged, editor closed, grid refocused.
    // The fixture's first cell is the header text "A" — it must survive
    // byte-for-byte.
    type_key(cx, &window, "escape");
    let sheet = sheet_view(cx, &workspace);
    assert_eq!(edit_state(cx, &workspace), None, "Escape closes the edit");
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(0, 0)),
        "A",
        "Escape restores the pre-edit value"
    );
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(1, 0)),
        "keep",
        "no other cell was touched"
    );
    window
        .update(cx, |_, window, cx| {
            assert!(sheet.read(cx).grid_focus_for_test().is_focused(window));
        })
        .unwrap();

    // Grid bindings resumed: arrows move the selection again.
    run(
        cx,
        &window,
        &workspace,
        Command::Viewer(ViewerCommand::Sheet(SheetCommand::MoveSelection(1, 0))),
    );
    assert_eq!(
        cx.update(|cx| sheet.read(cx).selection_source_for_test()),
        Some((1, 0))
    );
}

#[gpui::test]
fn view_mode_stays_inert_and_click_away_commits(cx: &mut TestAppContext) {
    let (window, _path, workspace) = workspace_window(cx, "click.csv", b"A,B\none,1\ntwo,2\n");

    // View mode: the key listener is inert — typing never opens an editor.
    focus_and_select(cx, &window, &workspace, 0, 0);
    type_key(cx, &window, "z");
    assert_eq!(edit_state(cx, &workspace), None, "no editor in View mode");

    run(
        cx,
        &window,
        &workspace,
        Command::Viewer(ViewerCommand::Sheet(SheetCommand::ToggleEdit)),
    );
    focus_and_select(cx, &window, &workspace, 0, 0);
    type_key(cx, &window, "k");
    assert_eq!(
        edit_state(cx, &workspace),
        Some(((0, 0, 0), "k".to_string()))
    );

    // Clicking another cell while editing commits the open edit — the text
    // is not discarded — and the click selects the clicked cell.
    let sheet = sheet_view(cx, &workspace);
    let point = cx
        .update(|cx| sheet.read(cx).cell_point_for_test(1, 0))
        .expect("clicked cell is visible");
    let mut vtc = gpui::VisualTestContext::from_window((*window).into(), cx);
    vtc.simulate_event(gpui::MouseDownEvent {
        position: point,
        button: gpui::MouseButton::Left,
        click_count: 1,
        first_mouse: false,
        modifiers: gpui::Modifiers::none(),
    });
    cx.run_until_parked();

    assert_eq!(
        edit_state(cx, &workspace),
        None,
        "the click closed the edit"
    );
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(0, 0)),
        "k",
        "click-away commits instead of discarding"
    );
    assert_eq!(
        cx.update(|cx| sheet.read(cx).selection_source_for_test()),
        Some((1, 0)),
        "the click selected the clicked cell"
    );
}

#[gpui::test]
fn type_edit_enter_flow_works_on_xlsx(cx: &mut TestAppContext) {
    let (window, _path, workspace) = workspace_window(cx, "book.xlsx", &xlsx_bytes());

    run(
        cx,
        &window,
        &workspace,
        Command::Viewer(ViewerCommand::Sheet(SheetCommand::ToggleEdit)),
    );
    focus_and_select(cx, &window, &workspace, 1, 0);
    let sheet = sheet_view(cx, &workspace);

    type_key(cx, &window, "h");
    type_key(cx, &window, "i");
    assert_eq!(
        edit_state(cx, &workspace),
        Some(((0, 1, 0), "hi".to_string()))
    );
    type_key(cx, &window, "enter");
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(1, 0)),
        "hi",
        "the same flow drives an XLSX tab"
    );
    assert_eq!(
        cx.update(|cx| sheet.read(cx).selection_source_for_test()),
        Some((2, 0))
    );
}

/// A two-column, three-row workbook written with the workspace test's
/// xlsxwriter dependency (no fixture file on disk).
fn xlsx_bytes() -> Vec<u8> {
    let mut book = rust_xlsxwriter::Workbook::new();
    let sheet = book.add_worksheet();
    sheet.write(0, 0, "Cell").unwrap();
    sheet.write(1, 0, 42).unwrap();
    sheet.write(2, 0, "Tail").unwrap();
    book.save_to_buffer().unwrap()
}

/// Type `key` over the selected cell, commit, then save through the view's
/// own entry (the one ⌘S, the toolbar and the close prompt all reach).
async fn edit_and_save(
    cx: &mut TestAppContext,
    window: &RootHandle,
    workspace: &Entity<Workspace>,
    key: &str,
) -> Result<(), String> {
    type_key(cx, window, key);
    type_key(cx, window, "enter");
    let sheet = sheet_view(cx, workspace);
    let save = cx.update(|cx| sheet.update(cx, |sheet, cx| sheet.save_edits(cx)));
    save.await
}

/// Each successful save is the next save's conflict baseline: consecutive
/// saves of one open sheet must not mistake their own write for an external
/// change.
#[gpui::test]
async fn consecutive_saves_of_one_sheet_all_publish(cx: &mut TestAppContext) {
    let (window, path, workspace) = workspace_window(cx, "twice.csv", b"Name,Qty\nWidget,4\n");
    run(
        cx,
        &window,
        &workspace,
        Command::Viewer(ViewerCommand::Sheet(SheetCommand::ToggleEdit)),
    );
    focus_and_select(cx, &window, &workspace, 0, 1);

    assert_eq!(edit_and_save(cx, &window, &workspace, "a").await, Ok(()));
    assert_eq!(std::fs::read(&path).unwrap(), b"Name,a\nWidget,4\n");
    assert_eq!(edit_and_save(cx, &window, &workspace, "b").await, Ok(()));
    assert_eq!(std::fs::read(&path).unwrap(), b"Name,a\nWidget,b\n");
}

/// A same-size edit between the stamp's head and tail windows with the
/// mtime preserved is invisible to the stamp; only comparing the bytes
/// keeps the save from overwriting it.
#[gpui::test]
async fn interior_external_edit_with_preserved_mtime_is_never_overwritten(cx: &mut TestAppContext) {
    let mut contents = b"Name,Qty\n".to_vec();
    for _ in 0..4000 {
        contents.extend_from_slice(b"Widget,4\n");
    }
    let (window, path, workspace) = workspace_window(cx, "interior.csv", &contents);
    run(
        cx,
        &window,
        &workspace,
        Command::Viewer(ViewerCommand::Sheet(SheetCommand::ToggleEdit)),
    );
    focus_and_select(cx, &window, &workspace, 0, 1);

    let mut external = contents.clone();
    let middle = external.len() / 2;
    external[middle..middle + 9].copy_from_slice(b"EXTERNAL!");
    let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
    let before = crate::file_watch::Stamp::read(&path);
    std::fs::write(&path, &external).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    assert!(
        !crate::file_watch::Stamp::read(&path).changed_from(&before),
        "the stamp alone cannot see this edit"
    );

    assert_eq!(
        edit_and_save(cx, &window, &workspace, "a").await,
        Err("Save failed: File changed on disk · export a copy instead".into())
    );
    assert_eq!(std::fs::read(&path).unwrap(), external);
    let sheet = sheet_view(cx, &workspace);
    assert!(
        cx.update(|cx| sheet.read(cx).is_dirty()),
        "the draft is kept"
    );
}

#[gpui::test]
fn xlsx_double_click_preserves_sorted_value_and_enter_corrects_one_character(
    cx: &mut TestAppContext,
) {
    let (window, _, workspace) =
        workspace_window(cx, "correct.csv", b"Name,Key\nWidget,2\nGadgat,1\n");
    run(
        cx,
        &window,
        &workspace,
        Command::Viewer(ViewerCommand::Sheet(SheetCommand::ToggleEdit)),
    );
    let sheet = sheet_view(cx, &workspace);
    cx.update(|cx| {
        sheet.update(cx, |sheet, cx| {
            sheet.sort_column_for_test(1, false);
            cx.notify();
        })
    });
    cx.run_until_parked();
    let position = cx
        .update(|cx| sheet.read(cx).cell_point_for_test(0, 0))
        .unwrap();
    for click_count in [1, 2] {
        assert_eq!(edit_state(cx, &workspace), None);
        let mut visual = gpui::VisualTestContext::from_window((*window).into(), cx);
        visual.simulate_event(gpui::MouseDownEvent {
            position,
            button: gpui::MouseButton::Left,
            click_count,
            first_mouse: false,
            modifiers: gpui::Modifiers::none(),
        });
        cx.run_until_parked();
    }
    // The double-click itself must leave focus on the editor so the first
    // keystroke lands without an intervening click (#418).
    window
        .update(cx, |_, window, cx| {
            let id = workspace.read(cx).state.current();
            let sheet = workspace.read(cx).views[&id].as_sheet().unwrap().clone();
            assert!(
                sheet.read(cx).editor_focus_for_test(cx).is_focused(window),
                "the editor holds focus right after the double-click"
            );
        })
        .unwrap();
    assert_eq!(
        edit_state(cx, &workspace),
        Some(((0, 2, 0), "Gadgat".into()))
    );
    let mut visual = gpui::VisualTestContext::from_window((*window).into(), cx);
    assert!(
        visual
            .debug_bounds("sheet-cell-editor")
            .unwrap()
            .contains(&position)
    );
    for key in ["left", "backspace", "e", "enter"] {
        type_key(cx, &window, key);
    }
    assert_eq!(edit_state(cx, &workspace), None);
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(2, 0)),
        "Gadget"
    );
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(0, 0)),
        "Name"
    );
}

#[gpui::test]
fn xlsx_overlay_tracks_zoom_and_scroll_then_commits_when_hidden(cx: &mut TestAppContext) {
    let (window, _, workspace) = workspace_window(cx, "scroll.csv", &b"one,two\n".repeat(200));
    run(
        cx,
        &window,
        &workspace,
        Command::Viewer(ViewerCommand::Sheet(SheetCommand::ToggleEdit)),
    );
    let sheet = sheet_view(cx, &workspace);
    let center = |cx: &TestAppContext| {
        cx.update(|cx| sheet.read(cx).cell_point_for_test(4, 1))
            .unwrap()
    };
    let bounds = |cx: &mut TestAppContext| {
        gpui::VisualTestContext::from_window((*window).into(), cx).debug_bounds("sheet-cell-editor")
    };
    let position = center(cx);
    let mut visual = gpui::VisualTestContext::from_window((*window).into(), cx);
    visual.simulate_event(gpui::MouseDownEvent {
        position,
        button: gpui::MouseButton::Left,
        click_count: 2,
        first_mouse: false,
        modifiers: gpui::Modifiers::none(),
    });
    cx.run_until_parked();
    let initial = bounds(cx).expect("editor hosted in the cell");
    assert!(initial.contains(&position));
    run(
        cx,
        &window,
        &workspace,
        Command::Viewer(ViewerCommand::Sheet(SheetCommand::ZoomIn)),
    );
    let zoomed = bounds(cx).unwrap();
    assert!(zoomed.size.width > initial.size.width);
    assert!(zoomed.size.height > initial.size.height);
    assert!(zoomed.contains(&center(cx)));
    let mut visual = gpui::VisualTestContext::from_window((*window).into(), cx);
    visual.simulate_click(zoomed.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert_eq!(edit_state(cx, &workspace), Some(((0, 4, 1), "two".into())));
    type_key(cx, &window, "x");
    type_key(cx, &window, "escape");
    assert_eq!(edit_state(cx, &workspace), None);
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(4, 1)),
        "two"
    );

    type_key(cx, &window, "z");
    let scroll = |cx: &mut TestAppContext, dy: f32| {
        let mut visual = gpui::VisualTestContext::from_window((*window).into(), cx);
        visual.simulate_event(gpui::ScrollEvent {
            position,
            delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(dy))),
            ..Default::default()
        });
        cx.run_until_parked();
    };
    scroll(cx, -30.);
    let moved = bounds(cx).unwrap();
    assert!(moved.origin.y < zoomed.origin.y);
    assert!(moved.contains(&center(cx)));
    scroll(cx, -500.);
    assert_eq!(edit_state(cx, &workspace), None);
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(4, 1)),
        "z"
    );
}
