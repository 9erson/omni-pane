//! Windowed batch-open tests for the Explorer surfaces (#335).
//!
//! Open (context menu or Return) on a multi-selection opens every selected
//! item as one batch in visual order: files land as kept (non-preview)
//! tabs, folders expand in place in the sidebar tree or open as directory
//! tabs in a directory-tab surface.

use std::cell::RefCell;
use std::path::PathBuf;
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
    /// Kept sidebar opens (files) and directory-tab opens (files and
    /// folders) in emission order — the visual-order assertion.
    opens: Vec<PathBuf>,
    previews: Vec<(PathBuf, bool)>,
    navigated: Vec<PathBuf>,
}

impl Recorder {
    fn record(&mut self, event: &FileEvent) {
        match event {
            FileEvent::SidebarOpen(p) => self.opens.push(p.clone()),
            FileEvent::Open(p, preview) => self.previews.push((p.clone(), *preview)),
            FileEvent::Navigated(p) => self.navigated.push(p.clone()),
            _ => {}
        }
    }
}

/// (root, sub, a.txt, b.txt, c.txt) — a fresh on-disk tree per test.
fn temp_tree(tag: &str) -> (PathBuf, PathBuf, PathBuf, PathBuf, PathBuf) {
    let root = std::env::temp_dir().join(format!("omni-batch-open-{}-{tag}", std::process::id()));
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

type Slot = Rc<RefCell<Option<Entity<Files>>>>;

/// A window hosting a sidebar-tree `Files` (root expanded) or a
/// directory-tab `Files` on the fixture tree.
fn files_window(
    tag: &str,
    as_directory: bool,
    rec: Rc<RefCell<Recorder>>,
    cx: &mut TestAppContext,
) -> (
    gpui::WindowHandle<Root>,
    Entity<Files>,
    PathBuf,
    PathBuf,
    PathBuf,
    PathBuf,
    PathBuf,
) {
    let (root0, sub, a, b, c) = temp_tree(tag);
    let directory = as_directory.then(|| root0.clone());
    let directory_for_window = directory.clone();
    let root = root0.clone();
    let slot: Slot = Rc::default();
    let slot2 = slot.clone();
    cx.update(|cx| {
        gpui_component::init(cx);
    });
    let window = cx.add_window(move |window, cx| {
        let files =
            cx.new(|cx| Files::new(vec![root.clone()], directory_for_window.clone(), window, cx));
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
    if !as_directory {
        // Roots start collapsed (#313): expand through the real
        // expanded-set + refresh wiring.
        files.update(cx, |f, cx| {
            f.expanded.insert(root0.clone());
            f.refresh(cx);
        });
        cx.run_until_parked();
    }
    (window, files, root0, sub, a, b, c)
}

fn selected_paths(files: &Entity<Files>, cx: &TestAppContext) -> Vec<PathBuf> {
    cx.update(|cx| files.read(cx).selected_paths())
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
fn sidebar_context_menu_open_batch_opens_files_in_visual_order(cx: &mut TestAppContext) {
    let rec: Rc<RefCell<Recorder>> = Rc::default();
    let (window, files, _root, _sub, a, _b, c) = files_window("ctx-order", false, rec.clone(), cx);
    files.update(cx, |f, _cx| {
        f.select_paths_for_test(&[a.clone(), c.clone()])
    });
    assert_eq!(selected_paths(&files, cx), vec![a.clone(), c.clone()]);
    window
        .update(cx, |_, window, cx| {
            files.update(cx, |f, cx| {
                f.command_for_test(super::Command::Open, a.clone(), window, cx)
            })
        })
        .unwrap();
    assert_eq!(
        rec.borrow().opens,
        vec![a.clone(), c.clone()],
        "the whole selection opens in visual order, never just the primary"
    );
    assert!(
        rec.borrow().previews.is_empty() && rec.borrow().navigated.is_empty(),
        "no preview or navigation events leak out of a sidebar batch open"
    );
}

#[gpui::test]
fn sidebar_batch_open_expands_selected_folders(cx: &mut TestAppContext) {
    let rec: Rc<RefCell<Recorder>> = Rc::default();
    let (window, files, _root, sub, a, _b, _c) = files_window("ctx-expand", false, rec.clone(), cx);
    files.update(cx, |f, _cx| {
        f.select_paths_for_test(&[sub.clone(), a.clone()])
    });
    assert_eq!(
        selected_paths(&files, cx),
        vec![sub.clone(), a.clone()],
        "tree-ordered selection: the folder row precedes the file row"
    );
    window
        .update(cx, |_, window, cx| {
            files.update(cx, |f, cx| {
                f.command_for_test(super::Command::Open, sub.clone(), window, cx)
            })
        })
        .unwrap();
    cx.run_until_parked();
    let expanded = cx.update(|cx| files.read(cx).expanded.contains(&sub));
    assert!(expanded, "a selected folder expands in place in the tree");
    assert_eq!(
        rec.borrow().opens,
        vec![a.clone()],
        "the selected file still opens as a kept tab beside the expansion"
    );
}

#[gpui::test]
fn return_on_a_multi_selection_opens_the_whole_batch(cx: &mut TestAppContext) {
    let rec: Rc<RefCell<Recorder>> = Rc::default();
    let (window, files, _root, _sub, a, b, _c) = files_window("keyboard", false, rec.clone(), cx);
    files.update(cx, |f, _cx| {
        f.select_paths_for_test(&[a.clone(), b.clone()])
    });
    // The keyboard matrix runs only while the Explorer holds focus.
    window
        .update(cx, |_, window, cx| {
            let handle = files.read(cx).focus.clone();
            window.focus(&handle, cx);
        })
        .unwrap();
    key(&window, cx, "enter");
    assert_eq!(
        rec.borrow().opens,
        vec![a.clone(), b.clone()],
        "Return on a file inside a multi-selection opens every selected item"
    );
}

#[gpui::test]
fn directory_tab_batch_open_opens_files_and_folders_as_tabs(cx: &mut TestAppContext) {
    let rec: Rc<RefCell<Recorder>> = Rc::default();
    let (window, files, _root, sub, a, b, _c) = files_window("dir-tab", true, rec.clone(), cx);
    files.update(cx, |f, _cx| {
        f.select_paths_for_test(&[a.clone(), b.clone(), sub.clone()])
    });
    window
        .update(cx, |_, window, cx| {
            files.update(cx, |f, cx| {
                f.command_for_test(super::Command::Open, b.clone(), window, cx)
            })
        })
        .unwrap();
    let opens = rec.borrow().previews.clone();
    // Directory-tab listings are folders-first: `sub` precedes the files.
    assert_eq!(
        opens,
        vec![(sub.clone(), false), (a.clone(), false), (b.clone(), false)],
        "every selected file opens as a kept tab and every selected folder \
         opens as a directory tab, in the listing's visual order"
    );
}

#[gpui::test]
fn single_open_keeps_the_existing_seam(cx: &mut TestAppContext) {
    let rec: Rc<RefCell<Recorder>> = Rc::default();
    let (window, files, _root, _sub, a, _b, _c) = files_window("single", false, rec.clone(), cx);
    files.update(cx, |f, _cx| f.select_paths_for_test(&[a.clone()]));
    assert_eq!(selected_paths(&files, cx), vec![a.clone()]);
    window
        .update(cx, |_, window, cx| {
            files.update(cx, |f, cx| {
                f.command_for_test(super::Command::Open, a.clone(), window, cx)
            })
        })
        .unwrap();
    assert_eq!(
        rec.borrow().opens,
        vec![a.clone()],
        "a single-selection open still goes through the ordinary seam"
    );
    assert!(
        rec.borrow().previews.is_empty(),
        "no batch artifacts on a single open"
    );
}
