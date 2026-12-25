//! Windowed tests for archive repack (#649): the archive view and `⌘K` open
//! `Convert…`, and an Explorer selection repacks as one batch.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{AppContext as _, TestAppContext};
use gpui_component::Root;
use omni_core::Store;
use omni_core::convert::{FormatId, OptionValue, Secret};
use omni_core::jobs::JobState;
use omni_core::tools::ToolCapabilities;

use crate::commands::{Command, Overlay};
use crate::engines::LocalEngines;
use crate::jobs::JobManager;
use crate::{Database, Preferences, Workspace};

fn zip(path: &Path, members: &[&str]) {
    use std::io::Write as _;
    let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    for name in members {
        zip.start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"payload").unwrap();
    }
    zip.finish().unwrap();
}

#[gpui::test]
fn the_archive_view_and_explorer_selection_repack(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let root: PathBuf = dir.path().canonicalize().unwrap();
    zip(&root.join("a.zip"), &["ok.txt", "../escape.txt"]);
    zip(&root.join("b.zip"), &["two.txt"]);
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(Store::open(Path::new(":memory:")).unwrap()));
        cx.set_global(LocalEngines::with_capabilities(ToolCapabilities::default()));
        crate::commands::install(cx);
    });
    let slot = Rc::new(RefCell::new(None));
    let captured = slot.clone();
    let open = vec![root.join("a.zip")];
    let window = cx.add_window(|window, cx| {
        let workspace = cx.new(|cx| Workspace::new(1, Default::default(), open, window, cx));
        *captured.borrow_mut() = Some(workspace.clone());
        Root::new(workspace, window, cx)
    });
    let workspace = slot.take().unwrap();
    cx.run_until_parked();

    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| {
                let rows = ws.palette_matches(w, cx);
                for command in [Command::Convert, Command::ConvertArchive] {
                    assert!(rows.iter().any(|(_, c)| *c == command), "{command:?}");
                }
                ws.run(Command::ConvertArchive, w, cx);
                let Some(Overlay::Convert(sheet)) = ws.overlay() else {
                    panic!("sheet did not open");
                };
                assert!(sheet.targets.iter().all(|t| t.target != FormatId::Zip));
                ws.convert_select_target(FormatId::TarGz, w, cx);
                ws.convert_set_value(
                    "source_password",
                    OptionValue::Secret(Secret::default()),
                    cx,
                );
                ws.convert_sheet_run(w, cx);
                assert!(ws.overlay().is_none());
            })
        })
        .unwrap();
    cx.run_until_parked();
    let finished = |cx: &mut TestAppContext| {
        let jobs = cx.update(JobManager::global);
        cx.update(|cx| {
            let record = jobs.read(cx).queue().recent().next().expect("finished job");
            (
                record.state(),
                record.summary().to_string(),
                record.message().unwrap_or_default().to_owned(),
            )
        })
    };
    let (state, summary, message) = finished(cx);
    assert_eq!(state, JobState::Succeeded);
    assert_eq!(summary, "Processed 1 file · 1 skipped");
    assert_eq!(
        message,
        "Created a.tar.gz · 1 skipped (../escape.txt: Unsafe path)"
    );
    assert!(root.join("a.tar.gz").is_file());

    let targets = vec![root.join("a.zip"), root.join("b.zip")];
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| {
                ws.run_with_targets(Command::BatchConvert, Some(targets), w, cx);
            })
        })
        .unwrap();
    // The selection is inspected off the window thread.
    cx.run_until_parked();
    window
        .update(cx, |_, w, cx| {
            workspace.update(cx, |ws, cx| {
                ws.convert_select_target(FormatId::TarXz, w, cx);
                ws.convert_sheet_run(w, cx);
            })
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(finished(cx).0, JobState::Succeeded);
    assert!(root.join("a.tar.xz").is_file());
    assert!(root.join("b.tar.xz").is_file());
}
