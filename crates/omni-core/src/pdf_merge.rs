//! Merging several PDFs into one (#592): the pure plan and the job that runs
//! it. Inputs are only read.

use std::path::{Path, PathBuf};

use crate::jobs::{Collision, ConcurrencyClass, Job, JobContext, JobKind, JobStage};
use crate::pdf_assembly::{Assembly, FileStamp, Source, file_stamp};
use crate::pdf_normalize::PageSize;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeInput {
    pub path: PathBuf,
    /// Such as `1-3, 7`; blank takes every page.
    pub range: String,
    /// The file as the user saw it when adding it.
    pub stamp: FileStamp,
}

impl MergeInput {
    pub fn new(path: PathBuf) -> Self {
        let stamp = file_stamp(&path);
        Self {
            path,
            range: String::new(),
            stamp,
        }
    }

    /// Zero-based pages taken from a file of `total` pages.
    pub fn pages(&self, total: usize) -> Result<Vec<usize>, String> {
        if self.range.trim().is_empty() {
            return Ok((0..total).collect());
        }
        Ok(crate::pdf_split::parse_ranges(&self.range, total)?.concat())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergePlan {
    pub inputs: Vec<MergeInput>,
    /// One top-level bookmark per file, above its own bookmarks.
    pub wrap: bool,
    /// `None` keeps every page's size.
    pub size: Option<PageSize>,
}

/// `Merge Selected PDFs…` takes two or more PDF files.
pub fn selection_applicable(paths: &[PathBuf]) -> bool {
    crate::pdf_compress::selection_applicable(paths)
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn unchanged(input: &MergeInput) -> Result<(), String> {
    if input.stamp.is_some() && file_stamp(&input.path) == input.stamp {
        return Ok(());
    }
    Err(format!(
        "{} changed on disk; nothing was written",
        file_name(&input.path)
    ))
}

/// The merged document. `progress` runs before each input and stops the work
/// with its error.
pub fn merge(
    plan: &MergePlan,
    progress: &dyn Fn(usize) -> Result<(), String>,
) -> Result<(Vec<u8>, usize), String> {
    merge_noting(plan, progress, &mut Vec::new())
}

/// [`merge`], also listing what the inputs had that the result does not.
fn merge_noting(
    plan: &MergePlan,
    progress: &dyn Fn(usize) -> Result<(), String>,
    losses: &mut Vec<&'static str>,
) -> Result<(Vec<u8>, usize), String> {
    if plan.inputs.len() < 2 {
        return Err("Choose at least two PDFs".into());
    }
    let mut assembly = Assembly::default();
    for (i, input) in plan.inputs.iter().enumerate() {
        progress(i)?;
        unchanged(input)?;
        let named = |e: String| format!("{}: {e}", file_name(&input.path));
        let source = Source::load(&crate::pdf_compress::load_file(&input.path).map_err(named)?)
            .map_err(named)?;
        let pages = input.pages(source.page_count()).map_err(named)?;
        for loss in source.losses() {
            if !losses.contains(&loss) {
                losses.push(loss);
            }
        }
        let title = input
            .path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        assembly
            .append(&source, &pages, plan.wrap.then_some(title.as_str()))
            .map_err(named)?;
    }
    progress(plan.inputs.len())?;
    let count = assembly.page_count();
    let bytes = assembly.finish()?;
    let bytes = match plan.size {
        Some(size) => {
            let all: Vec<_> = (0..count).collect();
            crate::pdf_normalize::normalize_bytes(&bytes, &all, size)?
        }
        None => bytes,
    };
    Ok((bytes, count))
}

fn run(ctx: &JobContext, plan: &MergePlan) -> Result<(), String> {
    let first = &plan.inputs.first().ok_or("Choose at least two PDFs")?.path;
    let total = plan.inputs.len();
    let mut losses = Vec::new();
    let progress = |i: usize| {
        ctx.check()?;
        ctx.fraction(i as f32 / (total + 1) as f32);
        if let Some(input) = plan.inputs.get(i) {
            ctx.step(file_name(&input.path));
        }
        Ok(())
    };
    let (bytes, pages) = merge_noting(plan, &progress, &mut losses)?;
    let stem = first
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or("Missing file name")?;
    let wanted = first.with_file_name(format!("{stem}-merged.pdf"));
    let stage = JobStage::beside(&wanted).map_err(|e| e.to_string())?;
    let staged = stage.file(&format!("{stem}-merged.pdf"));
    std::fs::write(&staged, bytes).map_err(|e| e.to_string())?;
    plan.inputs.iter().try_for_each(unchanged)?;
    let output = ctx.publish(&staged, &wanted, Collision::NumberFrom(1))?;
    let mut message = format!("Saved {} · {pages} pages", file_name(&output));
    if !losses.is_empty() {
        message = format!("{message} · not carried over: {}", losses.join(", "));
    }
    ctx.completion_message(message);
    Ok(())
}

/// The merge as a cancellable background job.
pub fn job(plan: MergePlan) -> Job {
    let items = plan
        .inputs
        .first()
        .map(|i| i.path.clone())
        .into_iter()
        .collect();
    Job::new(
        JobKind::Merge,
        ConcurrencyClass::CpuBounded,
        "Merge PDFs",
        items,
        move |ctx, _| run(ctx, &plan),
    )
}

#[cfg(test)]
mod tests;
