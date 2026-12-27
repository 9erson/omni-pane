//! Saving an editor when the file on disk is not what the document knows:
//! conflicts, deleted and read-only files, Save As over an existing file, and
//! the encoding details an edit must not disturb.

use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui::{AppContext as _, Entity, TestAppContext};
use gpui_component::Root;
use omni_core::{Id, Resource, Store};

use crate::commands::Command;
use crate::{Database, Preferences, Workspace};

struct Harness {
    window: gpui::WindowHandle<Root>,
    workspace: Entity<Workspace>,
    dir: tempfile::TempDir,
}

/// A window with a tab for each file; the first is active and focused.
fn harness(files: &[(&str, &str)], cx: &mut TestAppContext) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let paths: Vec<PathBuf> = files
        .iter()
        .map(|(name, text)| {
            let path = dir.path().join(name);
            std::fs::write(&path, text).unwrap();
            path
        })
        .collect();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(Store::open(Path::new(":memory:")).unwrap()));
        crate::commands::install(cx);
    });
    let mut slot = None;
    let window = cx.add_window(|window, cx| {
        let workspace =
            cx.new(|cx| Workspace::new(1, omni_core::Session::default(), paths, window, cx));
        slot = Some(workspace.clone());
        Root::new(workspace, window, cx)
    });
    cx.run_until_parked();
    let harness = Harness {
        window,
        workspace: slot.unwrap(),
        dir,
    };
    // Every tab gets its buffer and watcher.
    for (name, _) in files.iter().rev() {
        harness.show(name, cx);
    }
    harness
}

impl Harness {
    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn disk(&self, name: &str) -> String {
        std::fs::read_to_string(self.path(name)).unwrap()
    }

    fn tab(&self, name: &str, cx: &mut TestAppContext) -> (Id, Id) {
        let path = self.path(name).canonicalize().unwrap_or(self.path(name));
        self.workspace.read_with(cx, |ws, _| {
            ws.state
                .tabs()
                .iter()
                .find_map(|(&tab, entry)| match entry.resource {
                    Resource::Editor(doc) => {
                        let own = ws.state.doc(doc)?.path.as_ref()?;
                        (own.file_name() == path.file_name()).then_some((tab, doc))
                    }
                    _ => None,
                })
                .expect("an editor tab")
        })
    }

    fn show(&self, name: &str, cx: &mut TestAppContext) {
        let (tab, _) = self.tab(name, cx);
        self.window
            .update(cx, |_, w, cx| {
                self.workspace.update(cx, |ws, cx| ws.activate(tab, w, cx))
            })
            .unwrap();
        cx.run_until_parked();
    }

    fn shown(&self, cx: &mut TestAppContext) -> Id {
        self.workspace.read_with(cx, |ws, _| ws.state.current())
    }

    fn text(&self, name: &str, cx: &mut TestAppContext) -> String {
        let (_, doc) = self.tab(name, cx);
        self.workspace
            .read_with(cx, |ws, _| ws.buffers.text(doc).unwrap().to_owned())
    }

    fn dirty(&self, name: &str, cx: &mut TestAppContext) -> bool {
        let (_, doc) = self.tab(name, cx);
        self.workspace
            .read_with(cx, |ws, _| ws.buffer_is_dirty(doc))
    }

    /// The active editor's own text and caret.
    fn view(&self, cx: &mut TestAppContext) -> (String, usize) {
        self.workspace.read_with(cx, |ws, cx| {
            let (input, _) = ws.editor_tab(ws.state.current()).unwrap();
            let input = input.read(cx);
            (input.value().to_string(), input.cursor())
        })
    }

    fn select(&self, range: std::ops::Range<usize>, cx: &mut TestAppContext) {
        self.workspace.update(cx, |ws, cx| {
            let (input, _) = ws.editor_tab(ws.state.current()).unwrap();
            input.update(cx, |input, cx| input.set_selected_range(range, cx));
        });
        cx.run_until_parked();
    }

    fn keys(&self, keys: &str, cx: &mut TestAppContext) {
        cx.simulate_keystrokes(self.window.into(), keys);
        cx.run_until_parked();
    }

    fn run(&self, command: Command, cx: &mut TestAppContext) {
        self.window
            .update(cx, |_, w, cx| {
                self.workspace.update(cx, |ws, cx| ws.run(command, w, cx))
            })
            .unwrap();
        cx.run_until_parked();
    }

    fn save_as(&self, target: &Path, cx: &mut TestAppContext) {
        self.run(Command::SaveAs, cx);
        let target = target.to_owned();
        cx.simulate_new_path_selection(move |_| Some(target));
        cx.run_until_parked();
    }

    /// Let the watcher look at the disk once more.
    fn tick(&self, cx: &mut TestAppContext) {
        cx.executor().advance_clock(Duration::from_millis(1100));
        cx.run_until_parked();
    }
}

fn prompt_title(cx: &mut TestAppContext) -> String {
    cx.pending_prompt().expect("a prompt").0
}

#[gpui::test]
fn a_conflict_names_its_file_over_its_own_tab_and_reload_can_be_undone(cx: &mut TestAppContext) {
    let h = harness(&[("a.txt", "one"), ("b.txt", "other")], cx);
    h.keys("x", cx);
    h.show("b.txt", cx);
    std::fs::write(h.path("a.txt"), "theirs").unwrap();
    h.tick(cx);

    let (title, detail) = cx.pending_prompt().expect("a prompt");
    assert_eq!(title, "“a.txt” changed on disk");
    assert!(detail.contains("/a.txt "), "{detail}");
    assert_eq!(h.shown(cx), h.tab("a.txt", cx).0);

    cx.simulate_prompt_answer("Reload");
    cx.run_until_parked();
    assert_eq!(h.text("a.txt", cx), "theirs");
    assert!(!h.dirty("a.txt", cx));
    h.run(Command::Undo, cx);
    assert_eq!(h.text("a.txt", cx), "xone");
    assert_eq!(h.view(cx).0, "xone");
    assert!(h.dirty("a.txt", cx));
}

#[gpui::test]
fn two_conflicts_are_asked_one_after_the_other(cx: &mut TestAppContext) {
    let h = harness(&[("a.txt", "one"), ("b.txt", "two")], cx);
    h.keys("x", cx);
    h.show("b.txt", cx);
    h.keys("y", cx);
    for name in ["a.txt", "b.txt"] {
        std::fs::write(h.path(name), "theirs").unwrap();
    }
    h.tick(cx);
    let first = prompt_title(cx);
    let shown = h.shown(cx);
    h.tick(cx);
    assert_eq!(h.shown(cx), shown, "the tab stays under its question");
    cx.simulate_prompt_answer("Keep");
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt());
    h.tick(cx);
    assert_ne!(prompt_title(cx), first);
    assert_ne!(h.shown(cx), shown);
}

#[gpui::test]
fn after_keep_a_save_asks_and_then_replaces_the_file(cx: &mut TestAppContext) {
    let h = harness(&[("a.txt", "one")], cx);
    h.keys("x", cx);
    std::fs::write(h.path("a.txt"), "theirs").unwrap();
    h.tick(cx);
    cx.simulate_prompt_answer("Keep");
    cx.run_until_parked();
    assert_eq!(h.text("a.txt", cx), "xone");

    h.run(Command::Save, cx);
    assert_eq!(prompt_title(cx), "“a.txt” changed on disk");
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert_eq!(h.disk("a.txt"), "theirs");
    assert!(h.dirty("a.txt", cx));

    // Save As to the same name is the same conflict.
    h.save_as(&h.path("a.txt"), cx);
    assert_eq!(prompt_title(cx), "“a.txt” changed on disk");
    cx.simulate_prompt_answer("Replace");
    cx.run_until_parked();
    assert_eq!(h.disk("a.txt"), "xone");
    assert!(!h.dirty("a.txt", cx));
    h.tick(cx);
    assert!(!cx.has_pending_prompt());
}

#[gpui::test]
fn save_as_replaces_the_file_the_panel_asked_about(cx: &mut TestAppContext) {
    let h = harness(&[("a.txt", "one")], cx);
    std::fs::write(h.path("old.txt"), "old").unwrap();
    h.keys("x", cx);
    h.save_as(&h.path("old.txt"), cx);
    assert!(!cx.has_pending_prompt());
    assert_eq!(
        (h.disk("old.txt"), h.disk("a.txt")),
        ("xone".into(), "one".into())
    );
    assert!(!h.dirty("old.txt", cx));
}

#[gpui::test]
fn a_deleted_file_is_saved_back_to_its_path(cx: &mut TestAppContext) {
    let h = harness(&[("a.txt", "one")], cx);
    std::fs::remove_file(h.path("a.txt")).unwrap();
    h.tick(cx);
    h.run(Command::Save, cx);
    assert_eq!(h.disk("a.txt"), "one");

    std::fs::remove_file(h.path("a.txt")).unwrap();
    h.keys("x", cx);
    h.save_as(&h.path("a.txt"), cx);
    assert_eq!(h.disk("a.txt"), "xone");
    assert!(!h.dirty("a.txt", cx));
}

#[cfg(unix)]
#[gpui::test]
fn a_read_only_file_is_overwritten_only_when_the_user_says_so(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;
    let h = harness(&[("a.txt", "one")], cx);
    std::fs::set_permissions(h.path("a.txt"), std::fs::Permissions::from_mode(0o444)).unwrap();
    h.tick(cx);
    h.keys("x", cx);
    h.run(Command::Save, cx);
    assert_eq!(prompt_title(cx), "“a.txt” is read-only");
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert_eq!(h.disk("a.txt"), "one");

    h.run(Command::Save, cx);
    cx.simulate_prompt_answer("Overwrite");
    cx.run_until_parked();
    assert_eq!(h.disk("a.txt"), "xone");
    assert!(!h.dirty("a.txt", cx));
}

#[gpui::test]
fn return_in_a_crlf_file_inserts_crlf_as_one_step(cx: &mut TestAppContext) {
    let h = harness(&[("a.txt", "  one\r\ntwo\r\n")], cx);
    h.select(4..4, cx);
    h.keys("enter z", cx);
    assert_eq!(h.view(cx), ("  on\r\n  ze\r\ntwo\r\n".into(), 9));
    assert_eq!(h.text("a.txt", cx), "  on\r\n  ze\r\ntwo\r\n");
    h.keys("cmd-z cmd-z", cx);
    assert_eq!(h.view(cx).0, "  one\r\ntwo\r\n");

    // From the end of a line, as the End key leaves it.
    h.select(5..5, cx);
    h.keys("cmd-right enter z", cx);
    assert_eq!(h.view(cx).0, "  one\r\n  z\r\ntwo\r\n");
}

#[gpui::test]
fn python_indent_follows_a_crlf_return(cx: &mut TestAppContext) {
    let h = harness(&[("a.py", "if x:\r\n")], cx);
    h.select(5..5, cx);
    h.keys("enter y", cx);
    assert_eq!(h.view(cx).0, "if x:\r\n    y\r\n");
}

#[gpui::test]
fn text_typed_at_the_start_goes_after_the_byte_order_mark(cx: &mut TestAppContext) {
    let h = harness(&[("a.txt", "\u{feff}one")], cx);
    h.keys("( a )", cx);
    assert_eq!(h.view(cx), ("\u{feff}(a)one".into(), 6));
    h.keys("cmd-up z", cx);
    assert_eq!(h.view(cx).0, "\u{feff}z(a)one");
    h.keys("cmd-a n", cx);
    assert_eq!(h.view(cx), ("\u{feff}n".into(), 4));
    h.run(Command::Save, cx);
    assert_eq!(h.disk("a.txt"), "\u{feff}n");
}

/// A scratch saved from its close prompt is written like any other editor:
/// a read-only file is replaced only when the user says so, and keeps its mode.
#[cfg(unix)]
#[gpui::test]
fn a_scratch_saved_on_close_asks_before_replacing_a_read_only_file(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;
    let h = harness(&[("a.txt", "one")], cx);
    let target = h.path("locked.txt");
    std::fs::write(&target, "old").unwrap();
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o444)).unwrap();
    h.run(Command::NewTab, cx);
    let scratch = h.shown(cx);
    h.keys("x", cx);

    h.run(Command::CloseTab(scratch), cx);
    cx.simulate_prompt_answer("Save");
    cx.run_until_parked();
    let chosen = target.clone();
    cx.simulate_new_path_selection(move |_| Some(chosen));
    cx.run_until_parked();
    assert_eq!(prompt_title(cx), "“locked.txt” is read-only");
    assert_eq!(h.disk("locked.txt"), "old");

    cx.simulate_prompt_answer("Overwrite");
    cx.run_until_parked();
    assert_eq!(h.disk("locked.txt"), "x");
    let mode = std::fs::metadata(&target).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o444);
    h.workspace
        .read_with(cx, |ws, _| assert!(ws.state.tab(scratch).is_none()));
}

/// Closing several tabs does not ask about the next one while a save is still
/// asking whether to replace a file.
#[gpui::test]
fn close_others_waits_for_each_overwrite_question(cx: &mut TestAppContext) {
    let h = harness(
        &[("a.txt", "one"), ("b.txt", "two"), ("c.txt", "three")],
        cx,
    );
    for name in ["a.txt", "b.txt"] {
        h.show(name, cx);
        h.keys("x", cx);
        std::fs::write(h.path(name), "theirs").unwrap();
    }
    let (kept, _) = h.tab("c.txt", cx);
    h.show("c.txt", cx);
    h.run(Command::CloseOthers(kept), cx);

    cx.simulate_prompt_answer("Save");
    cx.run_until_parked();
    assert_eq!(prompt_title(cx), "“a.txt” changed on disk");
    cx.simulate_prompt_answer("Replace");
    cx.run_until_parked();
    assert_eq!(h.disk("a.txt"), "xone");

    assert_eq!(prompt_title(cx), "Save changes before closing?");
    cx.simulate_prompt_answer("Save");
    cx.run_until_parked();
    assert_eq!(prompt_title(cx), "“b.txt” changed on disk");
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert_eq!(h.disk("b.txt"), "theirs");
    assert!(h.dirty("b.txt", cx));
}

#[gpui::test]
fn a_deleted_file_leaves_its_text_unsaved_until_it_is_back(cx: &mut TestAppContext) {
    let h = harness(&[("a.txt", "one"), ("b.txt", "other")], cx);
    let (tab, doc) = h.tab("a.txt", cx);
    let kept = |cx: &mut TestAppContext| {
        h.workspace.update(cx, |ws, cx| {
            ws.persist(cx);
            ws.state.doc(doc).unwrap().recovery.clone()
        })
    };
    let unsaved = |cx: &mut TestAppContext| {
        let quit_asks = |ws: &Workspace, cx: &gpui::App| ws.exit_risk(cx).recovered;
        h.workspace
            .read_with(cx, |ws, cx| (ws.dirty(tab, cx), quit_asks(ws, cx)))
    };
    h.tick(cx);
    assert_eq!((unsaved(cx), kept(cx)), ((false, false), None));

    std::fs::remove_file(h.path("a.txt")).unwrap();
    h.tick(cx);
    assert_eq!(unsaved(cx), (true, true));
    assert_eq!(kept(cx), Some(("one".into(), "one".into())));
    h.run(Command::Close, cx);
    assert_eq!(prompt_title(cx), "Save changes before closing?");
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();

    std::fs::write(h.path("a.txt"), "one").unwrap();
    h.tick(cx);
    assert_eq!((unsaved(cx), kept(cx)), ((false, false), None));

    // Moving it away is the same, and Save in the prompt writes it back.
    std::fs::rename(h.path("a.txt"), h.path("moved.txt")).unwrap();
    h.tick(cx);
    h.run(Command::Close, cx);
    cx.simulate_prompt_answer("Save");
    cx.run_until_parked();
    assert_eq!(h.disk("a.txt"), "one");
    h.workspace
        .read_with(cx, |ws, _| assert!(ws.state.tab(tab).is_none()));
}

#[gpui::test]
fn a_deleted_file_that_returns_changed_reloads_with_undo(cx: &mut TestAppContext) {
    let h = harness(&[("a.txt", "one")], cx);
    std::fs::remove_file(h.path("a.txt")).unwrap();
    h.tick(cx);
    assert!(h.dirty("a.txt", cx));
    std::fs::write(h.path("a.txt"), "theirs").unwrap();
    h.tick(cx);
    assert!(!cx.has_pending_prompt());
    assert_eq!(h.text("a.txt", cx), "theirs");
    assert!(!h.dirty("a.txt", cx));
    h.run(Command::Undo, cx);
    assert_eq!(h.text("a.txt", cx), "one");
}

/// The text kept for a missing file is unsaved in the next session too,
/// before and after its tab is first shown.
#[gpui::test]
fn text_of_a_missing_file_is_still_unsaved_after_a_restart(cx: &mut TestAppContext) {
    let h = harness(&[("a.txt", "one")], cx);
    let gone = h.path("gone.txt");
    let (tab, doc) = h.workspace.update(cx, |ws, _| {
        let doc = ws.state.create_document(gone.clone());
        ws.state
            .set_doc_recovery(doc, Some(("kept".into(), "kept".into())));
        ws.state.show_document(doc);
        (ws.state.tab_for_path(&gone).unwrap(), doc)
    });
    let dirty = |cx: &mut TestAppContext| h.workspace.read_with(cx, |ws, cx| ws.dirty(tab, cx));
    assert!(dirty(cx));
    h.show("gone.txt", cx);
    assert!(h.workspace.read_with(cx, |ws, _| ws.has_live_buffer(doc)));
    assert!(dirty(cx));
    h.run(Command::Save, cx);
    assert_eq!(h.disk("gone.txt"), "kept");
    assert!(!dirty(cx));
}
