//! Windowed navigation tests for #276: directory-tab navigation keeps the
//! current rows visible until the replacement listing lands, and rapid
//! navigation settles on the latest generation's listing.
//!
//! Seam: the real `Files` view driven through the same `navigate` entry
//! point every navigation affordance (path field, breadcrumbs, Back/Forward,
//! Up, drill-down) shares, asserting on the visible `rows` and the emitted
//! `Navigated` events (history/recents recording unchanged).

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use std::rc::Rc;

use gpui::{
    AppContext as _, Context, Entity, Focusable as _, IntoElement, ParentElement as _, Render,
    Styled as _, TestAppContext, Window, div,
};
use gpui_component::Root;

use crate::files::{self, FileEvent, Files};

/// root/{a.txt, b.txt, sub/{deep.txt}}
fn temp_tree(tag: &str) -> (PathBuf, PathBuf) {
    let root = std::env::temp_dir().join(format!(
        "omni-nav-{}-{tag}-{:?}",
        std::process::id(),
        std::thread::current().id(),
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("a.txt"), b"a").unwrap();
    std::fs::write(root.join("b.txt"), b"b").unwrap();
    std::fs::write(root.join("sub").join("deep.txt"), b"d").unwrap();
    (root.canonicalize().unwrap(), root.join("sub"))
}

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
    navigated: Vec<PathBuf>,
}

impl Recorder {
    fn record(&mut self, event: &FileEvent) {
        if let FileEvent::Navigated(p) = event {
            self.navigated.push(p.clone());
        }
    }
}

fn files_window(
    tag: &str,
    recorder: Rc<RefCell<Recorder>>,
    cx: &mut TestAppContext,
) -> (gpui::WindowHandle<Root>, Entity<Files>, PathBuf, PathBuf) {
    let (root, sub) = temp_tree(tag);
    let state_file = std::env::temp_dir().join(format!(
        "omni-nav-state-{}-{tag}-{:?}.json",
        std::process::id(),
        std::thread::current().id(),
    ));
    let _ = std::fs::remove_file(&state_file);
    cx.update(|cx| {
        gpui_component::init(cx);
        files::set_test_state_file(state_file);
    });
    let slot: Rc<RefCell<Option<Entity<Files>>>> = Rc::default();
    let slot2 = slot.clone();
    let rec = recorder.clone();
    let directory = Some(root.clone());
    let window = cx.add_window(move |window, cx| {
        let files = cx.new(|cx| Files::new(vec![], directory, window, cx));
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
    (window, files, root, sub)
}

fn row_paths(files: &Entity<Files>, cx: &TestAppContext) -> Vec<PathBuf> {
    cx.update(|cx| files.read(cx).rows_for_test())
}

fn has_row(paths: &[PathBuf], p: &Path) -> bool {
    paths.iter().any(|r| r == p)
}

#[gpui::test]
fn navigation_keeps_rows_visible_until_the_replacement_lands(cx: &mut TestAppContext) {
    let rec: Rc<RefCell<Recorder>> = Rc::default();
    let (_window, files, root, sub) = files_window("keep-rows", rec.clone(), cx);
    let a = root.join("a.txt");
    let deep = sub.join("deep.txt");

    assert!(
        has_row(&row_paths(&files, cx), &a),
        "the initial listing shows a.txt"
    );

    // Navigate into `sub`: the old rows must still be visible before the
    // background listing completes (no eager clearing, no flash).
    files.update(cx, |f, cx| f.navigate(sub.clone(), cx));
    assert!(
        has_row(&row_paths(&files, cx), &a),
        "rows survive until the replacement listing arrives"
    );

    cx.run_until_parked();
    let paths = row_paths(&files, cx);
    assert!(
        has_row(&paths, &deep) && !has_row(&paths, &a),
        "the completed navigation atomically swaps to sub's listing"
    );
    // Valid directory navigation still records history/recents as before.
    assert_eq!(rec.borrow().navigated, vec![sub.clone()]);
}

#[gpui::test]
fn rapid_navigation_settles_on_the_latest_generation(cx: &mut TestAppContext) {
    let rec: Rc<RefCell<Recorder>> = Rc::default();
    let (_window, files, root, sub) = files_window("rapid", rec.clone(), cx);
    let a = root.join("a.txt");

    // Drill into `sub` and immediately back out to `root` without letting
    // the first listing land: the final rows are root's, never an
    // intermediate or cleared state.
    files.update(cx, |f, cx| {
        f.navigate(sub.clone(), cx);
        f.navigate(root.clone(), cx);
    });
    assert!(
        has_row(&row_paths(&files, cx), &a),
        "rows never blank during rapid navigation"
    );

    cx.run_until_parked();
    let paths = row_paths(&files, cx);
    assert!(has_row(&paths, &a) && has_row(&paths, &root.join("b.txt")));
    assert!(!has_row(&paths, &sub.join("deep.txt")));
    // Both valid navigations recorded, in order.
    assert_eq!(rec.borrow().navigated, vec![sub.clone(), root.clone()]);
}

#[gpui::test]
fn keyboard_navigation_skips_section_headers(cx: &mut TestAppContext) {
    // #239 fix pass: the sidebar tree's Favorites header and workspace
    // divider are display-only rows; plain arrows/Home/End step over them
    // via `next_selectable_index` so no empty header path ever enters the
    // selection.
    let recorder = Rc::new(RefCell::new(Recorder::default()));
    let (window, files, root, _sub) = files_window("kbd-headers", recorder, cx);
    window
        .update(cx, |_, window, cx| {
            let focus = files.read(cx).focus_handle(cx);
            window.focus(&focus);
        })
        .unwrap();
    let mut vtc = gpui::VisualTestContext::from_window((*window).into(), cx);
    let press = |vtc: &mut gpui::VisualTestContext, key: &str| {
        vtc.simulate_event(gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse(key).unwrap(),
            is_held: false,
        });
    };
    // End lands on the last selectable entry (the collapsed root), never on
    // the workspace divider directly above it.
    press(&mut vtc, "end");
    cx.run_until_parked();
    let selected = cx.update(|cx| files.read(cx).selected().map(Path::to_path_buf));
    // Header rows carry the empty placeholder path, so filtering empties
    // out of the visible rows yields the selectable set.
    let selectable: Vec<PathBuf> = row_paths(&files, cx)
        .into_iter()
        .filter(|p| !p.as_os_str().is_empty())
        .collect();
    assert_eq!(selected, selectable.last().cloned());
    assert_ne!(
        selected,
        Some(PathBuf::new()),
        "the empty header path never becomes the selection"
    );
    // Up from the root skips the divider; further Ups walk the favorites
    // band. Every intermediate landing is a real path.
    for _ in 0..(selectable.len() + 2) {
        press(&mut vtc, "up");
        let selected = cx.update(|cx| files.read(cx).selected().map(Path::to_path_buf));
        if let Some(p) = &selected {
            assert!(!p.as_os_str().is_empty());
            assert!(selectable.contains(p), "{p:?} is not a selectable row path");
        }
    }
    // Down walks back down, again never touching a header.
    for _ in 0..(selectable.len() + 2) {
        press(&mut vtc, "down");
        let selected = cx.update(|cx| files.read(cx).selected().map(Path::to_path_buf));
        if let Some(p) = &selected {
            assert!(selectable.contains(p), "{p:?} is not a selectable row path");
        }
    }
}
