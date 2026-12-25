//! Windowed GPUI tests for the shared cell/formula-bar edit session
//! (#419). Seam: the real `Workspace` window driven through registry
//! commands and dispatched keystrokes — the formula bar and the cell
//! overlay are two hosts of one `CellEditSession`, so focusing the bar
//! mid-edit keeps the draft, Enter commits from either surface with the
//! same move-down semantics, Escape cancels from either, and clicking the
//! bar moves the session there without losing the draft.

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
        "omni-formula-bar-{}-{}-{}",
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
    for _ in 0..visual_row {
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

fn edit_host(
    cx: &TestAppContext,
    workspace: &Entity<Workspace>,
) -> Option<omni_core::sheet_edit::EditHost> {
    let sheet = sheet_view(cx, workspace);
    cx.update(|cx| sheet.read(cx).cell_edit_host_for_test())
}

#[gpui::test]
fn focusing_the_bar_mid_edit_keeps_the_draft_and_commits_like_a_cell_edit(cx: &mut TestAppContext) {
    let (window, _path, workspace) =
        workspace_window(cx, "swap.csv", b"Name,Qty\nWidget,4\nGadget,7\n");
    sheet_command(cx, &window, &workspace, SheetCommand::ToggleEdit);
    focus_and_select(cx, &window, &workspace, 0, 1);

    // Start in-cell: typing seeds the session hosted by the overlay.
    type_key(cx, &window, "x");
    assert_eq!(
        edit_state(cx, &workspace),
        Some(((0, 0, 1), "x".to_string()))
    );
    assert_eq!(
        edit_host(cx, &workspace),
        Some(omni_core::sheet_edit::EditHost::Cell)
    );

    // The command re-hosts the same session: same target, same draft, no
    // input recreation — the text undo entity moves with it.
    sheet_command(cx, &window, &workspace, SheetCommand::FocusFormulaBar);
    assert_eq!(
        edit_state(cx, &workspace),
        Some(((0, 0, 1), "x".to_string())),
        "the swap preserves the draft"
    );
    assert_eq!(
        edit_host(cx, &workspace),
        Some(omni_core::sheet_edit::EditHost::FormulaBar)
    );

    // Typing continues in the bar without divergence.
    type_key(cx, &window, "y");
    assert_eq!(
        edit_state(cx, &workspace),
        Some(((0, 0, 1), "xy".to_string()))
    );

    // Enter commits from the bar with the in-cell move-down semantics.
    type_key(cx, &window, "enter");
    assert_eq!(edit_state(cx, &workspace), None, "Enter closes the edit");
    let sheet = sheet_view(cx, &workspace);
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(0, 1)),
        "xy",
        "the bar commit writes the same value"
    );
    assert_eq!(
        cx.update(|cx| sheet.read(cx).selection_source_for_test()),
        Some((1, 1)),
        "committing from the bar moves the selection down"
    );
    assert_eq!(
        cx.update(|cx| sheet.read(cx).undo_step_count_for_test()),
        1,
        "a bar commit is indistinguishable in SheetEdits: exactly one entry"
    );
    window
        .update(cx, |_, window, cx| {
            assert!(sheet.read(cx).grid_focus_for_test().is_focused(window));
        })
        .unwrap();

    // The identical single-host flow lands the same way: value, movement
    // and history shape.
    type_key(cx, &window, "p");
    type_key(cx, &window, "enter");
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(1, 1)),
        "p"
    );
    assert_eq!(
        cx.update(|cx| sheet.read(cx).selection_source_for_test()),
        Some((2, 1))
    );
    assert_eq!(
        cx.update(|cx| sheet.read(cx).undo_step_count_for_test()),
        2,
        "one entry per commit, whichever host committed"
    );
}

#[gpui::test]
fn focus_grid_rehosts_and_enter_escape_still_reach_the_session(cx: &mut TestAppContext) {
    let (window, _path, workspace) = workspace_window(cx, "back.csv", b"A,B\none,1\ntwo,2\n");
    sheet_command(cx, &window, &workspace, SheetCommand::ToggleEdit);
    focus_and_select(cx, &window, &workspace, 0, 0);

    type_key(cx, &window, "x");
    sheet_command(cx, &window, &workspace, SheetCommand::FocusFormulaBar);
    type_key(cx, &window, "y");
    assert_eq!(
        edit_state(cx, &workspace),
        Some(((0, 0, 0), "xy".to_string()))
    );

    // Focus Grid re-hosts into the overlay without committing or losing
    // the draft, and the grid takes focus.
    sheet_command(cx, &window, &workspace, SheetCommand::FocusGrid);
    assert_eq!(
        edit_host(cx, &workspace),
        Some(omni_core::sheet_edit::EditHost::Cell)
    );
    assert_eq!(
        edit_state(cx, &workspace),
        Some(((0, 0, 0), "xy".to_string())),
        "the draft survives the round trip"
    );
    let sheet = sheet_view(cx, &workspace);
    window
        .update(cx, |_, window, cx| {
            assert!(sheet.read(cx).grid_focus_for_test().is_focused(window));
        })
        .unwrap();

    // Enter commits from the grid side of the shared session.
    type_key(cx, &window, "enter");
    assert_eq!(edit_state(cx, &workspace), None);
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(0, 0)),
        "xy"
    );

    // Escape cancels from the grid too when a session is open.
    type_key(cx, &window, "w");
    sheet_command(cx, &window, &workspace, SheetCommand::FocusFormulaBar);
    sheet_command(cx, &window, &workspace, SheetCommand::FocusGrid);
    assert_eq!(
        edit_host(cx, &workspace),
        Some(omni_core::sheet_edit::EditHost::Cell)
    );
    type_key(cx, &window, "escape");
    assert_eq!(
        edit_state(cx, &workspace),
        None,
        "Escape cancels the session"
    );
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(1, 0)),
        "one",
        "cancel restores the pre-edit value"
    );

    // Without a session, Escape clears the selection as before. The raw
    // head is the observable here: `selected_source` falls back to the
    // first cell once the selection is gone.
    type_key(cx, &window, "escape");
    assert_eq!(
        cx.update(|cx| sheet.read(cx).selection_head_for_test()),
        None,
        "Escape with no session clears the selection as before"
    );
}

#[gpui::test]
fn clicking_the_formula_bar_moves_the_session_without_losing_the_draft(cx: &mut TestAppContext) {
    let (window, _path, workspace) = workspace_window(cx, "click.csv", b"A,B\none,1\n");
    sheet_command(cx, &window, &workspace, SheetCommand::ToggleEdit);
    focus_and_select(cx, &window, &workspace, 1, 0);

    type_key(cx, &window, "x");
    assert_eq!(
        edit_host(cx, &workspace),
        Some(omni_core::sheet_edit::EditHost::Cell)
    );
    let bar = {
        let mut visual = gpui::VisualTestContext::from_window((*window).into(), cx);
        visual.debug_bounds("sheet-formula-bar")
    };
    let mut visual = gpui::VisualTestContext::from_window((*window).into(), cx);
    visual.simulate_click(
        bar.expect("formula bar rendered").center(),
        gpui::Modifiers::none(),
    );
    cx.run_until_parked();
    assert_eq!(
        edit_host(cx, &workspace),
        Some(omni_core::sheet_edit::EditHost::FormulaBar),
        "the click moved the session to the bar"
    );
    assert_eq!(
        edit_state(cx, &workspace),
        Some(((0, 1, 0), "x".to_string())),
        "the click lost no draft"
    );

    // Typing continues, Enter commits from the bar.
    type_key(cx, &window, "y");
    type_key(cx, &window, "enter");
    let sheet = sheet_view(cx, &workspace);
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(1, 0)),
        "xy"
    );
}

#[gpui::test]
fn the_bar_seeds_the_raw_formula_text_and_escape_cancels(cx: &mut TestAppContext) {
    let (window, _path, workspace) = workspace_window(cx, "formula.xlsx", &formula_book_bytes());
    sheet_command(cx, &window, &workspace, SheetCommand::ToggleEdit);
    focus_and_select(cx, &window, &workspace, 1, 0);

    // No session: focusing the bar opens one preserved on the active cell,
    // seeded with the raw formula text rather than the cached result.
    sheet_command(cx, &window, &workspace, SheetCommand::FocusFormulaBar);
    assert_eq!(
        edit_state(cx, &workspace),
        Some(((0, 1, 0), "=2+3".to_string())),
        "the bar shows the formula text, not the cached value"
    );
    assert_eq!(
        edit_host(cx, &workspace),
        Some(omni_core::sheet_edit::EditHost::FormulaBar)
    );

    // Escape cancels from the bar: the cached value survives untouched.
    type_key(cx, &window, "z");
    type_key(cx, &window, "escape");
    assert_eq!(edit_state(cx, &workspace), None);
    let sheet = sheet_view(cx, &workspace);
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(1, 0)),
        "2",
        "the cached formula result was never written"
    );
    window
        .update(cx, |_, window, cx| {
            assert!(sheet.read(cx).grid_focus_for_test().is_focused(window));
        })
        .unwrap();
}

#[gpui::test]
fn a_bar_hosted_session_outlives_its_cell_leaving_the_viewport(cx: &mut TestAppContext) {
    let (window, _path, workspace) = workspace_window(cx, "scroll.csv", &b"one,two\n".repeat(200));
    sheet_command(cx, &window, &workspace, SheetCommand::ToggleEdit);
    focus_and_select(cx, &window, &workspace, 4, 1);

    type_key(cx, &window, "x");
    sheet_command(cx, &window, &workspace, SheetCommand::FocusFormulaBar);
    assert_eq!(
        edit_host(cx, &workspace),
        Some(omni_core::sheet_edit::EditHost::FormulaBar)
    );

    // Scrolling the target cell far out of the viewport must not commit a
    // bar-hosted session (#419, commit-when-virtualized is overlay-only).
    let sheet = sheet_view(cx, &workspace);
    let mut visual = gpui::VisualTestContext::from_window((*window).into(), cx);
    let position = cx
        .update(|cx| sheet.read(cx).cell_point_for_test(4, 1))
        .unwrap();
    visual.simulate_event(gpui::ScrollEvent {
        position,
        delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(-5000.))),
        ..Default::default()
    });
    cx.run_until_parked();
    assert_eq!(
        edit_state(cx, &workspace),
        Some(((0, 4, 1), "x".to_string())),
        "the session stayed open past the viewport"
    );

    // Enter still commits it, then the selection reveals the target.
    type_key(cx, &window, "enter");
    assert_eq!(edit_state(cx, &workspace), None);
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(4, 1)),
        "x"
    );
}

#[gpui::test]
fn an_untouched_enter_on_the_raw_formula_seed_is_a_noop_from_either_host(cx: &mut TestAppContext) {
    let (window, _path, workspace) = workspace_window(cx, "formula.xlsx", &formula_book_bytes());
    sheet_command(cx, &window, &workspace, SheetCommand::ToggleEdit);
    focus_and_select(cx, &window, &workspace, 1, 0);
    let sheet = sheet_view(cx, &workspace);
    let untouched = |cx: &TestAppContext| {
        (
            cx.update(|cx| sheet.read(cx).cell_value_for_test(1, 0)),
            cx.update(|cx| sheet.read(cx).undo_step_count_for_test()),
            cx.update(|cx| sheet.read(cx).save_status_for_test()),
        )
    };

    // ⌘E opens the bar seeded with the raw formula text.
    sheet_command(cx, &window, &workspace, SheetCommand::FocusFormulaBar);
    assert_eq!(
        edit_state(cx, &workspace),
        Some(((0, 1, 0), "=2+3".to_string()))
    );

    // Untouched Enter is a cancel-equivalent: the cached result survives,
    // no dirty flag, no undo entry, no selection movement.
    type_key(cx, &window, "enter");
    assert_eq!(edit_state(cx, &workspace), None);
    assert_eq!(
        untouched(cx),
        ("2".to_string(), 0, None),
        "the literal formula text never reached the cell"
    );
    assert_eq!(
        cx.update(|cx| sheet.read(cx).selection_source_for_test()),
        Some((1, 0)),
        "a no-op commit does not move the selection"
    );

    // The same untouched session re-hosted into the cell overlay commits
    // identically: one shared session, one no-edit semantics.
    sheet_command(cx, &window, &workspace, SheetCommand::FocusFormulaBar);
    sheet_command(cx, &window, &workspace, SheetCommand::FocusGrid);
    assert_eq!(
        edit_state(cx, &workspace),
        Some(((0, 1, 0), "=2+3".to_string()))
    );
    type_key(cx, &window, "enter");
    assert_eq!(edit_state(cx, &workspace), None);
    assert_eq!(
        untouched(cx),
        ("2".to_string(), 0, None),
        "both hosts of the raw seed no-op identically"
    );

    // Any actual typing keeps the current behavior: the literal text is
    // what commits, with the usual dirty flag and undo entry.
    sheet_command(cx, &window, &workspace, SheetCommand::FocusFormulaBar);
    type_key(cx, &window, "x");
    assert_eq!(
        edit_state(cx, &workspace),
        Some(((0, 1, 0), "=2+3x".to_string()))
    );
    type_key(cx, &window, "enter");
    assert_eq!(edit_state(cx, &workspace), None);
    assert_eq!(
        untouched(cx),
        ("=2+3x".to_string(), 1, Some("Unsaved changes".to_string())),
        "a typed change commits as before"
    );
}

#[gpui::test]
fn a_double_click_preserved_seed_still_commits_as_a_noop(cx: &mut TestAppContext) {
    let (window, _path, workspace) = workspace_window(cx, "formula.xlsx", &formula_book_bytes());
    sheet_command(cx, &window, &workspace, SheetCommand::ToggleEdit);
    focus_and_select(cx, &window, &workspace, 1, 0);
    let sheet = sheet_view(cx, &workspace);
    let position = cx
        .update(|cx| sheet.read(cx).cell_point_for_test(1, 0))
        .unwrap();

    // Double-click preserves the cached value in the overlay.
    let mut visual = gpui::VisualTestContext::from_window((*window).into(), cx);
    for click_count in [1, 2] {
        visual.simulate_event(gpui::MouseDownEvent {
            position,
            button: gpui::MouseButton::Left,
            click_count,
            first_mouse: false,
            modifiers: gpui::Modifiers::none(),
        });
        cx.run_until_parked();
    }
    assert_eq!(
        edit_state(cx, &workspace),
        Some(((0, 1, 0), "2".to_string())),
        "double-click seeds the cached value, not the formula text"
    );

    // Untouched Enter stays a no-op: value equal to baseline, no write.
    type_key(cx, &window, "enter");
    assert_eq!(edit_state(cx, &workspace), None);
    assert_eq!(
        cx.update(|cx| sheet.read(cx).cell_value_for_test(1, 0)),
        "2"
    );
    assert_eq!(cx.update(|cx| sheet.read(cx).undo_step_count_for_test()), 0);
    assert_eq!(cx.update(|cx| sheet.read(cx).save_status_for_test()), None);
}

#[test]
fn focus_verbs_have_registry_rows_and_the_shortcut_binding() {
    use crate::command_registry::{CONTEXT_BINDINGS, KEY_CTX_SHEET, PALETTE_COMMANDS};
    let focus_bar = Command::Viewer(ViewerCommand::Sheet(SheetCommand::FocusFormulaBar));
    let focus_grid = Command::Viewer(ViewerCommand::Sheet(SheetCommand::FocusGrid));
    assert!(
        PALETTE_COMMANDS
            .iter()
            .any(|s| s.command == focus_bar && s.label == "Focus Formula Bar"),
        "the palette row drives the context menu too"
    );
    assert!(PALETTE_COMMANDS.iter().any(|s| s.command == focus_grid));
    assert!(
        CONTEXT_BINDINGS
            .iter()
            .any(|(key, command, ctx)| *key == "cmd-e"
                && *command == focus_bar
                && *ctx == KEY_CTX_SHEET),
        "the shortcut, palette and context menu share one applicability truth"
    );
    assert!(
        CONTEXT_BINDINGS
            .iter()
            .any(|(key, command, ctx)| *key == "enter"
                && *command
                    == Command::Viewer(ViewerCommand::Sheet(SheetCommand::CommitCellEditDown))
                && *ctx == crate::command_registry::KEY_CTX_SHEET_NON_INPUT),
        "Enter commits from the grid side of the shared session"
    );
}

/// A two-row workbook whose second row holds a formula with cached result 2.
fn formula_book_bytes() -> Vec<u8> {
    let mut book = rust_xlsxwriter::Workbook::new();
    let sheet = book.add_worksheet();
    sheet.write(0, 0, "Head").unwrap();
    sheet
        .write_formula(1, 0, rust_xlsxwriter::Formula::new("=2+3").set_result("2"))
        .unwrap();
    book.save_to_buffer().unwrap()
}
