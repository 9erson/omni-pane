//! Questions where the system has no alert of its own. GPUI draws them inside
//! the window then; this replaces its stand-in, which cuts long text off,
//! ignores the keyboard and the theme.

use gpui::{
    App, Context, EventEmitter, FocusHandle, Focusable, KeyDownEvent, PromptButton, PromptHandle,
    PromptLevel, PromptResponse, Render, RenderablePromptHandle, Role, Window, div, prelude::*, px,
};
use gpui_component::ActiveTheme as _;

struct Prompt {
    message: String,
    detail: Option<String>,
    answers: Vec<PromptButton>,
    focus: FocusHandle,
}

pub(crate) fn install(cx: &mut App) {
    cx.set_prompt_builder(build);
}

fn build(
    _: PromptLevel,
    message: &str,
    detail: Option<&str>,
    answers: &[PromptButton],
    handle: PromptHandle,
    window: &mut Window,
    cx: &mut App,
) -> RenderablePromptHandle {
    let prompt = cx.new(|cx| Prompt {
        message: message.to_owned(),
        detail: detail.map(str::to_owned),
        answers: answers.to_vec(),
        focus: cx.focus_handle(),
    });
    handle.with_view(prompt, window, cx)
}

impl Prompt {
    /// Return takes the first answer and Escape the one that cancels, as an
    /// alert does on macOS.
    fn key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let answer = match event.keystroke.key.as_str() {
            "enter" => Some(0),
            "escape" => self
                .answers
                .iter()
                .position(|answer| answer.label().as_ref() == "Cancel"),
            _ => None,
        };
        if let Some(answer) = answer {
            cx.emit(PromptResponse(answer));
        }
        // Nothing behind the question may act on a key.
        cx.stop_propagation();
    }
}

impl EventEmitter<PromptResponse> for Prompt {}

impl Focusable for Prompt {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Prompt {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let answers = self.answers.iter().enumerate().map(|(index, answer)| {
            crate::ui::labeled_button(("prompt-answer", index), gpui_component::Size::Medium)
                .label(answer.label().clone())
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(PromptResponse(index));
                    cx.stop_propagation();
                }))
        });
        let theme = cx.theme();
        div()
            .size_full()
            .absolute()
            .top_0()
            .left_0()
            .occlude()
            .bg(gpui::opaque_grey(0.3, 0.5))
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .id("prompt")
                    .role(Role::AlertDialog)
                    .aria_label(self.message.clone())
                    .track_focus(&self.focus)
                    .on_key_down(cx.listener(Self::key))
                    .w(px(400.))
                    .max_w_full()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .rounded_lg()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.popover)
                    .text_color(theme.popover_foreground)
                    .shadow_lg()
                    .child(
                        div()
                            .w_full()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(self.message.clone()),
                    )
                    .children(
                        self.detail
                            .clone()
                            .map(|detail| div().w_full().text_sm().child(detail)),
                    )
                    .child(
                        div()
                            .mt_2()
                            .flex()
                            .flex_wrap()
                            .justify_end()
                            .gap_2()
                            .children(answers),
                    ),
            )
    }
}
