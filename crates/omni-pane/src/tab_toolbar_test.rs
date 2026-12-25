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
pub(crate) fn write_wav(path: &std::path::Path) {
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

pub(crate) fn write_minimal_docx(path: &std::path::Path) {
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
    assert_eq!(views.len(), 3);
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

#[gpui::test]
fn json_editor_tab_derives_json_tools_toolbar(cx: &mut TestAppContext) {
    let (_window, path, workspace) = workspace_window(cx, "config.json", |p| {
        std::fs::write(p, "{\"a\": 1}").unwrap();
    });
    assert_eq!(path.extension().unwrap(), "json");
    let toolbar = descriptor_of(&workspace, cx).expect("json toolbar");
    assert!(
        toolbar.views().is_none(),
        "JSON is single-view: no Views group"
    );
    let actions: Vec<_> = toolbar.left_buttons().iter().map(|b| b.action).collect();
    assert_eq!(
        actions,
        [
            omni_core::tab_toolbar::ToolbarAction::FormatJson,
            omni_core::tab_toolbar::ToolbarAction::MinifyJson,
            omni_core::tab_toolbar::ToolbarAction::ValidateJson,
            omni_core::tab_toolbar::ToolbarAction::OpenJsonTree,
        ],
        "file-backed .json gets Tree"
    );
    for button in toolbar.left_buttons() {
        assert!(button.enabled);
    }
}

#[gpui::test]
fn json_scratchpad_sniffs_and_includes_tree(cx: &mut TestAppContext) {
    // A file-backed non-JSON path never qualifies even with JSON content…
    let (_window, _path, workspace) = workspace_window(cx, "looks.json.txt", |p| {
        std::fs::write(p, "[1, 2]").unwrap();
    });
    assert!(
        descriptor_of(&workspace, cx).is_none(),
        "extension is truth for file-backed tabs"
    );

    // …while an untitled scratchpad whose buffer sniffs as JSON gets the
    // JSON tools including Tree.
    let (window, _seed, workspace) = workspace_window(cx, "seed2.txt", |p| {
        std::fs::write(p, "seed").unwrap();
    });
    run(cx, &window, &workspace, Command::NewTab);
    let scratch_id = cx.update(|cx| workspace.read(cx).state.current());
    cx.update(|cx| {
        workspace.update(cx, |ws, _cx| {
            let doc = match ws.state.tab(scratch_id).unwrap().resource {
                omni_core::Resource::Editor(doc) => doc,
                _ => panic!("scratch is an editor"),
            };
            ws.buffers.apply_edit(doc, "  {\"b\": [2]}".to_owned());
        });
    });
    let toolbar = descriptor_of(&workspace, cx).expect("sniffed scratchpad toolbar");
    let actions: Vec<_> = toolbar.left_buttons().iter().map(|b| b.action).collect();
    assert_eq!(
        actions,
        [
            omni_core::tab_toolbar::ToolbarAction::FormatJson,
            omni_core::tab_toolbar::ToolbarAction::MinifyJson,
            omni_core::tab_toolbar::ToolbarAction::ValidateJson,
            omni_core::tab_toolbar::ToolbarAction::OpenJsonTree,
        ],
        "sniffed scratchpad includes Tree"
    );

    // Non-sniffing scratchpad content keeps the tab chrome-free.
    cx.update(|cx| {
        workspace.update(cx, |ws, _cx| {
            let doc = match ws.state.tab(scratch_id).unwrap().resource {
                omni_core::Resource::Editor(doc) => doc,
                _ => panic!("scratch is an editor"),
            };
            ws.buffers.apply_edit(doc, "plain prose".to_owned());
        });
    });
    assert!(descriptor_of(&workspace, cx).is_none());
}

#[gpui::test]
fn json_toolbar_actions_dispatch_through_unified_runner(cx: &mut TestAppContext) {
    let (window, path, workspace) = workspace_window(cx, "dispatch.json", |p| {
        std::fs::write(p, "{\"b\":2,\"a\":1}").unwrap();
    });
    // Format rewrites the buffer and dirties it.
    run(cx, &window, &workspace, Command::FormatJson);
    let formatted = cx.update(|cx| {
        let ws = workspace.read(cx);
        let doc = match ws.state.tab(ws.state.current()).unwrap().resource {
            omni_core::Resource::Editor(doc) => doc,
            _ => panic!("json tab is an editor"),
        };
        ws.buffers.text(doc).unwrap().to_owned()
    });
    assert_ne!(formatted, "{\"b\":2,\"a\":1}", "format rewrote the buffer");
    assert!(formatted.contains('\n'), "format pretty-printed");

    // Minify collapses it back to one line without changing the value.
    run(cx, &window, &workspace, Command::MinifyJson);
    let minified = cx.update(|cx| {
        let ws = workspace.read(cx);
        let doc = match ws.state.tab(ws.state.current()).unwrap().resource {
            omni_core::Resource::Editor(doc) => doc,
            _ => panic!("json tab is an editor"),
        };
        ws.buffers.text(doc).unwrap().to_owned()
    });
    assert!(!minified.contains('\n'), "minify stripped newlines");

    // Validate reports on the message surface without rewriting.
    run(cx, &window, &workspace, Command::ValidateJson);

    run(cx, &window, &workspace, Command::FormatJson);
    let id = cx.update(|cx| workspace.read(cx).state.current());
    for _ in 0..2 {
        run(cx, &window, &workspace, Command::ShowJsonTree);
        cx.update(|cx| {
            let ws = workspace.read(cx);
            assert_eq!(id, ws.state.current());
            assert!(ws.json_split(id));
            assert!(ws.dirty(id, cx));
            assert_eq!(ws.path(id), Some(&path));
        });
    }
    run(cx, &window, &workspace, Command::EditJsonSource);
    assert!(!cx.update(|cx| workspace.read(cx).json_split(id)));
}

#[gpui::test]
fn dirty_markdown_remains_an_editor_in_preview_and_split(cx: &mut TestAppContext) {
    let (window, path, workspace) =
        workspace_window(cx, "draft.md", |p| std::fs::write(p, "# Saved").unwrap());
    run(cx, &window, &workspace, Command::EditMarkdownSource);
    let (tab, doc, input) = window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| {
                let tab = ws.state.current();
                let omni_core::Resource::Editor(doc) = ws.state.tabs()[&tab].resource else {
                    panic!()
                };
                assert!(ws.rewrite_editor_buffer(doc, "# Draft".to_owned(), w, cx));
                (tab, doc, ws.views[&tab].as_editor().unwrap().entity_id())
            })
        })
        .unwrap();
    for (command, segment) in [
        (Command::PreviewMarkdown, 0),
        (Command::SplitMarkdown, 2),
        (Command::EditMarkdownSource, 1),
    ] {
        run(cx, &window, &workspace, command);
        cx.update(|cx| {
            let ws = workspace.read(cx);
            assert!(ws.dirty(tab, cx));
            assert_eq!(
                ws.state.tabs()[&tab].resource,
                omni_core::Resource::Editor(doc)
            );
            assert_eq!(ws.views[&tab].as_editor().unwrap().entity_id(), input);
            assert_eq!(
                ws.buffers.get(doc).unwrap().recovery().unwrap().0,
                "# Draft"
            );
            assert!(ws.tab_toolbar_descriptor(tab, cx).unwrap().views().unwrap()[segment].active);
        });
    }
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| ws.editor_history(false, w, cx))
        })
        .unwrap();
    assert!(!cx.update(|cx| workspace.read(cx).dirty(tab, cx)));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "# Saved");
}

#[gpui::test]
fn markdown_outline_and_follow_toggle_through_toolbar_commands(cx: &mut TestAppContext) {
    let (window, _path, workspace) = workspace_window(cx, "notes.md", |p| {
        std::fs::write(p, "# One\n\n- [ ] Task\n").unwrap();
    });
    run(cx, &window, &workspace, Command::SplitMarkdown);
    let initial = cx.update(|cx| {
        let ws = workspace.read(cx);
        ws.markdown_toolbar_state(ws.state.current())
    });
    assert!(!initial.outline_open, "outline starts closed");
    assert!(initial.split, "split active");
    assert!(initial.follow, "follow starts enabled");

    run(cx, &window, &workspace, Command::ToggleMarkdownOutline);
    let after_outline = cx.update(|cx| {
        let ws = workspace.read(cx);
        ws.markdown_toolbar_state(ws.state.current())
    });
    assert!(after_outline.outline_open, "outline toggled open");

    run(cx, &window, &workspace, Command::ToggleMarkdownFollow);
    let after_follow = cx.update(|cx| {
        let ws = workspace.read(cx);
        ws.markdown_toolbar_state(ws.state.current())
    });
    assert!(!after_follow.follow, "follow toggled off");

    run(cx, &window, &workspace, Command::ToggleMarkdownOutline);
    let closed_again = cx.update(|cx| {
        let ws = workspace.read(cx);
        ws.markdown_toolbar_state(ws.state.current())
    });
    assert!(!closed_again.outline_open, "outline toggled closed");
}

#[gpui::test]
fn markdown_closed_preview_reopens_discarded_draft(cx: &mut TestAppContext) {
    let (window, path, workspace) =
        workspace_window(cx, "reopen.md", |p| std::fs::write(p, "# Saved").unwrap());
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| {
                let tab = ws.state.current();
                let omni_core::Resource::Editor(doc) = ws.state.tabs()[&tab].resource else {
                    panic!()
                };
                ws.rewrite_editor_buffer(doc, "# Draft".into(), w, cx);
                assert!(ws.preview_only(tab));
                ws.finish_close(tab, w, cx);
                ws.reopen_closed(w, cx);
                let reopened = ws.state.current();
                let omni_core::Resource::Editor(doc) = ws.state.tabs()[&reopened].resource else {
                    panic!()
                };
                assert!(ws.dirty(reopened, cx));
                assert_eq!(ws.buffers.text(doc), Some("# Draft"));
                assert_eq!(ws.path(reopened), Some(&path));
            })
        })
        .unwrap();
}

#[gpui::test]
fn invalid_json_keeps_the_last_good_tree_and_disables_navigation(cx: &mut TestAppContext) {
    let (window, _, workspace) =
        workspace_window(cx, "stale.json", |p| std::fs::write(p, "[1]").unwrap());
    run(cx, &window, &workspace, Command::ShowJsonTree);
    cx.background_executor
        .advance_clock(std::time::Duration::from_millis(150));
    cx.run_until_parked();
    let tab = window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| {
                let tab = ws.state.current();
                assert!(ws.previews[&tab].fresh());
                let omni_core::Resource::Editor(doc) = ws.state.tabs()[&tab].resource else {
                    panic!()
                };
                ws.rewrite_editor_buffer(doc, "[".into(), w, cx);
                ws.refresh_previews(cx);
                tab
            })
        })
        .unwrap();
    cx.run_until_parked();
    cx.background_executor
        .advance_clock(std::time::Duration::from_millis(150));
    cx.run_until_parked();
    cx.update(|cx| {
        let ws = workspace.read(cx);
        let p = &ws.previews[&tab];
        assert!(!p.fresh());
        assert!(p.error.is_some());
        assert!(p.model.is_some());
        assert!(ws.dirty(tab, cx));
    });
}

#[gpui::test]
fn snapshot_refresh_and_compare_leave_draft_and_original_alone(cx: &mut TestAppContext) {
    let (window, path, workspace) =
        workspace_window(cx, "snapshot.jsonl", |p| std::fs::write(p, "{}\n").unwrap());
    let tab = cx.update(|cx| workspace.read(cx).state.current());
    for command in [
        Command::ReadingView,
        Command::CompareSaved,
        Command::ReadingView,
    ] {
        run(cx, &window, &workspace, command);
        cx.run_until_parked();
        cx.update(|cx| {
            let ws = workspace.read(cx);
            assert_eq!(ws.state.current(), tab);
            assert!(ws.readings.contains_key(&tab));
            assert!(!ws.dirty(tab, cx));
        });
    }
    run(cx, &window, &workspace, Command::CloseReading);
    cx.update(|cx| assert!(workspace.read(cx).readings.is_empty()));
    assert_eq!(std::fs::read_to_string(path).unwrap(), "{}\n");
}

#[gpui::test]
fn json_rewrite_protects_duplicate_keys(cx: &mut TestAppContext) {
    let original = r#"{"x":1, "x":2}"#;
    let (window, _, workspace) = workspace_window(cx, "duplicate.json", |p| {
        std::fs::write(p, original).unwrap()
    });
    for command in [Command::MinifyJson, Command::FormatJson] {
        run(cx, &window, &workspace, command);
        cx.update(|cx| {
            let ws = workspace.read(cx);
            let omni_core::Resource::Editor(doc) = ws.state.tabs()[&ws.state.current()].resource
            else {
                panic!()
            };
            assert_eq!(ws.editor_text(doc).as_deref(), Some(original));
        });
    }
}

#[gpui::test]
fn html_opens_as_an_editor_document_in_preview_with_views(cx: &mut TestAppContext) {
    let (window, path, workspace) = workspace_window(cx, "page.html", |p| {
        std::fs::write(p, "<h1>Saved</h1>").unwrap()
    });
    let (tab, doc, input) = window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| {
                let tab = ws.state.current();
                let omni_core::Resource::Editor(doc) = ws.state.tabs()[&tab].resource else {
                    panic!("HTML materializes as an editor document")
                };
                assert!(ws.preview_only(tab), "opens rendered");
                assert!(ws.rewrite_editor_buffer(doc, "<h1>Draft</h1>".to_owned(), w, cx));
                (tab, doc, ws.views[&tab].as_editor().unwrap().entity_id())
            })
        })
        .unwrap();
    for (command, segment) in [
        (Command::PreviewHtml, 0),
        (Command::SplitHtml, 2),
        (Command::EditHtmlSource, 1),
    ] {
        run(cx, &window, &workspace, command);
        cx.update(|cx| {
            let ws = workspace.read(cx);
            assert_eq!(ws.state.current(), tab);
            assert_eq!(ws.views[&tab].as_editor().unwrap().entity_id(), input);
            let toolbar = ws.tab_toolbar_descriptor(tab, cx).unwrap();
            let views = toolbar.views().unwrap();
            assert_eq!(
                views.iter().map(|v| v.label).collect::<Vec<_>>(),
                ["Preview", "Edit", "Split"]
            );
            assert!(views[segment].active, "{command:?}");
        });
    }
    run(cx, &window, &workspace, Command::Save);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "<h1>Draft</h1>");
    assert!(!cx.update(|cx| workspace.read(cx).dirty(tab, cx)));
    assert_eq!(
        cx.update(|cx| workspace.read(cx).state.tabs()[&tab].resource.clone()),
        omni_core::Resource::Editor(doc)
    );
}

#[gpui::test]
fn html_commands_follow_the_path_derived_language(cx: &mut TestAppContext) {
    let (_window, _path, workspace) = workspace_window(cx, "plain.txt", |p| {
        std::fs::write(p, "<h1>x</h1>").unwrap()
    });
    cx.update(|cx| {
        let ws = workspace.read(cx);
        let tab = ws.state.tab(ws.state.current());
        let applies = |path: &str| {
            crate::command_registry::command_applies(
                &crate::command_registry::TabQuery {
                    tab,
                    active_path: Some(std::path::Path::new(path)),
                    ..Default::default()
                },
                &Command::PreviewHtml,
            )
        };
        assert!(applies("a.html") && applies("a.HTM") && applies("a.xhtml"));
        assert!(!applies("plain.txt") && !applies("a.md"));
        assert!(ws.tab_toolbar_descriptor(ws.state.current(), cx).is_none());
    });
}

fn advance(cx: &mut TestAppContext, ms: u64) {
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(ms));
    cx.run_until_parked();
}

#[gpui::test]
fn html_preview_follows_the_draft_after_the_debounce(cx: &mut TestAppContext) {
    use crate::html_preview::HtmlLoad;
    let (window, path, workspace) = workspace_window(cx, "live.html", |p| {
        std::fs::write(p, "<p>saved</p>").unwrap()
    });
    advance(cx, 200);
    let url = url::Url::from_file_path(&path).unwrap();
    let load = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let ws = workspace.read(cx);
            ws.previews[&ws.state.current()].html_load.clone()
        })
    };
    assert_eq!(load(cx), Some(HtmlLoad::File(url.clone())), "saved file");

    let edit = |cx: &mut TestAppContext, text: &str| {
        window
            .update(cx, |_, w, cx| {
                workspace.update(cx, |ws, cx| {
                    let tab = ws.state.current();
                    let omni_core::Resource::Editor(doc) = ws.state.tabs()[&tab].resource else {
                        panic!()
                    };
                    assert!(ws.rewrite_editor_buffer(doc, text.to_owned(), w, cx));
                    doc
                })
            })
            .unwrap()
    };
    run(cx, &window, &workspace, Command::SplitHtml);
    edit(cx, "<p>one</p>");
    cx.run_until_parked();
    advance(cx, 100);
    assert_eq!(load(cx), Some(HtmlLoad::File(url.clone())), "still waiting");
    // A second edit restarts the delay, so the first draft never loads.
    let doc = edit(cx, "<p>two</p>");
    cx.run_until_parked();
    advance(cx, 100);
    assert_eq!(load(cx), Some(HtmlLoad::File(url.clone())), "stale dropped");
    advance(cx, 60);
    assert_eq!(
        load(cx),
        Some(HtmlLoad::Draft {
            html: "<p>two</p>".into(),
            base: url.clone(),
            grant: true,
        })
    );

    // Saving goes back to the file, and a clean external reload refreshes it.
    run(cx, &window, &workspace, Command::Save);
    advance(cx, 200);
    assert_eq!(load(cx), Some(HtmlLoad::File(url.clone())));
    let seq = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let ws = workspace.read(cx);
            ws.previews[&ws.state.current()].html_seq
        })
    };
    let before = seq(cx);
    std::fs::write(&path, "<p>external</p>").unwrap();
    window
        .update(cx, |_, _, cx| {
            workspace.update(cx, |ws, cx| {
                assert!(ws.buffers.apply_reload(doc, "<p>external</p>"));
                ws.changed(cx);
                cx.notify();
            })
        })
        .unwrap();
    cx.run_until_parked();
    advance(cx, 200);
    assert_eq!(load(cx), Some(HtmlLoad::File(url)));
    assert_eq!(seq(cx), before + 1);
}

#[gpui::test]
fn format_html_is_one_undo_step_and_free_when_unchanged(cx: &mut TestAppContext) {
    let (window, _path, workspace) = workspace_window(cx, "min.html", |p| {
        std::fs::write(p, "<div><p>x</p></div>").unwrap()
    });
    let state = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let ws = workspace.read(cx);
            let omni_core::Resource::Editor(doc) = ws.state.tabs()[&ws.state.current()].resource
            else {
                panic!()
            };
            let buffer = ws.buffers.get(doc).unwrap();
            (buffer.text().to_owned(), buffer.revision())
        })
    };
    run(cx, &window, &workspace, Command::EditHtmlSource);
    run(cx, &window, &workspace, Command::FormatHtml);
    let formatted = state(cx);
    assert_eq!(formatted.0, "<div>\n  <p>x</p>\n</div>");
    run(cx, &window, &workspace, Command::FormatHtml);
    assert_eq!(state(cx), formatted, "no edit when nothing changes");
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| ws.editor_history(false, w, cx))
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(state(cx).0, "<div><p>x</p></div>");
}

#[gpui::test]
fn html_outline_jumps_the_cursor_and_entity_commands_transform(cx: &mut TestAppContext) {
    use omni_core::tab_toolbar::ToolbarAction;
    let (window, _path, workspace) = workspace_window(cx, "outline.html", |p| {
        std::fs::write(p, "<h1>A</h1>\n<p>x</p>\n  <h2>B &amp; C</h2>\n").unwrap()
    });
    let has_toggle = |cx: &mut TestAppContext| {
        descriptor_of(&workspace, cx).is_some_and(|t| {
            t.left_buttons()
                .iter()
                .any(|b| b.action == ToolbarAction::HtmlToggleOutline)
        })
    };
    advance(cx, 200);
    assert!(has_toggle(cx));
    run(cx, &window, &workspace, Command::ToggleHtmlOutline);
    let tab = cx.update(|cx| {
        let ws = workspace.read(cx);
        let tab = ws.state.current();
        assert_eq!(ws.html_outline_state(tab), (true, true));
        tab
    });
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| ws.jump_to_html_heading(tab, 1, w, cx))
        })
        .unwrap();
    cx.run_until_parked();
    let cursor = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let ws = workspace.read(cx);
            let p = ws.views[&tab].as_editor().unwrap().read(cx);
            let p = p.cursor_position();
            (p.line, p.character)
        })
    };
    assert_eq!(cursor(cx), (2, 2));

    run(cx, &window, &workspace, Command::EditHtmlSource);
    assert!(!has_toggle(cx), "source view has no drawer");
    let text = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let ws = workspace.read(cx);
            let omni_core::Resource::Editor(doc) = ws.state.tabs()[&tab].resource else {
                panic!()
            };
            ws.buffers.get(doc).unwrap().text().to_owned()
        })
    };
    run(cx, &window, &workspace, Command::HtmlEntityDecode);
    assert_eq!(text(cx), "<h1>A</h1>\n<p>x</p>\n  <h2>B & C</h2>\n");
    run(cx, &window, &workspace, Command::HtmlEntityEncode);
    assert!(text(cx).starts_with("&lt;h1&gt;A&lt;/h1&gt;"));
}
