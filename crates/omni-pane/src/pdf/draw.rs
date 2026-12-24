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
use omni_core::pdf_edit::PdfEditOp;
use omni_core::pdf_markup::{
    CanvasShape, SHAPE_STROKE_POINTS, ShapeDraft, ShapeGeometry, ShapeKind,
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
        self.crop = None;
        self.clear_selection();
        self.draw_tool = Some(kind);
        self.draw_draft = None;
        self.selected_shape = None;
        self.shape_drag = None;
        if self.rail != Some(Rail::Notes) {
            self.rail = Some(Rail::Notes);
        }
        self.reveal_hud(window, cx);
        cx.notify();
    }

    /// Deactivate the drawing tool and clear draft and selection state.
    pub(super) fn cancel_draw_tool(&mut self, cx: &mut Context<Self>) {
        let changed = self.draw_tool.is_some()
            || self.draw_draft.is_some()
            || self.selected_shape.is_some()
            || self.shape_drag.is_some();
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
    fn hit_tolerance(&self, page: usize) -> f64 {
        let (pw, _) = self.page_sizes.get(page).copied().unwrap_or((612., 792.));
        let scale = self.current_effective_scale();
        HIT_TOLERANCE_PX / (pw * scale).max(1.)
    }

    fn handle_radius(&self, page: usize) -> f64 {
        let (pw, _) = self.page_sizes.get(page).copied().unwrap_or((612., 792.));
        let scale = self.current_effective_scale();
        HANDLE_RADIUS_PX / (pw * scale).max(1.)
    }

    /// Press while a drawing tool is active: anchor the draft. The drag
    /// mapping (`pdf_page_point` with clamping) needs an armed drag page,
    /// so the text-selection slot is reused — it stays dormant while a
    /// tool is active.
    pub(super) fn draw_press(&mut self, position: Point<Pixels>) {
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
        let Some(shape) = draft.shape(self.markup_color) else {
            cx.notify();
            return;
        };
        self.apply_shape_op(
            PdfEditOp::AddShape {
                page: page as usize,
                shape,
            },
            window,
            cx,
        );
    }

    /// Plain press with no tool active: a press near the selected shape's
    /// handles arms a resize, a press on any shape selects it and arms a
    /// move (topmost shape wins). Returns `true` when the press was
    /// consumed so the text selection never starts.
    pub(super) fn shape_press(&mut self, position: Point<Pixels>) -> bool {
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
        let (page, tail, shapes) = match &op {
            PdfEditOp::AddShape { page, shape } => {
                let shapes = self.shape_list(*page);
                let tail = shapes.len();
                let mut next = shapes.clone();
                next.push(shape.clone());
                (*page as u32, tail, next)
            }
            PdfEditOp::EditShape { page, index, shape } => {
                let shapes = self.shape_list(*page);
                let tail = shapes.len();
                let mut next = shapes.clone();
                if *index < next.len() {
                    next[*index] = shape.clone();
                }
                (*page as u32, tail, next)
            }
            PdfEditOp::DeleteShape { page, index } => {
                let shapes = self.shape_list(*page);
                let tail = shapes.len();
                let mut next = shapes.clone();
                if *index < next.len() {
                    next.remove(*index);
                }
                (*page as u32, tail, next)
            }
            _ => return,
        };
        self.draw_draft = None;
        if self
            .selected_shape
            .is_some_and(|(p, i)| p != page || i >= shapes.len())
        {
            self.selected_shape = None;
            self.shape_drag = None;
        }
        self.apply_page_op(
            op,
            PageMutation::Shapes { page, tail, shapes },
            false,
            window,
            cx,
        );
    }

    /// The live shape layer (#443) for one page card: session shapes,
    /// the selection outline with handles, and any draft or drag preview.
    /// `None` when the page has nothing to draw.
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
        if shapes.is_empty() && drag.is_none() && !has_draft {
            return None;
        }
        let stroke_px = (SHAPE_STROKE_POINTS * width / page_width.max(1.)).max(1.2) as f32;
        let selected = self
            .selected_shape
            .filter(|(page, _)| *page as usize == index);
        let mut layer = div().absolute().inset_0();
        for (i, shape) in shapes.iter().enumerate() {
            let drawn = drag
                .filter(|d| d.index == i)
                .map(|d| &d.preview)
                .unwrap_or(shape);
            let is_selected = selected == Some((index as u32, i));
            layer = layer.child(shape_element(drawn, width, height, stroke_px, is_selected));
        }
        if let Some((_, draft)) = draft {
            let preview = draft.geometry().map(|geometry| CanvasShape {
                kind: draft.kind(),
                color: self.markup_color,
                geometry,
            });
            if let Some(preview) = preview {
                layer = layer.child(shape_element(&preview, width, height, stroke_px, false));
            }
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
/// pixels. Bounded shapes draw as bordered divs (rounded for the oval
/// family); strokes draw through the low-level path painter so diagonals
/// and polylines are faithful. Selected shapes gain the grab handles.
fn shape_element(
    shape: &CanvasShape,
    width: f64,
    height: f64,
    stroke_px: f32,
    selected: bool,
) -> AnyElement {
    let hex = color_hex(shape.color);
    let box_rect = |b: (f64, f64, f64, f64)| {
        (
            (b.0 * width) as f32,
            (b.1 * height) as f32,
            ((b.2 * width) as f32).max(1.),
            ((b.3 * height) as f32).max(1.),
        )
    };
    let element: AnyElement = match &shape.geometry {
        ShapeGeometry::Corners { .. }
            if matches!(shape.kind, ShapeKind::Rectangle | ShapeKind::Square) =>
        {
            let (x, y, w, h) = box_rect(shape.bounds());
            div()
                .absolute()
                .left(px(x))
                .top(px(y))
                .w(px(w))
                .h(px(h))
                .border_2()
                .border_color(gpui::rgb(hex))
                .when(selected, |el| el.bg(gpui::rgba((hex << 8) | 0x20)))
                .into_any_element()
        }
        ShapeGeometry::Corners { .. }
            if matches!(shape.kind, ShapeKind::Oval | ShapeKind::Circle) =>
        {
            let (x, y, w, h) = box_rect(shape.bounds());
            div()
                .absolute()
                .left(px(x))
                .top(px(y))
                .w(px(w))
                .h(px(h))
                .rounded_full()
                .border_2()
                .border_color(gpui::rgb(hex))
                .when(selected, |el| el.bg(gpui::rgba((hex << 8) | 0x20)))
                .into_any_element()
        }
        _ => {
            // Line, Arrow and Ink: one canvas painting every sub-path.
            let subpaths: Vec<Vec<(f64, f64)>> = match &shape.geometry {
                ShapeGeometry::Corners { from, to } => vec![vec![*from, *to]],
                ShapeGeometry::Ink { points } => vec![points.clone()],
            };
            let color = hex;
            canvas(
                move |_, _, _| {},
                move |bounds, _, window, _| {
                    let mut builder = gpui::PathBuilder::stroke(px(stroke_px));
                    for subpath in &subpaths {
                        for (i, p) in subpath.iter().enumerate() {
                            let pt = gpui::point(
                                bounds.origin.x + px((p.0 * width) as f32),
                                bounds.origin.y + px((p.1 * height) as f32),
                            );
                            if i == 0 {
                                builder.move_to(pt);
                            } else {
                                builder.line_to(pt);
                            }
                        }
                    }
                    if let Ok(path) = builder.build() {
                        window.paint_path(path, gpui::rgb(color));
                    }
                },
            )
            .absolute()
            .inset_0()
            .into_any_element()
        }
    };
    with_handles(element, shape, width, height, selected)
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
