//! Registry-routed export tests for the EPUB reading surface (#384):
//! Export Book as PDF lives in the shared command registry, applies only to
//! paged EPUB tabs, and dispatches through the same runner as chapter
//! navigation; the reading surface's export plan mirrors the resolved
//! chapter list, and the completion summary is a pure omni-core seam.

use gpui::{AppContext, Entity, TestAppContext};
use gpui_component::Root;
use omni_core::{Resource, Session, Store};
use std::path::PathBuf;

use crate::command_registry::{CONTEXT_BINDINGS, KEY_CTX_EPUB, palette_label};
use crate::commands::Command;
use crate::epub_dispatch_test::write_epub;
use crate::viewer_commands::{EpubCommand, ViewerCommand};
use crate::{Database, Preferences, Workspace};

type WorkspaceSlot = std::rc::Rc<std::cell::RefCell<Option<Entity<Workspace>>>>;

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

fn export_plan(
    workspace: &Entity<Workspace>,
    cx: &mut TestAppContext,
) -> Option<Vec<(String, String)>> {
    cx.update(|cx| {
        let tab = workspace.read(cx).state.current();
        workspace.read(cx).views.get(&tab).and_then(|view| {
            view.as_epub()
                .and_then(|large| large.read(cx).epub_export_plan())
        })
    })
}

#[test]
fn export_book_as_pdf_is_a_registry_row_with_epub_scope() {
    assert_eq!(
        palette_label(&Command::Viewer(ViewerCommand::Epub(
            EpubCommand::ExportPdf
        ))),
        Some("Export Book as PDF…")
    );
    // Keyboard route: one binding under the reader's own key context, so it
    // never shadows editor shortcuts.
    assert!(
        CONTEXT_BINDINGS
            .iter()
            .any(|(key, command, context)| *key == "cmd-shift-e"
                && *command == Command::Viewer(ViewerCommand::Epub(EpubCommand::ExportPdf))
                && *context == KEY_CTX_EPUB)
    );

    // Palette route: scope applies to EPUB viewer tabs only.
    let epub = std::env::temp_dir().join(format!(
        "omni-epub-export-scope-{}.epub",
        std::process::id()
    ));
    crate::epub_dispatch_test::write_epub(&epub);
    let text =
        std::env::temp_dir().join(format!("omni-epub-export-scope-{}.txt", std::process::id()));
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
    // The scope gate follows the tab's viewer kind.
    assert!(crate::command_registry::command_applies(
        epub_tab,
        None,
        None,
        None,
        false,
        &[],
        &Command::Viewer(ViewerCommand::Epub(EpubCommand::ExportPdf)),
        true
    ));
    assert!(!crate::command_registry::command_applies(
        text_tab,
        None,
        None,
        None,
        false,
        &[],
        &Command::Viewer(ViewerCommand::Epub(EpubCommand::ExportPdf)),
        false
    ));
}

#[gpui::test]
fn export_plan_mirrors_the_resolved_chapter_list(cx: &mut TestAppContext) {
    let (window, workspace) = workspace_on(cx, "epub-export", |path| write_epub(path));
    cx.run_until_parked();

    // Toolbar/keyboard/palette dispatch is a safe no-op in headless tests
    // (the save panel cannot open); routing is what these tests pin.
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.run(
                    Command::Viewer(ViewerCommand::Epub(EpubCommand::ExportPdf)),
                    window,
                    cx,
                );
            });
        })
        .unwrap();
    cx.run_until_parked();

    // The plan the export consumes: every readable chapter in reading
    // order, carrying its archive member path.
    assert_eq!(
        export_plan(&workspace, cx),
        Some(vec![
            ("Getting Started".to_owned(), "OEBPS/ch1.xhtml".to_owned()),
            ("Deep Dive".to_owned(), "OEBPS/ch2.xhtml".to_owned()),
        ])
    );
}

#[gpui::test]
fn export_command_is_a_noop_without_a_reader(cx: &mut TestAppContext) {
    // A plain text file opens a pager, not a reading surface; the scoped
    // command must refuse to run and expose no export plan.
    let dir = std::env::temp_dir().join(format!("omni-epub-export-noop-{}", std::process::id()));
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

    _window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.run(
                    Command::Viewer(ViewerCommand::Epub(EpubCommand::ExportPdf)),
                    window,
                    cx,
                );
            });
        })
        .unwrap();
    cx.run_until_parked();

    assert_eq!(export_plan(&workspace, cx), None);
}

#[gpui::test]
fn blank_chapter_book_dispatches_export_but_the_seam_refuses(cx: &mut TestAppContext) {
    // An EPUB whose spine has no readable chapters: the plan still carries
    // the (navigable) blank chapter, the command dispatches safely, and the
    // omni-core seam refuses with a clear error before any file is written
    // (pinned by `export_refuses_zero_readable_chapters` in omni-core and
    // the refusal summary below).
    let (window, workspace) = workspace_on(cx, "epub-export-empty", |path| {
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
        zip.start_file("OEBPS/content.opf", opts).unwrap();
        zip.write_all(
            br#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>Blank</dc:title>
    <dc:language>en</dc:language>
  </metadata>
  <manifest><item id="c1" href="ch1.xhtml" media-type="application/xhtml+xml"/></manifest>
  <spine><itemref idref="c1"/></spine>
</package>"#,
        )
        .unwrap();
        zip.start_file("OEBPS/ch1.xhtml", opts).unwrap();
        zip.write_all(b"<html xmlns='http://www.w3.org/1999/xhtml'><body></body></html>")
            .unwrap();
        zip.finish().unwrap();
    });
    cx.run_until_parked();

    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.run(
                    Command::Viewer(ViewerCommand::Epub(EpubCommand::ExportPdf)),
                    window,
                    cx,
                );
            });
        })
        .unwrap();
    cx.run_until_parked();
    // The blank chapter is navigable, so it stays in the plan; the refusal
    // itself happens inside the export seam.
    assert_eq!(
        export_plan(&workspace, cx),
        Some(vec![("ch1".to_owned(), "OEBPS/ch1.xhtml".to_owned())])
    );
    let err =
        omni_core::epub_pdf::export_epub_pdf(&[omni_core::epub_pdf::EpubChapter::new("ch1", "")])
            .unwrap_err();
    assert!(err.to_string().to_lowercase().contains("readable chapters"));
}

#[test]
fn export_summary_is_a_pure_omni_core_seam() {
    let export = omni_core::epub_pdf::export_epub_pdf(&[omni_core::epub_pdf::EpubChapter::new(
        "One", "body",
    )])
    .unwrap();
    assert_eq!(
        omni_core::epub_pdf::export_summary(&export),
        "Exported 1 page"
    );
    assert_eq!(
        omni_core::epub_pdf::export_summary(&omni_core::epub_pdf::EpubPdfExport {
            bytes: Vec::new(),
            page_count: 3,
            truncated: true,
            chapters_skipped: 2,
            replacements: 4,
        }),
        "Exported 3 pages · 2 chapters skipped · 4 characters replaced · stopped at the 1,000-page cap"
    );
}
