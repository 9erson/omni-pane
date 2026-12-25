use crate::tab_capabilities::{Activity, TabCapabilities, TabEdits, ViewerVerbs, ZoomGesture};
use crate::{
    Workspace,
    audio::AudioView,
    browser::Browser,
    commands::Command,
    docx::DocxView,
    epub::EpubView,
    files::Files,
    font::FontView,
    json_tree::JsonTreeView,
    large_file::LargeFile,
    markdown::MarkdownView,
    model3d::ModelView,
    pdf::{CompareView, PdfView},
    score::ScoreView,
    slides::SlidesView,
    terminal::Terminal,
    video::VideoView,
    viewer::{ImageView, Stepped},
    viewer_commands::ViewerCommand,
    xlsx::SheetView,
};
use gpui::{
    AnyElement, App, AppContext, Context, Entity, FocusHandle, IntoElement, Window, div, prelude::*,
};
use gpui_component::{IconName, input::EditorState};
use omni_core::tab_footer::{TabFooterInfo, TabSummary};
use omni_core::{Id, MediaState, Resource, ZoomState};
use std::{path::PathBuf, sync::Arc};

/// Lightweight thumbnail/preview descriptor for the right-sidebar inspector.
#[derive(Clone)]
pub(super) enum InspectorPreview {
    Image {
        path: PathBuf,
        subtitle: String,
    },
    /// An already-decoded `Arc<RenderImage>` handed through by the viewer so
    /// the Inspector never re-invokes GPUI's image loader (SVG tabs, #378).
    RenderImage {
        image: Arc<gpui::RenderImage>,
        subtitle: String,
    },
    /// #524: bounded head excerpt of an active editor buffer with language
    /// badge and size/line subtitle.
    TextExcerpt {
        badge: String,
        excerpt: String,
        subtitle: String,
    },
    Card {
        icon: IconName,
        badge: String,
        subtitle: String,
    },
}

impl InspectorPreview {
    /// Build a card or thumbnail preview directly from a typed [`TabSummary`].
    pub(super) fn from_summary(
        path: Option<&std::path::Path>,
        summary: &omni_core::tab_footer::TabSummary,
    ) -> Self {
        use omni_core::tab_footer::{TabSummary, format_bytes};
        let join = |parts: Vec<String>| parts.join(" · ");
        match summary {
            TabSummary::Image {
                format,
                dimensions,
                frame_count,
                ..
            } => {
                let mut parts = Vec::new();
                if let Some((w, h)) = dimensions {
                    parts.push(format!("{w} × {h} px"));
                }
                if let Some(frames) = frame_count
                    && *frames > 1
                {
                    parts.push(format!("{frames} frames"));
                }
                let subtitle = if parts.is_empty() {
                    "Image".into()
                } else {
                    join(parts)
                };
                if let Some(p) = path
                    && !matches!(format.as_str(), "HEIC" | "HEIF" | "AVIF")
                {
                    Self::Image {
                        path: p.to_path_buf(),
                        subtitle,
                    }
                } else {
                    Self::Card {
                        icon: IconName::Frame,
                        badge: format.clone(),
                        subtitle,
                    }
                }
            }
            TabSummary::Pdf { pages, title, .. } => {
                let mut parts = Vec::new();
                if let Some(p) = pages {
                    parts.push(p.to_string());
                }
                if let Some(t) = title
                    && !t.is_empty()
                {
                    parts.push(t.clone());
                }
                Self::Card {
                    icon: IconName::File,
                    badge: "PDF".into(),
                    subtitle: join(parts),
                }
            }
            TabSummary::Sheet {
                active_sheet, rows, ..
            } => {
                let mut parts = Vec::new();
                if let Some(s) = active_sheet {
                    parts.push(s.clone());
                }
                if let Some(r) = rows {
                    parts.push(format!("{r} rows"));
                }
                Self::Card {
                    icon: IconName::File,
                    badge: "Sheet".into(),
                    subtitle: join(parts),
                }
            }
            TabSummary::Audio {
                format, duration, ..
            } => {
                let mut parts = vec![format.clone()];
                if let Some(d) = duration {
                    parts.push(d.clone());
                }
                Self::Card {
                    icon: IconName::File,
                    badge: "Audio".into(),
                    subtitle: join(parts),
                }
            }
            TabSummary::Doc {
                paragraphs,
                images,
                format,
                ..
            } => {
                let mut parts = Vec::new();
                if let Some(p) = paragraphs {
                    parts.push(format!("{p} paragraphs"));
                }
                if let Some(i) = images {
                    parts.push(format!("{i} images"));
                }
                Self::Card {
                    icon: IconName::File,
                    badge: format.into(),
                    subtitle: join(parts),
                }
            }
            TabSummary::Markdown {
                blocks, truncated, ..
            } => {
                let mut parts = vec![format!("{blocks} blocks")];
                if *truncated {
                    parts.push("Truncated".into());
                }
                Self::Card {
                    icon: IconName::File,
                    badge: "Markdown".into(),
                    subtitle: join(parts),
                }
            }
            TabSummary::JsonTree {
                file_size,
                has_size,
                ..
            } => Self::Card {
                icon: IconName::File,
                badge: "JSON Tree".into(),
                subtitle: if *has_size {
                    format_bytes(*file_size)
                } else {
                    String::new()
                },
            },
            TabSummary::LargeFile {
                file_size,
                file_type,
            } => {
                let badge = if file_type.starts_with("MP4")
                    || file_type.starts_with("MOV")
                    || file_type.starts_with("M4V")
                    || file_type.starts_with("MKV")
                    || file_type.starts_with("WebM")
                {
                    "Video"
                } else if file_type.starts_with("EPUB") {
                    "EPUB"
                } else {
                    "Large File"
                };
                Self::Card {
                    icon: IconName::Frame,
                    badge: badge.into(),
                    subtitle: join(vec![format_bytes(*file_size), file_type.clone()]),
                }
            }
            TabSummary::Font { format, family, .. } => Self::Card {
                icon: IconName::File,
                badge: format.clone().into(),
                subtitle: family.clone(),
            },
            TabSummary::Slides { format, slides, .. } => Self::Card {
                icon: IconName::File,
                badge: format.clone().into(),
                subtitle: slides.map_or_else(String::new, |n| format!("{n} slides")),
            },
            TabSummary::Score { format, title, .. } => Self::Card {
                icon: IconName::File,
                badge: format.clone().into(),
                subtitle: title.clone().unwrap_or_default(),
            },
            TabSummary::Model3d { metadata, .. } => Self::Card {
                icon: IconName::Frame,
                badge: metadata.format.into(),
                subtitle: metadata.summary(),
            },
            TabSummary::Video {
                container,
                file_size,
                ..
            } => Self::Card {
                icon: IconName::Frame,
                badge: container.clone(),
                subtitle: join(vec![format_bytes(*file_size), "Playback pending".into()]),
            },
            TabSummary::Editor { language, metrics } => Self::Card {
                icon: IconName::File,
                badge: if language.is_empty() {
                    "Text".into()
                } else {
                    language.clone()
                },
                subtitle: format!("{} lines · {} words", metrics.lines, metrics.words),
            },
            TabSummary::Directory { name, .. } => Self::Card {
                icon: IconName::Folder,
                badge: "Directory".into(),
                subtitle: name.clone(),
            },
            TabSummary::Terminal { cwd } => Self::Card {
                icon: IconName::SquareTerminal,
                badge: "Terminal".into(),
                subtitle: cwd.clone(),
            },
            TabSummary::Browser { url } => Self::Card {
                icon: IconName::Globe,
                badge: "Browser".into(),
                subtitle: url.clone(),
            },
            TabSummary::Error => Self::Card {
                icon: IconName::File,
                badge: "Error".into(),
                subtitle: "Unavailable".into(),
            },
        }
    }
}

/// A tab whose content could not be loaded; carries the message it shows.
pub(super) struct ErrorTab(pub(super) String);

impl TabCapabilities for ErrorTab {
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

    fn summary(&self, _: Option<&std::path::Path>, _: &gpui::App) -> TabSummary {
        TabSummary::Error
    }

    fn inspector_metadata(&self, _: &gpui::App) -> Vec<(String, String)> {
        Vec::new()
    }

    fn footer_detail(
        &self,
        _: &TabSummary,
        _: &mut TabFooterInfo,
        _: &gpui::App,
    ) -> Option<String> {
        Some(self.0.clone())
    }

    fn viewer(&self) -> Option<&dyn ViewerVerbs> {
        None
    }

    fn live_resource(&self, _: &gpui::App) -> Option<omni_core::Resource> {
        None
    }

    fn live_title(&self, _: &gpui::App) -> Option<String> {
        None
    }

    fn set_path(&self, _: std::path::PathBuf, _: &mut gpui::Window, _: &mut gpui::App) {}

    fn toolbar_state(
        &self,
        _: &gpui::App,
    ) -> Option<(omni_core::tab_toolbar::ToolbarViewKind, bool, bool)> {
        None
    }

    fn focus_target(&self, _: &gpui::App) -> Option<gpui::FocusHandle> {
        None
    }

    fn element(&self) -> gpui::AnyElement {
        div().p_4().child(self.0.clone()).into_any_element()
    }
}

/// Exhaustive closed enum owning every tab view kind and its construction
/// helpers. Questions about a tab delegate through [`TabView::capabilities`]
/// to the view that owns the answer.
pub(super) enum TabView {
    Large(Entity<LargeFile>),
    Image(Entity<ImageView>),
    Pdf(Entity<PdfView>),
    Sheet(Entity<SheetView>),
    Audio(Entity<AudioView>),
    Doc(Entity<DocxView>),
    Markdown(Entity<MarkdownView>),
    JsonTree(Entity<JsonTreeView>),
    Model3d(Entity<ModelView>),
    Font(Entity<FontView>),
    Slides(Entity<SlidesView>),
    Score(Entity<ScoreView>),
    Video(Entity<VideoView>),
    Epub(Entity<EpubView>),
    Compare(Entity<CompareView>),
    Editor(Entity<EditorState>),
    Directory(Entity<Files>),
    Terminal(Entity<Terminal>),
    Browser(Entity<Browser>),
    Error(ErrorTab),
}

/// The command dispatcher every viewer surface holds (context menus, HUD
/// buttons, error cards): activation-before-dispatch on the owning tab,
/// mirroring the shared pane-header menu rule — invoking anything from a
/// viewer in a background split pane acts on that viewer's own tab, never
/// on the previously-active pane's. Stale ids (tab closed mid-menu) no-op
/// the activation and leave resolution to the ordinary active-tab path.
pub(super) fn command_callback(
    weak: gpui::WeakEntity<Workspace>,
    tab: Id,
) -> Arc<dyn Fn(Command, &mut Window, &mut App)> {
    Arc::new(move |cmd, w, cx| {
        // A viewer promotes its own preview tab from inside its update, so
        // the workspace (which reads the viewer back) must run after it.
        // Promotion also never moves focus to that tab.
        if matches!(cmd, Command::PromoteTab(_)) {
            let weak = weak.clone();
            w.defer(cx, move |w, cx| {
                let _ = weak.update(cx, |this, cx| this.run(cmd, w, cx));
            });
            return;
        }
        let _ = weak.update(cx, |this, cx| {
            this.activate(tab, w, cx);
            this.run(cmd, w, cx);
        });
    })
}

pub(super) fn browser_opener(
    weak: gpui::WeakEntity<Workspace>,
) -> Arc<dyn Fn(&str, &mut Window, &mut App)> {
    Arc::new(move |url, w, cx| {
        let _ = weak.update(cx, |this, cx| {
            this.add(Resource::Browser(url.to_owned()), false, w, cx)
        });
    })
}

/// The footer a view derives from its own summary.
pub(super) fn viewer_footer(
    view: &dyn TabCapabilities,
    path: Option<&std::path::Path>,
    cx: &App,
) -> omni_core::tab_footer::TabFooterInfo {
    let summary = view.summary(path, cx);
    let mut info = TabFooterInfo::from_summary(&summary);
    if let Some(message) = view.footer_detail(&summary, &mut info, cx) {
        info.left = message.lines().next().unwrap_or("Unavailable").to_owned();
    }
    info
}

fn observe_changed<T: 'static>(view: &Entity<T>, cx: &mut Context<Workspace>) {
    cx.observe(view, |this, _, cx| this.changed(cx)).detach();
}

impl TabView {
    // --- Construction factories (shared wiring across all viewer kinds) ---

    pub(super) fn paged(
        path: PathBuf,
        tab: Id,
        w: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Self {
        let on_command = command_callback(cx.weak_entity(), tab);
        let view = cx.new(|cx| LargeFile::new(path, on_command, w, cx));
        cx.observe(&view, |_, _, cx| cx.notify()).detach();
        Self::Large(view)
    }

    pub(super) fn image(
        path: PathBuf,
        zoom: ZoomState,
        orientation: omni_core::image_view::ViewOrientation,
        page: usize,
        frame: Option<usize>,
        tab: Id,
        w: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Self {
        let on_command = command_callback(cx.weak_entity(), tab);
        let view = cx.new(|cx| {
            ImageView::new(path, zoom, page, on_command, w, cx)
                .with_orientation(orientation)
                .with_frame(frame)
                .with_tab_id(tab)
        });
        observe_changed(&view, cx);
        // A step changes which file the tab is: record it at once, so title,
        // restore and Reopen Closed Tab never lag behind the canvas.
        cx.subscribe(&view, move |this, view, _: &Stepped, cx| {
            let resource = view.read(cx).resource();
            this.state.set_tab_resource(tab, resource);
            this.changed(cx);
        })
        .detach();
        Self::Image(view)
    }

    pub(super) fn pdf(
        path: PathBuf,
        zoom: ZoomState,
        page: u32,
        tab: Id,
        w: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Self {
        // #436: external PDF links share the browser handoff with the Word
        // and Markdown viewers.
        let open_url = browser_opener(cx.weak_entity());
        let on_command = command_callback(cx.weak_entity(), tab);
        // The tab id flows into the viewer for the #438 automatic
        // preview-tab promotion on the first edit.
        let view = cx.new(|cx| PdfView::new(path, zoom, page, tab, open_url, on_command, w, cx));
        observe_changed(&view, cx);
        Self::Pdf(view)
    }

    pub(super) fn sheet(
        path: PathBuf,
        sheet: u32,
        zoom: ZoomState,
        tab: Id,
        w: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Self {
        let on_command = command_callback(cx.weak_entity(), tab);
        let view = cx.new(|cx| SheetView::new(path, sheet, zoom, on_command, w, cx));
        observe_changed(&view, cx);
        Self::Sheet(view)
    }

    pub(super) fn audio(
        path: PathBuf,
        position_ms: u64,
        speed: f32,
        tab: Id,
        w: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Self {
        let on_command = command_callback(cx.weak_entity(), tab);
        let workspace = cx.weak_entity();
        let view =
            cx.new(|cx| AudioView::new(path, position_ms, speed, on_command, workspace, w, cx));
        observe_changed(&view, cx);
        Self::Audio(view)
    }

    pub(super) fn doc(
        path: PathBuf,
        zoom: ZoomState,
        position: omni_core::viewer::DocPosition,
        tab: Id,
        w: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Self {
        let open_url = browser_opener(cx.weak_entity());
        let on_command = command_callback(cx.weak_entity(), tab);
        let view = cx.new(|cx| DocxView::new(path, zoom, position, open_url, on_command, w, cx));
        observe_changed(&view, cx);
        Self::Doc(view)
    }

    pub(super) fn json_tree(
        path: PathBuf,
        tab: Id,
        w: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Self {
        let on_command = command_callback(cx.weak_entity(), tab);
        let view = cx.new(|cx| JsonTreeView::new(path, on_command, w, cx));
        observe_changed(&view, cx);
        Self::JsonTree(view)
    }

    /// Markdown preview falls back to the read-only paged viewer when the file
    /// exceeds the editor size cap or cannot be read as UTF-8 text.
    pub(super) fn markdown(
        path: PathBuf,
        tab: Id,
        w: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Self {
        let oversized = std::fs::metadata(&path)
            .is_ok_and(|m| m.len() > omni_core::buffers::MAX_EDITABLE_BYTES as u64);
        if oversized || omni_core::read_text(&path).is_err() {
            return Self::paged(path, tab, w, cx);
        }
        let open_url = browser_opener(cx.weak_entity());
        let view = cx.new(|cx| MarkdownView::new(path, open_url, w, cx));
        Self::Markdown(view)
    }

    /// Video container tab (#407): honest playback placeholder until the
    /// native AVKit host ticket lands.
    pub(super) fn video(
        path: PathBuf,
        tab: Id,
        w: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Self {
        let on_command = command_callback(cx.weak_entity(), tab);
        let view = cx.new(|cx| VideoView::new(path, on_command, w, cx));
        observe_changed(&view, cx);
        Self::Video(view)
    }

    pub(super) fn epub(
        path: PathBuf,
        tab: Id,
        w: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Self {
        let on_command = command_callback(cx.weak_entity(), tab);
        let workspace = cx.weak_entity();
        let view = cx.new(|cx| EpubView::new(path, on_command, workspace, w, cx));
        cx.observe(&view, |_, _, cx| cx.notify()).detach();
        Self::Epub(view)
    }

    pub(super) fn media(
        path: PathBuf,
        state: MediaState,
        tab: Id,
        w: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Self {
        match state {
            MediaState::Image {
                zoom,
                view,
                page,
                frame,
            } => Self::image(path, zoom, view, page, frame, tab, w, cx),
            MediaState::Pdf {
                zoom,
                page,
                layout,
                dark_appearance,
                logical_pages,
                bookmarks,
            } => {
                let view = Self::pdf(path, zoom, page, tab, w, cx);
                if let Self::Pdf(pdf) = &view {
                    pdf.update(cx, |pdf, _| {
                        pdf.restore_reading_state(layout, dark_appearance, logical_pages, bookmarks)
                    });
                }
                view
            }
            MediaState::Sheet { sheet, zoom } => Self::sheet(path, sheet, zoom, tab, w, cx),
            MediaState::Audio { position_ms, speed } => {
                Self::audio(path, position_ms, speed, tab, w, cx)
            }
            MediaState::Doc { zoom, position } => Self::doc(path, zoom, position, tab, w, cx),
            MediaState::Markdown {} => Self::markdown(path, tab, w, cx),
            // HTML documents materialize as editors in `ensure_visible`; this
            // only covers a restored record whose path no longer reads as HTML.
            MediaState::Html {} => Self::paged(path, tab, w, cx),
            MediaState::Json {} => Self::json_tree(path, tab, w, cx),
            MediaState::Model3d { .. } => {
                let run = command_callback(cx.weak_entity(), tab);
                let view = cx.new(|cx| ModelView::new(path, state, run, w, cx));
                cx.observe(&view, |_, _, cx| cx.notify()).detach();
                Self::Model3d(view)
            }
            MediaState::Video {} => Self::video(path, tab, w, cx),
            MediaState::Epub {} => Self::epub(path, tab, w, cx),
            MediaState::Slides {} => {
                let run = command_callback(cx.weak_entity(), tab);
                let view = cx.new(|cx| SlidesView::new(path, run, w, cx));
                cx.observe(&view, |_, _, cx| cx.notify()).detach();
                Self::Slides(view)
            }
            MediaState::Score { zoom, page, layout } => {
                let run = command_callback(cx.weak_entity(), tab);
                let view = cx.new(|cx| ScoreView::new(path, zoom, page, layout, run, w, cx));
                cx.observe(&view, |_, _, cx| cx.notify()).detach();
                Self::Score(view)
            }
            MediaState::Compare { other } => {
                let run = command_callback(cx.weak_entity(), tab);
                let view = cx.new(|cx| CompareView::new(path, other, run, w, cx));
                cx.observe(&view, |_, _, cx| cx.notify()).detach();
                Self::Compare(view)
            }
            MediaState::Font {} => {
                let run = command_callback(cx.weak_entity(), tab);
                let view = cx.new(|cx| FontView::new(path, run, w, cx));
                cx.observe(&view, |_, _, cx| cx.notify()).detach();
                Self::Font(view)
            }
        }
    }

    // --- Capability queries, answered by the active view ---

    /// The one variant-to-view delegation point: every capability query goes
    /// through here, so a new kind adds a single arm.
    pub(super) fn capabilities(&self) -> &dyn TabCapabilities {
        match self {
            Self::Large(view) => view,
            Self::Image(view) => view,
            Self::Pdf(view) => view,
            Self::Sheet(view) => view,
            Self::Audio(view) => view,
            Self::Doc(view) => view,
            Self::Markdown(view) => view,
            Self::JsonTree(view) => view,
            Self::Model3d(view) => view,
            Self::Font(view) => view,
            Self::Slides(view) => view,
            Self::Score(view) => view,
            Self::Video(view) => view,
            Self::Epub(view) => view,
            Self::Compare(view) => view,
            Self::Editor(view) => view,
            Self::Directory(view) => view,
            Self::Terminal(view) => view,
            Self::Browser(view) => view,
            Self::Error(view) => view,
        }
    }

    pub(super) fn is_dirty(&self, cx: &App) -> bool {
        self.capabilities()
            .edits()
            .is_some_and(|edits| edits.is_dirty(cx))
    }

    /// Save the view's own edits; `None` when the view never owns any.
    pub(super) fn save_edits(&self, cx: &mut App) -> Option<gpui::Task<Result<(), String>>> {
        self.capabilities()
            .edits()
            .map(|edits| edits.save_edits(cx))
    }

    pub(super) fn is_busy(&self, cx: &App) -> bool {
        self.capabilities().activity(cx) == Activity::Busy
    }

    pub(super) fn is_playing(&self, cx: &App) -> bool {
        self.capabilities().activity(cx) == Activity::Playing
    }

    pub(super) fn is_large(&self) -> bool {
        self.capabilities().is_oversized()
    }

    pub(super) fn inspector_metadata(&self, cx: &App) -> Vec<(String, String)> {
        self.capabilities().inspector_metadata(cx)
    }

    pub(super) fn inspector_media(
        &self,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<crate::media_inspector::InspectorMedia> {
        self.capabilities().inspector_media(window, cx)
    }

    pub(super) fn summary(&self, path: Option<&std::path::Path>, cx: &App) -> TabSummary {
        self.capabilities().summary(path, cx)
    }

    pub(super) fn inspector_preview(
        &self,
        path: Option<&std::path::Path>,
        cx: &App,
    ) -> InspectorPreview {
        self.capabilities().inspector_preview(path, cx)
    }

    /// The active viewer's zoom verb for a trackpad gesture.
    pub(super) fn zoom_command(&self, gesture: ZoomGesture) -> Option<ViewerCommand> {
        self.capabilities().viewer()?.zoom_command(gesture)
    }

    pub(super) fn live_resource(&self, cx: &App) -> Option<Resource> {
        self.capabilities().live_resource(cx)
    }

    pub(super) fn set_path(&self, updated: PathBuf, w: &mut Window, cx: &mut App) {
        self.capabilities().set_path(updated, w, cx);
    }

    pub(super) fn focus_handle(&self, cx: &App) -> Option<FocusHandle> {
        self.capabilities().focus_target(cx)
    }

    pub(super) fn live_title(&self, cx: &App) -> Option<String> {
        self.capabilities().live_title(cx)
    }

    pub(super) fn toolbar_state(
        &self,
        cx: &App,
    ) -> Option<(omni_core::tab_toolbar::ToolbarViewKind, bool, bool)> {
        self.capabilities().toolbar_state(cx)
    }

    pub(super) fn render(&self) -> AnyElement {
        self.capabilities().element()
    }

    /// Dispatch a viewer verb to the active view; `false` when the view does
    /// not own that verb.
    pub(super) fn dispatch_viewer_command(
        &self,
        cmd: ViewerCommand,
        w: &mut Window,
        cx: &mut App,
    ) -> bool {
        self.capabilities()
            .viewer()
            .is_some_and(|viewer| viewer.dispatch(cmd, w, cx))
    }

    #[cfg(test)]
    pub(super) fn as_epub(&self) -> Option<&Entity<EpubView>> {
        match self {
            Self::Epub(view) => Some(view),
            _ => None,
        }
    }

    /// The EPUB view, for the live-selection palette gate and tests.

    /// The large-file view, for the #416 password card's archive gate.
    pub(super) fn as_large(&self) -> Option<&Entity<LargeFile>> {
        match self {
            Self::Large(view) => Some(view),
            _ => None,
        }
    }

    /// The PDF view, for #446 windowed tests.
    #[cfg(test)]
    pub(super) fn as_pdf(&self) -> Option<&Entity<PdfView>> {
        match self {
            Self::Pdf(view) => Some(view),
            _ => None,
        }
    }

    /// The spreadsheet view, for #417 windowed tests and dispatch seams.
    pub(super) fn as_doc(&self) -> Option<&Entity<DocxView>> {
        match self {
            Self::Doc(view) => Some(view),
            _ => None,
        }
    }

    pub(super) fn as_sheet(&self) -> Option<&Entity<crate::xlsx::SheetView>> {
        match self {
            Self::Sheet(view) => Some(view),
            _ => None,
        }
    }

    /// The commands the tab's context menu carries, in menu order.
    #[cfg(test)]
    pub(crate) fn menu_rows_for_test(&self, cx: &App) -> Vec<Command> {
        use crate::viewer_shell::ViewerMenuEntry;
        let entries = match self {
            Self::Pdf(view) => view.read(cx).menu_state().entries(),
            Self::Audio(view) => view.read(cx).menu_entries(),
            Self::Video(view) => view.read(cx).menu_entries(),
            Self::Sheet(view) => view.read(cx).menu_entries(),
            Self::Image(view) => view.read(cx).menu_entries(cx),
            Self::Doc(view) => view.read(cx).menu_entries(),
            Self::Epub(view) => view.read(cx).menu_entries(),
            Self::Model3d(view) => view.read(cx).menu_entries(),
            Self::Large(view) => view.read(cx).menu_entries(),
            Self::Font(view) => view.read(cx).menu_for_test(),
            Self::Slides(view) => view.read(cx).menu_for_test(),
            Self::Score(view) => view.read(cx).menu_for_test(),
            Self::Compare(view) => view.read(cx).menu_for_test(),
            _ => panic!("this tab has no viewer menu"),
        };
        entries
            .into_iter()
            .filter_map(|entry| match entry {
                ViewerMenuEntry::Row(row) => Some(row.command),
                ViewerMenuEntry::Separator => None,
            })
            .collect()
    }

    pub(super) fn tab_icon_override(&self) -> Option<IconName> {
        self.is_large().then_some(IconName::Frame)
    }

    pub(super) fn footer_info(
        &self,
        path: Option<&std::path::Path>,
        buffer: Option<&omni_core::buffers::Buffer>,
        w: &mut Window,
        cx: &mut App,
    ) -> omni_core::tab_footer::TabFooterInfo {
        use gpui::EntityInputHandler;

        if let (Self::Editor(input), Some(buffer)) = (self, buffer) {
            let (position, selected) = input.update(cx, |input, cx| {
                let selected = input
                    .selected_text_range(true, w, cx)
                    .map(|s| s.range)
                    .unwrap_or_default();
                // Bound per-frame work for Select All on a large buffer.
                let count = (selected.len() <= 65536).then(|| {
                    let text = input.text();
                    text.slice(
                        text.utf16_to_byte_idx(selected.start)
                            ..text.utf16_to_byte_idx(selected.end),
                    )
                    .chars()
                    .count()
                });
                (input.cursor_position(), count)
            });
            let mut info = TabFooterInfo::editor(
                &crate::editor::language_for_path(path),
                buffer.metrics(),
                position.line,
                position.character,
                selected,
            );
            if path.is_none() {
                info.prepend("Unsaved");
            }
            return info;
        }

        viewer_footer(self.capabilities(), path, cx)
    }

    // --- Minimal typed accessors for callers that legitimately need the entity ---

    pub(super) fn as_editor(&self) -> Option<&Entity<EditorState>> {
        match self {
            Self::Editor(input) => Some(input),
            _ => None,
        }
    }

    pub(super) fn as_directory(&self) -> Option<&Entity<Files>> {
        match self {
            Self::Directory(files) => Some(files),
            _ => None,
        }
    }

    pub(super) fn as_terminal(&self) -> Option<&Entity<Terminal>> {
        match self {
            Self::Terminal(terminal) => Some(terminal),
            _ => None,
        }
    }

    pub(super) fn as_browser(&self) -> Option<&Entity<Browser>> {
        match self {
            Self::Browser(browser) => Some(browser),
            _ => None,
        }
    }

    /// The video view, for the #408 host-policy sync: the workspace
    /// delivers tab-active/pane-visible inputs to every live video tab.
    pub(super) fn as_audio(&self) -> Option<&Entity<AudioView>> {
        match self {
            Self::Audio(view) => Some(view),
            _ => None,
        }
    }

    pub(super) fn as_video(&self) -> Option<&Entity<VideoView>> {
        match self {
            Self::Video(view) => Some(view),
            _ => None,
        }
    }

    pub(super) fn is_error(&self) -> bool {
        matches!(self, Self::Error(_))
    }

    /// The command a descriptor action resolves to for the unified runner.
    /// Each descriptor action is produced by the builder for exactly one
    /// kind, so the mapping needs no kind input.
    pub(super) fn toolbar_command(action: omni_core::tab_toolbar::ToolbarAction) -> Command {
        use crate::viewer_commands::{AudioCommand, DocCommand, SheetCommand, ViewerCommand};
        use omni_core::tab_toolbar::ToolbarAction;
        match action {
            ToolbarAction::Save => Command::Save,
            ToolbarAction::MarkdownPreview => Command::PreviewMarkdown,
            ToolbarAction::MarkdownEdit => Command::EditMarkdownSource,
            ToolbarAction::MarkdownSplit => Command::SplitMarkdown,
            ToolbarAction::MarkdownToggleOutline => Command::ToggleMarkdownOutline,
            ToolbarAction::MarkdownToggleFollow => Command::ToggleMarkdownFollow,
            ToolbarAction::JsonSource => Command::EditJsonSource,
            ToolbarAction::HtmlPreview => Command::PreviewHtml,
            ToolbarAction::HtmlEdit => Command::EditHtmlSource,
            ToolbarAction::HtmlSplit => Command::SplitHtml,
            ToolbarAction::HtmlToggleOutline => Command::ToggleHtmlOutline,
            ToolbarAction::ScorePreview => Command::PreviewScore,
            ToolbarAction::ScoreEdit => Command::EditScoreSource,
            ToolbarAction::ScoreSplit => Command::SplitScore,
            ToolbarAction::WordToggleEdit => {
                Command::Viewer(ViewerCommand::Doc(DocCommand::ToggleEdit))
            }
            ToolbarAction::WordBold => Command::Viewer(ViewerCommand::Doc(DocCommand::Bold)),
            ToolbarAction::WordItalic => Command::Viewer(ViewerCommand::Doc(DocCommand::Italic)),
            ToolbarAction::WordUnderline => {
                Command::Viewer(ViewerCommand::Doc(DocCommand::Underline))
            }
            ToolbarAction::WordStrikethrough => {
                Command::Viewer(ViewerCommand::Doc(DocCommand::Strikethrough))
            }
            ToolbarAction::WordCycleHeading => {
                Command::Viewer(ViewerCommand::Doc(DocCommand::CycleHeading))
            }
            ToolbarAction::WordToggleList => {
                Command::Viewer(ViewerCommand::Doc(DocCommand::ToggleList))
            }
            ToolbarAction::WordFind => Command::Viewer(ViewerCommand::Doc(DocCommand::OpenFind)),
            ToolbarAction::WordAddParagraph => {
                Command::Viewer(ViewerCommand::Doc(DocCommand::AddParagraph))
            }
            ToolbarAction::WordRemoveParagraph => {
                Command::Viewer(ViewerCommand::Doc(DocCommand::RemoveParagraph))
            }
            ToolbarAction::WordNextCell => {
                Command::Viewer(ViewerCommand::Doc(DocCommand::NextCell))
            }
            ToolbarAction::WordPreviousCell => {
                Command::Viewer(ViewerCommand::Doc(DocCommand::PreviousCell))
            }
            ToolbarAction::WordClearCell => {
                Command::Viewer(ViewerCommand::Doc(DocCommand::ClearCell))
            }
            ToolbarAction::SpreadsheetToggleEdit => {
                Command::Viewer(ViewerCommand::Sheet(SheetCommand::ToggleEdit))
            }
            ToolbarAction::AudioToggleEdit => {
                Command::Viewer(ViewerCommand::Audio(AudioCommand::ToggleEdit))
            }
            ToolbarAction::RunPython => Command::RunPythonScript,
            ToolbarAction::FormatJson => Command::FormatJson,
            ToolbarAction::MinifyJson => Command::MinifyJson,
            ToolbarAction::ValidateJson => Command::ValidateJson,
            ToolbarAction::OpenJsonTree => Command::ShowJsonTree,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inspector_preview_from_summary_formats_typed_variants() {
        let pdf = omni_core::tab_footer::TabSummary::Pdf {
            pages: Some(12),
            title: Some("Annual Report".into()),
            zoom_label: "100% (1:1)".into(),
            file_size: 2048,
            has_size: true,
        };
        match InspectorPreview::from_summary(None, &pdf) {
            InspectorPreview::Card {
                badge, subtitle, ..
            } => {
                assert_eq!(badge, "PDF");
                assert_eq!(subtitle, "12 · Annual Report");
            }
            InspectorPreview::Image { .. }
            | InspectorPreview::RenderImage { .. }
            | InspectorPreview::TextExcerpt { .. } => {
                panic!("expected card preview")
            }
        }

        let empty_doc = omni_core::tab_footer::TabSummary::Doc {
            paragraphs: None,
            tables: None,
            images: None,
            format: "ODT".into(),
            file_size: 0,
            has_size: false,
        };
        match InspectorPreview::from_summary(None, &empty_doc) {
            InspectorPreview::Card {
                badge, subtitle, ..
            } => {
                assert_eq!(badge, "ODT");
                assert_eq!(subtitle, "");
            }
            InspectorPreview::Image { .. }
            | InspectorPreview::RenderImage { .. }
            | InspectorPreview::TextExcerpt { .. } => {
                panic!("expected card preview")
            }
        }

        let directory = omni_core::tab_footer::TabSummary::Directory {
            path: Some("/tmp/project".into()),
            name: "project".into(),
            items: 42,
            hidden: 3,
            show_hidden: false,
            selected_count: 0,
            selected_item: None,
        };
        match InspectorPreview::from_summary(None, &directory) {
            InspectorPreview::Card {
                badge, subtitle, ..
            } => {
                assert_eq!(badge, "Directory");
                assert_eq!(subtitle, "project");
            }
            InspectorPreview::Image { .. }
            | InspectorPreview::RenderImage { .. }
            | InspectorPreview::TextExcerpt { .. } => {
                panic!("expected card preview")
            }
        }

        let video = omni_core::tab_footer::TabSummary::LargeFile {
            file_size: 2048,
            file_type: "MP4 · 1920×1080 · 1:05".into(),
        };
        match InspectorPreview::from_summary(None, &video) {
            InspectorPreview::Card {
                badge, subtitle, ..
            } => {
                assert_eq!(badge, "Video");
                assert!(subtitle.contains("MP4 · 1920×1080"));
            }
            InspectorPreview::Image { .. }
            | InspectorPreview::RenderImage { .. }
            | InspectorPreview::TextExcerpt { .. } => {
                panic!("expected card preview")
            }
        }

        let epub = omni_core::tab_footer::TabSummary::LargeFile {
            file_size: 4096,
            file_type: "EPUB · Pocket Rust · 2 chapters".into(),
        };
        match InspectorPreview::from_summary(None, &epub) {
            InspectorPreview::Card { badge, .. } => assert_eq!(badge, "EPUB"),
            InspectorPreview::Image { .. }
            | InspectorPreview::RenderImage { .. }
            | InspectorPreview::TextExcerpt { .. } => {
                panic!("expected card preview")
            }
        }
    }

    #[test]
    fn inspector_preview_includes_image_animation_frames_and_svg_errors() {
        let animated_gif = omni_core::tab_footer::TabSummary::Image {
            format: "GIF".into(),
            dimensions: Some((320, 240)),
            frame_count: Some(12),
            representation: None,
            zoom_label: "100% (1:1)".into(),
            file_size: 4096,
            has_size: true,
        };
        match InspectorPreview::from_summary(
            Some(std::path::Path::new("/tmp/anim.gif")),
            &animated_gif,
        ) {
            InspectorPreview::Image { subtitle, .. } => {
                assert_eq!(subtitle, "320 × 240 px · 12 frames");
            }
            InspectorPreview::Card { .. }
            | InspectorPreview::RenderImage { .. }
            | InspectorPreview::TextExcerpt { .. } => {
                panic!("expected image preview for GIF")
            }
        }

        let heic = omni_core::tab_footer::TabSummary::Image {
            format: "HEIC".into(),
            dimensions: Some((4032, 3024)),
            frame_count: None,
            representation: None,
            zoom_label: "50% (Fit)".into(),
            file_size: 1_500_000,
            has_size: true,
        };
        match InspectorPreview::from_summary(Some(std::path::Path::new("/tmp/photo.heic")), &heic) {
            InspectorPreview::Card {
                badge, subtitle, ..
            } => {
                assert_eq!(badge, "HEIC");
                assert_eq!(subtitle, "4032 × 3024 px");
            }
            InspectorPreview::Image { .. }
            | InspectorPreview::RenderImage { .. }
            | InspectorPreview::TextExcerpt { .. } => {
                panic!("expected card preview for HEIC")
            }
        }
    }
}
