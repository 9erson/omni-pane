//! `Convert From PDF` (#581): the commands open the conversion sheet with a
//! target chosen; its jobs read the saved file and draw on the pdfium thread.

use std::sync::Arc;

use super::*;
use omni_core::convert::{FormatId, OperationKind, OptionValues, PdfExportKind};
use omni_core::jobs::{ConcurrencyClass, Job, JobContext, JobKind};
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
}

impl PdfConvert {
    fn of(command: PdfCommand) -> Option<Self> {
        Some(match command {
            PdfCommand::ExportPng => Self::Png,
            PdfCommand::ExportJpeg => Self::Jpeg,
            PdfCommand::ExportWebp => Self::WebP,
            PdfCommand::ExportTiff => Self::Tiff,
            PdfCommand::ExtractEmbeddedImages => Self::Images,
            _ => return None,
        })
    }

    fn target(self) -> (OperationKind, FormatId) {
        use OperationKind::{Convert, ExtractImages};
        match self {
            Self::Png => (Convert, FormatId::Png),
            Self::Jpeg => (Convert, FormatId::Jpeg),
            Self::WebP => (Convert, FormatId::WebP),
            Self::Tiff => (Convert, FormatId::Tiff),
            Self::Images => (ExtractImages, FormatId::Png),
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
    }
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
        let (operation, target) = kind.target();
        self.open_convert_sheet(operation, window, cx);
        if self.convert_sheet_mut().is_some() {
            self.preset_convert_sheet(target, ("page_range", range), window, cx);
        }
    }
}

#[cfg(test)]
mod tests;
