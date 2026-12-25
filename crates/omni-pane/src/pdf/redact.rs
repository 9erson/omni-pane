//! Permanent redaction (#445): the worker-side scrub that removes every
//! page object and annotation a marked region touches, the confirmed-save pipeline
//! that makes the removal permanent, and the viewer-side redact tool that
//! marks regions by dragging.
//!
//! The guarantee, and what makes it honest: a pending mark is a preview —
//! an opaque box baked over intact text, removable like any other markup.
//! Only the confirmed save runs [`apply_redaction_scrub`], which strips
//! the covered text/image objects from a staged copy before the bytes
//! reach disk, then re-verifies the scrub before anything swaps. Text and
//! drawings are removed whole; a partly covered image keeps the pixels
//! outside the region; document-level text is stripped. Text
//! extraction, search and byte inspection of the saved file therefore
//! find nothing under a redacted region — there is nothing left to find,
//! not a black rectangle hiding it.
//!
//! The scrub shares the pdfium quirks the shapes module documents: the
//! page runs with `Manual` content regeneration while it is mutated (one
//! explicit regeneration at the end), and removed objects are deliberately
//! leaked — pdfium detaches them and the document frees them on close.

use super::*;
use crate::surface_a11y::OnTick as _;
use omni_core::pdf_edit::PdfEditOp;
use omni_core::pdf_markup::{ShapeDraft, ShapeGeometry, ShapeKind};
use omni_core::pdf_redact::{DecodedImage, PageScrub, RedactionMark};

/// How far (in PDF points) a mark's kill zone grows past its rectangle for
/// text and drawings, so a glyph edge a hair outside still dies. Kept under
/// the gap between lines at ordinary spacing, so redacting one line leaves
/// its neighbors.
const SCRUB_PAD_POINTS: f64 = 1.0;

/// The fill every baked redaction box uses: flat opaque black.
pub(super) fn redaction_fill() -> PdfColor {
    PdfColor::new(0, 0, 0, 255)
}

// --- Worker side: the scrub ---

/// The bounding box `(l, b, r, t)` of a page object's quad, in PDF points.
fn object_bbox(quad: &PdfQuadPoints) -> (f64, f64, f64, f64) {
    (
        f64::from(quad.left().value),
        f64::from(quad.bottom().value),
        f64::from(quad.right().value),
        f64::from(quad.top().value),
    )
}

/// The indices of the page objects (of every kind) intersecting any
/// redaction region. The last `keep` objects are the marks' own boxes and
/// are never candidates. An object whose bounds cannot be read fails the
/// redaction: it could be covering anything.
fn intersecting_object_indices(
    page: &PdfPage<'_>,
    targets: &[(f64, f64, f64, f64)],
    pad: f64,
    keep: usize,
) -> Result<Vec<usize>, String> {
    let count = usize::from(page.objects().len()).saturating_sub(keep);
    let mut hits = Vec::new();
    for (index, object) in page.objects().iter().enumerate().take(count) {
        let quad = object
            .bounds()
            .map_err(|_| "Cannot inspect the page content · nothing was written".to_owned())?;
        // Images are rewritten pixel by pixel, so the safety margin that
        // catches stray glyph edges does not apply to them.
        let pad = if object.object_type() == PdfPageObjectType::Image {
            0.
        } else {
            pad
        };
        if omni_core::pdf_redact::object_intersects_redactions(object_bbox(&quad), targets, pad) {
            hits.push(index);
        }
    }
    Ok(hits)
}

fn inside_a_target(bbox: (f64, f64, f64, f64), targets: &[(f64, f64, f64, f64)]) -> bool {
    const SLACK: f64 = 0.01;
    targets.iter().any(|&(l, b, r, t)| {
        bbox.0 >= l - SLACK && bbox.1 >= b - SLACK && bbox.2 <= r + SLACK && bbox.3 <= t + SLACK
    })
}

fn holds_an_image(object: &PdfPageObject<'_>, depth: u8) -> bool {
    let Some(form) = object.as_x_object_form_object() else {
        return object.object_type() == PdfPageObjectType::Image;
    };
    // Too deep or unreadable counts as holding one: refuse, don't guess.
    depth > 16
        || (0..form.len()).any(|i| {
            form.get(i)
                .map_or(true, |child| holds_an_image(&child, depth + 1))
        })
}

/// The pixels of an image object, decoded by pdfium from whatever filters
/// and color space it uses, without its mask or placement.
fn decoded_image(object: &PdfPageObject<'_>) -> Result<DecodedImage, String> {
    let fail =
        || "An image under a mark cannot be redacted safely · nothing was written".to_owned();
    let bitmap = object
        .as_image_object()
        .ok_or_else(fail)?
        .get_raw_bitmap()
        .map_err(|_| fail())?;
    let (width, height) = (bitmap.width(), bitmap.height());
    let format = bitmap.format().map_err(|_| fail())?;
    let step = match format {
        PdfBitmapFormat::Gray => 1,
        PdfBitmapFormat::BGR => 3,
        #[allow(deprecated)] // pdfium-render still reports the old spelling
        PdfBitmapFormat::BGRx | PdfBitmapFormat::BRGx => 4,
        _ => return Err(fail()),
    };
    let (width, height) = (
        u32::try_from(width).map_err(|_| fail())?,
        u32::try_from(height).map_err(|_| fail())?,
    );
    let raw = bitmap.as_raw_bytes();
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 || raw.len() / h < w * step {
        return Err(fail());
    }
    let stride = raw.len() / h;
    let gray = step == 1;
    let mut pixels = Vec::with_capacity(w * h * if gray { 1 } else { 3 });
    for row in raw.chunks_exact(stride) {
        for pixel in row[..w * step].chunks_exact(step) {
            if gray {
                pixels.push(pixel[0]);
            } else {
                pixels.extend_from_slice(&[pixel[2], pixel[1], pixel[0]]);
            }
        }
    }
    Ok(DecodedImage {
        width,
        height,
        gray,
        pixels,
    })
}

/// Delete every annotation touching a region: annotation text (a highlight
/// stores the selected words), link targets and free text all leak. A form
/// widget refuses instead, because its value lives on in the form
/// dictionary after the widget is gone.
fn scrub_annotations(
    page: &mut PdfPage<'_>,
    targets: &[(f64, f64, f64, f64)],
) -> Result<(), String> {
    let mut doomed = Vec::new();
    for (index, annotation) in page.annotations().iter().enumerate() {
        let rect = annotation
            .bounds()
            .map_err(|_| "Cannot inspect an annotation · nothing was written".to_owned())?;
        let bbox = (
            f64::from(rect.left().value),
            f64::from(rect.bottom().value),
            f64::from(rect.right().value),
            f64::from(rect.top().value),
        );
        if !omni_core::pdf_redact::object_intersects_redactions(bbox, targets, SCRUB_PAD_POINTS) {
            continue;
        }
        if annotation.annotation_type() == PdfPageAnnotationType::Widget {
            return Err(
                "A redaction covers a form field, which cannot be scrubbed yet · nothing was written"
                    .to_owned(),
            );
        }
        doomed.push(index);
    }
    for &index in doomed.iter().rev() {
        let annotation = page
            .annotations()
            .get(index)
            .map_err(|_| "Cannot scrub an annotation".to_owned())?;
        page.annotations_mut()
            .delete_annotation(annotation)
            .map_err(|_| "Cannot scrub an annotation".to_owned())?;
    }
    Ok(())
}

/// The save-side scrub (#445), run only on a staged copy after the user
/// confirmed. Text, drawings and fully covered images go; partly covered
/// images stay for [`omni_core::pdf_redact::finish_redaction`] to rewrite,
/// with their decoded pixels returned here. The marks' boxes are already
/// the page's last objects, so they stay as the visible blackout.
pub(super) fn apply_redaction_scrub(
    doc: &mut PdfDocument<'_>,
    page_index: u32,
    marks: &[RedactionMark],
) -> Result<PageScrub, String> {
    let idx = u16::try_from(page_index).map_err(|_| "Page index out of bounds".to_owned())?;
    let mut page = doc
        .pages_mut()
        .get(idx)
        .map_err(|_| "Cannot open the redaction page".to_owned())?;
    let quarters = rotation_quarters(page.rotation().map_err(|_| "Invalid page rotation")?);
    let visible = markup::visible_box(&page)?;
    let targets = marks
        .iter()
        .map(|mark| {
            mark.points_in(visible, quarters)
                .ok_or("Cannot read the page boxes".to_owned())
        })
        .collect::<Result<Vec<_>, _>>()?;
    page.set_content_regeneration_strategy(PdfPageContentRegenerationStrategy::Manual);
    let hits = intersecting_object_indices(&page, &targets, SCRUB_PAD_POINTS, marks.len())?;
    let mut doomed = Vec::new();
    let mut images = Vec::new();
    for index in hits {
        let object = page
            .objects()
            .get(index)
            .map_err(|_| "Cannot inspect the page content".to_owned())?;
        let covered = inside_a_target(
            object_bbox(
                &object
                    .bounds()
                    .map_err(|_| "Cannot inspect the page content")?,
            ),
            &targets,
        );
        match object.object_type() {
            PdfPageObjectType::Image if !covered => images.push(decoded_image(&object)?),
            PdfPageObjectType::XObjectForm if !covered && holds_an_image(&object, 0) => {
                return Err(
                    "A mark covers grouped content holding an image, which cannot be redacted yet · nothing was written"
                        .to_owned(),
                );
            }
            _ => doomed.push(index),
        }
    }
    for &index in doomed.iter().rev() {
        let object = page
            .objects_mut()
            .remove_object_at_index(index)
            .map_err(|_| "Cannot scrub the redacted content".to_owned())?;
        std::mem::forget(object);
    }
    scrub_annotations(&mut page, &targets)?;
    let left = intersecting_object_indices(&page, &targets, 0., marks.len())?;
    let only_images = left.iter().all(|&index| {
        page.objects()
            .get(index)
            .is_ok_and(|o| o.object_type() == PdfPageObjectType::Image)
    });
    if !only_images || left.len() != images.len() {
        return Err(
            "The redaction could not remove all covered content · nothing was written".to_owned(),
        );
    }
    page.regenerate_content()
        .map_err(|_| "Cannot regenerate the page content".to_owned())?;
    Ok(PageScrub {
        page: page_index,
        rects: targets,
        images,
    })
}

// --- Viewer side: the redact tool ---

/// What the confirmation promises. Keep it no stronger than the scrub.
const REDACTION_WARNING: &str = "Text and drawings touching or nearly touching a marked region are removed whole, and annotations touching it are deleted. In a partly covered image only the covered pixels are blacked out. The save is refused if that cannot be done safely. The saved file also loses its document properties, XMP metadata, bookmarks, accessibility tags and alternate text. Attached files, and the same words outside the regions, are not touched. This cannot be undone.";

/// The explicit, in-view confirmation (#445): names how many regions
/// across how many pages are pending and what confirming will destroy.
/// Nothing is scrubbed until one of the panel's two save buttons runs.
#[derive(Clone, Debug)]
pub(super) struct RedactionConfirm {
    pub(super) regions: usize,
    pub(super) pages: usize,
    /// Also strip document IDs and hidden data (#594).
    pub(super) strip: bool,
}

impl PdfView {
    /// Toggle the redact tool (#445). Activating clears the crop, the
    /// text selection and the other markup tools; drawing happens by
    /// dragging a rectangle on the page, exactly like the shape tools.
    pub(super) fn toggle_redact_tool(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.redact_tool {
            self.cancel_redact_tool(cx);
            return;
        }
        if let Some(reason) = self.page_edit_blocker() {
            self.edit_status = Some(reason.to_owned());
            cx.notify();
            return;
        }
        self.crop = None;
        self.clear_selection();
        self.draw_tool = None;
        self.draw_draft = None;
        self.selected_shape = None;
        self.shape_drag = None;
        self.selected_signature = None;
        self.signature_drag = None;
        self.redact_tool = true;
        if self.rail != Some(Rail::Notes) {
            self.rail = Some(Rail::Notes);
        }
        self.reveal_hud(window, cx);
        cx.notify();
    }

    /// Deactivate the redact tool and clear any open draft.
    pub(super) fn cancel_redact_tool(&mut self, cx: &mut Context<Self>) {
        if self.redact_tool {
            self.redact_tool = false;
            self.draw_draft = None;
            cx.notify();
        }
    }

    /// One page's pending redaction marks, or an empty list.
    pub(super) fn redaction_list(&self, page: usize) -> Vec<RedactionMark> {
        self.session
            .pages()
            .get(page)
            .map(|p| p.redactions.clone())
            .unwrap_or_default()
    }

    /// Press while the redact tool is active: anchor the draft. The drag
    /// mapping (`pdf_page_point` with clamping) needs an armed drag page,
    /// so the text-selection slot is reused — it stays dormant while the
    /// tool is active, mirroring the drawing tools' press.
    pub(super) fn redact_press(&mut self, position: Point<Pixels>) {
        if !self.probed || self.error.is_some() || self.page_sizes.is_empty() {
            return;
        }
        let Some((page, x, y)) = self.pdf_page_point(position, false) else {
            return;
        };
        let page = page as u32;
        self.selection_drag = Some(page);
        let mut draft = ShapeDraft::begin(ShapeKind::Rectangle);
        draft.press((f64::from(x), f64::from(y)));
        self.draw_draft = Some((page, draft));
    }

    /// Release finishes the drag: a big-enough rectangle commits one
    /// undoable `AddRedaction`; a click leaves nothing behind. The tool
    /// stays active for the next region.
    pub(super) fn redact_release(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((page, draft)) = self.draw_draft.take() else {
            return;
        };
        self.selection_drag = None;
        let Some(ShapeGeometry::Corners { from, to }) = draft.geometry() else {
            cx.notify();
            return;
        };
        let rect = (
            from.0.min(to.0),
            from.1.min(to.1),
            (from.0 - to.0).abs(),
            (from.1 - to.1).abs(),
        );
        let Some(mark) = RedactionMark::new(rect) else {
            cx.notify();
            return;
        };
        self.apply_baked_markup_op(
            PdfEditOp::AddRedaction {
                page: page as usize,
                marks: vec![mark],
            },
            window,
            cx,
        );
    }

    /// Why the document must not leave the viewer through a path that does
    /// not scrub: pending boxes sit over intact text there.
    pub(super) fn redaction_export_blocker(&self) -> Option<&'static str> {
        (!self.pending_redactions().is_empty()).then_some(super::copy_guard::PENDING_MARKS)
    }

    /// What the confirmed save must verify (#594).
    pub(super) fn redaction_check(&self) -> search_redact::RedactionCheck {
        let strip = self.redaction_confirm.as_ref().is_none_or(|c| c.strip);
        self.redaction_queue
            .check(&self.pending_redactions(), strip)
    }

    /// Settle the viewer after a confirmed in-place redacted save: the
    /// worker dropped its history and reopened the scrubbed bytes, so the
    /// session restarts too. Nothing can undo back to the removed content.
    pub(super) fn reset_after_redacted_save(&mut self, cx: &mut Context<Self>) {
        self.session = omni_core::pdf_edit::PdfEditSession::original(self.page_sizes.len());
        self.search_panel = None;
        self.redaction_queue = Default::default();
        self.draw_draft = None;
        self.selected_shape = None;
        self.shape_drag = None;
        self.selected_signature = None;
        self.signature_drag = None;
        for img in self.thumbnails.clear() {
            cx.drop_image(img, None);
        }
        for img in self.page_cache.clear() {
            cx.drop_image(img, None);
        }
        self.bump_raster_generation();
        self.page_info.clear();
        self.text_cache.clear();
        self.text_in_flight.clear();
        self.link_cache.clear();
        self.selection_page = None;
        self.search_matches.clear();
        self.matches_by_page.clear();
        self.active_match = None;
        self.markup.clear();
        self.note_editing = None;
        self.pending_note_page = None;
        self.shape_text_editing = None;
        self.shape_text_draft = false;
        self.form_fields.clear();
        self.form_editing = None;
        self.form_overlay_editing = None;
        self.form_choice = None;
        self.form_queue.clear();
        self.form_writing = false;
        self.form_draft = false;
        self.form_last_overlay = None;
        self.form_focus.clear();
        // The saved file has no bookmarks or document properties left.
        self.info.bookmarks.clear();
        self.info.fields.retain(|(label, _)| {
            ![
                "Title", "Author", "Subject", "Keywords", "Creator", "Producer",
            ]
            .contains(&label.as_str())
                && !label.contains("Date")
                && !label.contains("Created")
                && !label.contains("Modified")
        });
        if self.doc.is_some() {
            let handle = self.window_handle;
            cx.spawn(async move |weak, cx| {
                let _ = handle.update(cx, |_, window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.refresh_markup(window, cx);
                        this.refresh_form_fields(window, cx);
                    });
                });
            })
            .detach();
        }
    }

    /// Mark the selected text (#445): one region per selected line, from
    /// the same rectangles a highlight anchors to, as one undoable step.
    pub(super) fn redact_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(reason) = self.markup_blocker() {
            self.edit_status = Some(reason);
            self.rail = Some(Rail::Notes);
            cx.notify();
            return;
        }
        let selected = self.selection_page.and_then(|page| {
            let selection = self.selection_model.selection()?;
            let layout = self.selection_layout(page)?;
            let marks = omni_core::pdf_selection::selection_rects(layout, selection)
                .into_iter()
                .map(|line| {
                    let r = line.rect;
                    RedactionMark::from_text_line((
                        f64::from(r.x),
                        f64::from(r.y),
                        f64::from(r.w),
                        f64::from(r.h),
                    ))
                })
                .collect::<Option<Vec<_>>>()?;
            (!marks.is_empty()).then_some((page, marks))
        });
        let Some((page, marks)) = selected else {
            self.edit_status = Some("Select text before redacting it".to_owned());
            self.rail = Some(Rail::Notes);
            cx.notify();
            return;
        };
        self.clear_selection();
        self.rail = Some(Rail::Notes);
        self.apply_baked_markup_op(
            PdfEditOp::AddRedaction {
                page: page as usize,
                marks,
            },
            window,
            cx,
        );
    }

    /// Delete one pending redaction mark (#445) through the shared
    /// session; the box disappears with it and later indices on the page
    /// shift up.
    pub(super) fn delete_redaction(
        &mut self,
        page: u32,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.apply_baked_markup_op(
            PdfEditOp::DeleteRedaction {
                page: page as usize,
                index,
            },
            window,
            cx,
        );
    }

    /// The pending redaction edits the confirmed save stages: one entry
    /// per page that carries marks, addressed by the page's current
    /// index.
    pub(super) fn pending_redactions(&self) -> Vec<PageRedaction> {
        self.session
            .pages()
            .iter()
            .enumerate()
            .filter(|(_, page)| !page.redactions.is_empty())
            .map(|(i, page)| PageRedaction {
                page: i as u32,
                marks: page.redactions.clone(),
            })
            .collect()
    }

    /// Open the explicit confirmation (#445). `save_edits` routes here on
    /// a dirty session that still carries pending marks; so do the
    /// palette commands. Nothing has been destroyed yet — the panel only
    /// says what confirming will destroy.
    pub(super) fn begin_redaction_confirmation(&mut self, cx: &mut Context<Self>) {
        let per_page: Vec<usize> = self
            .session
            .pages()
            .iter()
            .map(|page| page.redactions.len())
            .collect();
        let (regions, pages) = omni_core::pdf_redact::confirmation_summary(&per_page);
        if regions == 0 {
            self.edit_status = Some("No pending redactions to apply".to_owned());
            self.redaction_confirm = None;
            cx.notify();
            return;
        }
        self.redaction_confirm = Some(RedactionConfirm {
            regions,
            pages,
            strip: true,
        });
        cx.notify();
    }

    /// Dismiss the confirmation without destroying anything.
    pub(super) fn cancel_redaction_confirmation(&mut self, cx: &mut Context<Self>) {
        if self.redaction_confirm.take().is_some() {
            cx.notify();
        }
    }

    /// The explicit confirmation panel (#445): a centered card over the
    /// page area naming the regions and pages, warning that the covered
    /// text and pixels will be permanently removed, and offering the two
    /// save paths plus cancel. The original file is never touched by the
    /// copy path, and cancel leaves every pending mark intact.
    pub(super) fn redaction_confirm_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(confirm) = self.redaction_confirm.as_ref() else {
            return div().into_any_element();
        };
        let noun = if confirm.regions == 1 {
            "region"
        } else {
            "regions"
        };
        let page_noun = if confirm.pages == 1 { "page" } else { "pages" };
        let summary = format!(
            "{} redaction {} across {} {}.",
            confirm.regions, noun, confirm.pages, page_noun
        );
        let warning = REDACTION_WARNING;
        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(gpui::black().opacity(0.35))
            .child(
                div()
                    .id("pdf-redaction-confirm")
                    .w(px(460.))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .bg(cx.theme().popover)
                    .border_1()
                    .border_color(cx.theme().border)
                    .rounded_md()
                    .text_size(px(13.))
                    .on_action(
                        cx.listener(|this, _: &Escape, _, cx| {
                            this.cancel_redaction_confirmation(cx)
                        }),
                    )
                    .child(
                        div()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(gpui::text!("Apply Redactions?")),
                    )
                    .child(gpui::text!(summary))
                    .child(
                        div()
                            .text_color(cx.theme().muted_foreground)
                            .child(gpui::text!(warning)),
                    )
                    .child(
                        gpui_component::checkbox::Checkbox::new("pdf-redaction-strip")
                            .label("Also remove document IDs and other hidden data")
                            .checked(confirm.strip)
                            .on_tick(cx.listener(|this, strip: &bool, _, cx| {
                                if let Some(confirm) = &mut this.redaction_confirm {
                                    confirm.strip = *strip;
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                crate::ui::labeled_button(
                                    "pdf-redaction-save",
                                    gpui_component::Size::Small,
                                )
                                .debug_selector(|| "pdf-redaction-save".into())
                                .primary()
                                .label(if self.is_saving() {
                                    "Saving…"
                                } else {
                                    "Redact and Save"
                                })
                                .on_press_unless(
                                    self.is_saving() || self.page_mutation,
                                    cx.listener(|this, _, _, cx| {
                                        // Dropping the task would cancel its completion.
                                        this.save_edits_redacted(cx).detach();
                                    }),
                                ),
                            )
                            .child(
                                crate::ui::labeled_button(
                                    "pdf-redaction-copy",
                                    gpui_component::Size::Small,
                                )
                                .label("Save Redacted Copy")
                                .on_press_unless(
                                    self.is_saving() || self.page_mutation,
                                    cx.listener(|this, _, w, cx| this.save_redacted_copy(w, cx)),
                                ),
                            )
                            .child(
                                crate::ui::labeled_button(
                                    "pdf-redaction-cancel",
                                    gpui_component::Size::Small,
                                )
                                .label("Cancel")
                                .on_press_unless(
                                    self.is_saving(),
                                    cx.listener(|this, _, _, cx| {
                                        this.cancel_redaction_confirmation(cx)
                                    }),
                                ),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// The live redaction layer (#445) for one page card: every pending
    /// mark as a black box with a pending border, plus the drag draft.
    /// The raster shows the baked boxes too; this layer makes the pending
    /// state and the in-progress drag visible the instant they happen.
    pub(super) fn redact_overlay(
        &self,
        index: usize,
        width: f64,
        height: f64,
    ) -> Option<AnyElement> {
        let marks = self.redaction_list(index);
        let draft = self
            .draw_draft
            .as_ref()
            .filter(|(page, _)| self.redact_tool && *page as usize == index);
        let has_draft = draft.is_some_and(|(_, d)| d.geometry().is_some());
        if marks.is_empty() && !has_draft {
            return None;
        }
        let element = |rect: (f64, f64, f64, f64), fill: u32, border: u32| {
            let (x, y, x1, y1) = rect;
            div()
                .absolute()
                .left(px((x * width) as f32))
                .top(px((y * height) as f32))
                .w(px((((x1 - x) * width) as f32).max(1.)))
                .h(px((((y1 - y) * height) as f32).max(1.)))
                .bg(gpui::rgb(fill))
                .border_1()
                .border_color(gpui::rgb(border))
        };
        let mut layer = div().absolute().inset_0();
        for mark in &marks {
            // Pending marks read as content-to-be-destroyed: black with a
            // red pending border, gone again if the mark is removed
            // before the confirmed save.
            layer = layer.child(element(mark.bounds(), 0x111111, 0xe5484d));
        }
        if let Some((_, draft)) = draft
            && let Some(ShapeGeometry::Corners { from, to }) = draft.geometry()
        {
            let rect = (
                from.0.min(to.0),
                from.1.min(to.1),
                from.0.max(to.0),
                from.1.max(to.1),
            );
            layer = layer.child(element(rect, 0x11111188, 0xe5484d));
        }
        Some(layer.into_any_element())
    }
}

#[cfg(test)]
#[path = "redact_tests.rs"]
mod tests;
