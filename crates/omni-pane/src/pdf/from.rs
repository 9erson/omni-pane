//! `Convert From PDF` (#581): the commands open the conversion sheet with a
//! target chosen; its jobs read the saved file and draw on the pdfium thread.

mod geometry;
mod office;

use std::sync::Arc;

use super::*;
use omni_core::convert::{FormatId, OperationKind, OptionValues, PdfExportKind};
use omni_core::jobs::{Collision, ConcurrencyClass, Job, JobContext, JobKind, JobStage};
use omni_core::pdf_layout;
use omni_core::pdf_raster::{self, PageSource, RasterOptions};

use super::thumbs::on_engine;
use crate::Workspace;
use crate::commands::Command;
use crate::viewer_commands::PdfCommand;

/// The sheet preselection behind each `Convert From PDF` verb.
#[derive(Clone, Copy, Debug, serde::Deserialize, PartialEq, Eq)]
pub(crate) enum PdfConvert {
    Png,
    Jpeg,
    WebP,
    Tiff,
    Images,
    Markdown,
    PdfA,
    Docx,
    Xlsx,
    Csv,
}

impl PdfConvert {
    fn of(command: PdfCommand) -> Option<Self> {
        Some(match command {
            PdfCommand::ExportPng => Self::Png,
            PdfCommand::ExportJpeg => Self::Jpeg,
            PdfCommand::ExportWebp => Self::WebP,
            PdfCommand::ExportTiff => Self::Tiff,
            PdfCommand::ExtractEmbeddedImages => Self::Images,
            PdfCommand::ExportMarkdown => Self::Markdown,
            PdfCommand::ExportPdfA => Self::PdfA,
            PdfCommand::ExportDocx => Self::Docx,
            PdfCommand::ExportTablesXlsx => Self::Xlsx,
            PdfCommand::ExportTablesCsv => Self::Csv,
            _ => return None,
        })
    }

    fn target(self) -> (OperationKind, FormatId) {
        use OperationKind::{ArchivePdf, Convert, ExtractImages};
        match self {
            Self::Png => (Convert, FormatId::Png),
            Self::Jpeg => (Convert, FormatId::Jpeg),
            Self::WebP => (Convert, FormatId::WebP),
            Self::Tiff => (Convert, FormatId::Tiff),
            Self::Images => (ExtractImages, FormatId::Png),
            Self::Markdown => (Convert, FormatId::Markdown),
            Self::PdfA => (ArchivePdf, FormatId::Pdf),
            Self::Docx => (Convert, FormatId::Docx),
            Self::Xlsx => (Convert, FormatId::Xlsx),
            Self::Csv => (Convert, FormatId::Csv),
        }
    }
}

/// An unprotected document held as bytes, drawn one page per engine request so
/// the viewer stays responsive between them.
struct EnginePages(Arc<Vec<u8>>);

fn open<'a>(pdfium: &'a Pdfium, bytes: &'a [u8]) -> Result<PdfDocument<'a>, String> {
    let doc = pdfium
        .load_pdf_from_byte_slice(bytes, None)
        .map_err(format_pdfium_open_error)?;
    if !export::unprotected(&doc) {
        return Err(omni_core::pdf_extract::PROTECTED.into());
    }
    Ok(doc)
}

impl PageSource for EnginePages {
    fn page_sizes(&self) -> Result<Vec<(f32, f32)>, String> {
        let bytes = self.0.clone();
        on_engine(move |pdfium| {
            let doc = open(pdfium, &bytes)?;
            (0..doc.pages().len())
                .map(|index| {
                    let size = doc
                        .pages()
                        .page_size(index)
                        .map_err(|_| "Cannot read page dimensions")?;
                    Ok((size.width().value, size.height().value))
                })
                .collect()
        })
    }

    fn render(&self, page: u32, width: u32, height: u32) -> Result<image::RgbaImage, String> {
        let bytes = self.0.clone();
        on_engine(move |pdfium| {
            let doc = open(pdfium, &bytes)?;
            let mut raster = raster_page_in_worker(&doc, page, width, height)?;
            for px in raster.bgra.chunks_exact_mut(4) {
                px.swap(0, 2);
            }
            image::RgbaImage::from_raw(raster.width, raster.height, raster.bgra)
                .ok_or_else(|| "Invalid raster".to_owned())
        })
    }
}

fn run(
    ctx: &JobContext,
    source: &Path,
    kind: PdfExportKind,
    values: &OptionValues,
) -> Result<(), String> {
    match kind {
        PdfExportKind::Raster(format) => {
            let options = RasterOptions::from_values(format, values);
            let bytes = omni_core::pdf_compress::load_file(source)?;
            pdf_raster::run(ctx, source, &EnginePages(Arc::new(bytes)), &options)
        }
        PdfExportKind::Images => {
            let range = RasterOptions::from_values(pdf_raster::RasterFormat::Png, values);
            let min = values
                .get("min_dimension")
                .and_then(omni_core::convert::OptionValue::as_int)
                .map_or(omni_core::pdf_extract::DEFAULT_MIN_DIMENSION, |v| {
                    v.clamp(1, 4096) as u32
                });
            let pages = if range.page_range.trim().is_empty() {
                Vec::new()
            } else {
                let bytes = omni_core::pdf_compress::load_file(source)?;
                let total = omni_core::pdf_extract::load_unprotected(&bytes)?
                    .get_pages()
                    .len();
                pdf_raster::selected_pages(&range.page_range, total)?
            };
            omni_core::pdf_extract::run(ctx, source, &pages, min)
        }
        PdfExportKind::Markdown => {
            let (document, _) = structure(ctx, source, values)?;
            let text = pdf_layout::to_markdown(&document);
            publish(ctx, source, ".md", text.as_bytes())?;
            Ok(())
        }
        PdfExportKind::PdfA => archive(ctx, source),
        PdfExportKind::Docx => office::docx(ctx, source, values),
        PdfExportKind::Xlsx => office::tables(ctx, source, values, true),
        PdfExportKind::Csv => office::tables(ctx, source, values, false),
    }
}

/// `<stem>-pdfa.pdf`, after the checklist and a reopen in pdfium.
fn archive(ctx: &JobContext, source: &Path) -> Result<(), String> {
    let input = omni_core::pdf_compress::load_file(source)?;
    ctx.step("Converting to PDF/A-2b");
    let (bytes, report) =
        omni_core::pdf_archive::convert(&input, &omni_core::pdf_archive::system_font, &|| {
            ctx.check()
        })?;
    let check = bytes.clone();
    let pages = on_engine(move |pdfium| {
        repair::verified_pages(pdfium, &check)
            .ok_or_else(|| "The PDF/A copy does not reopen; nothing was saved".to_owned())
    })?;
    let before = EnginePages(Arc::new(input)).page_sizes()?.len();
    if pages != before {
        return Err("The PDF/A copy lost pages; nothing was saved".into());
    }
    publish(ctx, source, "-pdfa.pdf", &bytes)?;
    ctx.completion_message(report.message());
    Ok(())
}

/// The chosen pages' text and tables, reconstructed.
fn structure(
    ctx: &JobContext,
    source: &Path,
    values: &OptionValues,
) -> Result<(pdf_layout::Document, Vec<pdf_layout::PageGeometry>), String> {
    let range = values
        .get("page_range")
        .and_then(omni_core::convert::OptionValue::as_text)
        .unwrap_or_default();
    let (bytes, total) = shown_bytes(source)?;
    let pages = pdf_raster::selected_pages(range, total)?;
    let geometry = geometry::read(ctx, &bytes, &pages)?;
    Ok((pdf_layout::analyze(&geometry)?, geometry))
}

/// The file as a viewer shows it, without hidden layers, and its page count.
fn shown_bytes(source: &Path) -> Result<(Arc<Vec<u8>>, usize), String> {
    let bytes = Arc::new(omni_core::pdf_compress::load_file(source)?);
    // Refuses protected files before anything rewrites them.
    let total = EnginePages(bytes.clone()).page_sizes()?.len();
    let shown = omni_core::pdf_hidden_layers::remove_hidden(&bytes)?;
    Ok((Arc::new(shown), total))
}

/// `<stem><suffix>` beside `source`, never replacing a file.
fn publish(ctx: &JobContext, source: &Path, suffix: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    let mut name = source
        .file_stem()
        .ok_or("Missing file name")?
        .to_os_string();
    name.push(suffix);
    let wanted = source.with_file_name(name);
    let stage = JobStage::beside(&wanted).map_err(|e| e.to_string())?;
    let staged = stage.file("out");
    fs::write(&staged, bytes).map_err(|e| e.to_string())?;
    ctx.publish(&staged, &wanted, Collision::NumberFrom(1))
}

pub(crate) fn job(
    title: String,
    source: PathBuf,
    kind: PdfExportKind,
    values: OptionValues,
) -> Job {
    Job::new(
        JobKind::PdfExport,
        ConcurrencyClass::CpuBounded,
        title,
        vec![source],
        move |ctx, source| run(ctx, source, kind, &values),
    )
}

impl PdfView {
    /// A `Convert From PDF` verb. Unsaved edits are not in the file the job
    /// reads, so they are saved first.
    pub(super) fn convert_from_pdf(
        &mut self,
        command: PdfCommand,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(kind) = PdfConvert::of(command) else {
            return;
        };
        if !self.can_export(cx) {
            return;
        }
        let staged = omni_core::clipboard_import::is_staged(&self.path);
        if staged || self.is_dirty() {
            self.export_message = Some("Save or revert this PDF's edits first".into());
            cx.notify();
            return;
        }
        // Deferred: the sheet reads this view as it opens.
        if let Some(run) = self.shell.workspace_run.clone() {
            w.defer(cx, move |w, cx| run(Command::PdfConvert(kind), w, cx));
        }
    }

    /// The thumbnail selection as a page range; blank when nothing is picked.
    fn selection_range(&self) -> String {
        if self.rail_selection.is_empty() {
            return String::new();
        }
        let pages: Vec<String> = self
            .selected_or_current()
            .iter()
            .map(|page| (page + 1).to_string())
            .collect();
        pages.join(", ")
    }
}

impl Workspace {
    pub(crate) fn open_pdf_convert(
        &mut self,
        kind: PdfConvert,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(crate::tab_view::TabView::Pdf(view)) = self.views.get(&self.state.current())
        else {
            return;
        };
        let range = view.read(cx).selection_range();
        if matches!(kind, PdfConvert::Xlsx | PdfConvert::Csv) {
            let source = view.read(cx).path.clone();
            self.preview_table_count(source, range.clone(), window, cx);
        }
        let (operation, target) = kind.target();
        self.open_convert_sheet(operation, window, cx);
        if self.convert_sheet_mut().is_some() {
            self.preset_convert_sheet(target, ("page_range", range), window, cx);
        }
    }
}

#[cfg(test)]
mod tests;
