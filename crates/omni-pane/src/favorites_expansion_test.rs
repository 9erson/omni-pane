//! Windowed tests for sidebar section state (#571): per window, session
//! only. Listing-level order and zero-read guarantees are covered by
//! `files/listing.rs` tests.

use std::path::PathBuf;

use gpui::{
    AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _,
    TestAppContext, Window, div,
};
use gpui_component::Root;

use crate::files;
use omni_core::sidebar::SidebarSection;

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

fn collapsed(files: &Entity<files::Files>, cx: &TestAppContext) -> Vec<SidebarSection> {
    cx.update(|cx| {
        [SidebarSection::Favorites, SidebarSection::Workspace]
            .into_iter()
            .filter(|s| files.read(cx).section_collapsed(*s))
            .collect()
    })
}

#[gpui::test]
fn sections_start_expanded_even_with_an_old_persisted_flag(cx: &mut TestAppContext) {
    let (state_file, files) = launched_files("default", cx);
    assert!(collapsed(&files, cx).is_empty());
    assert!(
        !state_file.exists(),
        "a first launch must not create the state file"
    );

    std::fs::write(&state_file, br#"{"favorites_expanded": false}"#).unwrap();
    let relaunched = relaunch(&state_file, cx);
    assert!(collapsed(&relaunched, cx).is_empty());
}

#[gpui::test]
fn collapsing_is_per_window_and_never_persisted(cx: &mut TestAppContext) {
    let (state_file, files) = launched_files("toggle", cx);
    let other = relaunch(&state_file, cx);
    let roots = cx.update(|cx| files.read(cx).roots());
    let before = std::fs::read(&state_file).ok();

    for section in [SidebarSection::Favorites, SidebarSection::Workspace] {
        cx.update(|cx| files.update(cx, |f, cx| f.toggle_section(section, cx)));
    }
    cx.run_until_parked();

    assert_eq!(collapsed(&files, cx).len(), 2);
    assert!(collapsed(&other, cx).is_empty(), "other windows unaffected");
    assert_eq!(std::fs::read(&state_file).ok(), before, "nothing persisted");
    assert_eq!(cx.update(|cx| files.read(cx).expanded_dirs().len()), 0);
    assert_eq!(cx.update(|cx| files.read(cx).roots()), roots);

    cx.update(|cx| files.update(cx, |f, cx| f.toggle_section(SidebarSection::Favorites, cx)));
    assert_eq!(collapsed(&files, cx), vec![SidebarSection::Workspace]);
}

fn relaunch(state_file: &std::path::Path, cx: &mut TestAppContext) -> Entity<files::Files> {
    let (tx, rx) = std::sync::mpsc::channel();
    let root = state_file.parent().unwrap().join("workspace");
    cx.update(|_| files::set_test_state_file(state_file.to_path_buf()));
    cx.add_window(move |window, cx| {
        let f = cx.new(|cx| files::Files::new(vec![root], None, window, cx));
        tx.send(f.clone()).unwrap();
        let host = cx.new(|_| Host { files: f.clone() });
        Root::new(host, window, cx)
    });
    cx.run_until_parked();
    rx.recv().unwrap()
}
