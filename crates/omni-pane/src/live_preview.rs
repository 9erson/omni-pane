//! Linked views are presentation state. The editor remains mounted in the
//! workspace, so saves, recovery, watcher conflicts, undo and close decisions
//! always use the same document. Never load a second copy from disk.
use crate::surface_a11y::OnPress as _;
use crate::{
    Workspace,
    commands::Command,
    html_preview::{HtmlLoad, HtmlSurface},
    tab_view::TabView,
};
use gpui::{
    AnyElement, Context, Focusable, ScrollHandle, ScrollStrategy, Subscription, Task,
    UniformListScrollHandle, Window, div, prelude::*, px,
};
use gpui_component::{ActiveTheme, input::RopeExt};
use omni_core::{
    Id, Resource,
    html::HeadingIndex,
    markdown,
    source_preview::{JsonIndex, MarkdownIndex},
    tab_footer::TabFooterInfo,
};
use std::{path::PathBuf, sync::Arc, time::Duration};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    Source,
    Preview,
    Split,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Markdown,
    Json,
    Html,
    /// MusicXML, whose pages are a view of their own: see `score_source`.
    Score,
}

pub(super) enum Model {
    Markdown(MarkdownIndex, markdown::Document),
    Json(Arc<JsonIndex>),
}

pub(super) struct Preview {
    pub(super) doc: Id,
    pub(super) mode: Mode,
    pub(super) kind: Kind,
    pub(super) requested: Option<u64>,
    pub revision: Option<u64>,
    pub model: Option<Model>,
    pub error: Option<String>,
    pending: Option<Task<()>>,
    _cursor_observer: Subscription,
    pub cursor: usize,
    pub scroll: ScrollHandle,
    pub tree_scroll: UniformListScrollHandle,
    pub outline: bool,
    pub follow: bool,
    pub records: bool,
    pub collapsed: std::collections::HashSet<usize>,
    /// HTML only: what the web view should show, and a counter that moves
    /// each time that changes.
    pub html_load: Option<HtmlLoad>,
    pub html_seq: u64,
    html_key: Option<(PathBuf, u64, bool)>,
    /// Headings of the text in `html_load`, and its buffer revision.
    pub html_headings: HeadingIndex,
    html_revision: u64,
    pub html: Option<HtmlSurface>,
}

impl Preview {
    pub(super) fn open_rendered(&mut self) {
        self.mode = if self.kind == Kind::Json {
            Mode::Split
        } else {
            Mode::Preview
        };
    }

    pub fn fresh(&self) -> bool {
        self.revision.is_some() && self.requested == self.revision && self.error.is_none()
    }

    fn track_cursor(&mut self, byte: usize, force: bool) {
        let previous = self.cursor;
        self.cursor = byte;
        if !self.follow || !self.fresh() || self.mode == Mode::Source {
            return;
        }
        match self.model.as_ref() {
            Some(Model::Markdown(index, _)) => {
                let next = index.current(byte).map_or(0, |h| h.block);
                if force || index.current(previous).map_or(0, |h| h.block) != next {
                    self.scroll.scroll_to_top_of_item(next);
                }
            }
            Some(Model::Json(index)) if !self.records => {
                let next = index.selected(byte);
                if force || index.selected(previous) != next {
                    let mut parent = index.rows[next].parent;
                    while let Some(i) = parent {
                        self.collapsed.remove(&i);
                        parent = index.rows[i].parent;
                    }
                    let row = if self.collapsed.is_empty() {
                        next
                    } else {
                        index
                            .visible_rows(&self.collapsed)
                            .partition_point(|i| *i < next)
                    };
                    self.tree_scroll.scroll_to_item(row, ScrollStrategy::Center);
                }
            }
            _ => {}
        }
    }

    /// `None` leaves the editor's own footer in place.
    pub fn footer(&self, dirty: bool) -> Option<TabFooterInfo> {
        if matches!(self.kind, Kind::Html | Kind::Score) {
            return None;
        }
        Some(self.status_footer(dirty))
    }

    fn status_footer(&self, dirty: bool) -> TabFooterInfo {
        let status = if dirty { "Draft · " } else { "" };
        if let Some(reason) = &self.error {
            return TabFooterInfo::new(
                format!("{status}{reason}"),
                if self.model.is_some() {
                    "Stale preview"
                } else {
                    ""
                },
            );
        }
        match self.model.as_ref().filter(|_| self.fresh()) {
            Some(Model::Markdown(index, _)) => TabFooterInfo::new(
                format!(
                    "{status}{}",
                    index.current(self.cursor).map_or("Markdown", |h| &h.title)
                ),
                format!("{} words · {} min", index.words, index.words.div_ceil(200)),
            ),
            Some(Model::Json(index)) => {
                let i = index.selected(self.cursor);
                TabFooterInfo::new(
                    format!(
                        "{status}Valid · {}",
                        if i == 0 {
                            "Root".into()
                        } else {
                            index.pointer(i)
                        }
                    ),
                    format!(
                        "{}{} nodes",
                        index.rows.len(),
                        if index.truncated { "+" } else { "" }
                    ),
                )
            }
            None => TabFooterInfo::new(format!("{status}Updating…"), ""),
        }
    }

    pub fn metadata(&self) -> Vec<(String, String)> {
        if matches!(self.kind, Kind::Html | Kind::Score) {
            return Vec::new();
        }
        let mut rows = vec![(
            "View".into(),
            if self.fresh() {
                "Live"
            } else if self.model.is_some() {
                "Stale"
            } else {
                "Unavailable"
            }
            .into(),
        )];
        if let Some(error) = &self.error {
            rows.push(("Error".into(), error.clone()));
        }
        if !self.fresh() {
            return rows;
        }
        match &self.model {
            Some(Model::Markdown(m, doc)) => {
                rows.extend([
                    ("Headings".into(), m.headings.len().to_string()),
                    ("Links".into(), m.links.to_string()),
                    ("Images".into(), m.images.to_string()),
                    (
                        "Tasks done".into(),
                        format!(
                            "{} / {}",
                            m.tasks.iter().filter(|t| t.1).count(),
                            m.tasks.len()
                        ),
                    ),
                ]);
                if !m.front_matter.is_empty() {
                    rows.push(("Front matter keys".into(), m.front_matter.join(", ")));
                }
                if m.truncated || doc.truncated {
                    rows.push(("Preview".into(), "Truncated".into()));
                }
            }
            Some(Model::Json(j)) => {
                let selected = j.selected(self.cursor);
                rows.extend([
                    ("Root".into(), j.rows[0].kind.into()),
                    (
                        "Pointer".into(),
                        if selected == 0 {
                            "(root)".into()
                        } else {
                            j.pointer(selected)
                        },
                    ),
                    ("Value".into(), j.rows[selected].kind.into()),
                    ("Indexed nodes".into(), j.rows.len().to_string()),
                    (
                        "Indexed depth".into(),
                        j.rows
                            .iter()
                            .map(|r| r.depth)
                            .max()
                            .unwrap_or(0)
                            .to_string(),
                    ),
                    ("Duplicate keys".into(), j.duplicates.to_string()),
                ]);
                if j.truncated {
                    rows.push(("Index".into(), "Partial counts".into()));
                }
            }
            None => {}
        }
        rows
    }
}

impl Workspace {
    pub(super) fn preview_only(&self, tab: Id) -> bool {
        self.previews
            .get(&tab)
            .is_some_and(|p| p.mode == Mode::Preview)
    }
    pub(super) fn json_split(&self, tab: Id) -> bool {
        self.previews
            .get(&tab)
            .is_some_and(|p| p.kind == Kind::Json && p.mode == Mode::Split)
    }
    pub(super) fn markdown_split(&self, tab: Id) -> bool {
        self.previews
            .get(&tab)
            .is_some_and(|p| p.kind == Kind::Markdown && p.mode == Mode::Split)
    }
    /// The tab currently renders an HTML page (Preview or Split).
    pub(super) fn html_rendered(&self, tab: Id) -> bool {
        self.previews
            .get(&tab)
            .is_some_and(|p| p.kind == Kind::Html && p.mode != Mode::Source)
    }
    /// The preview's native view, when it shows the text the editor holds now.
    pub(crate) fn current_html_page(
        &self,
        tab: Id,
        cx: &gpui::App,
    ) -> Option<objc2::rc::Retained<objc2_web_kit::WKWebView>> {
        use wry::WebViewExtMacOS as _;
        let preview = self
            .previews
            .get(&tab)
            .filter(|_| self.html_rendered(tab))?;
        let surface = preview.html.as_ref()?;
        let revision = self.buffers.get(preview.doc)?.revision();
        if surface.applied != preview.html_seq || preview.html_revision != revision {
            return None;
        }
        let page = surface.web.read(cx).raw().webview();
        Some(objc2::rc::Retained::into_super(page))
    }
    pub(super) fn html_split(&self, tab: Id) -> bool {
        self.previews
            .get(&tab)
            .is_some_and(|p| p.kind == Kind::Html && p.mode == Mode::Split)
    }

    /// State controlling the contextual Markdown toolbar's navigation controls.
    /// Only populated in Preview or Split mode.
    pub(super) fn markdown_toolbar_state(
        &self,
        tab: Id,
    ) -> omni_core::tab_toolbar::MarkdownToolbarState {
        let Some(p) = self
            .previews
            .get(&tab)
            .filter(|p| p.kind == Kind::Markdown && p.mode != Mode::Source)
        else {
            return omni_core::tab_toolbar::MarkdownToolbarState::default();
        };
        let has_outline = matches!(
            &p.model,
            Some(Model::Markdown(index, _))
                if !(index.headings.is_empty() && index.tasks.is_empty())
        );
        omni_core::tab_toolbar::MarkdownToolbarState {
            has_outline,
            outline_open: p.outline,
            split: p.mode == Mode::Split,
            follow: p.follow,
        }
    }

    pub(super) fn toggle_markdown_outline(&mut self, cx: &mut Context<Self>) {
        let tab = self.state.current();
        if let Some(p) = self
            .previews
            .get_mut(&tab)
            .filter(|p| p.kind == Kind::Markdown && p.mode != Mode::Source)
        {
            p.outline = !p.outline;
            cx.notify();
        }
    }

    pub(super) fn toggle_markdown_follow(&mut self, cx: &mut Context<Self>) {
        let tab = self.state.current();
        if let Some(p) = self
            .previews
            .get_mut(&tab)
            .filter(|p| p.kind == Kind::Markdown && p.mode == Mode::Split)
        {
            p.follow = !p.follow;
            if p.follow
                && let Some(Model::Markdown(index, _)) = &p.model
            {
                p.scroll
                    .scroll_to_top_of_item(index.current(p.cursor).map_or(0, |h| h.block));
            }
            cx.notify();
        }
    }

    pub(super) fn switch_preview(
        &mut self,
        command: Command,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab = self.state.current();
        let kind = match command {
            Command::ShowJsonTree | Command::EditJsonSource => Kind::Json,
            Command::PreviewHtml | Command::EditHtmlSource | Command::SplitHtml => Kind::Html,
            _ => Kind::Markdown,
        };
        let active = self.state.tab(tab);
        let languages = active.and_then(|t| match t.resource {
            Resource::Editor(d) => Some(self.json_gate_languages(d)),
            _ => None,
        });
        if !crate::command_registry::command_applies(
            &crate::command_registry::TabQuery {
                tab: active,
                sniffed_json_language: languages.as_ref().map(|l| l.0.as_str()),
                pathed_json_language: languages.as_ref().map(|l| l.1.as_str()),
                active_path: self.path(tab).map(|p| p.as_path()),
                ..Default::default()
            },
            &command,
        ) {
            return;
        }
        if kind == Kind::Markdown && matches!(self.views.get(&tab), Some(TabView::Markdown(_))) {
            if self.state.swap_markdown_tab(tab, false).is_none() {
                return;
            }
            self.views.remove(&tab);
            self.ensure_visible(w, cx);
            self.changed(cx);
        }
        self.refresh_previews(cx);
        let Some(preview) = self.previews.get_mut(&tab).filter(|p| p.kind == kind) else {
            return;
        };
        preview.mode = match command {
            Command::ShowJsonTree | Command::SplitMarkdown | Command::SplitHtml => Mode::Split,
            Command::PreviewMarkdown | Command::PreviewHtml => Mode::Preview,
            _ => Mode::Source,
        };
        preview.track_cursor(preview.cursor, true);
        if preview.mode == Mode::Preview {
            w.focus(&self.focus, cx);
        } else if let Some(input) = self.views.get(&tab).and_then(TabView::as_editor) {
            w.focus(&input.focus_handle(cx), cx);
        }
        cx.notify();
    }

    pub(super) fn refresh_previews(&mut self, cx: &mut Context<Self>) {
        let visible = self
            .state
            .layout()
            .panes()
            .into_iter()
            .map(|p| p.active)
            .collect::<Vec<_>>();
        for tab in visible {
            let Some(input) = self.views.get(&tab).and_then(TabView::as_editor) else {
                self.previews.remove(&tab);
                continue;
            };
            let Resource::Editor(doc) = self.state.tabs()[&tab].resource else {
                continue;
            };
            let Some(buffer) = self.buffers.get(doc) else {
                continue;
            };
            let path = self.path(tab).cloned();
            let path = path.as_ref();
            let folder = path.and_then(|p| p.parent()).map(|p| p.to_owned());
            let json = if path.is_none() {
                self.json_split(tab) || omni_core::buffers::json_content_sniffs(buffer.text())
            } else {
                self.editor_language(doc) == "json"
            };
            let kind = if json {
                Kind::Json
            } else if path
                .is_some_and(|p| omni_core::viewer::markdown_format_from_extension(p).is_some())
            {
                Kind::Markdown
            } else if path.is_some_and(|p| omni_core::viewer::is_html_path(p)) {
                Kind::Html
            } else if path.is_some_and(|path| self.is_score_document(tab, doc, path)) {
                Kind::Score
            } else {
                self.previews.remove(&tab);
                continue;
            };
            if self
                .previews
                .get(&tab)
                .is_some_and(|p| p.doc != doc || p.kind != kind)
            {
                self.previews.remove(&tab);
            }
            let dirty = self.buffers.is_dirty(doc);
            let preview = self.previews.entry(tab).or_insert_with(|| Preview {
                doc,
                kind,
                mode: Mode::Source,
                requested: None,
                revision: None,
                model: None,
                error: None,
                pending: None,
                cursor: 0,
                scroll: ScrollHandle::new(),
                tree_scroll: UniformListScrollHandle::new(),
                outline: false,
                follow: true,
                records: false,
                collapsed: Default::default(),
                html_load: None,
                html_seq: 0,
                html_key: None,
                html_headings: Default::default(),
                html_revision: 0,
                html: None,
                _cursor_observer: cx.observe(input, move |this, input, cx| {
                    if let Some(p) = this.previews.get_mut(&tab) {
                        let cursor = input.read(cx).cursor();
                        if p.cursor != cursor {
                            p.track_cursor(cursor, false);
                            cx.notify();
                        }
                    }
                }),
            });
            // HTML renders in the WebKit surface, not from a parsed model.
            if kind == Kind::Html {
                let Some(path) = path.filter(|_| preview.mode != Mode::Source) else {
                    continue;
                };
                let key = (path.clone(), buffer.revision(), dirty);
                if preview.html_key.as_ref() == Some(&key) {
                    continue;
                }
                preview.html_key = Some(key.clone());
                // Dropping the old task cancels its delay.
                preview.pending = Some(cx.spawn(async move |weak, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(150))
                        .await;
                    let _ = weak.update(cx, |this, cx| {
                        let (path, revision, dirty) = &key;
                        let Some(buffer) =
                            this.buffers.get(doc).filter(|b| b.revision() == *revision)
                        else {
                            return;
                        };
                        let load = HtmlLoad::new(path, *dirty, buffer.text());
                        let headings = HeadingIndex::new(buffer.text());
                        if let Some(p) = this
                            .previews
                            .get_mut(&tab)
                            .filter(|p| p.doc == doc && p.html_key.as_ref() == Some(&key))
                        {
                            p.html_load = load;
                            p.html_headings = headings;
                            p.html_revision = *revision;
                            p.html_seq += 1;
                            cx.notify();
                        }
                    });
                }));
                continue;
            }
            let revision = buffer.revision();
            if preview.requested == Some(revision)
                || kind == Kind::Score && preview.mode == Mode::Source
            {
                continue;
            }
            preview.requested = Some(revision);
            preview.error = None;
            preview.cursor = input.read(cx).cursor();
            if kind == Kind::Score {
                preview.pending = Some(Self::engrave_draft(tab, doc, revision, cx));
                continue;
            }
            if buffer.text().len() > omni_core::buffers::MAX_EDITABLE_BYTES {
                preview.pending = None;
                preview.error = Some("Preview exceeds 16 MiB".into());
                continue;
            }
            // Dropping the old task cancels its delay. Snapshot only after
            // typing pauses and reject obsolete completions even after undo.
            preview.pending = Some(cx.spawn(async move |weak, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(120))
                    .await;
                let Ok(Some(text)) = weak.read_with(cx, |this, _| {
                    this.buffers
                        .get(doc)
                        .filter(|b| b.revision() == revision)
                        .map(|b| b.text().to_owned())
                }) else {
                    return;
                };
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        if kind == Kind::Json {
                            JsonIndex::new(&text).map(|j| Model::Json(Arc::new(j)))
                        } else {
                            Ok(Model::Markdown(
                                MarkdownIndex::new(&text),
                                markdown::parse_local(&text, folder.as_deref()),
                            ))
                        }
                    })
                    .await;
                let _ = weak.update(cx, |this, cx| {
                    if this
                        .buffers
                        .get(doc)
                        .is_none_or(|b| b.revision() != revision)
                    {
                        return;
                    }
                    let Some(p) = this.previews.get_mut(&tab).filter(|p| {
                        p.doc == doc && p.kind == kind && p.requested == Some(revision)
                    }) else {
                        return;
                    };
                    match result {
                        Ok(model) => {
                            p.collapsed.clear();
                            p.model = Some(model);
                            p.revision = Some(revision);
                            p.track_cursor(p.cursor, true);
                        }
                        Err(reason) => p.error = Some(reason),
                    }
                    cx.notify();
                });
            }));
        }
    }

    /// `(has headings, drawer open)` for a rendered HTML tab.
    pub(super) fn html_outline_state(&self, tab: Id) -> (bool, bool) {
        self.previews
            .get(&tab)
            .filter(|p| p.kind == Kind::Html && p.mode != Mode::Source)
            .map_or((false, false), |p| {
                (!p.html_headings.headings.is_empty(), p.outline)
            })
    }

    pub(super) fn toggle_html_outline(&mut self, cx: &mut Context<Self>) {
        let tab = self.state.current();
        if let Some(p) = self
            .previews
            .get_mut(&tab)
            .filter(|p| p.kind == Kind::Html && p.mode != Mode::Source)
        {
            p.outline = !p.outline;
            cx.notify();
        }
    }

    /// Outline jump: move the editor cursor to the heading's line, and bring
    /// the same heading into view in the page. A row built from text the
    /// buffer has since left does nothing.
    pub(super) fn jump_to_html_heading(
        &mut self,
        tab: Id,
        row: usize,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((doc, revision, byte)) = self.previews.get(&tab).and_then(|p| {
            let heading = p.html_headings.headings.get(row)?;
            Some((p.doc, p.html_revision, heading.byte))
        }) else {
            return;
        };
        if self.state.current() != tab {
            self.activate(tab, w, cx);
        }
        if self
            .buffers
            .get(doc)
            .is_none_or(|b| b.revision() != revision)
        {
            return;
        }
        if let Some(input) = self.views.get(&tab).and_then(TabView::as_editor) {
            let position = input.read(cx).text().offset_to_position(byte);
            input.update(cx, |input, cx| input.set_cursor_position(position, w, cx));
        }
        if let Some(surface) = self.previews.get(&tab).and_then(|p| p.html.as_ref()) {
            surface.scroll_to_heading(row, cx);
        }
    }

    fn html_outline(&self, tab: Id, p: &Preview, cx: &mut Context<Self>) -> AnyElement {
        let mut outline = div()
            .id(("html-outline-rows", tab))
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
        for (row, heading) in p.html_headings.headings.iter().enumerate() {
            let title = if heading.title.is_empty() {
                "(untitled)".to_owned()
            } else {
                heading.title.clone()
            };
            outline = outline.child(
                div()
                    .id(("html-heading", row))
                    .flex_none()
                    .pl(px(f32::from(heading.level - 1) * 12.0))
                    .py_0p5()
                    .px_1()
                    .rounded_sm()
                    .truncate()
                    .cursor_pointer()
                    .hover(|s| s.bg(cx.theme().background))
                    .role(gpui::Role::Link)
                    .aria_label(title.clone())
                    .aria_level(heading.level as usize)
                    .child(title)
                    .on_press(cx.listener(move |this, _, w, cx| {
                        this.jump_to_html_heading(tab, row, w, cx)
                    })),
            );
        }
        if p.html_headings.truncated {
            outline = outline.child(
                div()
                    .text_color(cx.theme().warning)
                    .child(gpui::text!("Outline truncated")),
            );
        }
        outline.into_any_element()
    }

    pub(super) fn jump_to_source(
        &mut self,
        tab: Id,
        revision: u64,
        byte: usize,
        task: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(p) = self
            .previews
            .get(&tab)
            .filter(|p| p.fresh() && p.revision == Some(revision))
        else {
            return;
        };
        let doc = p.doc;
        if self.state.current() != tab {
            self.activate(tab, w, cx);
        }
        let Some(buffer) = self.buffers.get(doc).filter(|b| b.revision() == revision) else {
            return;
        };
        if task {
            if let Some(next) = omni_core::source_preview::toggle_task(buffer.text(), byte) {
                self.rewrite_editor_buffer(doc, next, w, cx);
            }
            return;
        }
        if let Some(input) = self.views.get(&tab).and_then(TabView::as_editor) {
            let position = input.read(cx).text().offset_to_position(byte);
            input.update(cx, |input, cx| input.set_cursor_position(position, w, cx));
        }
    }

    pub(super) fn with_preview(
        &self,
        tab: Id,
        source: AnyElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(p) = self.previews.get(&tab).filter(|p| p.mode != Mode::Source) else {
            return source;
        };
        let mut panel = div().size_full().flex().flex_col().overflow_hidden();
        if p.kind == Kind::Score {
            panel = panel.children(self.score_view(tab).cloned());
            return self.beside(tab, p.mode, source, panel, cx);
        }
        if p.kind == Kind::Html {
            if p.outline && !p.html_headings.headings.is_empty() {
                panel = panel.child(self.html_outline(tab, p, cx));
            }
            if let Some(error) = &p.error {
                panel = panel.child(
                    div()
                        .px_2()
                        .text_color(cx.theme().warning)
                        .child(gpui::text!(error.clone())),
                );
            } else if let Some(surface) = &p.html {
                panel = panel.child(div().flex_1().min_h_0().child(surface.web.clone()));
            }
        } else if !p.fresh() {
            let message = p.error.clone().unwrap_or_else(|| "Updating…".into());
            panel = panel.child(
                div()
                    .px_2()
                    .text_color(cx.theme().warning)
                    .child(gpui::text!(if p.model.is_some() {
                        format!("Stale preview · {message}")
                    } else {
                        message
                    })),
            );
        }
        let content = match &p.model {
            Some(Model::Markdown(index, doc)) => self.live_markdown(tab, p, index, doc, cx),
            Some(Model::Json(index)) => self.live_json(tab, p, index, cx),
            None => div().into_any_element(),
        };
        if p.kind != Kind::Html {
            panel = panel.child(content);
        }
        self.beside(tab, p.mode, source, panel, cx)
    }

    /// The rendered side alone, or in Split to the right of the source.
    fn beside(
        &self,
        tab: Id,
        mode: Mode,
        source: AnyElement,
        panel: gpui::Div,
        cx: &gpui::App,
    ) -> AnyElement {
        if mode == Mode::Preview {
            return panel
                .id(("live-preview", tab))
                .role(gpui::Role::Group)
                .aria_label(format!("{}, preview", self.title(tab, cx)))
                // The editor is hidden, so the window's own focus is here.
                .when(tab == self.state.current(), |panel| {
                    panel.track_focus(&self.focus)
                })
                .into_any_element();
        }
        div()
            .size_full()
            .flex()
            .flex_row()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_hidden()
                    .child(source),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .border_l_1()
                    .border_color(cx.theme().border)
                    .child(panel),
            )
            .into_any_element()
    }
}
