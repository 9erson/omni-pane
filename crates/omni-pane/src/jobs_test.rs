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
