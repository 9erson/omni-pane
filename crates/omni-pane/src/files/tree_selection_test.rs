//! Windowed multi-select tests for the Explorer sidebar tree (#329).
//!
//! Seam: the real `Files` view driven by real GPUI mouse and keyboard
//! dispatch over temporary on-disk trees, asserting through the same
//! `SelectionModel` the directory tabs use (#327). Child-of-`files` module:
//! refresh/collapse/hidden wiring is module-private, so the prune tests
//! drive the real refresh path directly instead of through geometry.
//!
//! GPUI-free transition coverage over tree-ordered entries lives in
//! `files/listing.rs` (`selectable_paths_skips_non_entry_rows_in_tree_order`)
//! and in `omni-core`'s `selection_model` tests.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{
    AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _,
    TestAppContext, Window, div,
};
use gpui_component::Root;

use super::{FileEvent, Files};

struct Host {
    files: Entity<Files>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.files.clone())
    }
}

#[derive(Default)]
struct Recorder {
    /// Sidebar previews and permanent opens — multi-select gestures must
    /// never emit either.
    sidebar_previews: Vec<PathBuf>,
    sidebar_opens: Vec<PathBuf>,
    navigated: Vec<PathBuf>,
}

impl Recorder {
    fn record(&mut self, event: &FileEvent) {
        match event {
            FileEvent::SidebarPreview(p) => self.sidebar_previews.push(p.clone()),
            FileEvent::SidebarOpen(p) => self.sidebar_opens.push(p.clone()),
            FileEvent::Navigated(p) => self.navigated.push(p.clone()),
            _ => {}
        }
    }
}

/// (root, sub, a.txt, b.txt, c.txt)
fn temp_tree(tag: &str) -> (PathBuf, PathBuf, PathBuf, PathBuf, PathBuf) {
    let root = std::env::temp_dir().join(format!("omni-tree-sel-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("a.txt"), b"a").unwrap();
    std::fs::write(root.join("b.txt"), b"b").unwrap();
    std::fs::write(root.join("c.txt"), b"c").unwrap();
    let root = omni_core::file_ops::canonical(&root).unwrap();
    let sub = root.join("sub");
    (
        root.clone(),
        sub,
        root.join("a.txt"),
        root.join("b.txt"),
        root.join("c.txt"),
    )
}

/// A sidebar-tree window whose root is expanded, plus the paths of the two
/// file rows (`a.txt`, `b.txt`).
fn tree_window(
    tag: &str,
    recorder: Rc<RefCell<Recorder>>,
    cx: &mut TestAppContext,
) -> (
    gpui::WindowHandle<Root>,
    Entity<Files>,
    PathBuf,
    PathBuf,
    PathBuf,
) {
    let (root0, _sub, a, b, c) = temp_tree(tag);
    let root = root0.clone();
    let slot: Rc<RefCell<Option<Entity<Files>>>> = Rc::default();
    let slot2 = slot.clone();
    let rec = recorder.clone();
    cx.update(|cx| {
        gpui_component::init(cx);
    });
    let window = cx.add_window(move |window, cx| {
        let files = cx.new(|cx| Files::new(vec![root.clone()], None, window, cx));
        cx.subscribe_in(&files, window, move |_, _, event, _, _| {
            rec.borrow_mut().record(event)
        })
        .detach();
        slot2.borrow_mut().replace(files.clone());
        let host = cx.new(|_| Host {
            files: files.clone(),
        });
        Root::new(host, window, cx)
    });
    cx.run_until_parked();
    let files = slot.borrow().as_ref().unwrap().clone();
    // Roots start collapsed (#313): expand through the real toggle-then-
    // refresh wiring so the listing is the one a user sees.
    files.update(cx, |f, cx| {
        f.expanded.insert(root0.clone());
        f.refresh(cx);
    });
    cx.run_until_parked();
    (window, files, a, b, c)
}

fn selected_paths(files: &Entity<Files>, cx: &TestAppContext) -> Vec<PathBuf> {
    cx.update(|cx| files.read(cx).selected_paths())
}

/// Y of a tree row resolved from the live listing (the favorites section
/// length varies with the machine's persisted state).
fn tree_row_y(files: &Entity<Files>, cx: &TestAppContext, path: &Path) -> f32 {
    let index = cx
        .update(|cx| files.read(cx).row_position(path))
        .expect("tree row is visible");
    44.0 + 24.0 * index as f32 + 2.0
}

const TREE_ROW_X: f32 = 60.0;

fn click(
    window: &gpui::WindowHandle<Root>,
    cx: &mut TestAppContext,
    path: &Path,
    files: &Entity<Files>,
    platform: bool,
    shift: bool,
) {
    let y = tree_row_y(files, cx, path);
    let mut vtc = gpui::VisualTestContext::from_window((*window).into(), cx);
    let position = gpui::point(gpui::px(TREE_ROW_X), gpui::px(y));
    let mods = gpui::Modifiers {
        platform,
        shift,
        ..Default::default()
    };
    vtc.simulate_event(gpui::MouseDownEvent {
        position,
        button: gpui::MouseButton::Left,
        click_count: 1,
        first_mouse: false,
        modifiers: mods,
    });
    vtc.simulate_event(gpui::MouseUpEvent {
        position,
        button: gpui::MouseButton::Left,
        click_count: 1,
        modifiers: mods,
    });
    cx.run_until_parked();
}

fn key(window: &gpui::WindowHandle<Root>, cx: &mut TestAppContext, keystroke: &str) {
    let mut vtc = gpui::VisualTestContext::from_window((*window).into(), cx);
    vtc.simulate_event(gpui::KeyDownEvent {
        keystroke: crate::commands::parse_keystroke(keystroke).unwrap(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.run_until_parked();
}

#[gpui::test]
fn cmd_click_toggles_and_plain_click_collapses_in_the_tree(cx: &mut TestAppContext) {
    let rec: Rc<RefCell<Recorder>> = Rc::default();
    let (window, files, a, b, _c) = tree_window("cmd-toggle", rec.clone(), cx);
    click(&window, cx, &a, &files, true, false);
    click(&window, cx, &b, &files, true, false);
    assert_eq!(
        selected_paths(&files, cx),
        vec![a.clone(), b.clone()],
        "⌘-clicks accumulate visible tree rows without previewing or opening"
    );
    assert!(rec.borrow().sidebar_previews.is_empty());
    assert!(rec.borrow().sidebar_opens.is_empty());
    // Toggling the primary off moves the primary to a remaining row.
    click(&window, cx, &b, &files, true, false);
    assert_eq!(selected_paths(&files, cx), vec![a.clone()]);
    // A plain click collapses back to the single clicked row.
    click(&window, cx, &b, &files, false, false);
    assert_eq!(
        selected_paths(&files, cx),
        vec![b.clone()],
        "a plain click replaces the multi-selection"
    );
}

#[gpui::test]
fn shift_click_selects_the_inclusive_tree_range(cx: &mut TestAppContext) {
    let rec: Rc<RefCell<Recorder>> = Rc::default();
    let (window, files, a, b, c) = tree_window("shift-range", rec.clone(), cx);
    let (root, sub, _a0, _b0, _c0) = temp_tree("shift-range");
    // Anchor on a.txt with a plain click (which legitimately previews —
    // existing single-selection behavior), then extend down to c.txt
    // (rows are tree-ordered: root, sub, a, b, c).
    click(&window, cx, &a, &files, false, false);
    rec.borrow_mut().sidebar_previews.clear();
    click(&window, cx, &c, &files, false, true);
    let got = selected_paths(&files, cx);
    assert!(
        got.contains(&a) && got.contains(&b) && got.contains(&c),
        "⇧-click must cover the inclusive range: {got:?}"
    );
    // A shrinking ⇧-click above the original anchor recomputes the range
    // (root -> sub -> a.txt are contiguous visible rows).
    click(&window, cx, &root, &files, false, true);
    assert_eq!(
        selected_paths(&files, cx),
        vec![root.clone(), sub.clone(), a.clone()],
        "the range recomputes from the fixed anchor, never grows"
    );
    assert!(rec.borrow().sidebar_previews.is_empty());
    assert!(rec.borrow().sidebar_opens.is_empty());
}

#[gpui::test]
fn shift_down_extends_and_plain_down_collapses(cx: &mut TestAppContext) {
    let rec: Rc<RefCell<Recorder>> = Rc::default();
    let (window, files, a, b, _c) = tree_window("keyboard", rec.clone(), cx);
    click(&window, cx, &a, &files, false, false);
    key(&window, cx, "shift-down");
    assert_eq!(
        selected_paths(&files, cx),
        vec![a.clone(), b.clone()],
        "⇧Down extends the anchored range with scroll-into-view wiring"
    );
    key(&window, cx, "down");
    let (_root, _sub, _a0, _b0, c) = temp_tree("keyboard");
    assert_eq!(
        selected_paths(&files, cx),
        vec![c.clone()],
        "plain Down collapses the multi-selection to the single moved-to row"
    );
    key(&window, cx, "shift-up");
    assert_eq!(
        selected_paths(&files, cx),
        vec![b.clone(), c.clone()],
        "⇧Up re-extends upward from the fixed anchor"
    );
    // ⌘A selects every visible selectable entry (headers never count).
    key(&window, cx, "cmd-a");
    let got = selected_paths(&files, cx);
    assert!(got.contains(&a) && got.contains(&b));
    assert!(
        got.iter().all(|p| p != Path::new("")),
        "no non-entry (header) row ever reaches the selection"
    );
}

#[gpui::test]
fn folder_collapse_prunes_vanished_rows(cx: &mut TestAppContext) {
    let rec: Rc<RefCell<Recorder>> = Rc::default();
    let (window, files, _a, _b, _c) = tree_window("collapse-prune", rec.clone(), cx);
    // Expand `sub`, select both of its children, then collapse the folder.
    let (root, sub, _a0, _b0, _c0) = temp_tree("collapse-prune");
    std::fs::write(sub.join("x.txt"), b"x").unwrap();
    std::fs::write(sub.join("y.txt"), b"y").unwrap();
    files.update(cx, |f, cx| {
        f.expanded.insert(sub.clone());
        f.refresh(cx);
    });
    cx.run_until_parked();
    let x = sub.join("x.txt");
    let y = sub.join("y.txt");
    click(&window, cx, &x, &files, false, false);
    click(&window, cx, &y, &files, false, true);
    assert_eq!(selected_paths(&files, cx), vec![x.clone(), y.clone()]);
    // Collapse `sub` through the same expanded-set + refresh wiring the
    // disclosure arrow uses: both children vanish from the listing, so both
    // leave the selection while `a.txt` (if selected) would stay.
    files.update(cx, |f, cx| {
        f.expanded.remove(&sub);
        if let Ok(mut cache) = f.cache.lock() {
            cache.remove(&sub);
        }
        f.refresh(cx);
    });
    cx.run_until_parked();
    assert_eq!(
        selected_paths(&files, cx),
        Vec::<PathBuf>::new(),
        "vanished paths are pruned on collapse; none of them remain visible"
    );
    // The root stays selected-safe: selecting a surviving row still works.
    click(&window, cx, &root, &files, false, false);
    assert_eq!(selected_paths(&files, cx), vec![root.clone()]);
}

#[gpui::test]
fn hidden_toggle_off_prunes_hidden_selections(cx: &mut TestAppContext) {
    let rec: Rc<RefCell<Recorder>> = Rc::default();
    let (window, files, _a, _b, _c) = tree_window("hidden-prune", rec.clone(), cx);
    let (root, _sub, _a0, _b0, _c0) = temp_tree("hidden-prune");
    std::fs::write(root.join(".env"), b"secret").unwrap();
    // Show hidden files, then select the dot entry.
    files.update(cx, |f, cx| {
        f.hidden = true;
        if let Ok(mut cache) = f.cache.lock() {
            cache.clear();
        }
        f.refresh(cx);
    });
    cx.run_until_parked();
    let env = root.join(".env");
    click(&window, cx, &env, &files, false, false);
    assert_eq!(selected_paths(&files, cx), vec![env.clone()]);
    // Hide hidden files again through the same refresh wiring: the dot row
    // vanishes, so the selection prunes to empty.
    files.update(cx, |f, cx| {
        f.hidden = false;
        if let Ok(mut cache) = f.cache.lock() {
            cache.clear();
        }
        f.refresh(cx);
    });
    cx.run_until_parked();
    assert_eq!(
        selected_paths(&files, cx),
        Vec::<PathBuf>::new(),
        "hiding the selected dot row prunes it from the selection"
    );
}

#[gpui::test]
fn external_deletion_prunes_and_repairs_anchor_and_primary(cx: &mut TestAppContext) {
    let rec: Rc<RefCell<Recorder>> = Rc::default();
    let (window, files, a, b, _c) = tree_window("external-delete", rec.clone(), cx);
    let (root, _sub, _a0, _b0, _c0) = temp_tree("external-delete");
    let c = root.join("c.txt");
    click(&window, cx, &a, &files, false, false);
    click(&window, cx, &c, &files, false, true);
    assert_eq!(
        selected_paths(&files, cx),
        vec![a.clone(), b.clone(), c.clone()]
    );
    // The anchor is /a; delete it externally and refresh — the watcher's
    // refresh path is the same wiring.
    std::fs::remove_file(&a).unwrap();
    files.update(cx, |f, cx| {
        // The real path arrives through the file watcher, which invalidates
        // the affected directory before refreshing; mirror that wiring.
        if let Ok(mut cache) = f.cache.lock() {
            cache.invalidate(&root);
        }
        f.refresh(cx);
    });
    cx.run_until_parked();
    assert_eq!(
        selected_paths(&files, cx),
        vec![b.clone(), c.clone()],
        "surviving selections stay; the deleted row is pruned"
    );
    // The anchor was repaired onto a survivor (the primary): a fresh
    // ⇧-click forms a sane range instead of failing against a vanished
    // anchor. Extending up to b spans the surviving pair.
    click(&window, cx, &b, &files, false, true);
    assert_eq!(
        selected_paths(&files, cx),
        vec![b.clone(), c.clone()],
        "extend still recomputes from a repaired anchor"
    );
    cx.update(|cx| {
        let f = files.read(cx);
        assert_eq!(
            f.selection.primary().map(Path::to_path_buf),
            Some(b.clone()),
            "the primary lands on the last extend target"
        );
    });
    // The root row survives the refresh (the machine's persisted Favorites
    // section may sit above it, so assert presence, not position).
    assert!(
        cx.update(|cx| files.read(cx).row_position(&root).is_some()),
        "the workspace root stays visible"
    );
}
