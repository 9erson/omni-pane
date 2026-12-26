//! The harness shared by the windowed spreadsheet tests: a real workspace
//! window over one scratch file, driven by commands and keystrokes.

use gpui::{Entity, TestAppContext};
use std::path::PathBuf;

use crate::Workspace;
use crate::commands::Command;
use crate::viewer_commands::{SheetCommand, ViewerCommand};

pub(crate) type RootHandle = gpui::WindowHandle<gpui_component::Root>;

/// A workspace with one tab on a scratch file named `tag` holding `contents`.
pub(crate) fn workspace_window(
    cx: &mut TestAppContext,
    tag: &'static str,
    contents: &[u8],
) -> (RootHandle, PathBuf, Entity<Workspace>) {
    let dir = std::env::temp_dir().join(format!(
        "omni-sheet-test-{}-{}-{}",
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
    let (window, workspace) = crate::accessibility_tree::open_workspace(vec![path.clone()], cx);
    (window, path, workspace)
}

pub(crate) fn run(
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

pub(crate) fn sheet_command(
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
/// are live, then step the selection head from `(0, 0)` to
/// `(visual_row, col)` through the move command (as the arrow keys would).
pub(crate) fn focus_and_select(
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

pub(crate) fn sheet_view(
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

pub(crate) fn type_key(cx: &mut TestAppContext, window: &RootHandle, key: &str) {
    // Each keystroke in its own update: key events draw synchronously and
    // drawing inside an update double-leases the Root (path-bar prior art).
    crate::untyped(window)
        .update(cx, |_, window, cx| {
            window.dispatch_keystroke(crate::commands::parse_keystroke(key).unwrap(), cx);
        })
        .unwrap();
    cx.run_until_parked();
}
