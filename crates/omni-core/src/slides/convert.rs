//! The registry's `Slides` provider.

use crate::convert::{FormatId, OptionValue, OptionValues};
use crate::jobs::JobStage;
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
