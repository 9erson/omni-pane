//! Directory-tab footer selection summary wiring (#297).
//!
//! Seam: the real `Files` view over a temporary on-disk tree, asserting
//! through the same `selection_footer` projection slice the directory tab
//! feeds `TabSummary::Directory` (and therefore `TabFooterInfo`). The pure
//! left-line formatting lives in `omni-core`'s `tab_footer` tests.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use gpui::{
    AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _,
    TestAppContext, Window, div,
};
use gpui_component::Root;
use omni_core::favorites::RowSection;

use super::Files;

struct Host {
    files: Entity<Files>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.files.clone())
    }
}

/// (root, sub, a.txt, b.txt)
fn temp_tree(tag: &str) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
    let root = std::env::temp_dir().join(format!("omni-footer-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("a.txt"), b"a").unwrap();
    std::fs::write(root.join("b.txt"), b"b").unwrap();
    let root = root.canonicalize().unwrap();
    (
        root.clone(),
        root.join("sub"),
        root.join("a.txt"),
        root.join("b.txt"),
    )
}

fn directory_tab(tag: &str, cx: &mut TestAppContext) -> (Entity<Files>, PathBuf, PathBuf, PathBuf) {
    let (root, sub, a, b) = temp_tree(tag);
    let state_file = std::env::temp_dir().join(format!(
        "omni-footer-state-{}-{:?}.json",
        std::process::id(),
        std::thread::current().id(),
    ));
    let _ = std::fs::remove_file(&state_file);
    cx.update(|cx| {
        gpui_component::init(cx);
        super::set_test_state_file(state_file);
    });
    let slot: Rc<RefCell<Option<Entity<Files>>>> = Rc::default();
    let slot2 = slot.clone();
    let root_for_window = root.clone();
    let _window = cx.add_window(move |window, cx| {
        let files = cx.new(|cx| {
            Files::new(
                vec![root_for_window.clone()],
                Some(root_for_window.clone()),
                window,
                cx,
            )
        });
        slot2.borrow_mut().replace(files.clone());
        let host = cx.new(|_| Host { files });
        Root::new(host, window, cx)
    });
    cx.run_until_parked();
    let files = slot.borrow().as_ref().unwrap().clone();
    (files, sub, a, b)
}

fn footer(
    files: &Entity<Files>,
    cx: &TestAppContext,
) -> (usize, Option<omni_core::tab_footer::SelectedItemSummary>) {
    cx.update(|cx| {
        let f = files.read(cx);
        let selected = f.selected_paths();
        f.selection_footer(&selected)
    })
}

#[gpui::test]
fn footer_summary_no_selection_reports_counts_only(cx: &mut TestAppContext) {
    let (files, _sub, _a, _b) = directory_tab("none", cx);
    let (count, item) = footer(&files, cx);
    assert_eq!(count, 0);
    assert!(item.is_none(), "no selection must carry no item details");
}

#[gpui::test]
fn footer_summary_single_file_shows_name_size_kind(cx: &mut TestAppContext) {
    let (files, _sub, a, _b) = directory_tab("single-file", cx);
    files.update(cx, |f, cx| f.select(&a, RowSection::Entry, cx));
    let (count, item) = footer(&files, cx);
    assert_eq!(count, 1);
    let item = item.expect("single selection carries details");
    assert_eq!(item.name, "a.txt");
    assert_eq!(item.size.as_deref(), Some("1 B"));
    assert_eq!(item.kind.as_deref(), Some("TXT"));
}

#[gpui::test]
fn footer_summary_multi_selection_reports_count_without_details(cx: &mut TestAppContext) {
    let (files, _sub, a, b) = directory_tab("multi", cx);
    files.update(cx, |f, cx| {
        f.select(&a, RowSection::Entry, cx);
        // #327 model: extend the selection the way cmd-click does.
        let selectable = super::listing::selectable_paths(&f.rows);
        f.selection.toggle(&b, &selectable);
    });
    let (count, item) = footer(&files, cx);
    assert_eq!(count, 2);
    assert!(item.is_none(), "multi-selection must not pick a sole item");
}

#[gpui::test]
fn footer_summary_folder_reports_kind_and_background_size(cx: &mut TestAppContext) {
    let (files, sub, _a, _b) = directory_tab("folder-size", cx);
    // The listing settles before selection, so the background sizing task has
    // already landed here; the None-while-in-flight leg is covered by the
    // omni-core formatting tests (size omitted without dangling separator).
    files.update(cx, |f, cx| f.select(&sub, RowSection::Entry, cx));
    let (_count, item) = footer(&files, cx);
    let item = item.expect("single folder selection carries details");
    assert_eq!(item.name, "sub");
    assert_eq!(item.kind.as_deref(), Some("Folder"));
    assert_eq!(item.size.as_deref(), Some("0 B"));
}
