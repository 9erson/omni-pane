//! In-canvas crop (#448): a rectangle with draggable corner and edge
//! handles over the canvas, optionally aspect-locked to the original image.
//! The rectangle lives in displayed image pixels — the same space the crop
//! op lands in — so zooming and panning keep it on the image, and commit
//! records one undoable edit-session step like a view turn.

use super::{ImageView, px_f64};
use crate::commands::Command;
use crate::viewer_commands::{ImageViewCommand, ViewerCommand};
use gpui::{AnyElement, Context, Pixels, Point, Window, div, prelude::*, px};
use gpui_component::{ActiveTheme, button::ButtonVariants as _};
use omni_core::image_edit::{
    CropAspect, CropHandle, SavePlan, drag_crop_handle, drag_new_crop, hit_test_crop_handle,
    save_plan, translate_crop,
};
use omni_core::media_transforms::CropRect;

/// How close a press must land on a handle to grab it, in image pixels.
const GRAB_TOLERANCE_PX: f64 = 10.0;

/// What an active drag is doing to the rectangle.
#[derive(Clone, Copy, Debug)]
enum CropDrag {
    /// Drawing a fresh rectangle from a press outside the current one.
    New { anchor: (f64, f64) },
    /// Resizing from a grabbed corner or edge handle.
    Handle(CropHandle),
    /// Moving the whole rectangle from a grab point.
    Move { from: (f64, f64) },
}

/// Crop mode: the rectangle in displayed image pixels, plus the aspect
/// constraint its drags honor.
pub(crate) struct Crop {
    rect: Option<CropRect>,
    drag: Option<CropDrag>,
    aspect: CropAspect,
}

impl Default for Crop {
    fn default() -> Self {
        Self {
            rect: None,
            drag: None,
            aspect: CropAspect::Free,
        }
    }
}

impl Crop {
    /// The live rectangle.
    fn rect(&self) -> Option<CropRect> {
        self.rect
    }
}

impl ImageView {
    /// Whether this source can be cropped: a static raster the edit session
    /// can save in place, so the recorded op always has an honest save path.
    pub(super) fn can_crop(&self) -> bool {
        self.can_edit_pixels()
    }

    pub(super) fn start_crop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.can_crop() {
            // The rectangle starts as the whole image: every handle sits on
            // an edge, and dragging any of them cuts inward.
            self.crop = self.display_dimensions().map(|(w, h)| Crop {
                rect: Some(CropRect {
                    x: 0,
                    y: 0,
                    width: w,
                    height: h,
                }),
                drag: None,
                aspect: CropAspect::Free,
            });
            // Return and Esc must have one owner. Markup (#454) yields the
            // canvas to crop mode like every other tool.
            self.cancel_markup_tool(cx);
            self.close_resize_dialog(window, cx);
            self.drag_last = None;
            window.focus(&self.shell.focus, cx);
            cx.notify();
        }
    }

    pub(super) fn cancel_crop(&mut self, cx: &mut Context<Self>) -> bool {
        let cancelled = self.crop.take().is_some();
        if cancelled {
            cx.notify();
        }
        cancelled
    }

    /// The window point as displayed image pixels, unclamped. Shared by the
    /// crop and selection overlays, whose geometry lives in the same space.
    pub(super) fn image_point(&self, point: Point<Pixels>) -> Option<(f64, f64)> {
        let shown = self.display_dimensions()?;
        let (iw, ih, vw, vh) = self.image_and_view_size();
        let (x, y, dw, dh) = self.zoom.displayed_rect(iw, ih, vw, vh);
        let local = point - self.viewport_bounds.origin;
        Some((
            (px_f64(local.x) - x) * f64::from(shown.0) / dw.max(1.0),
            (px_f64(local.y) - y) * f64::from(shown.1) / dh.max(1.0),
        ))
    }

    pub(super) fn crop_drag_start(&mut self, point: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(at) = self.image_point(point) else {
            return;
        };
        if let Some(crop) = &mut self.crop {
            let grabbed = crop
                .rect
                .and_then(|rect| hit_test_crop_handle(rect, at, GRAB_TOLERANCE_PX));
            crop.drag = match grabbed {
                Some(CropHandle::Move) => Some(CropDrag::Move { from: at }),
                Some(handle) => Some(CropDrag::Handle(handle)),
                None => Some(CropDrag::New { anchor: at }),
            };
            cx.notify();
        }
    }

    pub(super) fn crop_drag_move(&mut self, point: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(at) = self.image_point(point) else {
            return;
        };
        let Some(dims) = self.display_dimensions() else {
            return;
        };
        if let Some(crop) = &mut self.crop {
            match crop.drag {
                Some(CropDrag::New { anchor }) => {
                    crop.rect = drag_new_crop(anchor, at, crop.aspect, dims);
                }
                Some(CropDrag::Handle(handle)) => {
                    if let Some(rect) = crop.rect {
                        crop.rect = drag_crop_handle(rect, handle, at, crop.aspect, dims);
                    }
                }
                Some(CropDrag::Move { from }) => {
                    if let Some(rect) = crop.rect {
                        crop.rect = Some(translate_crop(rect, from, at, dims));
                    }
                }
                None => {}
            }
            cx.notify();
        }
    }

    pub(super) fn crop_drag_end(&mut self) {
        if let Some(crop) = &mut self.crop {
            crop.drag = None;
        }
    }

    /// The live crop rectangle in displayed pixels — the space the crop op
    /// records, so this is both the overlay's geometry and the commit's.
    pub(crate) fn crop_selection(&self) -> Option<CropRect> {
        self.crop.as_ref().and_then(Crop::rect)
    }

    pub(super) fn apply_crop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rect) = self.crop_selection() else {
            return;
        };
        let command = Command::Viewer(ViewerCommand::Image(ImageViewCommand::ApplyCrop {
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: rect.height,
        }));
        if let Some(run) = self.shell.workspace_run.clone() {
            window.defer(cx, move |window, cx| run(command, window, cx));
        }
    }

    /// Cycle the open crop rectangle between freeform and the original
    /// image's aspect ratio (#448).
    pub(super) fn cycle_crop_aspect(&mut self, cx: &mut Context<Self>) {
        let lock = self
            .crop
            .as_ref()
            .map(|crop| crop.aspect.ratio().is_none())
            .unwrap_or(false);
        if lock
            && let Some((w, h)) = self.display_dimensions()
            && let Some(crop) = &mut self.crop
        {
            crop.aspect = CropAspect::Ratio(f64::from(w) / f64::from(h));
        } else if let Some(crop) = &mut self.crop {
            crop.aspect = CropAspect::Free;
        }
        cx.notify();
    }

    /// The window point over the displayed image pixel `at`.
    #[cfg(test)]
    pub(crate) fn window_point(&self, at: (f64, f64)) -> Point<Pixels> {
        let shown = self.display_dimensions().expect("loaded");
        let (iw, ih, vw, vh) = self.image_and_view_size();
        let (x, y, dw, dh) = self.zoom.displayed_rect(iw, ih, vw, vh);
        self.viewport_bounds.origin
            + gpui::point(
                px((x + at.0 * dw / f64::from(shown.0)) as f32),
                px((y + at.1 * dh / f64::from(shown.1)) as f32),
            )
    }

    #[cfg(test)]
    pub(crate) fn cropping(&self) -> bool {
        self.crop.is_some()
    }

    #[cfg(test)]
    pub(crate) fn crop_aspect_label(&self) -> &'static str {
        self.crop
            .as_ref()
            .map(|crop| crop.aspect.label())
            .unwrap_or("")
    }

    /// The rectangle outline, its eight drag handles, the live size readout
    /// and the aspect / Apply / Cancel controls.
    pub(super) fn crop_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let crop = self.crop.as_ref()?;
        let dims = self.display_dimensions()?;
        let (iw, ih, vw, vh) = self.image_and_view_size();
        let (x, y, dw, dh) = self.zoom.displayed_rect(iw, ih, vw, vh);
        let (sx, sy) = (dw / f64::from(dims.0), dh / f64::from(dims.1));
        let to_window = |at: (f64, f64)| (px((x + at.0 * sx) as f32), px((y + at.1 * sy) as f32));
        let rect = crop.rect;
        let outline = rect.map(|rect| {
            let (left, top) = to_window((f64::from(rect.x), f64::from(rect.y)));
            div()
                .absolute()
                .left(left)
                .top(top)
                .w(px((f64::from(rect.width) * sx) as f32))
                .h(px((f64::from(rect.height) * sy) as f32))
                .border_2()
                .border_color(cx.theme().primary)
        });
        let handles = rect
            .map(|rect| {
                let right = f64::from(rect.x + rect.width);
                let bottom = f64::from(rect.y + rect.height);
                [
                    (f64::from(rect.x), f64::from(rect.y)),
                    ((f64::from(rect.x) + right) / 2.0, f64::from(rect.y)),
                    (right, f64::from(rect.y)),
                    (right, (f64::from(rect.y) + bottom) / 2.0),
                    (right, bottom),
                    ((f64::from(rect.x) + right) / 2.0, bottom),
                    (f64::from(rect.x), bottom),
                    (f64::from(rect.x), (f64::from(rect.y) + bottom) / 2.0),
                ]
            })
            .unwrap_or_default()
            .into_iter()
            .map(|(hx, hy)| {
                let (left, top) = to_window((hx, hy));
                div()
                    .absolute()
                    .left(left)
                    .top(top)
                    .size(px(8.))
                    .ml(px(-4.))
                    .mt(px(-4.))
                    .rounded_sm()
                    .bg(cx.theme().primary)
                    .border_1()
                    .border_color(cx.theme().background)
            });
        let readout = rect.map_or_else(
            || "Drag to select".to_owned(),
            |rect| format!("{} × {} px", rect.width, rect.height),
        );
        let aspect_label = crop.aspect.label();
        let bar = div()
            .id("image-crop-bar")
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
            .child(
                crate::ui::labeled_button("image-crop-aspect", gpui_component::Size::XSmall)
                    .label(aspect_label)
                    .accessibility_label(format!("Aspect ratio: {aspect_label}"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.cycle_crop_aspect(cx);
                    })),
            )
            .child(
                crate::ui::labeled_button("image-crop-apply", gpui_component::Size::XSmall)
                    .primary()
                    .label("Crop")
                    .on_click(cx.listener(|this, _, window, cx| this.apply_crop(window, cx))),
            )
            .child(
                crate::ui::labeled_button("image-crop-cancel", gpui_component::Size::XSmall)
                    .label("Cancel")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.cancel_crop(cx);
                    })),
            );
        Some(
            div()
                .absolute()
                .inset_0()
                .cursor_crosshair()
                .children(outline)
                .children(handles)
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
