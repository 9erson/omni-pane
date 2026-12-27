//! What a screen reader finds in the Explorer sidebar and in directory tabs.

use crate::accessibility_tree::announcements;
use std::path::PathBuf;

use gpui::{
    AccessibleAction, AppContext as _, Context, Entity, Focusable as _, IntoElement,
    ParentElement as _, Render, Role, Styled as _, TestAppContext, Window, div,
};
use gpui_component::Root;

use crate::accessibility_tree::{AccessibilityTree, Node};
use crate::commands::Command;
use crate::files::{self, Files};

struct Host(Entity<Files>);

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.0.clone())
    }
}

struct Explorer {
    _dir: tempfile::TempDir,
    root: PathBuf,
    window: gpui::WindowHandle<Root>,
    files: Entity<Files>,
}

/// An Explorer over `tree` (a name ending in `/` is a folder): the sidebar, or
/// a directory tab when `tab`.
fn explorer(tree: &[&str], tab: bool, cx: &mut TestAppContext) -> Explorer {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap().join("root");
    std::fs::create_dir(&root).unwrap();
    for entry in tree {
        match entry.strip_suffix('/') {
            Some(folder) => std::fs::create_dir(root.join(folder)).unwrap(),
            None => std::fs::write(root.join(entry), b"x").unwrap(),
        }
    }
    let state = dir.path().join("state.json");
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(crate::Preferences(Default::default()));
        crate::commands::install(cx);
        files::set_test_state_file(state);
    });
    let mut opened = None;
    let shown = root.clone();
    let window = cx.add_window(|window, cx| {
        let directory = tab.then(|| shown.clone());
        let files = cx.new(|cx| Files::new(vec![shown], directory, window, cx));
        opened = Some(files.clone());
        let host = cx.new(|_| Host(files));
        Root::new(host, window, cx)
    });
    cx.run_until_parked();
    let files = opened.unwrap();
    window
        .update(cx, |_, w, cx| {
            let focus = files.read(cx).focus_handle(cx);
            w.focus(&focus, cx);
        })
        .unwrap();
    Explorer {
        _dir: dir,
        root,
        window,
        files,
    }
}

impl Explorer {
    fn press(&self, key: &str, cx: &mut TestAppContext) -> AccessibilityTree {
        cx.simulate_keystrokes(self.window.into(), key);
        AccessibilityTree::read(self.window, cx)
    }

    fn update(
        &self,
        cx: &mut TestAppContext,
        f: impl FnOnce(&mut Files, &mut Window, &mut Context<Files>),
    ) -> AccessibilityTree {
        self.window
            .update(cx, |_, w, cx| {
                self.files.update(cx, |files, cx| f(files, w, cx))
            })
            .unwrap();
        AccessibilityTree::read(self.window, cx)
    }
}

fn number(node: &Node, key: &str) -> u64 {
    node.property(key).as_u64().unwrap()
}

#[gpui::test]
fn sidebar_rows_report_kind_level_expansion_and_position(cx: &mut TestAppContext) {
    let explorer = explorer(&["sub/", "a.txt"], false, cx);
    AccessibilityTree::connect(explorer.window, cx);
    explorer.press("down", cx);
    let tree = explorer.press("right", cx);
    let list = tree.within(Role::Tree, "Files");
    let sub = list.node(Role::TreeItem, "sub, Folder");
    assert_eq!(number(&sub, "level"), 3);
    assert_eq!(number(&sub, "position_in_set"), 1);
    assert_eq!(number(&sub, "size_of_set"), 2);
    assert_eq!(sub.property("expanded"), false);
    assert_eq!(sub.property("description"), "level 3, 1 of 2, collapsed");
    let file = list.node(Role::TreeItem, "a.txt, TXT");
    assert_eq!(number(&file, "position_in_set"), 2);
    assert!(file.property("expanded").is_null());
    assert_eq!(file.property("selected"), false);
    assert!(file.offers(AccessibleAction::Click));
    assert!(
        list.node(Role::Button, "Expand sub")
            .offers(AccessibleAction::Click)
    );
    tree.assert_actionable_nodes_are_named();
}

#[gpui::test]
fn section_headers_report_collapsed_state(cx: &mut TestAppContext) {
    let explorer = explorer(&["a.txt"], false, cx);
    let tree = AccessibilityTree::connect(explorer.window, cx);
    for name in ["Workspace", "Locations"] {
        let header = tree.node(Role::TreeItem, name);
        assert_eq!(number(&header, "level"), 1);
        assert_eq!(header.property("expanded"), true);
        assert!(header.offers(AccessibleAction::Click));
    }
}

#[gpui::test]
fn arrow_keys_report_the_highlighted_row_as_focused(cx: &mut TestAppContext) {
    let explorer = explorer(&["a.txt", "b.txt"], false, cx);
    AccessibilityTree::connect(explorer.window, cx);
    explorer.press("down", cx);
    explorer.press("right", cx);
    explorer.press("down", cx);
    let tree = explorer.press("down", cx);
    let focused = tree.focused().unwrap();
    assert_eq!(focused.name().as_deref(), Some("b.txt, TXT"));
    assert_eq!(focused.property("selected"), true);
}

#[gpui::test]
fn a_directory_tab_is_a_table_with_headers_and_sort_state(cx: &mut TestAppContext) {
    let explorer = explorer(&["a.txt", "b.txt"], true, cx);
    let tree = AccessibilityTree::connect(explorer.window, cx);
    let table = tree.within(Role::Table, "root");
    let node = tree.node(Role::Table, "root");
    assert_eq!(number(&node, "row_count"), 3);
    assert_eq!(number(&node, "column_count"), 4);
    let headers: Vec<_> = table
        .all(Role::ColumnHeader)
        .iter()
        .map(|header| header.name().unwrap())
        .collect();
    assert_eq!(
        headers,
        ["Name, sorted ascending", "Date Modified", "Size", "Kind"]
    );
    let row = table.node(Role::Row, "a.txt");
    assert_eq!(number(&row, "position_in_set"), 1);
    assert_eq!(number(&row, "size_of_set"), 2);
    let cells: Vec<_> = table
        .within(Role::Row, "a.txt")
        .all(Role::Cell)
        .iter()
        .map(|cell| cell.name().unwrap())
        .collect();
    assert_eq!(cells.len(), 4, "{cells:?}");
    assert_eq!(cells[0], "a.txt");
    assert_eq!(cells[3], "TXT");
    tree.assert_actionable_nodes_are_named();
}

#[gpui::test]
fn multi_selection_is_reported_and_counted(cx: &mut TestAppContext) {
    let explorer = explorer(&["a.txt", "b.txt", "c.txt"], true, cx);
    AccessibilityTree::connect(explorer.window, cx);
    explorer.press("home", cx);
    let tree = explorer.press("shift-down", cx);
    let selected: Vec<_> = tree
        .all(Role::Row)
        .iter()
        .filter(|row| row.property("selected") == true)
        .map(|row| row.name().unwrap())
        .collect();
    assert_eq!(selected, ["a.txt", "b.txt"]);
    assert_eq!(announcements(&tree), ["2 items selected"]);
}

#[gpui::test]
fn a_long_listing_reports_its_full_count_and_follows_the_highlight(cx: &mut TestAppContext) {
    let names: Vec<String> = (0..200).map(|i| format!("f{i:03}")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let explorer = explorer(&names, true, cx);
    let tree = AccessibilityTree::connect(explorer.window, cx);
    assert_eq!(number(&tree.node(Role::Table, "root"), "row_count"), 201);
    assert!(tree.find(Role::Row, "f199").is_none());
    let tree = explorer.press("end", cx);
    let focused = tree.focused().unwrap();
    assert_eq!(focused.name().as_deref(), Some("f199"));
    assert_eq!(number(&focused, "position_in_set"), 200);
    assert_eq!(number(&focused, "size_of_set"), 200);
}

#[gpui::test]
fn empty_folders_are_announced(cx: &mut TestAppContext) {
    let explorer = explorer(&[], true, cx);
    let tree = AccessibilityTree::connect(explorer.window, cx);
    assert_eq!(announcements(&tree), ["Empty Folder"]);
}

#[cfg(unix)]
#[gpui::test]
fn unreadable_folders_are_announced(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;
    let explorer = explorer(&["locked/"], true, cx);
    let locked = explorer.root.join("locked");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    AccessibilityTree::connect(explorer.window, cx);
    let tree = explorer.update(cx, |files, _, cx| files.navigate(locked.clone(), cx));
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    let said = announcements(&tree);
    assert!(
        said.iter().any(|text| text.starts_with("locked · ")),
        "{said:?}"
    );
}

#[gpui::test]
fn path_bar_rename_and_creation_controls_are_named(cx: &mut TestAppContext) {
    let explorer = explorer(&["a.txt"], false, cx);
    let tree = AccessibilityTree::connect(explorer.window, cx);
    tree.node(Role::Button, "Create");
    tree.node(Role::Button, "root");
    let tree = explorer.update(cx, |files, w, cx| files.begin_path_edit_for_test(w, cx));
    tree.node(Role::TextInput, "Path");
    let tree = explorer.update(cx, |files, w, cx| {
        files.submit_path_bar_for_test("/no/such/place", w, cx)
    });
    let said = announcements(&tree);
    assert!(!said.is_empty(), "a rejected path is not announced");
    tree.assert_actionable_nodes_are_named();
    let file = explorer.root.join("a.txt");
    let tree = explorer.update(cx, |files, w, cx| {
        files.begin_edit(crate::files::EditKind::Rename, file.clone(), w, cx)
    });
    tree.node(Role::TextInput, "Rename");
}

#[gpui::test]
fn the_add_folder_dialog_is_titled_and_takes_focus(cx: &mut TestAppContext) {
    let explorer = explorer(&["a.txt"], false, cx);
    AccessibilityTree::connect(explorer.window, cx);
    let tree = explorer.update(cx, |files, w, cx| files.open_add_dialog(w, cx));
    let dialog = tree.within(Role::Dialog, "Add folder");
    assert!(tree.node(Role::Dialog, "Add folder").contains_focus());
    dialog.assert_actionable_nodes_are_named();
}

/// The sidebar rows assistive technology is told are open.
fn open_rows(tree: &AccessibilityTree) -> Vec<String> {
    tree.within(Role::Tree, "Files")
        .all(Role::TreeItem)
        .iter()
        .filter(|row| {
            row.property("description")
                .as_str()
                .is_some_and(|said| said.ends_with(", open"))
        })
        .map(|row| row.name().unwrap())
        .collect()
}

#[gpui::test]
fn the_sidebar_marks_the_item_the_active_tab_shows(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap().join("root");
    std::fs::create_dir_all(root.join("sub")).unwrap();
    for name in ["a.txt", "b.txt"] {
        std::fs::write(root.join(name), "x").unwrap();
    }
    let (window, workspace) = crate::accessibility_tree::open_workspace(
        vec![root.clone(), root.join("a.txt"), root.join("b.txt")],
        cx,
    );
    let run = |cx: &mut TestAppContext, command| {
        crate::accessibility_tree::run_in_window(&window, &workspace, cx, command);
        cx.run_until_parked();
        open_rows(&AccessibilityTree::read(window, cx))
    };
    let tree = AccessibilityTree::connect(window, cx);
    assert_eq!(open_rows(&tree), ["b.txt, TXT"]);
    assert_eq!(run(cx, Command::PreviousTab), ["a.txt, TXT"]);
    // A tab with no path marks nothing.
    assert!(run(cx, Command::NewTab).is_empty());
    // A directory tab marks its folder, and its own listing marks nothing.
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| {
                ws.add(
                    omni_core::Resource::Directory(root.join("sub")),
                    false,
                    w,
                    cx,
                )
            })
        })
        .unwrap();
    cx.run_until_parked();
    let tree = AccessibilityTree::read(window, cx);
    assert_eq!(open_rows(&tree), ["sub, Folder"]);
    let listing = tree.within(Role::Table, "sub");
    assert!(listing.all(Role::Row).iter().all(|row| {
        row.property("description")
            .as_str()
            .is_none_or(|said| !said.contains("open"))
    }));
}
