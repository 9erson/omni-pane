//! Windowed tests for document editing (#469): the real `Workspace` driven
//! through registry commands and dispatched keystrokes on DOCX and ODT tabs.

use gpui::{AppContext, Entity, TestAppContext};
use omni_core::Store;
use omni_core::document_text::{Block, Document, ListKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::commands::Command;
use crate::docx::DocxView;
use crate::tab_view::TabView;
use crate::toolbar::test_support::ToolbarExt as _;
use crate::viewer_commands::{DocCommand, ViewerCommand};
use crate::{Database, Preferences, Workspace};

type RootHandle = gpui::WindowHandle<gpui_component::Root>;

struct Fixture {
    window: RootHandle,
    workspace: Entity<Workspace>,
    path: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.path.parent().unwrap());
    }
}

const FORMATS: [&str; 3] = ["docx", "odt", "rtf"];

/// A document with one body paragraph per text.
pub(crate) fn write_document(path: &Path, paragraphs: &[&str]) {
    match path.extension().unwrap().to_str().unwrap() {
        "odt" => {
            let body: String = paragraphs
                .iter()
                .map(|text| format!("<text:p>{text}</text:p>"))
                .collect();
            crate::odt_edit::tests::build_odt(path, &body);
        }
        "rtf" => {
            use omni_core::document_text::{Paragraph as SharedParagraph, Run};
            let model = Document {
                blocks: paragraphs
                    .iter()
                    .map(|text| {
                        Block::Paragraph(SharedParagraph {
                            runs: vec![Run::plain(*text)],
                            list: None,
                            source: Default::default(),
                        })
                    })
                    .collect(),
            };
            std::fs::write(path, omni_core::rtf::write_rtf(&model).unwrap()).unwrap();
        }
        _ => {
            let body: String = paragraphs
                .iter()
                .map(|text| {
                    format!(r#"<w:p><w:r><w:t xml:space="preserve">{text}</w:t></w:r></w:p>"#)
                })
                .collect();
            crate::docx_edit::tests::write_body(path, &body, &[]);
        }
    }
}

impl Fixture {
    fn toolbar(&self, cx: &mut TestAppContext) -> crate::toolbar::Toolbar {
        self.window
            .update(cx, |_, window, cx| {
                let workspace = self.workspace.read(cx);
                workspace.tab_toolbar(workspace.state.current(), window, cx)
            })
            .unwrap()
            .expect("a toolbar")
    }

    fn open(cx: &mut TestAppContext, name: &str, write: impl FnOnce(&Path)) -> Self {
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "omni-doc-edit-{}-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.canonicalize().unwrap().join(name);
        write(&path);
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Preferences(Default::default()));
            cx.set_global(Database(Store::open(Path::new(":memory:")).unwrap()));
            crate::commands::install(cx);
        });
        let slot: std::rc::Rc<std::cell::RefCell<Option<Entity<Workspace>>>> = Default::default();
        let slot_for_window = slot.clone();
        let open = path.clone();
        let window = cx.add_window(|window, cx| {
            let workspace =
                cx.new(|cx| Workspace::new(1, Default::default(), vec![open], window, cx));
            *slot_for_window.borrow_mut() = Some(workspace.clone());
            gpui_component::Root::new(workspace, window, cx)
        });
        cx.run_until_parked();
        let workspace = slot.borrow().clone().unwrap();
        Self {
            window,
            workspace,
            path,
        }
    }

    /// Opens a fresh document of one format in Edit mode.
    fn editing(cx: &mut TestAppContext, format: &str, paragraphs: &[&str]) -> Self {
        let fixture = Self::open(cx, &format!("notes.{format}"), |path| {
            write_document(path, paragraphs);
        });
        fixture.run(cx, DocCommand::ToggleEdit);
        fixture
    }

    fn view(&self, cx: &mut TestAppContext) -> Entity<DocxView> {
        cx.update(|cx| {
            let workspace = self.workspace.read(cx);
            match &workspace.views[&workspace.state.current()] {
                TabView::Doc(view) => view.clone(),
                _ => panic!("expected a document view"),
            }
        })
    }

    fn command(&self, cx: &mut TestAppContext, command: Command) {
        self.window
            .update(cx, |_, window, cx| {
                self.workspace
                    .update(cx, |workspace, cx| workspace.run(command, window, cx));
            })
            .unwrap();
        cx.run_until_parked();
    }

    fn run(&self, cx: &mut TestAppContext, command: DocCommand) {
        self.command(cx, Command::Viewer(ViewerCommand::Doc(command)));
    }

    fn key(&self, cx: &mut TestAppContext, key: &str) {
        crate::untyped(self.window)
            .update(cx, |_, window, cx| {
                window.dispatch_keystroke(crate::commands::parse_keystroke(key).unwrap(), cx);
            })
            .unwrap();
        cx.run_until_parked();
    }

    fn select(&self, cx: &mut TestAppContext, range: std::ops::Range<usize>) {
        let view = self.view(cx);
        self.window
            .update(cx, |_, window, cx| {
                view.update(cx, |view, cx| view.select_for_test(range, window, cx));
            })
            .unwrap();
        cx.run_until_parked();
    }

    fn draft(&self, cx: &mut TestAppContext) -> Document {
        let view = self.view(cx);
        cx.update(|cx| view.read(cx).draft_for_test().clone())
    }

    fn text(&self, cx: &mut TestAppContext) -> String {
        let view = self.view(cx);
        cx.update(|cx| view.read(cx).editor_text_for_test(cx))
    }

    fn status(&self, cx: &mut TestAppContext) -> String {
        let view = self.view(cx);
        cx.update(|cx| view.read(cx).status_for_test())
    }

    fn dirty(&self, cx: &mut TestAppContext) -> bool {
        let view = self.view(cx);
        cx.update(|cx| view.read(cx).is_dirty(cx))
    }

    /// The document as a fresh reader sees the file.
    fn on_disk(&self) -> Document {
        crate::docx::load_doc(&self.path).unwrap().0.model
    }

    fn palette(&self, cx: &mut TestAppContext) -> Vec<Command> {
        self.window
            .update(cx, |_, window, cx| {
                self.workspace
                    .read(cx)
                    .palette_matches(window, cx)
                    .into_iter()
                    .map(|(_, command)| command)
                    .collect()
            })
            .unwrap()
    }
}

fn doc(command: DocCommand) -> Command {
    Command::Viewer(ViewerCommand::Doc(command))
}

fn style_at(doc: &Document, block: usize) -> omni_core::document_text::RunStyle {
    doc.blocks[block].runs().unwrap()[0].style().clone()
}

#[gpui::test]
fn formatting_applies_from_every_surface_and_survives_reopening(cx: &mut TestAppContext) {
    for format in FORMATS {
        let f = Fixture::editing(cx, format, &["héllo world", "second", "third"]);
        // "héllo" is six bytes: selections cross from UTF-16 correctly.
        f.select(cx, 0..6);
        f.key(cx, "cmd-b");
        f.key(cx, "cmd-i");
        f.key(cx, "cmd-u");
        f.run(cx, DocCommand::Strikethrough);
        let style = style_at(&f.draft(cx), 0);
        assert!(
            style.bold && style.italic && style.underline && style.strikethrough,
            "{format}"
        );
        assert_eq!(f.draft(cx).blocks[0].runs().unwrap()[0].as_text(), "héllo");
        assert!(f.dirty(cx), "formatting alone is an unsaved change");

        f.select(cx, 16..16);
        f.run(cx, DocCommand::CycleHeading);
        f.select(cx, 24..24);
        f.run(cx, DocCommand::ToggleList);
        let draft = f.draft(cx);
        assert!(matches!(draft.blocks[1], Block::Heading { .. }));

        f.command(cx, Command::Save);
        assert_eq!(f.status(cx), "Saved", "{format}");
        assert!(!f.dirty(cx));
        assert!(omni_core::document_text::preserves(&draft, &f.on_disk()));

        // The history outlives the save, and saving again stays faithful.
        for _ in 0..6 {
            f.key(cx, "cmd-z");
        }
        assert_eq!(style_at(&f.draft(cx), 0), Default::default());
        assert!(f.dirty(cx));
        f.key(cx, "cmd-shift-z");
        assert!(style_at(&f.draft(cx), 0).bold);
        f.command(cx, Command::Save);
        assert_eq!(f.status(cx), "Saved", "{format}");
        let saved = f.on_disk();
        assert!(style_at(&saved, 0).bold && !style_at(&saved, 0).italic);
        assert!(matches!(&saved.blocks[2], Block::Paragraph(p) if p.list.is_none()));
    }
}

/// #405: the explicit heading and list setters dispatch identically on
/// every editable format — same rows, same draft effect, same round trip.
#[gpui::test]
fn the_control_matrix_dispatches_identically_across_formats(cx: &mut TestAppContext) {
    use crate::docx::{DocFormat, doc_menu_row_applies};
    for format in FORMATS {
        let f = Fixture::editing(cx, format, &["alpha beta", "gamma delta"]);
        // Every new row is registered on every editable format (Title is
        // gated off ODT, which cannot store one).
        let mut expected = [
            DocCommand::SetHeading(2),
            DocCommand::SetHeading(6),
            DocCommand::ClearHeading,
            DocCommand::SetListKind(ListKind::Bullet),
            DocCommand::SetListKind(ListKind::Ordered),
            DocCommand::ClearList,
        ];
        expected.sort_by_key(|verb| format!("{verb:?}"));
        let palette: Vec<Command> = f
            .palette(cx)
            .into_iter()
            .filter(|row| matches!(row, Command::Viewer(ViewerCommand::Doc(_))))
            .collect();
        for verb in &expected {
            assert!(palette.contains(&doc(*verb)), "{format} {verb:?}");
            assert!(
                doc_menu_row_applies(DocFormat::from_path(&f.path), &doc(*verb)),
                "{format} {verb:?}"
            );
        }
        let title_stored = format != "odt";
        assert_eq!(
            palette.contains(&doc(DocCommand::SetHeading(0))),
            title_stored,
            "{format}"
        );
        assert_eq!(
            doc_menu_row_applies(
                DocFormat::from_path(&f.path),
                &doc(DocCommand::SetHeading(0))
            ),
            title_stored,
            "{format}"
        );
        if title_stored {
            for verb in [DocCommand::SetHeading(0)] {
                assert!(palette.contains(&doc(verb)), "{format} {verb:?}");
            }
        }

        let level = |doc: &Document, block: usize| match &doc.blocks[block] {
            Block::Heading { level, .. } => Some(*level),
            _ => None,
        };
        let kind = |doc: &Document, block: usize| match &doc.blocks[block] {
            Block::Paragraph(paragraph) => paragraph.list.map(|mark| mark.kind),
            _ => None,
        };

        // Run styles through the shared commands.
        f.select(cx, 0..5);
        f.run(cx, DocCommand::Bold);
        f.run(cx, DocCommand::Italic);
        let style = style_at(&f.draft(cx), 0);
        assert!(style.bold && style.italic, "{format}");

        // Heading levels, title (where storable), and the explicit none.
        f.select(cx, 13..13);
        f.run(cx, DocCommand::SetHeading(2));
        assert_eq!(level(&f.draft(cx), 1), Some(2), "{format}");
        assert!(f.status(cx).contains("heading 2"), "{format}");
        if title_stored {
            f.run(cx, DocCommand::SetHeading(0));
            assert_eq!(level(&f.draft(cx), 1), Some(0), "{format}");
            assert!(f.status(cx).contains("title"), "{format}");
        }
        f.run(cx, DocCommand::SetHeading(6));
        assert_eq!(level(&f.draft(cx), 1), Some(6), "{format}");
        f.run(cx, DocCommand::ClearHeading);
        assert_eq!(level(&f.draft(cx), 1), None, "{format}");
        assert!(f.status(cx).contains("body text"), "{format}");

        // List kinds and the explicit none.
        f.run(cx, DocCommand::SetListKind(ListKind::Bullet));
        assert_eq!(kind(&f.draft(cx), 1), Some(ListKind::Bullet), "{format}");
        assert!(f.status(cx).contains("bulleted"), "{format}");
        f.run(cx, DocCommand::SetListKind(ListKind::Ordered));
        assert_eq!(kind(&f.draft(cx), 1), Some(ListKind::Ordered), "{format}");
        assert!(f.status(cx).contains("numbered"), "{format}");
        f.run(cx, DocCommand::ClearList);
        assert_eq!(kind(&f.draft(cx), 1), None, "{format}");
        assert!(f.status(cx).contains("outside any list"), "{format}");

        // The whole matrix survives the round trip.
        let draft = f.draft(cx);
        f.command(cx, Command::Save);
        assert_eq!(f.status(cx), "Saved", "{format}");
        assert!(!f.dirty(cx));
        let saved = f.on_disk();
        assert!(
            omni_core::document_text::preserves(&draft, &saved),
            "{format}"
        );
        assert!(style_at(&saved, 0).bold && style_at(&saved, 0).italic);
        assert_eq!(level(&saved, 1), None);
        assert_eq!(kind(&saved, 1), None);
    }
}

/// The title command does not reach an ODT tab at all — the applicability
/// gate drops it (ODT cannot store a title), so the draft stays savable
/// and the file untouched. The save-time refusal for titles that arrive by
/// other means is the classifier's own job (omni-core ODT tests).
#[gpui::test]
fn odt_tabs_never_receive_the_title_command(cx: &mut TestAppContext) {
    let f = Fixture::editing(cx, "odt", &["alpha beta", "gamma delta"]);
    f.select(cx, 13..13);
    f.run(cx, DocCommand::SetHeading(0));
    assert!(matches!(&f.draft(cx).blocks[1], Block::Paragraph(_)));
    assert!(!f.dirty(cx));
    f.command(cx, Command::Save);
    assert_eq!(f.status(cx), "No unsaved changes.");
    assert_eq!(
        omni_core::document_text::plain_text(&f.on_disk()),
        "alpha beta\n\ngamma delta"
    );
}

#[gpui::test]
fn typing_and_formatting_share_one_undo_history(cx: &mut TestAppContext) {
    let f = Fixture::editing(cx, "odt", &["one two"]);
    f.select(cx, 0..3);
    f.key(cx, "cmd-b");
    f.select(cx, 3..3);
    f.key(cx, "x");
    assert_eq!(f.text(cx), "onex two");
    assert!(style_at(&f.draft(cx), 0).bold);
    assert_eq!(f.draft(cx).blocks[0].runs().unwrap()[0].as_text(), "onex");
    // The menu's Undo reaches the same history as the shortcut.
    f.command(cx, Command::Undo);
    assert_eq!(f.text(cx), "one two");
    assert!(style_at(&f.draft(cx), 0).bold);
    f.command(cx, Command::Undo);
    assert!(!style_at(&f.draft(cx), 0).bold);
    f.command(cx, Command::Redo);
    assert!(style_at(&f.draft(cx), 0).bold);
    assert!(f.dirty(cx));
    f.command(cx, Command::Undo);
    assert!(!f.dirty(cx), "undoing everything leaves nothing to save");
}

#[gpui::test]
fn format_shortcuts_only_fire_in_the_document_editor(cx: &mut TestAppContext) {
    use crate::command_registry::{CONTEXT_BINDINGS, KEY_CTX_DOC_EDIT};
    let f = Fixture::open(cx, "notes.docx", |path| write_document(path, &["text"]));
    // Preview: the verb explains itself and nothing changes.
    f.run(cx, DocCommand::Bold);
    assert_eq!(f.status(cx), "Switch to Edit first.");
    assert!(!f.dirty(cx));

    // An input elsewhere in the viewer never resolves the edit bindings.
    let contexts = |names: &[&str]| -> Vec<gpui::KeyContext> {
        names
            .iter()
            .map(|name| gpui::KeyContext::parse(name).unwrap())
            .collect()
    };
    let mut keymap = gpui::Keymap::default();
    for &(key, command, context) in CONTEXT_BINDINGS {
        keymap.add_bindings([gpui::KeyBinding::new(
            key,
            crate::commands::Run { command },
            Some(context),
        )]);
    }
    for key in ["cmd-b", "cmd-i", "cmd-u", "cmd-f"] {
        let stroke = [crate::commands::parse_keystroke(key).unwrap()];
        let hit = |names: &[&str]| {
            !keymap
                .bindings_for_input(&stroke, &contexts(names))
                .0
                .is_empty()
        };
        assert!(hit(&["DocViewer", KEY_CTX_DOC_EDIT, "Input"]), "{key}");
        assert!(!hit(&["DocViewer", "Input"]), "{key} in another input");
        assert!(!hit(&["DocViewer", "DocFind", "Input"]), "{key} in the bar");
        assert!(!hit(&["DocViewer"]), "{key} in the reading view");
    }
}

#[gpui::test]
fn toolbar_palette_and_menu_offer_the_same_edit_verbs(cx: &mut TestAppContext) {
    use crate::command_registry::{PALETTE_COMMANDS, palette_label};
    let f = Fixture::open(cx, "notes.odt", |path| write_document(path, &["text"]));
    let verbs: Vec<Command> = PALETTE_COMMANDS
        .iter()
        .map(|spec| spec.command)
        .filter(|command| {
            matches!(command, Command::Viewer(ViewerCommand::Doc(verb)) if verb.needs_edit_mode())
        })
        .collect();
    assert!(verbs.contains(&doc(DocCommand::Bold)));
    let toolbar = |cx: &mut TestAppContext| -> Vec<(Command, String)> {
        f.toolbar(cx)
            .tools()
            .iter()
            .map(|tool| (tool.command, tool.label.clone()))
            .collect()
    };
    let live = |cx: &mut TestAppContext| -> Vec<Command> {
        let view = f.view(cx);
        cx.update(|cx| {
            verbs
                .iter()
                .copied()
                .filter(|verb| view.read(cx).row_is_live(verb))
                .collect()
        })
    };
    assert_eq!(
        toolbar(cx)
            .into_iter()
            .map(|(cmd, _)| cmd)
            .collect::<Vec<_>>(),
        [Command::Convert],
        "Preview exposes only Convert"
    );
    assert!(live(cx).is_empty(), "no menu rows in Preview");
    let rows = f.palette(cx);
    assert!(verbs.iter().all(|verb| !rows.contains(verb)));

    f.run(cx, DocCommand::ToggleEdit);
    // Everything but the cell verbs, which wait for a table.
    let expected: Vec<Command> = verbs
        .iter()
        .copied()
        .filter(|verb| !matches!(verb, Command::Viewer(ViewerCommand::Doc(verb)) if verb.is_cell()))
        .collect();
    assert_eq!(live(cx), expected, "the menu offers every row");
    let rows = f.palette(cx);
    // This fixture is an ODT tab: the Title row rides the #405
    // `TitledDocument` scope and stays off it (the matrix test covers the
    // formats that do store a title).
    let expected: Vec<Command> = expected
        .into_iter()
        .filter(|verb| *verb != doc(DocCommand::SetHeading(0)))
        .collect();
    assert!(expected.iter().all(|verb| rows.contains(verb)));
    let buttons = toolbar(cx);
    let (save, tools) = buttons.split_last().unwrap();
    assert_eq!(save.0, doc(DocCommand::SaveEdits));
    for (command, label) in tools {
        if *command == Command::Convert {
            continue;
        }
        assert!(verbs.contains(command), "unexpected {command:?}");
        assert_eq!(palette_label(command), Some(label.as_str()));
    }
    assert!(
        buttons.len() >= 10,
        "formatting, groups and find are on the toolbar"
    );
}

#[gpui::test]
fn list_and_heading_steps_report_where_the_paragraph_landed(cx: &mut TestAppContext) {
    for format in FORMATS {
        let f = Fixture::editing(cx, format, &["text"]);
        let kind = |doc: &Document| match &doc.blocks[0] {
            Block::Paragraph(paragraph) => paragraph.list.map(|mark| mark.kind),
            _ => None,
        };
        f.run(cx, DocCommand::ToggleList);
        assert_eq!(kind(&f.draft(cx)), Some(ListKind::Bullet));
        f.run(cx, DocCommand::ToggleList);
        assert_eq!(kind(&f.draft(cx)), Some(ListKind::Ordered));
        assert!(f.status(cx).contains("numbered"));
        f.run(cx, DocCommand::CycleHeading);
        let first = if format == "odt" {
            "heading 1"
        } else {
            "title"
        };
        assert!(f.status(cx).contains(first), "{format}: {}", f.status(cx));
        f.command(cx, Command::Save);
        assert_eq!(f.status(cx), "Saved");
    }
}

#[gpui::test]
fn reading_position_survives_reopening_and_restart(cx: &mut TestAppContext) {
    use omni_core::viewer::DocPosition;
    let paragraphs: Vec<String> = (0..200).map(|n| format!("Paragraph {n}")).collect();
    let paragraphs: Vec<&str> = paragraphs.iter().map(String::as_str).collect();
    for format in FORMATS {
        let f = Fixture::open(cx, &format!("long.{format}"), |path| {
            write_document(path, &paragraphs);
        });
        let position = |f: &Fixture, cx: &mut TestAppContext| {
            let view = f.view(cx);
            cx.update(|cx| view.read(cx).position_for_test())
        };
        assert_eq!(position(&f, cx), DocPosition::default());
        let target = DocPosition {
            block: 120,
            within: 500,
        };
        let view = f.view(cx);
        cx.update(|cx| view.update(cx, |view, cx| view.scroll_for_test(target, cx)));
        cx.run_until_parked();
        let reached = position(&f, cx);
        assert_eq!(reached.block, 120, "{format}");
        assert!(reached.within.abs_diff(500) < 60, "{reached:?}");

        // Edit mode and back leaves the place alone.
        f.run(cx, DocCommand::ToggleEdit);
        f.run(cx, DocCommand::ToggleEdit);
        assert_eq!(position(&f, cx).block, 120);

        // Close and reopen the tab.
        f.command(cx, Command::Close);
        f.command(cx, Command::ReopenClosedTab);
        assert_eq!(position(&f, cx).block, 120, "{format} after reopening");

        // The session record a restart loads carries it too.
        let view = f.view(cx);
        let state = cx.update(|cx| match view.read(cx).resource() {
            omni_core::Resource::Media { state, .. } => state,
            other => panic!("unexpected {other:?}"),
        });
        assert!(
            serde_json::to_string(&state)
                .unwrap()
                .contains("\"block\":120")
        );

        // A shorter document clamps to its last block.
        f.command(cx, Command::Close);
        write_document(&f.path, &paragraphs[..3]);
        f.command(cx, Command::ReopenClosedTab);
        assert!(position(&f, cx).block <= 2);
    }
}

#[gpui::test]
fn rtf_edits_formats_and_saves_in_the_shared_lifecycle(cx: &mut TestAppContext) {
    use crate::docx::{DocFormat, doc_menu_row_applies};
    let f = Fixture::open(cx, "letter.rtf", |path| {
        std::fs::write(
            path,
            br"{\rtf1\ansi{\fonttbl{\f0 Arial;}}{\colortbl;\red192\green0\blue0;}{\stylesheet{\s0 Normal;}{\s1 heading 1;}}\pard\s1 Title\par\pard plain Caf\'e9\par two}",
        )
        .unwrap();
    });
    let view = f.view(cx);
    let rows = cx.update(|cx| view.read(cx).metadata());
    assert!(
        rows.contains(&(
            "Editing".into(),
            "Styled text · formatting is kept when you save · blank lines start new paragraphs"
                .into()
        )),
        "{rows:?}"
    );
    assert_eq!(
        omni_core::document_text::plain_text(&f.on_disk()),
        "Title\n\nplain Café\n\ntwo"
    );

    // Shared rows apply on RTF tabs; DOCX-only rows never appear.
    let palette: Vec<Command> = f
        .palette(cx)
        .into_iter()
        .filter(|row| matches!(row, Command::Viewer(ViewerCommand::Doc(_))))
        .collect();
    assert!(palette.contains(&doc(DocCommand::ZoomIn)));
    for row in &palette {
        assert!(doc_menu_row_applies(DocFormat::Rtf, row), "{row:?}");
    }
    for verb in [DocCommand::ToggleEdit, DocCommand::SaveEdits] {
        assert!(palette.contains(&doc(verb)), "{verb:?}");
        assert!(doc_menu_row_applies(DocFormat::Rtf, &doc(verb)));
    }
    for verb in [
        DocCommand::Bold,
        DocCommand::Italic,
        DocCommand::CycleHeading,
    ] {
        assert!(!palette.contains(&doc(verb)), "{verb:?} waits for Edit");
    }
    // #645: the shared-model text export applies; DOCX-package verbs do not.
    assert!(palette.contains(&doc(DocCommand::Export(crate::docx::DocExport::Text))));
    for verb in [
        DocCommand::Export(crate::docx::DocExport::Media),
        DocCommand::Review(crate::docx::DocPanel::Comments),
        DocCommand::Review(crate::docx::DocPanel::Revisions),
        DocCommand::Review(crate::docx::DocPanel::Assets),
        DocCommand::Review(crate::docx::DocPanel::Compare),
    ] {
        assert!(!palette.contains(&doc(verb)), "{verb:?}");
        assert!(!doc_menu_row_applies(DocFormat::Rtf, &doc(verb)));
    }

    // The Preview | Edit toolbar shows like the other formats.
    assert_eq!(f.toolbar(cx).view(), Some("Preview"));

    // Edit: type and commit formatting through the shared commands.
    f.run(cx, DocCommand::ToggleEdit);
    assert_eq!(f.text(cx), "Title\n\nplain Café\n\ntwo");
    let palette: Vec<Command> = f
        .palette(cx)
        .into_iter()
        .filter(|row| matches!(row, Command::Viewer(ViewerCommand::Doc(_))))
        .collect();
    assert!(palette.contains(&doc(DocCommand::Bold)));
    f.select(cx, 7..12);
    f.key(cx, "cmd-b");
    f.select(cx, 23..23);
    f.key(cx, "x");
    assert_eq!(f.text(cx), "Title\n\nplain Café\n\ntwox");
    assert!(f.dirty(cx), "formatting alone is an unsaved change");
    f.command(cx, Command::Save);
    assert_eq!(f.status(cx), "Saved");
    assert!(!f.dirty(cx));
    let saved = f.on_disk();
    assert_eq!(
        omni_core::document_text::plain_text(&saved),
        "Title\n\nplain Café\n\ntwox"
    );
    assert!(saved.blocks[1].runs().unwrap()[0].style().bold);

    // Reopen shows the saved state.
    f.command(cx, Command::Close);
    f.command(cx, Command::ReopenClosedTab);
    let reopened = f.on_disk();
    assert_eq!(
        omni_core::document_text::plain_text(&reopened),
        "Title\n\nplain Café\n\ntwox"
    );
    assert!(reopened.blocks[1].runs().unwrap()[0].style().bold);
}

#[gpui::test]
fn rtf_reports_dropped_features_and_refuses_their_saves(cx: &mut TestAppContext) {
    let f = Fixture::open(cx, "letter.rtf", |path| {
        std::fs::write(
            path,
            br"{\rtf1\ansi {\b Caf\'e9} \u26085?{\footnote n}\par two}",
        )
        .unwrap();
    });
    let bytes = std::fs::read(&f.path).unwrap();
    let view = f.view(cx);
    let rows = cx.update(|cx| view.read(cx).metadata());
    assert!(rows.contains(&(
        "Preview limits".into(),
        "Saving would drop footnotes. Not shown: footnotes.".into()
    )));
    assert!(rows.contains(&("Editing".into(), "Save refused".into())));
    assert_eq!(
        omni_core::document_text::plain_text(&f.on_disk()),
        "Café 日\n\ntwo"
    );

    // Editing still opens (simplified), but saving refuses and the file
    // stays untouched, so the close prompt keeps protecting the draft.
    f.run(cx, DocCommand::ToggleEdit);
    f.select(cx, 0..5);
    f.key(cx, "cmd-b");
    assert!(f.dirty(cx));
    f.command(cx, Command::Save);
    assert!(f.status(cx).contains("drop"), "{}", f.status(cx));
    assert!(f.dirty(cx));
    assert_eq!(std::fs::read(&f.path).unwrap(), bytes);
    // The DOCX-only export rows stay off the RTF tab even in Edit mode.
    assert!(
        !f.palette(cx)
            .contains(&doc(DocCommand::Export(crate::docx::DocExport::Media)))
    );
}

#[test]
fn truncated_and_foreign_rtf_say_so() {
    let dir = std::env::temp_dir().join(format!("omni-rtf-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("cut.rtf");
    std::fs::write(&path, br"{\rtf1 kept {\b tail").unwrap();
    let (doc, _) = crate::docx::load_doc(&path).unwrap();
    assert!(doc.truncated && doc.text == "kept tail");
    std::fs::write(&path, b"just text").unwrap();
    assert_eq!(
        crate::docx::load_doc(&path).err().unwrap(),
        "Not an RTF document"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[gpui::test]
fn the_outline_navigates_every_format_and_word_panels_stay_on_word(cx: &mut TestAppContext) {
    use crate::docx::DocPanel;
    for format in FORMATS {
        let f = Fixture::open(cx, &format!("outline.{format}"), |path| {
            let filler =
                |n: usize| -> Vec<String> { (0..60).map(|i| format!("p{n}-{i}")).collect() };
            if format == "odt" {
                let text = |n: usize| -> String {
                    filler(n)
                        .iter()
                        .map(|t| format!("<text:p>{t}</text:p>"))
                        .collect()
                };
                crate::odt_edit::tests::build_odt(
                    path,
                    &format!(
                        r#"<text:h text:outline-level="1">One</text:h>{}<text:h text:outline-level="3">Two</text:h>{}"#,
                        text(1),
                        text(2)
                    ),
                );
            } else if format == "rtf" {
                // \s is a paragraph style: every filler \par needs its own
                // \pard reset, or it inherits the previous heading style.
                let body = format!(
                    r"\pard\s1 One\par{}\pard\s3 Two\par{}",
                    "\\pard\\par".repeat(60),
                    "\\pard\\par".repeat(60)
                );
                std::fs::write(
                    path,
                    format!(
                        r"{{\rtf1\ansi{{\stylesheet{{\s0 Normal;}}{{\s1 heading 1;}}{{\s3 heading 3;}}}}{body}}}"
                    ),
                )
                .unwrap();
            } else {
                let text = |n: usize| -> String {
                    filler(n)
                        .iter()
                        .map(|t| format!("<w:p><w:r><w:t>{t}</w:t></w:r></w:p>"))
                        .collect()
                };
                let heading = |level: u8, text: &str| {
                    format!(
                        r#"<w:p><w:pPr><w:pStyle w:val="Heading{level}"/></w:pPr><w:r><w:t>{text}</w:t></w:r></w:p>"#
                    )
                };
                crate::docx_edit::tests::write_body(
                    path,
                    &format!(
                        "{}{}{}{}",
                        heading(1, "One"),
                        text(1),
                        heading(3, "Two"),
                        text(2)
                    ),
                    &[],
                );
            }
        });
        let view = f.view(cx);
        let rows = cx.update(|cx| view.read(cx).metadata());
        for row in [
            ("Headings", "2"),
            ("Outline", "  One"),
            ("Outline", "      Two"),
        ] {
            assert!(
                rows.contains(&(row.0.into(), row.1.into())),
                "{format} {row:?}"
            );
        }
        f.run(cx, DocCommand::Review(DocPanel::Outline));
        cx.update(|cx| {
            assert_eq!(view.read(cx).panel_for_test(), Some(DocPanel::Outline));
            view.update(cx, |view, cx| view.open_heading(1, cx));
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let view = view.read(cx);
            assert_eq!(view.panel_for_test(), None);
            assert_eq!(view.position_for_test().block, 61, "{format}");
        });

        // The Word-only panels never open on an ODT tab.
        for panel in [
            DocPanel::Comments,
            DocPanel::Revisions,
            DocPanel::Assets,
            DocPanel::Compare,
        ] {
            f.run(cx, DocCommand::Review(panel));
            let open = cx.update(|cx| view.read(cx).panel_for_test());
            assert_eq!(open.is_some(), format == "docx", "{format} {panel:?}");
        }
    }
}

impl Fixture {
    fn selected(&self, cx: &mut TestAppContext) -> std::ops::Range<usize> {
        let view = self.view(cx);
        self.window
            .update(cx, |_, window, cx| {
                view.update(cx, |view, cx| view.selection_for_test(window, cx))
            })
            .unwrap()
    }

    fn set_find(&self, cx: &mut TestAppContext, query: &str, replacement: &str) {
        let view = self.view(cx);
        self.window
            .update(cx, |_, window, cx| {
                view.update(cx, |view, cx| {
                    view.set_find_for_test(query, replacement, window, cx)
                });
            })
            .unwrap();
        cx.run_until_parked();
    }

    /// `None` while the bar is closed, else whether its field has focus.
    fn find_focused(&self, cx: &mut TestAppContext) -> Option<bool> {
        let view = self.view(cx);
        self.window
            .update(cx, |_, window, cx| {
                view.read(cx).find_focused_for_test(window, cx)
            })
            .unwrap()
    }
}

#[gpui::test]
fn find_steps_and_replaces_with_one_undo(cx: &mut TestAppContext) {
    for format in FORMATS {
        let f = Fixture::open(cx, &format!("find.{format}"), |path| {
            write_document(path, &["Cat and cat", "dog", "concat"]);
        });
        // Preview has no find bar, and its key does nothing.
        f.key(cx, "cmd-f");
        f.run(cx, DocCommand::OpenFind);
        assert_eq!(f.find_focused(cx), None);

        f.run(cx, DocCommand::ToggleEdit);
        f.select(cx, 0..3);
        f.key(cx, "cmd-f");
        assert_eq!(f.find_focused(cx), Some(true), "{format}");
        // The selection seeds the search; Enter steps while the bar keeps
        // focus, and the last match wraps to the first.
        let mut seen = Vec::new();
        for _ in 0..3 {
            f.key(cx, "enter");
            seen.push(f.selected(cx).start);
            assert_eq!(f.find_focused(cx), Some(true));
        }
        assert_eq!(seen, [8, 21, 0]);
        f.key(cx, "shift-enter");
        assert_eq!(f.selected(cx), 21..24);
        assert_eq!(f.status(cx), "Match 3 of 3.");
        // The find field keeps its own keys: ⌘B formats nothing.
        f.key(cx, "cmd-b");
        assert!(!f.dirty(cx));

        f.set_find(cx, "cat", "mouse");
        f.run(cx, DocCommand::ReplaceMatch);
        assert_eq!(f.text(cx), "Cat and cat\n\ndog\n\nconmouse");
        assert_eq!(f.selected(cx), 0..3, "the next match is up for review");
        f.run(cx, DocCommand::ToggleMatchCase);
        f.run(cx, DocCommand::ReplaceAll);
        assert_eq!(f.text(cx), "Cat and mouse\n\ndog\n\nconmouse");
        f.run(cx, DocCommand::Undo);
        f.run(cx, DocCommand::ToggleMatchCase);
        f.run(cx, DocCommand::ReplaceAll);
        assert_eq!(f.text(cx), "mouse and mouse\n\ndog\n\nconmouse");
        f.command(cx, Command::Save);
        assert_eq!(f.status(cx), "Saved");
        assert_eq!(
            omni_core::document_text::plain_text(&f.on_disk()),
            "mouse and mouse\n\ndog\n\nconmouse"
        );

        // Undo put focus back in the text; ⌘F returns to the bar.
        f.key(cx, "cmd-f");
        f.key(cx, "escape");
        assert_eq!(f.find_focused(cx), None);
        f.key(cx, "cmd-z");
        assert_eq!(f.text(cx), "Cat and cat\n\ndog\n\nconmouse", "one undo");
        f.set_find(cx, "absent", "");
        f.run(cx, DocCommand::FindNext);
        assert_eq!(f.status(cx), "No matches.");
    }
}

#[gpui::test]
fn paragraphs_come_and_go_through_typing_and_commands(cx: &mut TestAppContext) {
    for format in FORMATS {
        let f = Fixture::editing(cx, format, &["one", "two", "three"]);
        f.select(cx, 3..3);
        f.run(cx, DocCommand::AddParagraph);
        assert_eq!(f.text(cx), "one\n\n\n\ntwo\n\nthree");
        assert_eq!(f.selected(cx), 5..5, "typing lands in the new paragraph");
        f.key(cx, "x");
        let at = f.text(cx).find("two").unwrap();
        f.select(cx, at..at);
        f.run(cx, DocCommand::RemoveParagraph);
        assert_eq!(f.text(cx), "one\n\nx\n\nthree");
        // Enter twice types a paragraph break.
        f.select(cx, 6..6);
        f.key(cx, "enter");
        f.key(cx, "enter");
        f.key(cx, "y");
        assert_eq!(f.draft(cx).blocks.len(), 4, "{format}");
        assert!(f.dirty(cx));
        f.command(cx, Command::Save);
        assert_eq!(f.status(cx), "Saved", "{format}");
        let expected = "one\n\nx\n\ny\n\nthree";
        assert_eq!(f.text(cx), expected);
        assert_eq!(omni_core::document_text::plain_text(&f.on_disk()), expected);
        for _ in 0..8 {
            f.run(cx, DocCommand::Undo);
        }
        assert_eq!(f.text(cx), "one\n\ntwo\n\nthree", "undo restores it all");
        f.command(cx, Command::Save);
        assert_eq!(f.status(cx), "Saved");
        assert_eq!(f.on_disk().blocks.len(), 3);
    }
}

#[gpui::test]
fn structural_verbs_hide_and_refuse_where_a_save_would_drop_content(cx: &mut TestAppContext) {
    let f = Fixture::open(cx, "links.docx", |path| {
        crate::docx_edit::tests::write_body(
            path,
            "<w:p><w:r><w:t>text</w:t></w:r><w:hyperlink/></w:p>",
            &[],
        );
    });
    let bytes = std::fs::read(&f.path).unwrap();
    f.run(cx, DocCommand::ToggleEdit);
    let rows = f.palette(cx);
    let toolbar = f.toolbar(cx);
    // #405: formatting rows are gated like the structural ones — a
    // copy-only save would drop them, so the palette and toolbar hide them.
    for verb in [
        DocCommand::Bold,
        DocCommand::Italic,
        DocCommand::Underline,
        DocCommand::Strikethrough,
        DocCommand::CycleHeading,
        DocCommand::ToggleList,
        DocCommand::SetHeading(1),
        DocCommand::ClearHeading,
        DocCommand::SetListKind(ListKind::Bullet),
        DocCommand::ClearList,
        DocCommand::AddParagraph,
        DocCommand::RemoveParagraph,
    ] {
        assert!(!rows.contains(&doc(verb)));
        assert!(!toolbar.commands().contains(&doc(verb)));
    }
    for verb in [DocCommand::AddParagraph, DocCommand::RemoveParagraph] {
        f.run(cx, verb);
        assert!(f.status(cx).contains("Saving would drop links"));
        assert_eq!(f.text(cx), "text");
    }
    // Typing a new paragraph is still possible, but only a copy can keep it.
    f.select(cx, 4..4);
    f.key(cx, "enter");
    f.key(cx, "enter");
    f.command(cx, Command::Save);
    assert!(f.status(cx).contains("Save Simplified Copy"));
    assert!(f.dirty(cx), "the close prompt still protects the draft");
    assert_eq!(std::fs::read(&f.path).unwrap(), bytes);
}

#[gpui::test]
fn copy_only_documents_disable_the_formatting_controls_with_the_explanation(
    cx: &mut TestAppContext,
) {
    // Contrast first: a plain document keeps the controls live.
    let plain = Fixture::editing(cx, "docx", &["text"]);
    let view = plain.view(cx);
    assert!(!cx.update(|cx| view.read(cx).formatting_controls_disabled()));
    for format in FORMATS {
        let f = Fixture::open(cx, &format!("complex.{format}"), |path| {
            match path.extension().unwrap().to_str().unwrap() {
                "odt" => crate::odt_edit::tests::build_odt(
                    path,
                    r#"<text:p>keep</text:p><draw:frame xmlns:draw="urn:oasis:names:tc:opendocument:xmlns:drawing:1.0" svg:width="1cm" svg:height="1cm" xmlns:svg="urn:oasis:names:tc:opendocument:xmlns:svg-compatible:1.0"><draw:text-box><text:p>framed</text:p></draw:text-box></draw:frame>"#,
                ),
                "rtf" => std::fs::write(path, br"{\rtf1 keep{\pict\wmetafile8 0102}}").unwrap(),
                _ => {
                    crate::docx_edit::tests::write_body(
                        path,
                        "<w:p><w:r><w:t>text</w:t></w:r><w:hyperlink/></w:p>",
                        &[],
                    );
                }
            }
        });
        f.run(cx, DocCommand::ToggleEdit);
        let view = f.view(cx);
        cx.update(|cx| {
            let view = view.read(cx);
            assert!(view.formatting_controls_disabled(), "{format}");
            // #405: every formatting verb is gated like the structural ones.
            for verb in [
                DocCommand::Bold,
                DocCommand::Italic,
                DocCommand::Underline,
                DocCommand::Strikethrough,
                DocCommand::CycleHeading,
                DocCommand::ToggleList,
                DocCommand::SetHeading(1),
                DocCommand::ClearHeading,
                DocCommand::SetListKind(ListKind::Bullet),
                DocCommand::ClearList,
            ] {
                assert!(!view.row_is_live(&doc(verb)), "{verb:?} on {format}");
            }
            // The existing copy-only explanation still renders beside the
            // disabled controls.
            let messages = view.status_messages(cx).join(" ");
            assert!(
                messages.contains("export a copy to keep your changes")
                    || messages.contains("features that would drop"),
                "{format}: {messages}"
            );
        });
    }
}

#[gpui::test]
fn table_cells_edit_and_save_in_both_formats(cx: &mut TestAppContext) {
    for format in FORMATS {
        let f = Fixture::open(cx, &format!("table.{format}"), |path| {
            if format == "odt" {
                crate::odt_edit::tests::build_odt(
                    path,
                    r#"<text:p>x</text:p><table:table xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0"><table:table-row><table:table-cell><text:p>a</text:p></table:table-cell><table:table-cell><text:p>b</text:p></table:table-cell></table:table-row></table:table>"#,
                );
            } else if format == "rtf" {
                std::fs::write(path, br"{\rtf1\ansi x\par\trowd\intbl a\cell b\cell\row}").unwrap();
            } else {
                crate::docx_edit::tests::write_body(
                    path,
                    "<w:p><w:r><w:t>x</w:t></w:r></w:p><w:tbl><w:tr><w:tc><w:p><w:r><w:t>a</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>b</w:t></w:r></w:p></w:tc></w:tr></w:tbl>",
                    &[],
                );
            }
        });
        f.run(cx, DocCommand::ToggleEdit);
        // The cell verbs show up everywhere at once.
        let rows = f.palette(cx);
        let view = f.view(cx);
        let toolbar = f.toolbar(cx);
        for verb in [
            DocCommand::NextCell,
            DocCommand::PreviousCell,
            DocCommand::ClearCell,
        ] {
            assert!(cx.update(|cx| view.read(cx).row_is_live(&doc(verb))));
            assert!(toolbar.commands().contains(&doc(verb)));
            if verb == DocCommand::ClearCell {
                assert!(
                    !rows.contains(&doc(verb)),
                    "ClearCell waits for cursor in table"
                );
                assert!(toolbar.reason(doc(verb)).is_some());
            } else {
                assert!(rows.contains(&doc(verb)));
                assert!(toolbar.available().contains(&doc(verb)));
            }
        }

        // Step to a cell and type over it.
        f.select(cx, 0..0);
        f.run(cx, DocCommand::NextCell);
        assert_eq!(f.selected(cx), 3..4);
        assert_eq!(f.toolbar(cx).reason(doc(DocCommand::ClearCell)), None);
        f.key(cx, "z");
        f.run(cx, DocCommand::NextCell);
        f.run(cx, DocCommand::ClearCell);
        assert_eq!(f.text(cx), "x\n\nz\t");
        assert!(f.dirty(cx));
        f.command(cx, Command::Save);
        assert_eq!(f.status(cx), "Saved", "{format}");
        assert_eq!(
            omni_core::document_text::plain_text(&f.on_disk()),
            "x\n\nz\t"
        );
        f.run(cx, DocCommand::Undo);
        f.run(cx, DocCommand::Undo);
        assert_eq!(f.text(cx), "x\n\na\tb");

        // Joining two cells is refused, blocks saving, and undoes cleanly.
        let bytes = std::fs::read(&f.path).unwrap();
        f.select(cx, 5..5);
        f.key(cx, "backspace");
        assert_eq!(f.text(cx), "x\n\nab");
        f.command(cx, Command::Save);
        assert!(
            f.status(cx).contains("rows and columns"),
            "{}",
            f.status(cx)
        );
        assert!(f.dirty(cx));
        assert_eq!(std::fs::read(&f.path).unwrap(), bytes);
        f.key(cx, "cmd-z");
        assert_eq!(f.text(cx), "x\n\na\tb");
        f.command(cx, Command::Save);
        assert_eq!(f.status(cx), "Saved");
    }
}

/// #405: the Edit-mode control row's pickers carry exactly the registry
/// rows, under the same labels and the same per-format applicability, and
/// none of the setters takes a default keybinding away from anything.
#[test]
fn the_control_row_pickers_match_the_registry_rows() {
    use crate::command_registry::{CONTEXT_BINDINGS, palette_label};
    use crate::docx::{DocFormat, heading_picker_rows, list_picker_rows};
    let rows = |format| {
        heading_picker_rows(format)
            .into_iter()
            .chain(list_picker_rows())
    };
    for format in [DocFormat::Docx, DocFormat::Odt, DocFormat::Rtf] {
        for (label, command) in rows(format) {
            // One dispatch truth: every picker row is a registered palette
            // row with the same label.
            assert_eq!(palette_label(&doc(command)), Some(label), "{format:?}");
            // And the same applicability as the context menu.
            assert!(
                crate::docx::doc_menu_row_applies(format, &doc(command)),
                "{format:?} {label}"
            );
        }
    }
    // ODT cannot store a title: the heading picker hides it there only.
    assert!(
        heading_picker_rows(DocFormat::Docx)
            .iter()
            .any(|(label, _)| *label == "Title")
    );
    assert!(
        !heading_picker_rows(DocFormat::Odt)
            .iter()
            .any(|(label, _)| *label == "Title")
    );
    // No default keybinding: formatting toggles stay palette-only.
    for (_, command) in rows(DocFormat::Docx) {
        assert!(
            !CONTEXT_BINDINGS
                .iter()
                .any(|(_, bound, _)| bound == &doc(command)),
            "{command:?} took a default keybinding"
        );
    }
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn document_saves_ask_for_read_only_files_and_keep_finder_tags(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;
    const TAGS: &str = "com.apple.metadata:_kMDItemUserTags";
    for format in ["docx", "odt", "rtf"] {
        let fixture = Fixture::editing(cx, format, &["First"]);
        let xattr = |args: &[&str]| {
            let out = std::process::Command::new("/usr/bin/xattr")
                .args(args)
                .arg(&fixture.path)
                .output()
                .unwrap();
            String::from_utf8(out.stdout).unwrap()
        };
        xattr(&["-w", TAGS, "red"]);
        let view = fixture.view(cx);
        fixture
            .window
            .update(cx, |_, window, cx| {
                let focus = view.read(cx).edit_focus(cx).expect("an editor");
                window.focus(&focus, cx);
            })
            .unwrap();
        cx.simulate_input(fixture.window.into(), "New ");
        cx.run_until_parked();
        assert!(fixture.dirty(cx), "{format}");
        let mode = std::fs::Permissions::from_mode(0o444);
        std::fs::set_permissions(&fixture.path, mode).unwrap();

        fixture.command(cx, Command::Save);
        assert!(cx.has_pending_prompt(), "{format} asks");
        cx.simulate_prompt_answer("Overwrite");
        cx.run_until_parked();
        assert!(!fixture.dirty(cx), "{format} saved");
        assert_eq!(xattr(&["-p", TAGS]).trim(), "red", "{format}");
        let saved = std::fs::metadata(&fixture.path).unwrap();
        assert_eq!(saved.permissions().mode() & 0o777, 0o444, "{format}");
    }
}
