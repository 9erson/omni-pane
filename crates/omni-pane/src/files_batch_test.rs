//! Windowed integration tests for #333: the multi-item internal clipboard
//! and the batch Copy/Cut/Paste, Duplicate and Trash operations executing as
//! one compound undoable Explorer operation over temporary on-disk trees.
//!
//! Seam: the real `Files` view on a real window, selection driven through
//! the selection-model test seam and commands dispatched exactly as the
//! shortcut table and menus do; one Undo restores the whole batch.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use gpui::{
    AppContext as _, Context, Entity, ParentElement as _, Render, Styled as _, TestAppContext,
    Window, div, prelude::*,
};
use gpui_component::Root;

use crate::files::{self, Command};

fn temp_tree(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "omni-batch-window-{}-{tag}-{:?}",
        std::process::id(),
        std::thread::current().id(),
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("a.txt"), b"a").unwrap();
    std::fs::write(root.join("b.txt"), b"b").unwrap();
    omni_core::file_ops::canonical(&root).unwrap()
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
    roots: Vec<PathBuf>,
    directory: Option<PathBuf>,
    cx: &mut TestAppContext,
) -> (gpui::WindowHandle<Root>, Entity<files::Files>) {
    let state_file = std::env::temp_dir().join(format!(
        "omni-batch-state-{}-{:?}.json",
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

fn dispatch(
    window: &gpui::WindowHandle<Root>,
    files: &Entity<files::Files>,
    cmd: Command,
    p: PathBuf,
    cx: &mut TestAppContext,
) {
    window
        .update(cx, |_, w, cx| {
            files.update(cx, |files, cx| files.command_for_test(cmd, p, w, cx));
        })
        .unwrap();
    cx.run_until_parked();
}

#[gpui::test]
fn clipboard_holds_the_whole_selection_and_paste_transfers_it(cx: &mut TestAppContext) {
    let dir = temp_tree("clip");
    let (window, files) = files_window(vec![], Some(dir.clone()), cx);
    let a = dir.join("a.txt");
    let b = dir.join("b.txt");
    let sub = dir.join("sub");

    // ⌘C with two rows selected captures the full selection in visual order.
    window
        .update(cx, |_, w, cx| {
            files.update(cx, |files, cx| {
                files.select_paths_for_test(&[a.clone(), b.clone()]);
                files.run_verb(crate::commands::Command::CopyFiles, a.clone(), w, cx);
            });
        })
        .unwrap();
    let clip = files::clipboard_for_test().expect("clipboard holds the selection");
    assert_eq!(clip.0, vec![a.clone(), b.clone()]);
    assert!(!clip.1);

    // ⌘X marks the clipboard cut.
    copy_or_cut(&window, &files, true, a.clone(), cx);
    let (paths, cut) = files::clipboard_for_test().unwrap();
    assert!(cut && paths == vec![a.clone(), b.clone()]);

    // ⌘V into the subfolder transfers the entire selection.
    paste(&window, &files, sub.clone(), cx);
    assert!(sub.join("a.txt").exists() && sub.join("b.txt").exists());
    assert!(!a.exists() && !b.exists());
    assert!(files::clipboard_for_test().is_none(), "consumed cut clears");

    // One Undo restores everything without clobbering.
    dispatch(&window, &files, Command::Undo, sub.clone(), cx);
    assert!(a.exists() && b.exists());
    assert!(!sub.join("a.txt").exists() && !sub.join("b.txt").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn batch_duplicate_moves_and_trash_are_one_undoable_operation(cx: &mut TestAppContext) {
    let dir = temp_tree("batch");
    let (window, files) = files_window(vec![], Some(dir.clone()), cx);
    let a = dir.join("a.txt");
    let b = dir.join("b.txt");
    let sub = dir.join("sub");

    // Batch duplicate across the selection: distinct copy names, one entry.
    window
        .update(cx, |_, w, cx| {
            files.update(cx, |files, cx| {
                files.select_paths_for_test(&[a.clone(), b.clone()]);
                files.command_for_test(Command::Duplicate, a.clone(), w, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();
    assert!(dir.join("a copy.txt").exists() && dir.join("b copy.txt").exists());
    // One Undo removes both duplicates.
    dispatch(&window, &files, Command::Undo, dir.clone(), cx);
    assert!(!dir.join("a copy.txt").exists() && !dir.join("b copy.txt").exists());

    // Cut/Paste transfer both items into the subfolder, one undo restores.
    copy_or_cut(&window, &files, true, a.clone(), cx);
    paste(&window, &files, sub.clone(), cx);
    assert!(sub.join("a.txt").exists() && sub.join("b.txt").exists());
    dispatch(&window, &files, Command::Undo, sub.clone(), cx);
    assert!(a.exists() && b.exists() && !sub.join("a.txt").exists());

    // Batch trash through the shared operation: both gone, one undo returns
    // both.
    files.update(cx, |files, cx| {
        files.trash_many(vec![a.clone(), b.clone()], cx)
    });
    cx.run_until_parked();
    assert!(!a.exists() && !b.exists());
    dispatch(&window, &files, Command::Undo, dir.clone(), cx);
    assert!(a.exists() && b.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn drag_multi_selection_moves_every_item_as_one_undoable_batch(cx: &mut TestAppContext) {
    let dir = temp_tree("drag");
    let (window, files) = files_window(vec![], Some(dir.clone()), cx);
    let a = dir.join("a.txt");
    let b = dir.join("b.txt");
    let sub = dir.join("sub");
    let deeper = sub.join("deeper");
    std::fs::create_dir_all(&deeper).unwrap();
    std::fs::write(deeper.join("c.txt"), b"c").unwrap();

    // Drop a multi-selection payload onto the subfolder: both items move.
    window
        .update(cx, |_, w, cx| {
            files.update(cx, |files, cx| {
                files.drag_drop_for_test(vec![a.clone(), b.clone()], sub.clone(), w, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();
    assert!(sub.join("a.txt").exists() && sub.join("b.txt").exists());
    assert!(!a.exists() && !b.exists());
    // One Undo restores the whole batch.
    dispatch(&window, &files, Command::Undo, sub.clone(), cx);
    assert!(a.exists() && b.exists());
    assert!(!sub.join("a.txt").exists() && !sub.join("b.txt").exists());

    // A selected ancestor subsumes its selected descendants before the move.
    let other = dir.join("other");
    std::fs::create_dir_all(&other).unwrap();
    window
        .update(cx, |_, w, cx| {
            files.update(cx, |files, cx| {
                files.drag_drop_for_test(
                    vec![sub.clone(), sub.join("deeper")],
                    other.clone(),
                    w,
                    cx,
                );
            });
        })
        .unwrap();
    cx.run_until_parked();
    assert!(
        other.join("sub").is_dir() && other.join("sub").join("deeper").is_dir(),
        "pruned batch moves the ancestor once"
    );
    assert!(!sub.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn protected_roots_stay_blocked(cx: &mut TestAppContext) {
    let dir = temp_tree("guard");
    let (window, _files) = files_window(vec![dir.clone()], None, cx);
    cx.run_until_parked();
    let nested = dir.join("sub");
    let inside = nested.join("a.txt");
    std::fs::write(&inside, b"a").unwrap();

    // A batch naming a registered workspace root is blocked outright.
    window
        .update(cx, |_, _, cx| {
            _files.update(cx, |files, cx| {
                files.trash_many(vec![dir.clone(), nested.clone()], cx)
            });
        })
        .unwrap();
    cx.run_until_parked();
    // The registered root was blocked: nothing was trashed.
    assert!(dir.exists() && nested.exists() && inside.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

fn paste(
    window: &gpui::WindowHandle<Root>,
    files: &Entity<files::Files>,
    p: PathBuf,
    cx: &mut TestAppContext,
) {
    window
        .update(cx, |_, w, cx| {
            files.update(cx, |files, cx| {
                files.run_verb(crate::commands::Command::PasteFiles, p, w, cx)
            })
        })
        .unwrap();
    cx.run_until_parked();
}

fn copy_or_cut(
    window: &gpui::WindowHandle<Root>,
    files: &Entity<files::Files>,
    cut: bool,
    p: PathBuf,
    cx: &mut TestAppContext,
) {
    let verb = if cut {
        crate::commands::Command::CutFiles
    } else {
        crate::commands::Command::CopyFiles
    };
    window
        .update(cx, |_, w, cx| {
            files.update(cx, |files, cx| files.run_verb(verb, p, w, cx))
        })
        .unwrap();
    cx.run_until_parked();
}
