//! The Adjust Color panel (#450): live sliders over [`omni_core::image_adjust::ColorAdjustments`],
//! a live luminance histogram computed from the displayed raster off the
//! main thread (debounced), Auto Levels and Reset All. The draft previews
//! non-destructively — the canvas derivation folds the draft over the edit
//! session's pixels — and Apply commits one undoable
//! [`omni_core::image_edit::ImageEditOp::AdjustColor`] step through the
//! shared command, exactly like the crop and Adjust Size commits.

use super::ImageView;
use crate::commands::Command;
use crate::surface_a11y::OnPress as _;
use crate::surface_a11y::PressUnless as _;
use crate::viewer_commands::{ImageViewCommand, ViewerCommand};
use gpui::{
    AnyElement, Context, Entity, FontWeight, Subscription, Task, Window, div, prelude::*, px,
};
use gpui_component::{
    ActiveTheme,
    button::ButtonVariants as _,
    slider::{Slider, SliderEvent, SliderState, SliderValue},
};
use omni_core::image_adjust::{ColorAdjustments, Histogram, auto_levels};
use std::sync::Arc;

/// The histogram's debounce, so dragging a slider never re-bins per tick.
const HISTOGRAM_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(250);

/// The histogram's display buckets, drawn as one bar each.
const HISTOGRAM_BARS: usize = 48;

/// One panel slider. The single home of the slider↔parameter mapping: the
/// UI builds rows from this list and the draft updates go through `set`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AdjustParam {
    Exposure,
    Contrast,
    Highlights,
    Shadows,
    Saturation,
    Temperature,
    Tint,
    Sepia,
    Sharpness,
    BlackPoint,
    MidPoint,
    WhitePoint,
}

impl AdjustParam {
    /// Every slider, in the panel's display order.
    pub(crate) const ALL: [Self; 12] = [
        Self::Exposure,
        Self::Contrast,
        Self::Highlights,
        Self::Shadows,
        Self::Saturation,
        Self::Temperature,
        Self::Tint,
        Self::Sepia,
        Self::Sharpness,
        Self::BlackPoint,
        Self::MidPoint,
        Self::WhitePoint,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Exposure => "Exposure",
            Self::Contrast => "Contrast",
            Self::Highlights => "Highlights",
            Self::Shadows => "Shadows",
            Self::Saturation => "Saturation",
            Self::Temperature => "Temperature",
            Self::Tint => "Tint",
            Self::Sepia => "Sepia",
            Self::Sharpness => "Sharpness",
            Self::BlackPoint => "Black Point",
            Self::MidPoint => "Mid Point",
            Self::WhitePoint => "White Point",
        }
    }

    /// The slider track: `(min, max, step)` in the parameter's own unit.
    fn track(self) -> (f32, f32, f32) {
        match self {
            Self::Exposure => (-2.0, 2.0, 0.05),
            Self::Contrast | Self::Highlights | Self::Shadows => (-1.0, 1.0, 0.01),
            Self::Saturation => (0.0, 2.0, 0.01),
            Self::Temperature | Self::Tint => (-1.0, 1.0, 0.01),
            Self::Sepia | Self::Sharpness => (0.0, 1.0, 0.01),
            Self::BlackPoint | Self::WhitePoint => (0.0, 1.0, 0.01),
            Self::MidPoint => (0.1, 3.0, 0.05),
        }
    }

    fn get(self, draft: &ColorAdjustments) -> f32 {
        match self {
            Self::Exposure => draft.exposure(),
            Self::Contrast => draft.contrast(),
            Self::Highlights => draft.highlights(),
            Self::Shadows => draft.shadows(),
            Self::Saturation => draft.saturation(),
            Self::Temperature => draft.temperature(),
            Self::Tint => draft.tint(),
            Self::Sepia => draft.sepia(),
            Self::Sharpness => draft.sharpness(),
            Self::BlackPoint => draft.black_point(),
            Self::MidPoint => draft.mid_point(),
            Self::WhitePoint => draft.white_point(),
        }
    }

    fn set(self, draft: &mut ColorAdjustments, value: f32) {
        *draft = match self {
            Self::Exposure => draft.with_exposure(value),
            Self::Contrast => draft.with_contrast(value),
            Self::Highlights => draft.with_highlights(value),
            Self::Shadows => draft.with_shadows(value),
            Self::Saturation => draft.with_saturation(value),
            Self::Temperature => draft.with_temperature(value),
            Self::Tint => draft.with_tint(value),
            Self::Sepia => draft.with_sepia(value),
            Self::Sharpness => draft.with_sharpness(value),
            Self::BlackPoint => draft.with_black_point(value),
            Self::MidPoint => draft.with_mid_point(value),
            Self::WhitePoint => draft.with_white_point(value),
        };
    }

    /// The value label: sliders whose neutral is 1.0 show the multiplier,
    /// exposure shows stops, the rest show a signed offset.
    fn value_text(self, draft: &ColorAdjustments) -> String {
        let value = self.get(draft);
        match self {
            Self::Saturation | Self::MidPoint | Self::WhitePoint => format!("{value:.2}×"),
            Self::BlackPoint => format!("{:.0}", value * 100.0),
            Self::Exposure => format!("{value:+.2} EV"),
            _ => format!("{value:+.2}"),
        }
    }
}

/// Where the histogram's pixels come from: a display raster already in
/// memory, or the file's own pixels decoded fresh.
enum HistSource {
    Raster(Arc<gpui::RenderImage>),
    Decode(std::path::PathBuf),
}

/// An open Adjust Color panel.
pub(crate) struct AdjustPanel {
    draft: ColorAdjustments,
    histogram: Option<Histogram>,
    /// Guards the debounced histogram: only the newest computation lands.
    hist_seq: u64,
    hist_task: Option<Task<()>>,
    sliders: Vec<(AdjustParam, Entity<SliderState>)>,
    _subscriptions: Vec<Subscription>,
}

impl ImageView {
    /// Whether the Adjust Color panel can open: the same honest raster the
    /// other pixel edits require, so a committed adjustment always has a
    /// save path.
    pub(super) fn can_adjust(&self) -> bool {
        self.can_edit_pixels()
    }

    pub(super) fn open_adjust_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_adjust() {
            return;
        }
        let draft = ColorAdjustments::default();
        let mut sliders = Vec::new();
        let mut subscriptions = Vec::new();
        for param in AdjustParam::ALL {
            let (min, max, step) = param.track();
            let state = cx.new(|_| {
                SliderState::new()
                    .min(min)
                    .max(max)
                    .step(step)
                    .default_value(param.get(&draft))
            });
            subscriptions.push(cx.subscribe_in(
                &state,
                window,
                move |this, _, event, window, cx| {
                    if let SliderEvent::Change(value) = event {
                        let value = match *value {
                            SliderValue::Single(value) => value,
                            SliderValue::Range(_, end) => end,
                        };
                        this.adjust_slide(param, value, window, cx);
                    }
                },
            ));
            sliders.push((param, state));
        }
        self.cancel_crop(cx);
        self.adjust = Some(AdjustPanel {
            draft,
            histogram: None,
            hist_seq: 0,
            hist_task: None,
            sliders,
            _subscriptions: subscriptions,
        });
        self.schedule_histogram(cx);
        cx.notify();
    }

    pub(super) fn close_adjust_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.adjust.take().is_some() {
            window.focus(&self.shell.focus, cx);
            cx.notify();
        }
    }

    /// The panel's draft, for the display derivation's preview key.
    pub(super) fn adjust_preview(&self) -> Option<ColorAdjustments> {
        self.adjust.as_ref().map(|panel| panel.draft)
    }

    /// One slider moved: fold the value into the draft. The canvas preview
    /// re-derives on the next paint (the `turned` path keys on the draft),
    /// and the histogram recomputes off the new preview.
    fn adjust_slide(
        &mut self,
        param: AdjustParam,
        value: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = &mut self.adjust else {
            return;
        };
        param.set(&mut panel.draft, value);
        drop(panel);
        self.schedule_histogram(cx);
        cx.notify();
    }

    /// Auto Levels (#450): balance the Levels endpoints from the live
    /// histogram's tails. Silent no-op while the panel is closed or no
    /// histogram has landed yet.
    pub(super) fn adjust_auto_levels(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(levels) = self
            .adjust
            .as_ref()
            .and_then(|panel| panel.histogram.as_ref())
            .map(auto_levels)
        else {
            return;
        };
        self.adjust_set_draft(levels, window, cx);
    }

    /// Reset All (#450): back to the neutral image. The canvas preview
    /// collapses to the file's own pixels.
    pub(super) fn adjust_reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.adjust_set_draft(ColorAdjustments::default(), window, cx);
    }

    /// Adopt a new draft (Auto Levels, Reset) and push the values back into
    /// the sliders so the tracks match what the image now shows.
    fn adjust_set_draft(
        &mut self,
        draft: ColorAdjustments,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sliders = {
            let Some(panel) = &mut self.adjust else {
                return;
            };
            panel.draft = draft;
            panel.sliders.clone()
        };
        for (param, slider) in sliders {
            slider.update(cx, |state, cx| {
                state.set_value(SliderValue::Single(param.get(&draft)), window, cx)
            });
        }
        self.schedule_histogram(cx);
        cx.notify();
    }

    /// Apply (#450): close the panel and record one undoable Adjust Color
    /// step through the shared command — the crop/size commit path. A
    /// neutral draft is never committed (the button refuses), matching the
    /// session's no-op guard.
    fn adjust_apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.adjust.as_ref().map(|panel| panel.draft) else {
            return;
        };
        if draft.is_neutral() {
            return;
        }
        let command = Command::Viewer(ViewerCommand::Image(ImageViewCommand::CommitAdjustColor(
            draft,
        )));
        self.close_adjust_panel(window, cx);
        if let Some(run) = self.shell.workspace_run.clone() {
            // The dispatch reaches back into this view, so it runs after
            // this update returns.
            window.defer(cx, move |window, cx| run(command, window, cx));
        }
    }

    /// Debounce a histogram recomputation over the displayed raster. The
    /// source is the current previewed frame — the derived `turned` raster
    /// when one exists, else the downscaled frame for oversized sources.
    pub(super) fn schedule_histogram(&mut self, cx: &mut Context<Self>) {
        let Some(panel) = self.adjust.as_mut() else {
            return;
        };
        panel.hist_seq += 1;
        let seq = panel.hist_seq;
        panel.hist_task = Some(cx.spawn(async move |weak, cx| {
            cx.background_executor().timer(HISTOGRAM_DEBOUNCE).await;
            let source = weak
                .update(cx, |this, _| {
                    let panel = this.adjust.as_ref()?;
                    if panel.hist_seq != seq {
                        return None;
                    }
                    this.histogram_source()
                })
                .ok()
                .flatten();
            let Some(source) = source else {
                return;
            };
            let histogram = cx
                .background_executor()
                .spawn(async move {
                    match source {
                        HistSource::Raster(raster) => histogram_of_render_image(&raster),
                        HistSource::Decode(path) => {
                            omni_core::media_transforms::decode_upright(&path)
                                .map(|pixels| Histogram::compute(&pixels))
                                .unwrap_or_default()
                        }
                    }
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                if let Some(panel) = this.adjust.as_mut()
                    && panel.hist_seq == seq
                {
                    panel.histogram = Some(histogram);
                    panel.hist_task = None;
                    cx.notify();
                }
            });
        }));
    }

    /// Where the histogram's pixels come from: the previewed canvas
    /// derivation when one exists, else the downscaled frame an oversized
    /// source displays, else (before the first derivation lands) the file's
    /// own pixels decoded on the background thread.
    fn histogram_source(&self) -> Option<HistSource> {
        if let Some(raster) = self
            .turned
            .as_ref()
            .and_then(|turned| turned.image.clone())
            .or_else(|| self.large_image.clone())
        {
            return Some(HistSource::Raster(raster));
        }
        (!self.svg_split).then(|| HistSource::Decode(self.path.clone()))
    }

    // --- test seams ---

    /// The panel's draft values, `(param label, value text)` in order.
    #[cfg(test)]
    pub(crate) fn adjust_draft(&self) -> Option<Vec<(String, String)>> {
        let panel = self.adjust.as_ref()?;
        Some(
            AdjustParam::ALL
                .iter()
                .map(|param| {
                    (
                        (*param).label().to_owned(),
                        (*param).value_text(&panel.draft),
                    )
                })
                .collect(),
        )
    }

    /// Move one slider like the widget does (test seam).
    #[cfg(test)]
    pub(crate) fn adjust_set_param(
        &mut self,
        param: AdjustParam,
        value: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.adjust_slide(param, value, window, cx);
    }

    #[cfg(test)]
    pub(crate) fn adjust_panel_open(&self) -> bool {
        self.adjust.is_some()
    }

    #[cfg(test)]
    pub(crate) fn adjust_histogram_pixels(&self) -> Option<u64> {
        self.adjust
            .as_ref()?
            .histogram
            .as_ref()
            .map(Histogram::total)
    }

    /// Run Auto Levels like its button does (test seam).
    #[cfg(test)]
    pub(crate) fn adjust_run_auto_levels(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.adjust_auto_levels(window, cx);
    }

    #[cfg(test)]
    pub(crate) fn adjust_run_reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.adjust_reset(window, cx);
    }

    /// The panel card, floating over the canvas' right edge.
    pub(super) fn adjust_card(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let panel = self.adjust.as_ref()?;
        let muted = cx.theme().muted_foreground;
        let bar_color = cx.theme().muted_foreground;
        let mut rows = Vec::new();
        for (param, slider) in &panel.sliders {
            rows.push(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().w(px(76.)).child((*param).label()))
                    .child(
                        div()
                            .flex_1()
                            .child(Slider::new(slider).accessibility_label((*param).label())),
                    )
                    .child(
                        div()
                            .w(px(52.))
                            .text_color(muted)
                            .text_size(px(11.))
                            .child((*param).value_text(&panel.draft)),
                    ),
            );
        }
        let histogram: AnyElement =
            match panel.histogram.as_ref() {
                Some(histogram) => {
                    let bars = histogram.display_luminance(HISTOGRAM_BARS);
                    div()
                        .id("image-adjust-histogram")
                        .flex()
                        .items_end()
                        .gap(px(1.))
                        .size_full()
                        .children(bars.into_iter().map(|height| {
                            div().flex_1().h(px((height * 52.0).max(1.0))).bg(bar_color)
                        }))
                        .into_any_element()
                }
                None => div()
                    .text_color(muted)
                    .text_size(px(11.))
                    .child("Histogram…")
                    .into_any_element(),
            };
        let card = div()
            .id("image-adjust-panel")
            .occlude()
            .w(px(300.))
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .rounded_md()
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().popover)
            .text_size(px(13.))
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(gpui::text!("Adjust Color")),
            )
            .child(
                div()
                    .h(px(56.))
                    .rounded_sm()
                    .border_1()
                    .border_color(cx.theme().border)
                    .p_1()
                    .flex()
                    .items_end()
                    .child(histogram),
            )
            .children(rows)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_1()
                    .child(
                        crate::ui::labeled_button(
                            "image-adjust-auto",
                            gpui_component::Size::XSmall,
                        )
                        .label("Auto Levels")
                        .on_press(
                            cx.listener(|this, _, window, cx| this.adjust_auto_levels(window, cx)),
                        ),
                    )
                    .child(
                        crate::ui::labeled_button(
                            "image-adjust-reset",
                            gpui_component::Size::XSmall,
                        )
                        .label("Reset All")
                        .on_press(cx.listener(|this, _, window, cx| this.adjust_reset(window, cx))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap_1()
                    .child(
                        crate::ui::labeled_button(
                            "image-adjust-apply",
                            gpui_component::Size::Small,
                        )
                        .primary()
                        .label("Apply")
                        .on_press_unless(
                            panel.draft.is_neutral(),
                            cx.listener(|this, _, window, cx| this.adjust_apply(window, cx)),
                        ),
                    )
                    .child(
                        crate::ui::labeled_button(
                            "image-adjust-cancel",
                            gpui_component::Size::Small,
                        )
                        .label("Cancel")
                        .on_press(
                            cx.listener(|this, _, window, cx| this.close_adjust_panel(window, cx)),
                        ),
                    ),
            );
        Some(
            div()
                .absolute()
                .top_2()
                .right_2()
                .max_h_full()
                .child(card)
                .into_any_element(),
        )
    }
}

/// Bin the displayed frame into a luminance histogram. RenderImage frames
/// carry BGRA bytes, so the red and blue bins read the swapped lanes.
fn histogram_of_render_image(raster: &gpui::RenderImage) -> Histogram {
    let mut histogram = Histogram::default();
    let Some(bytes) = raster.as_bytes(0) else {
        return histogram;
    };
    let size = raster.size(0);
    let pixel_count = (size.width.0 as usize).saturating_mul(size.height.0 as usize);
    for pixel in bytes.chunks_exact(4).take(pixel_count) {
        let (blue, green, red) = (pixel[0], pixel[1], pixel[2]);
        histogram.record(red, green, blue);
    }
    histogram
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The histogram must read the display frames' BGRA lanes as
    /// blue-green-red: a pure-red raster bins into the red channel (and its
    /// Rec. 709 luma), never into blue, or Auto Levels balances off the
    /// wrong tails.
    #[test]
    fn histogram_bins_read_bgra_display_lanes_as_rgb() {
        let red_rgba = image::RgbaImage::from_pixel(4, 2, image::Rgba([200, 0, 0, 255]));
        let raster = crate::viewer::rgba_to_render_image(red_rgba);
        let histogram = histogram_of_render_image(&raster);
        assert_eq!(histogram.red[200], 8, "red lane bins the red channel");
        assert_eq!(histogram.blue[0], 8, "the blue lane never saw a blue byte");
        // Rec. 709 luma of (200, 0, 0) lands near bin 43, not blue's ~14.
        assert_eq!(histogram.luminance[43], 8);
    }
}
