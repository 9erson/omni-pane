use alacritty_terminal::{
    term::{cell::Flags, color::Colors},
    vte::ansi::{Color, CursorShape, NamedColor, Rgb},
};
use gpui::{
    App, Bounds, ContentMask, FontStyle, FontWeight, Hsla, Pixels, Point, StrikethroughStyle,
    TextRun, UnderlineStyle, Window, fill, font, outline, point, px, rgb, size,
};
use gpui_component::{ActiveTheme, Theme};

use super::Terminal;

pub(super) fn indexed(index: usize, theme: &Theme) -> Hsla {
    let ansi = if theme.is_dark() {
        [
            0x30333a, 0xf07d82, 0x94c99b, 0xe0ba78, 0x83aff3, 0xca9de8, 0x6dc6cb, 0xced3db,
            0x838891, 0xff989e, 0xb0e8b2, 0xfada95, 0xa7ceff, 0xe9b7ff, 0x95e2e3, 0xffffff,
        ]
    } else {
        [
            0x24262a, 0xa32e36, 0x287037, 0x875c0f, 0x265ba9, 0x813d99, 0x146f79, 0xb8bbc2,
            0x6c717c, 0xcf3546, 0x218448, 0xa76d0e, 0x286cd0, 0x9a4ab8, 0x007e86, 0xe5e7eb,
        ]
    };
    match index {
        0..16 => rgb(ansi[index]).into(),
        16..232 => {
            let n = index as u32 - 16;
            let level = |n| if n == 0 { 0 } else { 55 + 40 * n };
            rgb(level(n / 36) << 16 | level(n / 6 % 6) << 8 | level(n % 6)).into()
        }
        232..256 => rgb((8 + 10 * (index as u32 - 232)) * 0x010101).into(),
        256 => theme.foreground,
        257 => theme.background,
        259..267 => Hsla::from(rgb(ansi[index - 259])).opacity(0.65),
        _ => theme.foreground,
    }
}

pub(super) fn query_color(index: usize, colors: &Colors, theme: &Theme) -> Rgb {
    if let Some(c) = colors[index] {
        return c;
    }
    let c = indexed(index, theme).to_rgb();
    let byte = |n: f32| (n * 255.).round() as u8;
    Rgb {
        r: byte(c.r),
        g: byte(c.g),
        b: byte(c.b),
    }
}

fn resolve(color: Color, colors: &Colors, theme: &Theme) -> Hsla {
    let index = match color {
        Color::Named(n) => n as usize,
        Color::Indexed(i) => i as usize,
        Color::Spec(c) => return from_rgb(c),
    };
    colors[index]
        .map(from_rgb)
        .unwrap_or_else(|| indexed(index, theme))
}

fn from_rgb(c: Rgb) -> Hsla {
    rgb(u32::from_be_bytes([0, c.r, c.g, c.b])).into()
}

struct Span {
    origin: Point<Pixels>,
    width: Pixels,
    text: String,
    flags: Flags,
    fg: Hsla,
    bg: Hsla,
}

impl Terminal {
    pub(super) fn paint(&self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        let Some(session) = &self.session else { return };
        let theme = cx.theme();
        let cell = self.cell;
        let focused = self.focus.is_focused(window) && self.exit.is_none();
        let mut spans: Vec<Span> = vec![];
        let mut cursor = None;
        let grid = session.grid.lock();
        let view = grid.renderable_content();
        let background = resolve(Color::Named(NamedColor::Background), view.colors, theme);
        let cursor_color = resolve(Color::Named(NamedColor::Cursor), view.colors, theme);
        for item in view.display_iter {
            let flags = item.flags;
            if flags.contains(Flags::WIDE_CHAR_SPACER) {
                continue;
            }
            let line = item.point.line.0 + view.display_offset as i32;
            let origin = bounds.origin
                + point(
                    cell.width * item.point.column.0 as f32,
                    cell.height * line as f32,
                );
            let width = cell.width
                * if flags.contains(Flags::WIDE_CHAR) {
                    2.
                } else {
                    1.
                };
            let mut fg = resolve(item.fg, view.colors, theme);
            let mut bg = resolve(item.bg, view.colors, theme);
            if flags.contains(Flags::INVERSE) {
                std::mem::swap(&mut fg, &mut bg);
            }
            if flags.contains(Flags::DIM) {
                fg = fg.opacity(0.65);
            }
            if view
                .selection
                .is_some_and(|selection| selection.contains(item.point))
            {
                bg = bg.blend(theme.selection);
            }
            if item.point == view.cursor.point && view.cursor.shape != CursorShape::Hidden {
                if focused && view.cursor.shape == CursorShape::Block {
                    fg = bg;
                    bg = cursor_color;
                } else {
                    cursor = Some((
                        Bounds::new(origin, size(width, cell.height)),
                        view.cursor.shape,
                    ));
                }
            }
            let ch = if flags.contains(Flags::HIDDEN) || item.c.is_control() {
                ' '
            } else {
                item.c
            };
            if ch == ' '
                && bg == background
                && !flags.intersects(Flags::ALL_UNDERLINES | Flags::STRIKEOUT)
            {
                continue;
            }
            // Only join simple glyphs. Restart at an exact column after a wide/combining cell.
            let combining = item.zerowidth().filter(|_| !flags.contains(Flags::HIDDEN));
            if ch.is_ascii()
                && combining.is_none()
                && let Some(prev) = spans.last_mut()
                && prev.origin.y == origin.y
                && (prev.origin.x + prev.width - origin.x).abs() < px(0.01)
                && prev.flags == flags
                && prev.fg == fg
                && prev.bg == bg
                && prev.text.is_ascii()
            {
                prev.width += width;
                prev.text.push(ch);
            } else {
                let mut text = ch.to_string();
                if let Some(extra) = combining {
                    text.extend(extra);
                }
                spans.push(Span {
                    origin,
                    width,
                    text,
                    flags,
                    fg,
                    bg,
                });
            }
        }
        drop(grid);

        let base = font(theme.mono_font_family.clone());
        let font_size = theme.mono_font_size;
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            window.paint_quad(fill(bounds, background));
            for span in &spans {
                if span.bg != background {
                    window.paint_quad(fill(
                        Bounds::new(span.origin, size(span.width, cell.height)),
                        span.bg,
                    ));
                }
            }
            for span in spans {
                let mut font = base.clone();
                if span.flags.contains(Flags::BOLD) {
                    font.weight = FontWeight::BOLD;
                }
                if span.flags.contains(Flags::ITALIC) {
                    font.style = FontStyle::Italic;
                }
                let run = TextRun {
                    len: span.text.len(),
                    font,
                    color: span.fg,
                    background_color: None,
                    underline: span.flags.intersects(Flags::ALL_UNDERLINES).then_some(
                        UnderlineStyle {
                            thickness: px(1.),
                            color: None,
                            wavy: span.flags.contains(Flags::UNDERCURL),
                        },
                    ),
                    strikethrough: span.flags.contains(Flags::STRIKEOUT).then_some(
                        StrikethroughStyle {
                            thickness: px(1.),
                            color: None,
                        },
                    ),
                };
                let force_width = span.text.is_ascii().then_some(cell.width);
                let line = window.text_system().shape_line(
                    span.text.into(),
                    font_size,
                    &[run],
                    force_width,
                );
                let _ = line.paint(span.origin, cell.height, window, cx);
            }
            if let Some((mut rect, shape)) = cursor {
                let quad = match shape {
                    CursorShape::Beam if focused => {
                        rect.size.width = px(2.);
                        fill(rect, cursor_color)
                    }
                    CursorShape::Underline if focused => {
                        rect.origin.y += cell.height - px(2.);
                        rect.size.height = px(2.);
                        fill(rect, cursor_color)
                    }
                    _ => outline(rect, cursor_color.opacity(0.6), Default::default()),
                };
                window.paint_quad(quad);
            }
        });
    }
}
