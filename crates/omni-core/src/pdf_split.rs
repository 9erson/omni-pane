//! Splitting one PDF into several (#586): the pure plan, the chunking and the
//! output names. Publishing belongs to the job that runs it.

use crate::jobs::{
    Collision, ConcurrencyClass, Job, JobContext, JobItemOutcome, JobKind, JobStage,
    publish_no_clobber, sanitize_name,
};
use crate::pdf_assembly::{Assembly, FileStamp, Source, file_stamp};
use std::fs;
use std::path::{Path, PathBuf};

pub const NO_BOOKMARKS: &str = "This PDF has no bookmarks with pages · choose another split mode";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SplitMode {
    /// Comma-separated ranges, one file each, or all in one.
    Ranges { ranges: String, merge: bool },
    /// Every `n` pages.
    Every(usize),
    /// One file per page.
    Burst,
    /// Chunks of at most this many bytes.
    MaxBytes(u64),
    /// One file per top-level outline entry.
    Bookmarks,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SplitPlan {
    pub mode: SplitMode,
    /// Put the outputs in a new `<stem>-split/` folder.
    pub folder: bool,
}

/// One output: its file name and zero-based pages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    pub name: String,
    pub pages: Vec<usize>,
}

/// `1-4, 10, 22-end`, one group per comma, in the order written.
pub fn parse_ranges(input: &str, total: usize) -> Result<Vec<Vec<usize>>, String> {
    let error = || format!("Use page ranges from 1 to {total}, e.g. 1-4, 10-15");
    let number = |s: &str| {
        let s = s.trim();
        if s.eq_ignore_ascii_case("end") {
            return Ok(total);
        }
        s.parse::<usize>()
            .ok()
            .filter(|&n| (1..=total).contains(&n))
            .ok_or_else(error)
    };
    if input.len() > 2048 {
        return Err("Page list is too long".into());
    }
    input
        .split(',')
        .map(|part| {
            let (first, last) = part.split_once('-').unwrap_or((part, part));
            let (first, last) = (number(first)?, number(last)?);
            if first > last {
                return Err(error());
            }
            Ok((first - 1..last).collect())
        })
        .collect()
}

/// A size such as `10`, `2.5 MB` or `800 KB`; a bare number is megabytes.
pub fn parse_size(input: &str) -> Result<u64, String> {
    let text = input.trim().to_ascii_lowercase();
    let (number, unit) = match text.strip_suffix("kb") {
        Some(n) => (n, 1024.),
        None => (text.strip_suffix("mb").unwrap_or(&text), 1024. * 1024.),
    };
    number
        .trim()
        .parse::<f64>()
        .ok()
        .map(|n| n * unit)
        .filter(|&b| (1024.0..=1e12).contains(&b))
        .map(|b| b as u64)
        .ok_or_else(|| "Enter a size of at least 1 KB, e.g. 10 MB or 500 KB".into())
}

fn span(pages: &[usize]) -> String {
    match (pages.first(), pages.last()) {
        (Some(&a), Some(&b)) if a != b => format!("{}-{}", a + 1, b + 1),
        (Some(&a), _) => (a + 1).to_string(),
        _ => String::new(),
    }
}

/// The parts of `source`, and a notice when something could not be honored.
/// `check` runs between chunks and stops the work.
pub fn plan_parts(
    source: &Source,
    mode: &SplitMode,
    stem: &str,
    check: &dyn Fn() -> Result<(), String>,
) -> Result<(Vec<Part>, Option<String>), String> {
    let total = source.page_count();
    let all: Vec<usize> = (0..total).collect();
    let part = |label: String, pages: Vec<usize>| Part {
        name: format!("{stem}-{label}.pdf"),
        pages,
    };
    let width = total.to_string().len();
    let mut notice = None;
    let parts = match mode {
        SplitMode::Ranges { ranges, merge } => {
            let groups = parse_ranges(ranges, total)?;
            if *merge {
                vec![part("pages".into(), groups.concat())]
            } else {
                groups
                    .into_iter()
                    .map(|pages| part(format!("pages-{}", span(&pages)), pages))
                    .collect()
            }
        }
        SplitMode::Every(n) => {
            if *n == 0 {
                return Err("Split every 1 or more pages".into());
            }
            all.chunks(*n)
                .enumerate()
                .map(|(i, pages)| part(format!("part-{:0width$}", i + 1), pages.to_vec()))
                .collect()
        }
        SplitMode::Burst => all
            .iter()
            .map(|&i| part(format!("page-{:0width$}", i + 1), vec![i]))
            .collect(),
        SplitMode::MaxBytes(limit) => {
            let mut parts = Vec::new();
            let mut oversized = Vec::new();
            let mut start = 0;
            while start < total {
                let count = longest_fit(source, start, *limit, check)?;
                if count == 0 {
                    oversized.push((start + 1).to_string());
                }
                let end = start + count.max(1);
                parts.push(part(
                    format!("part-{:0width$}", parts.len() + 1),
                    (start..end).collect(),
                ));
                start = end;
            }
            if !oversized.is_empty() {
                notice = Some(format!(
                    "Page {} alone exceeds the size limit and was saved on its own",
                    oversized.join(", ")
                ));
            }
            parts
        }
        SplitMode::Bookmarks => {
            let mut entries: Vec<(usize, String)> = source
                .outline()
                .into_iter()
                .filter_map(|b| Some((b.page?, b.title)))
                .collect();
            if entries.is_empty() {
                return Err(NO_BOOKMARKS.into());
            }
            entries.sort_by_key(|(page, _)| *page);
            entries.dedup_by_key(|(page, _)| *page);
            let mut parts = Vec::new();
            if entries[0].0 > 0 {
                parts.push(part("front".into(), (0..entries[0].0).collect()));
            }
            for (page, title) in &entries {
                let end = entries
                    .iter()
                    .map(|(p, _)| *p)
                    .find(|p| p > page)
                    .unwrap_or(total);
                let title = if title.trim().is_empty() {
                    format!("{stem}-pages-{}", span(&[*page, end - 1]))
                } else {
                    title.clone()
                };
                parts.push(Part {
                    name: format!("{}.pdf", sanitize_name(&title)),
                    pages: (*page..end).collect(),
                });
            }
            parts
        }
    };
    Ok((parts, notice))
}

pub(crate) fn build(source: &Source, pages: &[usize]) -> Result<Vec<u8>, String> {
    let mut assembly = Assembly::default();
    assembly.append(source, pages, None)?;
    assembly.finish()
}

/// How many pages from `start` serialize within `limit`; 0 when not even one.
/// Probes by doubling, then bisects, measuring real output each time.
fn longest_fit(
    source: &Source,
    start: usize,
    limit: u64,
    check: &dyn Fn() -> Result<(), String>,
) -> Result<usize, String> {
    let rest = source.page_count() - start;
    let fits = |count: usize| -> Result<bool, String> {
        check()?;
        let pages: Vec<_> = (start..start + count).collect();
        Ok(build(source, &pages)?.len() as u64 <= limit)
    };
    let (mut good, mut probe) = (0, 1);
    let mut bad = loop {
        if !fits(probe)? {
            break probe;
        }
        good = probe;
        if probe == rest {
            return Ok(rest);
        }
        probe = (probe * 2).min(rest);
    };
    while bad - good > 1 {
        let middle = good + (bad - good) / 2;
        if fits(middle)? {
            good = middle;
        } else {
            bad = middle;
        }
    }
    Ok(good)
}

/// Split the document `bytes` of `source`. Every part is staged first, so a
/// cancelled or failed split publishes nothing.
pub fn run(
    ctx: &JobContext,
    path: &Path,
    bytes: &[u8],
    stamp: FileStamp,
    plan: &SplitPlan,
) -> Result<(), String> {
    let unchanged = || match file_stamp(path) == stamp {
        true if stamp.is_some() => Ok(()),
        _ => Err("The PDF changed on disk; nothing was written. Reload and try again".to_owned()),
    };
    unchanged()?;
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or("Missing file name")?;
    let source = Source::load(bytes)?;
    ctx.step("Planning");
    let (parts, notice) = plan_parts(&source, &plan.mode, stem, &|| ctx.check())?;
    let stage = JobStage::beside(path).map_err(|e| e.to_string())?;
    let inner = stage.path().join("out");
    fs::create_dir(&inner).map_err(|e| e.to_string())?;
    let names = JobStage::new_in(&inner).map_err(|e| e.to_string())?;
    let mut staged = Vec::with_capacity(parts.len());
    for (i, part) in parts.iter().enumerate() {
        ctx.check()?;
        ctx.step(format!("Part {} of {}", i + 1, parts.len()));
        ctx.fraction(i as f32 / parts.len() as f32);
        // `names` only de-duplicates; the files sit directly in `inner`.
        let file = inner.join(
            names
                .file(&part.name)
                .file_name()
                .ok_or("Missing file name")?,
        );
        fs::write(&file, build(&source, &part.pages)?).map_err(|e| e.to_string())?;
        staged.push(file);
    }
    drop(names);
    ctx.check()?;
    unchanged()?;
    if plan.folder {
        let folder = publish_folder(&inner, &path.with_file_name(format!("{stem}-split")))?;
        for file in &staged {
            let output = folder.join(file.file_name().ok_or("Missing file name")?);
            ctx.record(JobItemOutcome::Written {
                source: path.to_path_buf(),
                bytes: fs::metadata(&output).map_or(0, |m| m.len()),
                output,
            });
        }
    } else {
        // Not `ctx.publish`: it honors cancellation, which by now would
        // leave only some of the parts behind.
        for file in &staged {
            let wanted = path.with_file_name(file.file_name().ok_or("Missing file name")?);
            let output = publish_no_clobber(file, &wanted, Collision::NumberFrom(1))
                .map_err(|e| e.to_string())?;
            ctx.record(JobItemOutcome::Written {
                source: path.to_path_buf(),
                bytes: fs::metadata(&output).map_or(0, |m| m.len()),
                output,
            });
        }
    }
    let mut message = match staged.len() {
        1 => "Split into 1 PDF".to_owned(),
        count => format!("Split into {count} PDFs"),
    };
    if let Some(notice) = notice {
        message = format!("{message} · {notice}");
    }
    let losses = source.losses();
    if !losses.is_empty() {
        message = format!("{message} · not carried over: {}", losses.join(", "));
    }
    ctx.completion_message(message);
    Ok(())
}

/// Give the staged folder the first free name. Claiming the name with
/// `create_dir` first means the rename can only replace our own empty folder.
pub(crate) fn publish_folder(staged: &Path, wanted: &Path) -> Result<PathBuf, String> {
    for n in 0..10_000 {
        let mut name = wanted.as_os_str().to_owned();
        if n > 0 {
            name.push(format!("-{n}"));
        }
        let name = PathBuf::from(name);
        // Windows does not rename over a folder, not even an empty one, and
        // its own rename refuses a name that is taken.
        if cfg!(windows) {
            if fs::symlink_metadata(&name).is_ok() {
                continue;
            }
            match crate::file_ops::rename_new(staged, &name) {
                Ok(()) => return Ok(name),
                Err(_) if fs::symlink_metadata(&name).is_ok() => continue,
                Err(e) => return Err(e.to_string()),
            }
        }
        match fs::create_dir(&name) {
            Ok(()) => {
                return fs::rename(staged, &name)
                    .map(|()| name.clone())
                    .map_err(|e| {
                        let _ = fs::remove_dir(&name);
                        e.to_string()
                    });
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    Err(format!("{} already exists", wanted.display()))
}

/// The split as a cancellable background job.
/// `stamp` is the source as the user saw it when configuring the split.
pub fn job(path: PathBuf, stamp: FileStamp, plan: SplitPlan) -> Job {
    Job::new(
        JobKind::PdfExport,
        ConcurrencyClass::CpuBounded,
        "Split PDF",
        vec![path],
        move |ctx, source| {
            let bytes = crate::pdf_compress::load_file(source)?;
            run(ctx, source, &bytes, stamp, &plan)
        },
    )
}

/// [`job`] over bytes already in memory, such as a document with unsaved
/// edits; `path` still names the outputs.
pub fn job_from_bytes(path: PathBuf, bytes: Vec<u8>, stamp: FileStamp, plan: SplitPlan) -> Job {
    Job::new(
        JobKind::PdfExport,
        ConcurrencyClass::CpuBounded,
        "Extract PDF Pages",
        vec![path],
        move |ctx, source| run(ctx, source, &bytes, stamp, &plan),
    )
}

#[cfg(test)]
mod tests;
