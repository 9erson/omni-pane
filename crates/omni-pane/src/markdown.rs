//! Read-only Markdown reading view: renders `omni_core::markdown`'s Block
//! model styled from the active theme using native GPUI `StyledText` and
//! `InteractiveText` (matching the Word viewer). Linked views reuse the
//! editor watcher; disk viewers use the shared FileWatch seam. Raw HTML
//! and remote image syntax contribute nothing; the model already dropped them.
//! Link activation opens an in-app browser tab through the shared open-url
//! seam the Word viewer uses; Wry isolation is unchanged.

use crate::surface_a11y::OnPress as _;
use crate::tab_capabilities::{Activity, TabCapabilities, TabEdits, ViewerVerbs};
use gpui::Role;
use omni_core::tab_footer::{TabFooterInfo, TabSummary};
use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    App, Context, FocusHandle, Focusable, FontStyle, FontWeight, Hsla, IntoElement, MouseButton,
    ParentElement, StrikethroughStyle, Styled, UnderlineStyle, Window, div, prelude::*, px,
    relative,
};
use gpui_component::ActiveTheme;

// Targeted imports (replacing the crate-root glob).
use super::{MediaState, Resource};

/// Heading font sizes, scaling down by level; base body prose is 13.5 px.
fn heading_size(level: u8) -> f32 {
    match level {
        1 => 26.0,
        2 => 21.0,
        3 => 17.0,
        4 => 15.0,
        5 => 14.0,
        _ => 13.0,
    }
}

/// Comfortable reading measure matching standard documentation layouts.
const READING_MAX_WIDTH: f32 = 760.0;
const BODY_FONT_SIZE: f32 = 13.5;
const BODY_LINE_HEIGHT: f32 = 1.55;
const HEADING_LINE_HEIGHT: f32 = 1.25;

/// Bullet markers cycling per nesting level.
const BULLETS: [&str; 3] = ["•", "◦", "▪"];

/// Code blocks keep their layout with non-breaking spaces; the text system
/// would collapse plain leading runs otherwise.
fn code_line(line: &str) -> String {
    line.replace(' ', "\u{00A0}")
}

/// Pure theme input for resolving legible Markdown preview colors.
#[derive(Clone, Copy, Debug)]
struct PaletteInput {
    background: Hsla,
    foreground: Hsla,
    muted_foreground: Hsla,
    secondary: Hsla,
    secondary_foreground: Hsla,
    border: Hsla,
    link: Hsla,
    table_head: Hsla,
    table_even: Hsla,
}

/// Resolved Markdown preview colors guaranteeing readable inline code and
/// distinct chrome across both Light and Dark themes.
#[derive(Clone, Copy, Debug, PartialEq)]
struct MarkdownPalette {
    foreground: Hsla,
    muted_foreground: Hsla,
    code_bg: Hsla,
    code_fg: Hsla,
    code_border: Hsla,
    quote_border: Hsla,
    checkbox_fg: Hsla,
    border: Hsla,
    table_header_bg: Hsla,
    table_even_bg: Hsla,
    link: Hsla,
}

fn hsla_to_rgb(c: Hsla) -> (f32, f32, f32) {
    let h = (c.h.rem_euclid(1.0)) * 6.0;
    let s = c.s.clamp(0.0, 1.0);
    let l = c.l.clamp(0.0, 1.0);
    let chroma = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = chroma * (1.0 - (h.rem_euclid(2.0) - 1.0).abs());
    let m = l - chroma * 0.5;
    let (r, g, b) = match h as u32 {
        0 => (chroma, x, 0.0),
        1 => (x, chroma, 0.0),
        2 => (0.0, chroma, x),
        3 => (0.0, x, chroma),
        4 => (x, 0.0, chroma),
        _ => (chroma, 0.0, x),
    };
    (r + m, g + m, b + m)
}

fn relative_luminance(c: Hsla) -> f32 {
    let lin = |ch: f32| {
        if ch <= 0.03928 {
            ch / 12.92
        } else {
            ((ch + 0.055) / 1.055).powf(2.4)
        }
    };
    let (r, g, b) = hsla_to_rgb(c);
    0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
}

pub(crate) fn contrast_ratio(a: Hsla, b: Hsla) -> f32 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

fn resolve_palette(input: PaletteInput) -> MarkdownPalette {
    // Inline code previously paired `secondary` bg with `accent` text, which
    // are identical (#f5f5f5 Light / #262626 Dark) in default themes. Always
    // pick a foreground with strong contrast against the code surface.
    let code_bg = input.secondary;
    let code_fg = if contrast_ratio(input.secondary_foreground, code_bg) >= 4.5 {
        input.secondary_foreground
    } else {
        input.foreground
    };
    let link = if contrast_ratio(input.link, input.background) >= 4.5 {
        input.link
    } else {
        input.foreground
    };
    // Keep blockquote border visibly distinct from the background.
    let quote_border = if contrast_ratio(input.muted_foreground, input.background) >= 3.0 {
        input.muted_foreground.alpha(0.5)
    } else {
        input.border
    };
    let checkbox_fg = if contrast_ratio(input.background, link) >= 4.5 {
        input.background
    } else {
        input.foreground
    };
    MarkdownPalette {
        foreground: input.foreground,
        muted_foreground: input.muted_foreground,
        code_bg,
        code_fg,
        code_border: input.border,
        quote_border,
        checkbox_fg,
        border: input.border,
        table_header_bg: input.table_head,
        table_even_bg: input.table_even,
        link,
    }
}

fn theme_palette(theme: &gpui_component::Theme) -> MarkdownPalette {
    resolve_palette(PaletteInput {
        background: theme.background,
        foreground: theme.foreground,
        muted_foreground: theme.muted_foreground,
        secondary: theme.secondary,
        secondary_foreground: theme.secondary_foreground,
        border: theme.border,
        link: theme.link,
        table_head: theme.table_head,
        table_even: theme.table_even,
    })
}

fn render_checkbox(size: f32, done: bool, palette: MarkdownPalette) -> gpui::Div {
    div()
        .w(px(size))
        .h(px(size))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded_sm()
        .border_1()
        .border_color(if done {
            palette.link
        } else {
            palette.muted_foreground
        })
        .text_size(px(size - 4.0))
        .when(done, |el| {
            el.bg(palette.link)
                .text_color(palette.checkbox_fg)
                .child("✓")
        })
}

/// Initial block window for large standalone Markdown previews; users can
/// expand to the full document with one click without paying upfront layout
/// cost for thousands of off-screen blocks.
const INITIAL_BLOCK_WINDOW: usize = 200;

/// Precomputed per-document code lines so render frames reuse `SharedString`
/// handles instead of re-allocating NBSP-expanded strings on every repaint.
#[derive(Default)]
struct CodeLineCache {
    blocks: Vec<Vec<gpui::SharedString>>,
}

impl CodeLineCache {
    fn from_doc(doc: &omni_core::markdown::Document) -> Self {
        let mut blocks = Vec::new();
        Self::collect_blocks(&doc.blocks, &mut blocks);
        Self { blocks }
    }

    fn collect_blocks(
        items: &[omni_core::markdown::Block],
        out: &mut Vec<Vec<gpui::SharedString>>,
    ) {
        for block in items {
            match block {
                omni_core::markdown::Block::CodeBlock { text, .. } => {
                    let lines = text
                        .trim_end_matches('\n')
                        .split('\n')
                        .map(|line| gpui::SharedString::from(code_line(line)))
                        .collect();
                    out.push(lines);
                }
                omni_core::markdown::Block::Quote { blocks } => {
                    Self::collect_blocks(blocks, out);
                }
                omni_core::markdown::Block::List { items, .. } => {
                    for item in items {
                        Self::collect_blocks(&item.blocks, out);
                    }
                }
                _ => {}
            }
        }
    }
}

/// Optional live-preview task checkbox callback and preorder cursor.
struct RenderCtx<'a> {
    ids: usize,
    palette: MarkdownPalette,
    font_family: gpui::SharedString,
    mono_font: gpui::SharedString,
    open_url: &'a Arc<dyn Fn(&str, &mut Window, &mut App)>,
    tasks: Option<&'a [(usize, bool, String)]>,
    task_cursor: usize,
    on_toggle_task: Option<&'a Arc<dyn Fn(usize, &mut Window, &mut App)>>,
    code_cache: Option<&'a [Vec<gpui::SharedString>]>,
    code_cursor: usize,
}

impl<'a> RenderCtx<'a> {
    fn next_id(&mut self) -> usize {
        self.ids += 1;
        self.ids
    }
}

pub struct MarkdownView {
    path: PathBuf,
    focus: FocusHandle,
    doc: Arc<omni_core::markdown::Document>,
    code_cache: CodeLineCache,
    visible_blocks: usize,
    file_size: u64,
    watch: crate::file_watch::FileWatch,
    open_url: Arc<dyn Fn(&str, &mut Window, &mut App)>,
}

impl MarkdownView {
    pub fn new(
        path: PathBuf,
        open_url: Arc<dyn Fn(&str, &mut Window, &mut App)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let watch = crate::file_watch::FileWatch::for_path(path.clone());
        let mut this = Self {
            path,
            focus: cx.focus_handle(),
            doc: Arc::new(omni_core::markdown::Document::default()),
            code_cache: CodeLineCache::default(),
            visible_blocks: INITIAL_BLOCK_WINDOW,
            file_size: 0,
            watch,
            open_url,
        };
        this.reload(window, cx);
        crate::file_watch::poll_loop(
            window,
            cx,
            |this| &this.watch,
            |this| &mut this.watch,
            |this, w, cx| this.reload(w, cx),
        );
        this
    }

    pub fn resource(&self) -> Resource {
        Resource::Media {
            path: self.path.clone(),
            state: MediaState::Markdown {},
        }
    }

    /// The text Start Speaking reads (#464): the rendered block model's
    /// prose in reading order — the same parse the viewer already shows.
    /// An empty document honestly offers nothing.
    pub fn speech_text(&self) -> Option<String> {
        let text = omni_core::speech::markdown_speech_text(&self.doc);
        (!text.is_empty()).then_some(text)
    }

    pub fn set_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.path != path {
            self.watch.set_path(path.clone());
            self.path = path;
            self.visible_blocks = INITIAL_BLOCK_WINDOW;
            self.reload(window, cx);
        }
    }

    /// Re-parse the saved file in the background; the stamp arrives from
    /// the same probe and both outcomes settle the watcher (a deleted file
    /// stops re-triggering like the other viewers). A failed read keeps the
    /// last good preview.
    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.watch.bump();
        let generation = self.watch.generation();
        let path = self.path.clone();
        let work = cx.background_executor().spawn(async move {
            let stamp = crate::file_watch::Stamp::read(&path);
            let parsed = omni_core::read_text(&path).map(|text| {
                let doc = Arc::new(omni_core::markdown::parse(&text));
                let cache = CodeLineCache::from_doc(&doc);
                (doc, cache)
            });
            (parsed, stamp)
        });
        cx.spawn_in(window, async move |weak, cx| {
            let (parsed, stamp) = work.await;
            let _ = weak.update_in(cx, |this, _, cx| {
                if !this.watch.fresh(generation) {
                    return;
                }
                this.watch.observe(stamp);
                if let Ok((doc, cache)) = parsed {
                    this.doc = doc;
                    this.code_cache = cache;
                }
                this.file_size = stamp.len;
                cx.notify();
            });
        })
        .detach();
    }

    pub fn summary(&self) -> omni_core::tab_footer::TabSummary {
        omni_core::tab_footer::TabSummary::Markdown {
            blocks: self.doc.blocks.len(),
            truncated: self.doc.truncated,
            file_size: self.file_size,
        }
    }

    pub fn metadata(&self) -> Vec<(String, String)> {
        vec![
            ("Name".into(), self.path.display().to_string()),
            ("Format".into(), "Markdown".into()),
            ("Blocks".into(), self.doc.blocks.len().to_string()),
            (
                "Truncated".into(),
                if self.doc.truncated { "yes" } else { "no" }.into(),
            ),
            ("Size".into(), self.file_size.to_string()),
        ]
    }

    fn render_inline(
        runs: &[omni_core::markdown::Run],
        font_size: f32,
        line_height: f32,
        base_color: Hsla,
        bold_base: bool,
        ctx: &mut RenderCtx<'_>,
    ) -> gpui::AnyElement {
        let mut segments: Vec<gpui::AnyElement> = Vec::new();
        let mut text = String::new();
        let mut highlights: Vec<(std::ops::Range<usize>, gpui::HighlightStyle)> = Vec::new();
        let mut link_ranges: Vec<std::ops::Range<usize>> = Vec::new();
        let mut link_targets: Vec<String> = Vec::new();

        let flush = |segments: &mut Vec<gpui::AnyElement>,
                     text: &mut String,
                     highlights: &mut Vec<(std::ops::Range<usize>, gpui::HighlightStyle)>,
                     link_ranges: &mut Vec<std::ops::Range<usize>>,
                     link_targets: &mut Vec<String>,
                     ctx: &mut RenderCtx<'_>| {
            if text.is_empty() {
                return;
            }
            let text_style = gpui::TextStyle {
                color: base_color,
                font_family: ctx.font_family.clone(),
                font_size: px(font_size).into(),
                line_height: relative(line_height),
                font_weight: if bold_base {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                },
                ..Default::default()
            };
            let styled = gpui::StyledText::new(std::mem::take(text))
                .with_default_highlights(&text_style, std::mem::take(highlights));
            let ranges = std::mem::take(link_ranges);
            let targets = std::mem::take(link_targets);
            if ranges.is_empty() {
                segments.push(styled.into_any_element());
            } else {
                let id = ctx.next_id();
                let open_url = ctx.open_url.clone();
                segments.push(
                    gpui::InteractiveText::new(("md-text", id), styled)
                        .on_click(ranges, move |index, window, cx| {
                            if let Some(target) = targets.get(index) {
                                open_url(target, window, cx);
                            }
                        })
                        .into_any_element(),
                );
            }
        };

        for run in runs {
            match run {
                omni_core::markdown::Run::LocalImage(path) => {
                    flush(
                        &mut segments,
                        &mut text,
                        &mut highlights,
                        &mut link_ranges,
                        &mut link_targets,
                        ctx,
                    );
                    let id = ctx.next_id();
                    segments.push(
                        gpui::img(path.clone())
                            .id(("markdown-image", id))
                            .object_fit(gpui::ObjectFit::Contain)
                            .max_w_full()
                            .max_h(px(360.))
                            .rounded_sm()
                            .into_any_element(),
                    );
                }
                omni_core::markdown::Run::Span { text: span, style } => {
                    if span.is_empty() {
                        continue;
                    }
                    let start = text.len();
                    text.push_str(span);
                    let end = text.len();
                    let mut hl = gpui::HighlightStyle::default();
                    if style.bold || bold_base {
                        hl.font_weight = Some(FontWeight::BOLD);
                    }
                    if style.italic {
                        hl.font_style = Some(FontStyle::Italic);
                    }
                    if style.strikethrough {
                        hl.color = Some(ctx.palette.muted_foreground);
                        hl.strikethrough = Some(StrikethroughStyle {
                            thickness: px(1.),
                            color: Some(ctx.palette.muted_foreground),
                        });
                    }
                    if style.code {
                        hl.background_color = Some(ctx.palette.code_bg);
                        hl.color = Some(ctx.palette.code_fg);
                    }
                    if let Some(target) = &style.link {
                        hl.color = Some(ctx.palette.link);
                        hl.underline = Some(UnderlineStyle {
                            thickness: px(1.),
                            color: Some(ctx.palette.link),
                            wavy: false,
                        });
                        link_ranges.push(start..end);
                        link_targets.push(target.clone());
                    }
                    highlights.push((start..end, hl));
                }
            }
        }
        flush(
            &mut segments,
            &mut text,
            &mut highlights,
            &mut link_ranges,
            &mut link_targets,
            ctx,
        );

        if segments.len() == 1 {
            segments.pop().unwrap()
        } else {
            div()
                .flex()
                .flex_col()
                .gap_2()
                .w_full()
                .min_w_0()
                .children(segments)
                .into_any_element()
        }
    }

    fn render_blocks(
        blocks: &[omni_core::markdown::Block],
        depth: usize,
        ctx: &mut RenderCtx<'_>,
    ) -> Vec<gpui::AnyElement> {
        blocks
            .iter()
            .map(|block| Self::render_block(block, depth, ctx))
            .collect()
    }

    fn render_block(
        block: &omni_core::markdown::Block,
        depth: usize,
        ctx: &mut RenderCtx<'_>,
    ) -> gpui::AnyElement {
        match block {
            omni_core::markdown::Block::Heading { level, runs } => {
                let mut el = div()
                    .w_full()
                    .min_w_0()
                    .pt(if *level <= 2 { px(12.) } else { px(8.) })
                    .child(Self::render_inline(
                        runs,
                        heading_size(*level),
                        HEADING_LINE_HEIGHT,
                        ctx.palette.foreground,
                        true,
                        ctx,
                    ));
                if *level <= 2 {
                    el = el.pb(px(6.)).border_b_1().border_color(ctx.palette.border);
                }
                el.into_any_element()
            }
            omni_core::markdown::Block::Paragraph { runs } => div()
                .w_full()
                .min_w_0()
                .child(Self::render_inline(
                    runs,
                    BODY_FONT_SIZE,
                    BODY_LINE_HEIGHT,
                    ctx.palette.foreground,
                    false,
                    ctx,
                ))
                .into_any_element(),
            omni_core::markdown::Block::CodeBlock { lang, text } => {
                let id = ctx.next_id();
                let cached = ctx
                    .code_cache
                    .and_then(|blocks| blocks.get(ctx.code_cursor));
                ctx.code_cursor += 1;
                let mut card = div()
                    .w_full()
                    .min_w_0()
                    .rounded_md()
                    .border_1()
                    .border_color(ctx.palette.code_border)
                    .bg(ctx.palette.code_bg)
                    .overflow_hidden();
                if let Some(lang) = lang {
                    card = card.child(
                        div()
                            .px_3()
                            .py_1()
                            .border_b_1()
                            .border_color(ctx.palette.code_border)
                            .text_size(px(11.))
                            .text_color(ctx.palette.muted_foreground)
                            .child(lang.clone()),
                    );
                }
                let lines: Vec<gpui::AnyElement> = match cached {
                    Some(lines) => lines
                        .iter()
                        .cloned()
                        .map(|line| div().whitespace_nowrap().child(line).into_any_element())
                        .collect(),
                    None => text
                        .trim_end_matches('\n')
                        .split('\n')
                        .map(|line| {
                            div()
                                .whitespace_nowrap()
                                .child(code_line(line))
                                .into_any_element()
                        })
                        .collect(),
                };
                card.child(
                    div()
                        .id(("md-code", id))
                        .w_full()
                        .overflow_x_scroll()
                        .p_3()
                        .font_family(ctx.mono_font.clone())
                        .text_size(px(12.))
                        .line_height(relative(1.5))
                        .text_color(ctx.palette.foreground)
                        .children(lines),
                )
                .into_any_element()
            }
            omni_core::markdown::Block::Quote { blocks } => div()
                .w_full()
                .min_w_0()
                .border_l_4()
                .border_color(ctx.palette.quote_border)
                .pl_4()
                .py_1()
                .flex()
                .flex_col()
                .gap_2()
                .text_color(ctx.palette.muted_foreground)
                .children(Self::render_blocks(blocks, depth, ctx))
                .into_any_element(),
            omni_core::markdown::Block::Rule => div()
                .w_full()
                .h(px(1.))
                .my_2()
                .bg(ctx.palette.border)
                .into_any_element(),
            omni_core::markdown::Block::List { start, items } => div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1p5()
                .pl_4()
                .children(items.iter().enumerate().map(|(index, item)| {
                    let marker = match item.task {
                        Some(done) => {
                            let task = (ctx.tasks).and_then(|tasks| tasks.get(ctx.task_cursor));
                            let label = task.map(|task| task.2.clone());
                            let task_byte = task.map(|task| task.0);
                            ctx.task_cursor += 1;
                            let mut box_el = render_checkbox(14.0, done, ctx.palette)
                                .id(("md-checkbox", ctx.next_id()))
                                .mt(px(3.));
                            if let (Some(byte), Some(toggle)) = (task_byte, ctx.on_toggle_task) {
                                let toggle = toggle.clone();
                                box_el = box_el
                                    .role(Role::CheckBox)
                                    .aria_label(label.unwrap_or_default())
                                    .aria_toggled(done.into())
                                    .cursor_pointer()
                                    .on_press(move |_, w, cx| {
                                        cx.stop_propagation();
                                        toggle(byte, w, cx);
                                    });
                            }
                            box_el.into_any_element()
                        }
                        None => {
                            let text = match start {
                                Some(first) => format!("{}.", first + index as u64),
                                None => BULLETS[depth % BULLETS.len()].to_string(),
                            };
                            div()
                                .min_w(px(16.))
                                .flex_shrink_0()
                                .text_size(px(BODY_FONT_SIZE))
                                .line_height(relative(BODY_LINE_HEIGHT))
                                .text_color(ctx.palette.muted_foreground)
                                .child(text)
                                .into_any_element()
                        }
                    };
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .items_start()
                        .gap_2()
                        .child(marker)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap_1p5()
                                .children(Self::render_blocks(&item.blocks, depth + 1, ctx)),
                        )
                }))
                .into_any_element(),
            omni_core::markdown::Block::Table {
                header,
                align,
                rows,
            } => {
                let id = ctx.next_id();
                let align_of = |i: usize| {
                    align
                        .get(i)
                        .copied()
                        .unwrap_or(omni_core::markdown::Align::Left)
                };
                let render_cell = |runs: &[omni_core::markdown::Run],
                                   i: usize,
                                   header_cell: bool,
                                   ctx: &mut RenderCtx<'_>| {
                    let base = div()
                        .flex_1()
                        .min_w(px(96.))
                        .px_3()
                        .py(if header_cell { px(8.) } else { px(6.) })
                        .child(Self::render_inline(
                            runs,
                            12.5,
                            1.4,
                            ctx.palette.foreground,
                            header_cell,
                            ctx,
                        ));
                    match align_of(i) {
                        omni_core::markdown::Align::Left => base.text_left(),
                        omni_core::markdown::Align::Center => base.text_center(),
                        omni_core::markdown::Align::Right => base.text_right(),
                    }
                };
                let header_row = div()
                    .flex()
                    .flex_row()
                    .bg(ctx.palette.table_header_bg)
                    .border_b_1()
                    .border_color(ctx.palette.border)
                    .children(
                        header
                            .iter()
                            .enumerate()
                            .map(|(i, runs)| render_cell(runs, i, true, ctx)),
                    );
                let body_rows: Vec<_> = rows
                    .iter()
                    .enumerate()
                    .map(|(r, row)| {
                        div()
                            .flex()
                            .flex_row()
                            .when(r > 0, |el| el.border_t_1().border_color(ctx.palette.border))
                            .when(r % 2 == 1, |el| el.bg(ctx.palette.table_even_bg))
                            .children(
                                row.iter()
                                    .enumerate()
                                    .map(|(i, runs)| render_cell(runs, i, false, ctx)),
                            )
                    })
                    .collect();
                div()
                    .id(("md-table", id))
                    .w_full()
                    .overflow_x_scroll()
                    .child(
                        div()
                            .min_w_full()
                            .rounded_md()
                            .border_1()
                            .border_color(ctx.palette.border)
                            .flex()
                            .flex_col()
                            .child(header_row)
                            .children(body_rows),
                    )
                    .into_any_element()
            }
        }
    }
}

impl TabCapabilities for gpui::Entity<MarkdownView> {
    fn edits(&self) -> Option<&dyn TabEdits> {
        None
    }

    fn offers(&self, _: &crate::commands::Command, _: &gpui::App) -> bool {
        true
    }

    fn activity(&self, _: &gpui::App) -> Activity {
        Activity::Idle
    }

    fn is_oversized(&self) -> bool {
        false
    }

    fn summary(&self, _: Option<&std::path::Path>, cx: &gpui::App) -> TabSummary {
        self.read(cx).summary()
    }

    fn inspector_metadata(&self, cx: &gpui::App) -> Vec<(String, String)> {
        self.read(cx).metadata()
    }

    fn footer_detail(
        &self,
        _: &TabSummary,
        _: &mut TabFooterInfo,
        _: &gpui::App,
    ) -> Option<String> {
        None
    }

    fn viewer(&self) -> Option<&dyn ViewerVerbs> {
        None
    }

    fn live_resource(&self, cx: &gpui::App) -> Option<omni_core::Resource> {
        Some(self.read(cx).resource())
    }

    fn live_title(&self, _: &gpui::App) -> Option<String> {
        None
    }

    fn set_path(&self, path: std::path::PathBuf, window: &mut gpui::Window, cx: &mut gpui::App) {
        self.update(cx, |view, cx| view.set_path(path, window, cx));
    }

    fn toolbar(&self, _: &gpui::App) -> Option<crate::toolbar::ToolbarLive> {
        Some(crate::toolbar::ToolbarLive {
            editing: false,
            ..crate::toolbar::ToolbarLive::new(&crate::toolbar::text::MARKDOWN)
        })
    }

    fn focus_target(&self, cx: &gpui::App) -> Option<gpui::FocusHandle> {
        Some(gpui::Focusable::focus_handle(self, cx))
    }

    fn element(&self) -> gpui::AnyElement {
        use gpui::IntoElement as _;
        self.clone().into_any_element()
    }
}

impl Focusable for MarkdownView {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for MarkdownView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let doc = self.doc.clone();
        let theme = cx.theme();
        let mut ctx = RenderCtx {
            ids: 0,
            palette: theme_palette(theme),
            font_family: theme.font_family.clone(),
            mono_font: theme.mono_font_family.clone(),
            open_url: &self.open_url,
            tasks: None,
            task_cursor: 0,
            on_toggle_task: None,
            code_cache: Some(&self.code_cache.blocks),
            code_cursor: 0,
        };
        let total = doc.blocks.len();
        let shown = total.min(self.visible_blocks);
        let mut children = Self::render_blocks(&doc.blocks[..shown], 0, &mut ctx);
        if shown < total {
            let remaining = total - shown;
            let border = cx.theme().border;
            let bg = cx.theme().secondary;
            let hover_bg = cx.theme().muted;
            let fg = cx.theme().foreground;
            children.push(
                div()
                    .id("md-show-more")
                    .role(Role::Button)
                    .aria_label(format!("Show remaining {remaining} blocks"))
                    .cursor_pointer()
                    .px_3()
                    .py_2()
                    .mt_2()
                    .rounded_md()
                    .border_1()
                    .border_color(border)
                    .bg(bg)
                    .text_size(px(12.))
                    .text_color(fg)
                    .hover(move |s| s.bg(hover_bg))
                    .on_press(cx.listener(|this, _, _, cx| {
                        this.visible_blocks = this.doc.blocks.len();
                        cx.notify();
                    }))
                    .child(gpui::text!(format!(
                        "Showing {shown} of {total} blocks — Show remaining {remaining}"
                    )))
                    .into_any_element(),
            );
        }
        if doc.truncated {
            children.push(
                div()
                    .border_l_2()
                    .border_color(cx.theme().warning)
                    .pl_2()
                    .mt_2()
                    .text_size(px(12.))
                    .text_color(cx.theme().muted_foreground)
                    .child(gpui::text!(format!(
                        "Preview truncated at {} blocks.",
                        omni_core::markdown::BLOCK_BUDGET
                    )))
                    .into_any_element(),
            );
        }
        div()
            .id("markdown-view")
            .role(Role::Group)
            .aria_label(format!("{}, preview", crate::name(self.watch.path())))
            .track_focus(&self.focus)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, w, cx| w.focus(&this.focus, cx)),
            )
            .size_full()
            .bg(cx.theme().background)
            .overflow_y_scroll()
            .child(
                div()
                    .w_full()
                    .max_w(px(READING_MAX_WIDTH))
                    .mx_auto()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .px_6()
                    .py_5()
                    .children(children),
            )
    }
}

impl crate::Workspace {
    pub(super) fn live_markdown(
        &self,
        tab: omni_core::Id,
        preview: &crate::live_preview::Preview,
        index: &omni_core::source_preview::MarkdownIndex,
        doc: &omni_core::markdown::Document,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let mut panel = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .bg(cx.theme().background);
        let revision = preview.revision.unwrap_or_default();
        if preview.outline {
            let mut outline = div()
                .id(("md-outline-rows", tab))
                .max_h(px(180.))
                .overflow_y_scroll()
                .px_3()
                .py_2()
                .flex()
                .flex_col()
                .gap_1()
                .text_size(px(12.))
                .bg(cx.theme().muted)
                .border_b_1()
                .border_color(cx.theme().border);
            for h in &index.headings {
                let (byte, block) = (h.byte, h.block);
                let indent = f32::from(h.level.saturating_sub(1)) * 12.0;
                outline = outline.child(
                    div()
                        .id(("md-heading", byte))
                        .debug_selector(|| "md-heading-row".into())
                        // A long outline scrolls; its rows keep their height.
                        .flex_none()
                        .pl(px(indent))
                        .py_0p5()
                        .px_1()
                        .rounded_sm()
                        .truncate()
                        .cursor_pointer()
                        .text_color(cx.theme().foreground)
                        .hover({
                            let fill = crate::ui::hover_fill(cx);
                            move |s| s.bg(fill)
                        })
                        .role(Role::Link)
                        .aria_label(h.title.clone())
                        .aria_level(h.level as usize)
                        .child(h.title.clone())
                        .on_press(cx.listener(move |this, _, w, cx| {
                            if let Some(p) = this
                                .previews
                                .get(&tab)
                                .filter(|p| p.fresh() && p.revision == Some(revision))
                            {
                                p.scroll.scroll_to_top_of_item(block);
                                if this.markdown_split(tab) {
                                    this.jump_to_source(tab, revision, byte, false, w, cx);
                                }
                                cx.notify();
                            }
                        })),
                );
            }
            let palette = theme_palette(cx.theme());
            for &(byte, done, ref label) in &index.tasks {
                outline = outline.child(
                    div()
                        .id(("md-task", byte))
                        .debug_selector(|| "md-task-row".into())
                        .flex_none()
                        .py_0p5()
                        .px_1()
                        .rounded_sm()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .cursor_pointer()
                        .text_color(cx.theme().foreground)
                        .hover({
                            let fill = crate::ui::hover_fill(cx);
                            move |s| s.bg(fill)
                        })
                        .role(Role::Link)
                        .aria_label(format!("{label}, {}", if done { "done" } else { "to do" }))
                        .child(render_checkbox(12.0, done, palette))
                        .child(div().min_w_0().truncate().child(label.clone()))
                        .on_press(cx.listener(move |this, _, w, cx| {
                            this.jump_to_source(tab, revision, byte, true, w, cx)
                        })),
                );
            }
            panel = panel.child(outline);
        }
        if doc.truncated || index.truncated {
            panel = panel.child(
                div()
                    .px_3()
                    .py_1()
                    .text_size(px(12.))
                    .text_color(cx.theme().warning)
                    .child(gpui::text!("Preview or outline truncated")),
            );
        }
        let opener = crate::tab_view::browser_opener(cx.weak_entity());
        let workspace_weak = cx.weak_entity();
        let toggle_task: Arc<dyn Fn(usize, &mut Window, &mut App)> =
            Arc::new(move |byte, w, cx| {
                let _ = workspace_weak.update(cx, |this, cx| {
                    this.jump_to_source(tab, revision, byte, true, w, cx);
                });
            });
        let theme = cx.theme();
        let tasks_aligned = preview.fresh() && !doc.truncated && !index.truncated;
        let mut ctx = RenderCtx {
            ids: 0,
            palette: theme_palette(theme),
            font_family: theme.font_family.clone(),
            mono_font: theme.mono_font_family.clone(),
            open_url: &opener,
            tasks: tasks_aligned.then_some(index.tasks.as_slice()),
            task_cursor: 0,
            on_toggle_task: tasks_aligned.then_some(&toggle_task),
            code_cache: None,
            code_cursor: 0,
        };
        let blocks = MarkdownView::render_blocks(&doc.blocks, 0, &mut ctx);
        let mut headings = index.headings.iter().peekable();
        let blocks = blocks.into_iter().enumerate().map(|(i, block)| {
            let wrapper = div().w_full().min_w_0().flex_shrink_0().child(block);
            if headings.peek().is_some_and(|h| h.block == i) {
                let byte = headings.next().unwrap().byte;
                if self.markdown_split(tab) {
                    return wrapper
                        .id(("md-jump", byte))
                        .cursor_pointer()
                        .on_press(cx.listener(move |this, _, w, cx| {
                            this.jump_to_source(tab, revision, byte, false, w, cx)
                        }))
                        .into_any_element();
                }
            }
            wrapper.into_any_element()
        });
        panel
            .child(
                div()
                    .id(("md-live", tab))
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .track_scroll(&preview.scroll)
                    .child(
                        div()
                            .w_full()
                            .max_w(px(READING_MAX_WIDTH))
                            .mx_auto()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .px_6()
                            .py_5()
                            .children(blocks),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::rgb;

    fn light_default_input() -> PaletteInput {
        PaletteInput {
            background: rgb(0xffffff).into(),
            foreground: rgb(0x0a0a0a).into(),
            muted_foreground: rgb(0x737373).into(),
            secondary: rgb(0xf5f5f5).into(),
            secondary_foreground: rgb(0x171717).into(),
            border: rgb(0xe5e5e5).into(),
            link: rgb(0x0a0a0a).into(),
            table_head: rgb(0xfafafa).into(),
            table_even: rgb(0xfafafa).into(),
        }
    }

    fn dark_default_input() -> PaletteInput {
        PaletteInput {
            background: rgb(0x0a0a0a).into(),
            foreground: rgb(0xfafafa).into(),
            muted_foreground: rgb(0xa3a3a3).into(),
            secondary: rgb(0x262626).into(),
            secondary_foreground: rgb(0xf5f5f5).into(),
            border: rgb(0x262626).into(),
            link: rgb(0xfafafa).into(),
            table_head: rgb(0x171717).into(),
            table_even: rgb(0x171717).into(),
        }
    }

    #[test]
    fn inline_code_is_high_contrast_in_default_light_and_dark_themes() {
        for input in [light_default_input(), dark_default_input()] {
            let p = resolve_palette(input);
            assert_ne!(p.code_fg, p.code_bg, "inline code text must not match bg");
            assert!(
                contrast_ratio(p.code_fg, p.code_bg) >= 4.5,
                "inline code contrast ratio was {:.2}",
                contrast_ratio(p.code_fg, p.code_bg)
            );
            assert!(
                contrast_ratio(p.link, input.background) >= 4.5,
                "link contrast must stay legible"
            );
            assert!(
                contrast_ratio(p.foreground, p.code_bg) >= 4.5,
                "code block text must stay legible"
            );
            assert!(
                contrast_ratio(p.checkbox_fg, p.link) >= 4.5,
                "checked task checkmark must stay legible"
            );
        }
    }

    #[test]
    fn low_contrast_secondary_foreground_falls_back_to_primary_foreground() {
        let mut input = light_default_input();
        // Simulate a broken theme where secondary_foreground matches secondary.
        input.secondary_foreground = input.secondary;
        let p = resolve_palette(input);
        assert_eq!(p.code_fg, input.foreground);
        assert!(contrast_ratio(p.code_fg, p.code_bg) >= 4.5);
    }
}
