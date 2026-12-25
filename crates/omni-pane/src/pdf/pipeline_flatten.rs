//! The PDFium flatten a pipeline's Flatten step runs (#605), over bytes on the
//! shared engine thread.

use super::*;

pub(crate) fn pipeline_flattener() -> omni_core::pipeline::PdfFlattener {
    Arc::new(|bytes, mode| {
        let bytes = bytes.to_vec();
        thumbs::on_engine(move |pdfium| {
            let doc = pdfium
                .load_pdf_from_byte_vec(bytes, None)
                .map_err(format_pdfium_open_error)?;
            // Flattening re-saves decrypted, dropping restrictions.
            if !export::unprotected(&doc) {
                return Err("Protected PDF · it can't be flattened".into());
            }
            flatten::in_worker(pdfium, &doc, mode)
        })
    })
}
