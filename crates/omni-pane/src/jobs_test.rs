//! Windowed tests for the app-scoped job manager and Activity Pill (#618),
//! driven through `Workspace::run`.

use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use omni_core::Store;
use omni_core::jobs::{ConcurrencyClass, Job, JobContext, JobKind, JobState};
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::commands::Command;
use crate::jobs::JobManager;
use crate::viewer_commands::{ImageViewCommand, ViewerCommand};
use crate::{Database, Preferences, Workspace};

struct Harness {
    window: gpui::WindowHandle<gpui_component::Root>,
    workspace: Entity<Workspace>,
    dir: tempfile::TempDir,
}

/// A window with one JPEG, `a.jpg`, open and active.
fn harness(cx: &mut TestAppContext) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join("a.jpg");
    image::RgbImage::from_pixel(8, 4, image::Rgb([200, 30, 30]))
        .save(&path)
        .unwrap();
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
    let slot: Rc<std::cell::RefCell<Option<Entity<Workspace>>>> = Default::default();
    let captured = slot.clone();
    let window = cx.add_window(|window, cx| {
        let workspace =
            cx.new(|cx| Workspace::new(1, omni_core::Session::default(), paths, window, cx));
        *captured.borrow_mut() = Some(workspace.clone());
        gpui_component::Root::new(workspace, window, cx)
    });
    cx.run_until_parked();
    (window, slot.borrow().clone().unwrap())
}

impl Harness {
    /// Dispatch without running background work, so submitted jobs stay
    /// observable while active.
    fn dispatch(&self, cx: &mut TestAppContext, command: Command) {
        self.window
            .update(cx, |_, window, cx| {
                self.workspace
                    .update(cx, |workspace, cx| workspace.run(command, window, cx))
            })
            .unwrap();
    }

    fn convert(&self, cx: &mut TestAppContext) {
        self.dispatch(
            cx,
            Command::Viewer(ViewerCommand::Image(ImageViewCommand::ConvertToPng)),
        );
    }

    fn offers(&self, cx: &mut TestAppContext, label: &str) -> bool {
        self.window
            .update(cx, |_, window, cx| {
                let rows = self.workspace.read(cx).palette_matches(window, cx);
                rows.iter().any(|(row, _)| row == label)
            })
            .unwrap()
    }

    fn files(&self) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(self.dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn click(&self, cx: &mut TestAppContext, selector: &'static str) {
        let mut visual = VisualTestContext::from_window(self.window.into(), cx);
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let bounds = visual.debug_bounds(selector).expect(selector);
        visual.simulate_click(bounds.center(), Default::default());
    }
}

fn labels(cx: &mut TestAppContext) -> Vec<String> {
    cx.update(|cx| {
        let jobs = JobManager::global(cx);
        let pills = jobs.read(cx).pills();
        pills.into_iter().map(|pill| pill.label).collect()
    })
}

fn submit(
    cx: &mut TestAppContext,
    class: ConcurrencyClass,
    work: impl Fn(&JobContext, &Path) -> Result<(), String> + Send + Sync + 'static,
) {
    cx.update(|cx| {
        JobManager::global(cx).update(cx, |jobs, cx| {
            let items = vec!["item".into()];
            jobs.submit(Job::new(JobKind::Convert, class, "Test", items, work), cx)
        })
    });
}

#[gpui::test]
fn an_image_preset_survives_its_tab_and_leaves_only_the_output(cx: &mut TestAppContext) {
    let h = harness(cx);
    let source = h.dir.path().join("a.jpg");
    let original = std::fs::read(&source).unwrap();
    assert!(labels(cx).is_empty());
    assert!(!h.offers(cx, "Cancel Current Job"));
    assert!(!h.offers(cx, "Cancel All Jobs"));

    h.convert(cx);
    assert!(labels(cx)[0].starts_with("Converting"), "{:?}", labels(cx));
    assert!(h.offers(cx, "Cancel Current Job"));
    assert!(h.offers(cx, "Cancel All Jobs"));
    h.dispatch(cx, Command::Close);
    cx.run_until_parked();

    assert_eq!(h.files(), ["a.jpg", "a.png"]);
    assert_eq!(std::fs::read(&source).unwrap(), original);
    assert_eq!(image::open(h.dir.path().join("a.png")).unwrap().width(), 8);
    assert_eq!(labels(cx), ["Wrote a.png"]);
    assert!(!h.offers(cx, "Cancel Current Job"));
}

#[gpui::test]
fn occupied_names_are_numbered_and_never_replaced(cx: &mut TestAppContext) {
    let h = harness(cx);
    std::fs::write(h.dir.path().join("a.png"), b"mine").unwrap();
    h.convert(cx);
    cx.run_until_parked();
    assert_eq!(h.files(), ["a-1.png", "a.jpg", "a.png"]);
    assert_eq!(std::fs::read(h.dir.path().join("a.png")).unwrap(), b"mine");
}

#[gpui::test]
fn cancel_commands_stop_running_and_queued_jobs(cx: &mut TestAppContext) {
    let h = harness(cx);
    h.convert(cx);
    h.dispatch(cx, Command::CancelCurrentJob);
    cx.run_until_parked();
    assert_eq!(h.files(), ["a.jpg"]);
    assert_eq!(labels(cx), ["Convert to PNG cancelled"]);

    let ran = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    for _ in 0..2 {
        let ran = ran.clone();
        submit(cx, ConcurrencyClass::HeavyExclusive, move |ctx, _| {
            ran.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            ctx.skip("ran");
            Ok(())
        });
    }
    cx.update(|cx| {
        let jobs = JobManager::global(cx).read(cx);
        let states: Vec<_> = jobs.queue().active().iter().map(|r| r.state()).collect();
        assert_eq!(states, [JobState::Running, JobState::Queued]);
    });
    h.dispatch(cx, Command::CancelAllJobs);
    cx.run_until_parked();
    assert_eq!(ran.load(std::sync::atomic::Ordering::Relaxed), 0);
    assert!(!h.offers(cx, "Cancel All Jobs"));
}

#[gpui::test]
fn a_full_pool_starts_the_next_job_when_a_slot_frees(cx: &mut TestAppContext) {
    let _h = harness(cx);
    for _ in 0..3 {
        submit(cx, ConcurrencyClass::HeavyExclusive, |ctx, _| {
            ctx.skip("done");
            Ok(())
        });
    }
    cx.run_until_parked();
    cx.update(|cx| {
        let jobs = JobManager::global(cx).read(cx);
        assert!(!jobs.has_active());
        assert_eq!(jobs.queue().recent().count(), 3);
    });
}

#[gpui::test]
fn the_pill_buttons_cancel_reveal_and_open(cx: &mut TestAppContext) {
    let h = harness(cx);
    let output = h.dir.path().canonicalize().unwrap().join("a.png");
    let held = cx.update(|cx| {
        let heavy = ConcurrencyClass::HeavyExclusive;
        let job = Job::new(
            JobKind::PdfOcr,
            heavy,
            "Held",
            vec!["a.pdf".into()],
            |_, _| Ok(()),
        );
        JobManager::global(cx).update(cx, |jobs, cx| jobs.start_held(job, cx))
    });
    cx.run_until_parked();
    assert_eq!(labels(cx), ["Recognizing text"]);
    h.click(cx, "job-cancel");
    assert_eq!(labels(cx), ["Cancelling"]);
    let (id, report) = (held.id(), held.run());
    cx.update(|cx| {
        JobManager::global(cx).update(cx, |jobs, cx| jobs.finish_held(id, report, cx));
    });
    assert_eq!(labels(cx), ["Held cancelled"]);

    h.convert(cx);
    cx.run_until_parked();
    crate::finder_reveal::begin_reveal_capture();
    h.click(cx, "job-reveal");
    assert_eq!(
        crate::finder_reveal::take_reveal_capture(),
        [output.clone()]
    );
    h.click(cx, "job-open");
    cx.run_until_parked();
    let active = cx.update(|cx| {
        let workspace = h.workspace.read(cx);
        workspace.path(workspace.state.current()).cloned()
    });
    assert_eq!(active, Some(output));
}

#[gpui::test]
fn every_window_shows_the_same_jobs_and_escape_dismisses(cx: &mut TestAppContext) {
    let h = harness(cx);
    let (_, second) = window(cx, vec![]);
    h.convert(cx);
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(h.workspace.read(cx).jobs, second.read(cx).jobs);
    });
    assert_eq!(labels(cx), ["Wrote a.png"]);
    h.window
        .update(cx, |_, window, cx| {
            let focus = h.workspace.read(cx).focus.clone();
            window.focus(&focus, cx);
        })
        .unwrap();
    cx.simulate_keystrokes(h.window.into(), "escape");
    assert!(labels(cx).is_empty());
}

#[gpui::test]
fn chatty_progress_does_not_flood_repaints(cx: &mut TestAppContext) {
    let _h = harness(cx);
    let repaints = Rc::new(Cell::new(0));
    let count = repaints.clone();
    cx.update(|cx| {
        let jobs = JobManager::global(cx);
        cx.observe(&jobs, move |_, _| count.set(count.get() + 1))
            .detach();
    });
    submit(cx, ConcurrencyClass::CpuBounded, |ctx, _| {
        for step in 0..10_000 {
            ctx.fraction(step as f32 / 10_000.0);
        }
        ctx.skip("done");
        Ok(())
    });
    cx.run_until_parked();
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();
    assert!(repaints.get() <= 4, "{} repaints", repaints.get());
}

#[gpui::test]
fn activity_pill_and_show_jobs_open_popover_and_hide_native_surfaces(cx: &mut TestAppContext) {
    let h = harness(cx);
    assert!(omni_core::browser_visibility::browser_visible(
        h.workspace.read_with(cx, |ws, _| ws.has_overlay()),
        false,
        0
    ));

    // Open via Show Active Jobs command.
    h.dispatch(cx, Command::ShowJobs);
    assert!(h.workspace.read_with(cx, |ws, _| {
        matches!(ws.overlay(), Some(crate::commands::Overlay::Jobs(_)))
    }));
    assert!(!omni_core::browser_visibility::browser_visible(
        h.workspace.read_with(cx, |ws, _| ws.has_overlay()),
        false,
        0
    ));

    // Escape closes the popover and restores native browser/video visibility.
    cx.simulate_keystrokes(h.window.into(), "escape");
    assert!(h.workspace.read_with(cx, |ws, _| !ws.has_overlay()));
    assert!(omni_core::browser_visibility::browser_visible(
        h.workspace.read_with(cx, |ws, _| ws.has_overlay()),
        false,
        0
    ));

    // Clicking active pill opens the popover; clicking Cancel stops without opening.
    let held = cx.update(|cx| {
        let job = Job::new(
            JobKind::PdfOcr,
            ConcurrencyClass::HeavyExclusive,
            "Held OCR",
            vec!["a.pdf".into()],
            |_, _| Ok(()),
        );
        JobManager::global(cx).update(cx, |jobs, cx| jobs.start_held(job, cx))
    });
    cx.run_until_parked();
    h.click(cx, "job-active");
    assert!(h.workspace.read_with(cx, |ws, _| {
        matches!(ws.overlay(), Some(crate::commands::Overlay::Jobs(_)))
    }));
    cx.simulate_keystrokes(h.window.into(), "escape");
    assert!(h.workspace.read_with(cx, |ws, _| !ws.has_overlay()));

    h.click(cx, "job-cancel");
    assert!(
        h.workspace.read_with(cx, |ws, _| !ws.has_overlay()),
        "Cancel must not open the popover"
    );
    assert_eq!(labels(cx), ["Cancelling"]);
    let (id, report) = (held.id(), held.run());
    cx.update(|cx| {
        JobManager::global(cx).update(cx, |jobs, cx| jobs.finish_held(id, report, cx));
    });
    assert_eq!(labels(cx), ["Held OCR cancelled"]);

    // Clicking finished pill opens the popover; clicking dismiss closes only the pill.
    h.click(cx, "job-finished");
    assert!(h.workspace.read_with(cx, |ws, _| {
        matches!(ws.overlay(), Some(crate::commands::Overlay::Jobs(_)))
    }));
    cx.simulate_keystrokes(h.window.into(), "escape");
    h.click(cx, "job-dismiss");
    assert!(h.workspace.read_with(cx, |ws, _| !ws.has_overlay()));
    assert!(labels(cx).is_empty());
}

#[gpui::test]
fn palette_commands_gate_dynamically_with_job_state(cx: &mut TestAppContext) {
    let h = harness(cx);
    // Idle: only Show Active Jobs is offered.
    assert!(h.offers(cx, "Show Active Jobs"));
    assert!(!h.offers(cx, "Cancel Current Job"));
    assert!(!h.offers(cx, "Cancel All Jobs"));
    assert!(!h.offers(cx, "Retry Last Failed Job"));
    assert!(!h.offers(cx, "Clear Completed Jobs"));

    // Active: Show + Cancel commands are offered.
    let held = cx.update(|cx| {
        let job = Job::new(
            JobKind::Convert,
            ConcurrencyClass::HeavyExclusive,
            "Slow",
            vec!["a.bin".into()],
            |_, _| Err("disk full".into()),
        );
        JobManager::global(cx).update(cx, |jobs, cx| jobs.start_held(job, cx))
    });
    assert!(h.offers(cx, "Show Active Jobs"));
    assert!(h.offers(cx, "Cancel Current Job"));
    assert!(h.offers(cx, "Cancel All Jobs"));
    assert!(!h.offers(cx, "Retry Last Failed Job"));
    assert!(!h.offers(cx, "Clear Completed Jobs"));

    // Failed: Show + Retry Last Failed Job + Clear Completed Jobs.
    let (id, report) = (held.id(), held.run());
    cx.update(|cx| {
        JobManager::global(cx).update(cx, |jobs, cx| jobs.finish_held(id, report, cx));
    });
    assert!(h.offers(cx, "Show Active Jobs"));
    assert!(!h.offers(cx, "Cancel Current Job"));
    assert!(!h.offers(cx, "Cancel All Jobs"));
    assert!(h.offers(cx, "Retry Last Failed Job"));
    assert!(h.offers(cx, "Clear Completed Jobs"));

    // Cleared: back to idle gating.
    h.dispatch(cx, Command::ClearCompletedJobs);
    assert!(h.offers(cx, "Show Active Jobs"));
    assert!(!h.offers(cx, "Retry Last Failed Job"));
    assert!(!h.offers(cx, "Clear Completed Jobs"));
}

#[gpui::test]
fn popover_bounded_history_evicts_oldest_and_clears_completed(cx: &mut TestAppContext) {
    let h = harness(cx);
    let cap = omni_core::jobs::JobQueue::HISTORY_CAP;
    let first_id = cx.update(|cx| {
        JobManager::global(cx).update(cx, |jobs, cx| {
            let first = jobs.submit(
                Job::new(
                    JobKind::Convert,
                    ConcurrencyClass::CpuBounded,
                    "Oldest",
                    vec!["old".into()],
                    |ctx, _| {
                        ctx.skip("done");
                        Ok(())
                    },
                ),
                cx,
            );
            for i in 0..(cap + 4) {
                jobs.submit(
                    Job::new(
                        JobKind::Convert,
                        ConcurrencyClass::CpuBounded,
                        format!("Job {i}"),
                        vec!["x".into()],
                        |ctx, _| {
                            ctx.skip("done");
                            Ok(())
                        },
                    ),
                    cx,
                );
            }
            first
        })
    });
    cx.run_until_parked();
    cx.update(|cx| {
        let jobs = JobManager::global(cx).read(cx);
        assert_eq!(jobs.queue().recent().count(), cap);
        assert!(jobs.queue().get(first_id).is_none());
    });

    h.dispatch(cx, Command::ShowJobs);
    h.click(cx, "jobs-clear-completed");
    cx.update(|cx| {
        let jobs = JobManager::global(cx).read(cx);
        assert_eq!(jobs.queue().recent().count(), 0);
    });
}

#[gpui::test]
fn expanding_batch_job_shows_outcomes_copy_reveal_and_open(cx: &mut TestAppContext) {
    let h = harness(cx);
    let base = h.dir.path().canonicalize().unwrap();
    let good = base.join("good.txt");
    let skip = base.join("skip.txt");
    let bad = base.join("bad.txt");
    std::fs::write(&good, b"hello").unwrap();
    std::fs::write(&skip, b"skip").unwrap();
    std::fs::write(&bad, b"bad").unwrap();
    let expected_out = base.join("good.out");

    cx.update(|cx| {
        JobManager::global(cx).update(cx, |jobs, cx| {
            jobs.submit(
                Job::new(
                    JobKind::BatchConvert,
                    ConcurrencyClass::CpuBounded,
                    "Mixed Batch",
                    vec![good.clone(), skip.clone(), bad.clone()],
                    move |ctx, source| {
                        let name = source.file_name().unwrap().to_string_lossy();
                        if name == "good.txt" {
                            let stage = omni_core::jobs::JobStage::beside(source)
                                .map_err(|e| e.to_string())?;
                            let staged = stage.file("good.out");
                            std::fs::copy(source, &staged).map_err(|e| e.to_string())?;
                            ctx.publish(
                                &staged,
                                &source.with_extension("out"),
                                omni_core::jobs::Collision::NumberFrom(1),
                            )?;
                            Ok(())
                        } else if name == "skip.txt" {
                            ctx.skip("Already up to date");
                            Ok(())
                        } else {
                            Err("Permission denied: bad.txt".into())
                        }
                    },
                ),
                cx,
            )
        })
    });
    cx.run_until_parked();

    h.dispatch(cx, Command::ShowJobs);
    h.click(cx, "jobs-expand-JobId(1)");

    let mut visual = VisualTestContext::from_window(h.window.into(), cx);
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(visual.debug_bounds("jobs-outcomes-list").is_some());
    assert!(visual.debug_bounds("job-outcome-written-0").is_some());
    assert!(visual.debug_bounds("job-outcome-skipped-1").is_some());
    assert!(visual.debug_bounds("job-outcome-failed-2").is_some());
    drop(visual);

    // Click-to-copy error reason copies exact diagnostic to clipboard.
    h.click(cx, "job-outcome-copy-2");
    let copied = cx.update(|cx| cx.read_from_clipboard().and_then(|item| item.text()));
    assert_eq!(copied.as_deref(), Some("Permission denied: bad.txt"));

    // Clicking the error text itself copies too.
    cx.update(|cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string("stale".into())));
    h.click(cx, "job-outcome-error-JobId(1)-2");
    let copied = cx.update(|cx| cx.read_from_clipboard().and_then(|item| item.text()));
    assert_eq!(copied.as_deref(), Some("Permission denied: bad.txt"));

    // A deleted output is reported, not opened as an empty tab.
    std::fs::rename(&expected_out, base.join("moved.out")).unwrap();
    h.click(cx, "job-outcome-open-0");
    h.workspace.read_with(cx, |ws, _| {
        assert!(ws.has_overlay());
        assert!(ws.state.tab_for_path(&expected_out).is_none());
    });
    std::fs::rename(base.join("moved.out"), &expected_out).unwrap();

    // Per-item Reveal in Finder routes through unified reveal seam.
    crate::finder_reveal::begin_reveal_capture();
    h.click(cx, "job-outcome-reveal-0");
    assert_eq!(
        crate::finder_reveal::take_reveal_capture(),
        [expected_out.clone()]
    );

    // Per-item Open Output closes popover and opens file in workspace tab.
    h.click(cx, "job-outcome-open-0");
    cx.run_until_parked();
    assert!(h.workspace.read_with(cx, |ws, _| !ws.has_overlay()));
    let active = cx.update(|cx| {
        let workspace = h.workspace.read(cx);
        workspace.path(workspace.state.current()).cloned()
    });
    assert_eq!(active, Some(expected_out));
}

#[gpui::test]
fn retry_failed_button_and_command_requeue_strictly_failed_items(cx: &mut TestAppContext) {
    let h = harness(cx);
    let base = h.dir.path().canonicalize().unwrap();
    let a = base.join("a.txt");
    let bad = base.join("bad.txt");
    let c = base.join("c.txt");
    std::fs::write(&a, b"ok").unwrap();
    std::fs::write(&bad, b"fail").unwrap();
    std::fs::write(&c, b"ok").unwrap();

    let runs = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let runs_ref = runs.clone();
    cx.update(|cx| {
        JobManager::global(cx).update(cx, |jobs, cx| {
            jobs.submit(
                Job::new(
                    JobKind::BatchConvert,
                    ConcurrencyClass::CpuBounded,
                    "Partial Batch",
                    vec![a.clone(), bad.clone(), c.clone()],
                    move |ctx, source| {
                        let name = source.file_name().unwrap().to_string_lossy().into_owned();
                        runs_ref.lock().unwrap().push(name);
                        let data = std::fs::read(source).map_err(|e| e.to_string())?;
                        if data == b"fail" {
                            return Err("Bad input".into());
                        }
                        let stage =
                            omni_core::jobs::JobStage::beside(source).map_err(|e| e.to_string())?;
                        let staged = stage.file("out");
                        std::fs::write(&staged, &data).map_err(|e| e.to_string())?;
                        ctx.publish(
                            &staged,
                            &source.with_extension("out"),
                            omni_core::jobs::Collision::NumberFrom(1),
                        )?;
                        Ok(())
                    },
                ),
                cx,
            )
        })
    });
    cx.run_until_parked();
    assert_eq!(
        runs.lock().unwrap().as_slice(),
        ["a.txt", "bad.txt", "c.txt"]
    );
    assert!(h.offers(cx, "Retry Last Failed Job"));

    // First retry via popover button: fails again (still "fail"), only bad.txt re-runs.
    h.dispatch(cx, Command::ShowJobs);
    h.click(cx, "jobs-popover-retry");
    cx.run_until_parked();
    assert_eq!(
        runs.lock().unwrap().as_slice(),
        ["a.txt", "bad.txt", "c.txt", "bad.txt"]
    );

    // Repair bad.txt and retry via Retry Last Failed Job command in palette.
    std::fs::write(&bad, b"fixed").unwrap();
    h.dispatch(cx, Command::RetryLastFailedJob);
    cx.run_until_parked();
    assert_eq!(
        runs.lock().unwrap().as_slice(),
        ["a.txt", "bad.txt", "c.txt", "bad.txt", "bad.txt"]
    );
    assert!(base.join("bad.out").exists());
    assert!(!base.join("a-1.out").exists());
    assert!(!base.join("c-1.out").exists());
}

#[gpui::test]
fn quit_guard_prompts_with_active_count_and_cancels_on_confirm(cx: &mut TestAppContext) {
    let h = harness(cx);
    let stage_path: std::sync::Arc<std::sync::Mutex<Option<PathBuf>>> = Default::default();
    let held_first = cx.update(|cx| {
        let job = Job::new(
            JobKind::Convert,
            ConcurrencyClass::HeavyExclusive,
            "Active One",
            vec!["one.bin".into()],
            move |ctx, _| {
                if ctx.is_cancelled() {
                    return Err("cancelled".into());
                }
                Ok(())
            },
        );
        JobManager::global(cx).update(cx, |jobs, cx| jobs.start_held(job, cx))
    });
    // Queue a second job behind HeavyExclusive so active_count == 2.
    let queued_ran = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let queued_flag = queued_ran.clone();
    submit(cx, ConcurrencyClass::HeavyExclusive, move |ctx, _| {
        queued_flag.store(true, std::sync::atomic::Ordering::Relaxed);
        ctx.skip("ran");
        Ok(())
    });
    cx.update(|cx| {
        assert_eq!(JobManager::global(cx).read(cx).active_count(), 2);
    });

    // Attempting to quit while 2 jobs are active prompts first.
    h.dispatch(cx, Command::Quit);
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer("Wait");
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(JobManager::global(cx).read(cx).active_count(), 2);
    });

    // Confirming "Cancel Jobs & Quit" cancels queued immediately and flags running.
    let stage = omni_core::jobs::JobStage::beside(&h.dir.path().join("x")).unwrap();
    *stage_path.lock().unwrap() = Some(stage.path().to_path_buf());
    let stage_dir = stage.path().to_path_buf();
    assert!(stage_dir.exists());

    h.dispatch(cx, Command::Quit);
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer("Cancel Jobs & Quit");
    cx.run_until_parked();

    assert!(!queued_ran.load(std::sync::atomic::Ordering::Relaxed));
    cx.update(|cx| {
        let jobs = JobManager::global(cx).read(cx);
        assert_eq!(jobs.active_count(), 1);
        assert!(jobs.queue().current().unwrap().is_cancelling());
    });

    // Simulate worker noticing cancellation and dropping its staging dir before exit.
    let (id, report) = (held_first.id(), held_first.run());
    drop(stage);
    assert!(!stage_dir.exists());
    cx.update(|cx| {
        JobManager::global(cx).update(cx, |jobs, cx| jobs.finish_held(id, report, cx));
    });
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(50));
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(JobManager::global(cx).read(cx).active_count(), 0);
    });
}

#[gpui::test]
fn quit_guard_covers_every_window_and_prompts_once(cx: &mut TestAppContext) {
    let h = harness(cx);
    let (other, other_ws) = window(cx, vec![]);
    other
        .update(cx, |_, w, cx| {
            other_ws.update(cx, |ws, cx| {
                ws.run(Command::NewFile, w, cx);
                let id = ws.state.current();
                let input = ws
                    .views
                    .get(&id)
                    .and_then(|v| v.as_editor())
                    .unwrap()
                    .clone();
                input.update(cx, |input, cx| input.insert("unsaved", w, cx));
            });
        })
        .unwrap();
    cx.run_until_parked();
    let _held = cx.update(|cx| {
        let job = Job::new(
            JobKind::Convert,
            ConcurrencyClass::HeavyExclusive,
            "Held",
            vec!["a".into()],
            |_, _| Ok(()),
        );
        JobManager::global(cx).update(cx, |jobs, cx| jobs.start_held(job, cx))
    });

    h.dispatch(cx, Command::Quit);
    let (_, detail) = cx.pending_prompt().expect("quit prompt");
    assert!(detail.contains("recovered at next launch"), "{detail}");

    // A second window asking to quit adds no second prompt.
    other
        .update(cx, |_, w, cx| {
            other_ws.update(cx, |ws, cx| ws.run(Command::Quit, w, cx));
        })
        .unwrap();
    cx.simulate_prompt_answer("Wait");
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt());
}

#[gpui::test]
fn an_open_popover_repaints_elapsed_time_every_second(cx: &mut TestAppContext) {
    let h = harness(cx);
    let _held = cx.update(|cx| {
        let job = Job::new(
            JobKind::Convert,
            ConcurrencyClass::HeavyExclusive,
            "Held",
            vec!["a".into()],
            |_, _| Ok(()),
        );
        JobManager::global(cx).update(cx, |jobs, cx| jobs.start_held(job, cx))
    });
    h.dispatch(cx, Command::ShowJobs);
    cx.run_until_parked();
    let repaints = Rc::new(Cell::new(0));
    let count = repaints.clone();
    cx.update(|cx| {
        cx.observe(&h.workspace, move |_, _| count.set(count.get() + 1))
            .detach();
    });
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();
    assert!(repaints.get() >= 1);
}

#[gpui::test]
fn show_jobs_from_the_palette_drops_the_remembered_focus(cx: &mut TestAppContext) {
    let h = harness(cx);
    h.window
        .update(cx, |_, w, cx| {
            let focus = h.workspace.read(cx).explorer_focus(cx);
            w.focus(&focus, cx);
        })
        .unwrap();
    h.dispatch(cx, Command::Palette);
    h.window
        .update(cx, |_, w, cx| {
            h.workspace.update(cx, |ws, cx| {
                assert!(ws.palette_prior_focus.is_some());
                ws.run_palette_command(Command::ShowJobs, w, cx);
                assert!(ws.palette_prior_focus.is_none());
                assert!(ws.palette_files_focus.is_none());
            });
        })
        .unwrap();
}

fn has_stage_dirs(dir: &Path) -> bool {
    std::fs::read_dir(dir).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".omni-job-")
    })
}

#[gpui::test]
fn submit_observed_delivers_success_and_cancel_without_tying_lifetime(cx: &mut TestAppContext) {
    let _h = harness(cx);

    // Success delivers message and output state.
    let rx = cx.update(|cx| {
        JobManager::global(cx).update(cx, |jobs, cx| {
            jobs.submit_observed(
                Job::new(
                    JobKind::Convert,
                    ConcurrencyClass::CpuBounded,
                    "Observed ok",
                    vec!["a".into()],
                    |ctx, _| {
                        ctx.skip("ok");
                        ctx.completion_message("done");
                        Ok(())
                    },
                ),
                cx,
            )
            .1
        })
    });
    cx.run_until_parked();
    let result = smol::block_on(rx).unwrap();
    assert_eq!(result.state, JobState::Succeeded);
    assert_eq!(result.message.as_deref(), Some("done"));

    // Cancelling a queued job resolves the waiter with Cancelled.
    let held = cx.update(|cx| {
        let job = Job::new(
            JobKind::PdfExport,
            ConcurrencyClass::HeavyExclusive,
            "Hold slot",
            vec!["h".into()],
            |_, _| Err("cancelled".into()),
        );
        JobManager::global(cx).update(cx, |jobs, cx| jobs.start_held(job, cx))
    });
    let (queued_id, queued_rx) = cx.update(|cx| {
        JobManager::global(cx).update(cx, |jobs, cx| {
            jobs.submit_observed(
                Job::new(
                    JobKind::PdfExport,
                    ConcurrencyClass::HeavyExclusive,
                    "Queued pdf",
                    vec!["q".into()],
                    |ctx, _| {
                        ctx.skip("ran");
                        Ok(())
                    },
                ),
                cx,
            )
        })
    });
    cx.update(|cx| {
        JobManager::global(cx).update(cx, |jobs, cx| jobs.cancel(queued_id, cx));
    });
    let cancelled = smol::block_on(queued_rx).unwrap();
    assert_eq!(cancelled.state, JobState::Cancelled);

    let (held_id, report) = (held.id(), held.run());
    cx.update(|cx| {
        JobManager::global(cx).update(cx, |jobs, cx| jobs.finish_held(held_id, report, cx));
    });

    // Dropping the receiver must not cancel the job.
    let out = std::env::temp_dir()
        .join(format!("omni-621-drop-rx-{}", std::process::id()))
        .with_extension("txt");
    let _ = std::fs::remove_file(&out);
    let target = out.clone();
    let (_, dropped_rx) = cx.update(|cx| {
        JobManager::global(cx).update(cx, |jobs, cx| {
            jobs.submit_observed(
                Job::new(
                    JobKind::Convert,
                    ConcurrencyClass::CpuBounded,
                    "Drop rx",
                    vec!["x".into()],
                    move |ctx, _| {
                        let stage = omni_core::jobs::JobStage::beside(&target)
                            .map_err(|e| e.to_string())?;
                        let staged = stage.file("out.txt");
                        std::fs::write(&staged, b"survived").map_err(|e| e.to_string())?;
                        ctx.publish(&staged, &target, omni_core::jobs::Collision::Refuse)?;
                        Ok(())
                    },
                ),
                cx,
            )
        })
    });
    drop(dropped_rx);
    cx.run_until_parked();
    assert_eq!(std::fs::read(&out).unwrap(), b"survived");
    let _ = std::fs::remove_file(&out);
}

#[gpui::test]
fn image_save_copy_submits_to_job_manager_and_survives_tab_close(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join("pic.png");
    image::RgbaImage::from_pixel(4, 2, image::Rgba([10, 120, 200, 255]))
        .save(&path)
        .unwrap();
    let original = std::fs::read(&path).unwrap();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(Store::open(Path::new(":memory:")).unwrap()));
        crate::commands::install(cx);
    });
    let (window, workspace) = window(cx, vec![path.clone()]);
    cx.run_until_parked();

    window
        .update(cx, |_, _, cx| {
            let tab = workspace.read(cx).state.current();
            let view = match workspace.read(cx).views.get(&tab) {
                Some(crate::tab_view::TabView::Image(view)) => Some(view.clone()),
                _ => None,
            };
            if let Some(view) = view {
                view.update(cx, |view, cx| view.save_copy(cx).detach());
            }
        })
        .unwrap();
    cx.update(|cx| {
        let jobs = JobManager::global(cx).read(cx);
        assert!(jobs.queue().active().iter().any(|r| {
            r.kind() == JobKind::Convert && r.class() == ConcurrencyClass::CpuBounded
        }));
    });
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |ws, cx| ws.run(Command::Close, window, cx))
        })
        .unwrap();
    cx.run_until_parked();

    let copy = dir.path().canonicalize().unwrap().join("pic-edited.png");
    assert!(copy.exists(), "expected {copy:?} to be written");
    assert_eq!(std::fs::read(&path).unwrap(), original);
    assert!(!has_stage_dirs(dir.path()));
}

#[gpui::test]
fn audio_export_submits_to_job_manager_and_survives_tab_close(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join("tone.wav");
    let wav = omni_core::audio_edit::AudioBuffer::new(8000, 1, vec![0.1; 800])
        .encode_wav_pcm16()
        .unwrap();
    std::fs::write(&path, &wav).unwrap();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(Store::open(Path::new(":memory:")).unwrap()));
        crate::commands::install(cx);
    });
    let (window, workspace) = window(cx, vec![path.clone()]);
    cx.run_until_parked();

    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |ws, cx| {
                ws.run(
                    Command::Viewer(ViewerCommand::Audio(
                        crate::viewer_commands::AudioCommand::ExportTags,
                    )),
                    window,
                    cx,
                )
            })
        })
        .unwrap();
    cx.update(|cx| {
        let jobs = JobManager::global(cx).read(cx);
        assert!(jobs.queue().active().iter().any(|r| {
            r.kind() == JobKind::AudioExport && r.class() == ConcurrencyClass::CpuBounded
        }));
    });
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |ws, cx| ws.run(Command::Close, window, cx))
        })
        .unwrap();
    cx.run_until_parked();

    let copy = dir.path().canonicalize().unwrap().join("tone-copy.json");
    assert!(copy.exists(), "expected {copy:?} to be written");
    assert_eq!(std::fs::read(&path).unwrap(), wav);
    assert!(!has_stage_dirs(dir.path()));
}

#[gpui::test]
fn sheet_export_submits_to_job_manager_and_survives_tab_close(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join("data.csv");
    std::fs::write(&path, b"a,b\n1,2\n").unwrap();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(Store::open(Path::new(":memory:")).unwrap()));
        crate::commands::install(cx);
    });
    let (window, workspace) = window(cx, vec![path.clone()]);
    cx.run_until_parked();

    window
        .update(cx, |_, _, cx| {
            let tab = workspace.read(cx).state.current();
            let view = match workspace.read(cx).views.get(&tab) {
                Some(crate::tab_view::TabView::Sheet(view)) => Some(view.clone()),
                _ => None,
            };
            if let Some(view) = view {
                view.update(cx, |view, cx| view.export_copy_for_test(cx));
            }
        })
        .unwrap();
    cx.update(|cx| {
        let jobs = JobManager::global(cx).read(cx);
        assert!(jobs.queue().active().iter().any(|r| {
            r.kind() == JobKind::Convert && r.class() == ConcurrencyClass::CpuBounded
        }));
    });
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |ws, cx| ws.run(Command::Close, window, cx))
        })
        .unwrap();
    cx.run_until_parked();

    let copy = dir.path().canonicalize().unwrap().join("data-sheet-1.csv");
    assert!(copy.exists(), "expected {copy:?} to be written");
    assert!(!has_stage_dirs(dir.path()));
}

#[gpui::test]
fn pdf_export_submits_to_job_manager_survives_close_and_cancels_cleanly(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join("sample.pdf");
    std::fs::write(&path, crate::pdf::form_window_tests::build_form_test_pdf()).unwrap();
    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(Store::open(Path::new(":memory:")).unwrap()));
        crate::commands::install(cx);
    });
    let (window, workspace) = window(cx, vec![path.clone()]);
    // Wait briefly for the real PDFium worker to open the document.
    for _ in 0..50 {
        cx.run_until_parked();
        let ready = cx.update(|cx| {
            let ws = workspace.read(cx);
            let tab = ws.state.current();
            ws.views
                .get(&tab)
                .and_then(|v| match v {
                    crate::tab_view::TabView::Pdf(pdf) => Some(pdf.read(cx).is_loaded_for_test()),
                    _ => None,
                })
                .unwrap_or(false)
        });
        if ready {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    // Export current page as PNG through the real command, then close the tab.
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |ws, cx| {
                ws.run(
                    Command::Viewer(ViewerCommand::Pdf(
                        crate::viewer_commands::PdfCommand::ExportCurrentPageAsPng,
                    )),
                    window,
                    cx,
                )
            })
        })
        .unwrap();
    let submitted = cx.update(|cx| {
        JobManager::global(cx)
            .read(cx)
            .queue()
            .active()
            .iter()
            .any(|r| {
                r.kind() == JobKind::PdfExport && r.class() == ConcurrencyClass::HeavyExclusive
            })
    });
    if !submitted {
        // PDFium unavailable in environment: skip cleanly.
        return;
    }
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |ws, cx| ws.run(Command::Close, window, cx))
        })
        .unwrap();
    for _ in 0..100 {
        cx.run_until_parked();
        if cx.update(|cx| !JobManager::global(cx).read(cx).has_active()) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let out = dir.path().canonicalize().unwrap().join("sample-page-1.png");
    assert!(out.exists(), "expected {out:?} to be written");
    assert!(!has_stage_dirs(dir.path()));

    // Verify cancelling a second PDF export from the Activity Pill writes nothing
    // and leaves no staging directory behind.
    let cancel_dir = tempfile::tempdir().unwrap();
    let cancel_path = cancel_dir.path().canonicalize().unwrap().join("cancel.pdf");
    std::fs::write(
        &cancel_path,
        crate::pdf::form_window_tests::build_form_test_pdf(),
    )
    .unwrap();
    let (cancel_win, cancel_ws) = self::window(cx, vec![cancel_path]);
    for _ in 0..50 {
        cx.run_until_parked();
        let ready = cx.update(|cx| {
            let ws = cancel_ws.read(cx);
            let tab = ws.state.current();
            ws.views
                .get(&tab)
                .and_then(|v| match v {
                    crate::tab_view::TabView::Pdf(pdf) => Some(pdf.read(cx).is_loaded_for_test()),
                    _ => None,
                })
                .unwrap_or(false)
        });
        if ready {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    cancel_win
        .update(cx, |_, window, cx| {
            cancel_ws.update(cx, |ws, cx| {
                ws.run(
                    Command::Viewer(ViewerCommand::Pdf(
                        crate::viewer_commands::PdfCommand::ExportCurrentPageAsPng,
                    )),
                    window,
                    cx,
                );
                ws.run(Command::CancelCurrentJob, window, cx);
            })
        })
        .unwrap();
    for _ in 0..100 {
        cx.run_until_parked();
        if cx.update(|cx| !JobManager::global(cx).read(cx).has_active()) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        !cancel_dir
            .path()
            .canonicalize()
            .unwrap()
            .join("cancel-page-1.png")
            .exists()
    );
    assert!(!has_stage_dirs(cancel_dir.path()));
}

#[gpui::test]
fn docx_and_epub_exports_submit_to_job_manager_and_survive_tab_close(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let docx_path = dir.path().canonicalize().unwrap().join("note.docx");
    let mut file = std::fs::File::create(&docx_path).unwrap();
    crate::docx_edit::simplified_copy(&mut file, "Hello Omni").unwrap();
    drop(file);
    let docx_out = dir.path().canonicalize().unwrap().join("note-copy.txt");

    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(Store::open(Path::new(":memory:")).unwrap()));
        crate::commands::install(cx);
    });
    let (window, workspace) = window(cx, vec![docx_path]);
    cx.run_until_parked();

    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |ws, cx| {
                ws.run(
                    Command::Viewer(ViewerCommand::Doc(
                        crate::viewer_commands::DocCommand::Export(crate::docx::DocExport::Text),
                    )),
                    window,
                    cx,
                )
            })
        })
        .unwrap();
    cx.simulate_prompt_answer("Choose Location…");
    cx.run_until_parked();
    let chosen_docx = docx_out.clone();
    cx.simulate_new_path_selection(move |_| Some(chosen_docx));
    // Pump until the save panel resolves and submits to JobManager, then close tab.
    cx.run_until_parked();
    cx.update(|cx| {
        let jobs = JobManager::global(cx).read(cx);
        let saw_job = jobs
            .queue()
            .active()
            .iter()
            .chain(jobs.queue().recent())
            .any(|r| r.kind() == JobKind::Convert && r.title() == "Export as .txt");
        assert!(saw_job, "expected DOCX export job in JobManager");
    });
    assert_eq!(
        std::fs::read_to_string(&docx_out).unwrap().trim(),
        "Hello Omni"
    );
    window
        .update(cx, |_, window, cx| {
            workspace.update(cx, |ws, cx| ws.run(Command::Close, window, cx))
        })
        .unwrap();
    assert!(!has_stage_dirs(dir.path()));

    // EPUB PDF export
    let epub_path = dir.path().canonicalize().unwrap().join("book.epub");
    crate::epub_dispatch_test::write_epub(&epub_path);
    let epub_out = dir.path().canonicalize().unwrap().join("book.pdf");
    let (epub_win, epub_ws) = self::window(cx, vec![epub_path]);
    cx.run_until_parked();
    epub_win
        .update(cx, |_, window, cx| {
            epub_ws.update(cx, |ws, cx| {
                ws.run(
                    Command::Viewer(ViewerCommand::Epub(
                        crate::viewer_commands::EpubCommand::ExportPdf,
                    )),
                    window,
                    cx,
                )
            })
        })
        .unwrap();
    cx.run_until_parked();
    let chosen_epub = epub_out.clone();
    cx.simulate_new_path_selection(move |_| Some(chosen_epub));
    cx.run_until_parked();
    cx.update(|cx| {
        let jobs = JobManager::global(cx).read(cx);
        let saw_epub = jobs
            .queue()
            .active()
            .iter()
            .chain(jobs.queue().recent())
            .any(|r| r.kind() == JobKind::PdfExport && r.title() == "Export book as PDF");
        assert!(saw_epub, "expected EPUB export job in JobManager");
    });
    assert!(epub_out.exists(), "expected {epub_out:?} to be written");
    assert!(!has_stage_dirs(dir.path()));
}
