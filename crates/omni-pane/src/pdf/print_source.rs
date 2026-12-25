//! What Print hands to PDFKit (#459). An untouched, unlocked file prints
//! from disk. Anything else goes through the pdfium worker, which holds the
//! unsaved edits and the unlocked pages; the password itself is not kept.

use super::*;
use crate::print::PdfSource;

impl PdfView {
    pub(crate) fn print_source(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Task<Result<PdfSource, String>> {
        // An open or queued form field reaches the document first.
        if self.form_busy() {
            let source = self.after_form_writes(cx, |this, _, cx| this.print_source(cx));
            return cx.spawn(async move |_, _| source.await?.await);
        }
        let Some(doc) = self.doc.as_ref() else {
            let reason = self.error.as_deref().unwrap_or("the PDF is still loading");
            return Task::ready(Err(reason.to_owned()));
        };
        if self.page_mutation {
            return Task::ready(Err("wait for the page edit to finish".to_owned()));
        }
        if !self.session.is_dirty() && !self.info.protected {
            return Task::ready(Ok(PdfSource::File(self.path.clone())));
        }
        let (doc_id, tx) = (doc.id, doc.worker.tx.clone());
        let locked = self.info.protected.then(|| self.path.clone());
        cx.background_executor().spawn(async move {
            if let Some(path) = locked {
                let bytes = fs::read(&path).map_err(|e| e.to_string())?;
                if !omni_core::pdf_permissions::allows_printing(&bytes) {
                    return Err("this PDF does not allow printing".to_owned());
                }
            }
            let gone = "the PDF engine is unavailable";
            let (reply, rx) = oneshot::channel();
            tx.send(WorkerReq::PrintBytes { doc_id, reply })
                .map_err(|_| gone)?;
            rx.await
                .unwrap_or_else(|_| Err(gone.to_owned()))
                .map(PdfSource::Bytes)
        })
    }
}

/// The live document as an unprotected PDF. pdfium keeps a locked file's
/// security when it saves, so those pages are copied into a new document,
/// in memory only. The caller has checked that the file allows printing.
pub(super) fn print_bytes(pdfium: &Pdfium, doc: &PdfDocument<'_>) -> Result<Vec<u8>, String> {
    let failed = |_| "the PDF could not be prepared".to_owned();
    if export::unprotected(doc) {
        return doc.save_to_bytes().map_err(failed);
    }
    let mut copy = pdfium.create_new_pdf().map_err(failed)?;
    copy.pages_mut().append(doc).map_err(failed)?;
    copy.save_to_bytes().map_err(failed)
}
