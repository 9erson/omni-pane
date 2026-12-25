//! The PDFium flatten a pipeline's Flatten step runs (#605), over bytes on the
//! shared engine thread.

use super::*;

pub(crate) fn pipeline_flattener() -> omni_core::pipeline::PdfFlattener {
    Arc::new(|bytes, mode| {
        let worker = ensure_engine()?;
        let (reply, answer) = mpsc::channel();
        let bytes = bytes.to_vec();
        worker
            .tx
            .send(WorkerReq::OnEngine(Box::new(move |pdfium| {
                let flat = pdfium
                    .load_pdf_from_byte_vec(bytes, None)
                    .map_err(format_pdfium_open_error)
                    .and_then(|doc| {
                        // Flattening re-saves decrypted, dropping restrictions.
                        if !export::unprotected(&doc) {
                            return Err("Protected PDF · it can't be flattened".into());
                        }
                        flatten::in_worker(pdfium, &doc, mode)
                    });
                let _ = reply.send(flat);
            })))
            .map_err(|_| "PDF worker unavailable".to_owned())?;
        answer
            .recv()
            .map_err(|_| "PDF worker unavailable".to_owned())?
    })
}
