//! Windowed regression tests for flows that cross the workspace: closing and
//! reopening, renaming, undoing and re-opening files.

use std::path::{Path, PathBuf};

use gpui::{AppContext as _, Entity, TestAppContext};
use gpui_component::Root;
use omni_core::{Session, Store};

use crate::commands::Command;
use crate::{Database, Preferences, Workspace};

struct Harness {
    window: gpui::WindowHandle<Root>,
    workspace: Entity<Workspace>,
    dir: tempfile::TempDir,
}

fn harness(cx: &mut TestAppContext) -> Harness {
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(Store::open(Path::new(":memory:")).unwrap()));
        crate::commands::install(cx);
        let id = cx.global::<Database>().0.insert(&Session::default());
        assert_eq!(id.unwrap(), 1, "the window's session row");
    });
    let mut opened = None;
    let window = cx.add_window(|window, cx| {
        let workspace = cx.new(|cx| Workspace::new(1, Session::default(), vec![], window, cx));
        opened = Some(workspace.clone());
        Root::new(workspace, window, cx)
    });
    cx.run_until_parked();
    Harness {
        window,
        workspace: opened.unwrap(),
        dir: tempfile::tempdir().unwrap(),
    }
}

impl Harness {
    fn update<R>(
        &self,
        cx: &mut TestAppContext,
        f: impl FnOnce(&mut Workspace, &mut gpui::Window, &mut gpui::Context<Workspace>) -> R,
    ) -> R {
        let result = self
            .window
            .update(cx, |_, w, cx| {
                self.workspace.update(cx, |ws, cx| f(ws, w, cx))
            })
            .unwrap();
        cx.run_until_parked();
        result
    }

    fn run(&self, cx: &mut TestAppContext, command: Command) {
        self.update(cx, |ws, w, cx| ws.run(command, w, cx));
    }

    fn file(&self, name: &str, contents: impl AsRef<[u8]>) -> PathBuf {
        let path = self.dir.path().canonicalize().unwrap().join(name);
        std::fs::write(&path, contents).unwrap();
        path
    }

    fn open(&self, cx: &mut TestAppContext, path: &Path) {
        self.update(cx, |ws, w, cx| {
            ws.open_paths(vec![path.to_path_buf()], w, cx)
        });
    }

    fn keys(&self, cx: &mut TestAppContext, keys: &str) {
        let mut visual = gpui::VisualTestContext::from_window(self.window.into(), cx);
        visual.update(|w, cx| w.draw(cx).clear(cx));
        for key in keys.split(' ') {
            visual.update(|w, cx| {
                w.dispatch_keystroke(crate::commands::parse_keystroke(key).unwrap(), cx);
            });
            visual.run_until_parked();
        }
    }

    /// The active editor's text and caret.
    fn editor(&self, cx: &mut TestAppContext) -> (String, usize) {
        self.workspace.read_with(cx, |ws, cx| {
            let input = ws.views[&ws.state.current()].as_editor().expect("editor");
            let input = input.read(cx);
            (input.value().to_string(), input.cursor())
        })
    }
}

#[gpui::test]
fn saving_a_reopened_draft_refuses_when_the_file_changed_meanwhile(cx: &mut TestAppContext) {
    let h = harness(cx);
    let path = h.file("note.txt", "original\n");
    h.open(cx, &path);
    h.keys(cx, "x");
    h.run(cx, Command::Close);
    cx.simulate_prompt_answer("Discard");
    cx.run_until_parked();

    std::fs::write(&path, "changed elsewhere\n").unwrap();
    h.run(cx, Command::ReopenClosedTab);
    assert_eq!(h.editor(cx).0, "xoriginal\n");
    h.run(cx, Command::Save);

    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "changed elsewhere\n"
    );
    h.workspace.read_with(cx, |ws, cx| {
        assert!(ws.dirty(ws.state.current(), cx), "the draft stays unsaved");
        assert_eq!(
            ws.toasts.toasts().last().unwrap().text,
            "Cannot save note.txt: File changed on disk. Save As to keep both versions."
        );
    });
}

#[gpui::test]
fn saving_a_reopened_draft_works_when_the_file_did_not_change(cx: &mut TestAppContext) {
    let h = harness(cx);
    let path = h.file("note.txt", "original\n");
    h.open(cx, &path);
    h.keys(cx, "x");
    h.run(cx, Command::Close);
    cx.simulate_prompt_answer("Discard");
    cx.run_until_parked();
    h.run(cx, Command::ReopenClosedTab);
    h.run(cx, Command::Save);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "xoriginal\n");
}

/// Session restore keeps its own baseline beside each draft.
#[gpui::test]
fn a_restored_session_draft_also_refuses_to_overwrite(cx: &mut TestAppContext) {
    let h = harness(cx);
    let path = h.file("note.txt", "original\n");
    h.open(cx, &path);
    h.keys(cx, "x");
    let session = h.update(cx, |ws, _, cx| {
        ws.persist(cx);
        cx.global::<Database>().0.load().unwrap().remove(0).1
    });
    std::fs::write(&path, "changed elsewhere\n").unwrap();
    let mut opened = None;
    let window = cx.add_window(|window, cx| {
        let workspace = cx.new(|cx| Workspace::new(1, session, vec![], window, cx));
        opened = Some(workspace.clone());
        Root::new(workspace, window, cx)
    });
    cx.run_until_parked();
    let restored = Harness {
        window,
        workspace: opened.unwrap(),
        dir: tempfile::tempdir().unwrap(),
    };
    assert_eq!(restored.editor(cx).0, "xoriginal\n");
    restored.run(cx, Command::Save);
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "changed elsewhere\n"
    );
}

/// Under the real keymap, where ⌘A is an app command.
#[gpui::test]
fn renaming_in_the_explorer_keeps_the_extension(cx: &mut TestAppContext) {
    let h = harness(cx);
    let path = h.file("report.txt", "x");
    let root = path.parent().unwrap().to_path_buf();
    h.update(cx, |ws, w, cx| {
        if !ws.state.explorer() {
            ws.run(Command::Explorer, w, cx);
        }
        ws.explorer.update(cx, |files, cx| files.add_root(root, cx));
    });
    let explorer = h.workspace.read_with(cx, |ws, _| ws.explorer.clone());
    h.update(cx, |_, w, cx| {
        explorer.update(cx, |files, cx| {
            files.run_verb(Command::RenameFile, path.clone(), w, cx)
        });
    });
    h.keys(cx, "n");
    explorer.read_with(cx, |files, cx| {
        assert_eq!(files.inline_input_for_test().read(cx).value(), "n.txt");
    });
}

#[gpui::test]
fn renaming_a_tab_keeps_the_extension(cx: &mut TestAppContext) {
    let h = harness(cx);
    let path = h.file("report.txt", "x");
    h.open(cx, &path);
    h.update(cx, |ws, w, cx| {
        let id = ws.state.current();
        ws.run(Command::RenameTab(id), w, cx);
    });
    h.keys(cx, "n");
    h.workspace.read_with(cx, |ws, cx| {
        let rename = ws.inline_rename.as_ref().expect("still renaming");
        assert_eq!(rename.input.read(cx).value(), "n.txt");
    });
}

/// A plain move stands in for the Trash, whose inverse is the same move back,
/// so the real Trash is never touched.
#[gpui::test]
fn command_z_undoes_a_file_operation_only_while_the_explorer_has_focus(cx: &mut TestAppContext) {
    let h = harness(cx);
    let trashed = h.file("gone.txt", "x");
    let original = trashed.with_file_name("back.txt");
    let note = h.file("note.txt", "note");
    h.open(cx, &note);
    h.keys(cx, "x");
    let explorer = h.workspace.read_with(cx, |ws, _| ws.explorer.clone());
    h.update(cx, |ws, w, cx| {
        if !ws.state.explorer() {
            ws.run(Command::Explorer, w, cx);
        }
        explorer.update(cx, |files, _| {
            files.push_undo_move_entry_for_test(trashed.clone(), original.clone());
        });
    });

    h.update(cx, |ws, w, cx| {
        let input = ws.views[&ws.state.current()].focus_handle(cx).unwrap();
        w.focus(&input, cx);
    });
    h.keys(cx, "cmd-z");
    assert_eq!(h.editor(cx).0, "note", "the editor keeps its own undo");
    assert!(trashed.exists());

    h.update(cx, |ws, w, cx| {
        let list = ws.explorer_focus(cx);
        w.focus(&list, cx);
    });
    h.keys(cx, "cmd-z");
    assert!(original.exists() && !trashed.exists());
}

#[gpui::test]
fn undo_and_redo_put_the_caret_where_the_text_changed(cx: &mut TestAppContext) {
    let h = harness(cx);
    let path = h.file("note.txt", "one\ntwo\n");
    h.open(cx, &path);
    h.keys(cx, "a b c");
    assert_eq!(h.editor(cx), ("abcone\ntwo\n".into(), 3));
    h.keys(cx, "cmd-z");
    assert_eq!(h.editor(cx), ("abone\ntwo\n".into(), 2));
    // The caret moved away; undo still returns to the change.
    h.keys(cx, "down cmd-z");
    assert_eq!(h.editor(cx), ("aone\ntwo\n".into(), 1));
    h.keys(cx, "cmd-shift-z");
    assert_eq!(h.editor(cx), ("abone\ntwo\n".into(), 2));
}

#[gpui::test]
fn opening_an_open_image_again_activates_its_tab(cx: &mut TestAppContext) {
    let h = harness(cx);
    let image = h.file("a.png", "");
    image::RgbImage::new(8, 4).save(&image).unwrap();
    let note = h.file("note.txt", "note");
    let tabs = |cx: &mut TestAppContext| h.workspace.read_with(cx, |ws, _| ws.state.tabs().len());
    h.open(cx, &image);
    let shown = h.workspace.read_with(cx, |ws, _| ws.state.current());
    h.open(cx, &note);
    let before = tabs(cx);
    h.open(cx, &image);
    assert_eq!(tabs(cx), before);
    assert_eq!(h.workspace.read_with(cx, |ws, _| ws.state.current()), shown);
    h.run(cx, Command::DuplicateTab);
    assert_eq!(tabs(cx), before + 1, "asking for a second tab still works");
}

#[gpui::test]
fn splitting_keeps_the_left_panes_active_tab_in_view(cx: &mut TestAppContext) {
    let h = harness(cx);
    for i in 0..8 {
        let path = h.file(&format!("document-{i}.txt"), "x");
        h.open(cx, &path);
    }
    let draw = |cx: &mut TestAppContext| {
        for _ in 0..4 {
            let mut visual = gpui::VisualTestContext::from_window(h.window.into(), cx);
            visual.update(|w, cx| w.draw(cx).clear(cx));
            visual.run_until_parked();
        }
    };
    draw(cx);
    let (pane, tab) = h
        .workspace
        .read_with(cx, |ws, _| (ws.state.active(), ws.state.current()));
    h.run(cx, Command::SplitRight);
    draw(cx);
    h.workspace.read_with(cx, |ws, _| {
        assert_eq!(ws.state.layout().panes().len(), 2);
        assert_eq!(ws.state.layout().pane(pane).active, tab);
        let (tab, strip) = ws.painted_tab(pane, tab);
        assert!(
            tab.left() >= strip.left() - gpui::px(1.)
                && tab.right() <= strip.right() + gpui::px(1.),
            "{tab:?} outside {strip:?}"
        );
    });
}

#[gpui::test]
fn the_tab_menu_shows_keys_beside_each_title_not_the_title_again(cx: &mut TestAppContext) {
    let h = harness(cx);
    let items = h.update(cx, |ws, w, _| {
        let id = ws.state.current();
        let tab = ws.state.tab(id).unwrap().clone();
        crate::tab_menu::build_tab_menu(&tab, id, true, &mut |command| {
            crate::commands::resolved_shortcut(*command, w)
        })
        .items()
        .map(|item| (item.label.to_string(), item.shortcut.clone()))
        .collect::<Vec<_>>()
    });
    let keys = |label: &str| items.iter().find(|(l, _)| l == label).unwrap().1.clone();
    assert_eq!(keys("Close Tab").as_deref(), Some("⌘W"));
    assert_eq!(keys("Close Others"), None);
    for (label, shortcut) in &items {
        assert!(!shortcut.as_deref().unwrap_or_default().contains(label));
    }
}

#[gpui::test]
fn the_toast_button_is_readable_in_both_appearances(cx: &mut TestAppContext) {
    use gpui_component::ActiveTheme as _;
    cx.update(gpui_component::init);
    for appearance in [omni_core::Appearance::Light, omni_core::Appearance::Dark] {
        let settings = omni_core::Settings {
            appearance,
            ..Default::default()
        };
        cx.update(|cx| {
            crate::settings_panel::apply(&settings, cx);
            let theme = cx.theme();
            let text = crate::ui::toast_action_color(theme);
            let ratio = crate::markdown::contrast_ratio(text, theme.popover);
            assert!(ratio >= 4.5, "{appearance:?}: {ratio}");
        });
    }
}

/// Replace every `from` under `h`'s folder, as the ⇧⌘F panel does.
fn replace_across_roots(h: &Harness, cx: &mut TestAppContext, from: &str, to: &str) {
    use crate::commands::Overlay;
    use crate::find_roots::FindRootsPanel;
    let root = h.dir.path().canonicalize().unwrap();
    h.update(cx, |ws, w, cx| {
        ws.explorer.update(cx, |files, cx| files.add_root(root, cx));
        ws.run(Command::FindAcrossRoots, w, cx);
        let Some(Overlay::FindRoots(panel)) = ws.overlay() else {
            panic!("the panel is open");
        };
        let (search, replace) = (panel.search.clone(), panel.replace.clone());
        search.update(cx, |input, cx| input.set_value(from.to_owned(), w, cx));
        replace.update(cx, |input, cx| input.set_value(to.to_owned(), w, cx));
        FindRootsPanel::start_scan(ws, cx);
    });
    h.update(cx, |ws, w, cx| FindRootsPanel::replace_all(ws, w, cx));
}

#[gpui::test]
fn replacing_in_an_unopened_file_leaves_a_tab_to_save(cx: &mut TestAppContext) {
    let h = harness(cx);
    let path = h.file("note.txt", "one needle\n");
    let before = h.workspace.read_with(cx, |ws, _| ws.state.current());
    replace_across_roots(&h, cx, "needle", "pin");

    assert_eq!(std::fs::read_to_string(&path).unwrap(), "one needle\n");
    let tab = h.workspace.read_with(cx, |ws, cx| {
        assert_eq!(ws.state.current(), before, "the panel stays over its tab");
        assert!(ws.exit_risk(cx).any(), "closing and quitting ask");
        let tab = ws.state.tab_for_path(&path).expect("a tab for the draft");
        assert!(ws.dirty(tab, cx));
        tab
    });
    h.update(cx, |ws, w, cx| {
        ws.dismiss_overlay();
        ws.activate(tab, w, cx);
    });
    assert_eq!(h.editor(cx).0, "one pin\n");
    h.run(cx, Command::Save);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "one pin\n");
}

/// A restored tab that was never shown keeps its draft in the session only.
#[gpui::test]
fn replacing_keeps_a_draft_that_is_not_loaded_yet(cx: &mut TestAppContext) {
    let h = harness(cx);
    let path = h.file("note.txt", "one needle\n");
    let doc = h.update(cx, |ws, _, _| {
        let doc = ws.state.create_document(path.clone());
        let draft = ("my needle".to_owned(), "one needle\n".to_owned());
        ws.state.set_doc_recovery(doc, Some(draft));
        ws.state.show_document(doc);
        doc
    });
    replace_across_roots(&h, cx, "needle", "pin");
    h.workspace.read_with(cx, |ws, _| {
        let draft = ws.state.doc(doc).unwrap().recovery.as_ref().unwrap();
        assert_eq!(draft.0, "my needle");
        assert!(!ws.has_live_buffer(doc));
    });
}

/// Type into `path`'s editor, discard, look at the file in a viewer, and
/// expect Reopen Closed Tab to bring the typed text back.
fn reopen_a_draft_beside_a_viewer(
    cx: &mut TestAppContext,
    name: &str,
    contents: &str,
    viewer: omni_core::ViewerKind,
) {
    let h = harness(cx);
    let path = h.file(name, contents);
    h.update(cx, |ws, w, cx| {
        let doc = ws.state.create_document(path.clone());
        ws.add(omni_core::Resource::Editor(doc), false, w, cx);
    });
    h.update(cx, |ws, w, cx| {
        let input = ws.views[&ws.state.current()].as_editor().unwrap().clone();
        input.update(cx, |input, cx| input.insert("draft", w, cx));
    });
    assert!(h.editor(cx).0.contains("draft"));
    h.run(cx, Command::Close);
    cx.simulate_prompt_answer("Discard");
    cx.run_until_parked();

    let resource = omni_core::Resource::Media {
        path: path.clone(),
        state: omni_core::MediaState::for_kind(viewer),
    };
    h.update(cx, |ws, w, cx| ws.add(resource, false, w, cx));
    let shown = h.workspace.read_with(cx, |ws, _| ws.state.current());
    h.run(cx, Command::ReopenClosedTab);
    assert!(h.editor(cx).0.contains("draft"));
    h.workspace.read_with(cx, |ws, cx| {
        assert_ne!(ws.state.current(), shown);
        assert!(ws.state.tab(shown).is_some(), "the viewer stays open");
        assert!(ws.dirty(ws.state.current(), cx));
    });
}

#[gpui::test]
fn a_discarded_score_draft_reopens_beside_its_viewer(cx: &mut TestAppContext) {
    let score = "<?xml version=\"1.0\"?>\n<score-partwise version=\"4.0\"><part-list>\
        <score-part id=\"P1\"><part-name>A</part-name></score-part></part-list>\
        <part id=\"P1\"><measure number=\"1\"/></part></score-partwise>\n";
    reopen_a_draft_beside_a_viewer(cx, "hymn.musicxml", score, omni_core::ViewerKind::Score);
}

#[gpui::test]
fn a_discarded_text_draft_reopens_beside_its_viewer(cx: &mut TestAppContext) {
    reopen_a_draft_beside_a_viewer(cx, "table.csv", "a,b\n1,2\n", omni_core::ViewerKind::Sheet);
}

#[gpui::test]
fn pinning_and_unpinning_keep_the_active_tab_in_view(cx: &mut TestAppContext) {
    let h = harness(cx);
    for i in 0..16 {
        let path = h.file(&format!("a-long-document-name-{i}.txt"), "x");
        h.open(cx, &path);
    }
    let assert_in_view = |cx: &mut TestAppContext| {
        for _ in 0..4 {
            let mut visual = gpui::VisualTestContext::from_window(h.window.into(), cx);
            visual.update(|w, cx| w.draw(cx).clear(cx));
            visual.run_until_parked();
        }
        h.workspace.read_with(cx, |ws, _| {
            let (tab, strip) = ws.painted_tab(ws.state.active(), ws.state.current());
            assert!(
                tab.left() >= strip.left() - gpui::px(1.)
                    && tab.right() <= strip.right() + gpui::px(1.),
                "{tab:?} outside {strip:?}"
            );
        });
    };
    assert_in_view(cx);
    h.run(cx, Command::Pin);
    assert_in_view(cx);
    h.run(cx, Command::Pin);
    assert_in_view(cx);
}
