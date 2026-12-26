//! Tier 3 slide rendering through a local LibreOffice, run by the sandboxed
//! engine runner. PDF and pictures go through one PDF, from which the chosen
//! slides are kept, so a range means the same for every target.

use super::error_text;
use crate::convert::{FormatId, parse_page_range};
use crate::jobs::JobStage;
use crate::thumbnail::PdfPages;
use crate::tools::{ToolId, ToolLimits, ToolRegistry};
use std::path::{Path, PathBuf};
use std::time::Duration;

const LIMITS: ToolLimits = ToolLimits {
    timeout: Duration::from_secs(300),
    max_output_bytes: 512 * 1024 * 1024,
};
/// Long edge of an exported slide picture.
const PICTURE_PX: u32 = 1920;
/// Hidden slides are kept so that page N is slide N.
const PDF_FILTER: &str =
    r#"pdf:impress_pdf_Export:{"ExportHiddenSlides":{"type":"boolean","value":"true"}}"#;

/// 1-based slide numbers chosen by `range`; an empty range means all.
fn chosen(range: &str, count: usize) -> Result<Vec<u32>, String> {
    if range.trim().is_empty() {
        return Ok((1..=count as u32).collect());
    }
    let mut slides = std::collections::BTreeSet::new();
    for (start, end) in parse_page_range(range)? {
        if end > count {
            return Err(format!("The deck has {count} slides"));
        }
        slides.extend(start as u32..=end as u32);
    }
    Ok(slides.into_iter().collect())
}

fn render(
    tools: &ToolRegistry,
    source: &Path,
    filter: &str,
    extension: &str,
    out: &JobStage,
    cancelled: &dyn Fn() -> bool,
) -> Result<PathBuf, String> {
    // Engines run inside their own scratch folder.
    let source = std::path::absolute(source).map_err(|e| e.to_string())?;
    tools
        .command(ToolId::LibreOffice)
        .map_err(|e| e.to_string())?
        .args(["--convert-to", filter, "--outdir"])
        .arg(out.path())
        .arg(&source)
        .output(out.path())
        .run(&LIMITS, cancelled)
        .map_err(|e| e.to_string())?;
    let mut made = out
        .path()
        .join(source.file_stem().ok_or("Missing file name")?)
        .into_os_string();
    made.push(format!(".{extension}"));
    let made = PathBuf::from(made);
    if std::fs::metadata(&made).is_ok_and(|m| m.len() > 0) {
        Ok(made)
    } else {
        Err("LibreOffice produced no output".into())
    }
}

/// Every slide of `source`, hidden ones included, as one PDF inside `out`.
pub(crate) fn to_pdf(
    tools: &ToolRegistry,
    source: &Path,
    out: &JobStage,
    cancelled: &dyn Fn() -> bool,
) -> Result<PathBuf, String> {
    render(tools, source, PDF_FILTER, "pdf", out, cancelled)
}

/// Convert `source` into files inside `stage`, in slide order. `range` picks
/// slides for PDF and pictures.
pub fn execute(
    tools: &ToolRegistry,
    pages: Option<&dyn PdfPages>,
    source: &Path,
    target: FormatId,
    range: &str,
    stage: &JobStage,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<PathBuf>, String> {
    let out = JobStage::new_in(stage.path()).map_err(|e| error_text(&e))?;
    let extension = target.extension();
    let stem = source.file_stem().ok_or("Missing file name")?;
    let stem = stem.to_string_lossy();
    let kept = stage.file(&format!("{stem}.{extension}"));
    if matches!(target, FormatId::Pptx | FormatId::Odp) {
        let made = render(tools, source, extension, extension, &out, cancelled)?;
        std::fs::rename(made, &kept).map_err(|e| error_text(&e))?;
        return Ok(vec![kept]);
    }
    let pdf = to_pdf(tools, source, &out, cancelled)?;
    let mut document = lopdf::Document::load(&pdf).map_err(|e| error_text(&e))?;
    let count = document.get_pages().len();
    let slides = chosen(range, count)?;
    match target {
        FormatId::Pdf => {
            if slides.len() == count {
                std::fs::rename(pdf, &kept).map_err(|e| error_text(&e))?;
            } else {
                let dropped: Vec<u32> = (1..=count as u32)
                    .filter(|page| slides.binary_search(page).is_err())
                    .collect();
                document.delete_pages(&dropped);
                document.prune_objects();
                document.save(&kept).map_err(|e| error_text(&e))?;
            }
            Ok(vec![kept])
        }
        FormatId::Png | FormatId::Jpeg => {
            let pages = pages.ok_or("Slide pictures can only be exported from the app")?;
            let mut files = Vec::with_capacity(slides.len());
            for slide in slides {
                if cancelled() {
                    return Err("Cancelled".into());
                }
                let picture = pages.render(&pdf, slide - 1, PICTURE_PX)?;
                let file = stage.file(&format!("{stem}-slide{slide}.{extension}"));
                if target == FormatId::Png {
                    picture.save(&file).map_err(|e| error_text(&e))?;
                } else {
                    image::DynamicImage::ImageRgba8(picture)
                        .into_rgb8()
                        .save(&file)
                        .map_err(|e| error_text(&e))?;
                }
                files.push(file);
            }
            Ok(files)
        }
        _ => Err("LibreOffice cannot write this slide format".into()),
    }
}
