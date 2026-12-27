//! The shared Style popover (#720, #722) for both images and PDFs:
//! color swatches, fill swatches (including None), stroke/border width, and
//! text size. Uses the same click-away backdrop and open-popover guard as
//! [`crate::pane_popover`].

use gpui::{AnyElement, Context, Role, SharedString, Window, div, prelude::*, px};
use gpui_base::A11yDisabledExt as _;
use gpui_component::{ActiveTheme as _, Icon, tooltip::Tooltip};
use gpui_kit_assets::IconName;
use omni_core::Id;
use omni_core::pane_menu::{ContentRect, PopupOrigin, TriggerRect, anchor_for};
use omni_core::pdf_markup::MarkupColor;
use omni_core::tab_toolbar::{StyleChoice, StyleControl};

use crate::Workspace;
use crate::commands::Command;

/// A live Style popover anchored beneath the toolbar's Style button.
#[derive(Clone, Debug)]
pub(crate) struct StylePopover {
    pub(crate) tab: Id,
    pub(crate) style: StyleControl<Command>,
    pub(crate) anchor: (f64, f64),
}

impl StylePopover {
    pub(crate) fn open(
        tab: Id,
        style: StyleControl<Command>,
        trigger: TriggerRect,
        window_size: (f64, f64),
    ) -> Self {
        let anchor = anchor_for(
            PopupOrigin::Trigger(trigger),
            ContentRect {
                x: 0.0,
                y: 0.0,
                width: window_size.0,
                height: window_size.1,
            },
            true,
        );
        Self {
            tab,
            style,
            anchor: (anchor.x, anchor.y),
        }
    }
}

/// Build a [`StyleControl`] over the shared markup palette, widths and font
/// sizes. Both images and PDFs call this helper so the two pickers stay
/// identical.
pub(crate) fn build_style_control(
    current_color: MarkupColor,
    current_fill: Option<MarkupColor>,
    current_width: u8,
    widths: &[u8],
    current_font_size: u8,
    unavailable: Option<String>,
    fill_unavailable: Option<String>,
    width_unavailable: Option<String>,
    font_size_unavailable: Option<String>,
    color_cmd: impl Fn(usize) -> Command,
    fill_cmd: impl Fn(Option<usize>) -> Command,
    width_cmd: impl Fn(u8) -> Command,
    font_size_cmd: impl Fn(u8) -> Command,
) -> StyleControl<Command> {
    use omni_core::pdf_markup::{FONT_SIZES, PALETTE};
    let color_name = |c: MarkupColor| c.palette_name();
    let colors = PALETTE
        .iter()
        .enumerate()
        .map(|(i, &color)| StyleChoice {
            value: color,
            label: color_name(color).to_owned(),
            command: color_cmd(i),
            active: current_color == color,
            unavailable: None,
        })
        .collect();
    let mut fills = vec![StyleChoice {
        value: None,
        label: "None".to_owned(),
        command: fill_cmd(None),
        active: current_fill.is_none(),
        unavailable: fill_unavailable.clone(),
    }];
    fills.extend(PALETTE.iter().enumerate().map(|(i, &color)| StyleChoice {
        value: Some(color),
        label: color_name(color).to_owned(),
        command: fill_cmd(Some(i)),
        active: current_fill == Some(color),
        unavailable: fill_unavailable.clone(),
    }));
    let widths = widths
        .iter()
        .copied()
        .map(|w| StyleChoice {
            value: w,
            label: if w == 0 {
                "None".to_owned()
            } else {
                format!("{w} pt")
            },
            command: width_cmd(w),
            active: current_width == w,
            unavailable: width_unavailable.clone(),
        })
        .collect();
    let font_sizes = FONT_SIZES
        .iter()
        .copied()
        .map(|size| StyleChoice {
            value: size,
            label: format!("{size} pt"),
            command: font_size_cmd(size),
            active: current_font_size == size,
            unavailable: font_size_unavailable.clone(),
        })
        .collect();
    StyleControl {
        id: "style",
        label: "Style",
        colors,
        fills,
        widths,
        font_sizes,
        unavailable,
    }
}

fn color_dot(color: MarkupColor, border: gpui::Hsla) -> gpui::Div {
    let hex = (u32::from(color.r) << 16) | (u32::from(color.g) << 8) | u32::from(color.b);
    div()
        .size(px(14.))
        .rounded_full()
        .border_1()
        .border_color(border)
        .bg(gpui::rgb(hex))
}

fn section_label(text: &'static str, color: gpui::Hsla) -> AnyElement {
    div()
        .text_size(px(11.))
        .text_color(color)
        .child(text)
        .into_any_element()
}

fn close_and_run(
    this: &mut Workspace,
    tab: Id,
    command: Command,
    w: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if this.style_popover.take().is_some() {
        this.popover_closed(w, cx);
    }
    this.press_tool(tab, command, w, cx);
}

fn swatch_button(
    id: String,
    tab: Id,
    name: String,
    command: Command,
    active: bool,
    unavailable: Option<String>,
    face: AnyElement,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let hover = crate::ui::hover_fill(cx);
    let tip = match &unavailable {
        Some(reason) => format!("{name} · {reason}"),
        None => name.clone(),
    };
    let available = unavailable.is_none();
    let el = div()
        .id(SharedString::from(id.clone()))
        .debug_selector(move || id)
        .role(Role::Button)
        .aria_label(name)
        .aria_description(tip.clone())
        .aria_toggled(crate::ui::toggled(active))
        .size(px(22.))
        .flex()
        .items_center()
        .justify_center()
        .rounded_sm()
        .border_1()
        .border_color(gpui::transparent_black())
        // A firmer edge than a button's: the face is only a colour dot.
        .when(active, |el| {
            crate::ui::selected_surface(el, cx).border_color(cx.theme().muted_foreground)
        })
        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        .child(face);
    if available {
        crate::ui::pressable(
            el.cursor_pointer()
                .when(!active, |el| el.hover(move |s| s.bg(hover))),
            cx,
            move |this, w, cx| close_and_run(this, tab, command, w, cx),
        )
        .a11y_disabled(false)
        .into_any_element()
    } else {
        el.opacity(0.45).a11y_disabled(true).into_any_element()
    }
}

fn chip_button(
    id: String,
    tab: Id,
    name: String,
    label: String,
    command: Command,
    active: bool,
    unavailable: Option<String>,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let hover = crate::ui::hover_fill(cx);
    let tip = match &unavailable {
        Some(reason) => format!("{name} · {reason}"),
        None => name.clone(),
    };
    let available = unavailable.is_none();
    let el = div()
        .id(SharedString::from(id.clone()))
        .debug_selector(move || id)
        .role(Role::Button)
        .aria_label(name)
        .aria_description(tip.clone())
        .aria_toggled(crate::ui::toggled(active))
        .h(px(22.))
        .px_1p5()
        .flex()
        .items_center()
        .gap_0p5()
        .rounded_sm()
        .border_1()
        .border_color(cx.theme().border)
        .when(active, |el| crate::ui::selected_surface(el, cx))
        .text_size(px(11.))
        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        .children(active.then(|| Icon::new(IconName::Check).size(px(10.))))
        .child(label);
    if available {
        crate::ui::pressable(
            el.cursor_pointer()
                .when(!active, |el| el.hover(move |s| s.bg(hover))),
            cx,
            move |this, w, cx| close_and_run(this, tab, command, w, cx),
        )
        .a11y_disabled(false)
        .into_any_element()
    } else {
        el.text_color(cx.theme().muted_foreground)
            .opacity(0.45)
            .a11y_disabled(true)
            .into_any_element()
    }
}

fn render_popover(popover: &StylePopover, cx: &mut Context<Workspace>) -> AnyElement {
    let tab = popover.tab;
    let style = &popover.style;
    let border = cx.theme().border;
    let muted = cx.theme().muted_foreground;

    let color_row =
        div()
            .flex()
            .items_center()
            .gap_1()
            .children(style.colors.iter().enumerate().map(|(i, choice)| {
                swatch_button(
                    format!("style-color-{i}-{tab}"),
                    tab,
                    format!("Color {}", choice.label),
                    choice.command,
                    choice.active,
                    choice.unavailable.clone(),
                    color_dot(choice.value, border).into_any_element(),
                    cx,
                )
            }));

    let fill_row =
        div()
            .flex()
            .items_center()
            .gap_1()
            .children(style.fills.iter().enumerate().map(|(i, choice)| {
                let face = match choice.value {
                    None => Icon::new(IconName::Ban)
                        .size(px(13.))
                        .text_color(muted)
                        .into_any_element(),
                    Some(color) => color_dot(color, border).into_any_element(),
                };
                swatch_button(
                    format!("style-fill-{i}-{tab}"),
                    tab,
                    format!("Fill {}", choice.label),
                    choice.command,
                    choice.active,
                    choice.unavailable.clone(),
                    face,
                    cx,
                )
            }));

    let width_row =
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .children(style.widths.iter().map(|choice| {
                chip_button(
                    format!("style-width-{}-{tab}", choice.value),
                    tab,
                    format!("Width {}", choice.label),
                    choice.label.clone(),
                    choice.command,
                    choice.active,
                    choice.unavailable.clone(),
                    cx,
                )
            }));

    let size_row =
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .children(style.font_sizes.iter().map(|choice| {
                chip_button(
                    format!("style-size-{}-{tab}", choice.value),
                    tab,
                    format!("Text Size {}", choice.label),
                    choice.label.clone(),
                    choice.command,
                    choice.active,
                    choice.unavailable.clone(),
                    cx,
                )
            }));

    let card = div()
        .id(SharedString::from(format!("toolbar-style-popover-{tab}")))
        .role(Role::Group)
        .aria_label("Style")
        .occlude()
        .absolute()
        .left(px(popover.anchor.0 as f32))
        .top(px(popover.anchor.1 as f32))
        .p_2()
        .flex()
        .flex_col()
        .gap_1p5()
        .rounded_md()
        .border_1()
        .border_color(border)
        .bg(cx.theme().popover)
        .shadow_lg()
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(section_label("Color", muted))
        .child(color_row)
        .child(section_label("Fill", muted))
        .child(fill_row)
        .child(section_label("Width", muted))
        .child(width_row)
        .child(section_label("Text Size", muted))
        .child(size_row);

    div()
        .absolute()
        .inset_0()
        .occlude()
        .on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(|this, _, w, cx| {
                if this.style_popover.take().is_some() {
                    this.popover_closed(w, cx);
                }
            }),
        )
        .child(card)
        .into_any_element()
}

/// Render the live Style popover when open, otherwise an empty element.
pub(crate) fn render_if_open(this: &Workspace, cx: &mut Context<Workspace>) -> AnyElement {
    match &this.style_popover {
        Some(popover) => render_popover(popover, cx),
        None => div().into_any_element(),
    }
}
