//! Stamping panels (#577): one form per [`Kind`], a live preview that renders
//! the real stamped page, Apply to Document and Export Copy.

mod form;
mod labels;
mod worker;

#[cfg(test)]
mod tests;

pub(super) use worker::Request;

use super::*;
use gpui_component::input::Escape;
use omni_core::pdf_stamp::Rewrite;

pub(super) use form::Kind;
use form::{Form, Values};

#[derive(Clone, PartialEq)]
struct PreviewKey {
    page: u32,
    size: (u32, u32),
    rewrite: Rewrite,
}

pub(super) struct StampPanel {
    pub(super) form: Form,
    error: Option<String>,
    /// Waiting for Apply to Document to reach the worker.
    applying: bool,
    exporting: bool,
    requested: Option<PreviewKey>,
    preview: Option<(u32, Arc<RenderImage>)>,
}

impl PdfView {
    pub(super) fn open_stamp(&mut self, kind: Kind, w: &mut Window, cx: &mut Context<Self>) {
        if self.saving_pdf || self.permission_dialog.is_some() || self.exporting.is_some() {
            return;
        }
        let refusal = self
            .page_edit_blocker()
            .or_else(|| self.redaction_export_blocker())
            .or_else(|| self.doc.is_none().then_some("Wait for the PDF to load"));
        if let Some(reason) = refusal {
            self.export_message = Some(reason.into());
            cx.notify();
            return;
        }
        self.close_search(w, cx);
        self.crop = None;
        self.export_format = None;
        self.export_message = None;
        self.stamp_panel = Some(StampPanel {
            form: Form::new(kind, self, w, cx),
            error: None,
            applying: false,
            exporting: false,
            requested: None,
            preview: None,
        });
        if kind == Kind::Labels {
            self.read_label_rows(w, cx);
        }
        cx.notify();
    }

    /// Fill the label rows from the open document, unsaved edits included.
    fn read_label_rows(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(doc) = &self.doc else {
            return;
        };
        let (reply, rx) = oneshot::channel();
        let sent = doc
            .tx
            .send(WorkerReq::Stamp(Request::ReadLabels {
                doc_id: doc.id,
                reply,
            }))
            .is_ok();
        let generation = self.shell.watch.generation();
        cx.spawn_in(w, async move |weak, cx| {
            let result = if sent {
                rx.await
                    .unwrap_or_else(|_| Err("PDF worker unavailable".into()))
            } else {
                Err("PDF engine unavailable".into())
            };
            let _ = weak.update_in(cx, |this, w, cx| {
                if !this.shell.watch.fresh(generation) {
                    return;
                }
                match result {
                    Ok(ranges) => {
                        let rows = ranges
                            .iter()
                            .map(|range| labels::Row::new(range, w, cx))
                            .collect();
                        if let Some(panel) = &mut this.stamp_panel
                            && panel.form.kind == Kind::Labels
                        {
                            panel.form.rows = Some(rows);
                        }
                        cx.notify();
                    }
                    Err(reason) => this.fail_stamp(reason, cx),
                }
            });
        })
        .detach();
    }

    pub(super) fn close_stamp(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(panel) = self.stamp_panel.take() {
            if let Some((_, image)) = panel.preview {
                cx.drop_image(image, Some(w));
            }
            w.focus(&self.shell.focus);
            cx.notify();
        }
    }

    /// The preview bitmap standing in for `page`, if any.
    pub(super) fn stamp_preview(&self, page: u32) -> Option<Arc<RenderImage>> {
        let (shown, image) = self.stamp_panel.as_ref()?.preview.as_ref()?;
        (*shown == page).then(|| image.clone())
    }

    fn stamp_rewrite(&self, cx: &App) -> Result<Rewrite, String> {
        let panel = self.stamp_panel.as_ref().ok_or("No stamp panel is open")?;
        if panel.form.kind == Kind::Labels {
            let rows = panel.form.rows.as_ref().ok_or("Reading page labels…")?;
            let ranges = rows
                .iter()
                .map(|row| row.read(cx))
                .collect::<Result<Vec<_>, _>>()?;
            omni_core::pdf_stamp::validate(&ranges, self.page_sizes.len())?;
            return Ok(Rewrite::Labels(ranges));
        }
        let values: Values = panel.form.values(cx);
        form::rewrite(panel.form.kind, &values, &form::Context::of(&self.path))
    }

    /// Called on every render: settle a finished apply and bring the
    /// preview up to date with the form and the viewed page.
    pub(super) fn sync_stamp(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = &self.stamp_panel else {
            return;
        };
        if panel.applying {
            if self.page_mutation {
                return;
            }
            match self.edit_status.clone() {
                None => self.close_stamp(w, cx),
                Some(reason) => {
                    if let Some(panel) = &mut self.stamp_panel {
                        panel.applying = false;
                        panel.error = Some(reason);
                        panel.requested = None;
                    }
                }
            }
            return;
        }
        // Labels change no page content.
        if panel.form.kind == Kind::Labels {
            return;
        }
        let page = self.current_page;
        let scale = self.current_effective_scale();
        let Some(&(pw, ph)) = self.page_sizes.get(page as usize) else {
            return;
        };
        let pixels = |v: f64| {
            (v * scale * f64::from(self.backing_scale))
                .round()
                .clamp(1., 4096.) as u32
        };
        let size = (pixels(pw), pixels(ph));
        let rewrite = match self.stamp_rewrite(cx) {
            Ok(rewrite) => rewrite,
            Err(reason) => {
                self.drop_stamp_preview(Some(reason), w, cx);
                return;
            }
        };
        let key = PreviewKey {
            page,
            size,
            rewrite,
        };
        let Some(panel) = &mut self.stamp_panel else {
            return;
        };
        if panel.requested.as_ref() == Some(&key) {
            return;
        }
        panel.requested = Some(key.clone());
        let Some(doc) = &self.doc else {
            return;
        };
        let (reply, rx) = oneshot::channel();
        let sent = doc
            .tx
            .send(WorkerReq::Stamp(Request::Preview {
                doc_id: doc.id,
                page: key.page,
                count: self.page_sizes.len(),
                size: key.size,
                rewrite: key.rewrite.clone(),
                reply,
            }))
            .is_ok();
        let dark = self.dark_appearance;
        cx.spawn_in(w, async move |weak, cx| {
            let result = if sent {
                rx.await
                    .unwrap_or_else(|_| Err("PDF worker unavailable".into()))
            } else {
                Err("PDF engine unavailable".into())
            };
            let _ = weak.update_in(cx, |this, w, cx| {
                if this
                    .stamp_panel
                    .as_ref()
                    .is_none_or(|p| p.requested.as_ref() != Some(&key))
                {
                    return;
                }
                let image = result.and_then(|bitmap| {
                    let mut bgra = bitmap.bgra;
                    if dark {
                        omni_core::pdf_reading::dark_appearance_bgra(&mut bgra);
                    }
                    RgbaImage::from_raw(bitmap.width, bitmap.height, bgra)
                        .map(|buf| Arc::new(RenderImage::new([Frame::new(buf)])))
                        .ok_or_else(|| "Cannot preview this page".to_owned())
                });
                match image {
                    Ok(image) => {
                        if let Some(panel) = &mut this.stamp_panel {
                            panel.error = None;
                            if let Some((_, old)) = panel.preview.replace((key.page, image)) {
                                cx.drop_image(old, Some(w));
                            }
                        }
                        cx.notify();
                    }
                    Err(reason) => this.drop_stamp_preview(Some(reason), w, cx),
                }
            });
        })
        .detach();
    }

    fn drop_stamp_preview(
        &mut self,
        error: Option<String>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = &mut self.stamp_panel else {
            return;
        };
        if panel.error == error && panel.preview.is_none() {
            return;
        }
        panel.error = error;
        if let Some((_, image)) = panel.preview.take() {
            cx.drop_image(image, Some(w));
        }
        cx.notify();
    }

    fn fail_stamp(&mut self, reason: String, cx: &mut Context<Self>) {
        if let Some(panel) = &mut self.stamp_panel {
            panel.error = Some(reason);
            cx.notify();
        }
    }

    /// Stamp the open document as one undoable edit; ⌘S writes it.
    pub(super) fn apply_stamp(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.page_mutation || self.saving_pdf {
            return self.fail_stamp("Page edit in progress".into(), cx);
        }
        if self.form_busy() || self.form_draft || self.shape_text_draft {
            return self.fail_stamp("Finish the pending form or text edit first".into(), cx);
        }
        let indices = self.stamp_rewrite(cx).and_then(|rewrite| {
            let pages = rewrite.pages(self.session.page_count())?;
            Ok((rewrite, pages))
        });
        let (rewrite, indices) = match indices {
            Ok(found) => found,
            Err(reason) => return self.fail_stamp(reason, cx),
        };
        self.edit_status = None;
        self.apply_page_op(
            omni_core::pdf_edit::PdfEditOp::Stamp { indices },
            PageMutation::Stamp(Box::new(rewrite)),
            false,
            w,
            cx,
        );
        if let Some(panel) = &mut self.stamp_panel {
            panel.applying = true;
        }
    }

    /// Write a never-overwrite sibling; the document stays as it is.
    pub(super) fn export_stamp(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.page_mutation || self.stamp_panel.as_ref().is_none_or(|p| p.exporting) {
            return;
        }
        if self.form_busy() || self.form_draft || self.shape_text_draft {
            return self.fail_stamp("Finish the pending form or text edit first".into(), cx);
        }
        let rewrite = match self.stamp_rewrite(cx) {
            Ok(rewrite) => rewrite,
            Err(reason) => return self.fail_stamp(reason, cx),
        };
        let Some(doc) = &self.doc else {
            return;
        };
        let (reply, rx) = oneshot::channel();
        if doc
            .tx
            .send(WorkerReq::Stamp(Request::Copy {
                doc_id: doc.id,
                source: self.path.clone(),
                rewrite,
                reply,
            }))
            .is_err()
        {
            return self.fail_stamp("PDF worker unavailable".into(), cx);
        }
        if let Some(panel) = &mut self.stamp_panel {
            panel.exporting = true;
        }
        let generation = self.shell.watch.generation();
        cx.spawn_in(w, async move |weak, cx| {
            let result = rx
                .await
                .unwrap_or_else(|_| Err("PDF worker unavailable".into()));
            let result = crate::import_copy::place_copy(result, cx).await;
            let _ = weak.update_in(cx, |this, w, cx| {
                if !this.shell.watch.fresh(generation) {
                    return;
                }
                match result {
                    Ok(path) => {
                        this.close_stamp(w, cx);
                        this.export_message = Some(format!("Saved copy · {}", name(&path)));
                    }
                    Err(reason) => {
                        if let Some(panel) = &mut this.stamp_panel {
                            panel.exporting = false;
                        }
                        this.fail_stamp(reason, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn render_stamp_panel(
        &self,
        panel: &StampPanel,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let busy = panel.applying || panel.exporting;
        div()
            .id("pdf-stamp")
            .max_h(gpui::relative(0.5))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .bg(cx.theme().popover)
            .text_size(px(13.))
            .on_action(cx.listener(|this, _: &Escape, w, cx| this.close_stamp(w, cx)))
            .child(
                div()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(panel.form.kind.title()),
            )
            .child(panel.form.render(cx))
            .when_some(panel.error.clone(), |el, reason| {
                el.child(div().text_color(cx.theme().danger).child(reason))
            })
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        Button::new("pdf-stamp-apply")
                            .small()
                            .primary()
                            .disabled(busy)
                            .label("Apply to Document")
                            .on_click(cx.listener(|this, _, w, cx| this.apply_stamp(w, cx))),
                    )
                    .child(
                        Button::new("pdf-stamp-export")
                            .small()
                            .disabled(busy)
                            .label("Export Copy")
                            .on_click(cx.listener(|this, _, w, cx| this.export_stamp(w, cx))),
                    )
                    .child(
                        Button::new("pdf-stamp-cancel")
                            .small()
                            .disabled(busy)
                            .label("Cancel")
                            .on_click(cx.listener(|this, _, w, cx| this.close_stamp(w, cx))),
                    ),
            )
            .into_any_element()
    }
}
