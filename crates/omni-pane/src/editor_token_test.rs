//! Windowed test for the Enter token invariant (issue #58) at the real
//! seam: a Python document opened in a workspace editor. Enter after a
//! colon line must indent via the effect cycle — the EnterToken path —
//! and never panic; the token makes inline re-entry into the input state
//! unrepresentable, so a clean result proves the contract held.

use gpui::TestAppContext;
use std::path::PathBuf;

#[gpui::test]
fn enter_after_a_colon_line_indents_through_the_workspace(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("omni-enter-token-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let py = dir.join("token_case.py");
    std::fs::write(&py, "def f():").unwrap();
    let py_path: PathBuf = py.canonicalize().unwrap();

    let (window, _) = crate::accessibility_tree::open_workspace(vec![py_path.clone()], cx);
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
