//! Windowed tests for `Create Archive…` (#641): where it is offered, the
//! sheet's job, password isolation, and packing a batch.

use crate::text_input::SetText as _;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{AppContext as _, Entity, TestAppContext};
use gpui_component::Root;
use omni_core::Store;
use omni_core::archive_create::{ArchiveFormat, ZipMethod};
use omni_core::convert::FormatId;
use omni_core::jobs::JobState;
use omni_core::tools::ToolCapabilities;

use crate::commands::{Command, Overlay, RunExplicit};
use crate::engines::LocalEngines;
use crate::jobs::JobManager;
use crate::{Database, Preferences, Workspace};

struct Harness {
    window: gpui::WindowHandle<Root>,
    workspace: Entity<Workspace>,
    _dir: tempfile::TempDir,
    root: PathBuf,
}

fn harness(cx: &mut TestAppContext) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for name in ["a.png", "b.png"] {
        image::RgbaImage::from_pixel(6, 4, image::Rgba([1, 2, 3, 255]))
            .save(root.join(name))
            .unwrap();
    }
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(Store::open(Path::new(":memory:")).unwrap()));
        cx.set_global(LocalEngines::with_capabilities(ToolCapabilities::default()));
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
    fn with<R>(
        &self,
        cx: &mut TestAppContext,
        f: impl FnOnce(&mut Workspace, &mut gpui::Window, &mut gpui::Context<Workspace>) -> R,
    ) -> R {
        let result = self
            .window
            .update(cx, |_, window, cx| {
                self.workspace.update(cx, |ws, cx| f(ws, window, cx))
            })
            .unwrap();
        cx.run_until_parked();
        result
    }

    /// Dispatch the way an Explorer context menu does.
    fn menu(&self, cx: &mut TestAppContext, command: Command, names: &[&str]) {
        let targets = names.iter().map(|n| self.root.join(n)).collect();
        let mut vtc = gpui::VisualTestContext::from_window(self.window.into(), cx);
        vtc.dispatch_action(RunExplicit { command, targets });
        cx.run_until_parked();
    }

    fn finished(&self, cx: &mut TestAppContext) -> (JobState, String) {
        cx.run_until_parked();
        let jobs = cx.update(JobManager::global);
        cx.update(|cx| {
            let record = jobs.read(cx).queue().recent().next().expect("finished job");
            (
                record.state(),
                record.message().unwrap_or_default().to_owned(),
            )
        })
    }

    fn files(&self) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(&self.root)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

#[gpui::test]
fn menu_targets_open_the_sheet_and_create_an_encrypted_archive(cx: &mut TestAppContext) {
    let h = harness(cx);
    h.menu(cx, Command::CreateArchive, &["a.png", "b.png"]);
    h.with(cx, |ws, w, cx| {
        let Some(Overlay::Archive(sheet)) = ws.overlay() else {
            panic!("sheet did not open");
        };
        assert_eq!(sheet.output_name(), "Archive.zip");
        assert!(sheet.options.exclude_macos_metadata);
        let password = sheet.password.clone();
        password.update(cx, |input, cx| input.set_text("s3cret pass", w, cx));
        ws.archive_sheet_set(|o| o.format = ArchiveFormat::SevenZ, cx);
        ws.archive_sheet_run(w, cx);
        assert!(ws.overlay().is_none());
    });
    let (state, message) = h.finished(cx);
    assert_eq!(state, JobState::Succeeded);
    assert_eq!(message, "Created Archive.7z");
    assert!(omni_core::pager::archive_locked(&h.root.join("Archive.7z")));
    assert_eq!(h.files(), ["Archive.7z", "a.png", "b.png"]);
}

#[gpui::test]
fn a_single_file_archive_is_named_after_it_and_never_replaces(cx: &mut TestAppContext) {
    let h = harness(cx);
    std::fs::write(h.root.join("a.zip"), "mine").unwrap();
    h.menu(cx, Command::CreateArchive, &["a.png"]);
    h.with(cx, |ws, w, cx| {
        ws.archive_sheet_set(|o| o.format = ArchiveFormat::Zip(ZipMethod::Zstd), cx);
        ws.archive_sheet_run(w, cx);
    });
    assert_eq!(h.finished(cx).0, JobState::Succeeded);
    assert_eq!(h.files(), ["a-1.zip", "a.png", "a.zip", "b.png"]);
    assert_eq!(std::fs::read(h.root.join("a.zip")).unwrap(), b"mine");
}

#[gpui::test]
fn a_multi_selection_offers_the_row_and_a_batch_can_be_packed(cx: &mut TestAppContext) {
    let h = harness(cx);
    let paths = vec![h.root.join("a.png"), h.root.join("b.png")];
    h.with(cx, |ws, _, cx| {
        ws.inspected_multi = Some(paths);
        assert!(
            crate::convert_sheet::batch_rows(&ws.multi_selection(cx))
                .contains(&("Create Archive…", Command::CreateArchive))
        );
    });
    h.with(cx, |ws, w, cx| ws.run(Command::BatchConvert, w, cx));
    h.with(cx, |ws, w, cx| {
        ws.convert_select_target(FormatId::Jpeg, w, cx);
        ws.convert_set_pack(true, cx);
        ws.convert_sheet_run(w, cx);
    });
    let (state, message) = h.finished(cx);
    assert_eq!(state, JobState::Succeeded);
    assert_eq!(message, "Created Converted.zip from 2 of 2 files");
    assert_eq!(h.files(), ["Converted.zip", "a.png", "b.png"]);
}
