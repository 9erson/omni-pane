//! In-canvas selection (#449): rectangle, ellipse, lasso and Smart Lasso
//! drags plus press-and-drag Instant Alpha over the canvas, with the selection acting as
//! an operating state — invert, copy/cut pixels, delete to transparency,
//! crop to selection through the #448 crop seam, zoom to selection, and
//! Esc to deselect. Geometry lives in displayed image pixels — the same
//! space the crop and clear ops land in.
//!
//! The selection itself is transient viewer state: undo/redo never records
//! it, and a history change invalidates it because the pixels it was drawn
//! on are gone. Only the destructive verbs that consume it record steps.

use super::{ImageView, px_f64};
use crate::commands::Command;
use crate::viewer_commands::{ImageViewCommand, ViewerCommand};
use gpui::{
    AnyElement, App, Context, Pixels, RenderImage, Window, canvas, div, img, point, prelude::*, px,
};
use gpui_component::ActiveTheme;
use image::RgbaImage;
use omni_core::image_selection::{DEFAULT_INSTANT_ALPHA_TOLERANCE, ImageSelection, drag_tolerance};
use std::sync::Arc;

#[cfg(test)]
use omni_core::image_selection::SelectionMask;

/// How far, in screen pixels, Smart Lasso looks for an edge.
const SNAP_REACH: f64 = 10.0;
/// The longest side of the Instant Alpha tint raster.
const TINT_SIDE: u32 = 1024;

/// The selection tool currently armed on the canvas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SelectionTool {
    Rectangle,
    Ellipse,
    Lasso,
    SmartLasso,
    InstantAlpha,
}

impl SelectionTool {
    #[cfg(test)]
    /// The label the toolbar's tool button carries.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Rectangle => "Rect Select",
            Self::Ellipse => "Oval Select",
            Self::Lasso => "Lasso",
            Self::SmartLasso => "Smart Lasso",
            Self::InstantAlpha => "Instant Alpha",
        }
    }

    pub(super) fn command(self) -> ImageViewCommand {
        match self {
            Self::Rectangle => ImageViewCommand::SelectRectangle,
            Self::Ellipse => ImageViewCommand::SelectEllipse,
            Self::Lasso => ImageViewCommand::SelectLasso,
            Self::SmartLasso => ImageViewCommand::SelectSmartLasso,
            Self::InstantAlpha => ImageViewCommand::SelectInstantAlpha,
        }
    }
}

/// What an active drag is drawing.
#[derive(Clone, Debug)]
pub(crate) enum SelectionDrag {
    /// A rect/ellipse drag between the press anchor and the moving corner.
    Box { anchor: (f64, f64), to: (f64, f64) },
    /// A freehand lasso path so far.
    Freehand { points: Vec<(f64, f64)> },
    /// An Instant Alpha press: dragging away from it sets the tolerance.
    Alpha(AlphaDrag),
}

#[derive(Clone, Debug)]
pub(crate) struct AlphaDrag {
    seed: (u32, u32),
    origin: gpui::Point<Pixels>,
    tolerance: u8,
    released: bool,
    /// The edited pixels, decoded once per press.
    pixels: Option<Arc<RgbaImage>>,
    flooding: bool,
    /// The newest flood and the tolerance it ran at.
    preview: Option<(u8, Flood)>,
}

/// An Instant Alpha result and the tint that shows its pixels.
#[derive(Clone, Debug)]
pub(crate) struct Flood {
    selection: ImageSelection,
    tint: Arc<RenderImage>,
}

/// The viewer's selection state: the armed tool, the committed selection,
/// and any drag in flight.
pub(crate) struct SelectionSession {
    pub(crate) tool: Option<SelectionTool>,
    pub(crate) committed: Option<ImageSelection>,
    pub(crate) drag: Option<SelectionDrag>,
    /// The tint over the committed Instant Alpha pixels.
    pub(crate) tint: Option<Arc<RenderImage>>,
    /// Every tint that may still hold a texture, for `sweep_tints`.
    made: Vec<Arc<RenderImage>>,
    /// A Smart Lasso outline is snapping in the background.
    snapping: bool,
    /// Moves whenever a gesture starts or is abandoned, so late background
    /// results are dropped.
    generation: u64,
}

impl Default for SelectionSession {
    fn default() -> Self {
        Self {
            tool: None,
            committed: None,
            drag: None,
            tint: None,
            made: Vec::new(),
            snapping: false,
            generation: 0,
        }
    }
}

impl SelectionSession {
    /// The live drag's rectangle, when drawing a box or ellipse.
    fn live_rect(&self) -> Option<omni_core::media_transforms::CropRect> {
        match self.drag {
            Some(SelectionDrag::Box { anchor, to }) => {
                let dims = (u32::MAX, u32::MAX);
                omni_core::image_edit::drag_new_crop(
                    anchor,
                    to,
                    omni_core::image_edit::CropAspect::Free,
                    dims,
                )
            }
            _ => None,
        }
    }

    /// Abandon the drag and any background work it started.
    pub(super) fn cancel_gesture(&mut self) {
        self.drag = None;
        self.snapping = false;
        self.generation += 1;
    }

    fn alpha(&self) -> Option<&AlphaDrag> {
        match &self.drag {
            Some(SelectionDrag::Alpha(alpha)) => Some(alpha),
            _ => None,
        }
    }

    /// The live lasso path, when drawing one.
    fn live_points(&self) -> Option<&[(f64, f64)]> {
        match &self.drag {
            Some(SelectionDrag::Freehand { points }) => Some(points),
            _ => None,
        }
    }
}

impl ImageView {
    /// Whether the selection tools apply: the same honest-save gate as the
    /// other pixel edits, plus a full-resolution decode — selections on a
    /// downscaled preview would not line up with the pixels the ops land
    /// in.
    pub(super) fn can_select(&self) -> bool {
        self.can_edit_pixels() && !self.is_large && !self.is_native_decoded
    }

    /// Release the textures of tints no longer on the canvas.
    pub(super) fn sweep_tints(&mut self, cx: &mut App) {
        let preview = self.selection.alpha().and_then(|a| a.preview.as_ref());
        let shown = [
            self.selection.tint.clone(),
            preview.map(|p| p.1.tint.clone()),
        ];
        self.selection.made.retain(|tint| {
            let keep = shown.iter().flatten().any(|shown| Arc::ptr_eq(shown, tint));
            if !keep {
                cx.drop_image(tint.clone(), None);
            }
            keep
        });
    }

    /// Whether a selection is committed on the canvas.
    pub(crate) fn selection_active(&self) -> bool {
        self.selection.committed.is_some()
    }

    /// Arm a selection tool: crop mode closes (Return and Esc keep one
    /// owner), the Edit toolbar reveals, and canvas drags start drawing.
    pub(super) fn start_selection(
        &mut self,
        tool: SelectionTool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_select() {
            return;
        }
        self.cancel_crop(cx);
        self.close_live_text(cx);
        // Markup (#454) yields the canvas to the selection tool like every
        // other tool.
        self.cancel_markup_tool(cx);
        self.selection.cancel_gesture();
        self.selection.tool = Some(tool);
        self.editing = true;
        self.edit_notice = None;
        self.drag_last = None;
        window.focus(&self.shell.focus, cx);
        cx.notify();
    }

    /// Esc semantics: a gesture in progress is abandoned first; then a
    /// committed selection drops; with none, the
    /// armed tool disarms. `false` when nothing is active, so Esc keeps
    /// falling through to other owners.
    pub(super) fn deselect(&mut self, cx: &mut Context<Self>) -> bool {
        if self.selection.drag.is_some() || self.selection.snapping {
            self.selection.cancel_gesture();
            cx.notify();
            return true;
        }
        if self.selection.committed.take().is_some() {
            self.selection.tint = None;
            cx.notify();
            return true;
        }
        if self.selection.tool.take().is_some() {
            cx.notify();
            return true;
        }
        false
    }

    /// Invert the committed selection: everything it was not becomes the
    /// selection. Transient state; no edit is recorded.
    pub(super) fn invert_selection(&mut self, cx: &mut Context<Self>) {
        if let Some(selection) = &mut self.selection.committed {
            selection.invert();
            cx.notify();
        }
    }

    /// Clear the selected pixels to transparency as one undoable edit, then
    /// drop the selection (its pixels are gone).
    pub(super) fn delete_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(selection) = self.selection.committed.clone() else {
            return;
        };
        self.apply_edit(
            omni_core::image_edit::ImageEditOp::ClearSelection(selection),
            window,
            cx,
        );
        self.selection.committed = None;
    }

    /// Put the selected pixels on the clipboard. With `cut`, the clearing
    /// records first (synchronously undoable); the extracted pixels arrive
    /// when the background decode finishes and land in the system clipboard
    /// and the tab's session clipboard — never in any file.
    pub(super) fn copy_selection(
        &mut self,
        cut: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(selection) = self.selection.committed.clone() else {
            return;
        };
        let Some(job) = self.pixel_job() else {
            return;
        };
        let edits = self.edits.clone();
        if cut {
            self.apply_edit(
                omni_core::image_edit::ImageEditOp::ClearSelection(selection.clone()),
                window,
                cx,
            );
            self.selection.committed = None;
        }
        let work = cx.background_executor().spawn(async move {
            let pixels = (job.decode)()?;
            let pixels = edits.apply_to_pixels(pixels, 1.0);
            Ok::<_, String>(selection.extract_pixels(&pixels))
        });
        cx.spawn_in(window, async move |weak, cx| {
            let extracted = work.await;
            let _ = weak.update_in(cx, |this, _window, cx| match extracted {
                Ok(pixels) => {
                    // Session memory only: nothing is written to disk.
                    this.selection_clipboard = Some(pixels.clone());
                    if let Ok(png) = omni_core::media_transforms::encode_png(pixels) {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_image(
                            &gpui::Image::from_bytes(gpui::ImageFormat::Png, png),
                        ));
                    }
                }
                Err(reason) => {
                    this.edit_notice = Some(format!("Copy failed: {reason}"));
                }
                #[allow(unreachable_patterns)]
                _ => {}
            });
        })
        .detach();
    }

    /// Commit the selection's bounding box through the #448 crop seam as
    /// one undoable crop, then drop the selection (the canvas it was drawn
    /// on is gone).
    pub(super) fn crop_to_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(selection) = &self.selection.committed else {
            return;
        };
        let Some(dims) = self.display_dimensions() else {
            return;
        };
        let bounds = selection.bounds(dims);
        self.commit_crop(bounds, window, cx);
        self.selection.committed = None;
    }

    /// The committed selection's bounding box, for the overlay and tests.
    #[cfg(test)]
    pub(crate) fn selection_bounds(&self) -> Option<omni_core::media_transforms::CropRect> {
        let dims = self.display_dimensions()?;
        self.selection.committed.as_ref().map(|s| s.bounds(dims))
    }

    #[cfg(test)]
    pub(crate) fn instant_alpha_tolerance(&self) -> Option<u8> {
        match self.selection.committed.as_ref()?.mask() {
            SelectionMask::Color { tolerance, .. } => Some(*tolerance),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn selection_is_inverted(&self) -> bool {
        self.selection
            .committed
            .as_ref()
            .is_some_and(ImageSelection::is_inverted)
    }

    #[cfg(test)]
    pub(crate) fn armed_selection_tool(&self) -> Option<&'static str> {
        self.selection.tool.as_ref().map(|tool| tool.label())
    }

    /// The window point as displayed image pixels — shared with the crop
    /// overlay's mapping.
    pub(super) fn selection_drag_start(
        &mut self,
        point: gpui::Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(at) = self.image_point(point) else {
            return;
        };
        match self.selection.tool {
            Some(SelectionTool::InstantAlpha) => self.press_instant_alpha(point, at, cx),
            Some(SelectionTool::Rectangle | SelectionTool::Ellipse) => {
                self.selection.drag = Some(SelectionDrag::Box { anchor: at, to: at });
                cx.notify();
            }
            Some(SelectionTool::Lasso | SelectionTool::SmartLasso) => {
                self.selection.drag = Some(SelectionDrag::Freehand { points: vec![at] });
                cx.notify();
            }
            None => {}
        }
    }

    pub(super) fn selection_drag_move(
        &mut self,
        point: gpui::Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        if let Some(SelectionDrag::Alpha(alpha)) = &mut self.selection.drag {
            if !alpha.released {
                let moved = point - alpha.origin;
                alpha.tolerance = drag_tolerance(px_f64(moved.x), px_f64(moved.y));
                self.flood_alpha(cx);
                cx.notify();
            }
            return;
        }
        let Some(at) = self.image_point(point) else {
            return;
        };
        let Some(dims) = self.display_dimensions() else {
            return;
        };
        match self.selection.drag {
            Some(SelectionDrag::Box { anchor, .. }) => {
                self.selection.drag = Some(SelectionDrag::Box { anchor, to: at });
            }
            Some(SelectionDrag::Freehand { ref mut points }) => {
                // Clamp the freehand path onto the image.
                let last = *points.last().unwrap_or(&(at.0, at.1));
                if (at.0 - last.0).abs() > 0.5 || (at.1 - last.1).abs() > 0.5 {
                    points.push((
                        at.0.clamp(0.0, f64::from(dims.0)),
                        at.1.clamp(0.0, f64::from(dims.1)),
                    ));
                }
            }
            Some(SelectionDrag::Alpha(_)) | None => {}
        }
        cx.notify();
    }

    /// Commit the drag: the live geometry becomes the selection, replacing
    /// whatever was there. Degenerate drags keep the previous selection.
    pub(super) fn selection_drag_end(&mut self, cx: &mut Context<Self>) {
        if let Some(SelectionDrag::Alpha(alpha)) = &mut self.selection.drag {
            // Commits now, or when the flood at this tolerance lands.
            alpha.released = true;
            self.finish_alpha(cx);
            return;
        }
        let tool = self.selection.tool;
        let drag = self.selection.drag.take();
        if let (Some(tool), Some(drag)) = (tool, drag) {
            let dims = self.display_dimensions().unwrap_or((0, 0));
            let committed = match drag {
                SelectionDrag::Box { anchor, to } => {
                    let rect = omni_core::image_edit::drag_new_crop(
                        anchor,
                        to,
                        omni_core::image_edit::CropAspect::Free,
                        dims,
                    );
                    match tool {
                        SelectionTool::Rectangle => rect.and_then(ImageSelection::rectangle),
                        SelectionTool::Ellipse => rect.and_then(ImageSelection::ellipse),
                        _ => None,
                    }
                }
                SelectionDrag::Freehand { points } if tool == SelectionTool::SmartLasso => {
                    self.snap_lasso(points, cx);
                    None
                }
                SelectionDrag::Freehand { points } => ImageSelection::polygon(points),
                SelectionDrag::Alpha(_) => None,
            };
            if let Some(selection) = committed {
                self.selection.committed = Some(selection);
                self.selection.tint = None;
            }
        }
        cx.notify();
    }

    /// Snap a finished Smart Lasso path to the shown pixels' edges off the
    /// main thread. A path too short to select anything is ignored.
    fn snap_lasso(&mut self, points: Vec<(f64, f64)>, cx: &mut Context<Self>) {
        if points.len() < 3 {
            return;
        }
        let (Some(job), Some(dims)) = (self.pixel_job(), self.display_dimensions()) else {
            return;
        };
        let (iw, ih, vw, vh) = self.image_and_view_size();
        let (_, _, dw, _) = self.zoom.displayed_rect(iw, ih, vw, vh);
        let radius = (SNAP_REACH * f64::from(dims.0) / dw.max(1.0))
            .round()
            .clamp(3.0, 32.0) as u32;
        let edits = self.edits.clone();
        self.selection.cancel_gesture();
        self.selection.snapping = true;
        let generation = self.selection.generation;
        let work = cx.background_executor().spawn(async move {
            let pixels = edits.apply_to_pixels((job.decode)()?, 1.0);
            let outline = omni_core::smart_lasso::snap(&pixels, &points, radius);
            Ok::<_, String>(ImageSelection::polygon(outline))
        });
        cx.spawn(async move |this, cx| {
            let snapped = work.await;
            let _ = this.update(cx, |this, cx| {
                if this.selection.generation != generation {
                    return;
                }
                this.selection.snapping = false;
                if let Ok(Some(selection)) = snapped {
                    this.selection.committed = Some(selection);
                    this.selection.tint = None;
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Instant Alpha starts on the press: decode the shown pixels once, then
    /// flood from the seed as the drag moves the tolerance.
    fn press_instant_alpha(
        &mut self,
        origin: gpui::Point<Pixels>,
        at: (f64, f64),
        cx: &mut Context<Self>,
    ) {
        let Some(job) = self.pixel_job() else {
            return;
        };
        self.selection.cancel_gesture();
        self.selection.committed = None;
        self.selection.tint = None;
        self.sweep_tints(cx);
        self.selection.drag = Some(SelectionDrag::Alpha(AlphaDrag {
            seed: (at.0.round().max(0.0) as u32, at.1.round().max(0.0) as u32),
            origin,
            tolerance: DEFAULT_INSTANT_ALPHA_TOLERANCE,
            released: false,
            pixels: None,
            flooding: false,
            preview: None,
        }));
        cx.notify();
        let generation = self.selection.generation;
        let edits = self.edits.clone();
        let work = cx.background_executor().spawn(async move {
            Ok::<_, String>(Arc::new(edits.apply_to_pixels((job.decode)()?, 1.0)))
        });
        cx.spawn(async move |this, cx| {
            let decoded = work.await;
            let _ = this.update(cx, |this, cx| {
                if this.selection.generation != generation {
                    return;
                }
                match (decoded, &mut this.selection.drag) {
                    (Ok(pixels), Some(SelectionDrag::Alpha(alpha))) => {
                        alpha.pixels = Some(pixels);
                        this.flood_alpha(cx);
                    }
                    _ => this.selection.drag = None,
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Flood at the drag's current tolerance. One flood runs at a time;
    /// moves made meanwhile are picked up when it lands.
    fn flood_alpha(&mut self, cx: &mut Context<Self>) {
        let generation = self.selection.generation;
        let Some(SelectionDrag::Alpha(alpha)) = &mut self.selection.drag else {
            return;
        };
        let tolerance = alpha.tolerance;
        let current = alpha.preview.as_ref().is_some_and(|p| p.0 == tolerance);
        let Some(pixels) = alpha.pixels.clone() else {
            return;
        };
        if alpha.flooding || current {
            return;
        }
        alpha.flooding = true;
        let seed = alpha.seed;
        let work = cx.background_executor().spawn(async move {
            ImageSelection::instant_alpha(seed, tolerance, &pixels).map(|selection| Flood {
                tint: tint(&selection, &pixels),
                selection,
            })
        });
        cx.spawn(async move |this, cx| {
            let flood = work.await;
            let _ = this.update(cx, |this, cx| {
                if this.selection.generation != generation {
                    return;
                }
                match (flood, &mut this.selection.drag) {
                    (Some(flood), Some(SelectionDrag::Alpha(alpha))) => {
                        alpha.flooding = false;
                        this.selection.made.push(flood.tint.clone());
                        alpha.preview = Some((tolerance, flood));
                        this.flood_alpha(cx);
                        this.finish_alpha(cx);
                        this.sweep_tints(cx);
                    }
                    // The seed was off the image.
                    _ => this.selection.drag = None,
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Commit a released Instant Alpha drag once its flood is current.
    fn finish_alpha(&mut self, cx: &mut Context<Self>) {
        let ready = self.selection.alpha().is_some_and(|alpha| {
            alpha.released
                && alpha
                    .preview
                    .as_ref()
                    .is_some_and(|p| p.0 == alpha.tolerance)
        });
        if !ready {
            return;
        }
        if let Some(SelectionDrag::Alpha(alpha)) = self.selection.drag.take()
            && let Some((_, flood)) = alpha.preview
        {
            self.selection.committed = Some(flood.selection);
            self.selection.tint = Some(flood.tint);
            cx.notify();
        }
    }

    /// The selection outline, the live size readout and the Deselect
    /// control. Crop mode owns the canvas while it is open, so selection
    /// chrome yields to it.
    pub(super) fn selection_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.crop.is_some() {
            return None;
        }
        // Nothing to show or say until a tool is armed or a region exists.
        if self.selection.tool.is_none()
            && self.selection.committed.is_none()
            && self.selection.drag.is_none()
            && !self.selection.snapping
        {
            return None;
        }
        let dims = self.display_dimensions()?;
        let (iw, ih, vw, vh) = self.image_and_view_size();
        let (x, y, dw, dh) = self.zoom.displayed_rect(iw, ih, vw, vh);
        let (sx, sy) = (dw / f64::from(dims.0), dh / f64::from(dims.1));
        let to_window = |at: (f64, f64)| (px((x + at.0 * sx) as f32), px((y + at.1 * sy) as f32));
        let alpha = self.selection.alpha();
        let preview = alpha.and_then(|a| a.preview.as_ref()).map(|p| &p.1);
        let committed = preview
            .map(|flood| &flood.selection)
            .or(self.selection.committed.as_ref());
        let tint = preview
            .map(|flood| flood.tint.clone())
            .or_else(|| self.selection.tint.clone())
            .zip(committed.filter(|s| !s.is_inverted()))
            .map(|(tint, selection)| {
                let bounds = selection.bounds(dims);
                let (left, top) = to_window((f64::from(bounds.x), f64::from(bounds.y)));
                img(tint)
                    .absolute()
                    .left(left)
                    .top(top)
                    .w(px((f64::from(bounds.width) * sx) as f32))
                    .h(px((f64::from(bounds.height) * sy) as f32))
            });
        let live_rect = self.selection.live_rect();
        let bounds = live_rect.or_else(|| committed.map(|s| s.bounds(dims)));
        let outline = bounds.map(|bounds| {
            let (left, top) = to_window((f64::from(bounds.x), f64::from(bounds.y)));
            let ellipse = matches!(
                committed.map(|s| s.mask()),
                Some(omni_core::image_selection::SelectionMask::Ellipse { .. })
            ) && live_rect.is_none();
            div()
                .absolute()
                .left(left)
                .top(top)
                .w(px((f64::from(bounds.width) * sx) as f32))
                .h(px((f64::from(bounds.height) * sy) as f32))
                .border_2()
                .border_color(cx.theme().primary)
                .when(ellipse, |d| d.rounded_full())
        });
        // The lasso draws its actual path (live or committed) instead of a
        // bounding box.
        let points: Vec<(f64, f64)> = if let Some(live) = self.selection.live_points() {
            live.to_vec()
        } else if let Some(omni_core::image_selection::SelectionMask::Polygon { points }) =
            committed.map(|s| s.mask().clone())
        {
            points
                .iter()
                .map(|(x, y)| (f64::from(*x), f64::from(*y)))
                .collect()
        } else {
            Vec::new()
        };
        let path = (!points.is_empty()).then(|| {
            let window_points: Vec<gpui::Point<Pixels>> = points
                .iter()
                .map(|p| to_window(*p))
                .map(|(x, y)| point(x, y))
                .collect();
            let color = cx.theme().primary;
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _: &mut App| {
                    // The path points are surface-local; the canvas bounds
                    // lift them into window coordinates.
                    let mut builder = gpui::PathBuilder::stroke(px(1.5));
                    for (index, at) in window_points.iter().enumerate() {
                        let at = point(bounds.origin.x + at.x, bounds.origin.y + at.y);
                        if index == 0 {
                            builder.move_to(at);
                        } else {
                            builder.line_to(at);
                        }
                    }
                    builder.close();
                    if let Ok(path) = builder.build() {
                        window.paint_path(path, color);
                    }
                },
            )
            .absolute()
            .inset_0()
        });
        let readout = if let Some(alpha) = alpha {
            format!("Tolerance {}", alpha.tolerance)
        } else if self.selection.snapping {
            "Snapping to edges…".to_owned()
        } else {
            bounds.map_or_else(
                || match self.selection.tool {
                    Some(SelectionTool::InstantAlpha) => {
                        "Click a color; drag to adjust tolerance".to_owned()
                    }
                    _ => "Drag to select".to_owned(),
                },
                |bounds| format!("{} × {} px", bounds.width, bounds.height),
            )
        };
        let run = self.shell.workspace_run.clone();
        let bar = div()
            .id("image-selection-bar")
            .occlude()
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().popover)
            .text_size(px(13.))
            .child(gpui::text!(readout))
            .children(self.selection.committed.is_some().then(|| {
                crate::ui::labeled_button("image-selection-deselect", gpui_component::Size::XSmall)
                    .label("Deselect")
                    .on_click(move |_, window, cx| {
                        if let Some(run) = &run {
                            let command = Command::Viewer(ViewerCommand::Image(
                                ImageViewCommand::DeselectSelection,
                            ));
                            let run = run.clone();
                            window.defer(cx, move |window, cx| run(command, window, cx));
                        }
                    })
            }));
        Some(
            div()
                .absolute()
                .inset_0()
                .cursor_crosshair()
                .children(tint)
                .children(outline)
                .children(path)
                .child(
                    div()
                        .absolute()
                        .top_2()
                        .left_0()
                        .right_0()
                        .flex()
                        .justify_center()
                        .child(bar),
                )
                .into_any_element(),
        )
    }
}

/// An accent wash over exactly the selected pixels, sized down for huge
/// regions.
fn tint(selection: &ImageSelection, pixels: &RgbaImage) -> Arc<RenderImage> {
    let region = selection.region(pixels);
    let bounds = region.bounds;
    let step = bounds.width.max(bounds.height).div_ceil(TINT_SIDE).max(1);
    let wash = RgbaImage::from_fn(
        bounds.width.div_ceil(step),
        bounds.height.div_ceil(step),
        |x, y| {
            let inside = region.contains(bounds.x + x * step, bounds.y + y * step);
            image::Rgba([255, 45, 85, if inside { 110 } else { 0 }])
        },
    );
    super::rgba_to_render_image(wash)
}
