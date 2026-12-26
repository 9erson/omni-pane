//! PDF pages for thumbnails and contact sheets (#643), drawn on the pdfium
//! worker thread and waited for on the job's own thread. The worker keeps the
//! job's document open across calls, so a rail of many pages reads the file
//! once, not once per page.

use std::path::Path;

use super::*;
use omni_core::thumbnail::PdfPages;

struct WorkerPages;

/// Run one engine-thread closure for callers outside the thumbnails job:
/// conversion routes and repair still work against raw pdfium.
pub(super) fn on_engine<T: Send + 'static>(
    body: impl FnOnce(&Pdfium) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    smol::block_on(ensure_engine()?.on_engine(body))
}

impl PdfPages for WorkerPages {
    fn page_count(&self, path: &Path) -> Result<u32, String> {
        let reply = ensure_engine()?.thumb_pages(path.to_path_buf());
        smol::block_on(reply)
    }

    fn render(&self, path: &Path, page: u32, longest_px: u32) -> Result<image::RgbaImage, String> {
        let reply = ensure_engine()?.thumb_render(path.to_path_buf(), page, longest_px);
        smol::block_on(reply)
    }
}

/// Let `omni_core::thumbnail` jobs draw PDF pages.
pub(crate) fn register_thumbnail_pages() {
    omni_core::thumbnail::set_pdf_pages(&WorkerPages);
}
