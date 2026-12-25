//! Windowed GPUI tests for the spreadsheet save/close safety pins (#421).
//! Seam: the real `Workspace` window driven through registry commands,
//! dispatched keystrokes, the close prompt and the view's own save entry —
//! the same seams ⌘S, the toolbar, the palette, the context menu and the
//! close prompt all reach. The four pins: exact-revision close, typing
//! during an in-flight save, failed-save byte identity with dirty
//! retention, and watcher-decline draft retention, plus the refusal
//! message parity between the palette and the context menu.

use gpui::{AppContext, Entity, TestAppContext};
use omni_core::Store;
use std::path::PathBuf;
use std::time::Duration;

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
        "omni-sheet-save-close-{}-{}-{}",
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

fn sheet_command(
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

/// Focus the sheet surface and put the selection head on `(row, col)` the
/// way the arrow keys would.
fn focus_and_select(
    cx: &mut TestAppContext,
    window: &RootHandle,
    workspace: &Entity<Workspace>,
    row: usize,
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
    for _ in 0..row {
        sheet_command(cx, window, workspace, SheetCommand::MoveSelection(1, 0));
    }
    for _ in 0..col {
        sheet_command(cx, window, workspace, SheetCommand::MoveSelection(0, 1));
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
    crate::untyped(window)
        .update(cx, |_, window, cx| {
            window.dispatch_keystroke(crate::commands::parse_keystroke(key).unwrap(), cx);
        })
        .unwrap();
    cx.run_until_parked();
}

/// Dispatch a keystroke without draining the executor: the only way a
/// keystroke can deterministically land *while* a save is in flight (the
/// background write only runs at the next park).
fn type_key_in_flight(cx: &mut TestAppContext, window: &RootHandle, key: &str) {
    crate::untyped(window)
        .update(cx, |_, window, cx| {
            window.dispatch_keystroke(crate::commands::parse_keystroke(key).unwrap(), cx);
        })
        .unwrap();
}

fn tab_alive(cx: &TestAppContext, workspace: &Entity<Workspace>, id: omni_core::Id) -> bool {
    cx.update(|cx| workspace.read(cx).state.tab(id).is_some())
}

/// Pin 1 — the exact-revision close wait. Closing a dirty sheet tab must
/// prompt, then save, and only close once the exact edited revision is on
/// disk: the final keystrokes are in the file before the tab disappears.
#[gpui::test]
fn close_saves_the_exact_edited_revision_before_the_tab_closes(cx: &mut TestAppContext) {
    let (window, path, workspace) = workspace_window(cx, "close.csv", b"Name,Qty\nWidget,4\n");
    sheet_command(cx, &window, &workspace, SheetCommand::ToggleEdit);
    focus_and_select(cx, &window, &workspace, 0, 1);
    type_key(cx, &window, "a");
    type_key(cx, &window, "enter");

    let id = cx.update(|cx| workspace.read(cx).state.current());
    run(cx, &window, &workspace, Command::Close);
    assert!(
        cx.has_pending_prompt(),
        "a dirty sheet tab prompts before closing"
    );
    assert!(
        tab_alive(cx, &workspace, id),
        "the prompt holds the tab open"
    );

    cx.simulate_prompt_answer("Save");
    cx.run_until_parked();
    assert!(
        !tab_alive(cx, &workspace, id),
        "consented close completes after the save lands"
    );
    assert_eq!(
        std::fs::read(&path).unwrap(),
        b"Name,a\nWidget,4\n",
        "the edited revision is on disk before the close completes"
    );
}

/// Pin 2 — typing during an in-flight save. Keystrokes that land while a
/// save runs must stay dirty after it completes (revision-gated
/// mark-saved), and the tab must not close until a later save covers the
/// newer revision.
#[gpui::test]
async fn typing_during_an_in_flight_save_keeps_newer_edits_dirty(cx: &mut TestAppContext) {
    let (window, path, workspace) = workspace_window(cx, "race.csv", b"Name,Qty\nWidget,4\n");
    sheet_command(cx, &window, &workspace, SheetCommand::ToggleEdit);
    focus_and_select(cx, &window, &workspace, 0, 1);
    type_key(cx, &window, "a");
    type_key(cx, &window, "enter");

    let sheet = sheet_view(cx, &workspace);
    let id = cx.update(|cx| workspace.read(cx).state.current());
    // Begin the save without draining the executor, so the background
    // write is still in flight when the next keystrokes land.
    let save = cx.update(|cx| sheet.update(cx, |sheet, cx| sheet.save_edits(cx)));
    type_key_in_flight(cx, &window, "b");
    type_key_in_flight(cx, &window, "enter");
    cx.run_until_parked();

    assert_eq!(
        save.await,
        Err("Earlier revision saved · newer changes remain".into()),
        "the save reports the older revision, never a clean Ok"
    );
    assert!(tab_alive(cx, &workspace, id), "a raced save never closes");
    assert!(
        cx.update(|cx| sheet.read(cx).is_dirty()),
        "the newer keystrokes stay dirty after the save"
    );
    assert_eq!(
        std::fs::read(&path).unwrap(),
        b"Name,a\nWidget,4\n",
        "disk holds exactly the revision the save started with"
    );
    assert_eq!(
        cx.update(|cx| sheet.read(cx).save_status_for_test()),
        Some("Earlier revision saved · newer changes remain".to_owned())
    );

    // The next close-save covers the exact newer revision, then closes.
    run(cx, &window, &workspace, Command::Close);
    assert!(cx.has_pending_prompt(), "the retained draft still prompts");
    cx.simulate_prompt_answer("Save");
    cx.run_until_parked();
    assert!(!tab_alive(cx, &workspace, id));
    // Enter after "a" moved the selection down, so the raced "b" belongs
    // to (1,1): the close must put that exact newer revision on disk.
    assert_eq!(
        std::fs::read(&path).unwrap(),
        b"Name,a\nWidget,b\n",
        "the close saved the exact newer revision"
    );
}

/// Pin 3 — failed-save byte identity. A save the format refuses leaves the
/// target byte-identical and the edits still dirty and editable, with the
/// refusal reason surfaced.
#[gpui::test]
async fn a_failed_save_leaves_the_file_byte_identical_and_the_edits_editable(
    cx: &mut TestAppContext,
) {
    // A single-sheet workbook holding a formula: every edit save is
    // refused (lossless-only), but the grid still edits.
    let mut book = rust_xlsxwriter::Workbook::new();
    let sheet_ws = book.add_worksheet();
    sheet_ws.write(0, 0, "Head").unwrap();
    sheet_ws
        .write_formula(1, 0, rust_xlsxwriter::Formula::new("=2+3").set_result("2"))
        .unwrap();
    let bytes = book.save_to_buffer().unwrap();
    let (window, path, workspace) = workspace_window(cx, "refuse.xlsx", &bytes);
    sheet_command(cx, &window, &workspace, SheetCommand::ToggleEdit);
    focus_and_select(cx, &window, &workspace, 1, 0);
    type_key(cx, &window, "z");
    type_key(cx, &window, "enter");

    let sheet = sheet_view(cx, &workspace);
    assert!(
        cx.update(|cx| sheet.read(cx).is_dirty()),
        "the edit is unsaved before the attempt"
    );

    let before = std::fs::read(&path).unwrap();
    let save = cx.update(|cx| sheet.update(cx, |sheet, cx| sheet.save_edits(cx)));
    let reason = save.await.unwrap_err();
    assert_eq!(
        reason,
        "Saving would replace formulas with their last results"
    );
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "a refused save leaves the file byte-identical"
    );
    assert!(
        cx.update(|cx| sheet.read(cx).is_dirty()),
        "the refused save keeps the edits dirty"
    );
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(1, 0)),
        "z",
        "the draft stays editable in the grid"
    );
    assert_eq!(
        cx.update(|cx| sheet.read(cx).undo_step_count_for_test()),
        1,
        "the edit history survives the failed save"
    );
    assert_eq!(
        cx.update(|cx| sheet.read(cx).save_status_for_test()),
        Some(reason.clone())
    );

    // Still editable after the failure: undo returns the cached result.
    sheet_command(cx, &window, &workspace, SheetCommand::Undo);
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(1, 0)),
        "2",
        "the draft can be undone after a failed save"
    );
}

/// Pin 4 — watcher-decline draft retention. When the file changes on disk
/// while the sheet is dirty, the reload is declined, the in-progress draft
/// survives untouched, and the next save refuses to clobber the external
/// bytes instead of silently overwriting them.
#[gpui::test]
async fn a_declined_reload_keeps_the_draft_and_the_next_save_refuses_to_clobber(
    cx: &mut TestAppContext,
) {
    let (window, path, workspace) = workspace_window(cx, "decline.csv", b"Name,Qty\nWidget,4\n");
    sheet_command(cx, &window, &workspace, SheetCommand::ToggleEdit);
    focus_and_select(cx, &window, &workspace, 1, 1);
    type_key(cx, &window, "d");
    type_key(cx, &window, "enter");
    let sheet = sheet_view(cx, &workspace);
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(1, 1)),
        "d"
    );

    let external = b"Name,Qty\nWidget,EXTERNAL\n";
    std::fs::write(&path, external).unwrap();

    // The poll loop uses real one-second timers; wait for the decline
    // notice with a deadline instead of counting ticks.
    let mut declined = false;
    for _ in 0..6 {
        std::thread::sleep(Duration::from_millis(1100));
        cx.executor().advance_clock(Duration::from_millis(1100));
        cx.run_until_parked();
        if cx.update(|cx| sheet.read(cx).save_status_for_test())
            == Some("File changed on disk · export a copy to retain edits".to_owned())
        {
            declined = true;
            break;
        }
    }
    assert!(
        declined,
        "the dirty sheet declines the reload with a notice"
    );
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(1, 1)),
        "d",
        "the in-progress draft survives the declined reload"
    );
    assert!(
        cx.update(|cx| sheet.read(cx).is_dirty()),
        "the draft is still unsaved"
    );
    assert_eq!(
        std::fs::read(&path).unwrap(),
        external,
        "disk keeps the external bytes"
    );

    // Saving now must conflict against the loaded revision, never blindly
    // overwrite the external bytes.
    let save = cx.update(|cx| sheet.update(cx, |sheet, cx| sheet.save_edits(cx)));
    assert_eq!(
        save.await,
        Err("Save failed: File changed on disk · export a copy instead".into())
    );
    assert_eq!(std::fs::read(&path).unwrap(), external);
    assert!(
        cx.update(|cx| sheet.read(cx).is_dirty()),
        "the draft is still dirty after the refused save"
    );
}

/// Refusal-message parity (#421): the palette row and the context-menu row
/// are the same registry command, and dispatching it — the one path every
/// entry point runs — surfaces exactly the refusal the pure evaluator
/// names, before any byte is written.
#[gpui::test]
fn save_refusal_is_identical_from_the_palette_and_the_context_menu(cx: &mut TestAppContext) {
    use crate::viewer_shell::{ViewerMenuBuilder, ViewerMenuEntry};

    let save = Command::Viewer(ViewerCommand::Sheet(SheetCommand::SaveEdits));
    // One registry truth: the palette row and the rows the sheet's context
    // menu is generated from carry the same command under the same label.
    let palette = crate::command_registry::PALETTE_COMMANDS
        .iter()
        .find(|spec| spec.command == save)
        .expect("the palette lists Save Spreadsheet");
    assert_eq!(palette.label, "Save Spreadsheet");
    let menu_rows: Vec<_> =
        ViewerMenuBuilder::registry(|c| matches!(c, Command::Viewer(ViewerCommand::Sheet(_))))
            .build()
            .into_iter()
            .filter_map(|entry| match entry {
                ViewerMenuEntry::Row(row) => Some(row),
                ViewerMenuEntry::Separator => None,
            })
            .collect();
    let menu_row = menu_rows
        .iter()
        .find(|row| row.command == save)
        .expect("the sheet context menu lists the same save command");
    assert_eq!(menu_row.label, palette.label);

    // Dispatching it on a refusing workbook surfaces the same message the
    // pure evaluator produces — the palette, the context menu and ⌘S
    // cannot disagree.
    let mut book = rust_xlsxwriter::Workbook::new();
    let sheet_ws = book.add_worksheet();
    sheet_ws.write(0, 0, "Head").unwrap();
    sheet_ws
        .write_formula(1, 0, rust_xlsxwriter::Formula::new("=2+3").set_result("2"))
        .unwrap();
    let bytes = book.save_to_buffer().unwrap();
    let (window, path, workspace) = workspace_window(cx, "parity.xlsx", &bytes);
    sheet_command(cx, &window, &workspace, SheetCommand::ToggleEdit);
    focus_and_select(cx, &window, &workspace, 1, 0);
    type_key(cx, &window, "z");
    type_key(cx, &window, "enter");

    let sheet = sheet_view(cx, &workspace);
    let expected = cx.update(|cx| sheet.read(cx).refusal_reason_for_test());
    let before = std::fs::read(&path).unwrap();

    // Both entry points share one dispatch: the workspace command runner
    // (`workspace_run`) the palette and the popup `run_cb` both call.
    sheet_command(cx, &window, &workspace, SheetCommand::SaveEdits);
    assert_eq!(
        cx.update(|cx| sheet.read(cx).save_status_for_test()),
        expected.clone(),
        "the dispatched refusal matches the pure evaluation verbatim"
    );
    assert_eq!(
        expected.as_deref(),
        Some("Saving would replace formulas with their last results")
    );
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "the refusal is evaluated before any byte is written"
    );
    assert!(
        cx.update(|cx| sheet.read(cx).is_dirty()),
        "a refused save keeps the draft"
    );
}
