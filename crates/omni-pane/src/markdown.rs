//! Read-only Markdown reading view: renders `omni_core::markdown`'s Block
//! model styled from the active theme. Linked views reuse the editor
//! watcher. Legacy disk viewers use the shared FileWatch seam. Raw HTML
//! and image syntax contribute nothing; the model already dropped them.
//! Link activation opens an in-app browser tab through the same open-url
//! seam the Word viewer uses; Wry isolation is unchanged.

use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    FocusHandle, Focusable, FontWeight, IntoElement, MouseButton, ParentElement, Render, Styled,
    Window, div, prelude::*, px,
};
use gpui_component::ActiveTheme;

// Targeted imports (replacing the crate-root glob).
use super::{MediaState, Resource};
use gpui::{App, Context};

/// Heading font sizes, scaling down by level; the base interface size is
/// 13 px, so the smallest heading stays legible prose.
fn heading_size(level: u8) -> f32 {
    match level {
        1 => 22.0,
        2 => 19.0,
        3 => 17.0,
        4 => 15.0,
        5 => 14.0,
        _ => 13.0,
    }
}

/// Bullet markers cycling per nesting level.
const BULLETS: [&str; 3] = ["•", "◦", "▪"];

/// Code blocks keep their layout with non-breaking spaces; the text system
/// would collapse plain leading runs otherwise.
fn code_line(line: &str) -> String {
    line.replace(' ', "\u{00A0}")
}

pub struct MarkdownView {
    path: PathBuf,
    focus: FocusHandle,
    doc: Arc<omni_core::markdown::Document>,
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

    pub fn set_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.path != path {
            self.watch.set_path(path.clone());
            self.path = path;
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
            let doc =
                omni_core::read_text(&path).map(|text| Arc::new(omni_core::markdown::parse(&text)));
            (doc, stamp)
        });
        cx.spawn_in(window, async move |weak, cx| {
            let (doc, stamp) = work.await;
            let _ = weak.update_in(cx, |this, _, cx| {
                if !this.watch.fresh(generation) {
                    return;
                }
                this.watch.observe(stamp);
                if let Ok(doc) = doc {
                    this.doc = doc;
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

    fn render_run(
        run: &omni_core::markdown::Run,
        ids: &mut usize,
        view: &Arc<dyn Fn(&str, &mut Window, &mut App)>,
        cx: &gpui::App,
    ) -> gpui::AnyElement {
        let foreground = cx.theme().foreground;
        match run {
            omni_core::markdown::Run::LocalImage(path) => {
                *ids += 1;
                gpui::img(path.clone())
                    .id(("markdown-image", *ids))
                    .object_fit(gpui::ObjectFit::Contain)
                    .max_w_full()
                    .max_h(px(320.))
                    .into_any_element()
            }
            omni_core::markdown::Run::Span { text, style } => {
                let mut el = div().child(text.clone());
                if style.bold {
                    el = el.font_weight(FontWeight::BOLD);
                }
                if style.italic {
                    el = el.italic();
                }
                if style.strikethrough {
                    el = el.line_through().text_color(cx.theme().muted_foreground);
                } else {
                    el = el.text_color(foreground);
                }
                if style.code {
                    el = el
                        .font_family("Menlo")
                        .px_1()
                        .rounded_sm()
                        .bg(cx.theme().secondary)
                        .text_color(cx.theme().secondary_foreground);
                }
                if let Some(target) = &style.link {
                    *ids += 1;
                    let id = *ids;
                    let target = target.clone();
                    let open = view.clone();
                    return el
                        .id(("markdown-link", id))
                        .underline()
                        .text_color(cx.theme().link)
                        .on_click(move |_, w, cx| {
                            cx.stop_propagation();
                            open(&target, w, cx);
                        })
                        .into_any_element();
                }
                el.into_any_element()
            }
        }
    }

    fn render_runs(
        runs: &[omni_core::markdown::Run],
        ids: &mut usize,
        view: &Arc<dyn Fn(&str, &mut Window, &mut App)>,
        cx: &gpui::App,
    ) -> Vec<gpui::AnyElement> {
        runs.iter()
            .map(|run| Self::render_run(run, ids, view, cx))
            .collect()
    }

    pub(super) fn render_blocks(
        blocks: &[omni_core::markdown::Block],
        depth: usize,
        ids: &mut usize,
        view: &Arc<dyn Fn(&str, &mut Window, &mut App)>,
        cx: &gpui::App,
    ) -> Vec<gpui::AnyElement> {
        blocks
            .iter()
            .map(|block| Self::render_block(block, depth, ids, view, cx))
            .collect()
    }

    fn render_block(
        block: &omni_core::markdown::Block,
        depth: usize,
        ids: &mut usize,
        view: &Arc<dyn Fn(&str, &mut Window, &mut App)>,
        cx: &gpui::App,
    ) -> gpui::AnyElement {
        match block {
            omni_core::markdown::Block::Heading { level, runs } => div()
                .flex()
                .flex_row()
                .flex_wrap()
                .text_size(px(heading_size(*level)))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(cx.theme().foreground)
                .children(Self::render_runs(runs, ids, view, cx))
                .into_any_element(),
            omni_core::markdown::Block::Paragraph { runs } => div()
                .flex()
                .flex_row()
                .flex_wrap()
                .text_size(px(13.))
                .text_color(cx.theme().foreground)
                .children(Self::render_runs(runs, ids, view, cx))
                .into_any_element(),
            omni_core::markdown::Block::CodeBlock { text, .. } => div()
                .font_family("Menlo")
                .text_size(px(12.))
                .p_3()
                .rounded_md()
                .bg(cx.theme().secondary)
                .text_color(cx.theme().foreground)
                .children(
                    text.trim_end_matches('\n')
                        .split('\n')
                        .map(|line| div().child(code_line(line))),
                )
                .into_any_element(),
            omni_core::markdown::Block::Quote { blocks } => div()
                .border_l_2()
                .border_color(cx.theme().border)
                .pl_3()
                .ml_2()
                .flex()
                .flex_col()
                .gap_2()
                .text_color(cx.theme().muted_foreground)
                .children(Self::render_blocks(blocks, depth, ids, view, cx))
                .into_any_element(),
            omni_core::markdown::Block::Rule => div()
                .w_full()
                .h(px(1.))
                .my_2()
                .bg(cx.theme().border)
                .into_any_element(),
            omni_core::markdown::Block::List { start, items } => div()
                .flex()
                .flex_col()
                .gap_1()
                .pl_4()
                .children(items.iter().enumerate().map(|(index, item)| {
                    let marker = match (item.task, start) {
                        (Some(true), _) => "☑".to_string(),
                        (Some(false), _) => "☐".to_string(),
                        (None, Some(first)) => format!("{}.", first + index as u64),
                        (None, None) => BULLETS[depth % BULLETS.len()].to_string(),
                    };
                    div()
                        .flex()
                        .flex_row()
                        .gap_2()
                        .text_size(px(13.))
                        .text_color(cx.theme().foreground)
                        .child(
                            div()
                                .min_w(px(16.))
                                .text_color(cx.theme().muted_foreground)
                                .child(marker),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .children(Self::render_blocks(
                                    &item.blocks,
                                    depth + 1,
                                    ids,
                                    view,
                                    cx,
                                )),
                        )
                }))
                .into_any_element(),
            omni_core::markdown::Block::Table {
                header,
                align,
                rows,
            } => {
                let align_of = |i: usize| {
                    align
                        .get(i)
                        .copied()
                        .unwrap_or(omni_core::markdown::Align::Left)
                };
                let mut cell = |runs: &[omni_core::markdown::Run], i: usize, header_cell: bool| {
                    let base = div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .flex_1()
                        .min_w_0()
                        .px_2()
                        .text_size(px(12.))
                        .text_color(cx.theme().foreground)
                        .children(Self::render_runs(runs, ids, view, cx));
                    let base = match align_of(i) {
                        omni_core::markdown::Align::Left => base.justify_start(),
                        omni_core::markdown::Align::Center => base.justify_center(),
                        omni_core::markdown::Align::Right => base.justify_end(),
                    };
                    if header_cell {
                        base.font_weight(FontWeight::SEMIBOLD)
                    } else {
                        base
                    }
                };
                div()
                    .flex()
                    .flex_col()
                    .text_size(px(12.))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .border_b_1()
                            .border_color(cx.theme().border)
                            .pb_1()
                            .children(
                                header
                                    .iter()
                                    .enumerate()
                                    .map(|(i, runs)| cell(runs, i, true)),
                            ),
                    )
                    .children(rows.iter().map(|row| {
                        div()
                            .flex()
                            .flex_row()
                            .children(row.iter().enumerate().map(|(i, runs)| cell(runs, i, false)))
                    }))
                    .into_any_element()
            }
        }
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
        let view = self.open_url.clone();
        let mut ids = 0usize;
        let mut children = Self::render_blocks(&doc.blocks, 0, &mut ids, &view, cx);
        if doc.truncated {
            children.push(
                div()
                    .border_l_2()
                    .border_color(cx.theme().warning)
                    .pl_2()
                    .mt_2()
                    .text_size(px(12.))
                    .text_color(cx.theme().muted_foreground)
                    .child(format!(
                        "Preview truncated at {} blocks.",
                        omni_core::markdown::BLOCK_BUDGET
                    ))
                    .into_any_element(),
            );
        }
        div()
            .id("markdown-view")
            .track_focus(&self.focus)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, w, _| w.focus(&this.focus)),
            )
            .size_full()
            .bg(cx.theme().background)
            .overflow_y_scroll()
            .child(div().flex().flex_col().gap_3().p_4().children(children))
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
        let mut panel = div().flex().flex_col().flex_1().min_h_0();
        let revision = preview.revision.unwrap_or_default();
        let mut tools = div().flex().flex_wrap().px_2().gap_3().text_size(px(12.));
        if !(index.headings.is_empty() && index.tasks.is_empty()) {
            tools = tools.child(
                div()
                    .id(("md-outline", tab))
                    .cursor_pointer()
                    .text_color(cx.theme().link)
                    .child(if preview.outline {
                        "Hide outline"
                    } else {
                        "Outline & tasks"
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(p) = this.previews.get_mut(&tab) {
                            p.outline = !p.outline;
                            cx.notify();
                        }
                    })),
            );
        }
        if self.markdown_split(tab) {
            tools = tools.child(
                div()
                    .id(("md-follow", tab))
                    .cursor_pointer()
                    .text_color(cx.theme().link)
                    .child(if preview.follow {
                        "Unlink heading"
                    } else {
                        "Follow heading"
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(p) = this.previews.get_mut(&tab) {
                            p.follow = !p.follow;
                            if p.follow
                                && let Some(crate::live_preview::Model::Markdown(index, _)) =
                                    &p.model
                            {
                                p.scroll.scroll_to_top_of_item(
                                    index.current(p.cursor).map_or(0, |h| h.block),
                                );
                            }
                            cx.notify();
                        }
                    })),
            );
        }
        panel = panel.child(tools);
        if preview.outline {
            let mut outline = div()
                .id(("md-outline-rows", tab))
                .max_h(px(160.))
                .overflow_y_scroll()
                .px_2()
                .text_size(px(12.))
                .bg(cx.theme().muted);
            for h in &index.headings {
                let (byte, block) = (h.byte, h.block);
                outline = outline.child(
                    div()
                        .id(("md-heading", byte))
                        .truncate()
                        .cursor_pointer()
                        .child(h.title.clone())
                        .on_click(cx.listener(move |this, _, w, cx| {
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
            for &(byte, done, ref label) in &index.tasks {
                outline = outline.child(
                    div()
                        .id(("md-task", byte))
                        .truncate()
                        .cursor_pointer()
                        .child(format!("{} {label}", if done { "☑" } else { "☐" }))
                        .on_click(cx.listener(move |this, _, w, cx| {
                            this.jump_to_source(tab, revision, byte, true, w, cx)
                        })),
                );
            }
            panel = panel.child(outline);
        }
        if doc.truncated || index.truncated {
            panel = panel.child(
                div()
                    .px_2()
                    .text_color(cx.theme().warning)
                    .child("Preview or outline truncated"),
            );
        }
        let opener = crate::tab_view::browser_opener(cx.weak_entity());
        let blocks = MarkdownView::render_blocks(&doc.blocks, 0, &mut 0, &opener, cx);
        let mut headings = index.headings.iter().peekable();
        let blocks = blocks.into_iter().enumerate().map(|(i, block)| {
            let mut wrapper = div().flex_shrink_0().child(block);
            if headings.peek().is_some_and(|h| h.block == i) {
                let byte = headings.next().unwrap().byte;
                if self.markdown_split(tab) {
                    return wrapper
                        .id(("md-jump", byte))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, w, cx| {
                            this.jump_to_source(tab, revision, byte, false, w, cx)
                        }))
                        .into_any_element();
                }
                wrapper = wrapper.font_weight(FontWeight::SEMIBOLD);
            }
            wrapper.into_any_element()
        });
        panel
            .child(
                div()
                    .id(("md-live", tab))
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .p_4()
                    .gap_3()
                    .overflow_y_scroll()
                    .track_scroll(&preview.scroll)
                    .children(blocks),
            )
            .into_any_element()
    }
}
