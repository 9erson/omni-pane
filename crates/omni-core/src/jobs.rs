//! GPUI-free local job engine (#606): one contract for every long-running or
//! multi-item background operation.
//!
//! A feature describes its work as a [`Job`]: a kind, a [`ConcurrencyClass`],
//! the source items and one closure run per item. [`JobQueue`] owns every
//! job's lifecycle and decides what may start; each [`JobRun`] it hands out is
//! executed on any background thread and its [`JobReport`] handed back.
//! Inside the closure, [`JobContext`] gives cancellation, budgets, progress
//! and no-clobber publication. Nothing here persists.

mod activity;
mod guard;
mod queue;
mod run;
mod stage;

pub use activity::{JobAnnouncement, JobPill, format_elapsed, quit_prompt_copy};
pub use guard::{Budget, BudgetExceeded, BudgetGuard, CancelToken};
pub use queue::{JobQueue, JobRecord};
pub use run::{JobContext, JobReport, JobRun};
pub use stage::{Collision, JobStage, publish_no_clobber, sanitize_name};

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct JobId(u64);

/// What a job does. Supplies the verb the activity surface shows and the
/// stable name logs use.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum JobKind {
    Convert,
    BatchConvert,
    Pipeline,
    ArchiveCreate,
    ArchiveExtract,
    PdfExport,
    PdfOcr,
    AudioExport,
    VideoExport,
    WebsiteCapture,
    MetadataWrite,
    Merge,
    WorkspaceTask,
}

impl JobKind {
    pub fn verb(self) -> &'static str {
        match self {
            Self::Convert | Self::BatchConvert => "Converting",
            Self::Pipeline => "Processing",
            Self::ArchiveCreate => "Compressing",
            Self::ArchiveExtract => "Extracting",
            Self::PdfExport | Self::AudioExport | Self::VideoExport => "Exporting",
            Self::PdfOcr => "Recognizing text",
            Self::WebsiteCapture => "Capturing",
            Self::MetadataWrite => "Updating metadata",
            Self::Merge => "Merging",
            Self::WorkspaceTask => "Working",
        }
    }

    pub fn slug(self) -> &'static str {
        match self {
            Self::Convert => "convert",
            Self::BatchConvert => "batch-convert",
            Self::Pipeline => "pipeline",
            Self::ArchiveCreate => "archive-create",
            Self::ArchiveExtract => "archive-extract",
            Self::PdfExport => "pdf-export",
            Self::PdfOcr => "pdf-ocr",
            Self::AudioExport => "audio-export",
            Self::VideoExport => "video-export",
            Self::WebsiteCapture => "website-capture",
            Self::MetadataWrite => "metadata-write",
            Self::Merge => "merge",
            Self::WorkspaceTask => "workspace-task",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobState {
    Queued,
    Running,
    Succeeded,
    /// Some items were written or skipped, others failed.
    CompletedWithErrors,
    Cancelled,
    Failed,
}

impl JobState {
    pub fn is_active(self) -> bool {
        matches!(self, Self::Queued | Self::Running)
    }
}

/// Which worker pool a job competes in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ConcurrencyClass {
    /// Mostly waiting on disk.
    LightweightIo,
    /// In-process decoding and encoding.
    CpuBounded,
    /// PDFium, FFmpeg, LibreOffice, Vision OCR: one at a time.
    HeavyExclusive,
}

impl ConcurrencyClass {
    pub fn slug(self) -> &'static str {
        match self {
            Self::LightweightIo => "lightweight-io",
            Self::CpuBounded => "cpu-bounded",
            Self::HeavyExclusive => "heavy-exclusive",
        }
    }
}

/// How many jobs of each class may run at once. Classes never block each
/// other; within a class, jobs start in submission order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SchedulerPolicy {
    pub lightweight_io: usize,
    pub cpu_bounded: usize,
    pub heavy_exclusive: usize,
}

impl SchedulerPolicy {
    pub fn for_cores(cores: usize) -> Self {
        Self {
            lightweight_io: 4,
            cpu_bounded: cores.clamp(1, 4),
            heavy_exclusive: 1,
        }
    }

    pub fn cap(&self, class: ConcurrencyClass) -> usize {
        match class {
            ConcurrencyClass::LightweightIo => self.lightweight_io,
            ConcurrencyClass::CpuBounded => self.cpu_bounded,
            ConcurrencyClass::HeavyExclusive => self.heavy_exclusive,
        }
    }

    /// Whether a queued job of `class` may join the `running` ones.
    pub fn admits(
        &self,
        class: ConcurrencyClass,
        running: impl Iterator<Item = ConcurrencyClass>,
    ) -> bool {
        running.filter(|other| *other == class).count() < self.cap(class)
    }
}

impl Default for SchedulerPolicy {
    fn default() -> Self {
        Self::for_cores(std::thread::available_parallelism().map_or(1, usize::from))
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct JobProgress {
    pub completed: usize,
    pub total: usize,
    /// Progress of the current item, `0.0..=1.0`, when the work knows it.
    pub fraction: Option<f32>,
    /// The current item or step.
    pub label: String,
    pub bytes_written: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobItemOutcome {
    Written {
        source: PathBuf,
        output: PathBuf,
        bytes: u64,
    },
    Skipped {
        source: PathBuf,
        reason: String,
    },
    Failed {
        source: PathBuf,
        message: String,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct JobSummary {
    pub written: usize,
    pub skipped: usize,
    pub failed: usize,
    pub cancelled: bool,
}

impl JobSummary {
    pub fn new(outcomes: &[JobItemOutcome], cancelled: bool) -> Self {
        let mut summary = Self {
            cancelled,
            ..Self::default()
        };
        for outcome in outcomes {
            match outcome {
                JobItemOutcome::Written { .. } => summary.written += 1,
                JobItemOutcome::Skipped { .. } => summary.skipped += 1,
                JobItemOutcome::Failed { .. } => summary.failed += 1,
            }
        }
        summary
    }
}

impl fmt::Display for JobSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let plural = if self.written == 1 { "" } else { "s" };
        write!(f, "Processed {} file{plural}", self.written)?;
        if self.skipped > 0 {
            write!(f, " · {} skipped", self.skipped)?;
        }
        if self.failed > 0 {
            write!(f, " · {} failed", self.failed)?;
        }
        if self.cancelled {
            write!(f, " · cancelled")?;
        }
        Ok(())
    }
}

type Work = Arc<dyn Fn(&JobContext, &Path) -> Result<(), String> + Send + Sync>;

/// A unit of background work: `work` runs once per item, in order, on one
/// background thread. One item failing never stops the next.
///
/// `work` must report what it did through the [`JobContext`] (normally
/// [`JobContext::publish`]); returning `Err` marks that item failed. It may
/// run again for the failed items, so it captures its parameters by value and
/// leaves them unchanged. Work that turns many sources into one output passes
/// one item and captures the rest.
#[derive(Clone)]
pub struct Job {
    kind: JobKind,
    class: ConcurrencyClass,
    title: String,
    items: Vec<PathBuf>,
    budget: Budget,
    guard_sources: bool,
    work: Work,
}

impl Job {
    /// `title` names the operation in the UI, such as "Convert to PNG".
    pub fn new(
        kind: JobKind,
        class: ConcurrencyClass,
        title: impl Into<String>,
        items: Vec<PathBuf>,
        work: impl Fn(&JobContext, &Path) -> Result<(), String> + Send + Sync + 'static,
    ) -> Self {
        Self {
            kind,
            class,
            title: title.into(),
            items,
            budget: Budget::default(),
            guard_sources: false,
            work: Arc::new(work),
        }
    }

    pub fn with_budget(mut self, budget: Budget) -> Self {
        self.budget = budget;
        self
    }

    /// Refuse to publish an item whose source changed on disk after the job
    /// was submitted.
    pub fn guard_sources(mut self) -> Self {
        self.guard_sources = true;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_counts_only_what_happened() {
        let written = JobItemOutcome::Written {
            source: "a".into(),
            output: "b".into(),
            bytes: 1,
        };
        let skipped = JobItemOutcome::Skipped {
            source: "a".into(),
            reason: "unsupported".into(),
        };
        let failed = JobItemOutcome::Failed {
            source: "a".into(),
            message: "corrupt".into(),
        };
        let text = |outcomes: &[_], cancelled| JobSummary::new(outcomes, cancelled).to_string();
        assert_eq!(
            text(std::slice::from_ref(&written), false),
            "Processed 1 file"
        );
        assert_eq!(
            text(&[written.clone(), written, skipped, failed], true),
            "Processed 2 files · 1 skipped · 1 failed · cancelled"
        );
        assert_eq!(text(&[], true), "Processed 0 files · cancelled");
    }

    #[test]
    fn cpu_pool_is_bounded_by_cores_and_four() {
        let cap = |cores| SchedulerPolicy::for_cores(cores).cap(ConcurrencyClass::CpuBounded);
        assert_eq!([cap(0), cap(1), cap(3), cap(16)], [1, 1, 3, 4]);
        let heavy = SchedulerPolicy::for_cores(16).cap(ConcurrencyClass::HeavyExclusive);
        assert_eq!(heavy, 1);
    }
}
