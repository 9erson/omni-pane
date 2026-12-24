//! The Resize… dialog: a card over the image with custom dimensions and, for
//! lossy sources, an encoding quality. Its values are runtime-only; Apply
//! dispatches a parameterized command through the shell's transform runner.

use super::ImageView;
use crate::commands::Command;
use crate::viewer_commands::{ImageViewCommand, ViewerCommand};
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, Focusable as _, FontWeight,
    Subscription, Window, div, prelude::*, px,
};
use gpui_component::{
    ActiveTheme, Sizable,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    input::{Escape, Input, InputEvent, InputState},
};
use omni_core::media_transforms::{
    COMPRESS_QUALITY, SourceImageFormat, aspect_locked, convert_preset_applies,
    resize_quality_applies, source_format_for,
};

/// An open resize dialog.
pub(crate) struct ResizeDialog {
    width: Entity<InputState>,
    height: Entity<InputState>,
    /// Present only for sources whose encoder honors a quality.
    quality: Option<Entity<InputState>>,
    format: SourceImageFormat,
    original: (u32, u32),
    locked: bool,
    error: Option<&'static str>,
    _subscriptions: Vec<Subscription>,
}

impl ImageView {
    /// Whether this source can be resized: the same rule as the presets.
    pub(super) fn can_resize(&self) -> bool {
        self.probed
            && self.error.is_none()
            && self.dimensions.is_some()
            && convert_preset_applies(
                &self.path,
                omni_core::media_transforms::MediaPreset::Resize50,
            )
    }

    pub(super) fn open_resize_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_resize() {
            return;
        }
        let (Some(original), Some(format)) = (self.dimensions, source_format_for(&self.path))
        else {
            return;
        };
        let field = |value: String, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| {
                let mut state = InputState::new(window, cx);
                state.set_value(value, window, cx);
                state
            })
        };
        let width = field(original.0.to_string(), window, cx);
        let height = field(original.1.to_string(), window, cx);
        let quality =
            resize_quality_applies(format).then(|| field(COMPRESS_QUALITY.to_string(), window, cx));
        let mut subscriptions = Vec::new();
        for (input, is_width) in [(&width, true), (&height, false)] {
            subscriptions.push(cx.subscribe_in(
                input,
                window,
                move |this, input, event, window, cx| match event {
                    InputEvent::Change => this.follow_aspect(input, is_width, window, cx),
                    InputEvent::PressEnter { .. } => this.apply_resize_dialog(window, cx),
                    InputEvent::Focus | InputEvent::Blur => {}
                },
            ));
        }
        if let Some(input) = &quality {
            subscriptions.push(cx.subscribe_in(
                input,
                window,
                |this, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.apply_resize_dialog(window, cx);
                    }
                },
            ));
        }
        self.cancel_crop(cx);
        window.focus(&width.read(cx).focus_handle(cx));
        self.resize_dialog = Some(ResizeDialog {
            width,
            height,
            quality,
            format,
            original,
            locked: true,
            error: None,
            _subscriptions: subscriptions,
        });
        cx.notify();
    }

    /// The field that takes the keyboard while the dialog is open.
    pub(super) fn resize_focus(&self, cx: &App) -> Option<FocusHandle> {
        let dialog = self.resize_dialog.as_ref()?;
        Some(dialog.width.read(cx).focus_handle(cx))
    }

    /// Whether one of the dialog's fields holds the keyboard.
    pub(super) fn resize_focused(&self, window: &Window, cx: &App) -> bool {
        self.resize_dialog.as_ref().is_some_and(|dialog| {
            [
                Some(&dialog.width),
                Some(&dialog.height),
                dialog.quality.as_ref(),
            ]
            .into_iter()
            .flatten()
            .any(|input| input.read(cx).focus_handle(cx).is_focused(window))
        })
    }

    pub(super) fn close_resize_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.resize_dialog.take().is_some() {
            window.focus(&self.shell.focus);
            cx.notify();
        }
    }

    /// Keep the other dimension in proportion while the user types. Only the
    /// focused field drives, so the write back never echoes.
    fn follow_aspect(
        &mut self,
        input: &Entity<InputState>,
        is_width: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dialog) = &self.resize_dialog else {
            return;
        };
        if !dialog.locked || !input.read(cx).focus_handle(cx).is_focused(window) {
            return;
        }
        let Ok(edited) = input.read(cx).value().trim().parse::<u32>() else {
            return;
        };
        let other = if is_width {
            dialog.height.clone()
        } else {
            dialog.width.clone()
        };
        let value = aspect_locked(dialog.original, edited, is_width).to_string();
        other.update(cx, |state, cx| state.set_value(value, window, cx));
    }

    fn apply_resize_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = &mut self.resize_dialog else {
            return;
        };
        let number = |input: &Entity<InputState>, cx: &App| {
            input.read(cx).value().trim().parse::<u32>().ok()
        };
        let width = number(&dialog.width, cx).filter(|v| *v > 0);
        let height = number(&dialog.height, cx).filter(|v| *v > 0);
        let quality = match &dialog.quality {
            Some(input) => number(input, cx).filter(|v| (1..=100).contains(v)),
            None => Some(u32::from(COMPRESS_QUALITY)),
        };
        let (Some(width), Some(height), Some(quality)) = (width, height, quality) else {
            dialog.error = Some("Enter whole pixels, and a quality from 1 to 100");
            cx.notify();
            return;
        };
        let command = Command::Viewer(ViewerCommand::Image(ImageViewCommand::ResizeTo {
            width,
            height,
            quality: quality as u8,
        }));
        self.close_resize_dialog(window, cx);
        if let Some(run) = self.shell.workspace_run.clone() {
            // The dispatch reaches back into this view, so it runs after
            // this update returns.
            window.defer(cx, move |window, cx| run(command, window, cx));
        }
    }

    /// The dialog's current fields: width, height, quality when shown, and
    /// whether the aspect is locked.
    #[cfg(test)]
    pub(crate) fn resize_fields(&self, cx: &App) -> Option<(String, String, Option<String>, bool)> {
        let dialog = self.resize_dialog.as_ref()?;
        let value = |input: &Entity<InputState>| input.read(cx).value().to_string();
        Some((
            value(&dialog.width),
            value(&dialog.height),
            dialog.quality.as_ref().map(value),
            dialog.locked,
        ))
    }

    pub(super) fn resize_card(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let dialog = self.resize_dialog.as_ref()?;
        let muted = cx.theme().muted_foreground;
        let row = |label: &'static str, input: &Entity<InputState>| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().w(px(60.)).child(label))
                .child(div().flex_1().child(Input::new(input).small()))
        };
        let card = div()
            .id("image-resize-dialog")
            .occlude()
            .w(px(240.))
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
            .child(div().font_weight(FontWeight::SEMIBOLD).child("Resize"))
            .child(row("Width", &dialog.width))
            .child(row("Height", &dialog.height))
            .child(
                Checkbox::new("image-resize-lock")
                    .label("Keep aspect ratio")
                    .checked(dialog.locked)
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        if let Some(dialog) = &mut this.resize_dialog {
                            dialog.locked = *checked;
                            cx.notify();
                        }
                    })),
            )
            .children(dialog.quality.as_ref().map(|input| row("Quality", input)))
            .children((dialog.format == SourceImageFormat::WebP).then(|| {
                div()
                    .text_color(muted)
                    .child("WebP is written lossless, so quality does not apply.")
            }))
            .children(
                dialog
                    .error
                    .map(|error| div().text_color(cx.theme().danger).child(error)),
            )
            .child(
                div()
                    .flex()
                    .gap_1()
                    .child(
                        Button::new("image-resize-apply")
                            .small()
                            .primary()
                            .label("Resize")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.apply_resize_dialog(window, cx)
                            })),
                    )
                    .child(
                        Button::new("image-resize-cancel")
                            .small()
                            .label("Cancel")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.close_resize_dialog(window, cx)
                            })),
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
