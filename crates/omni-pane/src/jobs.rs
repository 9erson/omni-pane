//! App-scoped background jobs (#618): the GPUI side of [`omni_core::jobs`].
//!
//! One [`JobManager`] serves every window. It runs job closures on the
//! background executor and repaints from polled progress, so a job neither
//! belongs to the tab that started it nor floods the UI. Runtime-only.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use futures::channel::oneshot;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, Global, Role, SharedString, Window, div,
    prelude::*, px,
};
use gpui_component::live_region::LiveRegion;
use gpui_component::{ActiveTheme, Icon, IconName, Sizable, spinner::Spinner};
use omni_core::jobs::{
    Collision, ConcurrencyClass, Job, JobContext, JobId, JobItemOutcome, JobKind, JobPill,
    JobQueue, JobStage, JobState,
};
use omni_core::media_transforms::{MediaPreset, apply_preset, output_name};

use crate::Workspace;
use crate::commands::Command;

/// How often running jobs may repaint: at most 10 Hz.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

/// Outcome delivered to a caller awaiting a submitted job.
#[derive(Clone, Debug)]
pub(crate) struct JobResult {
    pub(crate) state: JobState,
    pub(crate) message: Option<String>,
    pub(crate) outputs: Vec<PathBuf>,
    pub(crate) first_error: Option<String>,
}

#[derive(Default)]
pub(crate) struct JobManager {
    queue: JobQueue,
    /// A progress poll is scheduled. It stops once nothing is active.
    polling: bool,
    waiters: HashMap<JobId, oneshot::Sender<JobResult>>,
    /// The quit prompt is showing or a confirmed quit is waiting on cleanup.
    /// App-wide, so no second window stacks another prompt (#620).
    pub(crate) quit_pending: bool,
}

struct GlobalJobs(Entity<JobManager>);
impl Global for GlobalJobs {}

impl JobManager {
    /// The app's manager, created on first use.
    pub(crate) fn global(cx: &mut App) -> Entity<Self> {
        if let Some(jobs) = cx.try_global::<GlobalJobs>() {
            return jobs.0.clone();
        }
        let jobs = cx.new(|_| Self::default());
        cx.set_global(GlobalJobs(jobs.clone()));
        jobs
    }

    pub(crate) fn queue(&self) -> &JobQueue {
        &self.queue
    }

    /// Start `job` without executing it, so tests can observe it running.
    #[cfg(test)]
    pub(crate) fn start_held(
        &mut self,
        job: Job,
        cx: &mut Context<Self>,
    ) -> omni_core::jobs::JobRun {
        self.queue.enqueue(job, 0);
        cx.notify();
        self.queue.start_ready(0).remove(0)
    }

    #[cfg(test)]
    pub(crate) fn finish_held(
        &mut self,
        id: JobId,
        report: omni_core::jobs::JobReport,
        cx: &mut Context<Self>,
    ) {
        self.queue.finish(id, report, 0);
        cx.notify();
    }

    pub(crate) fn has_active(&self) -> bool {
        !self.queue.active().is_empty()
    }

    pub(crate) fn active_count(&self) -> usize {
        self.queue.active_count()
    }

    pub(crate) fn has_completed(&self) -> bool {
        self.queue.has_completed()
    }

    pub(crate) fn has_retryable_failure(&self) -> bool {
        self.queue.has_retryable_failure()
    }

    pub(crate) fn pills(&self) -> Vec<JobPill> {
        self.queue.pills()
    }

    /// Queue `job` and start it as soon as its class has a free slot.
    /// Observe this entity to follow it through [`JobQueue::get`].
    pub(crate) fn submit(&mut self, job: Job, cx: &mut Context<Self>) -> JobId {
        let id = self.queue.enqueue(job, crate::epoch_ms());
        self.start_ready(cx);
        self.poll_while_active(cx);
        id
    }

    /// Queue `job` and return both its id and a completion receiver.
    /// Dropping the receiver never cancels or disrupts the job.
    pub(crate) fn submit_observed(
        &mut self,
        job: Job,
        cx: &mut Context<Self>,
    ) -> (JobId, oneshot::Receiver<JobResult>) {
        let id = self.submit(job, cx);
        let (tx, rx) = oneshot::channel();
        self.waiters.insert(id, tx);
        self.notify_waiters();
        (id, rx)
    }

    pub(crate) fn cancel(&mut self, id: JobId, cx: &mut Context<Self>) {
        if self.queue.cancel(id, crate::epoch_ms()) {
            self.notify_waiters();
            self.settle(cx);
        }
    }

    pub(crate) fn cancel_current(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.queue.current().map(|record| record.id()) {
            self.cancel(id, cx);
        }
    }

    pub(crate) fn cancel_all(&mut self, cx: &mut Context<Self>) {
        self.queue.cancel_all(crate::epoch_ms());
        self.notify_waiters();
        self.settle(cx);
    }

    pub(crate) fn retry_failed(&mut self, id: JobId, cx: &mut Context<Self>) -> Option<JobId> {
        let job = self.queue.retry_failed(id)?;
        Some(self.submit(job, cx))
    }

    pub(crate) fn retry_last_failed(&mut self, cx: &mut Context<Self>) -> Option<JobId> {
        let id = self.queue.last_failed_id()?;
        self.retry_failed(id, cx)
    }

    pub(crate) fn clear_completed(&mut self, cx: &mut Context<Self>) {
        if self.queue.has_completed() {
            self.queue.clear_completed();
            cx.notify();
        }
    }

    pub(crate) fn dismiss(&mut self, id: JobId, cx: &mut Context<Self>) {
        if self.queue.acknowledge(id) {
            cx.notify();
        }
    }

    pub(crate) fn dismiss_newest(&mut self, cx: &mut Context<Self>) {
        if self.queue.acknowledge_newest() {
            cx.notify();
        }
    }

    fn start_ready(&mut self, cx: &mut Context<Self>) {
        for run in self.queue.start_ready(crate::epoch_ms()) {
            let id = run.id();
            let kind = self
                .queue
                .get(id)
                .map(|record| record.kind())
                .map(|kind| kind.slug())
                .unwrap_or("unknown");
            let started = std::time::Instant::now();
            let work = cx.background_executor().spawn(async move {
                let result = run.run();
                omni_core::workflow::emit_duration(
                    "job_run",
                    started.elapsed().as_micros(),
                    &[("kind", kind)],
                );
                result
            });
            cx.spawn(async move |this, cx| {
                let report = work.await;
                let _ = this.update(cx, |this, cx| {
                    this.queue.finish(id, report, crate::epoch_ms());
                    this.notify_waiters();
                    this.start_ready(cx);
                    this.settle(cx);
                });
            })
            .detach();
        }
        cx.notify();
    }

    fn notify_waiters(&mut self) {
        let done: Vec<JobId> = self
            .waiters
            .keys()
            .copied()
            .filter(|id| self.queue.get(*id).is_some_and(|r| !r.state().is_active()))
            .collect();
        for id in done {
            if let Some(tx) = self.waiters.remove(&id)
                && let Some(record) = self.queue.get(id)
            {
                let first_error = record.outcomes().iter().find_map(|outcome| match outcome {
                    JobItemOutcome::Failed { message, .. } => Some(message.clone()),
                    _ => None,
                });
                let _ = tx.send(JobResult {
                    state: record.state(),
                    message: record.message().map(str::to_owned),
                    outputs: record.outputs().map(PathBuf::from).collect(),
                    first_error,
                });
            }
        }
    }

    /// Repaint after jobs ended and retire their pills in due course.
    fn settle(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(JobQueue::FINISHED_PILL_MS))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.queue.expire_finished(crate::epoch_ms()) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn poll_while_active(&mut self, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.polling, true) {
            return;
        }
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(PROGRESS_INTERVAL).await;
                let active = this.update(cx, |this, cx| {
                    if this.queue.poll_progress() {
                        cx.notify();
                    }
                    this.polling = this.has_active();
                    this.polling
                });
                if !active.unwrap_or(false) {
                    break;
                }
            }
        })
        .detach();
    }
}

/// A one-click image preset as a managed job. The source is never modified;
/// the result lands beside it under the first free name.
pub(crate) fn image_transform(source: PathBuf, preset: MediaPreset) -> Job {
    Job::new(
        JobKind::Convert,
        ConcurrencyClass::CpuBounded,
        preset.label(),
        vec![source],
        move |ctx, source| {
            transform(ctx, source, preset).inspect_err(|error| {
                if !ctx.is_cancelled() {
                    omni_core::observability::error(
                        "omni_pane::jobs",
                        "media_transform_failed",
                        format!("Media transform failed: {error}"),
                        Some(serde_json::json!({ "op": preset.slug(), "error": error })),
                    );
                }
            })
        },
    )
}

fn transform(ctx: &JobContext, source: &Path, preset: MediaPreset) -> Result<(), String> {
    let name = output_name(source, preset).ok_or("Missing file name")?;
    let wanted = source.with_file_name(&name);
    let stage = JobStage::beside(&wanted).map_err(|e| e.to_string())?;
    let staged = stage.file(&name);
    let note = apply_preset(source, &staged, preset)?;
    let output = ctx.publish(&staged, &wanted, Collision::NumberFrom(1))?;
    if preset == MediaPreset::Compress {
        ctx.completion_message(size_delta_message(source, &output));
    } else if !note.is_empty() {
        ctx.completion_message(format!("Wrote {} ({note})", crate::name(&output)));
    }
    Ok(())
}

/// "Wrote name (before → after, N% smaller)" for the optimizing operations.
pub(crate) fn size_delta_message(source: &Path, output: &Path) -> String {
    let len = |path: &Path| std::fs::metadata(path).map_or(0, |m| m.len());
    format!(
        "Wrote {} ({})",
        crate::name(output),
        omni_core::media_transforms::size_delta_summary(len(source), len(output))
    )
}

impl Workspace {
    /// The runtime-only Activity Pill, stacked under the toasts. Renders
    /// nothing when no job is active or awaiting acknowledgement.
    pub(crate) fn activity_pills(&self, cx: &Context<Self>) -> Vec<AnyElement> {
        self.jobs
            .read(cx)
            .pills()
            .into_iter()
            .map(|pill| self.activity_pill(pill, cx))
            .collect()
    }

    /// Jobs starting, finishing and failing, said without moving focus.
    pub(crate) fn job_announcements(&self, w: &Window, cx: &Context<Self>) -> Vec<LiveRegion> {
        if !w.is_a11y_active() {
            return Vec::new();
        }
        self.jobs
            .read(cx)
            .queue()
            .announcements()
            .into_iter()
            .map(|said| {
                crate::ui::said(
                    SharedString::from(format!("job-said-{:?}", said.job)),
                    said.text,
                    said.failed,
                )
            })
            .collect()
    }

    fn activity_pill(&self, pill: JobPill, cx: &Context<Self>) -> AnyElement {
        let JobPill {
            job,
            label,
            active,
            cancelling,
            outputs,
        } = pill;
        // The pill is the window's jobs button, so it also counts them.
        let count = self.jobs.read(cx).active_count();
        let name = match count {
            _ if !active => label.clone(),
            1 => format!("{label}, 1 active job"),
            _ => format!("{label}, {count} active jobs"),
        };
        let row = div()
            .id(SharedString::from(format!("job-pill-{job:?}")))
            .role(Role::Button)
            .aria_label(name)
            .when(self.has_overlay(), |d| {
                d.a11y_synthetic_children(|builder| builder.parent_node().set_hidden())
            })
            .debug_selector(move || {
                if active {
                    "job-active".into()
                } else {
                    "job-finished".into()
                }
            })
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .py_1()
            .rounded_md()
            .text_sm()
            .bg(cx.theme().popover)
            .border_1()
            .border_color(cx.theme().border)
            .text_color(cx.theme().foreground)
            .shadow_md()
            .cursor_pointer()
            .max_w(gpui::relative(0.7))
            .when(active, |row| {
                row.child(if crate::drag::reduce_motion() {
                    Icon::new(IconName::Loader).xsmall().into_any_element()
                } else {
                    Spinner::new().xsmall().into_any_element()
                })
            })
            .child(div().min_w_0().truncate().child(label));
        if active {
            return row
                .when(!cancelling, |row| {
                    row.child(
                        pill_button("job-cancel", "Cancel", cx).on_click(cx.listener(
                            move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.jobs.update(cx, |jobs, cx| jobs.cancel(job, cx));
                            },
                        )),
                    )
                })
                .on_click(cx.listener(|this, _, w, cx| this.open_jobs_popover(w, cx)))
                .into_any_element();
        }
        let single = (outputs.len() == 1).then(|| outputs[0].clone());
        row.when(!outputs.is_empty(), |row| {
            row.child(
                pill_button("job-reveal", "Reveal", cx).on_click(cx.listener(
                    move |this, _, w, cx| {
                        cx.stop_propagation();
                        this.run_with_targets(Command::ShowInFinder, Some(outputs.clone()), w, cx);
                    },
                )),
            )
        })
        .when_some(single, |row, output| {
            row.child(pill_button("job-open", "Open", cx).on_click(cx.listener(
                move |this, _, w: &mut Window, cx| {
                    cx.stop_propagation();
                    this.finish_pill(job, cx);
                    this.open_job_output(output.clone(), w, cx);
                },
            )))
        })
        .child(
            pill_button("job-dismiss", "×", cx).on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.finish_pill(job, cx);
            })),
        )
        .on_click(cx.listener(|this, _, w, cx| this.open_jobs_popover(w, cx)))
        .into_any_element()
    }

    fn finish_pill(&mut self, job: JobId, cx: &mut Context<Self>) {
        self.jobs.update(cx, |jobs, cx| jobs.dismiss(job, cx));
    }
}

fn pill_button(
    id: &'static str,
    label: &'static str,
    cx: &Context<Workspace>,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .role(Role::Button)
        // The dismiss button shows only a glyph.
        .aria_label(if label == "×" { "Dismiss" } else { label })
        .debug_selector(move || id.into())
        .flex_shrink_0()
        .px_2()
        .py(px(2.))
        .rounded_sm()
        .border_1()
        .border_color(cx.theme().border)
        .cursor_pointer()
        .hover(|s| s.bg(cx.theme().muted))
        .child(label)
}
