//! What the floating Activity Pill shows, derived from the queue.

use super::{JobId, JobQueue, JobRecord, JobState};
use crate::exit_risk::ExitRisk;
use std::path::PathBuf;

/// One pill. Active work and the latest finished job each get at most one.
#[derive(Clone, Debug, PartialEq)]
pub struct JobPill {
    pub job: JobId,
    pub label: String,
    /// Still queued or running: show the spinner and Cancel.
    pub active: bool,
    /// Cancellation was requested, so Cancel has nothing left to do.
    pub cancelling: bool,
    /// Files to offer Reveal for, and Open when there is exactly one.
    pub outputs: Vec<PathBuf>,
}

impl JobQueue {
    /// How long a job that finished without failures stays on screen.
    /// Failures stay until dismissed.
    pub const FINISHED_PILL_MS: u64 = 8_000;

    /// The pills to show now, finished above active. Empty when idle.
    pub fn pills(&self) -> Vec<JobPill> {
        let finished = self.recent().find(|record| !record.acknowledged);
        let active = self.current();
        finished
            .into_iter()
            .map(|record| JobPill {
                job: record.id(),
                label: finished_label(record),
                active: false,
                cancelling: false,
                outputs: record.outputs().map(PathBuf::from).collect(),
            })
            .chain(active.map(|record| JobPill {
                job: record.id(),
                label: active_label(record, self.active().len() - 1),
                active: true,
                cancelling: record.is_cancelling(),
                outputs: Vec::new(),
            }))
            .collect()
    }

    /// What assistive technology is told about each job whose start or end
    /// it may not have heard. The text changes only with the job's state,
    /// never with its progress.
    pub fn announcements(&self) -> Vec<JobAnnouncement> {
        self.recent()
            .filter(|record| !record.acknowledged)
            .chain(self.active())
            .filter_map(|record| {
                let (word, failed) = match record.state() {
                    JobState::Queued => return None,
                    JobState::Running => ("started", false),
                    JobState::Succeeded => ("finished", false),
                    JobState::Cancelled => ("cancelled", false),
                    JobState::CompletedWithErrors => ("finished with errors", true),
                    JobState::Failed => ("failed", true),
                };
                Some(JobAnnouncement {
                    job: record.id(),
                    text: format!("{} {word}", record.title()),
                    failed,
                })
            })
            .collect()
    }

    /// Dismiss a finished job's pill. Its history entry stays.
    pub fn acknowledge(&mut self, id: JobId) -> bool {
        self.recent_mut()
            .find(|record| record.id() == id && !record.acknowledged)
            .map(|record| record.acknowledged = true)
            .is_some()
    }

    /// Dismiss the finished pill on screen, if any.
    pub fn acknowledge_newest(&mut self) -> bool {
        self.recent_mut()
            .find(|record| !record.acknowledged)
            .map(|record| record.acknowledged = true)
            .is_some()
    }

    /// Dismiss clean finishes older than [`JobQueue::FINISHED_PILL_MS`].
    /// Returns whether any pill went away.
    pub fn expire_finished(&mut self, now: u64) -> bool {
        let mut changed = false;
        for record in self.recent_mut().filter(|record| !record.acknowledged) {
            let clean = record.summary().failed == 0;
            let age = now.saturating_sub(record.finished_at.unwrap_or(now));
            if clean && age >= Self::FINISHED_PILL_MS {
                record.acknowledged = true;
                changed = true;
            }
        }
        changed
    }
}

/// One job's state, in words. See [`JobQueue::announcements`].
#[derive(Debug, PartialEq, Eq)]
pub struct JobAnnouncement {
    pub job: JobId,
    pub text: String,
    pub failed: bool,
}

fn active_label(record: &JobRecord, others: usize) -> String {
    let progress = record.progress();
    let mut label = if record.is_cancelling() {
        "Cancelling".to_owned()
    } else if record.state() == JobState::Queued {
        "Waiting".to_owned()
    } else {
        record.kind().verb().to_owned()
    };
    if record.state() == JobState::Queued {
        label.push_str(&format!(" · {}", record.title()));
    } else {
        if progress.total > 1 {
            let current = (progress.completed + 1).min(progress.total);
            label.push_str(&format!(" {current}/{}", progress.total));
        }
        if let Some(fraction) = progress.fraction {
            label.push_str(&format!(" {}%", (fraction * 100.0) as u32));
        }
        if !progress.label.is_empty() {
            label.push_str(&format!(" · {}", progress.label));
        }
    }
    if others > 0 {
        label.push_str(&format!(" · {others} more"));
    }
    label
}

/// Format an elapsed duration compactly for the Activity Popover.
pub fn format_elapsed(ms: u64) -> String {
    let total_secs = ms / 1000;
    if total_secs < 60 {
        format!("{total_secs}s")
    } else if total_secs < 3600 {
        format!("{}m {:02}s", total_secs / 60, total_secs % 60)
    } else {
        format!("{}h {:02}m", total_secs / 3600, (total_secs % 3600) / 60)
    }
}

/// Title and detail text for the active-job quit confirmation prompt (#620).
/// Coordinates cleanly with any unsaved editor or viewer edits.
pub fn quit_prompt_copy(active_count: usize, risk: ExitRisk) -> (String, String) {
    let title = if active_count == 1 {
        "1 background job is still running".to_owned()
    } else {
        format!("{active_count} background jobs are still running")
    };
    let mut detail = if active_count == 1 {
        "Quitting now will cancel this job and clean up its temporary staging files.".to_owned()
    } else {
        "Quitting now will cancel these jobs and clean up their temporary staging files.".to_owned()
    };
    if risk.any() {
        detail.push(' ');
        detail.push_str(&risk.detail());
    }
    (title, detail)
}

fn finished_label(record: &JobRecord) -> String {
    use super::JobItemOutcome::{Failed, Skipped, Written};
    let title = record.title();
    match (record.state(), record.outcomes()) {
        (JobState::Cancelled, []) => format!("{title} cancelled"),
        (JobState::Succeeded, _) if record.message().is_some() => {
            record.message().unwrap_or_default().to_owned()
        }
        (JobState::Succeeded, [Written { output, .. }]) => {
            let name = output.file_name().unwrap_or(output.as_os_str());
            format!("Wrote {}", name.to_string_lossy())
        }
        (JobState::Succeeded, [Skipped { reason, .. }]) => format!("{title} skipped: {reason}"),
        (JobState::Failed, [Failed { message, .. }]) => format!("{title} failed: {message}"),
        _ => format!("{title} · {}", record.summary()),
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        ConcurrencyClass, Job, JobContext, JobKind, JobRun, JobStage, SchedulerPolicy,
    };
    use super::*;
    use std::path::Path;

    fn queue() -> JobQueue {
        JobQueue::with_sink(SchedulerPolicy::for_cores(1), |_| {})
    }

    fn submit(
        queue: &mut JobQueue,
        title: &str,
        items: &[&str],
        work: impl Fn(&JobContext, &Path) -> Result<(), String> + Send + Sync + 'static,
    ) -> JobId {
        let items = items.iter().map(PathBuf::from).collect();
        let class = ConcurrencyClass::HeavyExclusive;
        queue.enqueue(Job::new(JobKind::Convert, class, title, items, work), 0)
    }

    fn labels(queue: &JobQueue) -> Vec<String> {
        queue.pills().into_iter().map(|pill| pill.label).collect()
    }

    fn start(queue: &mut JobQueue) -> JobRun {
        queue.start_ready(0).remove(0)
    }

    #[test]
    fn idle_shows_nothing() {
        assert!(queue().pills().is_empty());
    }

    #[test]
    fn the_active_pill_names_the_item_count_and_queue() {
        let mut queue = queue();
        submit(
            &mut queue,
            "Convert to PNG",
            &["a.heic", "b.heic"],
            |ctx, source| {
                if source == Path::new("b.heic") {
                    ctx.fraction(0.5);
                }
                ctx.skip("x");
                Ok(())
            },
        );
        assert_eq!(labels(&queue), ["Waiting · Convert to PNG"]);
        let run = start(&mut queue);
        submit(&mut queue, "Next", &["c"], |_, _| Ok(()));
        assert_eq!(labels(&queue), ["Converting 1/2 · 1 more"]);
        let id = run.id();
        let _report = run.run();
        queue.poll_progress();
        // Items run concurrently, so either one's begin can be the last to
        // write the step label; only the count, the fraction and the queue
        // are deterministic.
        let shown = labels(&queue).remove(0);
        assert!(
            [
                "Converting 2/2 50% · a.heic · 1 more",
                "Converting 2/2 50% · b.heic · 1 more"
            ]
            .contains(&shown.as_str()),
            "{shown}"
        );
        queue.cancel(id, 1);
        let pill = queue.pills().remove(0);
        assert!(pill.active && pill.cancelling);
        assert!(pill.label.starts_with("Cancelling"), "{}", pill.label);
    }

    #[test]
    fn a_clean_finish_offers_its_output_then_expires() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("photo.heic");
        std::fs::write(&source, b"x").unwrap();
        let mut queue = queue();
        submit(
            &mut queue,
            "Convert to PNG",
            &[source.to_str().unwrap()],
            |ctx, source| {
                let stage = JobStage::beside(source).map_err(|e| e.to_string())?;
                let staged = stage.file("photo.png");
                std::fs::write(&staged, b"png").map_err(|e| e.to_string())?;
                let wanted = source.with_extension("png");
                ctx.publish(&staged, &wanted, super::super::Collision::NumberFrom(1))?;
                Ok(())
            },
        );
        let run = start(&mut queue);
        let id = run.id();
        queue.finish(id, run.run(), 100);
        let pill = queue.pills().remove(0);
        assert_eq!(pill.label, "Wrote photo.png");
        assert!(!pill.active);
        assert_eq!(pill.outputs, [dir.path().join("photo.png")]);

        assert!(!queue.expire_finished(100 + JobQueue::FINISHED_PILL_MS - 1));
        assert!(queue.expire_finished(100 + JobQueue::FINISHED_PILL_MS));
        assert!(queue.pills().is_empty());
        assert!(queue.get(id).is_some(), "history keeps it");
    }

    #[test]
    fn a_failure_says_why_and_stays_until_dismissed() {
        let mut queue = queue();
        submit(&mut queue, "Convert to PNG", &["a"], |_, _| {
            Err("Corrupt image".into())
        });
        let run = start(&mut queue);
        let id = run.id();
        queue.finish(id, run.run(), 0);
        assert!(!queue.expire_finished(u64::MAX));
        assert_eq!(labels(&queue), ["Convert to PNG failed: Corrupt image"]);
        assert!(queue.acknowledge(id));
        assert!(!queue.acknowledge(id));
        assert!(queue.pills().is_empty());
    }

    #[test]
    fn finished_and_active_work_show_together() {
        let mut queue = queue();
        submit(&mut queue, "First", &["a"], |ctx, _| {
            ctx.completion_message("All done");
            ctx.skip("x");
            Ok(())
        });
        let run = start(&mut queue);
        queue.finish(run.id(), run.run(), 0);
        let waiting = submit(&mut queue, "Second", &["b"], |_, _| Ok(()));
        assert_eq!(labels(&queue), ["All done", "Waiting · Second"]);
        queue.cancel(waiting, 1);
        assert_eq!(labels(&queue), ["Second cancelled"]);
        assert!(queue.acknowledge_newest());
        assert_eq!(labels(&queue), ["All done"]);
    }

    #[test]
    fn elapsed_formatting_is_compact_and_readable() {
        assert_eq!(format_elapsed(0), "0s");
        assert_eq!(format_elapsed(999), "0s");
        assert_eq!(format_elapsed(12_400), "12s");
        assert_eq!(format_elapsed(65_000), "1m 05s");
        assert_eq!(format_elapsed(3_720_000), "1h 02m");
    }

    #[test]
    fn quit_prompt_copy_names_count_and_unsaved_context() {
        let (title, detail) = quit_prompt_copy(1, ExitRisk::default());
        assert_eq!(title, "1 background job is still running");
        assert!(detail.contains("cancel this job"));
        assert!(!detail.contains("Unsaved"));

        let (title, detail) = quit_prompt_copy(
            3,
            ExitRisk {
                recovered: true,
                ..Default::default()
            },
        );
        assert_eq!(title, "3 background jobs are still running");
        assert!(detail.contains("cancel these jobs"));
        assert!(detail.contains("recovered at next launch"));

        let (_, detail) = quit_prompt_copy(
            2,
            ExitRisk {
                discarded: true,
                ..Default::default()
            },
        );
        assert!(detail.contains("will be lost"));
    }
}
