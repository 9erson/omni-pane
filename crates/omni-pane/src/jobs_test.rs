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
        visual.update(|window, cx| window.draw(cx).clear());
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
            window.focus(&focus);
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
    h.click(cx, "jobs-expand-Mixed Batch");

    let mut visual = VisualTestContext::from_window(h.window.into(), cx);
    visual.update(|window, cx| window.draw(cx).clear());
    assert!(visual.debug_bounds("jobs-outcomes-list").is_some());
    assert!(visual.debug_bounds("job-outcome-written-0").is_some());
    assert!(visual.debug_bounds("job-outcome-skipped-1").is_some());
    assert!(visual.debug_bounds("job-outcome-failed-2").is_some());
    drop(visual);

    // Click-to-copy error reason copies exact diagnostic to clipboard.
    h.click(cx, "job-outcome-copy-2");
    let copied = cx.update(|cx| cx.read_from_clipboard().and_then(|item| item.text()));
    assert_eq!(copied.as_deref(), Some("Permission denied: bad.txt"));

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
