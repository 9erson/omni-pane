// Targeted imports (replacing the crate-root glob).
use super::Workspace;
use gpui::prelude::FluentBuilder;
use gpui::{Context, FontWeight, div, px, relative, rgb};
use gpui_component::ActiveTheme;
use omni_core::{Appearance, DarkTheme, LightTheme, Settings};

const LIGHT_THEMES: [(LightTheme, &str); 3] = [
    (LightTheme::GithubLight, "GitHub Light"),
    (LightTheme::CatppuccinLatte, "Catppuccin Latte"),
    (LightTheme::AtomOneLight, "Atom One Light"),
];

const DARK_THEMES: [(DarkTheme, &str); 3] = [
    (DarkTheme::TokyoNight, "Tokyo Night"),
    (DarkTheme::CatppuccinMocha, "Catppuccin Mocha"),
    (DarkTheme::OneDarkPro, "One Dark Pro"),
];

pub(super) fn render_appearance_section(
    settings: &Settings,
    query: &str,
    cx: &mut Context<Workspace>,
) -> Option<gpui::AnyElement> {
    let show = query.is_empty()
        || ["appearance", "theme", "system", "light", "dark"]
            .iter()
            .any(|kw| kw.contains(query));
    if !show {
        return None;
    }

    let is_dark_active = match settings.appearance {
        Appearance::System => cx.theme().is_dark(),
        Appearance::Light => false,
        Appearance::Dark => true,
    };

    let modes = [
        (Appearance::System, "System"),
        (Appearance::Light, "Light"),
        (Appearance::Dark, "Dark"),
    ];

    let segmented = div()
        .flex()
        .items_center()
        .p(px(3.))
        .rounded_md()
        .bg(cx.theme().secondary)
        .children(modes.into_iter().enumerate().map(|(idx, (mode, label))| {
            let selected = settings.appearance == mode;
            div()
                .id(("appearance-mode", idx))
                .px(px(10.))
                .py(px(4.))
                .rounded(px(5.))
                .text_xs()
                .cursor_pointer()
                .when(selected, |el| {
                    el.bg(cx.theme().background)
                        .shadow_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                })
                .when(!selected, |el| {
                    el.hover(|s| s.bg(cx.theme().muted.opacity(0.5)))
                })
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    let mut next = this.settings.clone();
                    next.appearance = mode;
                    this.update_preferences(next, cx);
                }))
        }));

    let show_light = matches!(settings.appearance, Appearance::System | Appearance::Light);
    let show_dark = matches!(settings.appearance, Appearance::System | Appearance::Dark);

    Some(
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Appearance"),
                    )
                    .child(segmented),
            )
            .when(show_light, |el| {
                el.child(render_theme_row(
                    "Light theme",
                    !is_dark_active,
                    true,
                    &LIGHT_THEMES,
                    |t| *t == settings.light_theme,
                    |next, t| next.light_theme = t,
                    cx,
                ))
            })
            .when(show_dark, |el| {
                el.child(render_theme_row(
                    "Dark theme",
                    is_dark_active,
                    false,
                    &DARK_THEMES,
                    |t| *t == settings.dark_theme,
                    |next, t| next.dark_theme = t,
                    cx,
                ))
            })
            .into_any_element(),
    )
}

fn render_theme_row<T: Copy + 'static>(
    title: &'static str,
    active: bool,
    is_light: bool,
    themes: &[(T, &'static str); 3],
    is_selected: impl Fn(&T) -> bool,
    apply_theme: fn(&mut Settings, T),
    cx: &mut Context<Workspace>,
) -> gpui::AnyElement {
    let row_id = if is_light {
        "light-theme"
    } else {
        "dark-theme"
    };
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(div().text_xs().font_weight(FontWeight::MEDIUM).child(title))
                .when(active, |el| {
                    el.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("Active"),
                    )
                }),
        )
        .child(
            div()
                .flex()
                .gap(px(9.))
                .w_full()
                .children(themes.iter().enumerate().map(|(index, &(theme, name))| {
                    let selected = is_selected(&theme);
                    let [bg, sidebar, keyword, accent, string] =
                        crate::appearance::preview(is_light, index);
                    let border_color = if selected {
                        rgb(accent).into()
                    } else {
                        cx.theme().border
                    };

                    div()
                        .id((row_id, index))
                        .flex_1()
                        .p(px(4.))
                        .rounded_md()
                        .border_1()
                        .border_color(border_color)
                        .when(selected, |el| el.border_2())
                        .cursor_pointer()
                        .flex()
                        .flex_col()
                        .gap(px(5.))
                        .child(
                            div()
                                .relative()
                                .h(px(52.))
                                .w_full()
                                .rounded(px(4.))
                                .overflow_hidden()
                                .bg(rgb(bg))
                                .flex()
                                .child(div().w(relative(0.2)).h_full().bg(rgb(sidebar)))
                                .child(
                                    div()
                                        .flex_1()
                                        .px(px(6.))
                                        .py(px(8.))
                                        .flex()
                                        .flex_col()
                                        .justify_center()
                                        .gap(px(4.))
                                        .child(mini_line(keyword, 0.45, 0.0))
                                        .child(mini_line(accent, 0.57, 0.09))
                                        .child(mini_line(string, 0.68, 0.09))
                                        .child(mini_line(keyword, 0.31, 0.0)),
                                )
                                .when(selected, |el| {
                                    el.child(
                                        div()
                                            .absolute()
                                            .top(px(4.))
                                            .right(px(4.))
                                            .w(px(16.))
                                            .h(px(16.))
                                            .rounded_full()
                                            .bg(rgb(accent))
                                            .text_color(rgb(bg))
                                            .text_xs()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child("✓"),
                                    )
                                }),
                        )
                        .child(div().text_xs().child(name))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let mut next = this.settings.clone();
                            apply_theme(&mut next, theme);
                            this.update_preferences(next, cx);
                        }))
                })),
        )
        .into_any_element()
}

fn mini_line(color: u32, width: f32, margin_left: f32) -> gpui::AnyElement {
    div()
        .h(px(4.))
        .w(relative(width))
        .ml(relative(margin_left))
        .rounded(px(2.))
        .bg(rgb(color))
        .into_any_element()
}
