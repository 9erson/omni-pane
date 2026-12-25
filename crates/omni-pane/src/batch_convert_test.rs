//! Windowed tests for batch conversion from an Explorer multi-selection (#624):
//! applicability in the palette and Inspector, dispatch with explicit menu
//! targets, the sheet's plan, and the resulting managed job.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui::{AppContext as _, Entity, TestAppContext};
use gpui_component::Root;
use omni_core::Store;
use omni_core::convert::{FormatId, OperationKind};
use omni_core::jobs::JobState;
use omni_core::tools::ToolCapabilities;

use crate::commands::{Command, Overlay, RunExplicit};
use crate::engines::LocalEngines;
use crate::jobs::JobManager;
use crate::{Database, Preferences, Workspace};

struct Harness {
    window: gpui::WindowHandle<Root>,
    workspace: Entity<Workspace>,
    dir: tempfile::TempDir,
}

/// A directory tab over `good.png`, `broken.png` (corrupt) and `notes.pdf`.
fn harness(cx: &mut TestAppContext) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    image::RgbaImage::from_pixel(6, 4, image::Rgba([1, 2, 3, 255]))
        .save(root.join("good.png"))
        .unwrap();
    std::fs::write(root.join("broken.png"), "not a png").unwrap();
    std::fs::write(root.join("notes.pdf"), "%PDF").unwrap();
    std::fs::write(root.join("more.pdf"), "%PDF").unwrap();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(Store::open(Path::new(":memory:")).unwrap()));
        cx.set_global(LocalEngines::with_capabilities(ToolCapabilities::default()));
        crate::commands::install(cx);
    });
    let slot: Rc<RefCell<Option<Entity<Workspace>>>> = Default::default();
    let captured = slot.clone();
    let window = cx.add_window(|window, cx| {
        let workspace = cx.new(|cx| Workspace::new(1, Default::default(), vec![root], window, cx));
        *captured.borrow_mut() = Some(workspace.clone());
        Root::new(workspace, window, cx)
    });
    cx.run_until_parked();
    Harness {
        window,
        workspace: slot.borrow().clone().unwrap(),
        dir,
    }
}

impl Harness {
    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().canonicalize().unwrap().join(name)
    }

    fn select(&self, cx: &mut TestAppContext, names: &[&str]) {
        let paths: Vec<PathBuf> = names.iter().map(|n| self.path(n)).collect();
        cx.update(|cx| {
            let ws = self.workspace.read(cx);
            let files = ws
                .views
                .get(&ws.state.current())
                .and_then(|v| v.as_directory())
                .expect("directory tab")
                .clone();
            files.update(cx, |files, _| files.select_paths_for_test(&paths));
        });
        cx.run_until_parked();
    }

    fn offers(&self, cx: &mut TestAppContext, label: &str) -> bool {
        self.window
            .update(cx, |_, window, cx| {
                self.workspace
                    .read(cx)
                    .palette_matches(window, cx)
                    .iter()
                    .any(|(l, _)| l == label)
            })
            .unwrap()
    }

    fn inspector_rows(&self, cx: &mut TestAppContext) -> Vec<&'static str> {
        cx.update(|cx| {
            let ws = self.workspace.read(cx);
            crate::convert_sheet::batch_rows(&ws.multi_selection(cx))
                .into_iter()
                .map(|(label, _)| label)
                .collect()
        })
    }

    fn run(&self, cx: &mut TestAppContext, command: Command) {
        self.window
            .update(cx, |_, window, cx| {
                self.workspace
                    .update(cx, |ws, cx| ws.run(command, window, cx))
            })
            .unwrap();
        cx.run_until_parked();
    }
}

#[gpui::test]
fn palette_and_inspector_offer_batch_verbs_only_for_convertible_multi_selections(
    cx: &mut TestAppContext,
) {
    let h = harness(cx);
    h.select(cx, &["good.png"]);
    assert!(!h.offers(cx, "Batch Convert…"));
    assert!(h.inspector_rows(cx).is_empty());

    h.select(cx, &["good.png", "notes.pdf"]);
    assert!(h.offers(cx, "Batch Convert…"));
    assert!(h.offers(cx, "Batch Optimize…"));
    assert_eq!(
        h.inspector_rows(cx),
        [
            "Batch Convert…",
            "Batch Optimize…",
            "Watermark Image…",
            "Create Archive…",
            "Generate Thumbnail…",
            "Create Contact Sheet…"
        ]
    );
}

#[gpui::test]
fn inspector_row_opens_the_sheet_and_the_job_isolates_and_retries_failures(
    cx: &mut TestAppContext,
) {
    let h = harness(cx);
    h.select(cx, &["good.png", "broken.png", "notes.pdf"]);
    h.run(cx, Command::BatchConvert);
    h.window
        .update(cx, |_, window, cx| {
            h.workspace.update(cx, |ws, cx| {
                ws.convert_select_target(FormatId::Jpeg, window, cx);
                let Some(Overlay::Convert(sheet)) = ws.overlay() else {
                    panic!("sheet did not open");
                };
                let batch = sheet.batch.as_ref().expect("batch mode");
                assert_eq!(sheet.source.display_name, "3 items selected");
                assert_eq!(batch.plan.runnable(), 2);
                assert_eq!(batch.plan.skipped().count(), 1);
                assert_eq!(
                    batch.previews,
                    ["broken.png → broken.jpg", "good.png → good.jpg"]
                );
                assert!(sheet.can_run());
                ws.convert_sheet_run(window, cx);
                assert!(ws.overlay().is_none());
            });
        })
        .unwrap();
    cx.run_until_parked();

    let jobs = cx.update(JobManager::global);
    let (state, failed) = cx.update(|cx| {
        let record = jobs.read(cx).queue().recent().next().expect("finished job");
        (record.state(), record.summary().failed)
    });
    assert_eq!((state, failed), (JobState::CompletedWithErrors, 1));
    assert!(h.path("good.jpg").exists());
    assert!(!h.path("broken.jpg").exists());

    image::RgbaImage::new(2, 2)
        .save(h.path("broken.png"))
        .unwrap();
    jobs.update(cx, |jobs, cx| jobs.retry_last_failed(cx))
        .expect("retryable");
    cx.run_until_parked();
    assert!(h.path("broken.jpg").exists());
    assert!(!h.path("good-1.jpg").exists(), "only the failure reran");
}

#[gpui::test]
fn menu_targets_open_optimize_into_a_chosen_folder(cx: &mut TestAppContext) {
    let h = harness(cx);
    let out = h.path("out");
    std::fs::create_dir(&out).unwrap();
    let targets = vec![h.path("good.png"), h.path("notes.pdf")];
    h.window
        .update(cx, |_, window, cx| {
            window.dispatch_action(
                Box::new(RunExplicit {
                    command: Command::BatchOptimize,
                    targets,
                }),
                cx,
            );
        })
        .unwrap();
    cx.run_until_parked();
    h.window
        .update(cx, |_, window, cx| {
            h.workspace.update(cx, |ws, cx| {
                ws.convert_set_destination(Some(out.clone()), cx);
                let Some(Overlay::Convert(sheet)) = ws.overlay() else {
                    panic!("sheet did not open");
                };
                assert_eq!(sheet.operation, OperationKind::Optimize);
                assert_eq!(
                    sheet.batch.as_ref().unwrap().previews,
                    [
                        "good.png → good-compressed.png",
                        "notes.pdf → notes-compressed.pdf"
                    ]
                );
                ws.convert_sheet_run(window, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();
    assert!(out.join("good-compressed.png").exists());
}

#[gpui::test]
fn sidebar_multi_selection_offers_the_same_batch_verbs(cx: &mut TestAppContext) {
    let h = harness(cx);
    let root = h.path("");
    let paths = vec![h.path("good.png"), h.path("broken.png")];
    h.window
        .update(cx, |_, window, cx| {
            h.workspace.update(cx, |ws, cx| {
                if !ws.state.explorer() {
                    ws.run(Command::Explorer, window, cx);
                }
                ws.explorer.update(cx, |files, cx| files.add_root(root, cx));
            });
        })
        .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        let explorer = h.workspace.read(cx).explorer.clone();
        explorer.update(cx, |files, _| files.select_paths_for_test(&paths));
    });
    assert_eq!(
        h.inspector_rows(cx),
        [
            "Batch Convert…",
            "Batch Optimize…",
            "Watermark Image…",
            "Combine Selected Images to PDF…",
            "Create Archive…",
            "Generate Thumbnail…",
            "Create Contact Sheet…"
        ]
    );
    assert!(h.offers(cx, "Batch Convert…"));
}

#[gpui::test]
fn a_multi_selection_watermarks_every_image_as_one_job(cx: &mut TestAppContext) {
    let h = harness(cx);
    let original = std::fs::read(h.path("good.png")).unwrap();
    h.select(cx, &["good.png", "broken.png"]);
    h.run(cx, Command::WatermarkImage);
    h.window
        .update(cx, |_, window, cx| {
            h.workspace.update(cx, |ws, cx| {
                let Some(crate::commands::Overlay::Convert(sheet)) = ws.overlay() else {
                    panic!("ConvertSheet did not open");
                };
                assert_eq!(
                    sheet.operation,
                    omni_core::convert::OperationKind::Watermark
                );
                ws.convert_set_value(
                    "wm_text",
                    omni_core::convert::OptionValue::Text("DRAFT".into()),
                    cx,
                );
                ws.convert_sheet_run(window, cx);
            })
        })
        .unwrap();
    cx.run_until_parked();
    // Text needs a system font, which only macOS guarantees.
    if cfg!(target_os = "macos") {
        assert!(h.path("good-watermark.png").is_file());
        assert!(!h.path("broken-watermark.png").exists(), "failed alone");
    }
    assert_eq!(std::fs::read(h.path("good.png")).unwrap(), original);
}

#[gpui::test]
fn compress_selected_pdfs_needs_two_pdfs_and_opens_the_batch_sheet(cx: &mut TestAppContext) {
    const LABEL: &str = "Compress Selected PDFs…";
    let h = harness(cx);
    for (names, offered) in [
        (&["notes.pdf"][..], false),
        (&["notes.pdf", "good.png"], false),
        (&["notes.pdf", "more.pdf"], true),
    ] {
        h.select(cx, names);
        assert_eq!(h.offers(cx, LABEL), offered, "{names:?}");
    }
    let targets = vec![h.path("notes.pdf"), h.path("more.pdf")];
    h.window
        .update(cx, |_, window, cx| {
            window.dispatch_action(
                Box::new(RunExplicit {
                    command: Command::CompressSelectedPdfs,
                    targets,
                }),
                cx,
            );
        })
        .unwrap();
    cx.run_until_parked();
    h.window
        .update(cx, |_, _, cx| {
            h.workspace.update(cx, |ws, _| {
                let Some(Overlay::Convert(sheet)) = ws.overlay() else {
                    panic!("sheet did not open");
                };
                assert_eq!(sheet.operation, OperationKind::Optimize);
                assert!(sheet.values.contains_key("preset"));
                assert_eq!(sheet.batch.as_ref().unwrap().plan.runnable(), 2);
            });
        })
        .unwrap();
}

#[gpui::test]
fn merge_selected_pdfs_is_offered_only_for_several_pdfs(cx: &mut TestAppContext) {
    const LABEL: &str = "Merge Selected PDFs…";
    let h = harness(cx);
    for (names, offered) in [
        (&["notes.pdf"][..], false),
        (&["notes.pdf", "good.png"], false),
        (&["notes.pdf", "more.pdf"], true),
    ] {
        h.select(cx, names);
        assert_eq!(h.offers(cx, LABEL), offered, "{names:?}");
    }
}

#[gpui::test]
fn the_selection_is_probed_off_the_window_thread_and_can_be_abandoned(cx: &mut TestAppContext) {
    let h = harness(cx);
    h.select(cx, &["good.png", "notes.pdf"]);
    let open = |cx: &mut TestAppContext, cancel: bool| {
        h.window
            .update(cx, |_, window, cx| {
                h.workspace.update(cx, |ws, cx| {
                    ws.run(Command::BatchConvert, window, cx);
                    // Nothing has been read yet, so there is no sheet.
                    assert!(!ws.has_overlay());
                    if cancel {
                        ws.convert_sheet_cancel(window, cx);
                    }
                });
            })
            .unwrap();
        cx.run_until_parked();
        cx.update(|cx| h.workspace.read(cx).has_overlay())
    };
    assert!(!open(cx, true));
    assert!(open(cx, false));
}
