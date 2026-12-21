//! Windowed tests for the contextual tab toolbar (issue #254): the four
//! multi-view formats produce a descriptor, toggles run through the unified
//! runner preserving tab identity, Save dispatches the tab's unified save
//! command, and Zen Mode hides the toolbar only on single-tab panes.

use gpui::{AppContext, Entity, TestAppContext};
use omni_core::Store;
use std::path::PathBuf;

use crate::commands::Command;
use crate::viewer_commands::{AudioCommand, DocCommand, SheetCommand, ViewerCommand};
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
    let dir = std::env::temp_dir().join(format!("omni-toolbar-{}-{}", tag, std::process::id()));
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

/// A minimal 16-bit mono PCM WAV fixture (no external writer needed).
fn write_wav(path: &std::path::Path) {
    use std::io::Write as _;
    let sample_rate: u32 = 8000;
    let samples: Vec<i16> = (0..800)
        .map(|i| ((i as f32 / 800.0 * 8.0).sin() * 8000.0) as i16)
        .collect();
    let data_len = (samples.len() * 2) as u32;
    let mut file = std::fs::File::create(path).unwrap();
    file.write_all(b"RIFF").unwrap();
    file.write_all(&(36 + data_len).to_le_bytes()).unwrap();
    file.write_all(b"WAVEfmt ").unwrap();
    file.write_all(&16u32.to_le_bytes()).unwrap();
    file.write_all(&1u16.to_le_bytes()).unwrap(); // PCM
    file.write_all(&1u16.to_le_bytes()).unwrap(); // mono
    file.write_all(&sample_rate.to_le_bytes()).unwrap();
    file.write_all(&(sample_rate * 2).to_le_bytes()).unwrap();
    file.write_all(&2u16.to_le_bytes()).unwrap();
    file.write_all(&16u16.to_le_bytes()).unwrap();
    file.write_all(b"data").unwrap();
    file.write_all(&data_len.to_le_bytes()).unwrap();
    for sample in samples {
        file.write_all(&sample.to_le_bytes()).unwrap();
    }
}

fn write_minimal_docx(path: &std::path::Path) {
    use std::io::Write as _;
    let file = std::fs::File::create(path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    zip.start_file(
        "word/document.xml",
        zip::write::SimpleFileOptions::default(),
    )
    .unwrap();
    zip.write_all(crate::docx_edit::build_document_xml("Toolbar doc").as_bytes())
        .unwrap();
    zip.finish().unwrap();
}

fn descriptor_of(
    workspace: &Entity<Workspace>,
    cx: &mut TestAppContext,
) -> Option<omni_core::tab_toolbar::TabToolbar> {
    cx.update(|cx| {
        let ws = workspace.read(cx);
        let id = ws.state.current();
        ws.tab_toolbar_descriptor(id, cx)
    })
}

#[gpui::test]
fn descriptor_hides_for_plain_tabs_but_python_editors_derive_run(cx: &mut TestAppContext) {
    // Amended for issue #340: this seam's no-toolbar rule now reads "no
    // toolbar except Python script editors", so the plain editor case is
    // asserted against a non-Python path and the Python sibling lives in
    // `python_editor_tab_derives_run_toolbar`.
    let (_window, _path, workspace) = workspace_window(cx, "plain.txt", |p| {
        std::fs::write(p, "plain text").unwrap();
    });
    assert!(
        descriptor_of(&workspace, cx).is_none(),
        "no toolbar on plain editor"
    );
}

#[gpui::test]
fn python_editor_tab_derives_run_toolbar(cx: &mut TestAppContext) {
    let (_window, path, workspace) = workspace_window(cx, "script.py", |p| {
        std::fs::write(p, "print('hi')").unwrap();
    });
    let toolbar = descriptor_of(&workspace, cx).expect("run toolbar");
    assert!(toolbar.views().is_none(), "editor tabs have no Views group");
    let left = toolbar.left_buttons();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].label, "Run");
    assert_eq!(
        left[0].action,
        omni_core::tab_toolbar::ToolbarAction::RunPython
    );
    assert!(left[0].enabled);
    assert_eq!(path.extension().unwrap(), "py");
}

#[gpui::test]
fn python_stub_and_scratchpad_get_no_run_toolbar(cx: &mut TestAppContext) {
    // `.pyi` maps to the Python language but stays edit-only.
    let (_window, _path, workspace) = workspace_window(cx, "types.pyi", |p| {
        std::fs::write(p, "def f() -> int: ...").unwrap();
    });
    assert!(
        descriptor_of(&workspace, cx).is_none(),
        "no Run item on .pyi stub"
    );
}

#[gpui::test]
fn save_as_to_py_name_gains_run_toolbar_without_reopening(cx: &mut TestAppContext) {
    // An untitled scratchpad (NewTab) starts chrome-free...
    let (window, dir, workspace) = workspace_window(cx, "seed.txt", |p| {
        std::fs::write(p, "seed").unwrap();
    });
    run(cx, &window, &workspace, Command::NewTab);
    let scratch_id = cx.update(|cx| workspace.read(cx).state.current());
    let scratch_is_editor = cx.update(|cx| {
        matches!(
            workspace
                .read(cx)
                .state
                .tab(scratch_id)
                .map(|t| &t.resource),
            Some(omni_core::Resource::Editor(_))
        )
    });
    let scratch_has_no_path = cx.update(|cx| workspace.read(cx).path(scratch_id).is_none());
    assert!(scratch_is_editor && scratch_has_no_path, "untitled scratch");
    assert!(
        descriptor_of(&workspace, cx).is_none(),
        "untitled scratchpad has no Run item"
    );

    // ...then Save As to a `.py` name flips the descriptor immediately on
    // the same, still-open tab. The descriptor derives purely from the tab's
    // current path, so we assert at that seam: the path commit Save As
    // performs on success (`state.mark_doc_saved`, exactly what
    // `write_editor` calls) must yield the Run toolbar without any reopen.
    // The platform save dialog itself is covered by manual verification.
    let target = dir.parent().unwrap().join("saved_script.py");
    std::fs::write(&target, "scratch").unwrap();
    let doc = cx.update(
        |cx| match workspace.read(cx).state.tab(scratch_id).unwrap().resource {
            omni_core::Resource::Editor(doc) => doc,
            _ => panic!("scratch is an editor"),
        },
    );
    cx.update(|cx| {
        workspace.update(cx, |ws, _cx| {
            ws.state.mark_doc_saved(doc, target.clone());
        });
    });
    let same_tab = cx.update(|cx| workspace.read(cx).state.current() == scratch_id);
    assert!(same_tab, "Save As keeps the tab open");
    let toolbar = descriptor_of(&workspace, cx).expect("run toolbar after Save As");
    assert_eq!(
        toolbar.left_buttons()[0].action,
        omni_core::tab_toolbar::ToolbarAction::RunPython
    );
}

#[gpui::test]
fn markdown_tabs_show_views_group_and_toggle_in_place(cx: &mut TestAppContext) {
    let (window, path, workspace) = workspace_window(cx, "notes.md", |p| {
        std::fs::write(p, "# Hello\n\nbody").unwrap();
    });
    // Preview tab: Views group with Preview active, no Save button.
    let toolbar = descriptor_of(&workspace, cx).expect("markdown toolbar");
    let views = toolbar.views().expect("views group");
    assert_eq!(views.len(), 2);
    assert!(views[0].active);
    assert!(toolbar.left_buttons().is_empty());

    // Toggle to source through the unified runner: same tab id, now an
    // Editor with the markdown path, Edit segment active, Save enabled.
    run(cx, &window, &workspace, Command::EditMarkdownSource);
    let (same_path, is_editor) = cx.update(|cx| {
        let ws = workspace.read(cx);
        let id = ws.state.current();
        let pathed = ws.path(id).is_some_and(|p| *p == path);
        (
            pathed,
            matches!(
                ws.state.tabs()[&id].resource,
                omni_core::Resource::Editor(_)
            ),
        )
    });
    assert!(same_path && is_editor, "markdown must convert in place");
    let toolbar = descriptor_of(&workspace, cx).expect("edit-mode toolbar");
    assert!(toolbar.views().expect("views")[1].active);
    let save = toolbar.left_buttons();
    assert_eq!(save.len(), 1);
    assert!(!save[0].enabled, "unmodified buffer keeps Save disabled");

    // Toggling back preserves the same tab id.
    let id_before = cx.update(|cx| workspace.read(cx).state.current());
    run(cx, &window, &workspace, Command::PreviewMarkdown);
    let id_after = cx.update(|cx| workspace.read(cx).state.current());
    assert_eq!(id_before, id_after, "markdown tab identity kept");
}

#[gpui::test]
fn word_toggle_and_save_dispatch_through_registry_commands(cx: &mut TestAppContext) {
    let (window, path, workspace) = workspace_window(cx, "doc.docx", write_minimal_docx);
    let toolbar = descriptor_of(&workspace, cx).expect("word toolbar");
    assert!(toolbar.views().expect("views")[0].active, "Preview active");

    run(
        cx,
        &window,
        &workspace,
        Command::Viewer(ViewerCommand::Doc(DocCommand::ToggleEdit)),
    );
    let toolbar = descriptor_of(&workspace, cx).expect("word edit toolbar");
    assert!(toolbar.views().expect("views")[1].active, "Edit active");
    // Unchanged buffer: Save present but disabled.
    assert!(!toolbar.left_buttons()[0].enabled);

    // The unified save command persists the tab.
    run(cx, &window, &workspace, Command::Save);
    assert!(path.exists());

    // The registered Word save/toggle commands dispatch too.
    run(
        cx,
        &window,
        &workspace,
        Command::Viewer(ViewerCommand::Doc(DocCommand::SaveEdits)),
    );
    run(
        cx,
        &window,
        &workspace,
        Command::Viewer(ViewerCommand::Doc(DocCommand::ToggleEdit)),
    );
    assert!(
        descriptor_of(&workspace, cx)
            .expect("word toolbar")
            .views()
            .expect("views")[0]
            .active,
        "back in Preview"
    );
}

#[gpui::test]
fn spreadsheet_toggle_edit_and_save(cx: &mut TestAppContext) {
    let (window, path, workspace) = workspace_window(cx, "book.xlsx", |p| {
        let mut book = rust_xlsxwriter::Workbook::new();
        let sheet = book.add_worksheet();
        sheet.write(0, 0, "Cell").unwrap();
        sheet.write(1, 0, 42).unwrap();
        book.save(p).unwrap();
    });
    let toolbar = descriptor_of(&workspace, cx).expect("sheet toolbar");
    assert_eq!(toolbar.views().expect("views")[0].label, "View");

    run(
        cx,
        &window,
        &workspace,
        Command::Viewer(ViewerCommand::Sheet(SheetCommand::ToggleEdit)),
    );
    let toolbar = descriptor_of(&workspace, cx).expect("sheet edit toolbar");
    assert!(toolbar.views().expect("views")[1].active);

    run(cx, &window, &workspace, Command::Save);
    assert!(path.exists());
}

#[gpui::test]
fn audio_toggle_edit(cx: &mut TestAppContext) {
    let (window, _path, workspace) = workspace_window(cx, "tone.wav", write_wav);
    let toolbar = descriptor_of(&workspace, cx).expect("audio toolbar");
    assert_eq!(toolbar.views().expect("views")[0].label, "Play");

    run(
        cx,
        &window,
        &workspace,
        Command::Viewer(ViewerCommand::Audio(AudioCommand::ToggleEdit)),
    );
    let toolbar = descriptor_of(&workspace, cx).expect("audio edit toolbar");
    assert!(toolbar.views().expect("views")[1].active);
    assert!(!toolbar.left_buttons()[0].enabled, "no edits yet");
}

#[gpui::test]
fn zen_mode_hides_toolbar_only_on_single_tab_panes(cx: &mut TestAppContext) {
    let (window, _path, workspace) = workspace_window(cx, "zen.md", |p| {
        std::fs::write(p, "# zen").unwrap();
    });
    // Single tab + Zen: hidden.
    run(cx, &window, &workspace, Command::Zen);
    let hidden_single = cx.update(|cx| {
        let ws = workspace.read(cx);
        ws.toolbar_hidden_for_zen(ws.state.active_pane().tabs.len())
    });
    assert!(hidden_single, "single-tab Zen hides the toolbar");

    // Multi-tab Zen: visible.
    run(cx, &window, &workspace, Command::NewTab);
    let hidden_multi = cx.update(|cx| {
        let ws = workspace.read(cx);
        ws.toolbar_hidden_for_zen(ws.state.active_pane().tabs.len())
    });
    assert!(!hidden_multi, "multi-tab Zen keeps the toolbar");
}
