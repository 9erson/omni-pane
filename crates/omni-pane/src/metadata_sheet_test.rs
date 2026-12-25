//! Windowed tests for `Edit Metadata…` (#650): where it is offered, and that
//! Save and Save Copy write what the sheet shows without losing a file.

use crate::text_input::SetText as _;
use std::cell::RefCell;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{AppContext as _, Entity, TestAppContext};
use gpui_component::Root;
use omni_core::Store;
use omni_core::explorer_menu::{
    ExplorerMenuAction, ExplorerMenuFlags, ExplorerSurface, ExplorerTarget, build_explorer_menu,
};
use omni_core::metadata_io::{EditField, Shared, StripScope, native_image_writer, read_editable};

use crate::commands::{Command, RunExplicit};
use crate::{Database, Preferences, Workspace};

const CORE: &str = r#"<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Old</dc:title><dc:creator>Ann</dc:creator></cp:coreProperties>"#;

struct Harness {
    window: gpui::WindowHandle<Root>,
    workspace: Entity<Workspace>,
    _dir: tempfile::TempDir,
    root: PathBuf,
}

fn harness(cx: &mut TestAppContext) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut zip = zip::ZipWriter::new(std::fs::File::create(root.join("a.pptx")).unwrap());
    zip.start_file(
        "docProps/core.xml",
        zip::write::SimpleFileOptions::default(),
    )
    .unwrap();
    zip.write_all(CORE.as_bytes()).unwrap();
    zip.finish().unwrap();
    std::fs::write(root.join("b.txt"), "text").unwrap();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(Store::open(Path::new(":memory:")).unwrap()));
        crate::commands::install(cx);
    });
    let slot: Rc<RefCell<Option<Entity<Workspace>>>> = Default::default();
    let captured = slot.clone();
    let roots = vec![root.clone()];
    let window = cx.add_window(|window, cx| {
        let workspace = cx.new(|cx| Workspace::new(1, Default::default(), roots, window, cx));
        *captured.borrow_mut() = Some(workspace.clone());
        Root::new(workspace, window, cx)
    });
    cx.run_until_parked();
    Harness {
        window,
        workspace: slot.borrow().clone().unwrap(),
        _dir: dir,
        root,
    }
}

impl Harness {
    /// Dispatch as an Explorer menu does.
    fn edit(&self, cx: &mut TestAppContext, name: &str) {
        let targets = vec![self.root.join(name)];
        self.window
            .update(cx, |_, window, cx| {
                window.dispatch_action(
                    Box::new(RunExplicit {
                        command: Command::EditMetadata,
                        targets,
                    }),
                    cx,
                )
            })
            .unwrap();
        cx.run_until_parked();
    }

    fn type_into(&self, cx: &mut TestAppContext, field: EditField, text: &str) {
        self.window
            .update(cx, |_, window, cx| {
                self.workspace.update(cx, |ws, cx| {
                    let sheet = ws.metadata_sheet().expect("sheet");
                    assert!(sheet.loaded(), "{:?}", sheet.status);
                    let index = sheet.fields.iter().position(|f| f.field == field);
                    let index = index.unwrap();
                    let input = sheet.inputs[index].clone();
                    let text = text.to_owned();
                    input.update(cx, |input, cx| input.set_text(text, window, cx));
                })
            })
            .unwrap();
    }

    fn edit_selection(&self, cx: &mut TestAppContext, names: &[&str]) {
        let targets = names.iter().map(|n| self.root.join(n)).collect();
        self.window
            .update(cx, |_, window, cx| {
                window.dispatch_action(
                    Box::new(RunExplicit {
                        command: Command::EditMetadata,
                        targets,
                    }),
                    cx,
                )
            })
            .unwrap();
        cx.run_until_parked();
    }

    fn save(&self, cx: &mut TestAppContext, copy: bool) {
        self.window
            .update(cx, |_, window, cx| {
                self.workspace
                    .update(cx, |ws, cx| ws.save_metadata(copy, window, cx))
            })
            .unwrap();
        cx.run_until_parked();
    }

    fn status(&self, cx: &mut TestAppContext) -> Option<String> {
        self.workspace
            .update(cx, |ws, _| ws.metadata_sheet().map(|s| s.status.clone()))
            .flatten()
    }

    fn open_sheet(&self, cx: &mut TestAppContext) -> bool {
        self.workspace
            .update(cx, |ws, _| ws.metadata_sheet().is_some())
    }

    fn value(&self, name: &str, field: EditField) -> Option<String> {
        read_editable(&self.root.join(name), native_image_writer())
            .unwrap()
            .remove(&field)
    }
}

#[gpui::test]
fn save_copy_keeps_the_original_and_never_replaces_a_copy(cx: &mut TestAppContext) {
    let h = harness(cx);
    let original = std::fs::read(h.root.join("a.pptx")).unwrap();
    std::fs::write(h.root.join("a-copy.pptx"), "mine").unwrap();
    h.edit(cx, "a.pptx");
    h.type_into(cx, EditField::Title, "New");
    h.save(cx, true);

    assert!(!h.open_sheet(cx), "{:?}", h.status(cx));
    assert_eq!(std::fs::read(h.root.join("a.pptx")).unwrap(), original);
    assert_eq!(std::fs::read(h.root.join("a-copy.pptx")).unwrap(), b"mine");
    assert_eq!(
        h.value("a-copy-2.pptx", EditField::Title).as_deref(),
        Some("New")
    );
}

#[gpui::test]
fn save_writes_only_what_was_changed(cx: &mut TestAppContext) {
    let h = harness(cx);
    h.edit(cx, "a.pptx");
    h.save(cx, false);
    assert_eq!(h.status(cx).as_deref(), Some("Nothing has been changed"));

    h.type_into(cx, EditField::Title, "New");
    h.save(cx, false);
    assert!(!h.open_sheet(cx), "{:?}", h.status(cx));
    assert_eq!(h.value("a.pptx", EditField::Title).as_deref(), Some("New"));
    assert_eq!(h.value("a.pptx", EditField::Author).as_deref(), Some("Ann"));
}

#[gpui::test]
fn save_refuses_a_file_changed_on_disk(cx: &mut TestAppContext) {
    let h = harness(cx);
    h.edit(cx, "a.pptx");
    h.type_into(cx, EditField::Title, "New");
    std::fs::write(h.root.join("a.pptx"), "rewritten elsewhere").unwrap();
    h.save(cx, false);

    assert!(h.status(cx).unwrap().contains("changed on disk"));
    assert_eq!(
        std::fs::read(h.root.join("a.pptx")).unwrap(),
        b"rewritten elsewhere"
    );
}

#[gpui::test]
fn the_strip_preset_clears_the_document_properties(cx: &mut TestAppContext) {
    let h = harness(cx);
    h.edit(cx, "a.pptx");
    h.workspace.update(cx, |ws, _| {
        ws.metadata_sheet().unwrap().strip = Some(StripScope::AllPersonal);
    });
    h.save(cx, false);
    assert_eq!(h.value("a.pptx", EditField::Title), None);
    assert_eq!(h.value("a.pptx", EditField::Author), None);
}

#[gpui::test]
fn unsupported_files_get_an_explanation_instead_of_a_sheet(cx: &mut TestAppContext) {
    let h = harness(cx);
    h.edit(cx, "b.txt");
    assert!(!h.open_sheet(cx));
}

/// A second document with its own title, and the same author.
fn second(h: &Harness) {
    let mut zip = zip::ZipWriter::new(std::fs::File::create(h.root.join("c.docx")).unwrap());
    zip.start_file(
        "docProps/core.xml",
        zip::write::SimpleFileOptions::default(),
    )
    .unwrap();
    zip.write_all(CORE.replace("Old", "Other").as_bytes())
        .unwrap();
    zip.finish().unwrap();
}

#[gpui::test]
fn a_selection_shows_mixed_values_and_writes_only_what_changed(cx: &mut TestAppContext) {
    let h = harness(cx);
    second(&h);
    h.edit_selection(cx, &["a.pptx", "c.docx", "b.txt"]);
    h.workspace.update(cx, |ws, cx| {
        let sheet = ws.metadata_sheet().expect("sheet");
        let row = |field| sheet.fields.iter().find(|r| r.field == field).unwrap();
        assert_eq!(row(EditField::Title).value, Shared::Mixed);
        assert_eq!(row(EditField::Author).value, Shared::Same("Ann".into()));
        assert!(sheet.patch(cx).is_empty());
    });
    h.type_into(cx, EditField::Author, "Bea");
    h.save(cx, false);

    assert!(!h.open_sheet(cx), "{:?}", h.status(cx));
    for (name, title) in [("a.pptx", "Old"), ("c.docx", "Other")] {
        assert_eq!(h.value(name, EditField::Author).as_deref(), Some("Bea"));
        assert_eq!(h.value(name, EditField::Title).as_deref(), Some(title));
    }
}

#[gpui::test]
fn a_batch_strip_names_the_files_it_will_leave_alone(cx: &mut TestAppContext) {
    let h = harness(cx);
    std::fs::write(
        h.root.join("song.mp3"),
        [0xFFu8, 0xFB, 0x90, 0x64].repeat(8),
    )
    .unwrap();
    h.edit_selection(cx, &["a.pptx", "song.mp3", "b.txt"]);
    h.workspace.update(cx, |ws, _| {
        let sheet = ws.metadata_sheet().unwrap();
        assert!(sheet.strip_warnings().is_empty());
        sheet.strip = Some(StripScope::AllPersonal);
        let warnings = sheet.strip_warnings().join("\n");
        assert!(
            warnings.contains("song.mp3") && warnings.contains("b.txt"),
            "{warnings}"
        );
    });
}

#[gpui::test]
fn a_mixed_value_can_be_cleared_everywhere(cx: &mut TestAppContext) {
    let h = harness(cx);
    second(&h);
    h.edit_selection(cx, &["a.pptx", "c.docx"]);
    h.workspace.update(cx, |ws, _| {
        ws.metadata_sheet()
            .unwrap()
            .cleared
            .insert(EditField::Title);
    });
    h.save(cx, true);

    assert!(!h.open_sheet(cx), "{:?}", h.status(cx));
    assert_eq!(h.value("a-copy.pptx", EditField::Title), None);
    assert_eq!(h.value("c-copy.docx", EditField::Title), None);
    assert_eq!(
        h.value("c.docx", EditField::Title).as_deref(),
        Some("Other")
    );
}

#[test]
fn menus_offer_editing_by_format() {
    let offered = |count: usize, available: bool| {
        let target = ExplorerTarget {
            folder: false,
            workspace_root: false,
            filesystem_root: false,
            fixed_location: false,
            exists: true,
            parent_writable: true,
            pinned: false,
            selection_count: count,
        };
        let flags = ExplorerMenuFlags {
            metadata_edit_available: available,
            ..Default::default()
        };
        build_explorer_menu(
            ExplorerSurface::Sidebar,
            &target,
            flags,
            false,
            &[],
            &mut |_: ExplorerMenuAction, _| None,
        )
        .items()
        .any(|item| item.command == ExplorerMenuAction::EditMetadata)
    };
    assert!(offered(1, true));
    assert!(!offered(1, false));
    assert!(offered(2, true));
    assert!(!offered(2, false));

    let labelled = crate::command_registry::PALETTE_COMMANDS
        .iter()
        .any(|spec| spec.command == Command::EditMetadata && spec.label == "Edit Metadata…");
    assert!(labelled);
    let epub = crate::epub::menu_entries(false);
    assert!(epub.iter().any(|entry| matches!(
        entry,
        crate::viewer_shell::ViewerMenuEntry::Row(row) if row.command == Command::EditMetadata
    )));
}
