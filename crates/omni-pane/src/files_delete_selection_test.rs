//! Windowed integration tests for the post-deletion selection advance
//! (#769): after a file goes to the Trash, the row that followed it is
//! selected — or the row above if it was last — whatever refreshes first.
//!
//! Seam: the real `Files` view on a real window over temporary on-disk
//! trees, driven through the public `trash` entry. The deletion's
//! filesystem step is a plain no-clobber move into a test-owned aside
//! directory (`Operation::TrashAside`), so the real `~/.Trash` is never
//! touched. The completion gate holds the operation's completion after the
//! filesystem work so a refresh can be replayed deterministically in the
//! order that used to strand the selection — no sleeps, no real Trash.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{
    AppContext as _, Context, Entity, Focusable as _, IntoElement, ParentElement as _, Render,
    Styled as _, TestAppContext, Window, div,
};
use gpui_component::Root;

use crate::files::{self, FileEvent, Files};
use omni_core::favorites::RowSection;

/// root/{a.txt, b.txt, c.txt}
fn flat_tree(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "omni-delete-select-{tag}-{:?}-{}",
        std::thread::current().id(),
        std::process::id(),
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    for name in ["a.txt", "b.txt", "c.txt"] {
        std::fs::write(root.join(name), name.as_bytes()).unwrap();
    }
    root.canonicalize().unwrap()
}

fn aside_dir(tag: &str) -> PathBuf {
    let aside = std::env::temp_dir().join(format!(
        "omni-delete-select-aside-{tag}-{:?}-{}",
        std::thread::current().id(),
        std::process::id(),
    ));
    let _ = std::fs::remove_dir_all(&aside);
    std::fs::create_dir_all(&aside).unwrap();
    aside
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
    previews: Vec<PathBuf>,
    trashed: Vec<String>,
}

impl Recorder {
    fn record(&mut self, event: &FileEvent) {
        match event {
            FileEvent::SidebarPreview(p) => self.previews.push(p.clone()),
            FileEvent::Trashed { name, .. } => self.trashed.push(name.clone()),
            _ => {}
        }
    }
}

fn sidebar_window(
    tag: &str,
    roots: Vec<PathBuf>,
    files_in: impl FnOnce(&mut files::Files),
    cx: &mut TestAppContext,
) -> (
    gpui::WindowHandle<Root>,
    Entity<Files>,
    Rc<RefCell<Recorder>>,
) {
    let state_file = std::env::temp_dir().join(format!(
        "omni-delete-select-state-{tag}-{:?}.json",
        std::thread::current().id(),
    ));
    let _ = std::fs::remove_file(&state_file);
    cx.update(|cx| {
        gpui_component::init(cx);
        files::set_test_state_file(state_file);
    });
    let slot: Rc<RefCell<Option<Entity<Files>>>> = Rc::default();
    let slot2 = slot.clone();
    let recorder: Rc<RefCell<Recorder>> = Rc::default();
    let rec = recorder.clone();
    let window = cx.add_window(move |window, cx| {
        let files = cx.new(|cx| {
            let mut files = Files::new(roots.clone(), None, window, cx);
            files_in(&mut files);
            files
        });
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
    window
        .update(cx, |_, window, cx| {
            let focus = files.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        })
        .unwrap();
    (window, files, recorder)
}

fn selected(files: &Entity<Files>, cx: &TestAppContext) -> Option<PathBuf> {
    cx.update(|cx| files.read(cx).selected().map(Path::to_path_buf))
}

fn listed(files: &Entity<Files>, cx: &TestAppContext) -> Vec<PathBuf> {
    cx.update(|cx| files.read(cx).rows_for_test())
}

/// Select `path` the way a click does, recording its section.
fn click_select(
    window: &gpui::WindowHandle<Root>,
    files: &Entity<Files>,
    path: &Path,
    cx: &mut TestAppContext,
) {
    window
        .update(cx, |_, _, cx| {
            files.update(cx, |files, cx| files.select(path, RowSection::Entry, cx));
        })
        .unwrap();
    cx.run_until_parked();
}

/// Trash `path` with the completion held: the filesystem work runs, the
/// completion waits on the gate. Returns the release handle.
fn gated_trash(
    window: &gpui::WindowHandle<Root>,
    files: &Entity<Files>,
    path: &Path,
    cx: &mut TestAppContext,
) -> smol::channel::Sender<()> {
    window
        .update(cx, |_, _, cx| {
            files.update(cx, |files, cx| {
                files.arm_op_gate_for_test();
                files.trash(path.to_owned(), cx);
            });
        })
        .unwrap();
    cx.run_until_parked();
    let release = files.update(cx, |files, _| files.op_gate_release_for_test().unwrap());
    release
}

/// Replay the watcher's refresh deterministically: invalidate the listing
/// cache the way the watcher drain does, then refresh.
fn replay_watcher_refresh(
    window: &gpui::WindowHandle<Root>,
    files: &Entity<Files>,
    path: &Path,
    cx: &mut TestAppContext,
) {
    window
        .update(cx, |_, _, cx| {
            files.update(cx, |files, cx| {
                files.invalidate_cache_for_test(path);
                files.refresh(cx);
            });
        })
        .unwrap();
    cx.run_until_parked();
}

/// The regression: the sidebar refreshes before the Trash completes (a busy
/// disk, a watcher tick) and prunes the deleted row's selection. The
/// neighbour chosen when the deletion was requested must still be selected.
#[gpui::test]
fn a_refresh_that_lands_before_the_trash_completes_still_advances_to_the_next_row(
    cx: &mut TestAppContext,
) {
    let dir = flat_tree("order");
    let aside = aside_dir("order");
    let (window, files, recorder) = sidebar_window(
        "order",
        vec![dir.clone()],
        |files| files.set_trash_aside_for_test(aside.clone()),
        cx,
    );
    let b = dir.join("b.txt");
    let c = dir.join("c.txt");

    // The sidebar tree starts collapsed; expand the root so a/b/c render.
    window
        .update(cx, |_, _, cx| {
            files.update(cx, |files, cx| files.expand_for_test(dir.clone(), cx));
        })
        .unwrap();
    cx.run_until_parked();
    assert!(
        listed(&files, cx).contains(&b),
        "precondition: the expanded tree renders b.txt"
    );

    click_select(&window, &files, &b, cx);
    let release = gated_trash(&window, &files, &b, cx);
    // The refresh lands first: the deleted row leaves the listing and the
    // pruned selection is gone.
    replay_watcher_refresh(&window, &files, &b, cx);
    assert!(
        !listed(&files, cx).contains(&b),
        "precondition: the refresh dropped the deleted row"
    );
    assert_eq!(
        selected(&files, cx),
        None,
        "precondition: the refresh pruned the selection (a selection \
         emptied by the refresh does not count as a new choice)"
    );

    // The Trash completes last; the neighbour worked out at request time
    // must still be selected, and it must preview like a click does.
    release.try_send(()).unwrap();
    cx.run_until_parked();
    assert_eq!(
        selected(&files, cx),
        Some(c.clone()),
        "the next row must be selected even though the refresh landed first"
    );
    assert_eq!(
        recorder.borrow().previews.last(),
        Some(&c),
        "the newly selected file must preview"
    );
    assert_eq!(
        cx.update(|cx| files.read(cx).error_for_test()),
        None,
        "a successful deletion reports no error"
    );
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&aside);
}

/// The common order — the Trash completes before any refresh lands: the
/// middle file's neighbour is selected and previews, as before the change.
#[gpui::test]
fn trashing_a_middle_file_selects_the_next_row_which_previews(cx: &mut TestAppContext) {
    let dir = flat_tree("middle");
    let aside = aside_dir("middle");
    let (window, files, recorder) = sidebar_window(
        "middle",
        vec![dir.clone()],
        |files| files.set_trash_aside_for_test(aside.clone()),
        cx,
    );
    let a = dir.join("a.txt");
    let b = dir.join("b.txt");
    let c = dir.join("c.txt");

    window
        .update(cx, |_, _, cx| {
            files.update(cx, |files, cx| files.expand_for_test(dir.clone(), cx));
        })
        .unwrap();
    cx.run_until_parked();
    click_select(&window, &files, &b, cx);
    window
        .update(cx, |_, _, cx| {
            files.update(cx, |files, cx| files.trash(b.clone(), cx));
        })
        .unwrap();
    cx.run_until_parked();
    assert!(!b.exists() && aside.join("b.txt").exists());
    assert_eq!(selected(&files, cx), Some(c.clone()));
    assert_eq!(recorder.borrow().previews.last(), Some(&c));
    assert_eq!(cx.update(|cx| files.read(cx).error_for_test()), None);
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&aside);
    let _ = std::fs::remove_file(&a);
}

/// Trashing the last row falls back to the new last row above it; the
/// selection never jumps to the top.
#[gpui::test]
fn trashing_the_last_file_selects_the_row_above_it(cx: &mut TestAppContext) {
    let dir = flat_tree("last");
    let aside = aside_dir("last");
    let (window, files, _recorder) = sidebar_window(
        "last",
        vec![dir.clone()],
        |files| files.set_trash_aside_for_test(aside.clone()),
        cx,
    );
    let b = dir.join("b.txt");
    let c = dir.join("c.txt");

    window
        .update(cx, |_, _, cx| {
            files.update(cx, |files, cx| files.expand_for_test(dir.clone(), cx));
        })
        .unwrap();
    cx.run_until_parked();
    click_select(&window, &files, &c, cx);
    window
        .update(cx, |_, _, cx| {
            files.update(cx, |files, cx| files.trash(c.clone(), cx));
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(selected(&files, cx), Some(b.clone()));
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&aside);
}

/// Deleting the only selectable row (a directory tab with one file) leaves
/// an empty selection and reports no error.
#[gpui::test]
fn trashing_the_only_selectable_row_leaves_nothing_selected(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!(
        "omni-delete-select-only-{:?}-{}",
        std::thread::current().id(),
        std::process::id(),
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("only.txt"), b"o").unwrap();
    let dir = dir.canonicalize().unwrap();
    let aside = aside_dir("only");
    let a = dir.join("only.txt");
    let state_file = std::env::temp_dir().join(format!(
        "omni-delete-select-state-only-{:?}.json",
        std::thread::current().id(),
    ));
    let _ = std::fs::remove_file(&state_file);
    cx.update(|cx| {
        gpui_component::init(cx);
        files::set_test_state_file(state_file);
    });
    let slot: Rc<RefCell<Option<Entity<Files>>>> = Rc::default();
    let slot2 = slot.clone();
    let dir2 = dir.clone();
    let aside2 = aside.clone();
    let window = cx.add_window(move |window, cx| {
        let files = cx.new(|cx| {
            let mut files = Files::new(vec![], Some(dir2.clone()), window, cx);
            files.set_trash_aside_for_test(aside2.clone());
            files
        });
        slot2.borrow_mut().replace(files.clone());
        let host = cx.new(|_| Host {
            files: files.clone(),
        });
        Root::new(host, window, cx)
    });
    cx.run_until_parked();
    let files = slot.borrow().as_ref().unwrap().clone();

    click_select(&window, &files, &a, cx);
    window
        .update(cx, |_, _, cx| {
            files.update(cx, |files, cx| files.trash(a.clone(), cx));
        })
        .unwrap();
    cx.run_until_parked();
    assert!(!a.exists());
    assert_eq!(selected(&files, cx), None, "no invisible selection remains");
    assert_eq!(cx.update(|cx| files.read(cx).error_for_test()), None);
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&aside);
}

/// Trashing an expanded folder selects the next row outside it: the
/// folder's children went to the Trash with it and never receive the
/// selection, and a folder is selected without previewing.
#[gpui::test]
fn trashing_an_expanded_folder_selects_a_row_outside_the_folder(cx: &mut TestAppContext) {
    let root = std::env::temp_dir().join(format!(
        "omni-delete-select-folder-{:?}-{}",
        std::thread::current().id(),
        std::process::id(),
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("sub").join("child.txt"), b"c").unwrap();
    std::fs::write(root.join("after.txt"), b"a").unwrap();
    let root = root.canonicalize().unwrap();
    let aside = aside_dir("folder");
    let (window, files, recorder) = sidebar_window(
        "folder",
        vec![root.clone()],
        |files| files.set_trash_aside_for_test(aside.clone()),
        cx,
    );
    let sub = root.join("sub");
    let child = sub.join("child.txt");
    let after = root.join("after.txt");

    window
        .update(cx, |_, _, cx| {
            files.update(cx, |files, cx| {
                files.expand_for_test(root.clone(), cx);
                files.expand_for_test(sub.clone(), cx);
            });
        })
        .unwrap();
    cx.run_until_parked();
    assert!(
        listed(&files, cx).contains(&child),
        "precondition: the folder is expanded"
    );
    click_select(&window, &files, &sub, cx);
    window
        .update(cx, |_, _, cx| {
            files.update(cx, |files, cx| files.trash(sub.clone(), cx));
        })
        .unwrap();
    cx.run_until_parked();
    assert!(!child.exists() && aside.join("sub").join("child.txt").exists());
    assert_eq!(
        selected(&files, cx),
        Some(after.clone()),
        "the selection lands outside the trashed folder"
    );
    assert_eq!(
        recorder.borrow().previews.last(),
        Some(&after),
        "the newly selected row outside the folder previews"
    );
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&aside);
}

/// A row the user selects while the deletion is running wins over the
/// request-time advance.
#[gpui::test]
fn a_row_selected_while_the_deletion_runs_wins(cx: &mut TestAppContext) {
    let dir = flat_tree("winner");
    let aside = aside_dir("winner");
    let (window, files, _recorder) = sidebar_window(
        "winner",
        vec![dir.clone()],
        |files| files.set_trash_aside_for_test(aside.clone()),
        cx,
    );
    let a = dir.join("a.txt");
    let b = dir.join("b.txt");

    window
        .update(cx, |_, _, cx| {
            files.update(cx, |files, cx| files.expand_for_test(dir.clone(), cx));
        })
        .unwrap();
    cx.run_until_parked();
    click_select(&window, &files, &b, cx);
    let release = gated_trash(&window, &files, &b, cx);
    // The user clicks another row while the Trash is in flight.
    click_select(&window, &files, &a, cx);
    release.try_send(()).unwrap();
    cx.run_until_parked();
    assert_eq!(
        selected(&files, cx),
        Some(a.clone()),
        "the newer selection is kept"
    );
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&aside);
}

/// A failed deletion leaves the original file selected.
#[gpui::test]
fn a_failed_deletion_leaves_the_selection_unchanged(cx: &mut TestAppContext) {
    let dir = flat_tree("failed");
    let aside = aside_dir("failed");
    let (window, files, _recorder) = sidebar_window(
        "failed",
        vec![dir.clone()],
        |files| files.set_trash_aside_for_test(aside.clone()),
        cx,
    );
    let b = dir.join("b.txt");

    window
        .update(cx, |_, _, cx| {
            files.update(cx, |files, cx| files.expand_for_test(dir.clone(), cx));
        })
        .unwrap();
    cx.run_until_parked();
    click_select(&window, &files, &b, cx);
    // Remove the item behind the deletion's back so the filesystem step
    // fails; the selection must not move.
    std::fs::remove_file(&b).unwrap();
    window
        .update(cx, |_, _, cx| {
            files.update(cx, |files, cx| files.trash(b.clone(), cx));
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(
        selected(&files, cx),
        Some(b.clone()),
        "the original selection survives a failed deletion"
    );
    assert!(cx.update(|cx| files.read(cx).error_for_test()).is_some());
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&aside);
}

/// Deleting an unselected item (the Inspector's Trash row targets any path)
/// leaves the sidebar selection alone.
#[gpui::test]
fn deleting_an_unselected_item_leaves_the_selection_alone(cx: &mut TestAppContext) {
    let dir = flat_tree("inspector");
    let aside = aside_dir("inspector");
    let (window, files, _recorder) = sidebar_window(
        "inspector",
        vec![dir.clone()],
        |files| files.set_trash_aside_for_test(aside.clone()),
        cx,
    );
    let a = dir.join("a.txt");
    let b = dir.join("b.txt");

    window
        .update(cx, |_, _, cx| {
            files.update(cx, |files, cx| files.expand_for_test(dir.clone(), cx));
        })
        .unwrap();
    cx.run_until_parked();
    click_select(&window, &files, &b, cx);
    window
        .update(cx, |_, _, cx| {
            files.update(cx, |files, cx| files.trash(a.clone(), cx));
        })
        .unwrap();
    cx.run_until_parked();
    assert!(!a.exists());
    assert_eq!(
        selected(&files, cx),
        Some(b.clone()),
        "an unrelated deletion must not move the selection"
    );
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&aside);
}

/// Undo from the pill still restores the trashed item, on disk and in the
/// listing, after the advance (#769 costs Undo nothing).
#[gpui::test]
fn undo_still_restores_the_trashed_item_after_the_advance(cx: &mut TestAppContext) {
    let dir = flat_tree("undo");
    let aside = aside_dir("undo");
    let (window, files, _recorder) = sidebar_window(
        "undo",
        vec![dir.clone()],
        |files| files.set_trash_aside_for_test(aside.clone()),
        cx,
    );
    let b = dir.join("b.txt");

    window
        .update(cx, |_, _, cx| {
            files.update(cx, |files, cx| files.expand_for_test(dir.clone(), cx));
        })
        .unwrap();
    cx.run_until_parked();
    click_select(&window, &files, &b, cx);
    window
        .update(cx, |_, _, cx| {
            files.update(cx, |files, cx| files.trash(b.clone(), cx));
        })
        .unwrap();
    cx.run_until_parked();

    let id = cx.update(|cx| files.read(cx).undo_ids_for_test().last().copied().unwrap());
    window
        .update(cx, |_, _, cx| {
            files.update(cx, |files, cx| files.undo_by_id(id, cx));
        })
        .unwrap();
    cx.run_until_parked();
    assert!(b.exists(), "undo must restore the item on disk");
    assert!(
        listed(&files, cx).contains(&b),
        "undo must bring the row back into the listing"
    );
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&aside);
}

/// The doomed path can render in two bands (a favourite plus the workspace
/// tree). Clicking the *other* band's copy while the deletion runs is a
/// real choice: the advance must not clobber it with the neighbour.
#[gpui::test]
fn a_mid_flight_click_on_the_same_path_in_another_band_is_kept(cx: &mut TestAppContext) {
    let dir = flat_tree("band");
    let aside = aside_dir("band");
    let (window, files, _recorder) = sidebar_window(
        "band",
        vec![dir.clone()],
        |files| files.set_trash_aside_for_test(aside.clone()),
        cx,
    );
    let b = dir.join("b.txt");
    window
        .update(cx, |_, _, cx| {
            files.update(cx, |files, cx| {
                files.expand_for_test(dir.clone(), cx);
                // The favourite row gives b.txt a second, selectable copy.
                files.toggle_favorite(&b, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();

    // Select b.txt in the workspace tree, then delete it.
    click_select(&window, &files, &b, cx);
    let release = gated_trash(&window, &files, &b, cx);
    // While the deletion runs, the user clicks the favourite band's copy.
    window
        .update(cx, |_, _, cx| {
            files.update(cx, |files, cx| files.select(&b, RowSection::Favorite, cx));
        })
        .unwrap();
    release.try_send(()).unwrap();
    cx.run_until_parked();
    assert_eq!(
        selected(&files, cx),
        Some(b),
        "the mid-flight click on the favourite copy wins over the advance"
    );
}
