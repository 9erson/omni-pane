//! Windowed GPUI tests for the Explorer sidebar's unified path bar
//! (#277). Seam: the real `Files` view plus the `#[cfg(test)]`
//! accessors — the sidebar editor pre-fills its active root (first
//! configured root here), a valid submission outside the existing roots
//! reveals the target and adds its containing folder as a root,
//! submitting the active root exits cleanly without re-flashing, and an
//! invalid submission keeps the draft byte-for-byte with an inline error.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use gpui::{AppContext, Focusable as _, IntoElement, ParentElement as _, Render, TestAppContext};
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

fn temp_tree(tag: &str) -> (PathBuf, PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "omni-sidebar-path-bar-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::write(dir.join("note.txt"), "hello").unwrap();
    let outside = std::env::temp_dir().join(format!(
        "omni-sidebar-path-bar-{}-outside-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&outside).unwrap();
    (dir.canonicalize().unwrap(), outside.canonicalize().unwrap())
}

fn sidebar_window(
    root: PathBuf,
    cx: &mut TestAppContext,
) -> (gpui::WindowHandle<Root>, gpui::Entity<files::Files>) {
    let state_file = std::env::temp_dir().join(format!(
        "omni-sidebar-path-bar-state-{}-{:?}.json",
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
        // No `directory`: this Files surface is the sidebar tree.
        let files = cx.new(|cx| files::Files::new(vec![root], None, window, cx));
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

#[gpui::test]
fn sidebar_edit_prefills_active_root_and_unchanged_submit_exits(cx: &mut TestAppContext) {
    let (root, _outside) = temp_tree("prefill");
    let (window, files) = sidebar_window(root.clone(), cx);

    window
        .update(cx, |_, window, cx| {
            files.update(cx, |f, cx| f.begin_path_edit_for_test(window, cx));
        })
        .unwrap();
    cx.run_until_parked();

    // No selection: the active root is the first configured root.
    let (editing, error, draft) = state(&files, &window, cx);
    assert!(editing, "the sidebar path editor opens");
    assert_eq!(error, None);
    assert_eq!(Some(draft), Some(root.display().to_string()));

    // Submitting the active root unchanged exits cleanly, no re-flash.
    window
        .update(cx, |_, window, cx| {
            files.update(cx, |f, cx| {
                f.submit_path_bar_for_test(&root.display().to_string(), window, cx)
            });
        })
        .unwrap();
    cx.run_until_parked();
    let (editing, error, _) = state(&files, &window, cx);
    assert!(!editing, "unchanged submit exits without re-flashing");
    assert_eq!(error, None);
}

#[gpui::test]
fn sidebar_submit_outside_roots_reveals_and_adds_the_root(cx: &mut TestAppContext) {
    let (root, outside) = temp_tree("outside");
    let (window, files) = sidebar_window(root.clone(), cx);

    window
        .update(cx, |_, window, cx| {
            files.update(cx, |f, cx| f.begin_path_edit_for_test(window, cx));
        })
        .unwrap();
    cx.run_until_parked();

    window
        .update(cx, |_, window, cx| {
            files.update(cx, |f, cx| {
                f.submit_path_bar_for_test(&outside.display().to_string(), window, cx)
            });
        })
        .unwrap();
    cx.run_until_parked();

    // The outside folder became a root and is now the selected reveal
    // target; editing closed back to the unfocused breadcrumb.
    let (editing, error, _) = state(&files, &window, cx);
    assert!(!editing, "valid reveal closes the editor");
    assert_eq!(error, None);
    let roots = cx.update(|cx| files.read(cx).roots());
    assert!(
        roots.iter().any(|p| p == &outside),
        "the containing folder outside existing roots was added as a root"
    );
    let selected = cx.update(|cx| {
        files
            .read(cx)
            .selected()
            .map(|p| p.canonicalize().unwrap().to_path_buf())
    });
    assert_eq!(selected, Some(outside));
}

#[gpui::test]
fn sidebar_invalid_submit_keeps_draft_and_shows_the_error(cx: &mut TestAppContext) {
    let (root, _outside) = temp_tree("invalid");
    let (window, files) = sidebar_window(root.clone(), cx);

    window
        .update(cx, |_, window, cx| {
            files.update(cx, |f, cx| f.begin_path_edit_for_test(window, cx));
        })
        .unwrap();
    cx.run_until_parked();

    window
        .update(cx, |_, window, cx| {
            files.update(cx, |f, cx| {
                f.submit_path_bar_for_test("relative/path", window, cx)
            });
        })
        .unwrap();
    cx.run_until_parked();

    let (editing, error, draft) = state(&files, &window, cx);
    assert!(editing, "invalid submission keeps the editor open");
    assert!(error.is_some(), "the inline error is shown");
    assert_eq!(
        Some(draft),
        Some(root.display().to_string()),
        "the draft stays byte-for-byte unchanged"
    );
}
