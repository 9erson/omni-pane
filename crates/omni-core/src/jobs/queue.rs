//! Lifecycle of every job: enqueue, start, progress, cancel, finish, history.

use super::run::{SharedProgress, SourceStamp, lock};
use super::{
    CancelToken, Job, JobId, JobItemOutcome, JobKind, JobProgress, JobReport, JobRun, JobState,
    JobSummary, SchedulerPolicy,
};
use crate::observability::{self, LogEvent, LogLevel};
use serde_json::json;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// One job and everything known about it. Runtime-only.
pub struct JobRecord {
    id: JobId,
    /// The submitted job. Its closure may hold large captures, so it is
    /// dropped on completion unless there is something to retry.
    job: Option<Job>,
    kind: JobKind,
    title: String,
    class: super::ConcurrencyClass,
    items: usize,
    stamps: Vec<Option<SourceStamp>>,
    state: JobState,
    progress: JobProgress,
    live: SharedProgress,
    cancel: CancelToken,
    report: JobReport,
    queued_at: u64,
    started_at: Option<u64>,
    pub(super) finished_at: Option<u64>,
    pub(super) acknowledged: bool,
}

impl JobRecord {
    pub fn id(&self) -> JobId {
        self.id
    }

    pub fn kind(&self) -> JobKind {
        self.kind
    }

    pub fn class(&self) -> crate::jobs::ConcurrencyClass {
        self.class
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn state(&self) -> JobState {
        self.state
    }

    pub fn progress(&self) -> &JobProgress {
        &self.progress
    }

    /// Cancellation was requested but the work has not stopped yet.
    pub fn is_cancelling(&self) -> bool {
        self.state == JobState::Running && self.cancel.is_cancelled()
    }

    /// Per-item outcomes. Empty until the job finishes.
    pub fn outcomes(&self) -> &[JobItemOutcome] {
        &self.report.outcomes
    }

    /// Number of source items submitted with the job.
    pub fn item_count(&self) -> usize {
        self.items
    }

    /// Whether the job may be cancelled now.
    pub fn can_cancel(&self) -> bool {
        self.state.is_active() && !self.is_cancelling()
    }

    /// Whether the job has failed items whose original work closure is still
    /// available to retry.
    pub fn can_retry(&self) -> bool {
        !self.state.is_active() && self.job.is_some() && !self.report.failed_items.is_empty()
    }

    pub fn summary(&self) -> JobSummary {
        JobSummary::new(&self.report.outcomes, self.state == JobState::Cancelled)
    }

    pub fn message(&self) -> Option<&str> {
        self.report.message.as_deref()
    }

    /// The one line that sums the job up. A batch's running totals stay
    /// beside the counts when some of its files failed.
    pub fn headline(&self) -> String {
        match self.message() {
            Some(message) if self.state == JobState::Succeeded => message.to_owned(),
            Some(message) if self.kind() == JobKind::BatchConvert => {
                format!("{message} · {}", self.summary())
            }
            _ => self.summary().to_string(),
        }
    }

    /// Files the job wrote, in order.
    pub fn outputs(&self) -> impl Iterator<Item = &Path> {
        self.report.outcomes.iter().filter_map(|o| match o {
            JobItemOutcome::Written { output, .. } => Some(output.as_path()),
            _ => None,
        })
    }

    /// Run time so far, or in total once finished. Zero while queued.
    pub fn elapsed_ms(&self, now: u64) -> u64 {
        self.started_at.map_or(0, |started| {
            self.finished_at.unwrap_or(now).saturating_sub(started)
        })
    }

    /// The structured log event for the state just entered. Counts and
    /// durations only: no titles, paths or error text, which can carry file
    /// contents or passwords.
    fn log_event(&self) -> LogEvent {
        let (level, event) = match self.state {
            JobState::Queued => (LogLevel::Info, "job.queued"),
            JobState::Running => (LogLevel::Info, "job.started"),
            JobState::Succeeded | JobState::CompletedWithErrors => (LogLevel::Info, "job.finished"),
            JobState::Cancelled => (LogLevel::Info, "job.cancelled"),
            JobState::Failed => (LogLevel::Warn, "job.failed"),
        };
        let mut fields = json!({
            "job": self.id.0,
            "kind": self.kind.slug(),
            "class": self.class.slug(),
            "items": self.items,
        });
        if let Some(started) = self.started_at {
            fields["waited_ms"] = json!(started.saturating_sub(self.queued_at));
        }
        if let Some(finished) = self.finished_at {
            let summary = self.summary();
            fields["written"] = json!(summary.written);
            fields["skipped"] = json!(summary.skipped);
            fields["failed"] = json!(summary.failed);
            fields["bytes"] = json!(self.progress.bytes_written);
            fields["duration_ms"] = json!(self.elapsed_ms(finished));
        }
        LogEvent::new(
            level,
            "omni_core::jobs",
            event,
            "Background job",
            Some(fields),
        )
    }
}

/// The app's single job queue. Pure: it never spawns, sleeps or reads a
/// clock. Callers pass `now` in epoch milliseconds and execute the
/// [`JobRun`]s that [`JobQueue::start_ready`] returns.
pub struct JobQueue {
    policy: SchedulerPolicy,
    next_id: u64,
    /// Queued and running jobs in submission order.
    active: Vec<JobRecord>,
    /// Finished jobs, oldest first.
    recent: VecDeque<JobRecord>,
    sink: Box<dyn Fn(LogEvent) + Send>,
}

impl Default for JobQueue {
    fn default() -> Self {
        Self::new(SchedulerPolicy::default())
    }
}

impl JobQueue {
    /// Finished jobs kept for the session.
    pub const HISTORY_CAP: usize = 50;

    pub fn new(policy: SchedulerPolicy) -> Self {
        Self::with_sink(policy, observability::emit)
    }

    /// Send lifecycle events to `sink` instead of the process logger.
    pub fn with_sink(policy: SchedulerPolicy, sink: impl Fn(LogEvent) + Send + 'static) -> Self {
        Self {
            policy,
            next_id: 1,
            active: Vec::new(),
            recent: VecDeque::new(),
            sink: Box::new(sink),
        }
    }

    pub fn enqueue(&mut self, job: Job, now: u64) -> JobId {
        let id = JobId(self.next_id);
        self.next_id += 1;
        let progress = JobProgress {
            total: job.items.len(),
            ..JobProgress::default()
        };
        let stamps = if job.guard_sources {
            job.items.iter().map(|p| SourceStamp::read(p)).collect()
        } else {
            Vec::new()
        };
        let record = JobRecord {
            id,
            kind: job.kind,
            title: job.title.clone(),
            class: job.class,
            items: job.items.len(),
            job: Some(job),
            stamps,
            state: JobState::Queued,
            live: Arc::new(Mutex::new(progress.clone())),
            progress,
            cancel: CancelToken::new(),
            report: JobReport::default(),
            queued_at: now,
            started_at: None,
            finished_at: None,
            acknowledged: false,
        };
        (self.sink)(record.log_event());
        self.active.push(record);
        id
    }

    /// Start every queued job its class has room for, oldest first.
    #[must_use = "a started job holds its slot until its run is finished"]
    pub fn start_ready(&mut self, now: u64) -> Vec<JobRun> {
        let mut runs = Vec::new();
        for index in 0..self.active.len() {
            let running = self
                .active
                .iter()
                .filter(|record| record.state == JobState::Running)
                .map(|record| record.class);
            let record = &self.active[index];
            if record.state != JobState::Queued || !self.policy.admits(record.class, running) {
                continue;
            }
            let record = &mut self.active[index];
            let Some(job) = record.job.clone() else {
                continue;
            };
            record.state = JobState::Running;
            record.started_at = Some(now);
            (self.sink)(record.log_event());
            runs.push(JobRun {
                id: record.id,
                job,
                stamps: std::mem::take(&mut record.stamps),
                cancel: record.cancel.clone(),
                progress: record.live.clone(),
            });
        }
        runs
    }

    /// Pull live progress from running jobs. Returns whether anything
    /// changed. Poll at the rate the UI may repaint; workers can report as
    /// often as they like.
    pub fn poll_progress(&mut self) -> bool {
        let mut changed = false;
        for record in &mut self.active {
            let live = lock(&record.live);
            if *live != record.progress {
                record.progress = live.clone();
                changed = true;
            }
        }
        changed
    }

    /// Record a run's report and free its slot. Call
    /// [`JobQueue::start_ready`] afterwards.
    pub fn finish(&mut self, id: JobId, report: JobReport, now: u64) {
        let Some(index) = self.active.iter().position(|record| record.id == id) else {
            return;
        };
        let state = {
            let summary = JobSummary::new(&report.outcomes, report.cancelled);
            if summary.cancelled {
                JobState::Cancelled
            } else if summary.failed == 0 {
                JobState::Succeeded
            } else if summary.written + summary.skipped > 0 {
                JobState::CompletedWithErrors
            } else {
                JobState::Failed
            }
        };
        self.active[index].report = report;
        self.retire(index, state, now);
    }

    fn retire(&mut self, index: usize, state: JobState, now: u64) {
        let mut record = self.active.remove(index);
        record.state = state;
        record.finished_at = Some(now);
        record.progress = lock(&record.live).clone();
        if record.report.failed_items.is_empty() {
            record.job = None;
        } else if let Some(job) = &mut record.job {
            // Keep only what a retry needs; history holds up to 50 of these.
            job.items = record
                .report
                .failed_items
                .iter()
                .filter_map(|index| job.items.get(*index).cloned())
                .collect();
            record.report.failed_items = (0..job.items.len()).collect();
        }
        (self.sink)(record.log_event());
        self.recent.push_back(record);
        while self.recent.len() > Self::HISTORY_CAP {
            self.recent.pop_front();
        }
    }

    /// Cancel a job. A queued one ends here and never runs; a running one is
    /// asked to stop and ends when its report arrives.
    pub fn cancel(&mut self, id: JobId, now: u64) -> bool {
        let Some(index) = self.active.iter().position(|record| record.id == id) else {
            return false;
        };
        self.active[index].cancel.cancel();
        if self.active[index].state == JobState::Queued {
            self.retire(index, JobState::Cancelled, now);
        }
        true
    }

    pub fn cancel_all(&mut self, now: u64) {
        let ids: Vec<_> = self.active.iter().map(|record| record.id).collect();
        for id in ids {
            self.cancel(id, now);
        }
    }

    /// Raw cancellation flag for an active job, so callers sharing progress
    /// chrome with [`JobQueue`] observe the same token.
    pub fn cancel_flag(&self, id: JobId) -> Option<Arc<std::sync::atomic::AtomicBool>> {
        self.active
            .iter()
            .find(|record| record.id == id)
            .map(|record| record.cancel.flag())
    }

    /// The job "Cancel Current Job" acts on and the active pill shows: the
    /// longest-running one, else the next in line.
    pub fn current(&self) -> Option<&JobRecord> {
        self.active
            .iter()
            .filter(|record| record.state == JobState::Running)
            .min_by_key(|record| (record.started_at, record.id))
            .or_else(|| self.active.first())
    }

    /// Queued and running jobs in submission order.
    pub fn active(&self) -> &[JobRecord] {
        &self.active
    }

    pub fn active_count(&self) -> usize {
        self.active.len()
    }

    pub fn has_completed(&self) -> bool {
        !self.recent.is_empty()
    }

    /// Newest finished job that still has retryable failed items.
    pub fn last_failed_id(&self) -> Option<JobId> {
        self.recent()
            .find(|record| record.can_retry())
            .map(JobRecord::id)
    }

    pub fn has_retryable_failure(&self) -> bool {
        self.last_failed_id().is_some()
    }

    /// Finished jobs, newest first.
    pub fn recent(&self) -> impl Iterator<Item = &JobRecord> {
        self.recent.iter().rev()
    }

    pub(super) fn recent_mut(&mut self) -> impl Iterator<Item = &mut JobRecord> {
        self.recent.iter_mut().rev()
    }

    pub fn get(&self, id: JobId) -> Option<&JobRecord> {
        self.active
            .iter()
            .chain(&self.recent)
            .find(|record| record.id == id)
    }

    /// A new job for just the items of `id` that failed, with the original
    /// parameters. `None` when nothing failed.
    pub fn retry_failed(&self, id: JobId) -> Option<Job> {
        let record = self.get(id)?;
        let job = record.job.as_ref()?;
        let items: Vec<PathBuf> = record
            .report
            .failed_items
            .iter()
            .filter_map(|index| job.items.get(*index).cloned())
            .collect();
        (!items.is_empty()).then(|| Job {
            items,
            ..job.clone()
        })
    }

    pub fn clear_completed(&mut self) {
        self.recent.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Budget, BudgetGuard, Collision, ConcurrencyClass, JobStage};
    use super::*;
    use ConcurrencyClass::{CpuBounded, HeavyExclusive, LightweightIo};
    use std::fs;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::time::Duration;

    const POLICY: SchedulerPolicy = SchedulerPolicy {
        lightweight_io: 4,
        cpu_bounded: 2,
        heavy_exclusive: 1,
    };

    fn queue() -> JobQueue {
        JobQueue::with_sink(POLICY, |_| {})
    }

    fn skip_job(class: ConcurrencyClass) -> Job {
        Job::new(
            JobKind::Convert,
            class,
            "Test",
            vec!["a".into()],
            |ctx, _| {
                ctx.skip("test");
                Ok(())
            },
        )
    }

    fn ids(runs: &[JobRun]) -> Vec<JobId> {
        runs.iter().map(JobRun::id).collect()
    }

    fn finish(queue: &mut JobQueue, run: JobRun, now: u64) {
        let id = run.id();
        queue.finish(id, run.run(), now);
    }

    /// A folder with one text file per name, and a job that copies each to
    /// `<name>.out` through a stage, failing on files that read "bad".
    fn copy_fixture(names: &[&str]) -> (tempfile::TempDir, Vec<PathBuf>) {
        let dir = tempfile::tempdir().unwrap();
        let items = names
            .iter()
            .map(|name| {
                let path = dir.path().join(name);
                fs::write(&path, name).unwrap();
                path
            })
            .collect();
        (dir, items)
    }

    fn copy_work(ctx: &super::super::JobContext, source: &Path) -> Result<(), String> {
        let stage = JobStage::beside(source).map_err(|e| e.to_string())?;
        let staged = stage.file("copy");
        fs::copy(source, &staged).map_err(|e| e.to_string())?;
        if fs::read(source).unwrap().starts_with(b"bad") {
            return Err("Corrupt".into());
        }
        ctx.publish(
            &staged,
            &source.with_extension("out"),
            Collision::NumberFrom(1),
        )?;
        Ok(())
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn classes_are_capped_independently_and_start_in_order() {
        let mut queue = queue();
        let heavy: Vec<_> = (0..2)
            .map(|_| queue.enqueue(skip_job(HeavyExclusive), 0))
            .collect();
        let cpu: Vec<_> = (0..3)
            .map(|_| queue.enqueue(skip_job(CpuBounded), 0))
            .collect();
        let light = queue.enqueue(skip_job(LightweightIo), 0);

        let mut runs = queue.start_ready(1);
        assert_eq!(ids(&runs), [heavy[0], cpu[0], cpu[1], light]);
        assert!(queue.start_ready(1).is_empty());

        finish(&mut queue, runs.remove(0), 2);
        assert_eq!(ids(&queue.start_ready(2)), [heavy[1]]);
        finish(&mut queue, runs.remove(0), 3);
        assert_eq!(ids(&queue.start_ready(3)), [cpu[2]]);
    }

    #[test]
    fn a_cancelled_queued_job_never_runs() {
        let mut queue = queue();
        let ran = Arc::new(AtomicUsize::new(0));
        let count = ran.clone();
        let first = queue.enqueue(skip_job(HeavyExclusive), 0);
        let runs = queue.start_ready(0);
        let second = queue.enqueue(
            Job::new(
                JobKind::PdfOcr,
                HeavyExclusive,
                "OCR",
                vec!["b".into()],
                move |_, _| {
                    count.fetch_add(1, Ordering::Relaxed);
                    Ok(())
                },
            ),
            0,
        );
        assert!(queue.cancel(second, 1));
        assert_eq!(queue.get(second).unwrap().state(), JobState::Cancelled);
        for run in runs {
            finish(&mut queue, run, 2);
        }
        assert!(queue.start_ready(3).is_empty());
        assert_eq!(ran.load(Ordering::Relaxed), 0);
        assert_eq!(queue.get(first).unwrap().state(), JobState::Succeeded);
        assert!(!queue.cancel(second, 4));
    }

    #[test]
    fn cancelling_mid_batch_keeps_finished_files_and_no_staging() {
        // Batch items run concurrently, so the choreography pins the race:
        // item a publishes and stays written; item b cancels the job once
        // a's output exists, and its own publish refuses afterwards; item c
        // waits until cancellation is observable and publishes nothing.
        let (dir, items) = copy_fixture(&["a", "b", "c"]);
        let mut queue = queue();
        let token = Arc::new(Mutex::new(None::<CancelToken>));
        let handle = token.clone();
        let staged_items = items.clone();
        let id = queue.enqueue(
            Job::new(
                JobKind::BatchConvert,
                CpuBounded,
                "Copy",
                items,
                move |ctx, source| {
                    let stage = JobStage::beside(source).map_err(|e| e.to_string())?;
                    let staged = stage.file("copy");
                    let wanted = source.with_extension("out");
                    if source == staged_items[1].as_path() {
                        let a_out = staged_items[0].with_extension("out");
                        for _ in 0..600 {
                            if a_out.exists() {
                                break;
                            }
                            std::thread::sleep(std::time::Duration::from_millis(10));
                        }
                        assert!(a_out.exists(), "a must publish before b cancels");
                        // The user cancels while this item is staged.
                        handle.lock().unwrap().as_ref().unwrap().cancel();
                    }
                    fs::copy(source, &staged).map_err(|e| e.to_string())?;
                    if source == staged_items[2].as_path() {
                        for _ in 0..600 {
                            if ctx.is_cancelled() {
                                break;
                            }
                            std::thread::sleep(std::time::Duration::from_millis(10));
                        }
                        assert!(ctx.is_cancelled(), "c must observe the cancellation");
                    }
                    ctx.publish(&staged, &wanted, Collision::NumberFrom(1))
                        .map(drop)
                },
            ),
            0,
        );
        let run = queue.start_ready(0).remove(0);
        *token.lock().unwrap() = Some(queue.active()[0].cancel.clone());
        finish(&mut queue, run, 5);

        let record = queue.get(id).unwrap();
        assert_eq!(record.state(), JobState::Cancelled);
        assert_eq!(record.summary().to_string(), "Processed 1 file · cancelled");
        assert_eq!(names(dir.path()), ["a", "a.out", "b", "c"]);
    }

    #[test]
    fn one_bad_file_is_isolated_and_retry_targets_only_it() {
        let (dir, items) = copy_fixture(&["a", "bad", "c"]);
        let mut queue = queue();
        let id = queue.enqueue(
            Job::new(
                JobKind::BatchConvert,
                CpuBounded,
                "Copy",
                items.clone(),
                copy_work,
            ),
            0,
        );
        let run = queue.start_ready(0).remove(0);
        finish(&mut queue, run, 1);
        let record = queue.get(id).unwrap();
        assert_eq!(record.job.as_ref().unwrap().items, [items[1].clone()]);
        assert_eq!(record.item_count(), 3);
        assert_eq!(record.state(), JobState::CompletedWithErrors);
        assert_eq!(record.summary().to_string(), "Processed 2 files · 1 failed");
        assert!(record.outcomes().contains(&JobItemOutcome::Failed {
            source: items[1].clone(),
            message: "Corrupt".into(),
        }));
        assert_eq!(names(dir.path()), ["a", "a.out", "bad", "c", "c.out"]);

        fs::write(&items[1], b"repaired").unwrap();
        let retry = queue.retry_failed(id).expect("one failed item");
        let retried = queue.enqueue(retry, 2);
        let run = queue.start_ready(2).remove(0);
        finish(&mut queue, run, 3);
        let record = queue.get(retried).unwrap();
        assert_eq!(record.title(), "Copy");
        assert_eq!(
            record.outputs().collect::<Vec<_>>(),
            [items[1].with_extension("out")]
        );
        assert!(!dir.path().join("a-1.out").exists());
        assert!(queue.retry_failed(retried).is_none());
    }

    #[test]
    fn a_panicking_or_silent_worker_fails_its_item_and_frees_the_slot() {
        let mut queue = queue();
        let id = queue.enqueue(
            Job::new(
                JobKind::Convert,
                HeavyExclusive,
                "Test",
                vec!["panics".into(), "silent".into()],
                |_, source| {
                    assert!(source != Path::new("panics"), "bug");
                    Ok(())
                },
            ),
            0,
        );
        let run = queue.start_ready(0).remove(0);
        finish(&mut queue, run, 1);
        let record = queue.get(id).unwrap();
        assert_eq!(record.state(), JobState::Failed);
        assert_eq!(record.summary().failed, 2);
        assert!(queue.active().is_empty());
    }

    #[test]
    fn budgets_stop_items_and_oversized_output() {
        let (dir, items) = copy_fixture(&["a", "b", "c"]);
        let mut queue = queue();
        let elapsed = Arc::new(AtomicU64::new(0));
        let clock = elapsed.clone();
        let id = queue.enqueue(
            Job::new(
                JobKind::Convert,
                CpuBounded,
                "Copy",
                items,
                move |ctx, source| {
                    let result = copy_work(ctx, source);
                    elapsed.fetch_add(6, Ordering::Relaxed);
                    result
                },
            ),
            0,
        );
        let run = queue.start_ready(0).remove(0);
        let limits = Budget {
            max_duration: Some(Duration::from_secs(10)),
            max_output_bytes: Some(1),
            max_items: None,
        };
        let guard = BudgetGuard::with_clock(limits, move || {
            Duration::from_secs(clock.load(Ordering::Relaxed))
        });
        queue.finish(id, run.run_with(guard), 1);
        let messages: Vec<_> = queue.get(id).unwrap().outcomes()[1..]
            .iter()
            .map(|outcome| match outcome {
                JobItemOutcome::Failed { message, .. } => message.as_str(),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(
            messages,
            [
                "Exceeded the 1-byte output limit",
                "Exceeded the 10 s time limit"
            ]
        );
        assert_eq!(names(dir.path()), ["a", "a.out", "b", "c"]);
    }

    #[test]
    fn a_guarded_source_edited_after_submission_is_not_published() {
        let (dir, items) = copy_fixture(&["a"]);
        let mut queue = queue();
        let id = queue.enqueue(
            Job::new(
                JobKind::Convert,
                CpuBounded,
                "Copy",
                items.clone(),
                copy_work,
            )
            .guard_sources(),
            0,
        );
        fs::write(&items[0], b"edited afterwards").unwrap();
        let run = queue.start_ready(0).remove(0);
        finish(&mut queue, run, 1);
        assert_eq!(queue.get(id).unwrap().state(), JobState::Failed);
        assert_eq!(names(dir.path()), ["a"]);

        let id = queue.enqueue(queue.retry_failed(id).unwrap(), 2);
        let run = queue.start_ready(2).remove(0);
        finish(&mut queue, run, 3);
        assert_eq!(queue.get(id).unwrap().state(), JobState::Succeeded);
    }

    #[test]
    fn progress_reaches_the_queue_only_when_polled() {
        let mut queue = queue();
        let id = queue.enqueue(
            Job::new(
                JobKind::VideoExport,
                HeavyExclusive,
                "Export",
                vec!["/x/clip.mov".into()],
                |ctx, _| {
                    for step in 0..1000 {
                        ctx.fraction(step as f32 / 1000.0);
                    }
                    ctx.fraction(f32::NAN);
                    ctx.skip("test");
                    Ok(())
                },
            ),
            0,
        );
        let run = queue.start_ready(10).remove(0);
        assert!(!queue.poll_progress());
        let report = run.run();
        assert_eq!(queue.get(id).unwrap().progress().fraction, None);
        assert!(queue.poll_progress());
        assert!(!queue.poll_progress());
        let record = queue.get(id).unwrap();
        assert_eq!(record.progress().fraction, Some(0.999));
        assert_eq!(record.progress().label, "clip.mov");
        assert_eq!(record.elapsed_ms(250), 240);
        queue.finish(id, report, 510);
        assert_eq!(queue.get(id).unwrap().elapsed_ms(9_999), 500);
    }

    #[test]
    fn history_is_bounded_and_clearable() {
        let mut queue = queue();
        let first = queue.enqueue(skip_job(CpuBounded), 0);
        queue.cancel(first, 0);
        for _ in 0..JobQueue::HISTORY_CAP {
            let id = queue.enqueue(skip_job(CpuBounded), 0);
            queue.cancel(id, 0);
        }
        assert_eq!(queue.recent().count(), JobQueue::HISTORY_CAP);
        assert!(queue.get(first).is_none());
        let running = queue.enqueue(skip_job(CpuBounded), 0);
        queue.clear_completed();
        assert_eq!(queue.recent().count(), 0);
        assert!(queue.get(running).is_some());
    }

    #[test]
    fn last_failed_id_tracks_only_retryable_failures_newest_first() {
        let mut queue = queue();
        assert_eq!(queue.last_failed_id(), None);
        assert!(!queue.has_completed());
        assert!(!queue.has_retryable_failure());

        let first_fail = queue.enqueue(
            Job::new(
                JobKind::Convert,
                CpuBounded,
                "First",
                vec!["a".into()],
                |_, _| Err("boom".into()),
            ),
            0,
        );
        let run = queue.start_ready(0).remove(0);
        finish(&mut queue, run, 1);
        assert_eq!(queue.last_failed_id(), Some(first_fail));
        assert!(queue.has_retryable_failure());
        assert!(queue.has_completed());

        // A succeeding job after a failure leaves the failed job as last retryable.
        let ok = queue.enqueue(skip_job(CpuBounded), 2);
        let run = queue.start_ready(2).remove(0);
        finish(&mut queue, run, 3);
        assert_eq!(queue.last_failed_id(), Some(first_fail));
        assert!(!queue.get(ok).unwrap().can_retry());

        let second_fail = queue.enqueue(
            Job::new(
                JobKind::Convert,
                CpuBounded,
                "Second",
                vec!["b".into()],
                |_, _| Err("nope".into()),
            ),
            4,
        );
        let run = queue.start_ready(4).remove(0);
        finish(&mut queue, run, 5);
        assert_eq!(queue.last_failed_id(), Some(second_fail));

        queue.clear_completed();
        assert_eq!(queue.last_failed_id(), None);
        assert!(!queue.has_completed());
    }

    #[test]
    fn active_count_and_can_cancel_reflect_lifecycle() {
        let mut queue = queue();
        assert_eq!(queue.active_count(), 0);
        let id = queue.enqueue(skip_job(HeavyExclusive), 0);
        assert_eq!(queue.active_count(), 1);
        assert!(queue.get(id).unwrap().can_cancel());

        let run = queue.start_ready(0).remove(0);
        assert_eq!(queue.active_count(), 1);
        assert!(queue.get(id).unwrap().can_cancel());

        assert!(queue.cancel(id, 1));
        assert!(!queue.get(id).unwrap().can_cancel());
        assert_eq!(queue.active_count(), 1);

        finish(&mut queue, run, 2);
        assert_eq!(queue.active_count(), 0);
        assert!(!queue.get(id).unwrap().can_cancel());
    }

    #[test]
    fn events_follow_the_lifecycle_and_name_no_files() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        let mut queue = JobQueue::with_sink(POLICY, move |event| {
            sink.lock().unwrap().push(event);
        });
        let secret = || {
            Job::new(
                JobKind::ArchiveExtract,
                HeavyExclusive,
                "Extract hunter2.zip",
                vec!["/private/hunter2.zip".into()],
                |ctx, _| {
                    ctx.completion_message("hunter2");
                    Err("Wrong password hunter2".into())
                },
            )
        };
        queue.enqueue(secret(), 0);
        let cancelled = queue.enqueue(secret(), 0);
        let run = queue.start_ready(5).remove(0);
        queue.cancel(cancelled, 6);
        finish(&mut queue, run, 25);
        queue.enqueue(skip_job(CpuBounded), 30);
        let run = queue.start_ready(30).remove(0);
        finish(&mut queue, run, 31);

        let events = events.lock().unwrap();
        let names: Vec<_> = events.iter().map(|e| e.event.as_str()).collect();
        assert_eq!(
            names,
            [
                "job.queued",
                "job.queued",
                "job.started",
                "job.cancelled",
                "job.failed",
                "job.queued",
                "job.started",
                "job.finished"
            ]
        );
        for event in events.iter() {
            assert!(!observability::format_jsonl(event).contains("hunter2"));
        }
        let failed = events[4].fields.as_ref().unwrap();
        assert_eq!(failed["kind"], "archive-extract");
        assert_eq!(failed["failed"], 1);
        assert_eq!(failed["waited_ms"], 5);
        assert_eq!(failed["duration_ms"], 20);
    }
}
