//! Windowed tests for the editor's external-change watch loop across the
//! Save As seam: the watcher must be armed for a path-less scratchpad,
//! follow the document onto its Save As path, detect an external write
//! there (the documented silent reload for a clean buffer), and abandon
//! the previous path after a Save As rename between two files.
//!
//! The poll loop uses real one-second timers, so each waited tick costs
//! wall-clock time; the tests poll with a deadline instead of counting
//! ticks to stay robust on slower machines.

use gpui::{AppContext, Entity, TestAppContext};
use omni_core::{Id, Store};
use std::path::PathBuf;
use std::time::Duration;

use crate::commands::Command;
use crate::{Database, Preferences, Workspace};

type WorkspaceSlot = std::rc::Rc<std::cell::RefCell<Option<Entity<Workspace>>>>;

fn take_workspace(slot: &WorkspaceSlot) -> Entity<Workspace> {
    slot.borrow().clone().expect("workspace captured")
}

fn workspace_window(
    cx: &mut TestAppContext,
    tag: &str,
    write_file: impl FnOnce(&std::path::Path),
) -> (
    gpui::WindowHandle<gpui_component::Root>,
    PathBuf,
    Entity<Workspace>,
) {
    let dir = std::env::temp_dir().join(format!("omni-watch-{}-{}", tag, std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(tag);
    write_file(&path);
    let path = path.canonicalize().unwrap();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        let db = Store::open(std::path::Path::new(":memory:")).unwrap();
        cx.set_global(Database(db));
        crate::commands::install(cx);
    });
    let slot: WorkspaceSlot = Default::default();
    let slot_for_window = slot.clone();
    let window = cx.add_window(|window, cx| {
        let workspace = cx.new(|cx| {
            Workspace::new(
                1,
                omni_core::Session::default(),
                vec![path.clone()],
                window,
                cx,
            )
        });
        *slot_for_window.borrow_mut() = Some(workspace.clone());
        gpui_component::Root::new(workspace, window, cx)
    });
    cx.run_until_parked();
    let workspace = take_workspace(&slot);
    (window, path, workspace)
}

/// Run a command through the workspace's unified runner inside the window.
fn run(
    cx: &mut TestAppContext,
    window: &gpui::WindowHandle<gpui_component::Root>,
    workspace: &Entity<Workspace>,
    command: Command,
) {
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| workspace.run(command, window, cx));
        })
        .unwrap();
    cx.run_until_parked();
}

/// Construct the active tab's view through the same seam rendering uses
/// (`ensure_visible`), which is where a fresh buffer arms the watch loop.
fn build_active_view(
    window: &gpui::WindowHandle<gpui_component::Root>,
    workspace: &Entity<Workspace>,
    cx: &mut TestAppContext,
) {
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| workspace.ensure_visible(window, cx));
        })
        .unwrap();
    cx.run_until_parked();
}

fn current_editor_doc(workspace: &Entity<Workspace>, cx: &mut TestAppContext) -> Id {
    cx.update(|cx| {
        let ws = workspace.read(cx);
        let tab = ws.state.current();
        match &ws.state.tab(tab).unwrap().resource {
            omni_core::Resource::Editor(doc) => *doc,
            other => panic!("expected an editor tab, got {other:?}"),
        }
    })
}

fn buffer_text(workspace: &Entity<Workspace>, doc: Id, cx: &mut TestAppContext) -> Option<String> {
    cx.update(|cx| workspace.read(cx).buffers.text(doc).map(str::to_owned))
}

/// Let the roughly-one-second poll loop run up to `max_ticks` wall-clock
/// ticks, draining all spawned completions after each, until the document's
/// buffer text equals `expected`. Timers are real (`gpui::Timer` is smol's),
/// so this costs about a second per tick.
fn wait_for_text(
    cx: &mut TestAppContext,
    workspace: &Entity<Workspace>,
    doc: Id,
    expected: &str,
    max_ticks: usize,
) -> bool {
    for _ in 0..max_ticks {
        std::thread::sleep(Duration::from_millis(1100));
        cx.executor().advance_clock(Duration::from_millis(1100));
        cx.run_until_parked();
        if buffer_text(workspace, doc, cx).as_deref() == Some(expected) {
            return true;
        }
    }
    buffer_text(workspace, doc, cx).as_deref() == Some(expected)
}

/// Commit a Save As result exactly as `write_editor`'s success path does:
/// the buffer baseline moves to the written text and the document records
/// the new path (`state.mark_doc_saved`).
fn commit_save_as(
    workspace: &Entity<Workspace>,
    doc: Id,
    path: &std::path::Path,
    cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        workspace.update(cx, |ws, _cx| {
            ws.buffers.mark_saved(doc);
            ws.state.mark_doc_saved(doc, path.to_path_buf());
        });
    });
}

#[gpui::test]
fn scratchpad_watch_follows_save_as_and_detects_external_write(cx: &mut TestAppContext) {
    let (window, seed, workspace) = workspace_window(cx, "seed.txt", |p| {
        std::fs::write(p, "seed").unwrap();
    });
    run(cx, &window, &workspace, Command::NewTab);
    let doc = current_editor_doc(&workspace, cx);
    // Constructing the scratchpad's view must arm its watch loop even
    // though the document has no path yet.
    build_active_view(&window, &workspace, cx);
    assert!(
        cx.update(|cx| workspace.read(cx).buffers.contains(doc)),
        "scratchpad has a live buffer"
    );
    assert_eq!(buffer_text(&workspace, doc, cx).as_deref(), Some(""));

    // Save As transitions the path-less document onto a real path.
    let target = seed.parent().unwrap().join("saved-scratch.txt");
    std::fs::write(&target, "").unwrap();
    commit_save_as(&workspace, doc, &target, cx);

    // An external write to that new path must surface in the buffer (a
    // clean buffer silently reloads per the documented behavior).
    std::fs::write(&target, "external scratch edit").unwrap();
    assert!(
        wait_for_text(cx, &workspace, doc, "external scratch edit", 6),
        "external write after Save As must reach the scratchpad buffer"
    );
}

#[gpui::test]
fn save_as_rename_switches_detection_and_stops_watching_old_path(cx: &mut TestAppContext) {
    let (_window, path_a, workspace) = workspace_window(cx, "watch_a.txt", |p| {
        std::fs::write(p, "one").unwrap();
    });
    // Workspace::new constructs the active editor view, which arms the
    // watch on the opened path.
    let doc = current_editor_doc(&workspace, cx);
    assert_eq!(buffer_text(&workspace, doc, cx).as_deref(), Some("one"));

    // Save As renames the document from watch_a.txt to watch_b.txt.
    let dir = path_a.parent().unwrap().to_path_buf();
    let path_b = dir.join("watch_b.txt");
    std::fs::write(&path_b, "one").unwrap();
    commit_save_as(&workspace, doc, &path_b, cx);

    // Detection follows the document onto the new path.
    std::fs::write(&path_b, "two on b").unwrap();
    assert!(
        wait_for_text(cx, &workspace, doc, "two on b", 6),
        "external write to the Save As target must be detected"
    );

    // The old path is no longer watched: writing to it leaves the buffer
    // alone across a couple of full poll ticks.
    std::fs::write(&path_a, "three on a").unwrap();
    wait_for_text(cx, &workspace, doc, "two on b", 2);
    assert_eq!(
        buffer_text(&workspace, doc, cx).as_deref(),
        Some("two on b"),
        "the pre-Save-As path must not be watched anymore"
    );
}
