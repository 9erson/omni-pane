//! The Export sheet (#453): a target format with only the controls it takes,
//! the matte previewed on the canvas, a debounced size estimate and the
//! current-versus-all choice for multi-frame sources. The plan and the
//! writers are [`omni_core::image_export`]; confirming dispatches
//! `ExportWith`, which the workspace runs behind the save panel.

use super::ImageView;
use crate::commands::Command;
use crate::surface_a11y::OnPress as _;
use crate::surface_a11y::OnTick as _;
use crate::surface_a11y::PressUnless as _;
use crate::text_input::SetText as _;
use crate::viewer_commands::{ImageViewCommand, ViewerCommand};
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, FontWeight, KeyBinding,
    Subscription, Task, Window, actions, div, prelude::*, px,
};
use gpui_component::{
    ActiveTheme, Selectable as _, Sizable,
    button::ButtonVariants as _,
    checkbox::Checkbox,
    input::{Escape, Input, InputEvent, InputState},
    slider::{Slider, SliderEvent, SliderState, SliderValue},
};
use omni_core::image_export::{
    Alpha, ExportFormat, ExportSettings, SourceFrames,
    encode::{self, Sequence},
    source::{self, FrameRequest},
};

/// The estimate's debounce, so dragging the slider never encodes per tick.
const ESTIMATE_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(300);

const KEY_CONTEXT: &str = "ImageExport";

const MATTES: [(&str, [u8; 3]); 3] = [
    ("White", [255, 255, 255]),
    ("Grey", [128, 128, 128]),
    ("Black", [0, 0, 0]),
];

actions!(image_export, [NextFormat, PreviousFormat, Confirm, Dismiss]);

/// The sheet's own keys; deeper than the image context, so its arrows pick a
/// format instead of panning.
pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("right", NextFormat, Some(KEY_CONTEXT)),
        KeyBinding::new("down", NextFormat, Some(KEY_CONTEXT)),
        KeyBinding::new("left", PreviousFormat, Some(KEY_CONTEXT)),
        KeyBinding::new("up", PreviousFormat, Some(KEY_CONTEXT)),
        KeyBinding::new("enter", Confirm, Some(KEY_CONTEXT)),
        KeyBinding::new("escape", Dismiss, Some(KEY_CONTEXT)),
    ]);
}

/// The encode behind both the estimate and the written file.
pub(crate) type ExportJob = Box<dyn FnOnce() -> Result<Vec<u8>, String> + Send>;

/// An open Export sheet.
pub(crate) struct ExportDialog {
    settings: ExportSettings,
    source: SourceFrames,
    /// `None` while ImageIO is being asked what it can write.
    formats: Option<Vec<ExportFormat>>,
    quality: Entity<SliderState>,
    matte: Entity<InputState>,
    focus: FocusHandle,
    estimate: Option<String>,
    estimate_seq: u64,
    estimate_task: Option<Task<()>>,
    _formats_task: Task<()>,
    _subscriptions: Vec<Subscription>,
}

fn hex(color: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", color[0], color[1], color[2])
}

fn parse_hex(text: &str) -> Option<[u8; 3]> {
    let digits = text.trim().trim_start_matches('#');
    if digits.len() != 6 || !digits.is_ascii() {
        return None;
    }
    let channel = |at: usize| u8::from_str_radix(&digits[at..at + 2], 16).ok();
    Some([channel(0)?, channel(2)?, channel(4)?])
}

impl ImageView {
    /// What the source holds beyond one still.
    pub(crate) fn export_frames(&self) -> SourceFrames {
        if self.animated_source() {
            let count = self.frames.as_ref().map_or_else(
                || self.animation.as_ref().map_or(1, |a| a.frame_count),
                |frames| frames.frame_count(),
            );
            SourceFrames::Animation(count)
        } else if self.is_multipage_tiff() {
            SourceFrames::Pages(self.representations.len())
        } else {
            SourceFrames::Single
        }
    }

    /// The encode `settings` asks for, over the pixels the canvas shows.
    pub(crate) fn export_job(&self, settings: ExportSettings) -> Option<ExportJob> {
        let shown = self.pixel_job()?;
        let frames = self.export_frames();
        let settings = settings.normalized(frames);
        let edits = self.session_edits();
        let tag = source::tag_for(&edits);
        let path = self.path.clone();
        let slot = self
            .representations
            .get(self.selected_rep)
            .map(|rep| rep.slot);
        // The vector source has no file pixels: rasterize what is shown.
        let svg = self.is_vector().then_some(shown.decode);
        let request = match frames {
            SourceFrames::Animation(_) if settings.all_frames => FrameRequest::Animation,
            SourceFrames::Animation(_) => FrameRequest::Frame(self.transport.frame),
            SourceFrames::Pages(_) if settings.all_frames => {
                FrameRequest::Pages(self.representations.iter().map(|rep| rep.slot).collect())
            }
            SourceFrames::Pages(_) | SourceFrames::Single => FrameRequest::Still(slot),
        };
        Some(Box::new(move || {
            let sequence = match svg {
                Some(rasterize) => Sequence::still(edits.apply_to_pixels(rasterize()?, 1.0)),
                None => source::load(&path, &request, &edits)?,
            };
            encode::encode(sequence, settings, &tag)
        }))
    }

    /// Export as PDF: straight to the save panel for one image; a
    /// multi-frame source asks which frames first.
    pub(super) fn export_as_pdf(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let frames = self.export_frames();
        let settings = ExportSettings {
            all_frames: true,
            ..ExportSettings::for_format(ExportFormat::Pdf)
        };
        if frames == SourceFrames::Single {
            self.dispatch_export(settings.normalized(frames), window, cx);
        } else {
            self.open_export_dialog(settings, window, cx);
        }
    }

    pub(super) fn open_export_dialog(
        &mut self,
        settings: ExportSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.probed || self.error.is_some() || self.dimensions.is_none() {
            return;
        }
        self.cancel_crop(cx);
        self.close_resize_dialog(window, cx);
        self.close_adjust_panel(window, cx);
        let source = self.export_frames();
        let settings = settings.normalized(source);
        let quality = cx.new(|_| {
            SliderState::new()
                .min(1.)
                .max(100.)
                .step(1.)
                .default_value(f32::from(settings.quality))
        });
        let matte = cx.new(|cx| {
            let mut state = InputState::new(window, cx);
            state.set_text(hex(settings.matte), window, cx);
            state
        });
        let subscriptions = vec![
            cx.subscribe(&quality, |this, _, event: &SliderEvent, cx| {
                let SliderEvent::Change(SliderValue::Single(value)) = event else {
                    return;
                };
                let value = value.round() as u8;
                this.change_export(|s| s.quality = value, cx);
            }),
            cx.subscribe_in(
                &matte,
                window,
                |this, input, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => {
                        if let Some(color) = parse_hex(&input.read(cx).value()) {
                            this.change_export(|s| s.matte = color, cx);
                        }
                    }
                    InputEvent::PressEnter { .. } => this.confirm_export(window, cx),
                    InputEvent::Focus | InputEvent::Blur => {}
                },
            ),
        ];
        let formats_task = cx.spawn(async move |weak, cx| {
            let formats = cx
                .background_executor()
                .spawn(async { encode::available() })
                .await;
            let _ = weak.update(cx, |this, cx| {
                if let Some(dialog) = &mut this.export_dialog {
                    dialog.formats = Some(formats);
                    cx.notify();
                }
            });
        });
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        self.export_dialog = Some(ExportDialog {
            settings,
            source,
            formats: None,
            quality,
            matte,
            focus,
            estimate: None,
            estimate_seq: 0,
            estimate_task: None,
            _formats_task: formats_task,
            _subscriptions: subscriptions,
        });
        self.schedule_export_estimate(cx);
        cx.notify();
    }

    pub(super) fn close_export_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.export_dialog.take().is_some() {
            window.focus(&self.shell.focus, cx);
            cx.notify();
        }
    }

    pub(super) fn export_focus(&self) -> Option<FocusHandle> {
        self.export_dialog.as_ref().map(|d| d.focus.clone())
    }

    /// The matte the canvas previews while the target would flatten.
    pub(super) fn export_matte(&self) -> Option<[u8; 3]> {
        let settings = &self.export_dialog.as_ref()?.settings;
        settings.flattens().then_some(settings.matte)
    }

    fn change_export(&mut self, change: impl FnOnce(&mut ExportSettings), cx: &mut Context<Self>) {
        let Some(dialog) = &mut self.export_dialog else {
            return;
        };
        let mut settings = dialog.settings;
        change(&mut settings);
        let settings = settings.normalized(dialog.source);
        if settings != dialog.settings {
            dialog.settings = settings;
            self.schedule_export_estimate(cx);
            cx.notify();
        }
    }

    fn step_export_format(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(dialog) = &self.export_dialog else {
            return;
        };
        let Some(formats) = &dialog.formats else {
            return;
        };
        let at = formats
            .iter()
            .position(|&f| f == dialog.settings.format)
            .unwrap_or(0);
        let next = formats[(at as isize + delta).rem_euclid(formats.len() as isize) as usize];
        self.change_export(|s| *s = s.with_format(next), cx);
    }

    fn set_export_matte(&mut self, color: [u8; 3], window: &mut Window, cx: &mut Context<Self>) {
        if let Some(dialog) = &self.export_dialog {
            dialog
                .matte
                .update(cx, |state, cx| state.set_text(hex(color), window, cx));
        }
        self.change_export(|s| s.matte = color, cx);
    }

    fn dispatch_export(
        &mut self,
        settings: ExportSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let command = Command::Viewer(ViewerCommand::Image(ImageViewCommand::ExportWith(settings)));
        if let Some(run) = self.shell.workspace_run.clone() {
            // The dispatch reaches back into this view, so it runs after
            // this update returns.
            window.defer(cx, move |window, cx| run(command, window, cx));
        }
    }

    pub(crate) fn confirm_export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(settings) = self.export_dialog.as_ref().map(|d| d.settings) else {
            return;
        };
        self.close_export_dialog(window, cx);
        self.dispatch_export(settings, window, cx);
    }

    /// Debounce a fresh estimate: the real encode, off the main thread.
    pub(super) fn schedule_export_estimate(&mut self, cx: &mut Context<Self>) {
        let Some(settings) = self.export_dialog.as_ref().map(|d| d.settings) else {
            return;
        };
        let job = self.export_job(settings);
        let Some(dialog) = &mut self.export_dialog else {
            return;
        };
        dialog.estimate_seq += 1;
        let seq = dialog.estimate_seq;
        dialog.estimate = None;
        dialog.estimate_task = job.map(|job| {
            cx.spawn(async move |weak, cx| {
                cx.background_executor().timer(ESTIMATE_DEBOUNCE).await;
                let result = cx.background_executor().spawn(async move { job() }).await;
                let _ = weak.update(cx, |this, cx| {
                    if let Some(dialog) = &mut this.export_dialog
                        && dialog.estimate_seq == seq
                    {
                        dialog.estimate = Some(match result {
                            Ok(bytes) => format!(
                                "Estimated size · {}",
                                omni_core::tab_footer::format_bytes_verbose(bytes.len() as u64)
                            ),
                            Err(reason) => format!("Cannot export · {reason}"),
                        });
                        cx.notify();
                    }
                });
            })
        });
    }

    #[cfg(test)]
    pub(crate) fn export_state(&self) -> Option<(ExportSettings, SourceFrames, Option<String>)> {
        let dialog = self.export_dialog.as_ref()?;
        Some((dialog.settings, dialog.source, dialog.estimate.clone()))
    }

    #[cfg(test)]
    pub(crate) fn export_choose(
        &mut self,
        change: impl FnOnce(&mut ExportSettings),
        cx: &mut Context<Self>,
    ) {
        self.change_export(change, cx);
    }

    /// The sheet card over the image.
    pub(super) fn export_card(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let dialog = self.export_dialog.as_ref()?;
        let settings = dialog.settings;
        let format = settings.format;
        let muted = cx.theme().muted_foreground;
        let row = |label: &'static str| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().w(px(72.)).flex_shrink_0().child(label))
        };
        let choice = |id: (&'static str, usize), label: String, selected: bool| {
            crate::ui::labeled_button(id, gpui_component::Size::XSmall)
                .label(label)
                .selected(selected)
                .when(selected, |b| b.primary())
                .toggled(selected)
        };
        let formats = dialog.formats.clone().unwrap_or_else(|| vec![format]);
        let format_buttons = formats.into_iter().enumerate().map(|(index, option)| {
            choice(
                ("image-export-format", index),
                option.label().to_owned(),
                option == format,
            )
            .on_press(cx.listener(move |this, _, _, cx| {
                this.change_export(|s| *s = s.with_format(option), cx)
            }))
        });
        let mut card = div()
            .id("image-export-dialog")
            .occlude()
            .track_focus(&dialog.focus)
            .key_context(KEY_CONTEXT)
            .w(px(360.))
            .max_w_full()
            .max_h_full()
            .overflow_y_scroll()
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .rounded_md()
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().popover)
            .text_size(px(13.))
            .on_action(cx.listener(|this, _: &NextFormat, _, cx| this.step_export_format(1, cx)))
            .on_action(
                cx.listener(|this, _: &PreviousFormat, _, cx| this.step_export_format(-1, cx)),
            )
            .on_action(cx.listener(|this, _: &Confirm, window, cx| this.confirm_export(window, cx)))
            .on_action(
                cx.listener(|this, _: &Dismiss, window, cx| this.close_export_dialog(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &Escape, window, cx| this.close_export_dialog(window, cx)),
            )
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(gpui::text!("Export")),
            )
            .child(div().flex().flex_wrap().gap_1().children(format_buttons));

        let frames = match dialog.source {
            SourceFrames::Single => None,
            SourceFrames::Pages(count) => Some(("Pages", "Current page", count, "pages")),
            SourceFrames::Animation(count) => Some(("Frames", "Current frame", count, "frames")),
        };
        if let Some((label, current, count, noun)) = frames {
            card = card.child(
                row(label)
                    .child(
                        choice(
                            ("image-export-frames", 0),
                            current.into(),
                            !settings.all_frames,
                        )
                        .on_press(cx.listener(|this, _, _, cx| {
                            this.change_export(|s| s.all_frames = false, cx)
                        })),
                    )
                    .child(
                        choice(
                            ("image-export-frames", 1),
                            format!("All {count} {noun}"),
                            settings.all_frames,
                        )
                        .on_press_unless(
                            !format.holds_all(dialog.source),
                            cx.listener(|this, _, _, cx| {
                                this.change_export(|s| s.all_frames = true, cx)
                            }),
                        ),
                    ),
            );
        }
        if format.has_quality() {
            card = card.child(
                row("Quality")
                    .child(
                        div()
                            .flex_1()
                            .child(Slider::new(&dialog.quality).accessibility_label("Quality")),
                    )
                    .child(div().w(px(28.)).child(settings.quality.to_string())),
            );
        }
        if matches!(format.alpha(), Alpha::Optional | Alpha::Binary) {
            card = card.child(
                Checkbox::new("image-export-alpha")
                    .label("Keep transparency")
                    .checked(settings.keep_alpha)
                    .on_tick(cx.listener(|this, checked: &bool, _, cx| {
                        let checked = *checked;
                        this.change_export(|s| s.keep_alpha = checked, cx)
                    })),
            );
        }
        if settings.uses_matte() {
            let swatches =
                MATTES.iter().enumerate().map(|(index, &(label, color))| {
                    choice(
                        ("image-export-matte", index),
                        label.into(),
                        settings.matte == color,
                    )
                    .on_press(cx.listener(move |this, _, window, cx| {
                        this.set_export_matte(color, window, cx)
                    }))
                });
            card = card.child(
                row("Matte").children(swatches).child(
                    div()
                        .flex_1()
                        .child(Input::new(&dialog.matte).aria_label("Matte color").xsmall()),
                ),
            );
        }
        if format.depths().len() > 1 {
            let depths = format.depths().iter().map(|&depth| {
                choice(
                    ("image-export-depth", usize::from(depth)),
                    format!("{depth}-bit"),
                    settings.depth == depth,
                )
                .on_press(
                    cx.listener(move |this, _, _, cx| this.change_export(|s| s.depth = depth, cx)),
                )
            });
            card = card.child(row("Depth").children(depths));
        }
        let profile = self
            .edits
            .session_profile()
            .map(|(name, _)| name.to_owned());
        for (index, note) in omni_core::image_export::notes(
            settings,
            dialog.source,
            profile.as_deref(),
            self.dimensions,
        )
        .into_iter()
        .enumerate()
        {
            let note = gpui::Text::new(("image-export-note", index).into(), note.into());
            card = card.child(div().text_size(px(11.)).text_color(muted).child(note));
        }
        card = card
            .child(div().text_color(muted).child(gpui::text!(
                    dialog
                        .estimate
                        .clone()
                        .unwrap_or_else(|| "Estimating size…".into())
                )))
            .child(
                div()
                    .flex()
                    .gap_1()
                    .child(
                        crate::ui::labeled_button(
                            "image-export-confirm",
                            gpui_component::Size::Small,
                        )
                        .primary()
                        .label("Export…")
                        .on_press(
                            cx.listener(|this, _, window, cx| this.confirm_export(window, cx)),
                        ),
                    )
                    .child(
                        crate::ui::labeled_button(
                            "image-export-cancel",
                            gpui_component::Size::Small,
                        )
                        .label("Cancel")
                        .on_press(
                            cx.listener(|this, _, window, cx| this.close_export_dialog(window, cx)),
                        ),
                    ),
            );
        Some(
            div()
                .absolute()
                .top_2()
                .bottom_2()
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .items_start()
                .child(card)
                .into_any_element(),
        )
    }
}
