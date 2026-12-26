//! Executing one job on a background thread.

use super::{
    BudgetGuard, CancelToken, Collision, Job, JobId, JobItemOutcome, JobProgress,
    publish_no_clobber,
};
use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::SystemTime;

pub(super) type SharedProgress = Arc<Mutex<JobProgress>>;

pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Identity of a source at submission, to notice later edits or replacement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SourceStamp {
    len: u64,
    modified: Option<SystemTime>,
    inode: u64,
}

impl SourceStamp {
    pub(super) fn read(path: &Path) -> Option<Self> {
        let meta = fs::metadata(path).ok()?;
        #[cfg(unix)]
        let inode = std::os::unix::fs::MetadataExt::ino(&meta);
        #[cfg(not(unix))]
        let inode = 0;
        Some(Self {
            len: meta.len(),
            modified: meta.modified().ok(),
            inode,
        })
    }
}

/// A started job. Call [`JobRun::run`] on a background thread, then hand the
/// report to [`super::JobQueue::finish`].
pub struct JobRun {
    pub(super) id: JobId,
    pub(super) job: Job,
    /// One per item when the job guards its sources, otherwise empty.
    pub(super) stamps: Vec<Option<SourceStamp>>,
    pub(super) cancel: CancelToken,
    pub(super) progress: SharedProgress,
}

/// What a finished run did.
#[derive(Debug, Default)]
pub struct JobReport {
    pub(super) outcomes: Vec<JobItemOutcome>,
    /// Indexes of items with at least one failure.
    pub(super) failed_items: Vec<usize>,
    pub(super) cancelled: bool,
    pub(super) message: Option<String>,
}

impl JobRun {
    pub fn id(&self) -> JobId {
        self.id
    }

    /// Run every item. Never panics: a panicking item is reported as failed.
    pub fn run(self) -> JobReport {
        let guard = BudgetGuard::start(self.job.budget);
        self.run_with(guard)
    }

    pub(super) fn run_with(self, guard: BudgetGuard) -> JobReport {
        // Multi-item batches with no time budget run their items concurrently
        // on scoped threads. A time budget stays serial: its elapsed clock
        // assumes items run one after another.
        if self.job.items.len() > 1 && guard.budget().max_duration.is_none() {
            return self.run_parallel(guard);
        }
        self.run_serial(guard)
    }

    fn run_serial(self, guard: BudgetGuard) -> JobReport {
        let mut failed_items = Vec::new();
        let mut cancelled = false;
        let mut context = JobContext {
            source: PathBuf::new(),
            stamp: None,
            cancel: self.cancel,
            guard: Arc::new(guard),
            progress: self.progress,
            log: Arc::default(),
            message_seq: Arc::default(),
        };
        for (index, source) in self.job.items.iter().enumerate() {
            if context.is_cancelled() {
                cancelled = true;
                break;
            }
            context.begin(source, self.stamps.get(index).copied());
            lock(&context.progress).completed = index;
            let before = lock(&context.log).outcomes.len();
            let result = match context.guard.add_item() {
                Ok(()) => catch_unwind(AssertUnwindSafe(|| (self.job.work)(&context, source)))
                    .unwrap_or_else(|_| Err("Internal error".into())),
                Err(exceeded) => Err(exceeded.to_string()),
            };
            if result.is_err() && context.is_cancelled() {
                // Interrupted, not failed: the item has no outcome.
                cancelled = true;
                break;
            }
            let reported = lock(&context.log).outcomes.len() > before;
            match result {
                Err(message) => context.fail(message),
                Ok(()) if !reported => context.fail("Nothing was written".into()),
                Ok(()) => {}
            }
            let failed = lock(&context.log).outcomes[before..]
                .iter()
                .any(|outcome| matches!(outcome, JobItemOutcome::Failed { .. }));
            if failed {
                failed_items.push(index);
            }
            lock(&context.progress).completed = index + 1;
        }
        let log = {
            let mut log = lock(&context.log);
            std::mem::take(&mut *log)
        };
        JobReport {
            outcomes: log.outcomes,
            failed_items,
            cancelled,
            message: log.message.map(|(_, text)| text),
        }
    }

    /// Run a batch's items concurrently. Items still start in selection
    /// order, and once cancellation is observed no further item starts;
    /// already-started items finish or fail with "Cancelled" and keep
    /// whatever they published. Outcomes are reported in selection order:
    /// each item logs into its own slot, merged after the join, so file
    /// naming, failure lists and history stay deterministic. A completion
    /// message takes the last one in item order, as the serial run would.
    fn run_parallel(self, guard: BudgetGuard) -> JobReport {
        let items = self.job.items.len();
        let workers = std::thread::available_parallelism()
            .map_or(1, std::num::NonZeroUsize::get)
            .min(items);
        let guard = Arc::new(guard);
        let logs: Vec<Arc<Mutex<Log>>> = (0..items).map(|_| Arc::default()).collect();
        let message_seq = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let failed = Mutex::new(Vec::new());
        let next = std::sync::atomic::AtomicUsize::new(0);
        let finished = std::sync::atomic::AtomicUsize::new(0);
        let cancelled = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| {
                    loop {
                        if self.cancel.is_cancelled() {
                            cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
                            break;
                        }
                        let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(source) = self.job.items.get(index) else {
                            break;
                        };
                        let mut context = JobContext {
                            source: source.clone(),
                            stamp: None,
                            cancel: self.cancel.clone(),
                            guard: Arc::clone(&guard),
                            progress: Arc::clone(&self.progress),
                            log: Arc::clone(&logs[index]),
                            message_seq: Arc::clone(&message_seq),
                        };
                        context.begin(source, self.stamps.get(index).copied());
                        let before = lock(&context.log).outcomes.len();
                        let result = match context.guard.add_item() {
                            Ok(()) => {
                                catch_unwind(AssertUnwindSafe(|| (self.job.work)(&context, source)))
                                    .unwrap_or_else(|_| Err("Internal error".into()))
                            }
                            Err(exceeded) => Err(exceeded.to_string()),
                        };
                        if result.is_err() && context.is_cancelled() {
                            // Interrupted, not failed: the item has no outcome.
                            cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
                        } else {
                            let reported = lock(&context.log).outcomes.len() > before;
                            match result {
                                Err(message) => context.fail(message),
                                Ok(()) if !reported => context.fail("Nothing was written".into()),
                                Ok(()) => {}
                            }
                            let failed_item = lock(&context.log).outcomes[before..]
                                .iter()
                                .any(|outcome| matches!(outcome, JobItemOutcome::Failed { .. }));
                            if failed_item {
                                lock(&failed).push(index);
                            }
                        }
                        lock(&self.progress).completed =
                            finished.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                    }
                });
            }
        });
        let mut outcomes = Vec::new();
        let mut message: Option<(u64, String)> = None;
        for log in &logs {
            let log = lock(log);
            outcomes.extend(log.outcomes.iter().cloned());
            if let Some((seq, text)) = &log.message
                && message.as_ref().is_none_or(|(best, _)| *seq >= *best)
            {
                message = Some((*seq, text.clone()));
            }
        }
        let mut failed_items = lock(&failed).drain(..).collect::<Vec<usize>>();
        failed_items.sort_unstable();
        JobReport {
            outcomes,
            failed_items,
            cancelled: cancelled.load(std::sync::atomic::Ordering::Relaxed),
            message: message.map(|(_, text)| text),
        }
    }
}

#[derive(Default)]
struct Log {
    outcomes: Vec<JobItemOutcome>,
    message: Option<(u64, String)>,
}

/// What a job's work closure can see and report while it runs one item.
pub struct JobContext {
    source: PathBuf,
    /// Outer `Some` when the job guards its sources.
    stamp: Option<Option<SourceStamp>>,
    cancel: CancelToken,
    guard: Arc<BudgetGuard>,
    progress: SharedProgress,
    log: Arc<Mutex<Log>>,
    message_seq: Arc<std::sync::atomic::AtomicU64>,
}

impl JobContext {
    fn begin(&mut self, source: &Path, stamp: Option<Option<SourceStamp>>) {
        self.source = source.to_path_buf();
        self.stamp = stamp;
        let mut progress = lock(&self.progress);
        progress.fraction = None;
        progress.label = source
            .file_name()
            .unwrap_or(source.as_os_str())
            .to_string_lossy()
            .into_owned();
    }

    fn fail(&self, message: String) {
        self.record(JobItemOutcome::Failed {
            source: self.source.clone(),
            message,
        });
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    pub fn cancel_token(&self) -> &CancelToken {
        &self.cancel
    }

    pub fn budget(&self) -> &BudgetGuard {
        &*self.guard
    }

    /// Call between steps and return its error: stops on cancellation or an
    /// exhausted time budget.
    pub fn check(&self) -> Result<(), String> {
        if self.is_cancelled() {
            return Err("Cancelled".into());
        }
        self.guard.check_time().map_err(|e| e.to_string())
    }

    /// Replace the current step label, which starts as the item's file name.
    pub fn step(&self, label: impl Into<String>) {
        lock(&self.progress).label = label.into();
    }

    /// Progress within the current item, `0.0..=1.0`. Cheap to call often.
    pub fn fraction(&self, fraction: f32) {
        if fraction.is_finite() {
            lock(&self.progress).fraction = Some(fraction.clamp(0.0, 1.0));
        }
    }

    /// Give a finished staged file its final name and record it as written.
    /// Refuses after cancellation, over budget, or when a guarded source
    /// changed. Returns the name it got.
    pub fn publish(
        &self,
        staged: &Path,
        requested: &Path,
        collision: Collision,
    ) -> Result<PathBuf, String> {
        let mut published = self.publish_all([(staged, requested.to_path_buf())], collision)?;
        published.pop().ok_or_else(|| "Nothing was written".into())
    }

    /// [`JobContext::publish`] for the `(staged, requested)` files of one
    /// result: all of them or none. Cancellation is only checked before the
    /// first; a later failure removes the files this call created.
    pub fn publish_all<'a>(
        &self,
        files: impl IntoIterator<Item = (&'a Path, PathBuf)>,
        collision: Collision,
    ) -> Result<Vec<PathBuf>, String> {
        self.check()?;
        if let Some(stamp) = self.stamp
            && (stamp.is_none() || SourceStamp::read(&self.source) != stamp)
        {
            return Err("The source changed on disk; nothing was written".into());
        }
        let mut written: Vec<(PathBuf, u64)> = Vec::new();
        for (staged, requested) in files {
            let placed = fs::metadata(staged)
                .map_err(|e| e.to_string())
                .and_then(|meta| {
                    let bytes = meta.len();
                    self.guard.add_bytes(bytes).map_err(|e| e.to_string())?;
                    let output = publish_no_clobber(staged, &requested, collision)
                        .map_err(|e| e.to_string())?;
                    Ok((output, bytes))
                });
            match placed {
                Ok(file) => written.push(file),
                Err(message) => {
                    for (output, _) in &written {
                        let _ = fs::remove_file(output);
                    }
                    return Err(message);
                }
            }
        }
        Ok(written
            .into_iter()
            .map(|(output, bytes)| {
                self.record(JobItemOutcome::Written {
                    source: self.source.clone(),
                    output: output.clone(),
                    bytes,
                });
                output
            })
            .collect())
    }

    /// Record the current item as skipped.
    pub fn skip(&self, reason: impl Into<String>) {
        self.record(JobItemOutcome::Skipped {
            source: self.source.clone(),
            reason: reason.into(),
        });
    }

    /// Record an outcome directly, for work that fans one item out into many
    /// (archive members, PDF pages) or writes without [`JobContext::publish`].
    pub fn record(&self, outcome: JobItemOutcome) {
        if let JobItemOutcome::Written { bytes, .. } = &outcome {
            lock(&self.progress).bytes_written += bytes;
        }
        lock(&self.log).outcomes.push(outcome);
    }

    /// Text shown when the whole job succeeds, instead of the generated one.
    pub fn completion_message(&self, message: impl Into<String>) {
        let seq = self
            .message_seq
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        lock(&self.log).message = Some((seq, message.into()));
    }
}
