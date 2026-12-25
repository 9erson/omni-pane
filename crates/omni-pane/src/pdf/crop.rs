//! Temporary crop interaction. Only Apply crosses into the page edit session.
use super::*;
use crate::viewer_commands::{PdfCommand, ViewerCommand};
use omni_core::pdf_edit::PdfEditOp;

impl PdfView {
    pub(super) fn begin_crop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(reason) = self.page_edit_blocker() {
            self.edit_status = Some(reason.into());
            self.rail = Some(Rail::Thumbnails);
        } else if let Some(reason) = self.session.busy() {
            self.edit_status = Some(reason.into());
        } else {
            self.clear_selection();
            self.close_search(window, cx);
            self.crop = Some(CropSelection::default());
        }
        cx.notify();
    }

    pub(super) fn crop_bounds(&self) -> Option<CropBox> {
        let selection = self.crop?;
        let info = self.page_info.peek((self.current_page, 0))?;
        let media = CropBox::new(info.media_box?)?;
        let visible = match info.crop_box {
            Some(crop) => CropBox::new(crop)?.clipped(media)?,
            None => media,
        };
        Some(selection.bounds(visible, info.rotation))
    }

    pub(super) fn apply_crop(&mut self, all: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.crop.is_none() {
            self.begin_crop(window, cx);
            return;
        }
        let Some(bounds) = self.crop_bounds() else {
            return;
        };
        let indices = if all {
            (0..self.session.page_count()).collect()
        } else {
            vec![self.current_page as usize]
        };
        self.crop = None;
        self.apply_page_op(
            PdfEditOp::CropPages {
                indices: indices.clone(),
                bounds,
            },
            PageMutation::Crop { indices, bounds },
            true,
            window,
            cx,
        );
    }

    pub(super) fn crop_press(&mut self, position: Point<Pixels>) {
        let Some((index, x, y)) = self.pdf_page_point(position, false) else {
            return;
        };
        if index != self.current_page as usize {
            return;
        }
        let (w, h) = self.page_sizes[index];
        let scale = self.current_effective_scale();
        if let Some(crop) = &mut self.crop {
            crop.press((x.into(), y.into()), (10. / (w * scale), 10. / (h * scale)));
        }
    }

    pub(super) fn crop_drag(&mut self, position: Point<Pixels>) {
        if let Some((_, x, y)) = self.pdf_page_point(position, true)
            && let Some(crop) = &mut self.crop
        {
            crop.drag((x.into(), y.into()));
        }
    }

    pub(super) fn crop_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let bounds = self.crop_bounds();
        let size = bounds
            .map(|rect| {
                let (l, b, r, t) = rect.points();
                format!("{:.1} × {:.1} pt", r - l, t - b)
            })
            .unwrap_or_else(|| "Waiting for page bounds…".into());
        let mut bar = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_center()
            .gap_2()
            .p_2()
            .bg(cx.theme().popover)
            .text_size(px(12.))
            .child(gpui::text!(size));
        for (id, label, command) in [
            ("pdf-crop-current", "Current Page", PdfCommand::CropPage),
            ("pdf-crop-all", "Entire Document", PdfCommand::CropPages),
            ("pdf-crop-cancel", "Cancel", PdfCommand::CancelCrop),
        ] {
            let run = self.shell.workspace_run.clone();
            bar = bar.child(
                crate::ui::labeled_button(id, gpui_component::Size::Small)
                    .label(label)
                    .on_press_unless(
                        command != PdfCommand::CancelCrop && bounds.is_none(),
                        move |_, w, cx| {
                            if let Some(run) = &run {
                                run(Command::Viewer(ViewerCommand::Pdf(command)), w, cx);
                            }
                        },
                    ),
            );
        }
        bar.into_any_element()
    }
}

pub(super) fn overlay(crop: CropSelection, width: f64, height: f64) -> AnyElement {
    let [(l, t), (r, b)] = crop.corners().map(|(x, y)| (x * width, y * height));
    let rect = |x: f64, y: f64, w: f64, h: f64| {
        div()
            .absolute()
            .left(px(x as f32))
            .top(px(y as f32))
            .w(px(w as f32))
            .h(px(h as f32))
    };
    let accent = gpui::rgb(0x147aff);
    let mut layer = div()
        .absolute()
        .inset_0()
        .cursor(gpui::CursorStyle::Crosshair);
    for mask in [
        rect(0., 0., width, t),
        rect(0., b, width, height - b),
        rect(0., t, l, b - t),
        rect(r, t, width - r, b - t),
    ] {
        layer = layer.child(mask.bg(gpui::rgba(0x00000070)));
    }
    layer = layer.child(rect(l, t, r - l, b - t).border_2().border_color(accent));
    for (x, y) in [(l, t), (l, b), (r, t), (r, b)] {
        let x = (x - 5.).clamp(0., (width - 12.).max(0.));
        let y = (y - 5.).clamp(0., (height - 12.).max(0.));
        layer = layer.child(
            rect(x, y, 10., 10.)
                .rounded_sm()
                .border_1()
                .border_color(gpui::white())
                .bg(accent),
        );
    }
    layer.into_any_element()
}
