//! Flatten PDF Copy (#442, #590): PDFium's `FPDFPage_Flatten` bakes every
//! annotation and form widget into page content on a staged copy. The live
//! document and the original file are never touched.
use super::*;
use omni_core::pdf_flatten::{FlattenMode, finish, prepare};

const FAILED: &str = "Cannot write the flattened copy";

pub(super) fn in_worker(
    pdfium: &Pdfium,
    doc: &PdfDocument<'_>,
    mode: FlattenMode,
) -> Result<Vec<u8>, String> {
    let fail = |_| FAILED.to_owned();
    let mut bytes = doc.save_to_bytes().map_err(fail)?;
    // Filled forms (#446) bake through each widget's appearance.
    if doc.form().is_some() {
        bytes = omni_core::pdf_form_write::ensure_appearances(&bytes)?;
    }
    let pages = doc.pages().len();
    let staged = pdfium
        .load_pdf_from_byte_vec(prepare(&bytes, mode)?, None)
        .map_err(fail)?;
    for index in 0..pages {
        let mut page = staged.pages().get(index).map_err(fail)?;
        // Rendering with annotations makes PDFium build any appearance a
        // markup annotation was saved without.
        page.render_with_config(
            &PdfRenderConfig::new()
                .set_target_width(64)
                .render_annotations(true),
        )
        .map_err(fail)?;
        page.flatten().map_err(fail)?;
    }
    let flat = finish(&staged.save_to_bytes().map_err(fail)?)?;
    verify(pdfium, &flat, pages)?;
    Ok(flat)
}

/// The copy is published only if PDFium finds nothing left to edit.
fn verify(pdfium: &Pdfium, flat: &[u8], pages: u16) -> Result<(), String> {
    let reopened = pdfium
        .load_pdf_from_byte_slice(flat, None)
        .map_err(|_| FAILED.to_owned())?;
    if reopened.pages().len() != pages
        || reopened.pages().iter().any(|p| !p.annotations().is_empty())
    {
        return Err("Annotations or form fields survived flattening".into());
    }
    Ok(())
}

impl PdfView {
    /// Why a flattened copy can't be written right now.
    fn flatten_blocker(&self) -> Option<&'static str> {
        // A flattened delivery must keep the redaction guarantee: baking
        // would ship a black box over intact text.
        if self.session.is_dirty() && !self.pending_redactions().is_empty() {
            Some("Apply or remove the pending redactions before saving a flattened copy")
        } else if self.doc.is_none() {
            Some("Open a readable PDF before saving a copy")
        } else if self.info.protected {
            Some("Locked PDF · saving a copy of a protected document is disabled")
        } else if self.page_mutation {
            Some("Page edit in progress")
        } else {
            None
        }
    }

    pub(super) fn flatten_copy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(reason) = self.flatten_blocker() {
            self.edit_status = Some(reason.into());
            cx.notify();
            return;
        }
        let answer = window.prompt(
            PromptLevel::Info,
            "Flatten PDF Copy",
            Some(
                "Annotations and form fields become fixed page content in a new file. \
                 Display keeps what is shown on screen; Print keeps what would be printed.",
            ),
            &["Display", "Print", "Cancel"],
            cx,
        );
        cx.spawn(async move |weak, cx| {
            let mode = match answer.await {
                Ok(0) => FlattenMode::Display,
                Ok(1) => FlattenMode::Print,
                _ => return,
            };
            let _ = weak.update(cx, |this, cx| this.write_flattened_copy(mode, cx));
        })
        .detach();
    }

    fn write_flattened_copy(&mut self, mode: FlattenMode, cx: &mut Context<Self>) {
        // The document may have changed while the prompt was up.
        if let Some(reason) = self.flatten_blocker() {
            self.edit_status = Some(reason.into());
            cx.notify();
            return;
        }
        let Some(doc) = self.doc.as_ref() else {
            return;
        };
        let (tx, rx) = oneshot::channel();
        let sent = doc
            .worker
            .tx
            .send(WorkerReq::SaveFlattenedCopy {
                doc_id: doc.id,
                source: self.path.clone(),
                mode,
                reply: tx,
            })
            .is_ok();
        self.edit_status = Some("Saving flattened copy…".to_owned());
        let generation = self.shell.watch.generation();
        cx.spawn(async move |weak, cx| {
            let result = if sent {
                rx.await
                    .unwrap_or_else(|_| Err("PDF worker unavailable".into()))
            } else {
                Err("PDF engine unavailable".into())
            };
            let result = crate::import_copy::place_copy(result, cx).await;
            let _ = weak.update(cx, |this, cx| {
                if !this.shell.watch.fresh(generation) {
                    return;
                }
                this.edit_status = Some(match result {
                    Ok(path) => format!("Saved flattened copy · {}", name(&path)),
                    Err(reason) => format!("Flattened copy failed · {reason}"),
                });
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

#[cfg(test)]
#[path = "flatten_tests.rs"]
mod tests;
