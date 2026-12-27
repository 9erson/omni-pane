//! Quitting asks for the same unsaved work closing the window asks for.

use gpui::{AppContext as _, Entity, TestAppContext};
use omni_core::Store;
use std::path::{Path, PathBuf};

use super::*;
use crate::commands::Command;
use crate::viewer_commands::{ImageViewCommand, SheetCommand, ViewerCommand};
use crate::{Database, Preferences};

thread_local! {
    /// Stands in for a sheet AppKit has put up.
    pub(super) static SHEET: Cell<bool> = const { Cell::new(false) };
}

struct Harness {
    window: gpui::WindowHandle<gpui_component::Root>,
    workspace: Entity<Workspace>,
    dir: tempfile::TempDir,
}

fn open(cx: &mut TestAppContext, name: &str, contents: &[u8]) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join(name);
    std::fs::write(&path, contents).unwrap();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(Store::open(Path::new(":memory:")).unwrap()));
        crate::commands::install(cx);
    });
    let (window, workspace) = window(cx, vec![path]);
    Harness {
        window,
        workspace,
        dir,
    }
}

fn window(
    cx: &mut TestAppContext,
    paths: Vec<PathBuf>,
) -> (gpui::WindowHandle<gpui_component::Root>, Entity<Workspace>) {
    let mut opened = None;
    let window = cx.add_window(|window, cx| {
        let workspace =
            cx.new(|cx| Workspace::new(1, omni_core::Session::default(), paths, window, cx));
        opened = Some(workspace.clone());
        gpui_component::Root::new(workspace, window, cx)
    });
    cx.run_until_parked();
    (window, opened.unwrap())
}

impl Harness {
    fn run(&self, cx: &mut TestAppContext, command: Command) {
        self.window
            .update(cx, |_, w, cx| {
                self.workspace.update(cx, |ws, cx| ws.run(command, w, cx))
            })
            .unwrap();
        cx.run_until_parked();
    }

    fn sheet(&self, cx: &mut TestAppContext, command: SheetCommand) {
        self.run(cx, Command::Viewer(ViewerCommand::Sheet(command)));
    }

    /// Type `a` into the first cell, without committing it.
    fn type_into_cell(&self, cx: &mut TestAppContext) {
        self.sheet(cx, SheetCommand::ToggleEdit);
        self.window
            .update(cx, |_, w, cx| {
                let ws = self.workspace.read(cx);
                let sheet = ws.views[&ws.state.current()].as_sheet().unwrap().clone();
                let focus = sheet.read(cx).grid_focus_for_test();
                w.focus(&focus, cx);
            })
            .unwrap();
        self.key(cx, "a");
    }

    fn key(&self, cx: &mut TestAppContext, key: &str) {
        crate::untyped(self.window)
            .update(cx, |_, w, cx| {
                w.dispatch_keystroke(crate::commands::parse_keystroke(key).unwrap(), cx);
            })
            .unwrap();
        cx.run_until_parked();
    }
}

#[gpui::test]
fn quitting_with_nothing_at_stake_does_not_ask(cx: &mut TestAppContext) {
    let h = open(cx, "a.csv", b"Name,Qty\nWidget,4\n");
    h.run(cx, Command::Quit);
    assert!(!cx.has_pending_prompt());
    assert!(approved());
}

#[gpui::test]
fn quitting_asks_before_discarding_a_cell_edit(cx: &mut TestAppContext) {
    let h = open(cx, "a.csv", b"Name,Qty\nWidget,4\n");
    h.type_into_cell(cx);
    h.key(cx, "enter");

    h.run(cx, Command::Quit);
    let (_, detail) = cx.pending_prompt().expect("quit prompt");
    assert!(detail.contains("will be lost"), "{detail}");
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert!(!approved());

    h.run(cx, Command::Quit);
    cx.simulate_prompt_answer("Discard");
    cx.run_until_parked();
    assert!(approved());
}

#[gpui::test]
fn a_cell_still_being_typed_counts_as_unsaved(cx: &mut TestAppContext) {
    let h = open(cx, "a.csv", b"Name,Qty\nWidget,4\n");
    h.type_into_cell(cx);
    h.run(cx, Command::Quit);
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();

    h.run(cx, Command::Save);
    let path = h.dir.path().join("a.csv");
    assert_eq!(std::fs::read(path).unwrap(), b"a,Qty\nWidget,4\n");
    h.run(cx, Command::Quit);
    assert!(!cx.has_pending_prompt(), "saving covered the typed cell");
}

#[gpui::test]
fn quitting_asks_for_edits_in_another_window(cx: &mut TestAppContext) {
    let h = open(cx, "a.csv", b"Name,Qty\nWidget,4\n");
    let path = h.dir.path().canonicalize().unwrap().join("b.png");
    image::RgbImage::new(8, 4).save(&path).unwrap();
    let (other, workspace) = window(cx, vec![path]);
    other
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| {
                ws.run(
                    Command::Viewer(ViewerCommand::Image(ImageViewCommand::RotateViewCw)),
                    w,
                    cx,
                )
            })
        })
        .unwrap();
    cx.run_until_parked();
    h.run(cx, Command::Quit);
    let (_, detail) = cx.pending_prompt().expect("quit prompt");
    assert!(detail.contains("will be lost"), "{detail}");
}

#[gpui::test]
fn closing_and_quitting_warn_about_the_same_edits(cx: &mut TestAppContext) {
    let h = open(cx, "a.csv", b"Name,Qty\nWidget,4\n");
    h.type_into_cell(cx);
    h.key(cx, "enter");
    h.window
        .update(cx, |_, w, cx| {
            h.workspace.update(cx, |ws, cx| ws.close_window(w, cx));
        })
        .unwrap();
    let (_, closing) = cx.pending_prompt().expect("close prompt");
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    h.run(cx, Command::Quit);
    let (_, quitting) = cx.pending_prompt().expect("quit prompt");
    assert_eq!(closing, quitting);
}

impl Harness {
    fn close_window(&self, cx: &mut TestAppContext) {
        self.window
            .update(cx, |_, w, cx| {
                self.workspace.update(cx, |ws, cx| ws.close_window(w, cx));
            })
            .unwrap();
        cx.run_until_parked();
    }

    fn edited(cx: &mut TestAppContext) -> Self {
        let h = open(cx, "a.csv", b"Name,Qty\nWidget,4\n");
        h.type_into_cell(cx);
        h.key(cx, "enter");
        h
    }

    fn on_disk(&self) -> Vec<u8> {
        std::fs::read(self.dir.path().join("a.csv")).unwrap()
    }

    fn set_read_only(&self, read_only: bool) {
        let path = self.dir.path().join("a.csv");
        let mut permissions = std::fs::metadata(&path).unwrap().permissions();
        permissions.set_readonly(read_only);
        std::fs::set_permissions(path, permissions).unwrap();
    }
}

#[gpui::test]
fn closing_a_window_can_save_its_viewer_edits(cx: &mut TestAppContext) {
    let h = Harness::edited(cx);
    h.close_window(cx);
    cx.simulate_prompt_answer("Save");
    cx.run_until_parked();
    assert_eq!(h.on_disk(), b"a,Qty\nWidget,4\n");
    assert!(cx.windows().is_empty(), "the window closed once saved");
}

#[gpui::test]
fn a_failed_save_keeps_the_window_and_its_edits(cx: &mut TestAppContext) {
    let h = Harness::edited(cx);
    let path = h.dir.path().join("a.csv");
    std::fs::write(&path, b"changed elsewhere\n").unwrap();
    h.close_window(cx);
    cx.simulate_prompt_answer("Save");
    cx.run_until_parked();
    assert_eq!(h.on_disk(), b"changed elsewhere\n");
    assert_eq!(cx.windows().len(), 1);
    assert!(
        h.workspace
            .read_with(cx, |ws, cx| ws.exit_risk(cx).discarded)
    );

    h.run(cx, Command::Quit);
    cx.simulate_prompt_answer("Save");
    cx.run_until_parked();
    assert!(!approved(), "a quit stops as well");
}

#[gpui::test]
fn quitting_can_save_every_windows_edits(cx: &mut TestAppContext) {
    let h = Harness::edited(cx);
    h.run(cx, Command::Quit);
    cx.simulate_prompt_answer("Save");
    cx.run_until_parked();
    assert_eq!(h.on_disk(), b"a,Qty\nWidget,4\n");
    assert!(approved());
}

#[gpui::test]
fn a_viewer_save_asks_before_overwriting_a_read_only_file(cx: &mut TestAppContext) {
    let h = Harness::edited(cx);
    h.set_read_only(true);
    h.run(cx, Command::Save);
    let (title, _) = cx.pending_prompt().expect("read-only prompt");
    assert_eq!(title, "“a.csv” is read-only");
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert_eq!(h.on_disk(), b"Name,Qty\nWidget,4\n");
    assert!(
        h.workspace
            .read_with(cx, |ws, cx| ws.exit_risk(cx).discarded)
    );

    h.run(cx, Command::Save);
    cx.simulate_prompt_answer("Overwrite");
    cx.run_until_parked();
    assert_eq!(h.on_disk(), b"a,Qty\nWidget,4\n");
    let mode = std::fs::metadata(h.dir.path().join("a.csv")).unwrap();
    assert!(mode.permissions().readonly(), "it stays read-only");
    h.set_read_only(false);
}

#[cfg(target_os = "macos")]
/// Dock → Quit reaches the app only through the delegate.
#[gpui::test]
fn macos_asking_to_terminate_meets_the_same_prompt(cx: &mut TestAppContext) {
    install_delegate_hook();
    let class = AnyClass::get(c"GPUIApplicationDelegate").expect("GPUI's delegate class");
    assert!(
        class
            .instance_method(sel!(applicationShouldTerminate:))
            .is_some()
    );

    let h = open(cx, "a.csv", b"Name,Qty\nWidget,4\n");
    cx.update(|cx| attach(cx));
    track_window(h.window.into());
    let terminate = || unsafe {
        should_terminate(
            std::ptr::null_mut(),
            sel!(applicationShouldTerminate:),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(
        terminate(),
        TERMINATE_NOW,
        "a clean app never holds up logout"
    );

    h.type_into_cell(cx);
    h.key(cx, "enter");
    assert_eq!(terminate(), TERMINATE_CANCEL);
    cx.run_until_parked();
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer("Discard");
    cx.run_until_parked();
    assert_eq!(terminate(), TERMINATE_NOW);
    APP.set(None);
}

#[gpui::test]
fn quitting_does_not_stack_a_prompt_on_another_sheet(cx: &mut TestAppContext) {
    let h = open(cx, "a.csv", b"Name,Qty\nWidget,4\n");
    h.type_into_cell(cx);
    h.key(cx, "enter");

    SHEET.set(true);
    h.run(cx, Command::Quit);
    assert!(!cx.has_pending_prompt() && !approved());

    SHEET.set(false);
    h.run(cx, Command::Quit);
    assert!(cx.has_pending_prompt(), "the next quit asks again");
}

#[gpui::test]
fn a_quit_prompt_that_vanished_does_not_block_the_next(cx: &mut TestAppContext) {
    let h = open(cx, "a.csv", b"Name,Qty\nWidget,4\n");
    h.type_into_cell(cx);
    h.key(cx, "enter");
    let prompts = |cx: &mut TestAppContext| {
        let mut count = 0;
        while cx.has_pending_prompt() {
            cx.simulate_prompt_answer("Cancel");
            count += 1;
        }
        cx.run_until_parked();
        count
    };
    h.run(cx, Command::Quit);
    h.run(cx, Command::Quit);
    assert_eq!(prompts(cx), 1, "a prompt that is coming up is waited for");

    let age = || {
        let mut asking = ASKING.get().unwrap();
        asking.since -= 2 * SHEET_DELAY;
        ASKING.set(Some(asking));
    };
    h.run(cx, Command::Quit);
    age();
    SHEET.set(true);
    h.run(cx, Command::Quit);
    SHEET.set(false);
    h.run(cx, Command::Quit);
    assert_eq!(prompts(cx), 2, "asked again only once the sheet was gone");
}
