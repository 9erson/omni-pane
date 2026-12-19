//! Read-only Markdown reading view: renders `omni_core::markdown`'s Block
//! model styled from the active theme. No watch loop of its own — live
//! re-render arrives later over the shared FileWatch seam (#19). Raw HTML
//! and image syntax contribute nothing; the model already dropped them.

use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    FocusHandle, Focusable, FontWeight, IntoElement, ParentElement, Render, Styled, Window, div,
    prelude::*, px,
};
use gpui_component::ActiveTheme;

use super::*;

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

pub struct MarkdownView {
    path: PathBuf,
    focus: FocusHandle,
    doc: Arc<omni_core::markdown::Document>,
    file_size: u64,
}

impl MarkdownView {
    pub fn new(path: PathBuf, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (doc, file_size) = match std::fs::metadata(&path) {
            Ok(meta) => match omni_core::read_text(&path) {
                Ok(text) => (Arc::new(omni_core::markdown::parse(&text)), meta.len()),
                Err(error) => {
                    // Unrenderable as text: the workspace routed here only
                    // after the paged-viewer gate, so surface the error.
                    eprintln!(
                        "Markdown preview could not read {}: {error}",
                        path.display()
                    );
                    (
                        Arc::new(omni_core::markdown::Document::default()),
                        meta.len(),
                    )
                }
            },
            Err(_) => (Arc::new(omni_core::markdown::Document::default()), 0),
        };
        Self {
            path,
            focus: cx.focus_handle(),
            doc,
            file_size,
        }
    }

    pub fn resource(&self) -> Resource {
        Resource::Media {
            path: self.path.clone(),
            state: MediaState::Markdown {},
        }
    }

    pub fn set_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.path != path {
            self.path = path;
            self.reload(window, cx);
        }
    }

    fn reload(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
        let (doc, file_size) = match std::fs::metadata(&self.path) {
            Ok(meta) => match omni_core::read_text(&self.path) {
                Ok(text) => (Arc::new(omni_core::markdown::parse(&text)), meta.len()),
                Err(_) => (self.doc.clone(), meta.len()),
            },
            Err(_) => (self.doc.clone(), self.file_size),
        };
        self.doc = doc;
        self.file_size = file_size;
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

    fn render_run(run: &omni_core::markdown::Run, cx: &gpui::App) -> gpui::AnyElement {
        let foreground = cx.theme().foreground;
        match run {
            omni_core::markdown::Run::Text(text) => div()
                .text_color(foreground)
                .child(text.clone())
                .into_any_element(),
            omni_core::markdown::Run::Bold(text) => div()
                .font_weight(FontWeight::BOLD)
                .text_color(foreground)
                .child(text.clone())
                .into_any_element(),
            omni_core::markdown::Run::Italic(text) => div()
                .italic()
                .text_color(foreground)
                .child(text.clone())
                .into_any_element(),
            omni_core::markdown::Run::Strikethrough(text) => div()
                .line_through()
                .text_color(cx.theme().muted_foreground)
                .child(text.clone())
                .into_any_element(),
            omni_core::markdown::Run::Code(text) => div()
                .font_family("Menlo")
                .px_1()
                .rounded_sm()
                .bg(cx.theme().secondary)
                .text_color(cx.theme().accent)
                .child(text.clone())
                .into_any_element(),
        }
    }

    fn render_block(block: &omni_core::markdown::Block, cx: &gpui::App) -> gpui::AnyElement {
        match block {
            omni_core::markdown::Block::Heading { level, runs } => div()
                .flex()
                .flex_row()
                .flex_wrap()
                .text_size(px(heading_size(*level)))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(cx.theme().foreground)
                .children(runs.iter().map(|run| Self::render_run(run, cx)))
                .into_any_element(),
            omni_core::markdown::Block::Paragraph { runs } => div()
                .flex()
                .flex_row()
                .flex_wrap()
                .text_size(px(13.))
                .text_color(cx.theme().foreground)
                .children(runs.iter().map(|run| Self::render_run(run, cx)))
                .into_any_element(),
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
        div()
            .id("markdown-view")
            .size_full()
            .bg(cx.theme().background)
            .overflow_y_scroll()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .p_4()
                    .children(doc.blocks.iter().map(|block| Self::render_block(block, cx))),
            )
    }
}
