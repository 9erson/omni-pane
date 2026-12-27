//! Windowed GPUI tests for the unified in-place path bar in directory
//! tabs (#275). Seam: the real `Files` view plus the `#[cfg(test)]`
//! accessors — focus reveals a pre-filled editing session, invalid
//! submissions keep the edit open with the draft unchanged plus an
//! inline error, valid navigation closes the edit and moves the tab,
//! and Escape restores the unfocused breadcrumb without navigating.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use gpui::{AppContext, IntoElement, ParentElement as _, Render, TestAppContext};
use gpui_component::Root;

use crate::files;

struct Host {
    files: gpui::Entity<files::Files>,
}
impl Render for Host {
    fn render(&mut self, _: &mut gpui::Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        gpui::div().child(self.files.clone())
    }
}

fn temp_tree(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "omni-path-bar-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::write(dir.join("note.txt"), "hello").unwrap();
    omni_core::file_ops::canonical(&dir).unwrap()
}

fn files_window(
    directory: PathBuf,
    cx: &mut TestAppContext,
) -> (gpui::WindowHandle<Root>, gpui::Entity<files::Files>) {
    let state_file = std::env::temp_dir().join(format!(
        "omni-path-bar-state-{}-{:?}.json",
        std::process::id(),
        std::thread::current().id(),
    ));
    let _ = std::fs::remove_file(&state_file);
    cx.update(|cx| {
        gpui_component::init(cx);
        files::set_test_state_file(state_file);
    });
    let slot: Rc<RefCell<Option<gpui::Entity<files::Files>>>> = Rc::default();
    let slot2 = slot.clone();
    let window = cx.add_window(move |window, cx| {
        let files = cx.new(|cx| files::Files::new(Vec::new(), Some(directory), window, cx));
        slot2.borrow_mut().replace(files.clone());
        let host = cx.new(|_| Host {
            files: files.clone(),
        });
        Root::new(host, window, cx)
    });
    cx.run_until_parked();
    let files = slot.borrow().as_ref().unwrap().clone();
    (window, files)
}

fn state(
    files: &gpui::Entity<files::Files>,
    window: &gpui::WindowHandle<Root>,
    cx: &TestAppContext,
) -> (bool, Option<String>, String) {
    let _ = window;
    cx.update(|cx| files.read(cx).path_bar_state_for_test(cx))
}

fn current_directory(
    files: &gpui::Entity<files::Files>,
    window: &gpui::WindowHandle<Root>,
    cx: &TestAppContext,
) -> Option<PathBuf> {
    let _ = window;
    cx.update(|cx| files.read(cx).directory())
}

#[gpui::test]
fn focus_opens_prefilled_edit_and_invalid_submit_keeps_it(cx: &mut TestAppContext) {
    let dir = temp_tree("invalid");
    let (window, files) = files_window(dir.clone(), cx);

    window
        .update(cx, |_, window, cx| {
            files.update(cx, |f, cx| f.begin_path_edit_for_test(window, cx));
        })
        .unwrap();
    cx.run_until_parked();

    let (editing, error, draft) = state(&files, &window, cx);
    assert!(editing, "focusing the path bar opens the editor");
    assert_eq!(error, None);
    assert_eq!(Some(draft), Some(dir.display().to_string()));

    // A relative submission keeps the edit open, leaves the draft
    // byte-for-byte unchanged, and shows the inline error.
    window
        .update(cx, |_, window, cx| {
            files.update(cx, |f, cx| {
                f.submit_path_bar_for_test("not/absolute", window, cx)
            });
        })
        .unwrap();
    let (editing, error, draft) = state(&files, &window, cx);
    assert!(editing, "invalid submission keeps the editor open");
    assert!(error.is_some(), "invalid submission shows the inline error");
    assert_eq!(Some(draft), Some(dir.display().to_string()));

    // Editing the draft (a real keystroke fires InputEvent::Change) clears
    // the inline error while the edit stays open. Each keystroke is
    // dispatched in its own update: a key event draws synchronously, and
    // drawing inside an update double-leases the Root.
    for key in ["a", "b", "c"] {
        crate::untyped(window)
            .update(cx, |_, window, cx| {
                window.dispatch_keystroke(crate::commands::parse_keystroke(key).unwrap(), cx);
            })
            .unwrap();
        cx.run_until_parked();
    }
    let (editing, error, draft) = state(&files, &window, cx);
    assert!(editing);
    assert_eq!(error, None, "editing the draft clears the inline error");
    // The editor pre-fills fully selected, so the three keystrokes replace
    // the whole path rather than appending to it.
    assert_eq!(Some(draft), Some("abc".to_string()));

    // A valid directory submission navigates and closes the editor.
    window
        .update(cx, |_, window, cx| {
            files.update(cx, |f, cx| f.submit_path_bar_for_test("/tmp", window, cx));
        })
        .unwrap();
    cx.run_until_parked();
    let (editing, error, _) = state(&files, &window, cx);
    assert!(!editing, "valid navigation closes the editor");
    assert_eq!(error, None);
    assert_eq!(
        current_directory(&files, &window, cx),
        Some(PathBuf::from("/tmp"))
    );
}

#[gpui::test]
fn escape_reverts_without_navigating(cx: &mut TestAppContext) {
    let dir = temp_tree("escape");
    let (window, files) = files_window(dir.clone(), cx);

    window
        .update(cx, |_, window, cx| {
            files.update(cx, |f, cx| f.begin_path_edit_for_test(window, cx));
        })
        .unwrap();
    cx.run_until_parked();

    // Clicking away / Escape reverts: the edit closes, no navigation, and
    // the transient error (if any) is cleared. Escape is dispatched outside
    // any update — key events draw synchronously and drawing inside an
    // update double-leases the Root.
    window
        .update(cx, |_, window, cx| {
            files.update(cx, |f, cx| {
                f.submit_path_bar_for_test("not/absolute", window, cx)
            });
        })
        .unwrap();
    cx.dispatch_keystroke(
        window.clone().into(),
        gpui::Keystroke::parse("escape").unwrap(),
    );
    cx.run_until_parked();

    let (editing, error, _) = state(&files, &window, cx);
    assert!(!editing, "escape restores the unfocused breadcrumb");
    assert_eq!(error, None);
    assert_eq!(
        current_directory(&files, &window, cx).map(|p| p.canonicalize().unwrap()),
        Some(dir.clone())
    );
}

#[gpui::test]
fn unchanged_submit_exits_without_navigation(cx: &mut TestAppContext) {
    let dir = temp_tree("unchanged");
    let (window, files) = files_window(dir.clone(), cx);

    window
        .update(cx, |_, window, cx| {
            files.update(cx, |f, cx| f.begin_path_edit_for_test(window, cx));
            files.update(cx, |f, cx| {
                f.submit_path_bar_for_test(&dir.display().to_string(), window, cx)
            });
        })
        .unwrap();
    cx.run_until_parked();

    let (editing, error, _) = state(&files, &window, cx);
    assert!(!editing, "submitting the current directory exits editing");
    assert_eq!(error, None);
    assert_eq!(
        current_directory(&files, &window, cx).map(|p| p.canonicalize().unwrap()),
        Some(dir.clone())
    );
}
