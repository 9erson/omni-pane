//! The Adjust Size sheet (#448): width and height in any unit, the
//! resolution that converts between them, proportional lock and the
//! Resample toggle — over the pure [`omni_core::image_edit::AdjustSize`]
//! model, with a live debounced estimate of the output size. Apply
//! dispatches one undoable edit-session op through the shared command.

use super::{ImageView, encode_image_bytes};
use crate::commands::Command;
use crate::surface_a11y::OnPress as _;
use crate::surface_a11y::OnTick as _;
use crate::text_input::SetText as _;
use crate::viewer_commands::{ImageViewCommand, ViewerCommand};
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, Focusable as _, FontWeight,
    Subscription, Task, Window, div, prelude::*, px,
};
use gpui_component::live_region::LiveRegion;
use gpui_component::{
    ActiveTheme, Sizable,
    button::ButtonVariants as _,
    checkbox::Checkbox,
    input::{Escape, Input, InputEvent, InputState},
};
#[cfg(test)]
#[cfg(test)]
use omni_core::image_edit::ImageSizeUnit;
use omni_core::image_edit::{AdjustSize, DEFAULT_IMAGE_DPI, ImageEditOp};
use omni_core::media_transforms::exceeds_pixel_cap;

/// The estimate's debounce, so typing never encodes per keystroke.
const ESTIMATE_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(300);

/// An open Adjust Size sheet.
pub(crate) struct ResizeDialog {
    sheet: AdjustSize,
    width: Entity<InputState>,
    height: Entity<InputState>,
    dpi: Entity<InputState>,
    error: Option<&'static str>,
    /// The debounced estimate of the committed output's size.
    estimate: Option<String>,
    estimate_task: Option<Task<()>>,
    estimate_seq: u64,
    _subscriptions: Vec<Subscription>,
}

impl ImageView {
    /// Whether this source can be resized: a static raster the edit session
    /// can save in place, so the recorded op always has an honest save path.
    pub(super) fn can_resize(&self) -> bool {
        self.can_edit_pixels()
    }

    pub(super) fn open_resize_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_resize() {
            return;
        }
        let Some(displayed) = self.display_dimensions() else {
            return;
        };
        let dpi = self.edits.dpi_override().unwrap_or(DEFAULT_IMAGE_DPI);
        let sheet = AdjustSize::new(displayed, dpi);
        let field = |value: String, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| {
                let mut state = InputState::new(window, cx);
                state.set_text(value, window, cx);
                state
            })
        };
        let width = field(format_number(sheet.fields().0), window, cx);
        let height = field(format_number(sheet.fields().1), window, cx);
        let dpi = field(sheet.dpi().to_string(), window, cx);
        let mut subscriptions = Vec::new();
        for (input, is_width) in [(&width, true), (&height, false)] {
            subscriptions.push(cx.subscribe_in(
                input,
                window,
                move |this, input, event, window, cx| match event {
                    InputEvent::Change => this.follow_sheet_dimension(input, is_width, window, cx),
                    InputEvent::PressEnter { .. } => this.apply_resize_dialog(window, cx),
                    InputEvent::Focus | InputEvent::Blur => {}
                },
            ));
        }
        subscriptions.push(cx.subscribe_in(
            &dpi,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => this.follow_sheet_dpi(window, cx),
                InputEvent::PressEnter { .. } => this.apply_resize_dialog(window, cx),
                InputEvent::Focus | InputEvent::Blur => {}
            },
        ));
        self.cancel_crop(cx);
        window.focus(&width.read(cx).focus_handle(cx), cx);
        self.resize_dialog = Some(ResizeDialog {
            sheet,
            width,
            height,
            dpi,
            error: None,
            estimate: None,
            estimate_task: None,
            estimate_seq: 0,
            _subscriptions: subscriptions,
        });
        self.schedule_estimate(window, cx);
        cx.notify();
    }

    /// The field that takes the keyboard while the sheet is open.
    pub(super) fn resize_focus(&self, cx: &App) -> Option<FocusHandle> {
        let dialog = self.resize_dialog.as_ref()?;
        Some(dialog.width.read(cx).focus_handle(cx))
    }

    /// Whether one of the sheet's fields holds the keyboard.
    pub(super) fn resize_focused(&self, window: &Window, cx: &App) -> bool {
        self.resize_dialog.as_ref().is_some_and(|dialog| {
            [&dialog.width, &dialog.height, &dialog.dpi]
                .into_iter()
                .any(|input| input.read(cx).focus_handle(cx).is_focused(window))
        })
    }

    pub(super) fn close_resize_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.resize_dialog.take().is_some() {
            window.focus(&self.shell.focus, cx);
            cx.notify();
        }
    }

    /// Typing into one dimension drives the sheet; with the lock on, the
    /// other field follows in the sheet's unit. Only the focused field
    /// drives, so the write back never echoes.
    fn follow_sheet_dimension(
        &mut self,
        input: &Entity<InputState>,
        is_width: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dialog) = &mut self.resize_dialog else {
            return;
        };
        if !input.read(cx).focus_handle(cx).is_focused(window) {
            return;
        }
        let Ok(value) = input.read(cx).value().trim().parse::<f64>() else {
            return;
        };
        if is_width {
            dialog.sheet.set_width(value);
        } else {
            dialog.sheet.set_height(value);
        }
        let other = if is_width {
            dialog.height.clone()
        } else {
            dialog.width.clone()
        };
        let followed = if is_width {
            dialog.sheet.fields().1
        } else {
            dialog.sheet.fields().0
        };
        other.update(cx, |state, cx| {
            state.set_text(format_number(followed), window, cx)
        });
        drop(dialog);
        self.schedule_estimate(window, cx);
    }

    /// Typing a resolution re-derives the physical field values at the new
    /// dpi and re-estimates.
    fn follow_sheet_dpi(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        {
            let Some(dialog) = &mut self.resize_dialog else {
                return;
            };
            if let Ok(dpi) = dialog.dpi.read(cx).value().trim().parse::<u32>() {
                dialog.sheet.set_dpi(dpi);
                dialog.refresh_fields(window, cx);
            }
        }
        self.schedule_estimate(window, cx);
    }

    /// The unit button: cycle, converting the typed fields along.
    fn cycle_sheet_unit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        {
            let Some(dialog) = &mut self.resize_dialog else {
                return;
            };
            dialog.sheet.set_unit(dialog.sheet.unit().cycle());
            dialog.refresh_fields(window, cx);
        }
        self.schedule_estimate(window, cx);
        cx.notify();
    }

    /// The Resample toggle: off means the fields become physical sizes and
    /// committing moves only the resolution.
    fn set_sheet_resample(&mut self, resample: bool, window: &mut Window, cx: &mut Context<Self>) {
        {
            let Some(dialog) = &mut self.resize_dialog else {
                return;
            };
            dialog.sheet.set_resample(resample);
            dialog.refresh_fields(window, cx);
        }
        self.schedule_estimate(window, cx);
        cx.notify();
    }

    fn apply_resize_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = &mut self.resize_dialog else {
            return;
        };
        let outcome = match dialog.sheet.outcome() {
            Ok(outcome) => outcome,
            Err(reason) => {
                dialog.error = Some(reason);
                cx.notify();
                return;
            }
        };
        if !outcome.resample && !omni_core::image_edit::resolution_writable(&self.format) {
            dialog.error = Some(
                "This format can't carry a resolution — turn Resample on to change the pixels",
            );
            cx.notify();
            return;
        }
        if exceeds_pixel_cap(u64::from(outcome.width), u64::from(outcome.height)) {
            dialog.error = Some("The target exceeds the 50-megapixel transform limit");
            cx.notify();
            return;
        }
        let command = Command::Viewer(ViewerCommand::Image(ImageViewCommand::ResizeTo {
            width: outcome.width,
            height: outcome.height,
            resample: outcome.resample,
            dpi: outcome.dpi,
        }));
        self.close_resize_dialog(window, cx);
        if let Some(run) = self.shell.workspace_run.clone() {
            // The dispatch reaches back into this view, so it runs after
            // this update returns.
            window.defer(cx, move |window, cx| run(command, window, cx));
        }
    }

    /// Debounce a fresh estimate: the pixels the sheet's hypothetical op
    /// would produce, encoded in the tab's own format, off the main thread.
    fn schedule_estimate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.resize_dialog.as_mut() else {
            return;
        };
        dialog.estimate_seq += 1;
        let seq = dialog.estimate_seq;
        let mut edits = self.edits.clone();
        if let Ok(outcome) = dialog.sheet.outcome() {
            edits.apply(ImageEditOp::Resize {
                width: outcome.width,
                height: outcome.height,
                resample: outcome.resample,
                dpi: outcome.dpi,
            });
        }
        let path = self.path.clone();
        let format = self.format.clone();
        dialog.estimate_task = Some(cx.spawn_in(window, async move |weak, cx| {
            cx.background_executor().timer(ESTIMATE_DEBOUNCE).await;
            let size = cx
                .background_executor()
                .spawn(async move { estimate_output_size(&path, &edits, &format) })
                .await;
            let _ = weak.update(cx, |this, cx| {
                let Some(dialog) = this.resize_dialog.as_mut() else {
                    return;
                };
                if dialog.estimate_seq == seq {
                    dialog.estimate = Some(size);
                    dialog.estimate_task = None;
                    cx.notify();
                }
            });
        }));
    }

    /// The sheet's current state for tests: width, height, unit label, dpi,
    /// locked, resample.
    #[cfg(test)]
    pub(crate) fn resize_fields(
        &self,
        cx: &App,
    ) -> Option<(String, String, String, String, bool, bool)> {
        let dialog = self.resize_dialog.as_ref()?;
        let value = |input: &Entity<InputState>| input.read(cx).value().to_string();
        Some((
            value(&dialog.width),
            value(&dialog.height),
            dialog.sheet.unit().label().to_owned(),
            dialog.dpi.read(cx).value().to_string(),
            dialog.sheet.locked(),
            dialog.sheet.resample(),
        ))
    }

    /// Type into the width field like the input does (test seam).
    #[cfg(test)]
    pub(crate) fn resize_type_width(
        &mut self,
        value: f64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (typed, followed) = {
            let Some(dialog) = &mut self.resize_dialog else {
                return;
            };
            dialog.sheet.set_width(value);
            (dialog.sheet.fields().0, dialog.sheet.fields().1)
        };
        if let Some(dialog) = &self.resize_dialog {
            dialog.width.update(cx, |state, cx| {
                state.set_text(format_number(typed), window, cx)
            });
            dialog.height.update(cx, |state, cx| {
                state.set_text(format_number(followed), window, cx)
            });
        }
        self.schedule_estimate(window, cx);
    }

    #[cfg(test)]
    pub(crate) fn resize_sheet_unit(&self) -> Option<ImageSizeUnit> {
        Some(self.resize_dialog.as_ref()?.sheet.unit())
    }

    #[cfg(test)]
    pub(crate) fn resize_sheet_resample(
        &mut self,
        resample: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_sheet_resample(resample, window, cx);
    }

    /// Cycle the unit like the sheet's button does (test seam).
    #[cfg(test)]
    pub(crate) fn resize_cycle_unit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cycle_sheet_unit(window, cx);
    }

    #[cfg(test)]
    pub(crate) fn resize_estimate(&self) -> Option<&str> {
        self.resize_dialog.as_ref()?.estimate.as_deref()
    }

    /// The sheet card over the image.
    pub(super) fn resize_card(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let dialog = self.resize_dialog.as_ref()?;
        let muted = cx.theme().muted_foreground;
        let row = |label: &'static str, input: &Entity<InputState>| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().w(px(72.)).child(label))
                .child(
                    div()
                        .flex_1()
                        .child(Input::new(input).aria_label(label).small()),
                )
        };
        let card = div()
            .id("image-resize-dialog")
            .occlude()
            .w(px(280.))
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .rounded_md()
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().popover)
            .text_size(px(13.))
            .on_action(
                cx.listener(|this, _: &Escape, window, cx| this.close_resize_dialog(window, cx)),
            )
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(gpui::text!("Adjust Size")),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().w(px(72.)).child("Width"))
                    .child(
                        div()
                            .flex_1()
                            .child(Input::new(&dialog.width).aria_label("Width").small()),
                    )
                    .child(
                        crate::ui::labeled_button(
                            "image-resize-unit",
                            gpui_component::Size::XSmall,
                        )
                        .label(dialog.sheet.unit().label())
                        .on_press(
                            cx.listener(|this, _, window, cx| this.cycle_sheet_unit(window, cx)),
                        ),
                    ),
            )
            .child(row("Height", &dialog.height))
            .child(row("Resolution", &dialog.dpi))
            .child(
                Checkbox::new("image-resize-lock")
                    .label("Keep aspect ratio")
                    .checked(dialog.sheet.locked())
                    .on_tick(cx.listener(|this, checked: &bool, _, cx| {
                        if let Some(dialog) = &mut this.resize_dialog {
                            dialog.sheet.set_locked(*checked);
                            cx.notify();
                        }
                    })),
            )
            .child(
                Checkbox::new("image-resize-resample")
                    .label("Resample image")
                    .checked(dialog.sheet.resample())
                    .on_tick(cx.listener(|this, checked: &bool, window, cx| {
                        this.set_sheet_resample(*checked, window, cx)
                    })),
            )
            .children(dialog.estimate.as_ref().map(|estimate| {
                div()
                    .text_color(muted)
                    .child(gpui::text!(format!("Estimated output · {estimate}")))
            }))
            .children(dialog.error.map(|error| {
                let error = LiveRegion::new("image-resize-error", error).assertive();
                div().text_color(cx.theme().danger).child(error)
            }))
            .child(
                div()
                    .flex()
                    .gap_1()
                    .child(
                        crate::ui::labeled_button(
                            "image-resize-apply",
                            gpui_component::Size::Small,
                        )
                        .primary()
                        .label("Resize")
                        .on_press(
                            cx.listener(|this, _, window, cx| this.apply_resize_dialog(window, cx)),
                        ),
                    )
                    .child(
                        crate::ui::labeled_button(
                            "image-resize-cancel",
                            gpui_component::Size::Small,
                        )
                        .label("Cancel")
                        .on_press(
                            cx.listener(|this, _, window, cx| this.close_resize_dialog(window, cx)),
                        ),
                    ),
            );
        Some(
            div()
                .absolute()
                .top_2()
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(card)
                .into_any_element(),
        )
    }
}

impl ResizeDialog {
    /// Push the sheet's field values back into the inputs after a unit,
    /// resample or resolution change.
    fn refresh_fields(&mut self, window: &mut Window, cx: &mut gpui::App) {
        let (width, height) = self.sheet.fields();
        self.width.update(cx, |state, cx| {
            state.set_text(format_number(width), window, cx)
        });
        self.height.update(cx, |state, cx| {
            state.set_text(format_number(height), window, cx)
        });
    }
}

/// Encode the pixels `edits` would produce, in the tab's own format, and
/// report the byte length as a human size. Failures degrade to "unknown".
fn estimate_output_size(
    path: &std::path::Path,
    edits: &omni_core::image_edit::ImageEdits,
    format: &str,
) -> String {
    let estimate = || -> Result<u64, String> {
        let source = omni_core::media_transforms::decode_upright(path)?;
        let edited = edits.apply_to_pixels(source, 1.0);
        let bytes = encode_image_bytes(edited, format).map_err(|f| f.message())?;
        Ok(bytes.len() as u64)
    };
    estimate()
        .map(|len| omni_core::tab_footer::format_bytes_verbose(len))
        .unwrap_or_else(|_| "unknown".to_owned())
}

/// Field text without float noise: whole numbers stay whole.
fn format_number(value: f64) -> String {
    let rounded = value.round();
    if (value - rounded).abs() < 0.005 && rounded.is_finite() {
        format!("{}", rounded as i64)
    } else {
        format!("{value:.2}")
    }
}
