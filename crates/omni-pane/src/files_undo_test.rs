//! Windowed integration tests for Trash/Undo durability: an undo by pill id
//! must refresh the listing caches like the same forward operation does, and
//! must retire older undo entries naming the restored path so a later
//! `undo.last()` dispatch (⌘Z, row-menu Undo) can never replay them against
//! the restored file.
//!
//! Seam: the real `Files` view on a real window over temporary on-disk
//! trees. Every scenario uses plain moves — never `trashItemAtURL` — so the
//! real `~/.Trash` is never touched; the trash inverse (a move from the
//! trash item back to the origin) has identical undo plumbing.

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
        "omni-undo-window-{}-{tag}-{:?}",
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
        "omni-undo-state-{}-{:?}.json",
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

fn undo_last_by_id(
    window: &gpui::WindowHandle<Root>,
    files: &Entity<files::Files>,
    cx: &mut TestAppContext,
) {
    let id = cx.update(|cx| files.read(cx).undo_ids_for_test().last().copied().unwrap());
    window
        .update(cx, |_, _, cx| {
            files.update(cx, |files, cx| files.undo_by_id(id, cx));
        })
        .unwrap();
    cx.run_until_parked();
}

/// The UAT regression: pill Undo restored the item on disk but the listing
/// kept serving the stale cached rows (the trash-time refresh had
/// repopulated the cache entry, and `Undo::checked()` runs the inverse as a
/// `Batch`, whose effects arm invalidated nothing). The restored directory
/// must invalidate and re-read like the same forward operation does.
#[gpui::test]
fn undo_by_id_refreshes_the_listing_after_restore(cx: &mut TestAppContext) {
    let dir = temp_tree("refresh");
    let (window, files) = files_window(vec![], Some(dir.clone()), cx);
    let a = dir.join("a.txt");
    let sub = dir.join("sub");

    // The forward move lands and the listing refreshes to match.
    window
        .update(cx, |_, w, cx| {
            files.update(cx, |files, cx| {
                files.select_paths_for_test(&[a.clone()]);
                files.run_verb(crate::commands::Command::CutFiles, a.clone(), w, cx);
            });
        })
        .unwrap();
    window
        .update(cx, |_, w, cx| {
            files.update(cx, |files, cx| {
                files.run_verb(crate::commands::Command::PasteFiles, sub.clone(), w, cx)
            });
        })
        .unwrap();
    cx.run_until_parked();
    assert!(!a.exists() && sub.join("a.txt").exists());
    let rows = cx.update(|cx| files.read(cx).rows_for_test());
    assert!(
        !rows.contains(&a),
        "listing must drop the moved row after the forward op"
    );

    // Undo by pill id restores the item; the listing must follow.
    undo_last_by_id(&window, &files, cx);
    assert!(a.exists(), "undo must restore the item on disk");
    let rows = cx.update(|cx| files.read(cx).rows_for_test());
    assert!(
        rows.contains(&a),
        "undo must invalidate the listing cache so the restored row appears, got {rows:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The durability regression: undoing a Trash re-created a subject an older
/// undo entry still named (a create's inverse is a Trash of the same path).
/// Pruning after the restore must retire that entry so a later ⌘Z — which
/// undoes `undo.last()`, blindly — cannot move the restored file again.
#[gpui::test]
fn undo_by_id_prunes_stale_entries_so_a_later_undo_cannot_move_the_restored_file(
    cx: &mut TestAppContext,
) {
    let dir = temp_tree("prune");
    let (window, files) = files_window(vec![], Some(dir.clone()), cx);
    let beta = dir.join("beta.txt");
    std::fs::write(&beta, b"beta").unwrap();
    let sideline = dir.join(".sideline-e1");
    let removed = dir.join(".removed-beta");

    // Older entry: its inverse removes beta again (move-shaped so no real
    // Trash is involved; pruning is path-set based and identical).
    window
        .update(cx, |_, _, cx| {
            files.update(cx, |files, _cx| {
                files.push_undo_move_entry_for_test(beta.clone(), sideline.clone());
            });
        })
        .unwrap();

    // The "trashed" state: beta sits aside, and the pill's entry restores it.
    std::fs::rename(&beta, &removed).unwrap();
    window
        .update(cx, |_, _, cx| {
            files.update(cx, |files, _cx| {
                files.push_undo_move_entry_for_test(removed.clone(), beta.clone());
            });
        })
        .unwrap();

    // Pill Undo restores the file…
    undo_last_by_id(&window, &files, cx);
    assert!(beta.exists() && !removed.exists());
    let ids = cx.update(|cx| files.read(cx).undo_ids_for_test());
    assert!(
        ids.is_empty(),
        "the consumed entry and every entry naming the restored path must be gone"
    );

    // …and a later undo.last() dispatch (⌘Z / row-menu Undo) must not move
    // the restored file again.
    window
        .update(cx, |_, w, cx| {
            files.update(cx, |files, cx| {
                files.command_for_test(Command::Undo, dir.clone(), w, cx)
            });
        })
        .unwrap();
    cx.run_until_parked();
    assert!(
        beta.exists(),
        "a stale entry replayed after the undo moved the restored file"
    );
    assert!(!sideline.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A pill Undo is a no-op once its entry is consumed, and the sequencer
/// keeps an operation task dispatched before the undo from re-trashing the
/// restored path — the pure sequencer contract exercised through the real
/// Files surface: undo accepted after the forward op completed, no second
/// execution.
#[gpui::test]
fn undo_by_id_twice_is_inert_and_consumed_entry_does_not_return(cx: &mut TestAppContext) {
    let dir = temp_tree("twice");
    let (window, files) = files_window(vec![], Some(dir.clone()), cx);
    let a = dir.join("a.txt");
    let sub = dir.join("sub");

    window
        .update(cx, |_, w, cx| {
            files.update(cx, |files, cx| {
                files.select_paths_for_test(&[a.clone()]);
                files.run_verb(crate::commands::Command::CutFiles, a.clone(), w, cx);
            });
        })
        .unwrap();
    window
        .update(cx, |_, w, cx| {
            files.update(cx, |files, cx| {
                files.run_verb(crate::commands::Command::PasteFiles, sub.clone(), w, cx)
            });
        })
        .unwrap();
    cx.run_until_parked();

    undo_last_by_id(&window, &files, cx);
    assert!(a.exists());
    let ids = cx.update(|cx| files.read(cx).undo_ids_for_test());
    assert!(ids.is_empty());

    // A second pill click with a stale id: the entry is gone, so nothing
    // runs and nothing moves.
    window
        .update(cx, |_, _, cx| {
            files.update(cx, |files, cx| files.undo_by_id(u64::MAX, cx));
        })
        .unwrap();
    cx.run_until_parked();
    assert!(a.exists(), "restore state must not change");
    assert!(!sub.join("a.txt").exists());
    assert_eq!(std::fs::read(&a).unwrap(), b"a");
    let _ = std::fs::remove_dir_all(&dir);
}
