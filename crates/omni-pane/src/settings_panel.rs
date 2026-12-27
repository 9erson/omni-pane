use crate::Workspace;
use gpui::{App, Context, FontWeight, KeyDownEvent, Window, div, prelude::*, px, relative, rgb};
use gpui_base::A11yDisabledExt as _;
use gpui_component::input::Input;
use gpui_component::{ActiveTheme, Sizable, Theme, ThemeConfig, ThemeMode, tooltip::Tooltip};
use omni_core::model3d::Renderer;
use omni_core::observability::LogLevel;
use omni_core::{Appearance, DarkTheme, LightTheme, Settings};
use std::rc::Rc;

struct Palette {
    name: &'static str,
    dark: bool,
    bg: u32,
    sidebar: u32,
    surface: u32,
    fg: u32,
    muted_fg: u32,
    border: u32,
    accent: u32,
    accent_fg: u32,
    selection: u32,
    /// Selected text in the editor and fields.
    text_selection: u32,
    keyword: u32,
    string: u32,
    comment: u32,
    function: u32,
    type_color: u32,
    number: u32,
    constant: u32,
    operator: u32,
    tag: u32,
    ansi: [u32; 16],
}

const LIGHT_PALETTES: [Palette; 3] = [
    Palette {
        name: "GitHub Light",
        dark: false,
        bg: 0xffffff,
        sidebar: 0xf6f8fa,
        surface: 0xf6f8fa,
        fg: 0x24292f,
        muted_fg: 0x57606a,
        border: 0xd0d7de,
        accent: 0x0969da,
        accent_fg: 0xffffff,
        selection: 0xdde8f8,
        text_selection: 0xdde8f8,
        keyword: 0xcf222e,
        string: 0x0a3069,
        comment: 0x6e7781,
        function: 0x8250df,
        type_color: 0x953800,
        number: 0x0550ae,
        constant: 0x0550ae,
        operator: 0xcf222e,
        tag: 0x116329,
        ansi: [
            0x24292f, 0xcf222e, 0x116329, 0x4d2d00, 0x0969da, 0x8250df, 0x1b7c83, 0x6e7781,
            0x57606a, 0xa40e26, 0x1a7f37, 0x633c01, 0x218bff, 0xa475f9, 0x3192aa, 0x8c959f,
        ],
    },
    Palette {
        name: "Catppuccin Latte",
        dark: false,
        bg: 0xeff1f5,
        sidebar: 0xe6e9ef,
        surface: 0xdce0e8,
        fg: 0x4c4f69,
        muted_fg: 0x6c6f85,
        border: 0xbcc0cc,
        accent: 0x1e66f5,
        accent_fg: 0xeff1f5,
        selection: 0xcad3f5,
        text_selection: 0xcad3f5,
        keyword: 0x8839ef,
        string: 0x40a02b,
        comment: 0x9ca0b0,
        function: 0x1e66f5,
        type_color: 0xdf8e1d,
        number: 0xfe640b,
        constant: 0xfe640b,
        operator: 0x04a5e5,
        tag: 0x1e66f5,
        ansi: [
            0x5c5f77, 0xd20f39, 0x40a02b, 0xdf8e1d, 0x1e66f5, 0xea76cb, 0x179299, 0xacb0be,
            0x6c6f85, 0xd20f39, 0x40a02b, 0xdf8e1d, 0x1e66f5, 0xea76cb, 0x179299, 0xbcc0cc,
        ],
    },
    Palette {
        name: "Atom One Light",
        dark: false,
        bg: 0xfafafa,
        sidebar: 0xf0f0f1,
        surface: 0xeaeaeb,
        fg: 0x383a42,
        muted_fg: 0x696c77,
        border: 0xdbdbdc,
        accent: 0x4078f2,
        accent_fg: 0xffffff,
        selection: 0xe5e5e6,
        text_selection: 0xcfdcfa,
        keyword: 0xa626a4,
        string: 0x50a14f,
        comment: 0xa0a1a7,
        function: 0x4078f2,
        type_color: 0xc18401,
        number: 0x986801,
        constant: 0x986801,
        operator: 0x0184bc,
        tag: 0xe45649,
        ansi: [
            0x383a42, 0xe45649, 0x50a14f, 0xc18401, 0x4078f2, 0xa626a4, 0x0184bc, 0xa0a1a7,
            0x696c77, 0xca1243, 0x408a3f, 0x986801, 0x2b65e0, 0x8a1f88, 0x016b98, 0xd3d3d4,
        ],
    },
];

const DARK_PALETTES: [Palette; 3] = [
    Palette {
        name: "Tokyo Night",
        dark: true,
        bg: 0x1a1b26,
        sidebar: 0x16161e,
        surface: 0x24283b,
        fg: 0xc0caf5,
        muted_fg: 0x565f89,
        border: 0x3b4261,
        accent: 0x7aa2f7,
        accent_fg: 0x1a1b26,
        selection: 0x283457,
        text_selection: 0x283457,
        keyword: 0xbb9af7,
        string: 0x9ece6a,
        comment: 0x565f89,
        function: 0x7aa2f7,
        type_color: 0x2ac3de,
        number: 0xff9e64,
        constant: 0xff9e64,
        operator: 0x89ddff,
        tag: 0xf7768e,
        ansi: [
            0x15161e, 0xf7768e, 0x9ece6a, 0xe0af68, 0x7aa2f7, 0xbb9af7, 0x7dcfff, 0xa9b1d6,
            0x414868, 0xf7768e, 0x9ece6a, 0xe0af68, 0x7aa2f7, 0xbb9af7, 0x7dcfff, 0xc0caf5,
        ],
    },
    Palette {
        name: "Catppuccin Mocha",
        dark: true,
        bg: 0x1e1e2e,
        sidebar: 0x181825,
        surface: 0x313244,
        fg: 0xcdd6f4,
        muted_fg: 0x6c7086,
        border: 0x45475a,
        accent: 0x89b4fa,
        accent_fg: 0x1e1e2e,
        selection: 0x313244,
        text_selection: 0x45475a,
        keyword: 0xcba6f7,
        string: 0xa6e3a1,
        comment: 0x6c7086,
        function: 0x89b4fa,
        type_color: 0xf9e2af,
        number: 0xfab387,
        constant: 0xfab387,
        operator: 0x89dceb,
        tag: 0x89b4fa,
        ansi: [
            0x45475a, 0xf38ba8, 0xa6e3a1, 0xf9e2af, 0x89b4fa, 0xf5c2e7, 0x94e2d5, 0xbac2de,
            0x585b70, 0xf38ba8, 0xa6e3a1, 0xf9e2af, 0x89b4fa, 0xf5c2e7, 0x94e2d5, 0xa6adc8,
        ],
    },
    Palette {
        name: "One Dark Pro",
        dark: true,
        bg: 0x282c34,
        sidebar: 0x21252b,
        surface: 0x2c313c,
        fg: 0xabb2bf,
        muted_fg: 0x5c6370,
        border: 0x3e4451,
        accent: 0x61afef,
        accent_fg: 0x282c34,
        selection: 0x3e4451,
        text_selection: 0x3e4451,
        keyword: 0xc678dd,
        string: 0x98c379,
        comment: 0x5c6370,
        function: 0x61afef,
        type_color: 0xe5c07b,
        number: 0xd19a66,
        constant: 0xd19a66,
        operator: 0x56b6c2,
        tag: 0xe06c75,
        ansi: [
            0x282c34, 0xe06c75, 0x98c379, 0xe5c07b, 0x61afef, 0xc678dd, 0x56b6c2, 0xabb2bf,
            0x5c6370, 0xe06c75, 0x98c379, 0xe5c07b, 0x61afef, 0xc678dd, 0x56b6c2, 0xffffff,
        ],
    },
];

pub fn preview(light: bool, index: usize) -> [u32; 5] {
    let p = if light {
        &LIGHT_PALETTES[index.min(LIGHT_PALETTES.len() - 1)]
    } else {
        &DARK_PALETTES[index.min(DARK_PALETTES.len() - 1)]
    };
    [p.bg, p.sidebar, p.keyword, p.accent, p.string]
}

pub fn terminal_ansi(theme: &Theme) -> [u32; 16] {
    let name = theme.theme_name().as_ref();
    LIGHT_PALETTES
        .iter()
        .chain(DARK_PALETTES.iter())
        .find(|p| p.name == name)
        .unwrap_or(if theme.is_dark() {
            &DARK_PALETTES[0]
        } else {
            &LIGHT_PALETTES[0]
        })
        .ansi
}

fn hex(c: u32) -> String {
    format!("#{c:06x}")
}

fn build_config(p: &Palette) -> Rc<ThemeConfig> {
    let mode = if p.dark { "dark" } else { "light" };
    let mut json = serde_json::json!({
        "name": p.name,
        "mode": mode,
        "colors": {
            "background": hex(p.bg),
            "foreground": hex(p.fg),
            "border": hex(p.border),
            "input.border": hex(p.border),
            "ring": hex(p.accent),
            "primary.background": hex(p.accent),
            "primary.foreground": hex(p.accent_fg),
            "secondary.background": hex(p.surface),
            "secondary.foreground": hex(p.fg),
            "muted.background": hex(p.surface),
            "muted.foreground": hex(p.muted_fg),
            "accent.background": hex(p.selection),
            "accent.foreground": hex(p.fg),
            "popover.background": hex(p.sidebar),
            "popover.foreground": hex(p.fg),
            "sidebar.background": hex(p.sidebar),
            "sidebar.foreground": hex(p.fg),
            "sidebar.border": hex(p.border),
            "sidebar.primary.background": hex(p.accent),
            "sidebar.primary.foreground": hex(p.accent_fg),
            "sidebar.accent.background": hex(p.selection),
            "sidebar.accent.foreground": hex(p.fg),
            "tab_bar.background": hex(p.sidebar),
            "tab.active.background": hex(p.bg),
            "tab.active.foreground": hex(p.fg),
            "tab.foreground": hex(p.muted_fg),
            "title_bar.background": hex(p.sidebar),
            "title_bar.border": hex(p.border),
            "list.background": hex(p.bg),
            "list.active.background": hex(p.selection),
            "list.hover.background": hex(p.surface),
            "selection.background": hex(p.text_selection),
            "caret": hex(p.accent),
        },
        "highlight": {
            "editor.background": hex(p.bg),
            "editor.foreground": hex(p.fg),
            "editor.active_line.background": hex(p.surface),
            "editor.line_number": hex(p.muted_fg),
            "editor.active_line_number": hex(p.fg),
            "syntax": {
                "comment": { "color": hex(p.comment) },
                "constant": { "color": hex(p.constant) },
                "function": { "color": hex(p.function) },
                "keyword": { "color": hex(p.keyword) },
                "number": { "color": hex(p.number) },
                "operator": { "color": hex(p.operator) },
                "string": { "color": hex(p.string) },
                "tag": { "color": hex(p.tag) },
                "type": { "color": hex(p.type_color) },
                "variable": { "color": hex(p.fg) },
            }
        }
    });
    // Status colors (danger, warning, success, info) derive from these.
    for (name, color) in [
        ("base.red", "#ef4444"),
        ("base.yellow", "#eab308"),
        ("base.green", "#22c55e"),
        ("base.cyan", "#06b6d4"),
        ("base.blue", "#3b82f6"),
        ("base.magenta", "#9333ea"),
    ] {
        json["colors"][name] = color.into();
    }
    Rc::new(serde_json::from_value(json).expect("valid built-in theme config"))
}

fn light_palette(theme: LightTheme) -> &'static Palette {
    match theme {
        LightTheme::GithubLight => &LIGHT_PALETTES[0],
        LightTheme::CatppuccinLatte => &LIGHT_PALETTES[1],
        LightTheme::AtomOneLight => &LIGHT_PALETTES[2],
    }
}

fn dark_palette(theme: DarkTheme) -> &'static Palette {
    match theme {
        DarkTheme::TokyoNight => &DARK_PALETTES[0],
        DarkTheme::CatppuccinMocha => &DARK_PALETTES[1],
        DarkTheme::OneDarkPro => &DARK_PALETTES[2],
    }
}

pub fn apply(settings: &Settings, cx: &mut App) {
    let light_cfg = build_config(light_palette(settings.light_theme));
    let dark_cfg = build_config(dark_palette(settings.dark_theme));
    {
        let theme = Theme::global_mut(cx);
        theme.light_theme = light_cfg;
        theme.dark_theme = dark_cfg;
        // A focused control tints its border and draws no halo around it.
        theme.focus_ring = false;
    }
    let mode: ThemeMode = match settings.appearance {
        Appearance::System => cx.window_appearance().into(),
        Appearance::Light => ThemeMode::Light,
        Appearance::Dark => ThemeMode::Dark,
    };
    Theme::change(mode, None, cx);
}

pub fn sync_window(appearance: Appearance, window: &mut Window, cx: &mut App) {
    if appearance == Appearance::System {
        Theme::sync_system_appearance(Some(window), cx);
    }
}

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

pub(crate) fn render_appearance_section(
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
                .role(gpui::Role::RadioButton)
                .aria_label(label)
                .aria_toggled(crate::ui::toggled(selected))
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
                .map(|el| {
                    crate::ui::pressable(el, cx, move |this, _, cx| {
                        let mut next = this.settings().clone();
                        next.appearance = mode;
                        this.update_preferences(next, cx);
                    })
                })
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
                        heading("settings-appearance", "Appearance")
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD),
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
                .child(
                    heading(title, title)
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM),
                )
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
                    let [bg, sidebar, keyword, accent, string] = preview(is_light, index);
                    let border_color = if selected {
                        rgb(accent).into()
                    } else {
                        cx.theme().border
                    };

                    div()
                        .id((row_id, index))
                        .role(gpui::Role::RadioButton)
                        .aria_label(format!("{title}: {name}"))
                        .aria_toggled(crate::ui::toggled(selected))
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
                        .map(|el| {
                            crate::ui::pressable(el, cx, move |this, _, cx| {
                                let mut next = this.settings().clone();
                                apply_theme(&mut next, theme);
                                this.update_preferences(next, cx);
                            })
                        })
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

/// The six observability levels, in severity order, as Settings rows.
const LOG_LEVELS: [(LogLevel, &str); 6] = [
    (LogLevel::Off, "off"),
    (LogLevel::Error, "error"),
    (LogLevel::Warn, "warn"),
    (LogLevel::Info, "info"),
    (LogLevel::Debug, "debug"),
    (LogLevel::Trace, "trace"),
];

/// Settings modal `Log level` row (architecture: `Settings` configures
/// `log_level`, default `info`). One segmented selector over the six
/// severity levels, persisting through the shared `update_preferences`
/// save path; the level applies live via the global logger.
pub(crate) fn render_logging_section(
    settings: &Settings,
    query: &str,
    cx: &mut Context<Workspace>,
) -> Option<gpui::AnyElement> {
    let segmented = div()
        .flex()
        .items_center()
        .p(px(3.))
        .rounded_md()
        .bg(cx.theme().secondary)
        .children(
            LOG_LEVELS
                .into_iter()
                .enumerate()
                .map(|(idx, (level, label))| {
                    let selected = settings.log_level == level;
                    div()
                        .id(("log-level", idx))
                        .role(gpui::Role::RadioButton)
                        .aria_label(format!("Log level: {label}"))
                        .aria_toggled(crate::ui::toggled(selected))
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
                        .map(|el| {
                            crate::ui::pressable(el, cx, move |this, _, cx| {
                                let mut next = this.settings().clone();
                                next.log_level = level;
                                this.update_preferences(next, cx);
                            })
                        })
                }),
        );

    settings_section(
        "settings-logging",
        "Logging",
        &["log", "logging", "level", "observability"],
        query,
        vec![settings_row("settings-row-log-level", "Log level", segmented).into_any_element()],
    )
}

pub(crate) fn heading(
    id: impl Into<gpui::ElementId>,
    text: &'static str,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id.into())
        .role(gpui::Role::Heading)
        .aria_label(text)
        .child(text)
}

/// The Settings Show-hidden-files row's element id and label text, shared
/// with the tests so the rendered wiring stays pinned without a UI pass.
pub(crate) const SETTINGS_HIDDEN_FILES_ROW_ID: &str = "settings-hidden-files";

/// The Settings PDF-annotation-author row's element id (#442).
pub(crate) const SETTINGS_PDF_AUTHOR_ROW_ID: &str = "settings-pdf-author";

/// The Settings Contacts-AutoFill row's element id (#446).
pub(crate) const SETTINGS_PDF_AUTOFILL_ROW_ID: &str = "settings-pdf-autofill";

/// One Settings row (spec #774): the label on the left, the control on the
/// right.
pub(crate) fn settings_row(
    label_id: impl Into<gpui::ElementId>,
    label: impl Into<gpui::SharedString>,
    control: impl gpui::IntoElement,
) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_3()
        .child(
            div()
                .min_w_0()
                .child(gpui::Text::new(label_id.into(), label.into())),
        )
        .child(control)
}

/// The one switch-style control for on/off settings (spec #774): a pill
/// with a knob that carries the row's checkbox role, name and state.
pub(crate) fn settings_switch(
    id: impl Into<gpui::ElementId>,
    label: &'static str,
    on: bool,
    cx: &gpui::Context<Workspace>,
    toggle: impl Fn(&mut Workspace, &mut gpui::Window, &mut Context<Workspace>) + Clone + 'static,
) -> impl gpui::IntoElement {
    div()
        .id(id.into())
        .role(gpui::Role::CheckBox)
        .aria_label(label)
        .aria_toggled(crate::ui::toggled(on))
        .w(px(34.))
        .h(px(20.))
        .rounded_full()
        .p(px(2.))
        .flex()
        .flex_shrink_0()
        .when(on, |el| el.bg(cx.theme().accent).justify_end())
        .when(!on, |el| el.bg(cx.theme().border).justify_start())
        .child(div().size(px(16.)).rounded_full().bg(cx.theme().background))
        .map(|el| crate::ui::pressable(el, cx, toggle))
}

/// The pressable control a value-stepping row shows its current value in
/// (spec #774): it keeps the row's button name and spoken value.
fn settings_value(
    id: impl Into<gpui::ElementId>,
    label: &'static str,
    value: &str,
    cx: &gpui::Context<Workspace>,
    step: impl Fn(&mut Workspace, &mut gpui::Window, &mut Context<Workspace>) + Clone + 'static,
) -> impl gpui::IntoElement {
    div()
        .id(id.into())
        .role(gpui::Role::Button)
        .aria_label(label)
        .aria_value(value.to_owned())
        .px_2()
        .py(px(2.))
        .rounded_md()
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().muted)
        .child(gpui::text!(value))
        .map(|el| crate::ui::pressable(el, cx, step))
}

/// One Settings group (spec #774): its heading with the rows under it. The
/// heading hides when neither the title nor any row keyword matches.
fn settings_section(
    id: impl Into<gpui::ElementId>,
    title: &'static str,
    keywords: &[&str],
    query: &str,
    rows: Vec<gpui::AnyElement>,
) -> Option<gpui::AnyElement> {
    let show = query.is_empty() || keywords.iter().any(|kw| kw.contains(query));
    if !show {
        return None;
    }
    Some(
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                heading(id, title)
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .children(rows)
            .into_any_element(),
    )
}

/// The camera preset's label and the next one the starting view steps to.
fn model3d_camera_label(settings: &Settings) -> &'static str {
    use omni_core::model3d::CameraPreset::*;
    match settings.model3d.camera {
        Default => "Isometric",
        Front => "Front",
        Back => "Back",
        Left => "Left",
        Right => "Right",
        Top => "Top",
        Bottom => "Bottom",
    }
}

fn next_camera(current: omni_core::model3d::CameraPreset) -> omni_core::model3d::CameraPreset {
    use omni_core::model3d::CameraPreset::*;
    match current {
        Default => Front,
        Front => Back,
        Back => Left,
        Left => Right,
        Right => Top,
        Top => Bottom,
        Bottom => Default,
    }
}

/// The Editor group's font-size row: label left, the steppers and the
/// current size on the right (spec #774).
fn font_size_row(settings: &Settings, cx: &mut Context<Workspace>) -> gpui::AnyElement {
    let smaller = |el: gpui::Stateful<gpui::Div>| {
        el.tooltip(|window, cx| {
            // #303: concise labels in the shared tooltip format; these
            // steppers have no command surface, so no shortcut is resolved.
            Tooltip::new(crate::tooltip::format_tooltip("Decrease Font Size", None))
                .build(window, cx)
        })
    };
    settings_row(
        "settings-row-font-size",
        "Font size",
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .id("font-smaller")
                    .role(gpui::Role::Button)
                    .aria_label("Decrease Font Size")
                    .px_2()
                    .rounded_md()
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().muted)
                    .child("−")
                    .map(|el| {
                        crate::ui::pressable(smaller(el), cx, |this, _, cx| {
                            let mut settings = this.settings().clone();
                            settings.font_size = settings.zoomed_font_size(-1);
                            this.update_preferences(settings, cx);
                        })
                    }),
            )
            .child(gpui::Text::new(
                "settings-font-size".into(),
                format!("Font size: {}", settings.font_size).into(),
            ))
            .child(
                div()
                    .id("font-larger")
                    .role(gpui::Role::Button)
                    .aria_label("Increase Font Size")
                    .px_2()
                    .rounded_md()
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().muted)
                    .child("+")
                    .map(|el| {
                        crate::ui::pressable(el, cx, |this, _, cx| {
                            let mut settings = this.settings().clone();
                            settings.font_size = settings.zoomed_font_size(1);
                            this.update_preferences(settings, cx);
                        })
                    }),
            ),
    )
    .into_any_element()
}

pub(crate) fn render_overlay_settings(
    this: &Workspace,
    overlay: &crate::commands::Overlay,
    _w: &gpui::Window,
    cx: &mut gpui::Context<Workspace>,
) -> gpui::AnyElement {
    let crate::commands::Overlay::Settings {
        search,
        bindings,
        pdf_author,
    } = overlay
    else {
        return div().into_any_element();
    };
    let settings = this.settings();
    let query = search.read(cx).value().to_lowercase();
    let bound = crate::command_registry::bound_keys(&settings.shortcuts);
    div()
        .w(px(500.))
        .on_key_down(cx.listener(|this, event: &KeyDownEvent, w, cx| {
            if event.keystroke.key == "escape" {
                this.dismiss_overlay();
                this.focus_after_overlay(w, cx);
                cx.stop_propagation();
            }
        }))
        .child(Input::new(search))
        .flex()
        .flex_col()
        .gap_2()
        .children(render_appearance_section(settings, &query, cx))
        // Spec #774: the rows group under headings, labels sit on the left
        // and controls on the right, on/off settings use one switch and
        // value-steppers show the value in a pressable control.
        .children(settings_section(
            "settings-editor",
            "Editor",
            &["line numbers", "font size"],
            &query,
            vec![
                                    settings_row(
                        "settings-row-line-numbers",
                        "Line numbers",                    settings_switch(
                        "settings-lines",
                        "Line numbers",
                        settings.line_numbers,
                        cx,
                        |this, _, cx| {
                            let mut settings = this.settings().clone();
                            settings.line_numbers = !settings.line_numbers;
                            this.update_preferences(settings, cx);
                        },
                    ),
                )
                .into_any_element(),
                font_size_row(settings, cx),
            ],
        ))
        .children(settings_section(
            "settings-explorer",
            "Explorer",
            &["hidden files", "show hidden"],
            &query,
            vec![                settings_row(
                    "settings-row-show-hidden-files",
                    "Show hidden files",                settings_switch(
                    SETTINGS_HIDDEN_FILES_ROW_ID,
                    "Show hidden files",
                    settings.show_hidden_files,
                    cx,
                    |this, _, cx| {
                        let mut settings = this.settings().clone();
                        settings.show_hidden_files = !settings.show_hidden_files;
                        this.update_preferences(settings, cx);
                    },
                ),
            )
            .into_any_element()],
        ))
        .children(settings_section(
            "settings-viewers",
            "Viewers",
            &["viewer canvas background", "100 scale definition actual size dpi printout"],
            &query,
            vec![
                                    settings_row(
                        "settings-row-viewer-canvas-background",
                        "Viewer canvas background",                    settings_value(
                        "settings-canvas-background",
                        "Viewer canvas background",
                        settings.canvas_background.label(),
                        cx,
                        |this, _, cx| {
                            let mut settings = this.settings().clone();
                            settings.canvas_background = settings.canvas_background.cycle();
                            this.update_preferences(settings, cx);
                        },
                    ),
                )
                .into_any_element(),
                                    settings_row(
                        "settings-row-100-scale-definition",
                        "100% scale definition",                    settings_value(
                        "settings-actual-size",
                        "100% scale definition",
                        settings.actual_size.label(),
                        cx,
                        |this, _, cx| {
                            let mut settings = this.settings().clone();
                            settings.actual_size = settings.actual_size.cycle();
                            this.update_preferences(settings, cx);
                        },
                    ),
                )
                .into_any_element(),
            ],
        ))
        .children(settings_section(
            "settings-pdf",
            "PDF",
            &["author", "autofill contacts"],
            &query,
            {
                let mut rows = vec![
                                    settings_row(
                        "settings-row-pdf-annotation-author",
                        "PDF annotation author",                    div()
                        .id(SETTINGS_PDF_AUTHOR_ROW_ID)
                        .w(px(220.))
                        .flex_shrink_0()
                        .child(
                            Input::new(pdf_author)
                                .small()
                                .aria_label("PDF annotation author"),
                        ),
                )
                .into_any_element(),
                                    settings_row(
                        "settings-row-pdf-form-autofill-from-local-contacts",
                        "PDF form AutoFill from local Contacts",                    settings_switch(
                        SETTINGS_PDF_AUTOFILL_ROW_ID,
                        "PDF form AutoFill from local Contacts",
                        settings.pdf_contacts_autofill,
                        cx,
                        |this, _, cx| {
                            let mut settings = this.settings().clone();
                            settings.pdf_contacts_autofill = !settings.pdf_contacts_autofill;
                            this.update_preferences(settings, cx);
                        },
                    ),
                )
                .into_any_element(),
            ];
                // Contacts are macOS's; the row is the last one.
                if !cfg!(target_os = "macos") {
                    rows.pop();
                }
                rows
            },
        ))
        .children(settings_section(
            "settings-3d",
            "3D",
            &[
                "3d camera view",
                "3d renderer scenekit realitykit openusd storm ray traced software shaded wireframe",
                "3d render double-sided",
            ],
            &query,
            vec![
                                    settings_row(
                        "settings-row-3d-starting-view",
                        "3D starting view",                    settings_value(
                        "settings-3d-camera",
                        "3D starting view",
                        model3d_camera_label(settings),
                        cx,
                        |this, _, cx| {
                            let mut settings = this.settings().clone();
                            settings.model3d.camera = next_camera(settings.model3d.camera);
                            this.update_preferences(settings, cx);
                        },
                    ),
                )
                .into_any_element(),
                                    settings_row(
                        "settings-row-3d-default-renderer",
                        "3D default renderer",                    settings_value(
                        "settings-3d-renderer",
                        "3D default renderer",
                        settings.model3d.renderer().label(),
                        cx,
                        |this, _, cx| {
                            let mut settings = this.settings().clone();
                            let current = settings.model3d.renderer();
                            let at = Renderer::ALL.iter().position(|r| *r == current);
                            let next = Renderer::ALL
                                .into_iter()
                                .cycle()
                                .skip(at.unwrap_or(0) + 1)
                                .find(|r| r.available())
                                .unwrap_or_default();
                            settings.model3d.set_renderer(next);
                            this.update_preferences(settings, cx);
                        },
                    ),
                )
                .into_any_element(),
                                    settings_row(
                        "settings-row-3d-render-double-sided-by-default",
                        "3D render double-sided by default",                    settings_switch(
                        "settings-3d-sides",
                        "3D render double-sided by default",
                        settings.model3d.double_sided,
                        cx,
                        |this, _, cx| {
                            let mut settings = this.settings().clone();
                            settings.model3d.double_sided = !settings.model3d.double_sided;
                            this.update_preferences(settings, cx);
                        },
                    ),
                )
                .into_any_element(),
            ],
        ))
        .children(
            crate::platform::offers(&crate::commands::Command::CheckForUpdates)
                .then(|| {
                    settings_section(
                        "settings-updates",
                        "Updates",
                        &["update", "version", "check", "release", "automatic"],
                        &query,
                        crate::update::settings_rows(cx),
                    )
                })
                .flatten(),
        )
        .children(render_logging_section(settings, &query, cx))
        .children(crate::engines::render_section(&query, cx))
        .children(crate::presets_ui::render_section(this, &query, cx))
        .child(heading("settings-shortcuts", "Shortcuts"))
        .children(
            crate::command_registry::rebindable_shortcuts()
                .iter()
                .zip(bindings.iter())
                .enumerate()
                .filter_map(|(index, ((default, command), input))| {
                    use crate::command_registry::shortcut_owner;
                    let key = format!("{command:?}");
                    let name = crate::shortcuts_sheet::command_name(command);
                    if ![&key, &name]
                        .iter()
                        .any(|text| text.to_lowercase().contains(&query))
                    {
                        return None;
                    }
                    let value = input.read(cx).value().to_string();
                    let valid = crate::commands::valid_shortcut(&value);
                    let wanted = if value.is_empty() { default } else { &*value };
                    // Two commands on one key leave the first with none.
                    let owner = shortcut_owner(wanted, command, &bound);
                    let action = if let Some(owner) = &owner {
                        format!("Used by {}", crate::shortcuts_sheet::command_name(owner))
                    } else if valid {
                        "Apply".to_owned()
                    } else if value.is_empty() {
                        "Use default".to_owned()
                    } else {
                        "Invalid shortcut".to_owned()
                    };
                    let invalid = owner.is_some() || (!valid && !value.is_empty());
                    Some(
                        div()
                            .id(("apply-shortcut", index))
                            .role(gpui::Role::Button)
                            .aria_label(format!("{action} for {name}"))
                            // Spec #775: the Settings row layout — the
                            // command's shown name on the left, the field and
                            // its action on the right.
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(
                                div()
                                    .min_w_0()
                                    .child(gpui::Text::new(
                                        ("shortcut-name", index as usize).into(),
                                        name.clone().into(),
                                    )),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .flex_shrink_0()
                                    .child(
                                        div()
                                            .w(px(140.))
                                            .child(Input::new(input).aria_label(if invalid {
                                                format!("{name}, {action}")
                                            } else {
                                                name.clone()
                                            })),
                                    )
                                    .child(
                                        div()
                                            .when(invalid, |el| {
                                                el.text_color(cx.theme().danger)
                                            })
                                            .child(gpui::Text::new(
                                                ("shortcut-action", index as usize).into(),
                                                action.clone().into(),
                                            )),
                                    ),
                            )
                            .when(invalid, |el| {
                                el.child(crate::ui::said(
                                    ("shortcut-error", index),
                                    format!("{name}: {action}"),
                                    true,
                                ))
                            })
                            .when(!invalid, |el| {
                                el.map(|el| {
                                    crate::ui::pressable(el, cx, move |this, _, cx| {
                                        let mut settings = this.settings().clone();
                                        if value.is_empty() {
                                            settings.shortcuts.remove(&key);
                                        } else {
                                            settings.shortcuts.insert(key.clone(), value.clone());
                                        }
                                        this.update_preferences(settings, cx);
                                    })
                                })
                            })
                            .a11y_disabled(invalid),
                    )
                }),
        )
        .into_any_element()
}

#[cfg(test)]
mod palette_tests {
    use super::*;

    fn contrast(a: u32, b: u32) -> f32 {
        let luminance = |c: u32| {
            let channel = |shift: u32| {
                let v = ((c >> shift) & 0xff) as f32 / 255.;
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
        };
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn every_preset_shows_text_selection_and_the_caret_on_the_editor() {
        for p in LIGHT_PALETTES.iter().chain(&DARK_PALETTES) {
            // The canvas, and the current line's fill over it.
            for (surface, color) in [("canvas", p.bg), ("current line", p.surface)] {
                let selection = contrast(p.text_selection, color);
                assert!(
                    selection >= 1.1,
                    "{} selection on {surface}: {selection}",
                    p.name
                );
                // The caret, and the stars, rail marks and waveform drawn
                // in the same colour on the chrome tier.
                let primary = contrast(p.accent, color);
                assert!(primary >= 3., "{} primary on {surface}: {primary}", p.name);
            }
            let text = contrast(p.fg, p.text_selection);
            assert!(text >= 4.5, "{} selected text: {text}", p.name);
        }
    }

    #[test]
    fn every_preset_border_shows_against_content_and_chrome() {
        for p in LIGHT_PALETTES.iter().chain(&DARK_PALETTES) {
            for (surface, color) in [("content", p.bg), ("chrome", p.surface)] {
                let ratio = contrast(p.border, color);
                assert!(ratio >= 1.1, "{} {surface}: {ratio}", p.name);
            }
        }
    }
}
