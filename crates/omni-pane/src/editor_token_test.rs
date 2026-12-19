//! Windowed test for the Enter token invariant (issue #58) at the real
//! seam: a Python document opened in a workspace editor. Enter after a
//! colon line must indent via the effect cycle — the EnterToken path —
//! and never panic; the token makes inline re-entry into the input state
//! unrepresentable, so a clean result proves the contract held.

use gpui::{AppContext, TestAppContext};
use omni_core::Store;
use std::path::PathBuf;

use crate::{Database, Preferences, Workspace};

#[gpui::test]
fn enter_after_a_colon_line_indents_through_the_workspace(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("omni-enter-token-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let py = dir.join("token_case.py");
    std::fs::write(&py, "def f():").unwrap();
    let py_path: PathBuf = py.canonicalize().unwrap();

    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        let db = Store::open(std::path::Path::new(":memory:")).unwrap();
        cx.set_global(Database(db));
        crate::commands::install(cx);
    });
    let window = cx.add_window(|window, cx| {
        let workspace = cx.new(|cx| {
            Workspace::new(
                1,
                omni_core::Session::default(),
                vec![py_path.clone()],
                window,
                cx,
            )
        });
        // The component Root shell is required: the workspace render path
        // and key dispatch resolve theme and focus through it.
        gpui_component::Root::new(workspace, window, cx)
    });

    // The argv-opened document materializes as the active editor with the
    // caret at the end of the colon line.
    cx.run_until_parked();
    cx.dispatch_keystroke(
        window.clone().into(),
        gpui::Keystroke::parse("end").unwrap(),
    );
    cx.run_until_parked();
    // Enter fires the language arm: the token defers the indent to the
    // effect cycle. A panic here is the bug class the token exists for.
    cx.dispatch_keystroke(
        window.clone().into(),
        gpui::Keystroke::parse("enter").unwrap(),
    );
    cx.run_until_parked();
    // Save through the same command dispatch and read the file back.
    cx.dispatch_keystroke(
        window.clone().into(),
        gpui::Keystroke::parse("cmd-s").unwrap(),
    );
    cx.run_until_parked();

    let saved = std::fs::read_to_string(&py_path).unwrap();
    assert_eq!(
        saved, "def f():\n    ",
        "Enter after a colon line indents through the deferred token"
    );
    std::fs::remove_dir_all(dir).ok();
}
