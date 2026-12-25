//! The PDF tab's Inspector additions (#463): encryption and permission
//! rows, the Keywords draft with its saves, and the footer selection readout.
//! Keyword writes go through lopdf to a new sibling or the conflict-checked
//! save flow, never through the live PDFium document.

use super::*;
use crate::media_inspector::{InspectorMedia, KeywordHost, KeywordState, publish_sibling};
use crate::save_flow::{SaveFailure, SavePlan};
use crate::viewer_commands::PdfCommand;
use omni_core::{pdf_keywords, pdf_permissions};

/// Largest PDF read for security and keyword rows.
const INSPECT_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Default)]
pub(super) struct Inspect {
    pub(super) keywords: KeywordState,
    security: Vec<(String, String)>,
    /// Digital signatures and their offline verification (#598).
    signatures: Vec<(String, String)>,
    /// Unprotected and readable, so keywords can be rewritten.
    editable: bool,
}

impl KeywordHost for PdfView {
    fn keyword_state(&mut self) -> &mut KeywordState {
        &mut self.inspect.keywords
    }
}

pub(super) fn inspector_media(
    view: &Entity<PdfView>,
    window: &mut Window,
    cx: &mut gpui::App,
) -> Option<InspectorMedia> {
    let pdf = view.read(cx);
    if !pdf.inspect.editable {
        return None;
    }
    let mut actions = Vec::new();
    if pdf.inspect.keywords.draft.is_dirty() {
        use crate::viewer_commands::ViewerCommand;
        let command = |c| crate::commands::Command::Viewer(ViewerCommand::Pdf(c));
        actions.push(("Save", command(PdfCommand::SaveDocument)));
        actions.push(("Save Copy", command(PdfCommand::SaveCopy)));
    }
    Some(InspectorMedia {
        keywords: Some(crate::media_inspector::keyword_list(view, window, cx)),
        parts: Vec::new(),
        actions,
    })
}

impl PdfView {
    /// Forget what the file said about itself. An unsaved keyword draft is
    /// the person's and survives a re-read.
    pub(super) fn reset_inspector(&mut self) {
        self.inspect.security.clear();
        self.inspect.signatures.clear();
        self.inspect.editable = false;
        let draft = &mut self.inspect.keywords.draft;
        if !draft.is_dirty() {
            draft.load(Vec::new());
        }
    }

    /// Read the security dictionary and keywords off the main thread.
    pub(super) fn load_inspector_metadata(&mut self, cx: &mut Context<Self>) {
        let path = self.path.clone();
        let generation = self.shell.watch.generation();
        let work = cx.background_executor().spawn(async move {
            let small = fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() <= INSPECT_BYTES);
            let bytes = small.then(|| fs::read(&path).ok()).flatten()?;
            let security = pdf_permissions::security_rows(&bytes);
            let open = security.first().is_some_and(|(_, level)| level == "None");
            let keywords = pdf_keywords::read_keywords(&bytes);
            let signatures =
                omni_core::pdf_signing::signature_rows(&bytes, std::time::SystemTime::now());
            Some((security, open, keywords, signatures))
        });
        cx.spawn(async move |weak, cx| {
            let Some((security, open, keywords, signatures)) = work.await else {
                return;
            };
            let _ = weak.update(cx, |this, cx| {
                if this.shell.watch.fresh(generation) {
                    this.inspect.security = security;
                    this.inspect.signatures = signatures;
                    this.inspect.editable = open;
                    this.inspect.keywords.draft.load(keywords);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn security_rows(&self) -> Vec<(String, String)> {
        if self.inspect.security.is_empty() {
            return Vec::new();
        }
        let mut rows = vec![("PDF Security".into(), String::new())];
        rows.extend(self.inspect.security.iter().cloned());
        let words = self.inspect.keywords.draft.list();
        if !self.inspect.editable && !words.is_empty() {
            rows.push(("Keywords".into(), words.join(", ")));
        }
        if !self.inspect.signatures.is_empty() {
            rows.push(("Signatures".into(), String::new()));
            rows.extend(self.inspect.signatures.iter().cloned());
        }
        rows
    }

    /// The live crop box or text selection, for the footer.
    pub(super) fn selection_readout(&self) -> Option<String> {
        self.metadata()
            .into_iter()
            .find(|(key, _)| key == "Selection" || (key == "Crop Box" && self.crop.is_some()))
            .map(|(key, value)| format!("{key} {value}"))
    }

    pub(super) fn keywords_dirty(&self) -> bool {
        self.inspect.keywords.draft.is_dirty()
    }

    /// Save with a changed keyword list: page edits first, when there are
    /// any, then the keywords onto the saved file.
    pub(super) fn save_with_keywords(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), String>> {
        if !self.session.is_dirty() {
            return self.save_keywords(cx);
        }
        let pages = self.save_page_edits(cx);
        cx.spawn(async move |weak, cx| {
            pages.await?;
            weak.update(cx, |this, cx| this.save_keywords(cx))
                .map_err(|e| e.to_string())?
                .await
        })
    }

    fn save_keywords(&mut self, cx: &mut Context<Self>) -> Task<Result<(), String>> {
        let path = self.path.clone();
        let words = self.inspect.keywords.draft.list().to_vec();
        if super::read_only_source(&path) {
            return self.refuse_keywords(
                "Illustrator files and localized bundles are read only · export a PDF copy instead",
                cx,
            );
        }
        if fs::metadata(&path).is_ok_and(|m| m.permissions().readonly()) {
            return self.refuse_keywords("Read-only PDF · save a copy instead", cx);
        }
        if self.is_saving() {
            return self.refuse_keywords("PDF save already in progress", cx);
        }
        let expected = self.info.stamp;
        let plan = SavePlan::new(
            "Saving keywords…".into(),
            "The PDF tab moved while saving".into(),
            "The PDF tab closed while saving".into(),
        );
        let written = words.clone();
        self.shell.run_save(
            cx,
            |this| &mut this.shell,
            Some(expected),
            plan,
            move || {
                let bytes = fs::read(&path).map_err(SaveFailure::io)?;
                if pdf_keywords::is_signed(&bytes) {
                    return Err(SaveFailure::failed(
                        "Signed PDF · save a copy so the signature stays valid",
                    ));
                }
                pdf_keywords::write_keywords(&bytes, &words).map_err(SaveFailure::failed)
            },
            move |this, cx, result| match result {
                Ok(outcome) => {
                    this.inspect.keywords.draft.mark_saved(&written);
                    this.info.stamp = outcome.stamp;
                    this.edit_status = Some("Keywords saved".into());
                    this.reload_after_keywords(cx);
                    Ok(())
                }
                Err(failure) => {
                    let message = failure.message();
                    this.edit_status = Some(format!("Save failed · {message}"));
                    Err(message)
                }
            },
        )
    }

    /// PDFium still holds the old bytes; a later page save must start from
    /// the new ones.
    fn reload_after_keywords(&mut self, cx: &mut Context<Self>) {
        let Some(window) = self.inspect.keywords.window else {
            return;
        };
        cx.spawn(async move |weak, cx| {
            let _ = window.update(cx, |_, window, cx| {
                let _ = weak.update(cx, |this, cx| this.reload(window, cx));
            });
        })
        .detach();
    }

    fn refuse_keywords(
        &mut self,
        reason: &str,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), String>> {
        self.edit_status = Some(reason.to_owned());
        cx.notify();
        Task::ready(Err(reason.to_owned()))
    }

    /// Save Copy with a changed keyword list.
    pub(super) fn save_keywords_copy(&mut self, cx: &mut Context<Self>) {
        if self.session.is_dirty() {
            self.refuse_keywords("Save page edits before copying keywords", cx)
                .detach();
            return;
        }
        let path = self.path.clone();
        let words = self.inspect.keywords.draft.list().to_vec();
        let work = cx.background_executor().spawn(async move {
            let bytes = fs::read(&path).map_err(|e| e.to_string())?;
            let bytes = pdf_keywords::write_keywords(&bytes, &words)?;
            publish_sibling(&path, "keywords", &bytes)
        });
        cx.spawn(async move |weak, cx| {
            let result = crate::import_copy::place_copy(work.await, cx).await;
            let _ = weak.update(cx, |this, cx| {
                this.edit_status = Some(match result {
                    Ok(copy) => format!("Saved copy · {}", name(&copy)),
                    Err(reason) => format!("Copy failed · {reason}"),
                });
                cx.notify();
            });
        })
        .detach();
    }
}
