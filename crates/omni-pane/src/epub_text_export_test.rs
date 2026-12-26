//! Registry-routed text/Markdown export tests for the EPUB reading surface
//! (#398): the four Export Book/Chapter as Text/Markdown rows live in the
//! shared command registry, apply only to EPUB viewer tabs through the
//! reader gate, carry no default keybindings, appear in the Shortcuts
//! cheatsheet, and dispatch through the same runner as the PDF export.

use gpui::{Entity, TestAppContext};
use gpui_component::Root;
use std::path::PathBuf;

use crate::Workspace;
use crate::command_registry::{CONTEXT_BINDINGS, KEY_CTX_EPUB, palette_label};
use crate::commands::Command;
use crate::viewer_commands::EpubExportScope;
use crate::viewer_commands::{EpubCommand, ViewerCommand};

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

    let (window, workspace) = crate::accessibility_tree::open_workspace(vec![path.clone()], cx);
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
