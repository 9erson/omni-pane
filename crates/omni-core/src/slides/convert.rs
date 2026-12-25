//! The registry's `Slides` provider: one entry for batches, pipelines and the
//! convert sheet.

use crate::convert::{FormatId, OptionValue, OptionValues};
use crate::jobs::{Collision, JobContext, JobStage};
use crate::tools::ToolRegistry;
use std::path::{Path, PathBuf};

/// Write `source` as `target` into `stage`, one file per slide for pictures.
pub fn convert(
    tools: &ToolRegistry,
    source: &Path,
    target: FormatId,
    values: &OptionValues,
    stage: &JobStage,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<PathBuf>, String> {
    let stem = source.file_stem().ok_or("Missing file name")?;
    let file = stage.file(&format!(
        "{}.{}",
        stem.to_string_lossy(),
        target.extension()
    ));
    match target {
        FormatId::Markdown | FormatId::PlainText => {
            super::export_text(source, &file, target == FormatId::Markdown)?;
            Ok(vec![file])
        }
        FormatId::Zip => {
            super::export_media_zip(source, &file, cancelled)?;
            Ok(vec![file])
        }
        _ => {
            let range = values
                .get("slides")
                .and_then(OptionValue::as_text)
                .unwrap_or_default();
            super::office::execute(
                tools,
                crate::thumbnail::registered_pdf_pages(),
                source,
                target,
                range,
                stage,
                cancelled,
            )
        }
    }
}

/// Publish one file as `wanted`, or several as `{wanted}-slide{n}`.
pub fn publish(
    ctx: &JobContext,
    files: &[PathBuf],
    wanted: &Path,
    collision: Collision,
) -> Result<PathBuf, String> {
    let stem = wanted.file_stem().unwrap_or_default().to_string_lossy();
    let mut first = None;
    for file in files {
        let requested = match file
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| s.rsplit_once("-slide"))
        {
            Some((_, number)) if files.len() > 1 => wanted.with_file_name(format!(
                "{stem}-slide{number}.{}",
                file.extension().unwrap_or_default().to_string_lossy()
            )),
            _ => wanted.to_owned(),
        };
        let output = ctx.publish(file, &requested, collision)?;
        first.get_or_insert(output);
    }
    first.ok_or_else(|| "The presentation has no slides to export".into())
}
