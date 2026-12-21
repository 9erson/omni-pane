//! Windowed GPUI tests for the Explorer `+` creation menu (#274). Seam:
//! the real `Files` sidebar view plus the `#[cfg(test)]` accessors —
//! dispatching each creation action resolves the shared contextual target
//! folder and routes into the existing flows unchanged: New File and New
//! Folder open the inline creation edit (with the inline new-folder slot
//! beneath the target parent in tree mode), Add Folder to Sidebar opens
//! the dedicated dialog card, and the highlight clears on close.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use gpui::{
    AppContext as _, Focusable as _, IntoElement, ParentElement as _, Render, TestAppContext,
};
use gpui_component::Root;

use crate::files::{self, Files};
use omni_core::creation_menu::CreationAction;
use omni_core::favorites::RowSection;

struct Host {
    files: gpui::Entity<Files>,
}
impl Render for Host {
    fn render(&mut self, _: &mut gpui::Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        gpui::div().child(self.files.clone())
    }
}

fn sidebar_window(
    cx: &mut TestAppContext,
) -> (
    gpui::WindowHandle<Root>,
    gpui::Entity<Files>,
    PathBuf,
    PathBuf,
) {
    let dir = std::env::temp_dir().join(format!(
        "omni-creation-menu-window-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(dir.join("root")).unwrap();
    std::fs::create_dir_all(dir.join("root/sub")).unwrap();
    let root = dir.join("root").canonicalize().unwrap();
    let sub = root.join("sub");

    // Redirect both persisted stores to a throwaway file so tests never
    // read or write real user data.
    let state_file = std::env::temp_dir().join(format!(
        "omni-creation-menu-state-{}-{:?}.json",
        std::process::id(),
        std::thread::current().id(),
    ));
    let _ = std::fs::remove_file(&state_file);
    cx.update(|cx| {
        gpui_component::init(cx);
        files::set_test_state_file(state_file);
    });
    let slot: Rc<RefCell<Option<gpui::Entity<Files>>>> = Rc::default();
    let slot2 = slot.clone();
    let root_for_window = root.clone();
    let window = cx.add_window(move |window, cx| {
        let files = cx.new(|cx| Files::new(vec![root_for_window.clone()], None, window, cx));
        slot2.borrow_mut().replace(files.clone());
        let host = cx.new(|_| Host {
            files: files.clone(),
        });
        Root::new(host, window, cx)
    });
    cx.run_until_parked();
    let files = slot.borrow().as_ref().unwrap().clone();
    (window, files, root, sub)
}

fn run_action(
    action: CreationAction,
    window: &gpui::WindowHandle<Root>,
    files: &gpui::Entity<Files>,
    cx: &mut TestAppContext,
) {
    window
        .update(cx, |_, window, cx| {
            files.update(cx, |f, cx| f.run_creation_action(action, window, cx))
        })
        .unwrap();
    cx.run_until_parked();
}

#[gpui::test]
fn new_file_opens_inline_edit_targeting_the_resolved_folder(cx: &mut TestAppContext) {
    let (window, files, root, sub) = sidebar_window(cx);

    // No selection: the first workspace root is the target.
    run_action(CreationAction::NewFile, &window, &files, cx);
    window
        .update(cx, |_, _, cx| {
            let (highlight, edit) = files.read(cx).creation_menu_state_for_test();
            assert!(!highlight, "highlight stays cleared outside an open menu");
            let (_, target) = edit.expect("New File opens the inline creation edit");
            assert_eq!(target, root, "targets the first active root");
        })
        .unwrap();

    // A selected file resolves to its parent folder.
    let file = sub.join("note.txt");
    std::fs::write(&file, "x").unwrap();
    window
        .update(cx, |_, _, cx| {
            files.update(cx, |f, cx| f.select(&file, RowSection::Entry, cx));
        })
        .unwrap();
    run_action(CreationAction::NewFile, &window, &files, cx);
    window
        .update(cx, |_, _, cx| {
            let (_, edit) = files.read(cx).creation_menu_state_for_test();
            let (_, target) = edit.expect("New File opens the inline creation edit");
            assert_eq!(target, sub, "a selected file targets its parent folder");
        })
        .unwrap();
}

#[gpui::test]
fn new_folder_opens_inline_edit_and_expands_parent_in_tree_mode(cx: &mut TestAppContext) {
    let (window, files, _root, sub) = sidebar_window(cx);
    std::fs::create_dir_all(&sub).unwrap();
    window
        .update(cx, |_, _, cx| {
            files.update(cx, |f, cx| f.select(&sub, RowSection::Entry, cx));
        })
        .unwrap();
    run_action(CreationAction::NewFolder, &window, &files, cx);
    window
        .update(cx, |_, _, cx| {
            let f = files.read(cx);
            let (_, edit) = f.creation_menu_state_for_test();
            let (_, target) = edit.expect("New Folder opens the inline creation edit");
            assert_eq!(target, sub, "targets the selected folder itself");
            // Tree mode expands the target parent so the inline new-folder
            // creation row renders beneath it.
            assert!(f.expanded_dirs().contains(&sub), "the parent is expanded");
        })
        .unwrap();
}

#[gpui::test]
fn add_folder_opens_the_dedicated_dialog(cx: &mut TestAppContext) {
    let (window, files, root, _sub) = sidebar_window(cx);
    run_action(CreationAction::AddFolder, &window, &files, cx);
    window
        .update(cx, |_, _, cx| {
            let (open, error, value, select_all) = files.read(cx).add_dialog_state_for_test();
            assert!(open, "Add Folder opens the dedicated dialog card");
            assert_eq!(error, None);
            assert_eq!(value, root.display().to_string(), "pre-filled contextually");
            assert!(select_all, "the pre-fill is wholly selected");
        })
        .unwrap();
}

#[gpui::test]
fn highlight_closes_without_touching_state(cx: &mut TestAppContext) {
    let (window, files, _root, _sub) = sidebar_window(cx);
    window
        .update(cx, |_, _, cx| {
            files.update(cx, |f, cx| {
                f.creation_menu_close_for_test(cx);
                assert!(!f.creation_menu_open(), "close clears the highlight");
            })
        })
        .unwrap();
}
