//! Registry-routed Copy Selection tests for the EPUB reading surface
//! (#394): the registry row exists only under the EPUB scope and only while
//! a chapter selection is live, ⌘C resolves under the reader's non-input
//! key context (a focused edit input keeps its own ⌘C), and copy dispatch
//! writes the selection in reading order — silently skipping the no-op.

use gpui::{AppContext, Entity, TestAppContext};
use gpui_component::Root;
use omni_core::{Session, Store};

use crate::command_registry::{
    CONTEXT_BINDINGS, KEY_CTX_EPUB, KEY_CTX_EPUB_NON_INPUT, palette_label,
};
use crate::commands::Command;
use crate::epub_dispatch_test::write_epub;
use crate::viewer_commands::{EpubCommand, ViewerCommand};
use crate::{Database, Preferences, Workspace};

type WorkspaceSlot = std::rc::Rc<std::cell::RefCell<Option<Entity<Workspace>>>>;

fn workspace_on_epub(cx: &mut TestAppContext) -> (gpui::WindowHandle<Root>, Entity<Workspace>) {
    // Per test thread: tests run in parallel and each rewrites its book.
    let dir = std::env::temp_dir().join(format!(
        "omni-epub-sel-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("book.epub");
    write_epub(&path);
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
        let workspace = cx.new(|cx| Workspace::new(1, Session::default(), vec![path], window, cx));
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
fn copy_selection_is_an_epub_scoped_registry_row_with_cmd_c_outside_inputs() {
    assert_eq!(
        palette_label(&Command::Viewer(ViewerCommand::Epub(
            EpubCommand::CopySelection
        ))),
        Some("Copy Selection")
    );
    assert_eq!(
        crate::command_registry::label_context(&Command::Viewer(ViewerCommand::Epub(
            EpubCommand::CopySelection
        ))),
        Some(KEY_CTX_EPUB)
    );
    assert!(
        CONTEXT_BINDINGS
            .iter()
            .any(|(key, command, context)| *key == "cmd-c"
                && *command == Command::Viewer(ViewerCommand::Epub(EpubCommand::CopySelection))
                && *context == KEY_CTX_EPUB_NON_INPUT)
    );

    // ⌘C resolves Copy Selection in the reader's non-input context; a
    // focused edit input (the generic "Input" context) keeps its own ⌘C —
    // the same guard as the PDF viewer's copy (#350).
    let mut keymap = gpui::Keymap::default();
    for &(key, command, ctx) in CONTEXT_BINDINGS {
        if ctx == KEY_CTX_EPUB_NON_INPUT {
            keymap.add_bindings([gpui::KeyBinding::new(
                key,
                crate::commands::Run { command },
                Some(ctx),
            )]);
        }
    }
    let epub_ctx = [gpui::KeyContext::parse(KEY_CTX_EPUB).expect("epub ctx")];
    let input_ctx = [
        gpui::KeyContext::parse(KEY_CTX_EPUB).expect("epub ctx"),
        gpui::KeyContext::parse("Input").expect("input ctx"),
    ];
    let stroke = [gpui::Keystroke::parse("cmd-c").expect("stroke")];
    let matched = keymap.bindings_for_input(&stroke, &epub_ctx).0;
    assert_eq!(
        matched
            .first()
            .and_then(|b| b.action().as_any().downcast_ref::<crate::commands::Run>())
            .map(|r| r.command),
        Some(Command::Viewer(ViewerCommand::Epub(
            EpubCommand::CopySelection
        ))),
        "cmd-c in EpubReader && !Input must resolve CopyEpubSelection"
    );
    assert!(
        keymap.bindings_for_input(&stroke, &input_ctx).0.is_empty(),
        "cmd-c inside a focused edit input must not trigger CopyEpubSelection"
    );
}

#[test]
fn copy_selection_applies_only_to_epub_viewer_tabs() {
    let tab = |resource| omni_core::Tab {
        resource,
        pinned: false,
        preview: false,
    };
    let book = tab(omni_core::Resource::Media {
        path: "/tmp/book.epub".into(),
        state: omni_core::MediaState::Epub {},
    });
    let paged = tab(omni_core::Resource::File("/tmp/notes.bin".into()));
    // The registry scope applies to the viewer's tabs; the live-selection
    // gate is layered on top by the palette and menu builders.
    for (tab, expected) in [(&book, true), (&paged, false)] {
        assert_eq!(
            crate::command_registry::command_applies(
                Some(tab),
                None,
                None,
                None,
                false,
                &[],
                &Command::Viewer(ViewerCommand::Epub(EpubCommand::CopySelection)),
                false
            ),
            expected
        );
    }
}

#[gpui::test]
fn copy_dispatch_without_a_selection_is_a_silent_noop(cx: &mut TestAppContext) {
    let (window, workspace) = workspace_on_epub(cx);
    cx.run_until_parked();

    // Chapter content loaded, no selection yet.
    let large = active_large(&workspace, cx).expect("large view");
    cx.update(|cx| {
        assert!(large.read(cx).reader().is_some(), "reading surface open");
        assert!(
            !large.read(cx).epub_selection_live(),
            "no selection after open"
        );
    });
    // ⌘C with no selection must be a clean no-op: no panic, no clipboard
    // write, no toast.
    run_in_window(
        &window,
        &workspace,
        cx,
        Command::Viewer(ViewerCommand::Epub(EpubCommand::CopySelection)),
    );
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(
            cx.read_from_clipboard().is_none(),
            "empty selection must not touch the clipboard"
        );
    });
}

#[gpui::test]
fn copy_selection_dispatch_writes_reading_order_text_and_palette_gates_on_selection(
    cx: &mut TestAppContext,
) {
    let (window, workspace) = workspace_on_epub(cx);
    cx.run_until_parked();

    let large = active_large(&workspace, cx).expect("large view");
    cx.update(|cx| {
        large.update(cx, |large, _| large.epub_selection_set_for_test());
    });

    // The row now exists in the palette (selection-gated gate) and the
    // copy writes the first chapter line in reading order.
    cx.update(|cx| {
        assert!(large.read(cx).epub_selection_live());
    });
    assert!(
        palette_rows(&window, &workspace, cx)
            .iter()
            .any(|(_, c)| *c == Command::Viewer(ViewerCommand::Epub(EpubCommand::CopySelection))),
        "Copy Selection row must appear while a selection exists"
    );
    run_in_window(
        &window,
        &workspace,
        cx,
        Command::Viewer(ViewerCommand::Epub(EpubCommand::CopySelection)),
    );
    cx.run_until_parked();
    cx.update(|cx| {
        let clipboard = cx
            .read_from_clipboard()
            .map(|item| item.text().unwrap_or_default())
            .unwrap_or_default();
        assert_eq!(
            clipboard, "First",
            "chapter line copied in reading order (chapter 1 heading)"
        );
    });

    // Clearing the selection (chapter switch) removes the row and makes
    // the copy a no-op again.
    run_in_window(
        &window,
        &workspace,
        cx,
        Command::Viewer(ViewerCommand::Epub(EpubCommand::NextChapter)),
    );
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(!large.read(cx).epub_selection_live());
    });
    assert!(
        !palette_rows(&window, &workspace, cx)
            .iter()
            .any(|(_, c)| *c == Command::Viewer(ViewerCommand::Epub(EpubCommand::CopySelection))),
        "Copy Selection row must disappear after a chapter switch"
    );
    // Overwrite the clipboard with a sentinel: the no-op copy must leave
    // it untouched.
    cx.update(|cx| {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("sentinel".to_owned()));
    });
    run_in_window(
        &window,
        &workspace,
        cx,
        Command::Viewer(ViewerCommand::Epub(EpubCommand::CopySelection)),
    );
    cx.run_until_parked();
    cx.update(|cx| {
        let clipboard = cx
            .read_from_clipboard()
            .map(|item| item.text().unwrap_or_default())
            .unwrap_or_default();
        assert_eq!(
            clipboard, "sentinel",
            "cleared selection must not touch the clipboard"
        );
    });
}
