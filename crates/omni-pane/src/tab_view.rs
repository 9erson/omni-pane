use crate::{
    Workspace, audio::AudioView, browser::Browser, commands::Command, docx::DocxView,
    epub::EpubView, files::Files, json_tree::JsonTreeView, large_file::LargeFile,
    markdown::MarkdownView, pdf::PdfView, terminal::Terminal, video::VideoView, viewer::ImageView,
    viewer_commands::ViewerCommand, xlsx::SheetView,
};
use gpui::{
    AnyElement, App, AppContext, Context, Entity, FocusHandle, Focusable, IntoElement, Window, div,
    prelude::*,
};
use gpui_component::{
    IconName,
    input::{Input, InputState},
};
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

/// Exhaustive closed enum owning every tab view kind, its construction helpers,
/// live-resource projection, metadata, rendering, rename propagation, and
/// viewer command dispatch.
pub(super) enum TabView {
    Large(Entity<LargeFile>),
    Image(Entity<ImageView>),
    Pdf(Entity<PdfView>),
    Sheet(Entity<SheetView>),
    Audio(Entity<AudioView>),
    Doc(Entity<DocxView>),
    Markdown(Entity<MarkdownView>),
    JsonTree(Entity<JsonTreeView>),
    Video(Entity<VideoView>),
    Epub(Entity<EpubView>),
    Editor(Entity<InputState>),
    Directory(Entity<Files>),
    Terminal(Entity<Terminal>),
    Browser(Entity<Browser>),
    Error(String),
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
        tab: Id,
        w: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Self {
        let on_command = command_callback(cx.weak_entity(), tab);
        let view = cx.new(|cx| ImageView::new(path, zoom, on_command, w, cx));
        observe_changed(&view, cx);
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
        tab: Id,
        w: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Self {
        let open_url = browser_opener(cx.weak_entity());
        let on_command = command_callback(cx.weak_entity(), tab);
        let view = cx.new(|cx| DocxView::new(path, zoom, open_url, on_command, w, cx));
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
            MediaState::Image { zoom } => Self::image(path, zoom, tab, w, cx),
            MediaState::Pdf { zoom, page } => Self::pdf(path, zoom, page, tab, w, cx),
            MediaState::Sheet { sheet, zoom } => Self::sheet(path, sheet, zoom, tab, w, cx),
            MediaState::Audio { position_ms, speed } => {
                Self::audio(path, position_ms, speed, tab, w, cx)
            }
            MediaState::Doc { zoom } => Self::doc(path, zoom, tab, w, cx),
            MediaState::Markdown {} => Self::markdown(path, tab, w, cx),
            MediaState::Json {} => Self::json_tree(path, tab, w, cx),
            MediaState::Video {} => Self::video(path, tab, w, cx),
            MediaState::Epub {} => Self::epub(path, tab, w, cx),
        }
    }

    // --- Exhaustive operations across all 13 variants ---

    /// Project the live view's current resource (unflushed terminal cwd,
    /// browser url, directory path, or viewer zoom/page/sheet/audio state).
    pub(super) fn live_resource(&self, cx: &App) -> Option<Resource> {
        match self {
            Self::Terminal(t) => Some(Resource::Terminal(t.read(cx).cwd())),
            Self::Browser(b) => Some(Resource::Browser(b.read(cx).url())),
            Self::Directory(f) => f.read(cx).directory().map(Resource::Directory),
            Self::Image(v) => Some(v.read(cx).resource()),
            Self::Pdf(v) => Some(v.read(cx).resource()),
            Self::Sheet(v) => Some(v.read(cx).resource()),
            Self::Audio(v) => Some(v.read(cx).resource()),
            Self::Doc(v) => Some(v.read(cx).resource()),
            Self::Markdown(v) => Some(v.read(cx).resource()),
            Self::JsonTree(v) => Some(v.read(cx).resource()),
            Self::Video(v) => Some(v.read(cx).resource()),
            Self::Epub(v) => Some(v.read(cx).resource()),
            Self::Large(_) | Self::Editor(_) | Self::Error(_) => None,
        }
    }

    /// Update the watched path after a rename inside the explorer.
    pub(super) fn set_path(&self, updated: PathBuf, w: &mut Window, cx: &mut App) {
        match self {
            Self::Image(view) => {
                let view = view.clone();
                view.update(cx, |v, cx| v.set_path(updated, w, cx));
            }
            Self::Pdf(view) => {
                let view = view.clone();
                view.update(cx, |v, cx| v.set_path(updated, w, cx));
            }
            Self::Sheet(view) => {
                let view = view.clone();
                view.update(cx, |v, cx| v.set_path(updated, w, cx));
            }
            Self::Audio(view) => {
                let view = view.clone();
                view.update(cx, |v, cx| v.set_path(updated, w, cx));
            }
            Self::Doc(view) => {
                let view = view.clone();
                view.update(cx, |v, cx| v.set_path(updated, w, cx));
            }
            Self::Markdown(view) => {
                let view = view.clone();
                view.update(cx, |v, cx| v.set_path(updated, w, cx));
            }
            Self::JsonTree(view) => {
                let view = view.clone();
                view.update(cx, |v, cx| v.set_path(updated, w, cx));
            }
            Self::Video(view) => {
                let view = view.clone();
                view.update(cx, |v, cx| v.set_path(updated, w, cx));
            }
            Self::Large(view) => {
                let view = view.clone();
                view.update(cx, |v, cx| v.set_path(updated, w, cx));
            }
            Self::Epub(view) => {
                let view = view.clone();
                view.update(cx, |v, cx| v.set_path(updated, w, cx));
            }
            Self::Directory(view) => {
                let view = view.clone();
                view.update(cx, |v, cx| v.navigate(updated, cx));
            }
            Self::Editor(_) | Self::Terminal(_) | Self::Browser(_) | Self::Error(_) => {}
        }
    }

    pub(super) fn focus_handle(&self, cx: &App) -> Option<FocusHandle> {
        match self {
            Self::Large(v) => Some(v.focus_handle(cx)),
            Self::Image(v) => Some(v.focus_handle(cx)),
            Self::Pdf(v) => Some(v.focus_handle(cx)),
            Self::Sheet(v) => Some(v.focus_handle(cx)),
            Self::Audio(v) => Some(v.focus_handle(cx)),
            Self::Doc(v) => Some(v.focus_handle(cx)),
            Self::Markdown(v) => Some(v.focus_handle(cx)),
            Self::JsonTree(v) => Some(v.focus_handle(cx)),
            Self::Video(v) => Some(v.focus_handle(cx)),
            Self::Epub(v) => Some(v.focus_handle(cx)),
            Self::Editor(v) => Some(v.focus_handle(cx)),
            Self::Directory(v) => Some(v.focus_handle(cx)),
            Self::Terminal(v) => Some(v.focus_handle(cx)),
            Self::Browser(v) => Some(v.focus_handle(cx)),
            Self::Error(_) => None,
        }
    }

    pub(super) fn live_title(&self, cx: &App) -> Option<String> {
        match self {
            Self::Terminal(t) => Some(t.read(cx).title()),
            Self::Browser(b) => Some(b.read(cx).title()),
            Self::Large(_)
            | Self::Epub(_)
            | Self::Image(_)
            | Self::Pdf(_)
            | Self::Sheet(_)
            | Self::Audio(_)
            | Self::Doc(_)
            | Self::Markdown(_)
            | Self::JsonTree(_)
            | Self::Video(_)
            | Self::Editor(_)
            | Self::Directory(_)
            | Self::Error(_) => None,
        }
    }

    pub(super) fn is_dirty(&self, cx: &App) -> bool {
        match self {
            Self::Doc(view) => view.read(cx).is_dirty(cx),
            Self::Sheet(view) => view.read(cx).is_dirty(),
            Self::Audio(view) => view.read(cx).is_dirty(),
            // #438: an edited PDF participates in every dirty path —
            // tab-strip dot, close prompts, preview replacement.
            Self::Pdf(view) => view.read(cx).is_dirty(),
            Self::Editor(_)
            | Self::Large(_)
            | Self::Epub(_)
            | Self::Image(_)
            | Self::Markdown(_)
            | Self::JsonTree(_)
            | Self::Video(_)
            | Self::Directory(_)
            | Self::Terminal(_)
            | Self::Browser(_)
            | Self::Error(_) => false,
        }
    }

    pub(super) fn save_edits(&self, cx: &mut App) -> Option<gpui::Task<Result<(), String>>> {
        match self {
            Self::Doc(view) => Some(view.update(cx, |v, cx| v.save_edits(cx))),
            Self::Sheet(view) => Some(view.update(cx, |v, cx| v.save_edits(cx))),
            Self::Audio(view) => Some(view.update(cx, |v, cx| v.save_edits(cx))),
            // #438: ⌘S and the close prompt's Save route through the same
            // atomic in-place save the palette command uses.
            Self::Pdf(view) => Some(view.update(cx, |v, cx| v.save_edits(cx))),
            Self::Editor(_)
            | Self::Large(_)
            | Self::Epub(_)
            | Self::Image(_)
            | Self::Markdown(_)
            | Self::JsonTree(_)
            | Self::Video(_)
            | Self::Directory(_)
            | Self::Terminal(_)
            | Self::Browser(_)
            | Self::Error(_) => None,
        }
    }

    pub(super) fn is_busy(&self, cx: &App) -> bool {
        match self {
            Self::Terminal(t) => t.read(cx).busy(),
            Self::Large(_)
            | Self::Epub(_)
            | Self::Image(_)
            | Self::Pdf(_)
            | Self::Sheet(_)
            | Self::Audio(_)
            | Self::Doc(_)
            | Self::Markdown(_)
            | Self::JsonTree(_)
            | Self::Video(_)
            | Self::Editor(_)
            | Self::Directory(_)
            | Self::Browser(_)
            | Self::Error(_) => false,
        }
    }

    pub(super) fn is_playing(&self, cx: &App) -> bool {
        match self {
            Self::Audio(v) => v.read(cx).is_playing(),
            // #408: the native player is the transport, so liveness is
            // queried from it directly (rate > 0), audio-viewer parity.
            Self::Video(v) => v.read(cx).is_playing(),
            Self::Large(_)
            | Self::Epub(_)
            | Self::Image(_)
            | Self::Pdf(_)
            | Self::Sheet(_)
            | Self::Doc(_)
            | Self::Markdown(_)
            | Self::JsonTree(_)
            | Self::Editor(_)
            | Self::Directory(_)
            | Self::Terminal(_)
            | Self::Browser(_)
            | Self::Error(_) => false,
        }
    }

    /// The EPUB view, for the live-selection palette gate and tests.
    pub(super) fn as_epub(&self) -> Option<&Entity<EpubView>> {
        match self {
            Self::Epub(view) => Some(view),
            _ => None,
        }
    }

    /// The spreadsheet view, for #417 windowed tests and dispatch seams.
    pub(super) fn as_sheet(&self) -> Option<&Entity<crate::xlsx::SheetView>> {
        match self {
            Self::Sheet(view) => Some(view),
            _ => None,
        }
    }

    pub(super) fn is_large(&self) -> bool {
        match self {
            Self::Large(_) => true,
            Self::Epub(_)
            | Self::Image(_)
            | Self::Pdf(_)
            | Self::Sheet(_)
            | Self::Audio(_)
            | Self::Doc(_)
            | Self::Markdown(_)
            | Self::JsonTree(_)
            | Self::Video(_)
            | Self::Editor(_)
            | Self::Directory(_)
            | Self::Terminal(_)
            | Self::Browser(_)
            | Self::Error(_) => false,
        }
    }

    pub(super) fn tab_icon_override(&self) -> Option<IconName> {
        (self.is_large() || matches!(self, Self::Epub(_))).then_some(IconName::Frame)
    }

    pub(super) fn inspector_metadata(&self, cx: &App) -> Vec<(String, String)> {
        match self {
            Self::Browser(view) => view.read(cx).metadata(),
            Self::Terminal(view) => view.read(cx).metadata(),
            Self::Image(view) => view.read(cx).metadata(),
            Self::Pdf(view) => view.read(cx).metadata(),
            Self::Sheet(view) => view.read(cx).metadata(),
            Self::Audio(view) => view.read(cx).metadata(),
            Self::Doc(view) => view.read(cx).metadata(),
            Self::Markdown(view) => view.read(cx).metadata(),
            Self::JsonTree(view) => view.read(cx).metadata(),
            Self::Video(view) => view.read(cx).metadata(),
            Self::Large(view) => view.read(cx).metadata(),
            Self::Epub(view) => view.read(cx).metadata(cx),
            Self::Editor(_) | Self::Directory(_) | Self::Error(_) => Vec::new(),
        }
    }

    pub(super) fn summary(
        &self,
        path: Option<&std::path::Path>,
        cx: &App,
    ) -> omni_core::tab_footer::TabSummary {
        use omni_core::tab_footer::{TabSummary, TextMetrics};
        match self {
            Self::Editor(input) => {
                let text = input.read(cx).value();
                TabSummary::Editor {
                    language: crate::editor::language_for_path(path).into_owned(),
                    metrics: TextMetrics::from_text(text.as_ref()),
                }
            }
            Self::Image(view) => view.read(cx).summary(),
            Self::Pdf(view) => view.read(cx).summary(),
            Self::Sheet(view) => view.read(cx).summary(),
            Self::Audio(view) => view.read(cx).summary(),
            Self::Doc(view) => view.read(cx).summary(),
            Self::Markdown(view) => view.read(cx).summary(),
            Self::JsonTree(view) => view.read(cx).summary(),
            Self::Video(view) => view.read(cx).summary(),
            Self::Large(view) => view.read(cx).summary(),
            Self::Epub(view) => view.read(cx).summary(cx),
            Self::Directory(view) => {
                let files = view.read(cx);
                let dir = files.directory();
                let name = path
                    .or(dir.as_deref())
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let (items, hidden) = files.directory_counts();
                let selected = files.selected_paths();
                let (selected_count, selected_item) = files.selection_footer(&selected);
                TabSummary::Directory {
                    path: dir.map(|p| p.display().to_string()),
                    name,
                    items,
                    hidden,
                    show_hidden: files.shows_hidden(),
                    selected_count,
                    selected_item,
                }
            }
            Self::Terminal(view) => TabSummary::Terminal {
                cwd: view.read(cx).cwd().display().to_string(),
            },
            Self::Browser(view) => TabSummary::Browser {
                url: view.read(cx).url(),
            },
            Self::Error(_) => TabSummary::Error,
        }
    }

    pub(super) fn inspector_preview(
        &self,
        path: Option<&std::path::Path>,
        cx: &App,
    ) -> InspectorPreview {
        // Image tabs own the safe-vs-unguarded preview decision: a loaded SVG
        // passes its rasterized image through, anything else falls back to the
        // path thumbnail or a Card (#378).
        if let Self::Image(view) = self {
            return view.read(cx).inspector_preview(path);
        }
        InspectorPreview::from_summary(path, &self.summary(path, cx))
    }

    pub(super) fn footer_info(
        &self,
        path: Option<&std::path::Path>,
        buffer: Option<&omni_core::buffers::Buffer>,
        w: &mut Window,
        cx: &mut App,
    ) -> omni_core::tab_footer::TabFooterInfo {
        use gpui::EntityInputHandler;
        use omni_core::tab_footer::{TabFooterInfo, TabSummary};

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

        let summary = self.summary(path, cx);
        let mut info = TabFooterInfo::from_summary(&summary);
        let error = match self {
            Self::Pdf(view) => {
                let pdf = view.read(cx);
                if let (
                    Some(page),
                    TabSummary::Pdf {
                        pages: Some(total),
                        zoom_label,
                        ..
                    },
                ) = (pdf.footer_page(), &summary)
                {
                    // #437: the page slot carries the logical label (e.g.
                    // `iv`) when the document defines /PageLabels.
                    info.left = format!("Page {page}/{total} · {zoom_label}");
                }
                pdf.footer_error()
            }
            Self::Sheet(view) => {
                let sheet = view.read(cx);
                if let Some(delimiter) = sheet.delimiter_label() {
                    info.prepend(delimiter);
                }
                if let TabSummary::Sheet {
                    rows: Some(rows), ..
                } = &summary
                    && sheet.visible_rows() != *rows as usize
                {
                    info.prepend(&format!("{} visible", sheet.visible_rows()));
                }
                if let Some(address) = sheet.selection_label() {
                    info.prepend(&address);
                }
                sheet.footer_error()
            }
            Self::Audio(view) => {
                let audio = view.read(cx);
                if let Some(range) = audio.footer_edit_range() {
                    info.left = range;
                } else if let TabSummary::Audio {
                    duration,
                    speed_label,
                    ..
                } = &summary
                {
                    let time = audio.footer_time();
                    info.left = match duration {
                        Some(total) => format!("{time} / {total} · {speed_label}"),
                        None => format!("{time} · {speed_label}"),
                    };
                }
                audio.footer_error()
            }
            Self::Large(_) | Self::Epub(_) => {
                if let TabSummary::LargeFile {
                    file_type,
                    file_size,
                } = &summary
                {
                    info.left = file_type.clone();
                    info.right = format!(
                        "Read-only · {}",
                        omni_core::tab_footer::format_bytes(*file_size)
                    );
                }
                None
            }
            Self::JsonTree(view) => {
                let tree = view.read(cx);
                if let Some(label) = tree.footer_selection(cx) {
                    info.left = if matches!(
                        summary,
                        TabSummary::JsonTree {
                            truncated: Some(true),
                            ..
                        }
                    ) {
                        format!("Truncated · {label}")
                    } else {
                        label
                    };
                }
                tree.footer_error()
            }
            Self::Doc(view) => {
                let doc = view.read(cx);
                info.prepend(if doc.is_editing() { "Edit" } else { "View" });
                doc.footer_error()
            }
            Self::Image(view) => {
                let image = view.read(cx);
                if let Some(notice) = image.footer_notice() {
                    info.prepend(notice);
                }
                image.footer_error()
            }
            Self::Terminal(view) => {
                if let Some(status) = view.read(cx).footer_status() {
                    info.prepend(status);
                }
                None
            }
            Self::Browser(_) => {
                if let Ok(url) = url::Url::parse(&info.left)
                    && let Some(host) = url.host_str()
                {
                    info.left = host.to_owned();
                }
                None
            }
            Self::Error(message) => Some(message.as_str()),
            Self::Markdown(_) | Self::Editor(_) | Self::Directory(_) | Self::Video(_) => None,
        };
        if let Some(message) = error {
            info.left = message.lines().next().unwrap_or("Unavailable").to_owned();
        }
        info
    }

    pub(super) fn render(&self) -> AnyElement {
        match self {
            Self::Editor(input) => Input::new(input)
                .h_full()
                .appearance(false)
                .bordered(false)
                .into_any_element(),
            Self::Directory(view) => view.clone().into_any_element(),
            Self::Terminal(view) => view.clone().into_any_element(),
            Self::Browser(view) => view.clone().into_any_element(),
            Self::Image(view) => view.clone().into_any_element(),
            Self::Pdf(view) => view.clone().into_any_element(),
            Self::Sheet(view) => view.clone().into_any_element(),
            Self::Audio(view) => view.clone().into_any_element(),
            Self::Doc(view) => view.clone().into_any_element(),
            Self::Markdown(view) => view.clone().into_any_element(),
            Self::JsonTree(view) => view.clone().into_any_element(),
            Self::Video(view) => view.clone().into_any_element(),
            Self::Large(view) => view.clone().into_any_element(),
            Self::Epub(view) => view.clone().into_any_element(),
            Self::Error(error) => div().p_4().child(error.clone()).into_any_element(),
        }
    }

    /// Dispatch a viewer verb directly to the owning view entity.
    pub(super) fn dispatch_viewer_command(
        &self,
        cmd: ViewerCommand,
        w: &mut Window,
        cx: &mut App,
    ) -> bool {
        match self {
            Self::Image(view) => {
                if let ViewerCommand::Image(image) = cmd {
                    let view = view.clone();
                    view.update(cx, |view, cx| view.apply_image_command(image, w, cx));
                    true
                } else {
                    false
                }
            }
            Self::Pdf(view) => {
                if let ViewerCommand::Pdf(pdf) = cmd {
                    let view = view.clone();
                    view.update(cx, |view, cx| view.apply_pdf_command(pdf, w, cx));
                    true
                } else {
                    false
                }
            }
            Self::Sheet(view) => {
                if let ViewerCommand::Sheet(sheet) = cmd {
                    let view = view.clone();
                    view.update(cx, |view, cx| view.apply_sheet_command(sheet, w, cx));
                    true
                } else {
                    false
                }
            }
            Self::Audio(view) => {
                if let ViewerCommand::Audio(audio) = cmd {
                    let view = view.clone();
                    view.update(cx, |view, cx| view.apply_audio_command(audio, w, cx));
                    true
                } else {
                    false
                }
            }
            Self::Doc(view) => {
                if let ViewerCommand::Doc(doc) = cmd {
                    let view = view.clone();
                    view.update(cx, |view, cx| view.apply_doc_command(doc, w, cx));
                    true
                } else {
                    false
                }
            }
            Self::Video(view) => {
                // #407 routing slice: accept the video verbs but dispatch is
                // an explicit no-op stub — native playback lands with the
                // host ticket.
                if let ViewerCommand::Video(video) = cmd {
                    let view = view.clone();
                    view.update(cx, |view, cx| view.apply_video_command(video, w, cx));
                    true
                } else {
                    false
                }
            }
            Self::Epub(view) => {
                if let ViewerCommand::Epub(epub) = cmd {
                    let view = view.clone();
                    view.update(cx, |view, cx| view.apply_epub_command(epub, w, cx));
                    true
                } else {
                    false
                }
            }
            Self::Large(_)
            | Self::Markdown(_)
            | Self::JsonTree(_)
            | Self::Editor(_)
            | Self::Directory(_)
            | Self::Terminal(_)
            | Self::Browser(_)
            | Self::Error(_) => false,
        }
    }

    // --- Minimal typed accessors for callers that legitimately need the entity ---

    pub(super) fn as_editor(&self) -> Option<&Entity<InputState>> {
        match self {
            Self::Editor(input) => Some(input),
            Self::Large(_)
            | Self::Epub(_)
            | Self::Image(_)
            | Self::Pdf(_)
            | Self::Sheet(_)
            | Self::Audio(_)
            | Self::Doc(_)
            | Self::Markdown(_)
            | Self::JsonTree(_)
            | Self::Video(_)
            | Self::Directory(_)
            | Self::Terminal(_)
            | Self::Browser(_)
            | Self::Error(_) => None,
        }
    }

    pub(super) fn as_directory(&self) -> Option<&Entity<Files>> {
        match self {
            Self::Directory(files) => Some(files),
            Self::Large(_)
            | Self::Epub(_)
            | Self::Image(_)
            | Self::Pdf(_)
            | Self::Sheet(_)
            | Self::Audio(_)
            | Self::Doc(_)
            | Self::Markdown(_)
            | Self::JsonTree(_)
            | Self::Video(_)
            | Self::Editor(_)
            | Self::Terminal(_)
            | Self::Browser(_)
            | Self::Error(_) => None,
        }
    }

    pub(super) fn as_terminal(&self) -> Option<&Entity<Terminal>> {
        match self {
            Self::Terminal(terminal) => Some(terminal),
            Self::Large(_)
            | Self::Epub(_)
            | Self::Image(_)
            | Self::Pdf(_)
            | Self::Sheet(_)
            | Self::Audio(_)
            | Self::Doc(_)
            | Self::Markdown(_)
            | Self::JsonTree(_)
            | Self::Video(_)
            | Self::Editor(_)
            | Self::Directory(_)
            | Self::Browser(_)
            | Self::Error(_) => None,
        }
    }

    pub(super) fn as_browser(&self) -> Option<&Entity<Browser>> {
        match self {
            Self::Browser(browser) => Some(browser),
            Self::Large(_)
            | Self::Epub(_)
            | Self::Image(_)
            | Self::Pdf(_)
            | Self::Sheet(_)
            | Self::Audio(_)
            | Self::Doc(_)
            | Self::Markdown(_)
            | Self::JsonTree(_)
            | Self::Video(_)
            | Self::Editor(_)
            | Self::Directory(_)
            | Self::Terminal(_)
            | Self::Error(_) => None,
        }
    }

    /// The video view, for the #408 host-policy sync: the workspace
    /// delivers tab-active/pane-visible inputs to every live video tab.
    pub(super) fn as_video(&self) -> Option<&Entity<VideoView>> {
        match self {
            Self::Video(view) => Some(view),
            Self::Large(_)
            | Self::Epub(_)
            | Self::Image(_)
            | Self::Pdf(_)
            | Self::Sheet(_)
            | Self::Audio(_)
            | Self::Doc(_)
            | Self::Markdown(_)
            | Self::JsonTree(_)
            | Self::Editor(_)
            | Self::Directory(_)
            | Self::Terminal(_)
            | Self::Browser(_)
            | Self::Error(_) => None,
        }
    }

    pub(super) fn is_error(&self) -> bool {
        matches!(self, Self::Error(_))
    }

    /// Contextual tab-toolbar inputs for a multi-view tab (issue #254):
    /// `(kind, edit_mode, dirty)`. `None` for single-view/plain tabs — the
    /// pane renders no toolbar for them. Markdown preview reports
    /// `(Markdown, false, false)`; the markdown source mode is an Editor tab
    /// and is classified by the pane layer, which owns the tab path.
    pub(super) fn toolbar_state(
        &self,
        cx: &App,
    ) -> Option<(omni_core::tab_toolbar::ToolbarViewKind, bool, bool)> {
        use omni_core::tab_toolbar::ToolbarViewKind;
        match self {
            Self::Markdown(_) => Some((ToolbarViewKind::Markdown, false, false)),
            Self::Doc(view) => {
                let view = view.read(cx);
                Some((ToolbarViewKind::Word, view.is_editing(), view.is_dirty(cx)))
            }
            Self::Sheet(view) => {
                let view = view.read(cx);
                Some((
                    ToolbarViewKind::Spreadsheet,
                    view.is_editing(),
                    view.is_dirty(),
                ))
            }
            Self::Audio(view) => {
                let view = view.read(cx);
                Some((ToolbarViewKind::Audio, view.is_editing(), view.is_dirty()))
            }
            Self::Large(_)
            | Self::Epub(_)
            | Self::Image(_)
            | Self::Pdf(_)
            | Self::JsonTree(_)
            | Self::Video(_)
            | Self::Editor(_)
            | Self::Directory(_)
            | Self::Terminal(_)
            | Self::Browser(_)
            | Self::Error(_) => None,
        }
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
            ToolbarAction::WordToggleEdit => {
                Command::Viewer(ViewerCommand::Doc(DocCommand::ToggleEdit))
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
            InspectorPreview::Image { .. } | InspectorPreview::RenderImage { .. } => {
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
            InspectorPreview::Image { .. } | InspectorPreview::RenderImage { .. } => {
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
            InspectorPreview::Image { .. } | InspectorPreview::RenderImage { .. } => {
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
            InspectorPreview::Image { .. } | InspectorPreview::RenderImage { .. } => {
                panic!("expected card preview")
            }
        }

        let epub = omni_core::tab_footer::TabSummary::LargeFile {
            file_size: 4096,
            file_type: "EPUB · Pocket Rust · 2 chapters".into(),
        };
        match InspectorPreview::from_summary(None, &epub) {
            InspectorPreview::Card { badge, .. } => assert_eq!(badge, "EPUB"),
            InspectorPreview::Image { .. } | InspectorPreview::RenderImage { .. } => {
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
            InspectorPreview::Card { .. } | InspectorPreview::RenderImage { .. } => {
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
            InspectorPreview::Image { .. } | InspectorPreview::RenderImage { .. } => {
                panic!("expected card preview for HEIC")
            }
        }
    }
}
