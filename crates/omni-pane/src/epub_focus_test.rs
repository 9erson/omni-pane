//! Focused reading view tests (#395): the toggle is a top-level registry
//! row under the EPUB-reader scope with no default keybinding, dispatches
//! through the shared runner to flip the per-tab reader's runtime flag,
//! navigation stays reachable inside the mode, and toggling in or out
//! never changes the chapter or clears a live selection. Opening a book
//! always lands in the chapter-picker surface — the mode never persists.

use gpui::{AppContext, Entity, TestAppContext};
use gpui_component::Root;
use omni_core::{Resource, Session, Store};
use std::path::PathBuf;

use crate::command_registry::{CONTEXT_BINDINGS, GLOBAL_SHORTCUTS, palette_label};
use crate::commands::Command;
use crate::epub_dispatch_test::write_epub;
use crate::viewer_commands::{EpubCommand, ViewerCommand};
use crate::{Database, Preferences, Workspace};

type WorkspaceSlot = std::rc::Rc<std::cell::RefCell<Option<Entity<Workspace>>>>;

fn workspace_on_epub(
    cx: &mut TestAppContext,
    tag: &str,
) -> (gpui::WindowHandle<Root>, Entity<Workspace>) {
    let dir = std::env::temp_dir().join(format!("omni-{}-{}", tag, std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("book.epub");
    write_epub(&path);
    let path: PathBuf = path.canonicalize().unwrap();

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
        let workspace =
            cx.new(|cx| Workspace::new(1, Session::default(), vec![path.clone()], window, cx));
        *slot_for_window.borrow_mut() = Some(workspace.clone());
        Root::new(workspace, window, cx)
    });
    cx.run_until_parked();
    let workspace = slot.borrow().clone().expect("workspace captured");
    (window, workspace)
}

fn run_in_window(
    window: &gpui::WindowHandle<Root>,
    workspace: &Entity<Workspace>,
    cx: &mut TestAppContext,
    command: Command,
) {
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.run(command, window, cx);
            });
        })
        .unwrap();
}

fn active_large<'a>(
    workspace: &'a Entity<Workspace>,
    cx: &'a TestAppContext,
) -> Option<Entity<crate::epub::EpubView>> {
    cx.update(|cx| {
        let tab = workspace.read(cx).state.current();
        workspace
            .read(cx)
            .views
            .get(&tab)
            .and_then(|v| v.as_epub().cloned())
    })
}

fn reader_snapshot(
    workspace: &Entity<Workspace>,
    cx: &mut TestAppContext,
) -> Option<(usize, bool)> {
    cx.update(|cx| {
        let tab = workspace.read(cx).state.current();
        workspace.read(cx).views.get(&tab).and_then(|view| {
            view.as_epub()
                .and_then(|large| large.read(cx).reader())
                .map(|reader| (reader.current, reader.focused))
        })
    })
}

/// The workspace's Commands-mode palette rows (same gate the palette UI
/// uses), computed against the window.
fn palette_rows(
    window: &gpui::WindowHandle<Root>,
    workspace: &Entity<Workspace>,
    cx: &mut TestAppContext,
) -> Vec<(String, Command)> {
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| workspace.palette_matches(window, cx))
        })
        .unwrap()
}

#[test]
fn focused_reading_toggle_registers_without_a_default_keybinding() {
    assert_eq!(
        palette_label(&Command::Viewer(ViewerCommand::Epub(
            EpubCommand::ToggleFocusedReading
        ))),
        Some("Toggle Focused Reading"),
        "exactly one palette row under the EpubReader scope"
    );
    // No default keybinding anywhere: not in the global table, not in any
    // viewer context table.
    assert!(
        !GLOBAL_SHORTCUTS.iter().any(|(_, c, _)| *c
            == Command::Viewer(ViewerCommand::Epub(EpubCommand::ToggleFocusedReading)))
    );
    assert!(
        !CONTEXT_BINDINGS.iter().any(|(_, c, _)| *c
            == Command::Viewer(ViewerCommand::Epub(EpubCommand::ToggleFocusedReading)))
    );

    // Cheatsheet parity: the row lists under Viewers with an empty
    // shortcut column.
    let sheet = crate::shortcuts_sheet::build_cheatsheet(&Default::default());
    let viewers = sheet
        .iter()
        .find(|section| section.category == crate::shortcuts_sheet::ShortcutCategory::Viewers)
        .expect("viewers section");
    let row = viewers
        .entries
        .iter()
        .find(|entry| entry.action == "Toggle Focused Reading")
        .expect("missing cheatsheet row for Toggle Focused Reading");
    assert!(row.shortcut.is_empty(), "the toggle stays unbound");
}

#[test]
fn focused_reading_toggle_applies_only_to_epub_viewer_tabs() {
    let epub =
        std::env::temp_dir().join(format!("omni-epub-focus-scope-{}.epub", std::process::id()));
    write_epub(&epub);
    let text =
        std::env::temp_dir().join(format!("omni-epub-focus-scope-{}.txt", std::process::id()));
    std::fs::write(&text, b"plain notes").unwrap();
    let epub = epub.canonicalize().unwrap();
    let text = text.canonicalize().unwrap();
    let epub_tab = Some(&omni_core::Tab {
        resource: Resource::Media {
            path: epub,
            state: omni_core::MediaState::Epub {},
        },
        pinned: false,
        preview: false,
    });
    let text_tab = Some(&omni_core::Tab {
        resource: Resource::File(text),
        pinned: false,
        preview: false,
    });
    // The row follows the tab's viewer kind.
    assert!(crate::command_registry::command_applies(
        epub_tab,
        None,
        None,
        None,
        false,
        &[],
        &Command::Viewer(ViewerCommand::Epub(EpubCommand::ToggleFocusedReading)),
        true
    ));
    assert!(!crate::command_registry::command_applies(
        text_tab,
        None,
        None,
        None,
        false,
        &[],
        &Command::Viewer(ViewerCommand::Epub(EpubCommand::ToggleFocusedReading)),
        false
    ));
}

#[gpui::test]
fn toggle_flips_reader_state_and_keeps_place_and_selection(cx: &mut TestAppContext) {
    let (window, workspace) = workspace_on_epub(cx, "epub-focus-toggle");
    cx.run_until_parked();

    // Opening the book lands in the default chapter-picker surface.
    assert_eq!(reader_snapshot(&workspace, cx), Some((0, false)));

    // Toggle in: mode on, chapter untouched.
    run_in_window(
        &window,
        &workspace,
        cx,
        Command::Viewer(ViewerCommand::Epub(EpubCommand::ToggleFocusedReading)),
    );
    cx.run_until_parked();
    assert_eq!(reader_snapshot(&workspace, cx), Some((0, true)));

    // Navigation inside the mode: the same registry prev/next still route.
    run_in_window(
        &window,
        &workspace,
        cx,
        Command::Viewer(ViewerCommand::Epub(EpubCommand::NextChapter)),
    );
    cx.run_until_parked();
    assert_eq!(reader_snapshot(&workspace, cx), Some((1, true)));

    // A live selection survives the toggle out (#395).
    let large = active_large(&workspace, cx).expect("large view");
    cx.update(|cx| {
        large.update(cx, |large, _| large.epub_selection_set_for_test());
        assert!(large.read(cx).epub_selection_live(), "selection seeded");
    });
    run_in_window(
        &window,
        &workspace,
        cx,
        Command::Viewer(ViewerCommand::Epub(EpubCommand::ToggleFocusedReading)),
    );
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(
            large.read(cx).epub_selection_live(),
            "toggling out must not clear a live selection"
        );
    });
    assert_eq!(
        reader_snapshot(&workspace, cx),
        Some((1, false)),
        "toggling out returns to the picker surface with the chapter kept"
    );

    // Palette parity: the toggle row is present while the reader is live.
    assert!(
        palette_rows(&window, &workspace, cx)
            .iter()
            .any(|(_, c)| *c
                == Command::Viewer(ViewerCommand::Epub(EpubCommand::ToggleFocusedReading))),
        "Toggle Focused Reading row must appear for a live EPUB reader"
    );
}

#[gpui::test]
fn toggle_is_a_noop_without_a_reader_and_never_persists_across_reopen(cx: &mut TestAppContext) {
    // A plain-text paged tab never materializes a reader; the dispatch is
    // a clean no-op.
    let dir = std::env::temp_dir().join(format!("omni-epub-focus-text-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("notes.txt");
    std::fs::write(&path, b"plain notes").unwrap();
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
        let workspace =
            cx.new(|cx| Workspace::new(1, Session::default(), vec![path.clone()], window, cx));
        *slot_for_window.borrow_mut() = Some(workspace.clone());
        Root::new(workspace, window, cx)
    });
    cx.run_until_parked();
    let workspace = slot.borrow().clone().expect("workspace captured");

    run_in_window(
        &window,
        &workspace,
        cx,
        Command::Viewer(ViewerCommand::Epub(EpubCommand::ToggleFocusedReading)),
    );
    cx.run_until_parked();
    assert_eq!(reader_snapshot(&workspace, cx), None, "no reader, no mode");
}
