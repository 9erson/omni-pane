//! Windowed row-click integration tests for directory tabs and the Explorer
//! sidebar tree (issue #259).
//!
//! Seam: the real `Files` view driven by real GPUI mouse dispatch over
//! temporary on-disk folders and files, with `FileEvent`s recorded through a
//! real emitter subscription. Pins the mouse-down decision wiring (folder
//! navigation, permanent file opens, modifier suppression) and the
//! click-completion preview path on top of the GPUI-free
//! `omni_core::row_click` decision matrix.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{
    AppContext as _, Context, Entity, ParentElement as _, Render, Styled as _, TestAppContext,
    Window, div, prelude::*,
};
use gpui_component::Root;

use crate::files::{self, FileEvent};

fn temp_tree(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("omni-rowclick-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("note.txt"), b"hi").unwrap();
    omni_core::file_ops::canonical(&root).unwrap()
}

#[derive(Default)]
struct Recorder {
    /// (path, preview) pairs from `FileEvent::Open`.
    opens: Vec<(PathBuf, bool)>,
    navigates: Vec<PathBuf>,
    /// Directory-tab drill-ins from `FileEvent::Navigated`.
    navigated: Vec<PathBuf>,
    /// Sidebar-tree preview seam opens (#228).
    sidebar_previews: Vec<PathBuf>,
    /// Sidebar-tree permanent opens (#228).
    sidebar_opens: Vec<PathBuf>,
}

impl Recorder {
    fn record(&mut self, event: &FileEvent) {
        match event {
            FileEvent::Open(p, preview) => self.opens.push((p.clone(), *preview)),
            FileEvent::Navigate(p) => self.navigates.push(p.clone()),
            FileEvent::Navigated(p) => self.navigated.push(p.clone()),
            FileEvent::SidebarPreview(p) => self.sidebar_previews.push(p.clone()),
            FileEvent::SidebarOpen(p) => self.sidebar_opens.push(p.clone()),
            _ => {}
        }
    }
    fn nav_count(&self, p: &Path) -> usize {
        self.navigates
            .iter()
            .chain(&self.navigated)
            .filter(|n| n.as_path() == p)
            .count()
    }
    fn open_count(&self, p: &Path, preview: bool) -> usize {
        self.opens
            .iter()
            .filter(|(o, prev)| o.as_path() == p && *prev == preview)
            .count()
    }
}

struct Host {
    files: Entity<files::Files>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.files.clone())
    }
}

fn files_window(
    recorder: Rc<RefCell<Recorder>>,
    roots: Vec<PathBuf>,
    directory: Option<PathBuf>,
    cx: &mut TestAppContext,
) -> (gpui::WindowHandle<Root>, Entity<files::Files>) {
    // Redirect both persisted stores (favorites + explorer state) to a
    // throwaway file so tests never read or write real user data, and so
    // the listing never grows with accumulated favorites across runs.
    let state_file = std::env::temp_dir().join(format!(
        "omni-rowclick-state-{}-{:?}.json",
        std::process::id(),
        std::thread::current().id(),
    ));
    let _ = std::fs::remove_file(&state_file);
    cx.update(|cx| {
        gpui_component::init(cx);
        files::set_test_state_file(state_file);
    });
    let slot: Rc<RefCell<Option<Entity<files::Files>>>> = Rc::default();
    let slot2 = slot.clone();
    let window = cx.add_window(move |window, cx| {
        let files = cx.new(|cx| files::Files::new(roots, directory, window, cx));
        let rec = recorder.clone();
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
    (window, files)
}

fn click(
    window: &gpui::WindowHandle<Root>,
    cx: &mut TestAppContext,
    x: f32,
    y: f32,
    count: usize,
    platform: bool,
) {
    let mut vtc = gpui::VisualTestContext::from_window((*window).into(), cx);
    let position = gpui::point(gpui::px(x), gpui::px(y));
    let mods = if platform {
        gpui::Modifiers {
            platform: true,
            ..Default::default()
        }
    } else {
        gpui::Modifiers::none()
    };
    vtc.simulate_event(gpui::MouseDownEvent {
        position,
        button: gpui::MouseButton::Left,
        click_count: count,
        first_mouse: false,
        modifiers: mods,
    });
    vtc.simulate_event(gpui::MouseUpEvent {
        position,
        button: gpui::MouseButton::Left,
        click_count: count,
        modifiers: mods,
    });
    cx.run_until_parked();
}

/// One full double-click gesture (two down/up pairs, second count = 2).
fn double_click(window: &gpui::WindowHandle<Root>, cx: &mut TestAppContext, x: f32, y: f32) {
    click(window, cx, x, y, 1, false);
    click(window, cx, x, y, 2, false);
}

fn directory(files: &Entity<files::Files>, cx: &TestAppContext) -> Option<PathBuf> {
    cx.update(|cx| files.read(cx).directory())
}

fn selected(files: &Entity<files::Files>, cx: &TestAppContext) -> Option<PathBuf> {
    cx.update(|cx| files.read(cx).selected().map(Path::to_path_buf))
}

// Directory-tab geometry (probed): toolbar + column header put the first
// content row (`sub`) centered near y=68; rows are 24px tall, so the
// second row (`note.txt`) centers near y=92.
const DIR_ROW_X: f32 = 30.0;
const DIR_FOLDER_Y: f32 = 68.0;
const DIR_FILE_Y: f32 = 92.0;

// Sidebar tree geometry (probed): rows are 24px tall starting at y≈44.
// #269: the tree leads with the Favorites group rows, so tree row Y is
// resolved from the live listing instead of a fixed offset — the favorites
// section length varies with the machine's persisted state.
fn tree_row_y(files: &Entity<files::Files>, cx: &TestAppContext, path: &Path) -> f32 {
    let index = cx
        .update(|cx| files.read(cx).row_position(path))
        .expect("tree row is visible");
    44.0 + 24.0 * index as f32 + 2.0
}

/// X of the disclosure arrow on a depth-0 tree row (#260): the row's 7px
/// leading padding plus half of the 10px arrow slot.
const TREE_CHEVRON_X: f32 = 12.0;
/// X on the tree row body, clear of the 10px disclosure slot at every
/// depth (a depth-1 chevron spans x 22–32, so 30 would hit it).
const TREE_ROW_X: f32 = 60.0;
/// #270: X on the trailing favorite star of a tree row. The test window is
/// 1920px wide (probed); the star (13px) sits inside the row's 8px right
/// padding, so it spans x 1899–1912.
const TREE_STAR_X: f32 = 1905.0;

fn visible(files: &Entity<files::Files>, cx: &TestAppContext, path: &Path) -> bool {
    cx.update(|cx| files.read(cx).row_position(path).is_some())
}

#[gpui::test]
fn directory_tab_single_click_selects_without_navigating(cx: &mut TestAppContext) {
    let root = temp_tree("tab-single");
    let sub = root.join("sub");
    let (window, files) = files_window(
        Default::default(),
        vec![root.clone()],
        Some(root.clone()),
        cx,
    );
    click(&window, cx, DIR_ROW_X, DIR_FOLDER_Y, 1, false);
    assert_eq!(
        selected(&files, cx),
        Some(sub.clone()),
        "single click must select"
    );
    assert_eq!(
        directory(&files, cx),
        Some(root.clone()),
        "single click must not navigate away from the current folder"
    );
}

#[gpui::test]
fn directory_tab_double_click_navigates_exactly_once(cx: &mut TestAppContext) {
    let root = temp_tree("tab-double");
    let sub = root.join("sub");
    let rec: Rc<RefCell<Recorder>> = Rc::default();
    let (window, files) = files_window(rec.clone(), vec![root.clone()], Some(root.clone()), cx);
    double_click(&window, cx, DIR_ROW_X, DIR_FOLDER_Y);
    assert_eq!(directory(&files, cx), Some(sub.clone()));
    assert_eq!(
        rec.borrow().nav_count(&sub),
        1,
        "a double-click must navigate exactly once (no duplicate from click completion)"
    );
    assert_eq!(
        rec.borrow().opens,
        vec![],
        "folder navigation must never emit a file open"
    );
}

#[gpui::test]
fn directory_tab_triple_click_navigates_exactly_once(cx: &mut TestAppContext) {
    let root = temp_tree("tab-triple");
    let sub = root.join("sub");
    let rec: Rc<RefCell<Recorder>> = Rc::default();
    let (window, files) = files_window(rec.clone(), vec![root.clone()], Some(root.clone()), cx);
    click(&window, cx, DIR_ROW_X, DIR_FOLDER_Y, 1, false);
    click(&window, cx, DIR_ROW_X, DIR_FOLDER_Y, 2, false);
    click(&window, cx, DIR_ROW_X, DIR_FOLDER_Y, 3, false);
    assert_eq!(directory(&files, cx), Some(sub.clone()));
    assert_eq!(
        rec.borrow().nav_count(&sub),
        1,
        "triple-click must resolve to one navigation"
    );
}

#[gpui::test]
fn directory_tab_modifier_double_click_does_not_navigate(cx: &mut TestAppContext) {
    let root = temp_tree("tab-mod");
    let (window, files) = files_window(
        Default::default(),
        vec![root.clone()],
        Some(root.clone()),
        cx,
    );
    let _sub = root.join("sub");
    click(&window, cx, DIR_ROW_X, DIR_FOLDER_Y, 1, true);
    click(&window, cx, DIR_ROW_X, DIR_FOLDER_Y, 2, true);
    assert_eq!(
        directory(&files, cx),
        Some(root.clone()),
        "Command must suppress folder navigation"
    );
}

#[gpui::test]
fn directory_tab_file_single_click_previews_on_completion(cx: &mut TestAppContext) {
    let root = temp_tree("tab-file-single");
    let file = root.join("note.txt");
    let rec: Rc<RefCell<Recorder>> = Rc::default();
    let (window, files) = files_window(rec.clone(), vec![root.clone()], Some(root.clone()), cx);
    click(&window, cx, DIR_ROW_X, DIR_FILE_Y, 1, false);
    assert_eq!(
        rec.borrow().open_count(&file, true),
        1,
        "an unmodified single click must preview exactly once on completion"
    );
    assert_eq!(rec.borrow().open_count(&file, false), 0);
    assert_eq!(selected(&files, cx), Some(file));
}

#[gpui::test]
fn directory_tab_file_double_click_opens_permanently_exactly_once(cx: &mut TestAppContext) {
    let root = temp_tree("tab-file-double");
    let file = root.join("note.txt");
    let rec: Rc<RefCell<Recorder>> = Rc::default();
    let (window, files) = files_window(rec.clone(), vec![root.clone()], Some(root.clone()), cx);
    double_click(&window, cx, DIR_ROW_X, DIR_FILE_Y);
    assert_eq!(
        rec.borrow().open_count(&file, false),
        1,
        "a double-click must open the file permanently exactly once, on mouse-down"
    );
    // The first click of the gesture legitimately completes as a single
    // click before the second mouse-down arrives, so at most one preview
    // may precede the permanent open; the count-2 completion itself is a
    // no-op (otherwise the preview count would be 2).
    assert!(
        rec.borrow().open_count(&file, true) <= 1,
        "the multi-click completion must not preview again"
    );
    let _ = files;
}

#[gpui::test]
fn directory_tab_modifier_double_click_does_not_open_file(cx: &mut TestAppContext) {
    let root = temp_tree("tab-file-mod");
    let _file = root.join("note.txt");
    let rec: Rc<RefCell<Recorder>> = Rc::default();
    let (window, files) = files_window(rec.clone(), vec![root.clone()], Some(root.clone()), cx);
    click(&window, cx, DIR_ROW_X, DIR_FILE_Y, 1, true);
    click(&window, cx, DIR_ROW_X, DIR_FILE_Y, 2, true);
    assert_eq!(
        rec.borrow().opens,
        vec![],
        "Command must suppress file opening"
    );
    let _ = files;
}

#[gpui::test]
fn sidebar_tree_double_click_folder_expands_and_requests_navigate_once(cx: &mut TestAppContext) {
    let root = temp_tree("tree-double");
    let sub = root.join("sub");
    let rec: Rc<RefCell<Recorder>> = Rc::default();
    let (window, files) = files_window(rec.clone(), vec![root.clone()], None, cx);
    // Roots start collapsed (#313): expand the root row before reaching `sub`.
    let root_y = tree_row_y(&files, cx, &root);
    double_click(&window, cx, TREE_ROW_X, root_y);
    let y = tree_row_y(&files, cx, &sub);
    double_click(&window, cx, TREE_ROW_X, y);
    assert_eq!(
        rec.borrow().nav_count(&sub),
        1,
        "a tree double-click must expand and request navigation exactly once"
    );
    assert_eq!(rec.borrow().opens, vec![]);
    let _ = files;
}

#[gpui::test]
fn sidebar_tree_single_click_folder_only_selects(cx: &mut TestAppContext) {
    let root = temp_tree("tree-single");
    let sub = root.join("sub");
    let rec: Rc<RefCell<Recorder>> = Rc::default();
    let (window, files) = files_window(rec.clone(), vec![root.clone()], None, cx);
    // Roots start collapsed (#313): expand the root row before reaching `sub`.
    let root_y = tree_row_y(&files, cx, &root);
    double_click(&window, cx, TREE_ROW_X, root_y);
    let y = tree_row_y(&files, cx, &sub);
    click(&window, cx, TREE_ROW_X, y, 1, false);
    assert_eq!(selected(&files, cx), Some(sub.clone()));
    assert_eq!(
        rec.borrow().nav_count(&sub),
        0,
        "single click must not navigate"
    );
    assert_eq!(rec.borrow().opens, vec![]);
}

#[gpui::test]
fn sidebar_tree_file_single_click_previews_on_completion(cx: &mut TestAppContext) {
    let root = temp_tree("tree-file");
    let file = root.join("note.txt");
    let rec: Rc<RefCell<Recorder>> = Rc::default();
    let (window, files) = files_window(rec.clone(), vec![root.clone()], None, cx);
    // Roots start collapsed (#313): expand the root row before reaching the file.
    let root_y = tree_row_y(&files, cx, &root);
    double_click(&window, cx, TREE_ROW_X, root_y);
    let y = tree_row_y(&files, cx, &file);
    click(&window, cx, TREE_ROW_X, y, 1, false);
    assert_eq!(
        rec.borrow().sidebar_previews,
        vec![file.clone()],
        "tree file single click must preview exactly once on completion"
    );
    assert_eq!(rec.borrow().open_count(&file, true), 0);
    assert_eq!(rec.borrow().open_count(&file, false), 0);
    assert!(rec.borrow().sidebar_opens.is_empty());
    let _ = files;
}

#[gpui::test]
fn sidebar_tree_chevron_click_expands_without_navigating(cx: &mut TestAppContext) {
    let root = temp_tree("tree-chevron-single");
    let sub = root.join("sub");
    let rec: Rc<RefCell<Recorder>> = Rc::default();
    let (window, files) = files_window(rec.clone(), vec![root.clone()], None, cx);
    let y = tree_row_y(&files, cx, &root);
    click(&window, cx, TREE_CHEVRON_X, y, 1, false);
    assert!(
        visible(&files, cx, &sub),
        "a single chevron click must expand the folder"
    );
    assert!(
        rec.borrow().navigates.is_empty(),
        "a chevron click must never navigate"
    );
    assert_eq!(rec.borrow().opens, vec![]);
}

#[gpui::test]
fn sidebar_tree_chevron_double_click_only_toggles_and_never_navigates(cx: &mut TestAppContext) {
    let root = temp_tree("tree-chevron-double");
    let sub = root.join("sub");
    let rec: Rc<RefCell<Recorder>> = Rc::default();
    let (window, files) = files_window(rec.clone(), vec![root.clone()], None, cx);
    let y = tree_row_y(&files, cx, &root);
    // A rapid double-click on the arrow toggles twice (expand, collapse) and
    // never reaches the row's expand-navigate gesture.
    double_click(&window, cx, TREE_CHEVRON_X, y);
    assert!(
        !visible(&files, cx, &sub),
        "two chevron clicks must toggle back to collapsed"
    );
    assert!(
        rec.borrow().navigates.is_empty(),
        "rapid chevron clicks must never navigate or open"
    );
    assert_eq!(rec.borrow().opens, vec![]);
}

#[gpui::test]
fn sidebar_tree_double_click_already_expanded_folder_keeps_expanded_and_navigates_once(
    cx: &mut TestAppContext,
) {
    let root = temp_tree("tree-double-expanded");
    let sub = root.join("sub");
    let rec: Rc<RefCell<Recorder>> = Rc::default();
    let (window, files) = files_window(rec.clone(), vec![root.clone()], None, cx);
    // Expand via the chevron only, so the row gesture is untouched so far.
    let y = tree_row_y(&files, cx, &root);
    click(&window, cx, TREE_CHEVRON_X, y, 1, false);
    double_click(&window, cx, TREE_ROW_X, y);
    assert_eq!(
        rec.borrow().nav_count(&root),
        1,
        "double-click on an already-expanded folder still navigates exactly once"
    );
    assert!(
        visible(&files, cx, &sub),
        "an already-expanded folder must stay expanded"
    );
    assert_eq!(rec.borrow().opens, vec![]);
}

#[gpui::test]
fn sidebar_tree_return_on_selected_folder_toggles_expansion_only(cx: &mut TestAppContext) {
    let root = temp_tree("tree-return");
    let sub = root.join("sub");
    let rec: Rc<RefCell<Recorder>> = Rc::default();
    let (window, files) = files_window(rec.clone(), vec![root.clone()], None, cx);
    // Select the collapsed root row, then press Return (#229): it toggles
    // expansion without opening a tab.
    let y = tree_row_y(&files, cx, &root);
    click(&window, cx, TREE_ROW_X, y, 1, false);
    let mut vtc = gpui::VisualTestContext::from_window((*window).into(), cx);
    vtc.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.run_until_parked();
    assert!(
        visible(&files, cx, &sub),
        "first Return must expand the selected tree folder"
    );
    assert!(
        rec.borrow().navigates.is_empty() && rec.borrow().navigated.is_empty(),
        "Return on a tree folder must not navigate or open a tab"
    );
    assert_eq!(rec.borrow().opens, vec![]);
    vtc.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.run_until_parked();
    assert!(
        !visible(&files, cx, &sub),
        "second Return must collapse the selected tree folder"
    );
    assert!(
        rec.borrow().navigates.is_empty() && rec.borrow().navigated.is_empty(),
        "toggling must never navigate or open a tab"
    );
    assert_eq!(rec.borrow().opens, vec![]);
}

#[gpui::test]
fn sidebar_tree_modifier_double_click_selects_without_expanding_or_navigating(
    cx: &mut TestAppContext,
) {
    let root = temp_tree("tree-mod-double");
    let sub = root.join("sub");
    let rec: Rc<RefCell<Recorder>> = Rc::default();
    let (window, files) = files_window(rec.clone(), vec![root.clone()], None, cx);
    let y = tree_row_y(&files, cx, &root);
    click(&window, cx, TREE_ROW_X, y, 1, true);
    click(&window, cx, TREE_ROW_X, y, 2, true);
    assert_eq!(
        selected(&files, cx),
        Some(root.clone()),
        "a modifier double-click must still select the row"
    );
    assert!(
        !visible(&files, cx, &sub),
        "Command must suppress tree-folder expansion"
    );
    assert!(
        rec.borrow().navigates.is_empty(),
        "Command must suppress tree-folder navigation"
    );
    assert_eq!(rec.borrow().opens, vec![]);
}

#[gpui::test]
fn favorites_folder_double_click_expands_and_navigates(cx: &mut TestAppContext) {
    let root = temp_tree("tree-fav-double");
    let sub = root.join("sub");
    let rec: Rc<RefCell<Recorder>> = Rc::default();
    let (window, files) = files_window(rec.clone(), vec![root.clone()], None, cx);
    // Favorite `sub` via the hover-reveal star, then collapse the root so
    // the only visible `sub` row lives in the Favorites section.
    let root_y = tree_row_y(&files, cx, &root);
    click(&window, cx, TREE_CHEVRON_X, root_y, 1, false);
    let sub_y = tree_row_y(&files, cx, &sub);
    click(&window, cx, TREE_STAR_X, sub_y, 1, false);
    assert!(cx.update(|cx| files.read(cx).is_favorite(&sub)));
    click(&window, cx, TREE_CHEVRON_X, root_y, 1, false);
    // Double-click the Favorites-section row: it must expand the tree
    // entry and navigate exactly once, like any tree folder row.
    let fav_y = tree_row_y(&files, cx, &sub);
    double_click(&window, cx, TREE_ROW_X, fav_y);
    assert_eq!(
        rec.borrow().nav_count(&sub),
        1,
        "a Favorites-section folder double-click must navigate exactly once"
    );
    assert_eq!(rec.borrow().opens, vec![]);
}

#[gpui::test]
fn directory_tab_back_after_drill_in_returns_to_prior_folder(cx: &mut TestAppContext) {
    let root = temp_tree("tab-back");
    let sub = root.join("sub");
    let rec: Rc<RefCell<Recorder>> = Rc::default();
    let (window, files) = files_window(rec.clone(), vec![root.clone()], Some(root.clone()), cx);
    double_click(&window, cx, DIR_ROW_X, DIR_FOLDER_Y);
    assert_eq!(directory(&files, cx), Some(sub.clone()));
    assert_eq!(
        rec.borrow().navigated,
        vec![sub.clone()],
        "a drill-in must be recorded as a Navigated visit"
    );
    // ⌘[ goes back through the shared history model.
    let mut vtc = gpui::VisualTestContext::from_window((*window).into(), cx);
    vtc.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("cmd-[").unwrap(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.run_until_parked();
    assert_eq!(
        directory(&files, cx),
        Some(root.clone()),
        "Back must return to the prior folder"
    );
}

#[gpui::test]
fn return_on_selected_folder_navigates_identically_to_double_click(cx: &mut TestAppContext) {
    let root = temp_tree("tab-return");
    let sub = root.join("sub");
    let rec: Rc<RefCell<Recorder>> = Rc::default();
    let (window, files) = files_window(rec.clone(), vec![root.clone()], Some(root.clone()), cx);
    // Select the folder, then press Return.
    click(&window, cx, DIR_ROW_X, DIR_FOLDER_Y, 1, false);
    let mut vtc = gpui::VisualTestContext::from_window((*window).into(), cx);
    vtc.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("enter").unwrap(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.run_until_parked();
    assert_eq!(directory(&files, cx), Some(sub.clone()));
    assert_eq!(
        rec.borrow().nav_count(&sub),
        1,
        "Return must navigate exactly once"
    );
}

#[gpui::test]
fn star_toggle_updates_favorites_without_selecting_or_navigating(cx: &mut TestAppContext) {
    let root = temp_tree("star-toggle");
    let sub = root.join("sub");
    let rec: Rc<RefCell<Recorder>> = Rc::default();
    let (window, files) = files_window(rec.clone(), vec![root.clone()], None, cx);
    // Roots start collapsed (#313): expand the root row before reaching `sub`.
    let root_y = tree_row_y(&files, cx, &root);
    double_click(&window, cx, TREE_ROW_X, root_y);
    let y = tree_row_y(&files, cx, &sub);
    // #270: the hover-reveal star toggles membership and never selects,
    // previews or navigates — pointer-down and click stop at the star.
    click(&window, cx, TREE_STAR_X, y, 1, false);
    assert!(
        cx.update(|cx| files.read(cx).is_favorite(&sub)),
        "star click must add the folder to Favorites"
    );
    assert_ne!(
        selected(&files, cx),
        Some(sub.clone()),
        "star click must not select the row"
    );
    assert_eq!(rec.borrow().nav_count(&sub), 0);
    assert_eq!(rec.borrow().opens, vec![]);
    // The Favorites section re-renders with the new member; whichever `sub`
    // row is at the star position now, its star toggles the same path off.
    let y = tree_row_y(&files, cx, &sub);
    click(&window, cx, TREE_STAR_X, y, 1, false);
    assert!(
        !cx.update(|cx| files.read(cx).is_favorite(&sub)),
        "second star click must remove the folder from Favorites"
    );
    assert_eq!(rec.borrow().opens, vec![]);
}

#[gpui::test]
fn activating_an_lpdf_bundle_opens_it_instead_of_browsing(cx: &mut TestAppContext) {
    let root = temp_tree("lpdf");
    let bundle = root.join("Manual.lpdf");
    std::fs::create_dir_all(&bundle).unwrap();
    std::fs::write(bundle.join("Manual.pdf"), b"%PDF-1.7\n").unwrap();
    let recorder: Rc<RefCell<Recorder>> = Rc::default();
    let (_window, files) = files_window(recorder.clone(), vec![], Some(root.clone()), cx);
    cx.update(|cx| files.update(cx, |files, cx| files.navigate(bundle.clone(), cx)));
    cx.run_until_parked();
    assert_eq!(recorder.borrow().open_count(&bundle, false), 1);
    assert_eq!(directory(&files, cx), Some(root.clone()));
    std::fs::remove_dir_all(root).unwrap();
}
