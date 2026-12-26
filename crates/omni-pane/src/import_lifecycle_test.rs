//! What an unsaved import (#460) must never lose: its edits on Save As, its
//! unsaved mark across a relaunch, and the user's way to its copies.

use gpui::{AppContext, Entity, TestAppContext, WindowHandle};
use std::path::{Path, PathBuf};

use crate::clipboard_import::pasteboard_fixture;
use crate::commands::Command;
use crate::viewer_commands::{ImageViewCommand, ViewerCommand};
use crate::{Database, Preferences, Workspace};

struct Harness {
    window: WindowHandle<gpui_component::Root>,
    workspace: Entity<Workspace>,
}

fn install(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        let db = omni_core::Store::open(Path::new(":memory:")).unwrap();
        // The row the window's session saves into, as at launch.
        assert_eq!(db.insert(&omni_core::Session::default()).unwrap(), 1);
        cx.set_global(Database(db));
        crate::commands::install(cx);
    });
}

fn open(cx: &mut TestAppContext, session: omni_core::Session) -> Harness {
    let slot: std::rc::Rc<std::cell::RefCell<Option<Entity<Workspace>>>> = Default::default();
    let captured = slot.clone();
    let window = cx.add_window(|window, cx| {
        let workspace = cx.new(|cx| Workspace::new(1, session, vec![], window, cx));
        *captured.borrow_mut() = Some(workspace.clone());
        gpui_component::Root::new(workspace, window, cx)
    });
    cx.run_until_parked();
    let workspace = slot.borrow().clone().unwrap();
    Harness { window, workspace }
}

impl Harness {
    fn update<R>(
        &self,
        cx: &mut TestAppContext,
        update: impl FnOnce(&mut Workspace, &mut gpui::Window, &mut gpui::Context<Workspace>) -> R,
    ) -> R {
        let out = self
            .window
            .update(cx, |_, w, cx| {
                self.workspace.update(cx, |ws, cx| update(ws, w, cx))
            })
            .unwrap();
        cx.run_until_parked();
        out
    }

    fn run(&self, cx: &mut TestAppContext, command: Command) {
        self.update(cx, |ws, w, cx| ws.run(command, w, cx));
    }

    fn path(&self, cx: &TestAppContext) -> PathBuf {
        self.workspace
            .read_with(cx, |ws, _| ws.path(ws.state.current()).cloned().unwrap())
    }
}

/// A pasted 6×4 PNG, its pixels unique to this call.
fn import(cx: &mut TestAppContext) -> (Harness, PathBuf) {
    install(cx);
    static SERIAL: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
    let shade = SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(6, 4, image::Rgba([shade, 20, 30, 255]))
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    pasteboard_fixture(vec![("public.png".to_owned(), png.into_inner())]);
    let harness = open(cx, omni_core::Session::default());
    harness.run(cx, Command::NewFromClipboard);
    let staged = harness.path(cx);
    assert!(omni_core::clipboard_import::is_staged(&staged));
    (harness, staged)
}

/// Whether `staged` still holds what was pasted. Parallel tests share the
/// staging folder, so a freed `Untitled` name may already be another's.
fn holds(staged: &Path, pasted: &[u8]) -> bool {
    std::fs::read(staged).is_ok_and(|bytes| bytes == pasted)
}

fn folder(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("omni-460-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

const ROTATE: Command = Command::Viewer(ViewerCommand::Image(ImageViewCommand::RotateViewCw));

#[gpui::test]
fn saving_an_edited_image_import_keeps_the_edit(cx: &mut TestAppContext) {
    let (harness, staged) = import(cx);
    harness.run(cx, ROTATE);
    let dir = folder("image-save");
    let destination = dir.join("kept.png");
    harness.run(cx, Command::Save);
    cx.simulate_new_path_selection(|_| Some(destination.clone()));
    cx.run_until_parked();

    let saved = std::fs::read(&destination).unwrap();
    assert_eq!(image::image_dimensions(&destination).unwrap(), (4, 6));
    assert!(!holds(&staged, &saved));
    assert_eq!(harness.path(cx), destination);
    harness.workspace.read_with(cx, |ws, cx| {
        assert!(!ws.dirty(ws.state.current(), cx));
    });
    std::fs::remove_dir_all(&dir).unwrap();
}

#[gpui::test]
fn cancelling_the_save_panel_changes_nothing(cx: &mut TestAppContext) {
    let (harness, staged) = import(cx);
    harness.run(cx, Command::Save);
    cx.simulate_new_path_selection(|_| None);
    cx.run_until_parked();
    assert_eq!(harness.path(cx), staged);
    assert!(staged.exists());
    omni_core::clipboard_import::remove_staged(&staged);
}

#[gpui::test]
fn an_unsaved_import_is_still_unsaved_after_a_relaunch(cx: &mut TestAppContext) {
    let (harness, staged) = import(cx);
    // Quit persists the session; the next launch reads it back.
    harness.update(cx, |ws, _, cx| ws.persist(cx));
    let session = cx.update(|cx| {
        let mut saved = cx.global::<Database>().0.load().unwrap();
        assert_eq!(saved.len(), 1);
        saved.remove(0).1
    });
    let relaunched = open(cx, session);
    assert_eq!(relaunched.path(cx), staged);
    let id = relaunched
        .workspace
        .read_with(cx, |ws, _| ws.state.current());
    relaunched.update(cx, |ws, w, cx| {
        assert!(ws.dirty(id, cx));
        ws.close(id, w, cx);
    });
    assert!(cx.has_pending_prompt(), "closing asks before discarding");
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();

    let dir = folder("relaunch");
    let destination = dir.join("kept.png");
    relaunched.run(cx, Command::Save);
    cx.simulate_new_path_selection(|_| Some(destination.clone()));
    cx.run_until_parked();
    assert!(destination.exists(), "and it can still be saved");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[gpui::test]
fn a_duplicated_import_keeps_the_staged_file_until_the_last_tab(cx: &mut TestAppContext) {
    let (harness, staged) = import(cx);
    let pasted = std::fs::read(&staged).unwrap();
    harness.run(cx, Command::DuplicateTab);
    let close = |cx: &mut TestAppContext| {
        harness.update(cx, |ws, w, cx| ws.finish_close(ws.state.current(), w, cx))
    };
    close(cx);
    assert!(holds(&staged, &pasted), "the other tab still shows it");
    close(cx);
    assert!(!holds(&staged, &pasted));
}

#[gpui::test]
fn a_discarded_import_cannot_be_reopened(cx: &mut TestAppContext) {
    let (harness, _) = import(cx);
    harness.update(cx, |ws, w, cx| {
        ws.finish_close(ws.state.current(), w, cx);
        assert_eq!(ws.state.pop_closed(), None);
    });
}

#[gpui::test]
fn an_import_offers_no_file_targets(cx: &mut TestAppContext) {
    let (harness, staged) = import(cx);
    harness.update(cx, |ws, w, cx| {
        assert!(ws.resolve_file_targets(w, cx).is_empty());
    });
    crate::share::fixture::reset();
    harness.run(cx, Command::Share);
    assert!(crate::share::fixture::shared().is_empty());
    omni_core::clipboard_import::remove_staged(&staged);
}

#[gpui::test]
fn a_copy_of_an_import_goes_where_the_panel_says(cx: &mut TestAppContext) {
    let (harness, staged) = import(cx);
    harness.run(cx, ROTATE);
    let dir = folder("copy");
    let destination = dir.join("copy.png");
    let save_copy = Command::Viewer(ViewerCommand::Image(ImageViewCommand::SaveCopy));
    harness.run(cx, save_copy);
    let hidden = std::cell::RefCell::new(PathBuf::new());
    let siblings = || {
        let stem = staged.file_stem().unwrap().to_string_lossy().into_owned();
        std::fs::read_dir(staged.parent().unwrap())
            .unwrap()
            .filter_map(|entry| Some(entry.ok()?.path()))
            .filter(|path| {
                path.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with(&format!("{stem}-edited")))
            })
            .collect::<Vec<_>>()
    };
    let found = siblings()
        .first()
        .cloned()
        .expect("an edited sibling was staged");
    *hidden.borrow_mut() = found;
    cx.simulate_new_path_selection(|_| Some(destination.clone()));
    cx.run_until_parked();

    assert_eq!(image::image_dimensions(&destination).unwrap(), (4, 6));
    assert!(!hidden.borrow().exists(), "nothing is left in storage");
    assert_eq!(harness.path(cx), staged, "the import itself stays unsaved");
    omni_core::clipboard_import::remove_staged(&staged);
    std::fs::remove_dir_all(&dir).unwrap();
}
