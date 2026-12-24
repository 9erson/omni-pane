//! In-canvas selection (#449): rectangle, ellipse and lasso drags plus
//! click-based Instant Alpha over the canvas, with the selection acting as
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
use gpui::{AnyElement, App, Context, Pixels, Window, canvas, div, point, prelude::*, px};
use gpui_component::{ActiveTheme, Sizable as _};
use omni_core::image_selection::{DEFAULT_INSTANT_ALPHA_TOLERANCE, ImageSelection};

/// The selection tool currently armed on the canvas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SelectionTool {
    Rectangle,
    Ellipse,
    Lasso,
    InstantAlpha,
}

impl SelectionTool {
    /// The label the toolbar's tool button carries.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Rectangle => "Rect Select",
            Self::Ellipse => "Oval Select",
            Self::Lasso => "Lasso",
            Self::InstantAlpha => "Instant Alpha",
        }
    }

    fn command(self) -> ImageViewCommand {
        match self {
            Self::Rectangle => ImageViewCommand::SelectRectangle,
            Self::Ellipse => ImageViewCommand::SelectEllipse,
            Self::Lasso => ImageViewCommand::SelectLasso,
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
}

/// The viewer's selection state: the armed tool, the committed selection,
/// and any drag in flight.
pub(crate) struct SelectionSession {
    pub(crate) tool: Option<SelectionTool>,
    pub(crate) committed: Option<ImageSelection>,
    pub(crate) drag: Option<SelectionDrag>,
    /// An Instant Alpha flood is decoding pixels in the background.
    computing: bool,
}

impl Default for SelectionSession {
    fn default() -> Self {
        Self {
            tool: None,
            committed: None,
            drag: None,
            computing: false,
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
        self.selection = SelectionSession {
            tool: Some(tool),
            committed: self.selection.committed.take(),
            drag: None,
            computing: false,
        };
        self.editing = true;
        self.edit_notice = None;
        self.drag_last = None;
        window.focus(&self.shell.focus);
        cx.notify();
    }

    /// Esc semantics: a committed selection drops first; with none, the
    /// armed tool disarms. `false` when nothing is active, so Esc keeps
    /// falling through to other owners.
    pub(super) fn deselect(&mut self, cx: &mut Context<Self>) -> bool {
        if self.selection.committed.take().is_some() {
            cx.notify();
            return true;
        }
        if self.selection.tool.take().is_some() || self.selection.computing {
            self.selection.computing = false;
            self.selection.drag = None;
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
        if cut {
            self.apply_edit(
                omni_core::image_edit::ImageEditOp::ClearSelection(selection.clone()),
                window,
                cx,
            );
            self.selection.committed = None;
        }
        let Some(job) = self.pixel_job() else {
            return;
        };
        let edits = self.edits.clone();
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
            Some(SelectionTool::InstantAlpha) => self.commit_instant_alpha(at, cx),
            Some(SelectionTool::Rectangle | SelectionTool::Ellipse) => {
                self.selection.drag = Some(SelectionDrag::Box { anchor: at, to: at });
                cx.notify();
            }
            Some(SelectionTool::Lasso) => {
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
            None => {}
        }
        cx.notify();
    }

    /// Commit the drag: the live geometry becomes the selection, replacing
    /// whatever was there. Degenerate drags keep the previous selection.
    pub(super) fn selection_drag_end(&mut self, cx: &mut Context<Self>) {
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
                SelectionDrag::Freehand { points } => ImageSelection::polygon(points),
            };
            if let Some(selection) = committed {
                self.selection.committed = Some(selection);
            }
        }
        cx.notify();
    }

    /// Instant Alpha commits on the press: flood the shown pixels from the
    /// seed's color off the main thread; the resolved selection lands when
    /// the decode returns.
    fn commit_instant_alpha(&mut self, at: (f64, f64), cx: &mut Context<Self>) {
        if self.selection.computing {
            return;
        }
        let Some(job) = self.pixel_job() else {
            return;
        };
        let seed = (at.0.round().max(0.0) as u32, at.1.round().max(0.0) as u32);
        let tolerance = DEFAULT_INSTANT_ALPHA_TOLERANCE;
        let edits = self.edits.clone();
        self.selection.computing = true;
        cx.notify();
        let work = cx.background_executor().spawn(async move {
            let pixels = (job.decode)()?;
            let pixels = edits.apply_to_pixels(pixels, 1.0);
            Ok::<_, String>(ImageSelection::instant_alpha(seed, tolerance, &pixels))
        });
        cx.spawn(async move |this, cx| {
            let flooded = work.await;
            let _ = this.update(cx, |this, cx| {
                this.selection.computing = false;
                if let Ok(Some(selection)) = flooded {
                    this.selection.committed = Some(selection);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The selection outline, the live size readout and the Deselect
    /// control. Crop mode owns the canvas while it is open, so selection
    /// chrome yields to it.
    pub(super) fn selection_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.crop.is_some() {
            return None;
        }
        let dims = self.display_dimensions()?;
        let (iw, ih, vw, vh) = self.image_and_view_size();
        let (x, y, dw, dh) = self.zoom.displayed_rect(iw, ih, vw, vh);
        let (sx, sy) = (dw / f64::from(dims.0), dh / f64::from(dims.1));
        let to_window = |at: (f64, f64)| (px((x + at.0 * sx) as f32), px((y + at.1 * sy) as f32));
        let committed = self.selection.committed.as_ref();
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
        let readout = if self.selection.computing {
            "Sampling color…".to_owned()
        } else {
            bounds.map_or_else(
                || match self.selection.tool {
                    Some(SelectionTool::InstantAlpha) => {
                        "Click a color to select similar pixels".to_owned()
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
            .child(readout)
            .children(self.selection.committed.is_some().then(|| {
                gpui_component::button::Button::new("image-selection-deselect")
                    .xsmall()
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

use omni_core::image_edit::ImageEditOp as _;
