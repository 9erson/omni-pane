//! Directory-tab footer selection summary wiring (#297).
//!
//! Seam: the real `Files` view over a temporary on-disk tree, asserting
//! through the same `selection_footer` projection slice the directory tab
//! feeds `TabSummary::Directory` (and therefore `TabFooterInfo`). The pure
//! left-line formatting lives in `omni-core`'s `tab_footer` tests.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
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
    let root = omni_core::file_ops::canonical(&root).unwrap();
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
fn footer_summary_transitions_0_1_multi_and_back(cx: &mut TestAppContext) {
    // #330: walking 0 → 1 → 2+ → 1 → 0 through the real view must never
    // leave a stale projection behind.
    let (files, _sub, a, b) = directory_tab("transitions", cx);
    let footer = |files: &Entity<Files>, cx: &TestAppContext| {
        let (count, item) = footer(files, cx);
        use omni_core::tab_footer::TabSummary;
        let summary = TabSummary::Directory {
            path: None,
            name: String::new(),
            items: 2,
            hidden: 0,
            show_hidden: false,
            selected_count: count,
            selected_item: item,
        };
        TabFooterInfo::from_summary(&summary).left
    };
    use omni_core::tab_footer::TabFooterInfo;

    assert_eq!(footer(&files, cx), "2 items");
    files.update(cx, |f, cx| f.select(&a, RowSection::Entry, cx));
    assert_eq!(footer(&files, cx), "a.txt · 1 B · TXT");
    files.update(cx, |f, _cx| {
        let selectable = super::listing::selectable_paths(&f.rows);
        f.selection.toggle(&b, &selectable);
    });
    assert_eq!(footer(&files, cx), "2 items, 2 selected");
    files.update(cx, |f, _cx| {
        let selectable = super::listing::selectable_paths(&f.rows);
        f.selection.toggle(&b, &selectable);
    });
    assert_eq!(footer(&files, cx), "a.txt · 1 B · TXT");
    files.update(cx, |f, cx| f.select(&a, RowSection::Entry, cx));
    files.update(cx, |f, _cx| {
        let selectable = super::listing::selectable_paths(&f.rows);
        f.selection.toggle(&a, &selectable);
    });
    assert_eq!(footer(&files, cx), "2 items");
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

// --- Constructed-row projection cases (#297 fix pass) ---

fn constructed_row(
    path: std::path::PathBuf,
    folder: bool,
    kind: &str,
    size: &str,
) -> super::listing::Row {
    super::listing::Row {
        path,
        depth: 0,
        folder,
        favorite: false,
        band: omni_core::sidebar::SidebarSection::Workspace,
        label: None,
        section: RowSection::Entry,
        missing: false,
        kind: kind.to_owned(),
        size: size.to_owned(),
        bytes: None,
        modified: None,
        date: String::new(),
        item_count: None,
        placeholder: false,
    }
}

#[gpui::test]
fn footer_summary_extensionless_row_reports_sniffed_kind(cx: &mut TestAppContext) {
    let (files, _sub, _a, _b) = directory_tab("sniffed", cx);
    let makefile = std::env::temp_dir()
        .join(format!("omni-footer-sniffed-{}", std::process::id()))
        .join("Makefile");
    files.update(cx, |f, cx2| {
        f.rows = vec![constructed_row(makefile.clone(), false, "Makefile", "12 B")];
        f.select(&makefile, RowSection::Entry, cx2);
    });
    let (count, item) = footer(&files, cx);
    assert_eq!(count, 1);
    let item = item.expect("extensionless selection carries details");
    assert_eq!(item.name, "Makefile");
    assert_eq!(item.kind.as_deref(), Some("Makefile"));
}

#[gpui::test]
fn footer_summary_folder_before_sizing_has_no_size(cx: &mut TestAppContext) {
    let (files, _sub, _a, _b) = directory_tab("unsized", cx);
    let folder = std::env::temp_dir()
        .join(format!("omni-footer-unsized-{}", std::process::id()))
        .join("dir");
    files.update(cx, |f, cx2| {
        f.rows = vec![constructed_row(folder.clone(), true, "Folder", "")];
        f.select(&folder, RowSection::Entry, cx2);
    });
    let (count, item) = footer(&files, cx);
    assert_eq!(count, 1);
    let item = item.expect("folder selection carries details");
    assert_eq!(item.name, "dir");
    assert_eq!(item.kind.as_deref(), Some("Folder"));
    assert_eq!(item.size, None, "size stays None while sizing is in flight");
}

#[gpui::test]
fn footer_summary_over_budget_folder_keeps_em_dash(cx: &mut TestAppContext) {
    let (files, _sub, _a, _b) = directory_tab("overbudget", cx);
    let folder =
        std::env::temp_dir().join(format!("omni-footer-overbudget-big-{}", std::process::id()));
    files.update(cx, |f, cx2| {
        f.rows = vec![constructed_row(folder.clone(), true, "Folder", "—")];
        f.select(&folder, RowSection::Entry, cx2);
    });
    let (_count, item) = footer(&files, cx);
    let item = item.expect("over-budget selection still carries details");
    assert_eq!(item.size.as_deref(), Some("—"));
}

#[gpui::test]
fn footer_summary_ignores_stale_and_non_entry_selection_paths(cx: &mut TestAppContext) {
    let (files, _sub, a, _b) = directory_tab("stale", cx);
    // A trashed (no longer listed) path counts as nothing.
    files.update(cx, |f, cx2| f.select(&a, RowSection::Entry, cx2));
    files.update(cx, |f, _cx| f.rows.clear());
    let stale = vec![a.clone()];
    files.update(cx, |f, _cx2| {
        let (count, item) = f.selection_footer(&stale);
        assert_eq!(count, 0, "stale path must not count");
        assert!(item.is_none());
    });
    // A non-entry row (a Favorites band duplicate of the same path) never
    // counts either.
    files.update(cx, |f, _cx2| {
        f.rows = vec![super::listing::Row {
            section: RowSection::Favorite,
            ..constructed_row(a.clone(), false, "TXT", "1 B")
        }];
        let (count, item) = f.selection_footer(&stale);
        assert_eq!(count, 0, "non-entry rows must not count");
        assert!(item.is_none());
    });
}

#[gpui::test]
fn footer_summary_survives_renaming_the_selected_item(cx: &mut TestAppContext) {
    // #297 fix pass: renaming (Move) the selected item remaps the
    // SelectionModel so the footer keeps showing the new name instead of
    // falling back to item counts.
    let (files, _sub, a, _b) = directory_tab("rename", cx);
    let renamed = a.with_file_name("renamed.txt");
    std::fs::write(&renamed, b"a").unwrap();
    files.update(cx, |f, cx2| {
        f.rows = vec![
            constructed_row(a.clone(), false, "TXT", "1 B"),
            constructed_row(renamed.clone(), false, "TXT", "1 B"),
        ];
        f.select(&a, RowSection::Entry, cx2);
        // The Move-completion transition, exactly as apply_op_effects runs it.
        f.selection.rename_prefix(&a, &renamed);
        f.selected = f.selection.primary().map(Path::to_path_buf);
    });
    let (count, item) = footer(&files, cx);
    assert_eq!(count, 1, "the remapped selection still counts");
    let item = item.expect("renamed selection keeps footer details");
    assert_eq!(item.name, "renamed.txt");
}
