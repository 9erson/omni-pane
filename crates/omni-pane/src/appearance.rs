use gpui::{App, Window};
use gpui_component::{Theme, ThemeConfig, ThemeMode};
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
        border: 0x292e42,
        accent: 0x7aa2f7,
        accent_fg: 0x1a1b26,
        selection: 0x283457,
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
        border: 0x313244,
        accent: 0x89b4fa,
        accent_fg: 0x1e1e2e,
        selection: 0x313244,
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
    let json = serde_json::json!({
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
            "selection.background": hex(p.selection),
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
