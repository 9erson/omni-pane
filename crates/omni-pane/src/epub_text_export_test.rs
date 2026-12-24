//! Registry-routed text/Markdown export tests for the EPUB reading surface
//! (#398): the four Export Book/Chapter as Text/Markdown rows live in the
//! shared command registry, apply only to paged EPUB tabs through the live
//! reader gate, carry no default keybindings, appear in the Shortcuts
//! cheatsheet, and dispatch through the same runner as the PDF export.

use gpui::{AppContext, Entity, TestAppContext};
use gpui_component::Root;
use omni_core::{Resource, Session, Store};
use std::path::PathBuf;

use crate::command_registry::{CONTEXT_BINDINGS, KEY_CTX_EPUB, palette_label};
use crate::commands::Command;
use crate::epub_dispatch_test::write_epub;
use crate::viewer_commands::EpubExportScope;
use crate::viewer_commands::{EpubCommand, ViewerCommand};
use crate::{Database, Preferences, Workspace};

type WorkspaceSlot = std::rc::Rc<std::cell::RefCell<Option<Entity<Workspace>>>>;

const EXPORT_ROWS: [(Command, &str); 4] = [
    (
        Command::Viewer(ViewerCommand::Epub(EpubCommand::ExportText(
            EpubExportScope::Book,
        ))),
        "Export Book as Text…",
    ),
    (
        Command::Viewer(ViewerCommand::Epub(EpubCommand::ExportMarkdown(
            EpubExportScope::Book,
        ))),
        "Export Book as Markdown…",
    ),
    (
        Command::Viewer(ViewerCommand::Epub(EpubCommand::ExportText(
            EpubExportScope::Chapter,
        ))),
        "Export Chapter as Text…",
    ),
    (
        Command::Viewer(ViewerCommand::Epub(EpubCommand::ExportMarkdown(
            EpubExportScope::Chapter,
        ))),
        "Export Chapter as Markdown…",
    ),
];

fn workspace_on(
    cx: &mut TestAppContext,
    tag: &str,
    write_file: impl FnOnce(&std::path::Path),
) -> (gpui::WindowHandle<Root>, Entity<Workspace>) {
    let dir = std::env::temp_dir().join(format!("omni-{}-{}", tag, std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("book.epub");
    write_file(&path);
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

#[test]
fn the_four_export_rows_are_registry_rows_with_epub_scope() {
    for (command, label) in EXPORT_ROWS {
        assert_eq!(palette_label(&command), Some(label), "label for {label}");
    }

    // No default keybindings: the rows ride the reader's key context for
    // label resolution only, so no existing shortcut is shadowed.
    for (command, label) in EXPORT_ROWS {
        assert!(
            !CONTEXT_BINDINGS
                .iter()
                .any(|(_, bound, _)| bound == &command),
            "unexpected default binding for {label}"
        );
    }

    // Palette route: scope applies to EPUB viewer tabs only.
    let epub = std::env::temp_dir().join(format!(
        "omni-epub-text-export-scope-{}.epub",
        std::process::id()
    ));
    crate::epub_dispatch_test::write_epub(&epub);
    let text = std::env::temp_dir().join(format!(
        "omni-epub-text-export-scope-{}.txt",
        std::process::id()
    ));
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
    for (command, label) in EXPORT_ROWS {
        assert!(
            crate::command_registry::command_applies(
                epub_tab,
                None,
                None,
                None,
                false,
                &[],
                &command,
                true
            ),
            "{label} must apply on a book tab"
        );
        assert!(
            !crate::command_registry::command_applies(
                text_tab,
                None,
                None,
                None,
                false,
                &[],
                &command,
                false
            ),
            "{label} must not apply on a paged tab"
        );
    }
}

#[test]
fn cheatsheet_lists_the_four_exports_without_default_keys() {
    let sheet = crate::shortcuts_sheet::build_cheatsheet(&Default::default());
    let viewers = sheet
        .iter()
        .find(|section| section.category == crate::shortcuts_sheet::ShortcutCategory::Viewers)
        .expect("viewers section");
    for (_, label) in EXPORT_ROWS {
        let entry = viewers
            .entries
            .iter()
            .find(|entry| entry.action == label)
            .unwrap_or_else(|| panic!("missing cheatsheet row for {label}"));
        assert!(
            entry.raw_keys.is_empty(),
            "{label} must carry no default keys"
        );
    }
}

#[test]
fn label_context_keeps_the_rows_under_the_reader_key_context() {
    // Labels resolve under the reader's own key context so a future
    // binding (Settings override) never leaks into other surfaces.
    for (command, _) in EXPORT_ROWS {
        assert_eq!(
            crate::command_registry::label_context(&command),
            Some(KEY_CTX_EPUB)
        );
    }
}

#[gpui::test]
fn chapter_export_dispatch_routes_through_the_live_reader(cx: &mut TestAppContext) {
    let (window, workspace) = workspace_on(cx, "epub-text-export", |path| write_epub(path));
    cx.run_until_parked();

    // Toolbar/keyboard/palette dispatch is a safe no-op in headless tests
    // (the save panel cannot open); routing is what these tests pin.
    for (command, _) in EXPORT_ROWS {
        window
            .update(cx, |_, window, cx| {
                workspace.update(cx, |workspace, cx| {
                    workspace.run(command, window, cx);
                });
            })
            .unwrap();
        cx.run_until_parked();
    }

    // The plan the chapter-scoped export consumes: every chapter in reading
    // order with its archive member, and the current selection index.
    let (plan, current) = cx.update(|cx| {
        let tab = workspace.read(cx).state.current();
        workspace
            .read(cx)
            .views
            .get(&tab)
            .and_then(|view| {
                view.as_epub().map(|large| {
                    let large = large.read(cx);
                    (
                        large.epub_export_plan(),
                        large.reader().map(|reader| reader.current),
                    )
                })
            })
            .unwrap()
    });
    assert_eq!(
        plan,
        Some(vec![
            ("Getting Started".to_owned(), "OEBPS/ch1.xhtml".to_owned()),
            ("Deep Dive".to_owned(), "OEBPS/ch2.xhtml".to_owned()),
        ])
    );
    assert_eq!(current, Some(0));
}

#[gpui::test]
fn export_commands_are_a_noop_without_a_reader(cx: &mut TestAppContext) {
    // A plain text file opens a pager, not a reading surface; the scoped
    // commands must refuse to run and expose no export plan.
    let dir = std::env::temp_dir().join(format!("omni-epub-text-noop-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("notes.txt");
    std::fs::write(&path, b"plain notes").unwrap();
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
    let _window = cx.add_window(|window, cx| {
        let workspace =
            cx.new(|cx| Workspace::new(1, Session::default(), vec![path.clone()], window, cx));
        *slot_for_window.borrow_mut() = Some(workspace.clone());
        Root::new(workspace, window, cx)
    });
    cx.run_until_parked();
    let workspace = slot.borrow().clone().unwrap();

    for (command, _) in EXPORT_ROWS {
        _window
            .update(cx, |_, window, cx| {
                workspace.update(cx, |workspace, cx| {
                    workspace.run(command, window, cx);
                });
            })
            .unwrap();
        cx.run_until_parked();
    }

    let plan = cx.update(|cx| {
        let tab = workspace.read(cx).state.current();
        workspace.read(cx).views.get(&tab).and_then(|view| {
            view.as_epub()
                .and_then(|large| large.read(cx).epub_export_plan())
        })
    });
    assert_eq!(plan, None);
}
