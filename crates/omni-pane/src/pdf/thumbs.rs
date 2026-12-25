//! PDF pages for thumbnails and contact sheets (#643), drawn on the pdfium
//! worker thread and waited for on the job's own thread.

use std::path::Path;

use super::*;
use omni_core::thumbnail::PdfPages;

struct WorkerPages;

pub(super) fn on_engine<T: Send + 'static>(
    body: impl FnOnce(&Pdfium) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let gone = || "the PDF engine is unavailable".to_owned();
    let (reply, rx) = mpsc::channel();
    ensure_engine()?
        .tx
        .send(WorkerReq::OnEngine(Box::new(move |pdfium| {
            let _ = reply.send(body(pdfium));
        })))
        .map_err(|_| gone())?;
    rx.recv().map_err(|_| gone())?
}

impl PdfPages for WorkerPages {
    fn page_count(&self, path: &Path) -> Result<u32, String> {
        let path = path.to_path_buf();
        on_engine(move |pdfium| {
            let doc = pdfium
                .load_pdf_from_file(&path, None)
                .map_err(format_pdfium_open_error)?;
            Ok(u32::from(doc.pages().len()))
        })
    }

    fn render(&self, path: &Path, page: u32, longest_px: u32) -> Result<image::RgbaImage, String> {
        let path = path.to_path_buf();
        on_engine(move |pdfium| {
            let doc = pdfium
                .load_pdf_from_file(&path, None)
                .map_err(format_pdfium_open_error)?;
            let unreadable = || format!("Unable to render page {}", page + 1);
            let page = u16::try_from(page)
                .ok()
                .and_then(|index| doc.pages().get(index).ok())
                .ok_or_else(unreadable)?;
            let (w, h) = (
                f64::from(page.width().value),
                f64::from(page.height().value),
            );
            let scale = f64::from(longest_px) / w.max(h).max(1.0);
            let side = |v: f64| (v * scale).round().max(1.0) as i32;
            let bitmap = page
                .render_with_config(&PdfRenderConfig::new().set_fixed_size(side(w), side(h)))
                .map_err(|_| unreadable())?;
            Ok(bitmap.as_image().into_rgba8())
        })
    }
}

/// Let `omni_core::thumbnail` jobs draw PDF pages.
pub(crate) fn register_thumbnail_pages() {
    omni_core::thumbnail::set_pdf_pages(&WorkerPages);
}
