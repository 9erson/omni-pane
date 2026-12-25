//! Archive-to-archive repack (#649): any readable archive into any format
//! [`crate::archive_create`] writes.
//!
//! The safe regular members (and folders) are extracted into a private
//! [`JobStage`] by [`crate::archive_extract`], with its path, type, entry and
//! expanded-byte guards, then written back out by the creation engine. The
//! source is only ever read. Whatever is left out is recorded on the job.

use std::path::{Path, PathBuf};

use crate::archive_create::{self, ArchiveFormat, CreateOptions, ZipMethod};
use crate::archive_extract::{self, Outcome, SkipReason};
use crate::convert::{FormatId, OptionValue, OptionValues, Secret};
use crate::jobs::{Collision, JobContext, JobItemOutcome, JobStage};

/// Option keys of the registry's archive routes.
pub const SOURCE_PASSWORD: &str = "source_password";
pub const PASSWORD: &str = "password";

/// The container written for a registry target.
pub fn container(target: FormatId) -> Option<ArchiveFormat> {
    Some(match target {
        FormatId::Zip => ArchiveFormat::Zip(ZipMethod::Deflate),
        FormatId::SevenZ => ArchiveFormat::SevenZ,
        FormatId::Tar => ArchiveFormat::Tar,
        FormatId::TarGz => ArchiveFormat::TarGz,
        FormatId::TarBz2 => ArchiveFormat::TarBz2,
        FormatId::TarXz => ArchiveFormat::TarXz,
        FormatId::TarZst => ArchiveFormat::TarZst,
        _ => return None,
    })
}

/// The `.tar.*` format `path` is named as. Its last extension alone would
/// call it a single compressed stream.
pub(crate) fn compound_format(path: &Path) -> Option<FormatId> {
    let name = path.file_name()?.to_str()?.to_ascii_lowercase();
    [
        (".tar.gz", FormatId::TarGz),
        (".tar.bz2", FormatId::TarBz2),
        (".tar.xz", FormatId::TarXz),
        (".tar.zst", FormatId::TarZst),
    ]
    .into_iter()
    .find(|(suffix, _)| name.len() > suffix.len() && name.ends_with(suffix))
    .map(|(_, format)| format)
}

/// `path`'s name as `(stem, extension)`, keeping `.tar.gz` and friends whole.
pub(crate) fn split_name(path: &Path) -> (String, Option<String>) {
    let text = |s: Option<&std::ffi::OsStr>| s.map(|s| s.to_string_lossy().into_owned());
    let mut stem = text(path.file_stem()).unwrap_or_default();
    let mut extension = text(path.extension());
    if compound_format(path).is_some()
        && let Some(last) = extension
    {
        let inner = Path::new(&stem);
        extension = inner
            .extension()
            .map(|tar| format!("{}.{last}", tar.to_string_lossy()));
        stem = text(inner.file_stem()).unwrap_or_default();
    }
    (stem, extension)
}

fn secret<'a>(values: &'a OptionValues, key: &str) -> Option<&'a Secret> {
    match values.get(key) {
        Some(OptionValue::Secret(secret)) if !secret.reveal().is_empty() => Some(secret),
        _ => None,
    }
}

/// Repack `source` as the new file `staged`, which must sit in a private
/// [`JobStage`]. Members left out are recorded as skipped and returned as
/// `name: reason`. Nothing that could silently lose a file is tolerated: a
/// wrong password, an unreadable member or a cap stops the repack.
pub(crate) fn repack(
    ctx: &JobContext,
    source: &Path,
    target: FormatId,
    values: &OptionValues,
    staged: &Path,
) -> Result<Vec<String>, String> {
    let format = container(target).ok_or("Not an archive format")?;
    let password = secret(values, SOURCE_PASSWORD).map(Secret::reveal);
    if crate::pager::archive_locked(source) {
        let password = password.ok_or("Password required: enter the source password")?;
        // 7Z refuses a wrong password as a decoder error, so say both.
        let cancelled = ctx.cancel_token().flag();
        match crate::pager::verify_archive_password(source, password, &cancelled) {
            Ok(true) => {}
            Ok(false) => return Err("Wrong password for the source archive".into()),
            Err(e) => return Err(format!("Wrong password or damaged archive: {e}")),
        }
    }
    let parent = staged.parent().ok_or("Missing staging folder")?;
    let members = JobStage::new_in(parent).map_err(|e| e.to_string())?;
    let content = members.path().join("content");

    ctx.step("Reading archive");
    let cancelled = ctx.cancel_token().flag();
    let run = archive_extract::extract_for_repack(source, &content, password, &cancelled)
        .map_err(|e| e.to_string())?;
    ctx.check()?;
    if run.truncated {
        return Err("Over the extraction budget; nothing was written".into());
    }
    let mut skipped = Vec::new();
    for outcome in &run.outcomes {
        match outcome {
            Outcome::Failed { name, message } => {
                return Err(format!("{name}: {message}; nothing was written"));
            }
            Outcome::Skipped {
                name,
                reason: SkipReason::Encrypted,
            } => return Err(format!("{name}: a password is required")),
            Outcome::Skipped { name, reason } => {
                skipped.push(format!("{name}: {}", reason.label()));
            }
            Outcome::Written { .. } => {}
        }
    }

    let mut options = CreateOptions::new(format);
    options.exclude_macos_metadata = false;
    if format.takes_password() {
        options.password = secret(values, PASSWORD).cloned();
    }
    let cancelled = || ctx.is_cancelled();
    let mut roots: Vec<PathBuf> = match std::fs::read_dir(&content) {
        Ok(list) => list
            .map(|e| e.map(|e| e.path()))
            .collect::<std::io::Result<_>>()
            .map_err(|e| e.to_string())?,
        Err(e) => return Err(e.to_string()),
    };
    roots.sort();
    let plan = archive_create::plan(&roots, &options, &cancelled)?;
    if plan.entries.is_empty() {
        return Err(match skipped.first() {
            Some(first) => format!("Nothing safe to repack ({first})"),
            None => "The archive is empty".into(),
        });
    }
    skipped.extend(plan.skipped.iter().map(|(path, reason)| {
        let name = path.strip_prefix(&content).unwrap_or(path);
        format!("{}: {reason}", name.display())
    }));
    let total = plan.entries.iter().map(|e| e.size).sum::<u64>().max(1);
    ctx.step(format!("Compressing {} entries", plan.entries.len()));
    let unread = archive_create::write(&plan.entries, &options, staged, &cancelled, &mut |done| {
        ctx.fraction(done as f32 / total as f32)
    })?;
    archive_create::check_openable(staged)?;
    if let Some((path, reason)) = unread.first() {
        return Err(format!("{}: {reason}", path.display()));
    }
    for reason in &skipped {
        ctx.record(JobItemOutcome::Skipped {
            source: source.to_path_buf(),
            reason: reason.clone(),
        });
    }
    Ok(skipped)
}

/// [`repack`] one archive and publish it as `wanted`, numbered around
/// whatever is already there, naming what was left out.
pub fn publish_repack(
    ctx: &JobContext,
    source: &Path,
    target: FormatId,
    values: &OptionValues,
    wanted: &Path,
) -> Result<(), String> {
    let stage = JobStage::beside(wanted).map_err(|e| e.to_string())?;
    let name = wanted.file_name().ok_or("Missing file name")?;
    let staged = stage.file(&name.to_string_lossy());
    let skipped = repack(ctx, source, target, values, &staged)?;
    let output = ctx.publish(&staged, wanted, Collision::NumberFrom(1))?;
    if let Some(first) = skipped.first() {
        ctx.completion_message(format!(
            "Created {} · {} skipped ({first})",
            output.file_name().unwrap_or_default().to_string_lossy(),
            skipped.len()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
