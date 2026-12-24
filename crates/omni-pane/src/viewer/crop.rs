//! In-canvas crop: drag a rectangle of any aspect on the image, then apply it
//! through the shell's sibling-writing transform runner. The selection is held
//! in displayed image pixels, so zooming and panning keep it on the image.

use super::{ImageView, px_f64};
use crate::commands::Command;
use crate::viewer_commands::{ImageViewCommand, ViewerCommand};
use gpui::{AnyElement, Context, Pixels, Point, Window, div, prelude::*, px};
use gpui_component::{
    ActiveTheme, Sizable,
    button::{Button, ButtonVariants as _},
};
use omni_core::image_view::drag_rect;
use omni_core::media_transforms::{CropRect, MediaPreset, convert_preset_applies};

/// Crop mode: the drag corners in displayed image pixels.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Crop {
    anchor: Option<(f64, f64)>,
    corner: Option<(f64, f64)>,
    dragging: bool,
}

impl ImageView {
    /// Whether this source can be cropped: the same rule as the presets.
    pub(super) fn can_crop(&self) -> bool {
        self.probed
            && self.error.is_none()
            && self.dimensions.is_some()
            && !self.svg_split
            && convert_preset_applies(&self.path, MediaPreset::CropSquare)
    }

    pub(super) fn start_crop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.can_crop() {
            // Return and Esc must have one owner.
            self.close_resize_dialog(window, cx);
            self.crop = Some(Crop::default());
            self.drag_last = None;
            window.focus(&self.shell.focus);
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

    /// The window point as displayed image pixels, unclamped.
    fn image_point(&self, point: Point<Pixels>) -> Option<(f64, f64)> {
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
        let at = self.image_point(point);
        if let Some(crop) = &mut self.crop {
            *crop = Crop {
                anchor: at,
                corner: at,
                dragging: true,
            };
            cx.notify();
        }
    }

    pub(super) fn crop_drag_move(&mut self, point: Point<Pixels>, cx: &mut Context<Self>) {
        let at = self.image_point(point);
        if let Some(crop) = &mut self.crop
            && crop.dragging
        {
            crop.corner = at;
            cx.notify();
        }
    }

    pub(super) fn crop_drag_end(&mut self) {
        if let Some(crop) = &mut self.crop {
            crop.dragging = false;
        }
    }

    /// The selection in displayed pixels.
    fn shown_selection(&self) -> Option<CropRect> {
        let crop = self.crop?;
        drag_rect(crop.anchor?, crop.corner?, self.display_dimensions()?)
    }

    /// The selection in the file's upright pixels, which Apply writes.
    pub(crate) fn crop_selection(&self) -> Option<CropRect> {
        let shown = self.shown_selection()?;
        Some(self.orientation.source_rect(shown, self.dimensions?))
    }

    pub(super) fn apply_crop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rect) = self.crop_selection() else {
            return;
        };
        self.cancel_crop(cx);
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

    /// The selection outline, the live size readout and Apply / Cancel.
    pub(super) fn crop_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.crop?;
        let selection = self.crop_selection();
        let outline =
            self.shown_selection()
                .zip(self.display_dimensions())
                .map(|(rect, (width, height))| {
                    let (iw, ih, vw, vh) = self.image_and_view_size();
                    let (x, y, dw, dh) = self.zoom.displayed_rect(iw, ih, vw, vh);
                    let (sx, sy) = (dw / f64::from(width), dh / f64::from(height));
                    div()
                        .absolute()
                        .left(px((x + f64::from(rect.x) * sx) as f32))
                        .top(px((y + f64::from(rect.y) * sy) as f32))
                        .w(px((f64::from(rect.width) * sx) as f32))
                        .h(px((f64::from(rect.height) * sy) as f32))
                        .border_2()
                        .border_color(cx.theme().primary)
                });
        let readout = selection.map_or_else(
            || "Drag to select".to_owned(),
            |rect| format!("{} × {} px", rect.width, rect.height),
        );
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
            .child(readout)
            .child(
                Button::new("image-crop-apply")
                    .xsmall()
                    .primary()
                    .label("Crop")
                    .on_click(cx.listener(|this, _, window, cx| this.apply_crop(window, cx))),
            )
            .child(
                Button::new("image-crop-cancel")
                    .xsmall()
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
