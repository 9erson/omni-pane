//! Canvas drawing interaction (#443): tool toggles, the press-drag-release
//! draft gesture, move/resize drags on the selected shape, the per-shape
//! sidebar verbs, and the live overlay that renders session shapes over
//! the page card.
//!
//! The pure state machine lives in `omni_core::pdf_markup` (`ShapeDraft`,
//! `CanvasShape`); this module only feeds it pointer points in normalized
//! page space and routes the finished shapes through the shared page-edit
//! session. Committed shapes are baked into page content by the worker
//! (`shapes::apply_shape_mutation`), so the raster and every saved byte
//! carry them; the overlay below draws the same model live so the shape
//! appears the instant a drag commits, before the raster lands.

use super::*;
use crate::text_input::SetText as _;
use omni_core::pdf_edit::PdfEditOp;
use omni_core::pdf_markup::{
    CanvasShape, MAX_INK_POINTS, PLACEHOLDER_TEXT, ShapeDraft, ShapeGeometry, ShapeKind,
    ShapeStyle, TEXT_LINE_HEIGHT, TEXT_PADDING, smart_shape, wrap_text,
};

/// How close a press must land to a shape (in normalized page units) to
/// select it, recomputed from the display width at call sites.
const HIT_TOLERANCE_PX: f64 = 8.0;
/// The grab radius around a resize handle, in the same units.
const HANDLE_RADIUS_PX: f64 = 11.0;

/// Whether a press is mid-move or mid-resize on the selected shape.
#[derive(Clone, Copy, Debug, PartialEq)]
enum DragMode {
    Move,
    Resize(usize),
}

/// A live move or resize drag over the selected shape (#443): the press
/// point, the shape as it was, the drag mode, and the preview geometry the
/// overlay renders until release commits it.
pub(super) struct ShapeDrag {
    page: u32,
    index: usize,
    start: (f64, f64),
    original: CanvasShape,
    mode: DragMode,
    pub(super) preview: CanvasShape,
}

impl PdfView {
    /// Toggle a drawing tool (#443). Activating clears the crop, the text
    /// selection and any shape drag; the tool surface (toolbar, palette
    /// colors) lives in the Highlights & Notes sidebar, which this
    /// reveals.
    pub(super) fn toggle_draw_tool(
        &mut self,
        kind: ShapeKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.draw_tool == Some(kind) {
            self.cancel_draw_tool(cx);
            return;
        }
        if let Some(reason) = self.page_edit_blocker() {
            self.edit_status = Some(reason.to_owned());
            cx.notify();
            return;
        }
        self.crop = None;
        self.clear_selection();
        self.redact_tool = false;
        self.draw_tool = Some(kind);
        self.draw_draft = None;
        self.poly_points.clear();
        self.selected_shape = None;
        self.shape_drag = None;
        self.reveal_hud(window, cx);
        cx.notify();
    }

    /// Deactivate the drawing tool and clear draft and selection state.
    pub(super) fn cancel_draw_tool(&mut self, cx: &mut Context<Self>) {
        let changed = self.draw_tool.is_some()
            || self.draw_draft.is_some()
            || self.selected_shape.is_some()
            || self.shape_drag.is_some()
            || !self.poly_points.is_empty();
        self.poly_points.clear();
        self.draw_tool = None;
        self.draw_draft = None;
        self.selected_shape = None;
        self.shape_drag = None;
        if changed {
            cx.notify();
        }
    }

    /// A page's session shape list, or an empty one for out-of-range
    /// pages.
    pub(super) fn shape_list(&self, page: usize) -> Vec<CanvasShape> {
        self.session
            .pages()
            .get(page)
            .map(|p| p.shapes.clone())
            .unwrap_or_default()
    }

    /// The selection tolerance in normalized units for the page being
    /// viewed.
    pub(super) fn hit_tolerance(&self, page: usize) -> f64 {
        let (pw, _) = self.page_sizes.get(page).copied().unwrap_or((612., 792.));
        let scale = self.current_effective_scale();
        HIT_TOLERANCE_PX / (pw * scale).max(1.)
    }

    pub(super) fn handle_radius(&self, page: usize) -> f64 {
        let (pw, _) = self.page_sizes.get(page).copied().unwrap_or((612., 792.));
        let scale = self.current_effective_scale();
        HANDLE_RADIUS_PX / (pw * scale).max(1.)
    }

    /// Press while a drawing tool is active: anchor the draft. The drag
    /// mapping (`pdf_page_point` with clamping) needs an armed drag page,
    /// so the text-selection slot is reused — it stays dormant while a
    /// tool is active.
    pub(super) fn draw_press(
        &mut self,
        position: Point<Pixels>,
        clicks: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(kind) = self.draw_tool else {
            return;
        };
        if !self.probed || self.error.is_some() || self.page_sizes.is_empty() {
            return;
        }
        let Some((page, x, y)) = self.pdf_page_point(position, false) else {
            return;
        };
        let page = page as u32;
        // A polygon is placed one vertex per click; a double-click or
        // Enter closes it.
        if kind == ShapeKind::Polygon {
            if self
                .poly_points
                .first()
                .is_some_and(|first| first.0 != page)
            {
                self.poly_points.clear();
            }
            if clicks >= 2 {
                self.finish_polygon(window, cx);
            } else if self.poly_points.len() < MAX_INK_POINTS {
                self.poly_points.push((page, (f64::from(x), f64::from(y))));
                cx.notify();
            }
            return;
        }
        self.selection_drag = Some(page);
        let mut draft = ShapeDraft::begin(kind);
        draft.press((f64::from(x), f64::from(y)));
        self.draw_draft = Some((page, draft));
    }

    /// Press-drag move while a draft is open.
    pub(super) fn draw_drag(&mut self, position: Point<Pixels>) {
        let Some(mapped) = self.pdf_page_point(position, true) else {
            return;
        };
        if let Some((page, draft)) = &mut self.draw_draft
            && let (p, x, y) = mapped
            && p as u32 == *page
        {
            draft.drag((f64::from(x), f64::from(y)));
        }
    }

    /// Release finishes the draft: a big-enough drag commits an undoable
    /// `AddShape`; a click leaves nothing behind. The tool stays active
    /// for the next stroke, like Preview.
    pub(super) fn draw_release(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((page, draft)) = self.draw_draft.take() else {
            return;
        };
        self.selection_drag = None;
        let Some(mut shape) = draft.shape(self.markup_color) else {
            cx.notify();
            return;
        };
        if self.smart_shapes {
            let (width, height) = self
                .page_sizes
                .get(page as usize)
                .copied()
                .unwrap_or((612., 792.));
            let read = smart_shape(&shape, width / height.max(1.));
            if read.is_valid() {
                shape = read;
            }
        }
        shape = self.apply_default_shape_style(shape);
        self.add_shape(page, shape, window, cx);
    }

    pub(super) fn add_shape(
        &mut self,
        page: u32,
        shape: CanvasShape,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let kind = shape.kind;
        let before = self.shape_list(page as usize).len();
        self.apply_shape_op(
            PdfEditOp::AddShape {
                page: page as usize,
                shape,
            },
            window,
            cx,
        );
        // A new text box opens for typing straight away.
        if kind == ShapeKind::Text && self.shape_list(page as usize).len() > before {
            self.selected_shape = Some((page, before));
            self.begin_shape_text_edit(page, before, window, cx);
        }
    }

    /// Close the placed vertices into a polygon; fewer than three are
    /// dropped.
    pub(super) fn finish_polygon(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let points = std::mem::take(&mut self.poly_points);
        let Some(&(page, _)) = points.first() else {
            return;
        };
        let mut vertices: Vec<(f64, f64)> = points.into_iter().map(|(_, p)| p).collect();
        // The double-click that closes it also placed its first click.
        vertices.dedup_by(|a, b| (a.0 - b.0).hypot(a.1 - b.1) < 0.005);
        let shape = CanvasShape {
            kind: ShapeKind::Polygon,
            color: self.markup_color,
            geometry: ShapeGeometry::Ink { points: vertices },
            style: ShapeStyle::default(),
            text: String::new(),
        };
        let shape = self.apply_default_shape_style(shape);
        if shape.is_valid() {
            self.add_shape(page, shape, window, cx);
        }
        cx.notify();
    }

    /// Apply the Style popover's current defaults to a newly drawn shape
    /// (#722).
    pub(super) fn apply_default_shape_style(&self, mut shape: CanvasShape) -> CanvasShape {
        if shape.kind != ShapeKind::Loupe {
            if let Some(fill) = self.shape_fill {
                shape.style.fill = fill;
            }
            if let Some(width) = self.shape_width {
                shape.style.width = width;
            }
        }
        if shape.kind == ShapeKind::Text
            && let Some(size) = self.shape_font_size
        {
            shape.style.font_size = size;
        }
        shape
    }

    /// Build the shared Style popover descriptor (#722).
    pub(super) fn style_control(&self) -> omni_core::tab_toolbar::StyleControl<Command> {
        use omni_core::pdf_markup::{BORDER_WIDTHS, FONT_SIZES, LINE_WIDTHS, SHAPE_STROKE_POINTS};
        let selected = self
            .selected_shape
            .and_then(|(page, index)| self.shape_list(page as usize).get(index).cloned());
        let unavailable = if !self.is_loaded() {
            Some("The PDF is still loading".to_owned())
        } else {
            self.page_edit_blocker().map(str::to_owned)
        };
        let (color, fill, width, font_size, is_text, fill_reason, width_reason, size_reason) =
            match selected {
                Some(shape) => {
                    let is_loupe = shape.kind == ShapeKind::Loupe;
                    let is_text = shape.kind == ShapeKind::Text;
                    (
                        shape.color,
                        shape.style.fill,
                        shape.style.width,
                        shape.style.font_size,
                        is_text,
                        is_loupe.then(|| "Not used by this shape".to_owned()),
                        is_loupe.then(|| "Not used by this shape".to_owned()),
                        (!is_text).then(|| "Select a text box".to_owned()),
                    )
                }
                None => (
                    self.markup_color,
                    self.shape_fill.flatten(),
                    self.shape_width.unwrap_or(SHAPE_STROKE_POINTS as u8),
                    self.shape_font_size.unwrap_or(FONT_SIZES[1]),
                    self.draw_tool == Some(ShapeKind::Text),
                    None,
                    None,
                    None,
                ),
            };
        let widths: &[u8] = if is_text {
            &BORDER_WIDTHS
        } else {
            &LINE_WIDTHS
        };
        let pdf = |c| Command::Viewer(crate::viewer_commands::ViewerCommand::Pdf(c));
        use crate::viewer_commands::PdfCommand;
        crate::toolbar::style_popover::build_style_control(
            color,
            fill,
            width,
            widths,
            font_size,
            unavailable,
            fill_reason,
            width_reason,
            size_reason,
            |i| pdf(PdfCommand::SetMarkupColor(i)),
            |i| pdf(PdfCommand::SetShapeFill(i)),
            |w| pdf(PdfCommand::SetShapeWidth(w)),
            |s| pdf(PdfCommand::SetShapeTextSize(s)),
        )
    }

    /// Restyle the selected shape as one undoable edit.
    pub(super) fn restyle_selected_shape(
        &mut self,
        change: impl FnOnce(&CanvasShape) -> CanvasShape,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((page, index)) = self.selected_shape else {
            self.edit_status = Some("Select a shape first".into());
            cx.notify();
            return;
        };
        let Some(shape) = self.shape_list(page as usize).get(index).cloned() else {
            return;
        };
        self.apply_shape_op(
            PdfEditOp::EditShape {
                page: page as usize,
                index,
                shape: change(&shape),
            },
            window,
            cx,
        );
    }

    /// Delete the selected shape or signature. `false` with neither.
    pub(super) fn delete_selected_markup(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some((page, index)) = self.selected_shape {
            self.delete_shape(page, index, window, cx);
        } else if let Some((page, index)) = self.selected_signature {
            self.delete_placed_signature(page, index, window, cx);
        } else {
            return false;
        }
        true
    }

    /// Open the inline editor on a text box.
    pub(super) fn begin_shape_text_edit(
        &mut self,
        page: u32,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(shape) = self.shape_list(page as usize).get(index).cloned() else {
            return;
        };
        if shape.kind != ShapeKind::Text {
            return;
        }
        let words = if shape.text == PLACEHOLDER_TEXT {
            String::new()
        } else {
            shape.text
        };
        self.draw_tool = None;
        self.shape_drag = None;
        self.selection_drag = None;
        self.selected_shape = Some((page, index));
        self.shape_text_editing = Some((page, index));
        self.shape_text_input.update(cx, |input, cx| {
            input.set_text(&words, window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    /// Typed words not yet in the document are unsaved content.
    pub(super) fn shape_text_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((page, index)) = self.shape_text_editing else {
            return;
        };
        let typed = self.shape_text_input.read(cx).value().to_string();
        let draft = !typed.trim_end().is_empty()
            && self
                .shape_list(page as usize)
                .get(index)
                .is_some_and(|shape| shape.text != typed.trim_end());
        if draft
            && !self.is_dirty()
            && let Some(run) = self.shell.workspace_run.clone()
        {
            run(
                crate::commands::Command::PromoteTab(self.tab_id),
                window,
                cx,
            );
        }
        self.shape_text_draft = draft;
        cx.notify();
    }

    /// Put the typed words into the box. Text the built-in font cannot
    /// show keeps the editor open with the reason, and returns `false`. An
    /// emptied box keeps the words it had.
    pub(super) fn commit_shape_text(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((page, index)) = self.shape_text_editing else {
            return true;
        };
        let typed: String = self
            .shape_text_input
            .read(cx)
            .value()
            .trim_end()
            .chars()
            .take(omni_core::pdf_markup::MAX_TEXT_CHARS)
            .collect();
        if let Err(reason) = omni_core::pdf_form_write::require_encodable(&typed) {
            self.edit_status = Some(reason.replace("Form fields accept", "Text boxes accept"));
            cx.notify();
            return false;
        }
        self.close_shape_text(cx);
        if let Some(shape) = self.shape_list(page as usize).get(index).cloned()
            && !typed.is_empty()
            && shape.text != typed
        {
            // Queued: the box itself may still be on its way to the worker.
            self.queue_form_op(
                PdfEditOp::EditShape {
                    page: page as usize,
                    index,
                    shape: CanvasShape {
                        text: typed,
                        ..shape
                    },
                },
                window,
                cx,
            );
        }
        true
    }

    pub(super) fn close_shape_text(&mut self, cx: &mut Context<Self>) {
        self.shape_text_editing = None;
        self.shape_text_draft = false;
        cx.notify();
    }

    /// Plain press with no tool active: a press near the selected shape's
    /// handles arms a resize, a press on any shape selects it and arms a
    /// move (topmost shape wins). Returns `true` when the press was
    /// consumed so the text selection never starts.
    pub(super) fn shape_press(
        &mut self,
        position: Point<Pixels>,
        clicks: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.probed || self.error.is_some() || self.page_sizes.is_empty() {
            return false;
        }
        let Some((page, x, y)) = self.pdf_page_point(position, false) else {
            return false;
        };
        let page = page as u32;
        let point = (f64::from(x), f64::from(y));
        let shapes = self.shape_list(page as usize);
        let tolerance = self.hit_tolerance(page as usize);
        // Resize handles own the press when their shape is selected.
        if let Some((sel_page, sel_index)) = self.selected_shape
            && sel_page == page
            && let Some(shape) = shapes.get(sel_index)
            && let Some(handle) = handle_at(shape, point, self.handle_radius(page as usize))
        {
            let original = shape.clone();
            // Clearing the text selection also clears the drag-mapping
            // slot, so the shape drag arms after it.
            self.clear_selection();
            self.selection_drag = Some(page);
            self.shape_drag = Some(ShapeDrag {
                page,
                index: sel_index,
                start: point,
                original: original.clone(),
                mode: DragMode::Resize(handle),
                preview: original,
            });
            return true;
        }
        // The list draws in order, so the topmost shape is scanned first.
        for (index, shape) in shapes.iter().enumerate().rev() {
            if shape.hit(point, tolerance) {
                if clicks >= 2 && shape.kind == ShapeKind::Text {
                    self.begin_shape_text_edit(page, index, window, cx);
                    // The press must not take focus back from the editor.
                    window.prevent_default();
                    return true;
                }
                let original = shape.clone();
                self.selected_shape = Some((page, index));
                // Clearing the text selection also clears the drag-mapping
                // slot, so the shape drag arms after it.
                self.clear_selection();
                self.selection_drag = Some(page);
                self.shape_drag = Some(ShapeDrag {
                    page,
                    index,
                    start: point,
                    original: original.clone(),
                    mode: DragMode::Move,
                    preview: original,
                });
                return true;
            }
        }
        // A miss deselects but does not consume: the text selection may
        // still start.
        drop(self.selected_shape.take());
        false
    }

    /// Press-drag move over the armed shape drag.
    pub(super) fn shape_drag_move(&mut self, position: Point<Pixels>) {
        let Some(mapped) = self.pdf_page_point(position, true) else {
            return;
        };
        if let Some(drag) = &mut self.shape_drag
            && let (p, x, y) = mapped
            && p as u32 == drag.page
        {
            let point = (f64::from(x), f64::from(y));
            drag.preview = match drag.mode {
                DragMode::Move => drag
                    .original
                    .moved(point.0 - drag.start.0, point.1 - drag.start.1),
                DragMode::Resize(handle) => drag.original.resized(handle, point),
            };
        }
    }

    /// Release commits the drag: a move or resize that changed the shape
    /// becomes one undoable `EditShape`.
    pub(super) fn shape_drag_release(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = self.shape_drag.take() else {
            return;
        };
        self.selection_drag = None;
        if drag.preview == drag.original {
            cx.notify();
            return;
        }
        self.apply_shape_op(
            PdfEditOp::EditShape {
                page: drag.page as usize,
                index: drag.index,
                shape: drag.preview,
            },
            window,
            cx,
        );
    }

    /// Delete one canvas shape (#443) through the shared session; the
    /// selection and the later indices on the page repair after it.
    pub(super) fn delete_shape(
        &mut self,
        page: u32,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .selected_shape
            .is_some_and(|(p, i)| p == page && i == index)
        {
            self.selected_shape = None;
        }
        if let Some((sel_page, sel_index)) = self.selected_shape
            && sel_page == page
            && sel_index > index
        {
            self.selected_shape = Some((page, sel_index - 1));
        }
        self.apply_shape_op(
            PdfEditOp::DeleteShape {
                page: page as usize,
                index,
            },
            window,
            cx,
        );
    }

    /// Cycle one canvas shape's color (#443) to the next palette entry.
    pub(super) fn recolor_shape(
        &mut self,
        page: u32,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(shape) = self.shape_list(page as usize).get(index).cloned() else {
            return;
        };
        self.apply_shape_op(
            PdfEditOp::EditShape {
                page: page as usize,
                index,
                shape: CanvasShape {
                    color: shape.color.cycle(),
                    ..shape
                },
            },
            window,
            cx,
        );
    }

    /// Apply one canvas shape op (#443) through the shared page-edit
    /// session: the pure `PdfEditOp` keeps the dirty flag and history
    /// honest while the worker mutation carries the page's post-op shape
    /// list plus the pre-op tail count, so one staged write redraws
    /// exactly the baked region.
    fn apply_shape_op(
        &mut self,
        op: omni_core::pdf_edit::PdfEditOp,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // #444: shapes and signatures share one baked tail region, so
        // every shape op routes through the shared markup-op builder —
        // the worker redraws both lists in one staged write.
        self.apply_baked_markup_op(op, window, cx);
    }

    /// The live shape layer (#443) for one page card: session shapes,
    /// the selection outline with handles, any draft or drag preview and
    /// the open text editor. `None` when the page has nothing to draw.
    pub(super) fn draw_overlay(
        &self,
        index: usize,
        width: f64,
        height: f64,
        page_width: f64,
    ) -> Option<AnyElement> {
        let shapes = self.shape_list(index);
        let drag = self
            .shape_drag
            .as_ref()
            .filter(|d| d.page as usize == index);
        let draft = self
            .draw_draft
            .as_ref()
            .filter(|(page, _)| *page as usize == index);
        let has_draft = draft.is_some_and(|(_, d)| d.geometry().is_some());
        let placed: Vec<(f64, f64)> = self
            .poly_points
            .iter()
            .filter(|(page, _)| *page as usize == index)
            .map(|&(_, p)| p)
            .collect();
        if shapes.is_empty() && drag.is_none() && !has_draft && placed.is_empty() {
            return None;
        }
        // Display pixels per point.
        let scale = width / page_width.max(1.);
        let selected = self
            .selected_shape
            .filter(|(page, _)| *page as usize == index);
        let editing = self
            .shape_text_editing
            .filter(|(page, _)| *page as usize == index);
        let mut layer = div().absolute().inset_0();
        for (i, shape) in shapes.iter().enumerate() {
            let drawn = drag
                .filter(|d| d.index == i)
                .map(|d| &d.preview)
                .unwrap_or(shape);
            let is_selected = selected == Some((index as u32, i));
            layer = layer.child(shape_element(drawn, width, height, scale, is_selected));
        }
        if let Some((_, draft)) = draft
            && let Some(geometry) = draft.geometry()
        {
            let preview = CanvasShape {
                kind: draft.kind(),
                color: self.markup_color,
                geometry,
                style: ShapeStyle::for_kind(draft.kind()),
                text: String::new(),
            };
            let mut preview = preview;
            // A text box has no border of its own; show the drag anyway.
            preview.style.width = preview.style.width.max(1);
            layer = layer.child(shape_element(&preview, width, height, scale, false));
        }
        if !placed.is_empty() {
            let preview = CanvasShape {
                kind: ShapeKind::Ink,
                color: self.markup_color,
                geometry: ShapeGeometry::Ink {
                    points: placed.clone(),
                },
                style: ShapeStyle::default(),
                text: String::new(),
            };
            layer = layer.child(shape_element(&preview, width, height, scale, true));
        }
        if let Some((_, i)) = editing
            && let Some(shape) = shapes.get(i)
        {
            let (x, y, w, h) = shape.bounds();
            layer = layer.child(
                div()
                    .id("pdf-shape-text-editor")
                    .absolute()
                    .occlude()
                    .left(px((x * width) as f32))
                    .top(px((y * height) as f32))
                    .w(px(((w * width) as f32).max(160.)))
                    .h(px(((h * height) as f32).max(56.)))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        gpui_component::input::Textarea::new(&self.shape_text_input)
                            .h(gpui::relative(1.))
                            .small(),
                    ),
            );
        }
        Some(layer.into_any_element())
    }
}

/// Which grab handles a shape exposes: the two endpoints for strokes,
/// the four bounds corners for everything else.
fn handles_of(shape: &CanvasShape) -> Vec<(usize, (f64, f64))> {
    match &shape.geometry {
        ShapeGeometry::Corners { from, to }
            if matches!(shape.kind, ShapeKind::Line | ShapeKind::Arrow) =>
        {
            vec![(0, *from), (3, *to)]
        }
        _ => {
            let (bx, by, bw, bh) = shape.bounds();
            vec![
                (0, (bx, by)),
                (1, (bx + bw, by)),
                (2, (bx, by + bh)),
                (3, (bx + bw, by + bh)),
            ]
        }
    }
}

fn handle_at(shape: &CanvasShape, point: (f64, f64), radius: f64) -> Option<usize> {
    handles_of(shape)
        .into_iter()
        .find(|(_, h)| (h.0 - point.0).hypot(h.1 - point.1) <= radius)
        .map(|(i, _)| i)
}

fn color_hex(color: omni_core::pdf_markup::MarkupColor) -> u32 {
    (u32::from(color.r) << 16) | (u32::from(color.g) << 8) | u32::from(color.b)
}

/// Render one shape over a page card of `width` × `height` display
/// pixels at `scale` pixels per point, from the same outline the bake
/// draws. Selected shapes gain the grab handles.
fn shape_element(
    shape: &CanvasShape,
    width: f64,
    height: f64,
    scale: f64,
    selected: bool,
) -> AnyElement {
    let color = color_hex(shape.color);
    let fill = shape.style.fill.map(color_hex);
    let paths = shape.outline(width / height.max(1.));
    let stroke_px = (f64::from(shape.style.width) * scale) as f32;
    // A borderless, unfilled text box shows its frame only while selected.
    let stroke = if shape.style.width > 0 {
        Some(stroke_px.max(1.2))
    } else {
        selected.then_some(1.)
    };
    let painted = canvas(
        move |_, _, _| {},
        move |bounds, _, window, _| {
            let at = |p: (f64, f64)| {
                gpui::point(
                    bounds.origin.x + px((p.0 * width) as f32),
                    bounds.origin.y + px((p.1 * height) as f32),
                )
            };
            let trace = |mut builder: gpui::PathBuilder, points: &[(f64, f64)], closed: bool| {
                for (i, &p) in points.iter().enumerate() {
                    if i == 0 {
                        builder.move_to(at(p));
                    } else {
                        builder.line_to(at(p));
                    }
                }
                if closed {
                    builder.close();
                }
                builder.build()
            };
            for (points, closed) in &paths {
                if let Some(fill) = fill
                    && *closed
                    && let Ok(path) = trace(gpui::PathBuilder::fill(), points, true)
                {
                    window.paint_path(path, gpui::rgb(fill));
                }
                if let Some(stroke) = stroke
                    && let Ok(path) = trace(gpui::PathBuilder::stroke(px(stroke)), points, *closed)
                {
                    window.paint_path(path, gpui::rgb(color));
                }
            }
        },
    )
    .absolute()
    .inset_0();
    let mut element = div().absolute().inset_0().child(painted);
    if shape.kind == ShapeKind::Text {
        let (x, y, w, h) = shape.bounds();
        let size = f64::from(shape.style.font_size);
        let lines = wrap_text(
            &shape.text,
            w * width / scale,
            h * height / scale,
            shape.style.font_size,
        );
        element = element.children(lines.into_iter().enumerate().map(|(line, words)| {
            let top = TEXT_PADDING + size * TEXT_LINE_HEIGHT * line as f64;
            div()
                .absolute()
                .left(px((x * width + TEXT_PADDING * scale) as f32))
                .top(px((y * height + top * scale) as f32))
                .text_size(px((size * scale) as f32))
                .line_height(px((size * TEXT_LINE_HEIGHT * scale) as f32))
                .whitespace_nowrap()
                .text_color(gpui::rgb(color))
                .child(words)
        }));
    }
    with_handles(element.into_any_element(), shape, width, height, selected)
}

/// Wrap a shape's element with its grab handles when selected.
fn with_handles(
    element: AnyElement,
    shape: &CanvasShape,
    width: f64,
    height: f64,
    selected: bool,
) -> AnyElement {
    if !selected {
        return element;
    }
    let accent = gpui::rgb(0x147aff);
    let mut layer = div().absolute().inset_0().child(element);
    for (_, p) in handles_of(shape) {
        let (x, y) = ((p.0 * width) as f32, (p.1 * height) as f32);
        layer = layer.child(
            div()
                .absolute()
                .left(px((x - 5.).clamp(-5., width as f32 - 5.)))
                .top(px((y - 5.).clamp(-5., height as f32 - 5.)))
                .size(px(10.))
                .rounded_sm()
                .border_1()
                .border_color(gpui::white())
                .bg(accent),
        );
    }
    layer.into_any_element()
}
