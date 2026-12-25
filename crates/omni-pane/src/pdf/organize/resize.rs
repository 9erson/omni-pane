//! Normalize Page Sizes and Auto-Crop Whitespace Margins (#597): both are one
//! undoable edit of the open document.

use super::*;
use omni_core::pdf_autocrop::{crop_around, ink_bounds, parse_padding};
use omni_core::pdf_edit::PdfEditOp;
use omni_core::pdf_normalize::{PAGE_SIZES, PageSize};

pub(in super::super) enum Resize {
    Normalize(PageSize),
    AutoCrop(Entity<InputState>),
}

pub(in super::super) struct ResizePanel {
    pub(super) kind: Resize,
    /// Only the pages selected in the Thumbnail rail (or the viewed one).
    pub(super) selected_only: bool,
    error: Option<String>,
}

/// Longest side of the raster the ink is measured on.
const MEASURE_PX: f64 = 1600.;

/// Worker half of Auto-Crop: the crop box of every page that has ink.
pub(in super::super) fn measure(
    doc: &PdfDocument<'_>,
    indices: &[usize],
    padding: f64,
) -> Result<Vec<(usize, CropBox)>, String> {
    let mut boxes = Vec::new();
    for &index in indices {
        let unreadable = || format!("Cannot measure page {}", index + 1);
        let page_index = u16::try_from(index).map_err(|_| unreadable())?;
        let page = doc.pages().get(page_index).map_err(|_| unreadable())?;
        let bounds = page.boundaries();
        let media = bounds
            .media()
            .ok()
            .and_then(|m| CropBox::new(box_points(&m.bounds)))
            .ok_or_else(unreadable)?;
        let visible = bounds
            .crop()
            .ok()
            .and_then(|c| CropBox::new(box_points(&c.bounds)))
            .and_then(|c| c.clipped(media))
            .unwrap_or(media);
        let quarters = rotation_quarters(page.rotation().map_err(|_| unreadable())?);
        let (w, h) = (
            f64::from(page.width().value),
            f64::from(page.height().value),
        );
        let scale = MEASURE_PX / w.max(h).max(1.);
        let side = |v: f64| (v * scale).round().max(1.) as u32;
        let raster = raster_page_in_worker(doc, u32::from(page_index), side(w), side(h))?;
        if let Some(ink) = ink_bounds(&raster.bgra, raster.width as usize, raster.height as usize) {
            boxes.push((index, crop_around(ink, visible, quarters as u8, padding)));
        }
    }
    Ok(boxes)
}

impl PdfView {
    pub(in super::super) fn open_resize(
        &mut self,
        auto_crop: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let blocker = self
            .page_edit_blocker()
            .or_else(|| self.redaction_export_blocker())
            .or_else(|| self.doc.is_none().then_some("Wait for the PDF to load"));
        let selected_only = !self.rail_selection.selected().is_empty();
        self.show_organize(
            blocker,
            move |w, cx| {
                let kind = match auto_crop {
                    true => {
                        Resize::AutoCrop(cx.new(|cx| InputState::new(w, cx).default_value("6 pt")))
                    }
                    false => Resize::Normalize(PageSize::MatchFirst),
                };
                Organize::Resize(ResizePanel {
                    kind,
                    selected_only,
                    error: None,
                })
            },
            w,
            cx,
        );
    }

    pub(super) fn submit_resize(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.page_mutation || self.is_saving() {
            return;
        }
        let selected = self.selected_or_current();
        let total = self.session.page_count();
        let Some(Organize::Resize(panel)) = &mut self.organize else {
            return;
        };
        let indices: Vec<usize> = match panel.selected_only {
            true => selected,
            false => (0..total).collect(),
        };
        match &panel.kind {
            &Resize::Normalize(size) => {
                self.close_organize(w, cx);
                self.apply_page_op(
                    PdfEditOp::NormalizePageSizes {
                        indices: indices.clone(),
                    },
                    PageMutation::Normalize { indices, size },
                    true,
                    w,
                    cx,
                );
            }
            Resize::AutoCrop(padding) => match parse_padding(&padding.read(cx).value()) {
                Ok(padding) => {
                    self.close_organize(w, cx);
                    self.auto_crop(indices, padding, w, cx);
                }
                Err(reason) => {
                    panel.error = Some(reason);
                    cx.notify();
                }
            },
        }
    }

    /// Measure on the worker, then crop as one edit. Page edits wait meanwhile.
    fn auto_crop(
        &mut self,
        indices: Vec<usize>,
        padding: f64,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(doc) = &self.doc else {
            return;
        };
        let (reply, rx) = oneshot::channel();
        let sent = doc
            .worker
            .tx
            .send(WorkerReq::MeasureInk {
                doc_id: doc.id,
                indices,
                padding,
                reply,
            })
            .is_ok();
        self.page_mutation = true;
        self.edit_status = None;
        self.export_message = Some("Measuring margins…".into());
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
                this.page_mutation = false;
                this.export_message = None;
                match result {
                    Ok(boxes) if boxes.is_empty() => {
                        this.export_message = Some("Blank pages · nothing to crop".into());
                    }
                    Ok(boxes) => this.apply_page_op(
                        PdfEditOp::AutoCropMargins {
                            boxes: boxes.clone(),
                        },
                        PageMutation::AutoCrop { boxes },
                        true,
                        w,
                        cx,
                    ),
                    Err(reason) => this.export_message = Some(reason),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn edit_resize(&mut self, edit: impl FnOnce(&mut ResizePanel)) {
        if let Some(Organize::Resize(panel)) = &mut self.organize {
            edit(panel);
            panel.error = None;
        }
    }

    pub(super) fn resize_body(&self, panel: &ResizePanel, cx: &mut Context<Self>) -> AnyElement {
        let mut body = div().flex().flex_col().gap_2();
        body = match &panel.kind {
            Resize::Normalize(current) => {
                let mut sizes = row();
                for (i, (size, label)) in PAGE_SIZES.into_iter().enumerate() {
                    sizes = sizes.child(chip(
                        ("pdf-normalize-size", i),
                        label,
                        *current == size,
                        move |this, _| this.edit_resize(|p| p.kind = Resize::Normalize(size)),
                        cx,
                    ));
                }
                body.child(heading("Normalize Page Sizes"))
                    .child(sizes)
                    .child(gpui::text!("Pages are scaled proportionally and centered. A4 and Letter keep each page's orientation."))
            }
            Resize::AutoCrop(padding) => body
                .child(heading("Auto-Crop Whitespace Margins"))
                .child(gpui::text!("Padding to keep around the ink (pt or mm)"))
                .child(Input::new(padding).aria_label("Padding").small()),
        };
        body.child(
            row()
                .child(chip(
                    "pdf-resize-selected",
                    "Selected Pages",
                    panel.selected_only,
                    |this, _| this.edit_resize(|p| p.selected_only = true),
                    cx,
                ))
                .child(chip(
                    "pdf-resize-all",
                    "All Pages",
                    !panel.selected_only,
                    |this, _| this.edit_resize(|p| p.selected_only = false),
                    cx,
                )),
        )
        .when_some(panel.error.clone(), |el, reason| {
            el.child(failure(reason, cx))
        })
        .child(
            row()
                .child(
                    crate::ui::labeled_button("pdf-resize-run", gpui_component::Size::Small)
                        .primary()
                        .label("Apply")
                        .on_press(cx.listener(|this, _, w, cx| this.submit_resize(w, cx))),
                )
                .child(
                    crate::ui::labeled_button("pdf-resize-cancel", gpui_component::Size::Small)
                        .label("Cancel")
                        .on_press(cx.listener(|this, _, w, cx| this.close_organize(w, cx))),
                ),
        )
        .into_any_element()
    }
}
