//! One executor for every e-book and comic route (#635): EPUB creation,
//! FictionBook and EPUB text exports, Calibre formats and comic exports.

use std::path::{Path, PathBuf};

use crate::convert::{FormatId, OptionValue, OptionValues};
use crate::epub_write::{self, Metadata};
use crate::jobs::{JobContext, JobStage};
use crate::tools::ToolRegistry;

fn text<'a>(values: &'a OptionValues, key: &str) -> &'a str {
    values
        .get(key)
        .and_then(OptionValue::as_text)
        .unwrap_or_default()
        .trim()
}

/// Write the outputs for `source` inside `stage`, returning each staged file
/// with the final name it wants. `draft` is an unsaved editor buffer.
#[allow(clippy::too_many_arguments)]
pub fn execute(
    ctx: &JobContext,
    tools: &ToolRegistry,
    source: &Path,
    draft: Option<&str>,
    target: FormatId,
    values: &OptionValues,
    stage: &JobStage,
    wanted: &Path,
) -> Result<Vec<(PathBuf, String)>, String> {
    let error = |e: anyhow::Error| format!("{e:#}");
    let name = wanted
        .file_name()
        .ok_or("Missing file name")?
        .to_string_lossy()
        .into_owned();
    let staged = stage.file(&name);
    let cancelled = || ctx.is_cancelled();
    let mut progress = |done: usize, total: usize| {
        ctx.check().map_err(anyhow::Error::msg)?;
        ctx.fraction(done as f32 / total as f32);
        Ok(())
    };
    match FormatId::from_path(source) {
        Some(FormatId::Cbz | FormatId::Cbr) if target == FormatId::Png => {
            let folder = stage.file("pages");
            std::fs::create_dir(&folder).map_err(|e| e.to_string())?;
            let stem = source.file_stem().unwrap_or_default().to_string_lossy();
            let pages = crate::comics::export_pngs(source, &folder, &stem, None, &mut progress)
                .map_err(error)?;
            return Ok(pages
                .into_iter()
                .map(|page| {
                    let name = page.file_name().unwrap_or_default().to_string_lossy();
                    let name = name.into_owned();
                    (page, name)
                })
                .collect());
        }
        Some(FormatId::Cbz | FormatId::Cbr) => {
            let pdf = crate::comics::export_pdf(source, &mut progress).map_err(error)?;
            std::fs::write(&staged, pdf).map_err(|e| e.to_string())?;
        }
        Some(FormatId::Mobi | FormatId::Azw3 | FormatId::Pdb | FormatId::Lrf) => {
            crate::ebook_convert::execute(tools, source, target, &staged, &cancelled)?;
        }
        Some(FormatId::Epub | FormatId::Fb2) if target != FormatId::Epub => {
            let bytes = crate::ebook_convert::from_epub(source, target)?;
            std::fs::write(&staged, bytes).map_err(|e| e.to_string())?;
        }
        _ => {
            let book = epub_write::read_source(source, draft).map_err(error)?;
            let cover = match text(values, "cover") {
                "" => None,
                path => Some(epub_write::read_cover(Path::new(path)).map_err(error)?),
            };
            let mut metadata = Metadata {
                title: text(values, "title").to_owned(),
                author: text(values, "author").to_owned(),
                language: text(values, "language").to_owned(),
            };
            if metadata.title.is_empty() && book.metadata.title.is_empty() {
                let stem = source.file_stem().unwrap_or_default();
                metadata.title = stem.to_string_lossy().into_owned();
            }
            let bytes = epub_write::write_epub(&book, &metadata, cover.as_ref()).map_err(error)?;
            std::fs::write(&staged, bytes).map_err(|e| e.to_string())?;
        }
    }
    Ok(vec![(staged, name)])
}
