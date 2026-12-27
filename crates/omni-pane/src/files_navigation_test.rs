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

use crate::files::{self, Command, FileEvent, Files};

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
    (
        omni_core::file_ops::canonical(&root).unwrap(),
        root.join("sub"),
    )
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
    // so no empty header path ever enters the
    // selection.
    let recorder = Rc::new(RefCell::new(Recorder::default()));
    let (window, files, _root, _sub) = files_window("kbd-headers", recorder, cx);
    window
        .update(cx, |_, window, cx| {
            let focus = files.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        })
        .unwrap();
    let mut vtc = gpui::VisualTestContext::from_window((*window).into(), cx);
    let press = |vtc: &mut gpui::VisualTestContext, key: &str| {
        vtc.simulate_event(gpui::KeyDownEvent {
            keystroke: crate::commands::parse_keystroke(key).unwrap(),
            is_held: false,
            prefer_character_input: false,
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

// #374: F2 is retired. Pressing it on a selected file — even through the
// real windowed key path — must be a complete no-op: no inline rename edit
// starts, and no command dispatches.
#[gpui::test]
fn f2_press_is_a_no_op_on_a_selected_file(cx: &mut TestAppContext) {
    let rec: Rc<RefCell<Recorder>> = Rc::default();
    let (window, files, root, _sub) = files_window("f2-noop", rec.clone(), cx);
    let a = root.join("a.txt");
    window
        .update(cx, |_, window, cx| {
            let focus = files.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        })
        .unwrap();
    // Select a.txt via plain Down steps (keyboard surface unchanged), then
    // press F2.
    let mut vtc = gpui::VisualTestContext::from_window((*window).into(), cx);
    let mut selected = None;
    for _ in 0..12 {
        vtc.simulate_event(gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse("down").unwrap(),
            is_held: false,
            prefer_character_input: false,
        });
        cx.run_until_parked();
        selected = cx.update(|cx| files.read(cx).selected().map(Path::to_path_buf));
        if selected == Some(a.clone()) {
            break;
        }
    }
    assert_eq!(selected, Some(a), "the plain Down steps land on a.txt");

    vtc.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("f2").unwrap(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.run_until_parked();
    assert!(
        cx.update(|cx| files.read(cx).edit_for_test().is_none()),
        "F2 must not start the in-row rename edit"
    );
    assert!(
        rec.borrow().navigated.is_empty(),
        "F2 dispatches no navigation"
    );
}

// #279: the navigation arrows expose true disabled states. Back/Forward and
// Up-at-root read their enable flags straight from the `DirHistory` model,
// and a dispatch aimed at a disabled direction is completely inert — no
// navigation, no event, and not even the error banner clear that `command`
// normally performs.
#[gpui::test]
fn disabled_navigation_commands_are_completely_inert(cx: &mut TestAppContext) {
    let rec: Rc<RefCell<Recorder>> = Rc::default();
    let (window, files, root, sub) = files_window("disabled-inert", rec.clone(), cx);

    // A fresh directory tab has an empty history: both directions disabled.
    let (back, forward, up, _error) = cx.update(|cx| files.read(cx).nav_state_for_test());
    assert!(!back && !forward, "fresh history disables both arrows");
    assert!(up, "the temp root has a parent, so Up starts enabled");

    // Fire every disabled direction through the same seam the toolbar,
    // menus and shortcuts share; `command` normally clears the error banner
    // first, so an inert dispatch must leave it untouched (None).
    window
        .update(cx, |_, w, cx| {
            files.update(cx, |f, cx| {
                f.command_for_test(Command::Back, root.clone(), w, cx);
                f.command_for_test(Command::Forward, root.clone(), w, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();
    let (_, _, _, error) = cx.update(|cx| files.read(cx).nav_state_for_test());
    assert!(
        error.is_none(),
        "a disabled dispatch must not even clear or set the error banner"
    );
    assert!(
        rec.borrow().navigated.is_empty(),
        "no Navigated event from a disabled Back/Forward"
    );

    // After drilling into `sub`, Back becomes enabled and must work; Forward
    // is still disabled and stays inert; Up navigates to the parent.
    files.update(cx, |f, cx| f.navigate(sub.clone(), cx));
    cx.run_until_parked();
    let (back, forward, _, _) = cx.update(|cx| files.read(cx).nav_state_for_test());
    assert!(back && !forward);

    window
        .update(cx, |_, w, cx| {
            files.update(cx, |f, cx| {
                f.command_for_test(Command::Back, sub.clone(), w, cx)
            });
        })
        .unwrap();
    cx.run_until_parked();
    // The Back landing is whatever `directory()` reports (canonicalized
    // forms may differ from the stored entry).
    let landed = cx.update(|cx| files.read(cx).directory());
    assert_eq!(
        omni_core::file_ops::canonical(&landed.unwrap()).unwrap(),
        omni_core::file_ops::canonical(&root).unwrap(),
        "enabled Back lands on the history's previous entry"
    );
    let (back, forward, _, _) = cx.update(|cx| files.read(cx).nav_state_for_test());
    assert!(!back && forward, "flags flip with the history position");

    window
        .update(cx, |_, w, cx| {
            files.update(cx, |f, cx| {
                f.command_for_test(Command::Forward, root.clone(), w, cx)
            });
        })
        .unwrap();
    cx.run_until_parked();
    // Forward re-enabled after the Back step; dispatching it must navigate
    // forward to `sub` through the shared history model.
    let forward_landed = cx.update(|cx| files.read(cx).directory());
    assert_eq!(
        omni_core::file_ops::canonical(&forward_landed.unwrap()).unwrap(),
        omni_core::file_ops::canonical(&sub).unwrap(),
        "enabled Forward navigates through the shared history model"
    );

    // Now Forward is spent; a further dispatch is inert.
    window
        .update(cx, |_, w, cx| {
            files.update(cx, |f, cx| {
                f.command_for_test(Command::Forward, root.clone(), w, cx)
            });
        })
        .unwrap();
    cx.run_until_parked();
    let still = cx.update(|cx| files.read(cx).directory());
    assert_eq!(
        omni_core::file_ops::canonical(&still.unwrap()).unwrap(),
        omni_core::file_ops::canonical(&sub).unwrap(),
        "disabled Forward dispatch never navigates"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[gpui::test]
fn up_at_the_filesystem_root_is_disabled_and_inert(cx: &mut TestAppContext) {
    let rec: Rc<RefCell<Recorder>> = Rc::default();
    // Open the filesystem root itself: `/` has no parent, so Up is disabled.
    let state_file = std::env::temp_dir().join(format!(
        "omni-nav-state-{}-up-at-root-{:?}.json",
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
    let directory = Some(PathBuf::from("/"));
    let window = cx.add_window(move |window, cx| {
        let files = cx.new(|cx| Files::new(vec![], directory, window, cx));
        slot2.borrow_mut().replace(files.clone());
        let host = cx.new(|_| Host {
            files: files.clone(),
        });
        Root::new(host, window, cx)
    });
    cx.run_until_parked();
    let files = slot.borrow().as_ref().unwrap().clone();

    let (_, _, up, _) = cx.update(|cx| files.read(cx).nav_state_for_test());
    assert!(!up, "Up is disabled at the filesystem root");

    window
        .update(cx, |_, w, cx| {
            files.update(cx, |f, cx| {
                f.command_for_test(Command::Up, PathBuf::from("/"), w, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();
    assert!(
        rec.borrow().navigated.is_empty(),
        "disabled Up dispatch never navigates"
    );
}
