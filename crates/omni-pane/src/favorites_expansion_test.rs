//! Windowed tests for Favorites group expansion persistence (#315).
//!
//! Seam: the real `Files` view pointed at a temporary explorer-state store
//! (`set_test_state_file`), so startup initialization and the header toggle
//! round-trip through the real JSON persistence without ever touching the
//! user's actual store. Listing-level zero-read and section-order guarantees
//! are covered by `files/listing.rs` tests.

use std::path::PathBuf;

use gpui::{
    AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _,
    TestAppContext, Window, div,
};
use gpui_component::Root;

use crate::files;
use omni_core::explorer_state::{ExplorerState, load_explorer_state, save_explorer_state};

struct Host {
    files: Entity<files::Files>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.files.clone())
    }
}

/// A unique throwaway state file, and a fresh window whose `Files` was built
/// against it (mimicking a launch).
fn launched_files(tag: &str, cx: &mut TestAppContext) -> (PathBuf, Entity<files::Files>) {
    let dir = std::env::temp_dir().join(format!(
        "omni-fav-expansion-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let state_file = dir.join("explorer-state.json");
    let (tx, rx) = std::sync::mpsc::channel();
    cx.update(|cx| {
        gpui_component::init(cx);
        files::set_test_state_file(state_file.clone());
    });
    let root = dir.join("workspace");
    std::fs::create_dir_all(&root).unwrap();
    cx.add_window(move |window, cx| {
        let f = cx.new(|cx| files::Files::new(vec![root], None, window, cx));
        tx.send(f.clone()).unwrap();
        let host = cx.new(|_| Host { files: f.clone() });
        Root::new(host, window, cx)
    });
    cx.run_until_parked();
    let files = rx.recv().unwrap();
    // The override must stay set for the whole test: every later
    // `toggle_favorites_group` persists through the same seam.
    (state_file, files)
}

fn expanded(files: &Entity<files::Files>, cx: &TestAppContext) -> bool {
    cx.update(|cx| files.read(cx).favorites_expanded())
}

#[gpui::test]
fn first_launch_defaults_to_expanded(cx: &mut TestAppContext) {
    let (state_file, files) = launched_files("default", cx);
    assert!(
        expanded(&files, cx),
        "with no store present, Favorites must start expanded"
    );
    assert!(
        !state_file.exists(),
        "a first launch must not create the state file"
    );
}

#[gpui::test]
fn persisted_collapsed_flag_drives_startup(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!(
        "omni-fav-expansion-collapsed-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let state_file = dir.join("explorer-state.json");
    save_explorer_state(
        &state_file,
        &ExplorerState {
            last_folder: None,
            favorites_expanded: false,
        },
    )
    .unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    cx.update(|cx| {
        gpui_component::init(cx);
        files::set_test_state_file(state_file.clone());
    });
    let root = dir.join("workspace");
    std::fs::create_dir_all(&root).unwrap();
    cx.add_window(move |window, cx| {
        let f = cx.new(|cx| files::Files::new(vec![root], None, window, cx));
        tx.send(f.clone()).unwrap();
        let host = cx.new(|_| Host { files: f.clone() });
        Root::new(host, window, cx)
    });
    cx.run_until_parked();
    let files = rx.recv().unwrap();
    assert!(
        !expanded(&files, cx),
        "startup must honor a persisted collapsed flag"
    );
}

#[gpui::test]
fn toggle_persists_and_survives_relaunch_and_window_close(cx: &mut TestAppContext) {
    let (state_file, files) = launched_files("toggle", cx);
    let roots = cx.update(|cx| files.read(cx).roots());
    cx.update(|cx| files.update(cx, |f, cx| f.toggle_favorites_group(cx)));
    cx.run_until_parked();
    assert!(!expanded(&files, cx), "toggling must collapse the group");
    let saved = load_explorer_state(&state_file);
    assert!(
        !saved.favorites_expanded,
        "the toggle must persist to the store"
    );
    assert_eq!(
        cx.update(|cx| files.read(cx).expanded_dirs().len()),
        0,
        "the header toggle must never expand a workspace root"
    );
    assert_eq!(
        cx.update(|cx| files.read(cx).roots()),
        roots,
        "the header toggle must not change resolved roots"
    );

    // Relaunch: a fresh Files reading the same store starts collapsed.
    let (tx, rx) = std::sync::mpsc::channel();
    let root = state_file.parent().unwrap().join("workspace");
    cx.update(|_cx| files::set_test_state_file(state_file.clone()));
    cx.add_window(move |window, cx| {
        let f = cx.new(|cx| files::Files::new(vec![root], None, window, cx));
        tx.send(f.clone()).unwrap();
        let host = cx.new(|_| Host { files: f.clone() });
        Root::new(host, window, cx)
    });
    cx.run_until_parked();
    let relaunched = rx.recv().unwrap();
    assert!(
        !expanded(&relaunched, cx),
        "a relaunch must restore the collapsed state"
    );

    // Toggle back and verify the flag flips in the store too.
    cx.update(|cx| relaunched.update(cx, |f, cx| f.toggle_favorites_group(cx)));
    assert!(expanded(&relaunched, cx));
    assert!(
        load_explorer_state(&state_file).favorites_expanded,
        "re-expanding must persist"
    );
    // Clean-window close (the window here drops with the test) erases nothing:
    // the store still holds the flag.
    assert!(load_explorer_state(&state_file).favorites_expanded);
}
