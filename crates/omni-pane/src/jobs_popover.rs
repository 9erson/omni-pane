//! Runtime-only Job Activity Popover (#620): queue, bounded session history,
//! expandable per-item outcomes (Written / Skipped / Failed), click-to-copy
//! diagnostics, Reveal in Finder, Open Output, Cancel, Retry Failed, and
//! Clear Completed.

use crate::surface_a11y::OnPress as _;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui::{
    AnyElement, ClipboardItem, Context, FocusHandle, KeyDownEvent, Role, SharedString, Task,
    Window, div, prelude::*, px,
};
use gpui_component::{ActiveTheme, Icon, IconName, Sizable, spinner::Spinner};
use omni_core::jobs::{JobId, JobItemOutcome, JobRecord, JobState, format_elapsed};
use omni_core::media_transforms::size_delta_summary;
use omni_core::tab_footer::format_bytes;

use crate::Workspace;
use crate::commands::{Command, Overlay};

const ELAPSED_TICK: Duration = Duration::from_secs(1);

/// Runtime-only state of an open Job Activity Popover. Dropped when closed
/// and never persisted.
pub(crate) struct JobsPopover {
    pub(crate) focus: FocusHandle,
    /// Jobs whose per-item outcome rows are expanded.
    pub(crate) expanded: BTreeSet<JobId>,
    /// Repaints the elapsed labels; dropped with the popover.
    _tick: Task<()>,
}

impl JobsPopover {
    pub(crate) fn new(focus: FocusHandle, cx: &mut Context<Workspace>) -> Self {
        let tick = cx.spawn(async |this, cx| {
            loop {
                cx.background_executor().timer(ELAPSED_TICK).await;
                let alive = this.update(cx, |this, cx| {
                    if this.jobs.read(cx).has_active() {
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        });
        Self {
            _tick: tick,
            focus,
            expanded: BTreeSet::new(),
        }
    }

    pub(crate) fn toggle_expanded(&mut self, id: JobId) {
        if !self.expanded.remove(&id) {
            self.expanded.insert(id);
        }
    }

    pub(crate) fn is_expanded(&self, id: JobId) -> bool {
        self.expanded.contains(&id)
    }
}

impl Workspace {
    /// Open the runtime-only Job Activity Popover, hiding native browser and
    /// video views beneath it through `ensure_visible`.
    pub(crate) fn open_jobs_popover(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.overlay, Some(Overlay::Jobs(_))) {
            return;
        }
        let focus = cx.focus_handle();
        w.focus(&focus, cx);
        self.set_overlay(Overlay::Jobs(JobsPopover::new(focus, cx)));
        self.ensure_visible(w, cx);
        cx.notify();
    }

    /// Close the Job Activity Popover and restore native browser/video views
    /// and previous tab focus.
    pub(crate) fn close_jobs_popover(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.overlay, Some(Overlay::Jobs(_))) {
            return;
        }
        self.dismiss_overlay();
        self.ensure_visible(w, cx);
        self.focus_after_overlay(w, cx);
        cx.notify();
    }

    /// Open a job's output, unless it has since been moved or deleted: opening
    /// a missing path would leave an empty tab and a Recents entry.
    pub(crate) fn open_job_output(
        &mut self,
        path: PathBuf,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !path.exists() {
            let name = short_name(&path);
            self.report_failure(format!("{name} was moved or deleted"), cx);
            return;
        }
        self.close_jobs_popover(w, cx);
        self.open_path(path, false, w, cx);
    }

    fn copy_job_error(&mut self, message: &str, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(message.to_owned()));
        self.report_toast("Error reason copied", cx);
    }

    pub(crate) fn jobs_popover_toggle_expanded(&mut self, id: JobId, cx: &mut Context<Self>) {
        if let Some(Overlay::Jobs(popover)) = self.overlay_mut() {
            popover.toggle_expanded(id);
            cx.notify();
        }
    }
}

/// Snapshot of a single outcome row so render closures hold owned values.
enum OutcomeRow {
    Written {
        source_name: String,
        output: PathBuf,
        output_name: String,
        bytes: u64,
        /// The source size, for a compressed copy (#607).
        before: Option<u64>,
    },
    Skipped {
        source_name: String,
        reason: String,
    },
    Failed {
        source_name: String,
        message: String,
    },
}

/// Snapshot of one job row, keeping borrows out of event closures.
struct JobSnapshot {
    id: JobId,
    title: String,
    state: JobState,
    cancelling: bool,
    status_line: String,
    fraction: Option<f32>,
    elapsed: String,
    item_count: usize,
    can_cancel: bool,
    can_retry: bool,
    outputs: Vec<PathBuf>,
    outcomes: Vec<OutcomeRow>,
    expanded: bool,
}

fn snapshot_job(record: &JobRecord, now: u64, expanded: bool) -> JobSnapshot {
    let progress = record.progress();
    let status_line = if record.state().is_active() {
        if record.is_cancelling() {
            "Cancelling…".to_owned()
        } else if record.state() == JobState::Queued {
            "Queued".to_owned()
        } else {
            let mut parts = Vec::new();
            if progress.total > 1 {
                let current = (progress.completed + 1).min(progress.total);
                parts.push(format!("{current}/{}", progress.total));
            }
            if let Some(fraction) = progress.fraction {
                parts.push(format!("{}%", (fraction * 100.0) as u32));
            }
            if !progress.label.is_empty() {
                parts.push(progress.label.clone());
            }
            if parts.is_empty() {
                record.kind().verb().to_owned()
            } else {
                parts.join(" · ")
            }
        }
    } else {
        record.headline()
    };

    let outcomes = record
        .outcomes()
        .iter()
        .map(|outcome| match outcome {
            JobItemOutcome::Written {
                source,
                output,
                bytes,
            } => OutcomeRow::Written {
                source_name: short_name(source),
                output: output.clone(),
                output_name: short_name(output),
                bytes: *bytes,
                before: compressed_from(source, output),
            },
            JobItemOutcome::Skipped { source, reason } => OutcomeRow::Skipped {
                source_name: short_name(source),
                reason: reason.clone(),
            },
            JobItemOutcome::Failed { source, message } => OutcomeRow::Failed {
                source_name: short_name(source),
                message: message.clone(),
            },
        })
        .collect();

    JobSnapshot {
        id: record.id(),
        title: record.title().to_owned(),
        state: record.state(),
        cancelling: record.is_cancelling(),
        status_line,
        fraction: record
            .state()
            .is_active()
            .then_some(progress.fraction)
            .flatten(),
        elapsed: format_elapsed(record.elapsed_ms(now)),
        item_count: record.item_count(),
        can_cancel: record.can_cancel(),
        can_retry: record.can_retry(),
        outputs: record.outputs().map(PathBuf::from).collect(),
        outcomes,
        expanded,
    }
}

fn short_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

fn state_badge(
    state: JobState,
    cancelling: bool,
    cx: &Context<Workspace>,
) -> (&'static str, gpui::Hsla) {
    let theme = cx.theme();
    if cancelling {
        return ("Cancelling", theme.muted_foreground);
    }
    match state {
        JobState::Queued => ("Queued", theme.muted_foreground),
        JobState::Running => ("Running", theme.accent),
        JobState::Succeeded => ("Done", theme.muted_foreground),
        JobState::CompletedWithErrors => ("Partial", theme.danger),
        JobState::Cancelled => ("Cancelled", theme.muted_foreground),
        JobState::Failed => ("Failed", theme.danger),
    }
}

fn action_button(
    id: impl Into<SharedString>,
    selector: String,
    label: &'static str,
    cx: &Context<Workspace>,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id.into())
        .role(Role::Button)
        .aria_label(label)
        .debug_selector(move || selector.clone())
        .flex_shrink_0()
        .px_2()
        .py(px(2.))
        .rounded(px(4.))
        .border_1()
        .border_color(cx.theme().border)
        .text_size(px(11.))
        .cursor_pointer()
        .hover(|s| s.bg(cx.theme().muted))
        .child(label)
}

/// The original's size when `output` is a compressed copy of it; the original
/// is never rewritten, so it can be read back.
fn compressed_from(source: &std::path::Path, output: &std::path::Path) -> Option<u64> {
    output
        .file_stem()?
        .to_string_lossy()
        .contains("-compressed")
        .then(|| std::fs::metadata(source).ok().map(|meta| meta.len()))?
}

fn render_outcome_row(
    job_id: JobId,
    index: usize,
    row: OutcomeRow,
    cx: &Context<Workspace>,
) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    let danger = cx.theme().danger;
    let border = cx.theme().border;
    let raw_id = format!("{job_id:?}");
    match row {
        OutcomeRow::Written {
            source_name,
            output,
            output_name,
            bytes,
            before,
        } => {
            let reveal_target = vec![output.clone()];
            let open_target = output;
            div()
                .id(SharedString::from(format!("job-outcome-{raw_id}-{index}")))
                .debug_selector(move || format!("job-outcome-written-{index}"))
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .px_2()
                .py(px(3.))
                .rounded(px(4.))
                .border_1()
                .border_color(border)
                .text_size(px(11.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .min_w_0()
                        .child(
                            div()
                                .flex_shrink_0()
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(muted)
                                .child("Written"),
                        )
                        .child(
                            div().min_w_0().truncate().child(gpui::Text::new(
                                "written".into(),
                                format!(
                                    "{source_name} → {output_name} ({})",
                                    before.map_or_else(
                                        || format_bytes(bytes),
                                        |before| size_delta_summary(before, bytes)
                                    )
                                )
                                .into(),
                            )),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .flex_shrink_0()
                        .child(
                            action_button(
                                format!("job-outcome-reveal-{raw_id}-{index}"),
                                format!("job-outcome-reveal-{index}"),
                                "Reveal in Finder",
                                cx,
                            )
                            .on_press(cx.listener(
                                move |this, _, w, cx| {
                                    cx.stop_propagation();
                                    this.run_with_targets(
                                        Command::ShowInFinder,
                                        Some(reveal_target.clone()),
                                        w,
                                        cx,
                                    );
                                },
                            )),
                        )
                        .child(
                            action_button(
                                format!("job-outcome-open-{raw_id}-{index}"),
                                format!("job-outcome-open-{index}"),
                                "Open Output",
                                cx,
                            )
                            .on_press(cx.listener(
                                move |this, _, w, cx| {
                                    cx.stop_propagation();
                                    this.open_job_output(open_target.clone(), w, cx);
                                },
                            )),
                        ),
                )
                .into_any_element()
        }
        OutcomeRow::Skipped {
            source_name,
            reason,
        } => div()
            .id(SharedString::from(format!("job-outcome-{raw_id}-{index}")))
            .debug_selector(move || format!("job-outcome-skipped-{index}"))
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .py(px(3.))
            .rounded(px(4.))
            .border_1()
            .border_color(border)
            .text_size(px(11.))
            .child(
                div()
                    .flex_shrink_0()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(muted)
                    .child("Skipped"),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(muted)
                    .child(format!("{source_name} — {reason}")),
            )
            .into_any_element(),
        OutcomeRow::Failed {
            source_name,
            message,
        } => {
            let copy_text = message.clone();
            let text_copy = message.clone();
            let error_selector = format!("job-outcome-error-{raw_id}-{index}");
            div()
                .id(SharedString::from(format!("job-outcome-{raw_id}-{index}")))
                .debug_selector(move || format!("job-outcome-failed-{index}"))
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .px_2()
                .py(px(3.))
                .rounded(px(4.))
                .border_1()
                .border_color(danger)
                .text_size(px(11.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .min_w_0()
                        .child(
                            div()
                                .flex_shrink_0()
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(danger)
                                .child("Failed"),
                        )
                        .child(
                            div()
                                .id(SharedString::from(error_selector.clone()))
                                .debug_selector(move || error_selector.clone())
                                .role(Role::Button)
                                .aria_label(format!("{source_name} — {message}"))
                                .min_w_0()
                                .truncate()
                                .cursor_pointer()
                                .child(format!("{source_name} — {message}"))
                                .on_press(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.copy_job_error(&text_copy, cx);
                                })),
                        ),
                )
                .child(
                    action_button(
                        format!("job-outcome-copy-{raw_id}-{index}"),
                        format!("job-outcome-copy-{index}"),
                        "Copy Error",
                        cx,
                    )
                    .on_press(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.copy_job_error(&copy_text, cx);
                    })),
                )
                .into_any_element()
        }
    }
}

fn render_job_row(job: JobSnapshot, cx: &Context<Workspace>) -> AnyElement {
    let id = job.id;
    let raw_id = format!("{id:?}");
    let has_outcomes = !job.outcomes.is_empty();
    let (badge_label, badge_color) = state_badge(job.state, job.cancelling, cx);
    let muted = cx.theme().muted_foreground;
    let border = cx.theme().border;
    let single_output = (job.outputs.len() == 1).then(|| job.outputs[0].clone());
    let outputs_for_reveal = job.outputs;
    let is_running = job.state == JobState::Running;
    let expanded = job.expanded;

    let mut header_actions = div().flex().items_center().gap_1().flex_shrink_0();
    if job.can_cancel {
        header_actions = header_actions.child(
            action_button(
                format!("jobs-cancel-{raw_id}"),
                "jobs-popover-cancel".into(),
                "Cancel",
                cx,
            )
            .on_press(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.jobs.update(cx, |jobs, cx| jobs.cancel(id, cx));
            })),
        );
    }
    if job.can_retry {
        header_actions = header_actions.child(
            action_button(
                format!("jobs-retry-{raw_id}"),
                "jobs-popover-retry".into(),
                "Retry Failed",
                cx,
            )
            .on_press(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.jobs.update(cx, |jobs, cx| {
                    jobs.retry_failed(id, cx);
                });
            })),
        );
    }
    if !outputs_for_reveal.is_empty() {
        header_actions = header_actions.child(
            action_button(
                format!("jobs-reveal-{raw_id}"),
                "jobs-popover-reveal".into(),
                "Reveal in Finder",
                cx,
            )
            .on_press(cx.listener(move |this, _, w, cx| {
                cx.stop_propagation();
                this.run_with_targets(
                    Command::ShowInFinder,
                    Some(outputs_for_reveal.clone()),
                    w,
                    cx,
                );
            })),
        );
    }
    if let Some(output) = single_output {
        header_actions = header_actions.child(
            action_button(
                format!("jobs-open-{raw_id}"),
                "jobs-popover-open".into(),
                "Open Output",
                cx,
            )
            .on_press(cx.listener(move |this, _, w, cx| {
                cx.stop_propagation();
                this.open_job_output(output.clone(), w, cx);
            })),
        );
    }
    if has_outcomes {
        header_actions = header_actions.child(
            action_button(
                format!("jobs-expand-{raw_id}"),
                format!("jobs-expand-{raw_id}"),
                if expanded { "Hide" } else { "Details" },
                cx,
            )
            .on_press(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.jobs_popover_toggle_expanded(id, cx);
            })),
        );
    }

    let mut card = div()
        .id(SharedString::from(format!("jobs-card-{raw_id}")))
        .role(Role::Group)
        .aria_label(format!("{}, {badge_label}", job.title))
        .flex()
        .flex_col()
        .gap_2()
        .p_2()
        .rounded_md()
        .border_1()
        .border_color(border)
        .bg(cx.theme().popover)
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .min_w_0()
                        .when(is_running, |row| {
                            row.child(if crate::drag::reduce_motion() {
                                Icon::new(IconName::Loader).xsmall().into_any_element()
                            } else {
                                Spinner::new().xsmall().into_any_element()
                            })
                        })
                        .child(
                            div()
                                .flex_shrink_0()
                                .px(px(5.))
                                .py(px(1.))
                                .rounded(px(4.))
                                .border_1()
                                .border_color(badge_color)
                                .text_size(px(10.))
                                .text_color(badge_color)
                                .child(badge_label),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .min_w_0()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .min_w_0()
                                                .truncate()
                                                .font_weight(gpui::FontWeight::MEDIUM)
                                                .text_size(px(12.))
                                                .child(job.title.clone()),
                                        )
                                        .when(job.item_count > 1, |row| {
                                            row.child(
                                                div()
                                                    .flex_shrink_0()
                                                    .text_size(px(11.))
                                                    .text_color(muted)
                                                    .child(format!("{} items", job.item_count)),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .min_w_0()
                                        .text_size(px(11.))
                                        .text_color(muted)
                                        .child(
                                            div()
                                                .id(SharedString::from(format!(
                                                    "jobs-progress-{raw_id}"
                                                )))
                                                .role(Role::ProgressIndicator)
                                                .aria_label(job.title.clone())
                                                .aria_value(job.status_line.clone())
                                                .when_some(job.fraction, |d, fraction| {
                                                    d.aria_numeric_value(f64::from(fraction) * 100.)
                                                        .aria_min_numeric_value(0.)
                                                        .aria_max_numeric_value(100.)
                                                })
                                                .min_w_0()
                                                .truncate()
                                                .child(job.status_line),
                                        )
                                        .when(job.state != JobState::Queued, |row| {
                                            row.child(
                                                div()
                                                    .flex_shrink_0()
                                                    .child(format!("· {}", job.elapsed)),
                                            )
                                        }),
                                ),
                        ),
                )
                .child(header_actions),
        );

    if expanded && has_outcomes {
        let mut outcomes_list = div()
            .id(SharedString::from(format!("jobs-outcomes-{raw_id}")))
            .debug_selector(|| "jobs-outcomes-list".into())
            .flex()
            .flex_col()
            .gap_1()
            .pl_2();
        for (idx, row) in job.outcomes.into_iter().enumerate() {
            outcomes_list = outcomes_list.child(render_outcome_row(id, idx, row, cx));
        }
        card = card.child(outcomes_list);
    }

    card.into_any_element()
}

pub(crate) fn render_overlay_jobs(
    this: &Workspace,
    overlay: &Overlay,
    _w: &Window,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let Overlay::Jobs(popover) = overlay else {
        return div().into_any_element();
    };
    let now = crate::epoch_ms();
    let jobs = this.jobs.read(cx);
    let queue = jobs.queue();
    let active: Vec<JobSnapshot> = queue
        .active()
        .iter()
        .map(|record| snapshot_job(record, now, popover.is_expanded(record.id())))
        .collect();
    let recent: Vec<JobSnapshot> = queue
        .recent()
        .map(|record| snapshot_job(record, now, popover.is_expanded(record.id())))
        .collect();
    let has_active = !active.is_empty();
    let has_completed = !recent.is_empty();
    let muted = cx.theme().muted_foreground;

    let mut header_meta = String::new();
    if has_active && has_completed {
        header_meta = format!("{} active · {} recent", active.len(), recent.len());
    } else if has_active {
        header_meta = format!("{} active", active.len());
    } else if has_completed {
        header_meta = format!("{} recent", recent.len());
    }

    let mut header = div().flex().items_center().justify_between().gap_3().child(
        div()
            .text_size(px(12.))
            .text_color(muted)
            .child(if header_meta.is_empty() {
                "Session history only · never persisted".to_owned()
            } else {
                header_meta
            }),
    );

    let mut header_buttons = div().flex().items_center().gap_1().flex_shrink_0();
    if has_active {
        header_buttons = header_buttons.child(
            action_button(
                "jobs-cancel-all",
                "jobs-cancel-all".into(),
                "Cancel All",
                cx,
            )
            .on_press(cx.listener(|this, _, w, cx| {
                this.run(Command::CancelAllJobs, w, cx);
            })),
        );
    }
    if has_completed {
        header_buttons = header_buttons.child(
            action_button(
                "jobs-clear-completed",
                "jobs-clear-completed".into(),
                "Clear Completed",
                cx,
            )
            .on_press(cx.listener(|this, _, w, cx| {
                this.run(Command::ClearCompletedJobs, w, cx);
            })),
        );
    }
    header = header.child(header_buttons);

    let mut root = div()
        .id("jobs-popover")
        .role(Role::Group)
        .aria_label(overlay.title())
        .debug_selector(|| "jobs-popover".into())
        .track_focus(&popover.focus)
        .w(px(580.))
        .flex()
        .flex_col()
        .gap_3()
        .mt_2()
        .on_key_down(cx.listener(|this, event: &KeyDownEvent, w, cx| {
            if event.keystroke.key == "escape" {
                this.close_jobs_popover(w, cx);
                cx.stop_propagation();
            }
        }))
        .child(header);

    if !has_active && !has_completed {
        root = root.child(
            div()
                .py_6()
                .text_center()
                .text_size(px(12.))
                .text_color(muted)
                .child("No active or recent jobs."),
        );
        return root.into_any_element();
    }

    if has_active {
        let mut section = div().flex().flex_col().gap_1().child(
            div()
                .text_size(px(11.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(muted)
                .child("Active"),
        );
        for job in active {
            section = section.child(render_job_row(job, cx));
        }
        root = root.child(section);
    }

    if has_completed {
        let mut section = div().flex().flex_col().gap_1().child(
            div()
                .text_size(px(11.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(muted)
                .child("Recent"),
        );
        for job in recent {
            section = section.child(render_job_row(job, cx));
        }
        root = root.child(section);
    }

    root.into_any_element()
}
