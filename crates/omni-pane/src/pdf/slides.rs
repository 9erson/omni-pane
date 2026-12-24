//! PDF slides for the full-screen Slideshow (#462): one raster per page at
//! presentation quality through the existing pdfium worker request. The
//! worker stays on its own thread; no second engine is ever bound.

use super::PdfView;

impl PdfView {
    /// The page count once the document is open; `None` while unprobed.
    pub(crate) fn page_total(&self) -> Option<u32> {
        self.probed
            .then_some(self.page_sizes.len() as u32)
            .filter(|count| *count > 0)
    }

    /// The load error once probing has finished, if opening the PDF failed.
    pub(crate) fn slide_error(&self) -> Option<&str> {
        self.probed.then_some(self.error.as_deref()).flatten()
    }

    /// A presentation-quality raster of `page`, answered on the pdfium
    /// worker thread, plus the page's size in points. Sized to fill a
    /// typical full-screen slide without hitting the raster budget cap.
    pub(crate) fn spawn_slide_raster(
        &self,
        page: u32,
    ) -> Option<(
        futures::channel::oneshot::Receiver<Result<super::RasterBitmap, String>>,
        (f64, f64),
    )> {
        let &(page_w, page_h) = self.page_sizes.get(page as usize)?;
        let display_scale = (2400.0 / page_w.max(page_h)).max(1.0);
        let (rx, _natural) = self.spawn_page_raster_reply(page, display_scale)?;
        Some((rx, (page_w, page_h)))
    }
}
