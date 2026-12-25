//! Registry-routed chapter navigation tests for the EPUB reading surface
//! (#383): Next/Previous Chapter live in the shared command registry, apply
//! only to EPUB viewer tabs, and dispatch through the workspace runner to
//! the reading surface's per-tab chapter state with clamped transitions.

use gpui::{AppContext, Entity, TestAppContext};
use gpui_component::Root;
use omni_core::{Resource, Session, Store};
use std::path::PathBuf;

use crate::command_registry::{CONTEXT_BINDINGS, KEY_CTX_EPUB, palette_label};
use crate::commands::Command;
use crate::viewer_commands::{EpubCommand, EpubExportScope, ViewerCommand};
use crate::{Database, Preferences, Workspace};

type WorkspaceSlot = std::rc::Rc<std::cell::RefCell<Option<Entity<Workspace>>>>;

/// Write a minimal nav-backed two-chapter EPUB (same shape as the omni-core
/// pager fixture, trimmed to what the reading surface needs).
pub(crate) fn write_epub(path: &std::path::Path) {
    use std::io::Write as _;
    use zip::{ZipWriter, write::SimpleFileOptions};
    let mut zip = ZipWriter::new(std::fs::File::create(path).unwrap());
    let opts = SimpleFileOptions::default();
    zip.start_file("mimetype", opts).unwrap();
    zip.write_all(b"application/epub+zip").unwrap();
    zip.start_file("META-INF/container.xml", opts).unwrap();
    zip.write_all(
        br#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#,
    )
    .unwrap();
    zip.start_file("OEBPS/ch1.xhtml", opts).unwrap();
    zip.write_all(
        b"<html xmlns='http://www.w3.org/1999/xhtml'><body><h1>First</h1><p>Chapter one body.</p></body></html>",
    )
    .unwrap();
    zip.start_file("OEBPS/ch2.xhtml", opts).unwrap();
    zip.write_all(
        b"<html xmlns='http://www.w3.org/1999/xhtml'><body><h1>Second</h1><p>Chapter two body.</p></body></html>",
    )
    .unwrap();
    zip.start_file("OEBPS/nav.xhtml", opts).unwrap();
    zip.write_all(
        br#"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops">
<body><nav epub:type="toc"><ol>
<li><a href="ch1.xhtml">Getting Started</a></li>
<li><a href="ch2.xhtml">Deep Dive</a></li>
</ol></nav></body></html>"#,
    )
    .unwrap();
    zip.start_file("OEBPS/content.opf", opts).unwrap();
    zip.write_all(
        br#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>Pocket Rust</dc:title>
    <dc:creator>Ada Lovelace</dc:creator>
    <dc:language>en</dc:language>
  </metadata>
  <manifest>
    <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
    <item id="c1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
    <item id="c2" href="ch2.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine>
    <itemref idref="c1"/>
    <itemref idref="c2"/>
  </spine>
</package>"#,
    )
    .unwrap();
    zip.finish().unwrap();
}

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

/// The active tab's reading-surface chapter position.
fn reader_current(workspace: &Entity<Workspace>, cx: &mut TestAppContext) -> Option<usize> {
    cx.update(|cx| {
        let tab = workspace.read(cx).state.current();
        workspace.read(cx).views.get(&tab).and_then(|view| {
            view.as_epub()
                .and_then(|large| large.read(cx).reader())
                .map(|reader| reader.current)
        })
    })
}

#[test]
fn chapter_commands_are_registry_rows_with_epub_scope() {
    assert_eq!(
        palette_label(&Command::Viewer(ViewerCommand::Epub(
            EpubCommand::NextChapter
        ))),
        Some("Next Chapter")
    );
    assert_eq!(
        palette_label(&Command::Viewer(ViewerCommand::Epub(
            EpubCommand::PreviousChapter
        ))),
        Some("Previous Chapter")
    );
    assert!(
        CONTEXT_BINDINGS
            .iter()
            .any(|(key, command, context)| *key == "right"
                && *command == Command::Viewer(ViewerCommand::Epub(EpubCommand::NextChapter))
                && *context == KEY_CTX_EPUB)
    );
    assert!(
        CONTEXT_BINDINGS
            .iter()
            .any(|(key, command, context)| *key == "left"
                && *command == Command::Viewer(ViewerCommand::Epub(EpubCommand::PreviousChapter))
                && *context == KEY_CTX_EPUB)
    );
}

#[test]
fn chapter_commands_apply_only_to_epub_viewer_tabs() {
    let book = omni_core::Tab {
        resource: Resource::Media {
            path: "/tmp/book.epub".into(),
            state: omni_core::MediaState::Epub {},
        },
        pinned: false,
        preview: false,
    };
    let paged = omni_core::Tab {
        resource: Resource::File("/tmp/notes.bin".into()),
        pinned: false,
        preview: false,
    };
    for command in [
        Command::Viewer(ViewerCommand::Epub(EpubCommand::PreviousChapter)),
        Command::Viewer(ViewerCommand::Epub(EpubCommand::NextChapter)),
    ] {
        for (tab, expected) in [(&book, true), (&paged, false)] {
            assert_eq!(
                crate::command_registry::command_applies(
                    Some(tab),
                    None,
                    None,
                    None,
                    false,
                    &[],
                    &command
                ),
                expected
            );
        }
    }
}

#[gpui::test]
fn next_and_previous_chapter_dispatch_move_the_reader_with_clamping(cx: &mut TestAppContext) {
    let (window, workspace) = workspace_on(cx, "epub-dispatch", |path| write_epub(path));
    cx.run_until_parked();

    // Opening the EPUB lands in the dedicated reading surface with the
    // resolved chapter list loaded at chapter 1.
    assert_eq!(reader_current(&workspace, cx), Some(0));

    run_in_window(
        &window,
        &workspace,
        cx,
        Command::Viewer(ViewerCommand::Epub(EpubCommand::NextChapter)),
    );
    cx.run_until_parked();
    assert_eq!(reader_current(&workspace, cx), Some(1));

    // Clamped at the end.
    run_in_window(
        &window,
        &workspace,
        cx,
        Command::Viewer(ViewerCommand::Epub(EpubCommand::NextChapter)),
    );
    cx.run_until_parked();
    assert_eq!(reader_current(&workspace, cx), Some(1));

    run_in_window(
        &window,
        &workspace,
        cx,
        Command::Viewer(ViewerCommand::Epub(EpubCommand::PreviousChapter)),
    );
    cx.run_until_parked();
    assert_eq!(reader_current(&workspace, cx), Some(0));

    // Clamped at the start.
    run_in_window(
        &window,
        &workspace,
        cx,
        Command::Viewer(ViewerCommand::Epub(EpubCommand::PreviousChapter)),
    );
    cx.run_until_parked();
    assert_eq!(reader_current(&workspace, cx), Some(0));
}

#[gpui::test]
fn chapter_commands_are_noops_without_a_reader(cx: &mut TestAppContext) {
    // A plain-text paged tab never materializes a reader; the registry-scoped
    // dispatch must be a clean no-op.
    let (window, workspace) = workspace_on(cx, "epub-dispatch-text", |path| {
        std::fs::write(path, b"plain notes").unwrap();
    });
    cx.run_until_parked();
    run_in_window(
        &window,
        &workspace,
        cx,
        Command::Viewer(ViewerCommand::Epub(EpubCommand::NextChapter)),
    );
    run_in_window(
        &window,
        &workspace,
        cx,
        Command::Viewer(ViewerCommand::Epub(EpubCommand::PreviousChapter)),
    );
    cx.run_until_parked();
    assert_eq!(reader_current(&workspace, cx), None);
}

#[gpui::test]
fn a_session_saved_with_a_paged_book_tab_reopens_in_the_epub_viewer(cx: &mut TestAppContext) {
    // Before #475 books persisted as `Resource::File`; restoring one must
    // land in the reading surface, not the paged fallback.
    let (window, workspace) = workspace_on(cx, "epub-dispatch-legacy", write_epub);
    cx.run_until_parked();
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                let tab = workspace.state.current();
                let Resource::Media { path, .. } = workspace.state.tabs()[&tab].resource.clone()
                else {
                    panic!("book opens as a viewer tab");
                };
                workspace.state.set_tab_resource(tab, Resource::File(path));
                workspace.views.remove(&tab);
                workspace.ensure_visible(window, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(reader_current(&workspace, cx), Some(0));
}

fn active_epub(
    workspace: &Entity<Workspace>,
    cx: &mut TestAppContext,
) -> Entity<crate::epub::EpubView> {
    cx.update(|cx| {
        let workspace = workspace.read(cx);
        workspace.views[&workspace.state.current()]
            .as_epub()
            .expect("book tab")
            .clone()
    })
}

#[gpui::test]
fn a_broken_book_takes_focus_and_returns_to_the_reader_once_readable(cx: &mut TestAppContext) {
    use gpui::Focusable as _;
    // A zip head classifies the file as a book, but nothing parses.
    let (window, workspace) = workspace_on(cx, "epub-dispatch-recover", |path| {
        std::fs::write(path, b"PK\x03\x04 not a package").unwrap();
    });
    cx.run_until_parked();
    // Session restore focuses the active tab while the book still loads.
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                let tab = workspace.state.current();
                workspace.views.remove(&tab);
                workspace.focus_current(window, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();
    let view = active_epub(&workspace, cx);
    assert_eq!(reader_current(&workspace, cx), None);
    let pager = cx.update(|cx| view.read(cx).fallback_view().cloned().expect("paged"));
    window
        .update(cx, |_, window, cx| {
            assert!(pager.focus_handle(cx).is_focused(window));
        })
        .unwrap();

    let path = cx.update(|cx| match view.read(cx).resource() {
        Resource::Media { path, .. } => path,
        _ => unreachable!(),
    });
    write_epub(&path);
    window
        .update(cx, |_, window, cx| {
            pager.update(cx, |pager, cx| pager.refresh_for_test(window, cx));
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(reader_current(&workspace, cx), Some(0));
    window
        .update(cx, |_, window, cx| {
            assert!(view.read(cx).fallback_view().is_none());
            assert!(view.focus_handle(cx).is_focused(window));
        })
        .unwrap();
}

#[gpui::test]
fn a_book_over_the_archive_cap_stays_in_the_paged_view(cx: &mut TestAppContext) {
    let (_window, workspace) = workspace_on(cx, "epub-dispatch-cap", |path| {
        // Sparse zeros ahead of a valid package: still a readable zip, but
        // past the pager's 128 MiB on-disk cap.
        use std::io::{Seek as _, SeekFrom, Write as _};
        write_epub(path);
        let book = std::fs::read(path).unwrap();
        let mut file = std::fs::File::create(path).unwrap();
        file.write_all(b"PK\x03\x04").unwrap();
        file.seek(SeekFrom::Start(129 << 20)).unwrap();
        file.write_all(&book).unwrap();
    });
    cx.run_until_parked();
    let view = active_epub(&workspace, cx);
    assert_eq!(reader_current(&workspace, cx), None);
    assert!(cx.update(|cx| view.read(cx).fallback_view().is_some()));
}

/// Palette, context menu and cheatsheet come from one table (#475): every
/// EPUB verb has exactly one palette row under the EPUB viewer scope, the
/// generated menu lists the same rows in the same order (Copy Selection
/// only with a live selection), and each label is on the cheatsheet.
#[test]
fn epub_palette_menu_and_cheatsheet_stay_in_parity() {
    use crate::command_registry::{CommandScope, PALETTE_COMMANDS};
    use crate::viewer_shell::ViewerMenuEntry;

    let all = [
        EpubCommand::PreviousChapter,
        EpubCommand::NextChapter,
        EpubCommand::CopySelection,
        EpubCommand::ExportPdf,
        EpubCommand::ExportRichPdf,
        EpubCommand::ExportText(EpubExportScope::Book),
        EpubCommand::ExportMarkdown(EpubExportScope::Book),
        EpubCommand::ExportText(EpubExportScope::Chapter),
        EpubCommand::ExportMarkdown(EpubExportScope::Chapter),
        EpubCommand::ToggleFocusedReading,
        EpubCommand::IncreaseFontSize,
        EpubCommand::DecreaseFontSize,
        EpubCommand::CycleFontFamily,
        EpubCommand::CycleAppearance,
    ];
    // Exhaustive: a new verb must join the list above.
    for verb in all {
        match verb {
            EpubCommand::PreviousChapter
            | EpubCommand::NextChapter
            | EpubCommand::CopySelection
            | EpubCommand::ExportPdf
            | EpubCommand::ExportRichPdf
            | EpubCommand::ExportText(_)
            | EpubCommand::ExportMarkdown(_)
            | EpubCommand::ToggleFocusedReading
            | EpubCommand::IncreaseFontSize
            | EpubCommand::DecreaseFontSize
            | EpubCommand::CycleFontFamily
            | EpubCommand::CycleAppearance => {}
        }
    }
    let palette: Vec<(&str, Command)> = PALETTE_COMMANDS
        .iter()
        .filter(|spec| spec.scope == CommandScope::Viewer(omni_core::ViewerKind::Epub))
        .map(|spec| (spec.label, spec.command))
        .collect();
    assert_eq!(palette.len(), all.len());
    for verb in all {
        let command = Command::Viewer(ViewerCommand::Epub(verb));
        assert_eq!(palette.iter().filter(|(_, c)| *c == command).count(), 1);
    }
    let menu = |has_selection| -> Vec<(String, Command)> {
        crate::epub::menu_entries(has_selection)
            .into_iter()
            .filter_map(|entry| match entry {
                ViewerMenuEntry::Row(row)
                    if matches!(row.command, Command::Viewer(ViewerCommand::Epub(_))) =>
                {
                    Some((row.label, row.command))
                }
                _ => None,
            })
            .collect()
    };
    let owned: Vec<(String, Command)> = palette
        .iter()
        .map(|&(label, command)| (label.to_owned(), command))
        .collect();
    assert_eq!(menu(true), owned);
    let without_copy: Vec<_> = owned
        .iter()
        .filter(|(_, c)| *c != Command::Viewer(ViewerCommand::Epub(EpubCommand::CopySelection)))
        .cloned()
        .collect();
    assert_eq!(menu(false), without_copy);

    let sheet = crate::shortcuts_sheet::build_cheatsheet(&Default::default());
    let viewers = sheet
        .iter()
        .find(|section| section.category == crate::shortcuts_sheet::ShortcutCategory::Viewers)
        .expect("viewers section");
    for (label, _) in palette {
        assert!(
            viewers.entries.iter().any(|entry| entry.action == label),
            "missing cheatsheet row for {label}"
        );
    }
}
