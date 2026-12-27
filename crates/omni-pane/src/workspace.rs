// Targeted imports (replacing the crate-root glob).
use crate::text_input::SetText as _;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::{
    Browser, Database, FileEvent, Files, Preferences, TabView, Terminal, Workspace, browser, home,
    name,
};
use gpui::{App, AppContext as _, Context, Entity, Focusable as _, PromptLevel, Window};
use gpui_component::input::EditorState;
use omni_core::{Direction, Id, MediaState, Resource, Session, Tab};

/// Focus policy for a path open (#228): what happens to keyboard focus
/// once the opened tab becomes active.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OpenFocusPolicy {
    /// Leave keyboard focus where it is. Sidebar-originated opens (#228)
    /// must not steal focus from the Explorer surface.
    Unchanged,
    /// Focus the opened tab only when its resource needs keyboard input
    /// (the ordinary open policy).
    Interactive,
    /// Focus the opened tab unconditionally (explicit activation).
    Always,
}

/// Reveal policy for a path open (#228): whether the Explorer sidebar
/// reveals (expands ancestors of and selects) the opened path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OpenRevealPolicy {
    /// Reveal the path in the sidebar tree when the Explorer is visible
    /// and the path sits under one of its roots (ordinary opens).
    Reveal,
    /// Skip reveal and the accompanying refresh — sidebar-originated
    /// opens (#228) leave the tree as the user arranged it.
    Skip,
}

/// Original open request deferred until the dirty-preview prompt resolves.
pub(super) enum PendingOpen {
    Add {
        resource: Resource,
        focus: OpenFocusPolicy,
        reveal: OpenRevealPolicy,
    },
}

/// GPUI-free classification of a file-backed closed-stack entry's current
/// readability: readable text, a genuinely missing file, or a file that
/// exists but cannot be read as text (over the editor cap, non-UTF-8 or
/// binary content, permissions). Only a missing file justifies dropping the
/// entry; an unreadable one must not destroy a kept draft.
#[derive(Debug)]
enum ReopenRead {
    Text,
    Missing,
    Unreadable,
}

fn classify_reopen_read(path: &Path) -> ReopenRead {
    match omni_core::read_text(path) {
        Ok(_) => ReopenRead::Text,
        Err(_) if !path.exists() => ReopenRead::Missing,
        Err(_) => ReopenRead::Unreadable,
    }
}

impl Workspace {
    pub(super) fn route_editor_history(
        &mut self,
        redo: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.overlay.is_none()
            && let Some(input) = self
                .views
                .get(&self.state.current())
                .and_then(|v| v.as_editor())
            && (input.focus_handle(cx).is_focused(w)
                || (self.preview_only(self.state.current())
                    && (self.focus.is_focused(w)
                        || self
                            .score_pages_focus(self.state.current(), cx)
                            .is_some_and(|pages| pages.is_focused(w)))))
        {
            cx.stop_propagation();
            self.editor_history(redo, w, cx);
        }
    }
    /// Current Inspector section collapse snapshot (runtime-only state).
    #[cfg(test)]
    pub(super) fn inspector_sections(&self) -> crate::inspector::InspectorSections {
        self.inspector_sections
    }

    #[cfg(test)]
    pub(super) fn inspected(&self) -> Option<&Path> {
        self.inspected.current()
    }

    #[cfg(test)]
    pub(super) fn inspected_state(&self) -> &omni_core::inspector_target::InspectorTargetState {
        &self.inspected
    }

    pub(super) fn bind_inspected(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.inspected_multi = None;
        self.inspected.bind(path);
        cx.notify();
    }

    pub(super) fn toggle_inspected_pin(&mut self, cx: &mut Context<Self>) -> bool {
        let pinned = self.inspected.toggle_pin();
        cx.notify();
        pinned
    }

    pub(super) fn clear_inspected(&mut self, cx: &mut Context<Self>) {
        self.inspected.clear();
        self.inspected_multi = None;
        cx.notify();
    }

    /// #514: copy a standard Inspector metadata value (full untruncated text)
    /// to the clipboard and raise the standard confirmation pill. Heading and
    /// notice rows are rejected by the shared `metadata_row_style` descriptor.
    pub(super) fn copy_inspector_metadata(
        &mut self,
        label: &str,
        value: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        if !crate::inspector::metadata_row_style(label, value).copyable {
            return false;
        }
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(value.to_string()));
        self.report_toast(crate::inspector::metadata_copy_toast(label), cx);
        true
    }

    /// #516: lazy, stamp-keyed, bounded SHA-256 checksum row for regular
    /// files, computed on the background executor only while the Metadata
    /// section is expanded.
    pub(super) fn inspector_checksum_row(
        &mut self,
        path: &Path,
        cx: &mut Context<Self>,
    ) -> Option<(String, String)> {
        use omni_core::checksum::{CHECKSUM_MAX_BYTES, ChecksumDecision, FileStamp};
        let meta = std::fs::metadata(path).ok()?;
        if !meta.is_file() {
            return None;
        }
        let stamp = FileStamp {
            path: path.to_path_buf(),
            modified: meta.modified().ok(),
            len: meta.len(),
        };
        match self.inspector_checksum.decide(&stamp, CHECKSUM_MAX_BYTES) {
            ChecksumDecision::UseCached(digest) => Some(("SHA-256".into(), digest)),
            ChecksumDecision::Oversize(label) => Some(("SHA-256".into(), label)),
            ChecksumDecision::InFlight => Some(("SHA-256".into(), "Calculating…".into())),
            ChecksumDecision::Compute => {
                self.inspector_checksum.mark_in_flight(stamp.clone());
                let bg_path = path.to_path_buf();
                let bg = cx.background_executor().spawn(async move {
                    omni_core::checksum::sha256_file(&bg_path, CHECKSUM_MAX_BYTES)
                });
                cx.spawn(async move |weak, cx| {
                    let result = bg.await;
                    let _ = weak.update(cx, |this, cx| {
                        match result {
                            Some(digest) => this.inspector_checksum.store(stamp, digest),
                            None => this.inspector_checksum.clear_in_flight(&stamp),
                        }
                        cx.notify();
                    });
                })
                .detach();
                Some(("SHA-256".into(), "Calculating…".into()))
            }
        }
    }

    /// #517: lazily compute Folder Statistics (total size, item count, largest
    /// direct children) on the background executor for folder targets.
    pub(super) fn inspector_folder_stats(
        &mut self,
        path: &Path,
        cx: &mut Context<Self>,
    ) -> Option<(crate::files::FolderStats, Option<String>)> {
        let meta = std::fs::metadata(path).ok()?;
        if !meta.is_dir() {
            return None;
        }
        let stamp = crate::file_watch::Stamp::from_metadata(&meta);
        let hidden = self.settings.show_hidden_files;
        let key = (path.to_path_buf(), stamp, hidden);
        if let Some((cached_key, stats, count)) = &self.inspector_folder_stats.cached
            && cached_key == &key
        {
            return Some((stats.clone(), count.clone()));
        }
        if self.inspector_folder_stats.in_flight.as_ref() != Some(&key) {
            self.inspector_folder_stats.in_flight = Some(key.clone());
            let bg_path = path.to_path_buf();
            let bg = cx
                .background_executor()
                .spawn(async move { crate::files::compute_folder_stats(&bg_path, hidden) });
            cx.spawn(async move |weak, cx| {
                let (stats, count) = bg.await;
                let _ = weak.update(cx, |this, cx| {
                    if this.inspector_folder_stats.in_flight.as_ref() == Some(&key) {
                        this.inspector_folder_stats.in_flight = None;
                    }
                    this.inspector_folder_stats.cached = Some((key, stats, count));
                    cx.notify();
                });
            })
            .detach();
        }
        None
    }

    /// #520/#521: revision-guarded editor outline jump — activates `tab`
    /// (including across splits) and moves the editor cursor to `byte_offset`.
    pub(super) fn jump_to_editor_outline(
        &mut self,
        tab: Id,
        doc: Id,
        revision: u64,
        byte_offset: usize,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.state.current() != tab {
            self.activate(tab, w, cx);
        }
        if self
            .buffers
            .get(doc)
            .is_none_or(|b| b.revision() != revision)
        {
            return false;
        }
        use gpui_component::RopeExt as _;
        let Some(input) = self.views.get(&tab).and_then(TabView::as_editor).cloned() else {
            return false;
        };
        let position = input.read(cx).text().offset_to_position(byte_offset);
        input.update(cx, |input, cx| input.set_cursor_position(position, w, cx));
        let handle = input.read(cx).focus_handle(cx);
        w.focus(&handle, cx);
        true
    }

    /// #522: document-viewer outline jump — activates `tab` and scrolls the
    /// DOCX/ODT reading view to the heading's addressable block anchor.
    pub(super) fn jump_to_doc_outline(
        &mut self,
        tab: Id,
        entry: usize,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.state.current() != tab {
            self.activate(tab, w, cx);
        }
        let Some(crate::tab_view::TabView::Doc(doc_view)) = self.views.get(&tab) else {
            return false;
        };
        let doc_view = doc_view.clone();
        doc_view.update(cx, |view, cx| view.open_heading(entry, cx));
        true
    }

    /// #518: lazily query git branch and per-file state on the background
    /// executor; returns empty rows outside repositories or without git.
    pub(super) fn inspector_git_rows(
        &mut self,
        path: &Path,
        cx: &mut Context<Self>,
    ) -> Vec<(String, String)> {
        let Ok(meta) = std::fs::metadata(path) else {
            return Vec::new();
        };
        let stamp = crate::file_watch::Stamp::from_metadata(&meta);
        let key = (path.to_path_buf(), stamp);
        if let Some((cached_key, info)) = &self.inspector_git.cached
            && cached_key == &key
        {
            return match info {
                Some(info) => vec![
                    ("Git branch".into(), info.branch.clone()),
                    ("Git status".into(), info.state.label().into()),
                ],
                None => Vec::new(),
            };
        }
        if self.inspector_git.in_flight.as_ref() != Some(&key) {
            self.inspector_git.in_flight = Some(key.clone());
            let bg_path = path.to_path_buf();
            let bg = cx
                .background_executor()
                .spawn(async move { crate::files::inspector_git_status(&bg_path) });
            cx.spawn(async move |weak, cx| {
                let info = bg.await;
                let _ = weak.update(cx, |this, cx| {
                    if this.inspector_git.in_flight.as_ref() == Some(&key) {
                        this.inspector_git.in_flight = None;
                    }
                    this.inspector_git.cached = Some((key, info));
                    cx.notify();
                });
            })
            .detach();
        }
        Vec::new()
    }

    /// #523: Return a cached first-page PDF thumbnail for `(path, stamp)`, or
    /// request one through the pdfium worker at thumbnail scale without
    /// touching the PDF tab's own page cache.
    pub(super) fn inspector_pdf_thumbnail(
        &mut self,
        path: &Path,
        pdf: &Entity<crate::pdf::PdfView>,
        cx: &mut Context<Self>,
    ) -> Option<crate::tab_view::InspectorPreview> {
        let meta = std::fs::metadata(path).ok()?;
        let stamp = crate::file_watch::Stamp::from_metadata(&meta);
        let key = (path.to_path_buf(), stamp);
        if let Some((cached_key, image, subtitle)) = &self.inspector_pdf_thumb.cached
            && cached_key == &key
        {
            return Some(crate::tab_view::InspectorPreview::RenderImage {
                image: image.clone(),
                subtitle: subtitle.clone(),
            });
        }
        if self.inspector_pdf_thumb.in_flight.as_ref() != Some(&key)
            && let Some((rx, subtitle)) = pdf.read(cx).spawn_inspector_thumbnail()
        {
            self.inspector_pdf_thumb.in_flight = Some(key.clone());
            let bg = cx.background_executor().spawn(async move {
                let bitmap = rx.await.ok()?;
                crate::pdf::PdfView::bitmap_to_render_image(bitmap)
            });
            cx.spawn(async move |weak, cx| {
                let image = bg.await;
                let _ = weak.update(cx, |this, cx| {
                    if this.inspector_pdf_thumb.in_flight.as_ref() == Some(&key) {
                        this.inspector_pdf_thumb.in_flight = None;
                    }
                    if let Some(image) = image {
                        this.inspector_pdf_thumb.cached = Some((key, image, subtitle));
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        None
    }

    /// Toggle one Inspector section, returning the new expanded flag.
    #[cfg(test)]
    pub(super) fn toggle_inspector_section(
        &mut self,
        section: crate::inspector::InspectorSection,
    ) -> bool {
        self.inspector_sections.toggle(section)
    }

    pub(super) fn new(
        id: i64,
        state: Session,
        paths: Vec<PathBuf>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let explorer = Self::files(state.roots().to_vec(), None, w, cx);
        let mut this = Self {
            resize_origin: Default::default(),
            probe_task: None,
            id,
            window_title: String::new(),
            state,
            views: HashMap::new(),
            readings: HashMap::new(),
            buffers: omni_core::buffers::DocumentBuffers::new(),
            explorer,
            palette_files_focus: None,
            palette_prior_focus: None,
            focus: cx.focus_handle(),
            zen: Default::default(),
            overlay: None,
            pending_crash: None,
            overlay_focus: cx.focus_handle(),
            focus_before_overlay: None,
            settings: cx.global::<Preferences>().0.clone(),
            pending: None,
            editor_prompt: false,
            previews: HashMap::new(),
            scores: HashMap::new(),
            find_bars: HashMap::new(),
            last_find: None,
            auto_pairs: HashMap::new(),
            editor_positions: HashMap::new(),
            editor_indents: HashMap::new(),
            tab_wrap: HashMap::new(),
            visible: vec![],
            drag_target: None,
            drag_ui: Default::default(),
            command_mru: Default::default(),
            preset_manager: Default::default(),
            toolbar_scope: Default::default(),
            toolbar_nav: Default::default(),
            command_gate_cache: Default::default(),
            toasts: Default::default(),
            jobs: crate::jobs::JobManager::global(cx),
            inline_rename: None,
            inspector_kind: Default::default(),
            inspector_checksum: Default::default(),
            inspector_folder_stats: Default::default(),
            inspector_git: Default::default(),
            inspector_pdf_thumb: Default::default(),
            source_info: Default::default(),
            inspector_sections: Default::default(),
            inspected: Default::default(),
            inspected_multi: None,
            open_popovers: Default::default(),
            pane_menu_popover: None,
            style_popover: None,
            slideshow: crate::slideshow::SlideShow::new(cx),
        };
        cx.observe(&this.jobs, |_, _, cx| cx.notify()).detach();
        cx.observe_window_appearance(w, |_, w, cx| {
            crate::settings_panel::sync_window(cx.global::<Preferences>().0.appearance, w, cx);
        })
        .detach();
        cx.observe_global_in::<Preferences>(w, |this, w, cx| {
            this.settings = cx.global::<Preferences>().0.clone();
            this.apply_editor_settings(w, cx);
            // #354: live-sync the shared hidden-files preference to every
            // Files surface in this window — the Explorer sidebar and every
            // materialized directory tab. Surfaces in other windows run
            // their own copy of this observer.
            let hidden = this.settings.show_hidden_files;
            for surface in this.favorites_surfaces() {
                surface.update(cx, |files, cx| files.apply_hidden_preference(hidden, cx));
            }
        })
        .detach();
        cx.on_app_quit(|this, cx| {
            // #464: quitting stops speech alongside the persist.
            crate::speech::stop_speaking();
            this.persist(cx);
            // #620: cancel any active background jobs and give their workers
            // a moment to drop JobStage directories. The app stays borrowed
            // while GPUI polls this future, so it must not read app state.
            let had_active = this.jobs.read(cx).has_active();
            if had_active {
                this.jobs.update(cx, |jobs, cx| jobs.cancel_all(cx));
            }
            let executor = cx.background_executor().clone();
            async move {
                if had_active {
                    // Inside GPUI's 100 ms shutdown timeout.
                    executor.timer(Duration::from_millis(80)).await;
                }
            }
        })
        .detach();
        let weak = cx.weak_entity();
        w.on_window_should_close(cx, move |w, cx| {
            let _ = weak.update(cx, |this, cx| this.close_window(w, cx));
            false
        });
        this.init_drag(w, cx);
        #[cfg(target_os = "macos")]
        crate::gestures::register(w, cx);
        this.ensure_visible(w, cx);
        this.focus_current(w, cx);
        this.watch_preset_errors(cx);
        this.watch_settings_problem(cx);
        this.open_paths(paths, w, cx);
        this
    }

    pub(super) fn files(
        roots: Vec<PathBuf>,
        directory: Option<PathBuf>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<Files> {
        let files = cx.new(|cx| Files::new(roots, directory, w, cx));
        cx.subscribe_in(&files, w, |this, source, event: &FileEvent, w, cx| {
            if let Some((&id, _)) = this
                .views
                .iter()
                .find(|(_, v)| v.as_directory().is_some_and(|d| d == source))
            {
                if let Some(path) = source.read(cx).directory() {
                    this.state.set_tab_resource(id, Resource::Directory(path));
                }
            }
            match event {
                FileEvent::Open(p, preview) => this.open_path(p.clone(), *preview, w, cx),
                // #228: sidebar tree previews and permanent opens keep
                // Explorer keyboard focus and skip the reveal/refresh.
                FileEvent::SidebarPreview(p) => this.open_from_sidebar(p.clone(), true, w, cx),
                FileEvent::SidebarOpen(p) => this.open_from_sidebar(p.clone(), false, w, cx),
                FileEvent::Navigate(p) => this.navigate_explorer(p.clone(), w, cx),
                FileEvent::Navigated(p) => this.state.record_recent(p),
                FileEvent::Terminal(p) => this.add(Resource::Terminal(p.clone()), false, w, cx),
                FileEvent::Renamed(old, new) => {
                    let media_updates = this.state.rename_path(old, new);
                    for (id, updated) in media_updates {
                        if let Some(view) = this.views.get(&id) {
                            view.set_path(updated, w, cx);
                        }
                    }
                }
                FileEvent::Removed(path) => this.close_removed(path, w, cx),
                FileEvent::Trashed { name, undo_id } => {
                    // Single-item Trash pushes the clickable Undo pill with
                    // its own 6-second lifetime; no separate undo bar.
                    if *undo_id != 0 {
                        this.report_toast_action(
                            format!("Moved {name} to Trash"),
                            "Undo",
                            omni_core::ToastAction::Undo(*undo_id),
                            omni_core::ToastStack::TRASH_UNDO_LIFETIME_MS,
                            cx,
                        );
                    }
                }
                FileEvent::Error(msg) => this.report_failure(msg.clone(), cx),
                // #309/#519: a selection change anywhere drops the unpinned
                // Get Info override so the Inspector follows the context.
                FileEvent::Selected => {
                    this.inspected.on_explorer_selection_changed();
                    if !this.inspected.is_pinned() {
                        this.inspected_multi = None;
                    }
                }
                FileEvent::Changed => {}
                // #272: favorites changed on one surface — synchronize every
                // Files surface in this window and every other open window.
                FileEvent::FavoritesChanged(favorites) => {
                    this.sync_favorites(favorites.clone(), source.clone(), w, cx)
                }
            }
            this.changed(cx);
        })
        .detach();
        files
    }

    /// Every Files surface in this window (#272): the sidebar tree plus each
    /// open directory tab. Also the refresh fan-out after external writes,
    /// such as whole-archive extraction (#413).
    pub(crate) fn favorites_surfaces(&self) -> Vec<Entity<Files>> {
        let mut surfaces = vec![self.explorer.clone()];
        surfaces.extend(
            self.views
                .values()
                .filter_map(|view| view.as_directory().cloned()),
        );
        surfaces
    }

    /// Test seam for #272: the directory-tab Files surfaces (everything but
    /// the sidebar).
    #[cfg(test)]
    pub(crate) fn directory_files(&self) -> Vec<Entity<Files>> {
        self.favorites_surfaces().into_iter().skip(1).collect()
    }

    /// Apply `favorites` to every Files surface except `skip` (the mutator),
    /// in memory only — receivers never write the store (#272).
    fn apply_favorites(
        &mut self,
        favorites: &[PathBuf],
        skip: Option<&Entity<Files>>,
        cx: &mut Context<Self>,
    ) {
        for surface in self.favorites_surfaces() {
            if skip.is_some_and(|s| *s == surface) {
                continue;
            }
            surface.update(cx, |files, cx| files.apply_favorites(favorites, cx));
        }
    }

    /// Propagate a favorites change (#272): every surface in this window
    /// (except the mutator, which already applied its own change), then every
    /// surface of every other open window through its shell root. Receiving
    /// surfaces apply the carried list without emitting again, so exactly one
    /// surface writes the store and no propagation loops.
    fn sync_favorites(
        &mut self,
        favorites: Vec<PathBuf>,
        source: Entity<Files>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.apply_favorites(&favorites, Some(&source), cx);
        let current = w.window_handle().window_id();
        for handle in cx.windows() {
            if handle.window_id() == current {
                continue;
            }
            let favorites = favorites.clone();
            let _ = handle.update(cx, |_, w, cx| {
                if let Ok(view) = gpui_component::Root::read(w, cx)
                    .view()
                    .clone()
                    .downcast::<Workspace>()
                {
                    view.update(cx, |ws, cx| ws.apply_favorites(&favorites, None, cx));
                }
            });
        }
    }

    pub(super) fn changed(&mut self, cx: &mut Context<Self>) {
        self.refresh_find_bars(cx);
        if self.pending.is_none() {
            self.pending = Some(cx.spawn(async |weak, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(400))
                    .await;
                let _ = weak.update(cx, |this, cx| {
                    this.persist(cx);
                    this.pending = None;
                });
            }));
        }
        cx.notify()
    }

    pub(super) fn persist(&mut self, cx: &mut Context<Self>) {
        self.state.set_roots(self.explorer.read(cx).roots());
        let updates: Vec<(Id, Resource)> = self
            .views
            .iter()
            .filter_map(|(&id, view)| view.live_resource(cx).map(|resource| (id, resource)))
            .collect();
        for (id, resource) in updates {
            self.state.set_tab_resource(id, resource);
        }
        for (id, buffer) in self.buffers.iter() {
            self.state.set_doc_recovery(id, buffer.recovery());
        }
        if let Err(e) = cx.global::<Database>().0.save(self.id, &self.state) {
            omni_core::observability::error(
                "omni_pane::workspace",
                "session_save_error",
                format!("Failed to persist window session: {e}"),
                Some(serde_json::json!({
                    "window_id": self.id,
                    "error": e.to_string(),
                })),
            );
            self.report_failure(format!("Recovery failed: {e}"), cx);
        }
    }

    /// Hand each viewer on screen the facts its context menu needs (#692).
    pub(super) fn publish_file_facts(&self, cx: &App) {
        for pane in self.state.layout().panes() {
            let Some(verbs) = self
                .views
                .get(&pane.active)
                .and_then(|view| view.capabilities().viewer())
            else {
                continue;
            };
            let path_facts = self
                .command_gate_cache
                .borrow_mut()
                .path_facts(self.state.tab(pane.active));
            *verbs.file_facts(cx).borrow_mut() = crate::offer::FileFacts {
                selection: self.multi_selection_for(pane.active, cx),
                active_path: Some(self.copyable_active_path(pane.active).cloned()),
                path_facts: Some(path_facts),
            };
        }
    }

    pub(super) fn ensure_visible(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let active: Vec<_> = self
            .state
            .layout()
            .panes()
            .into_iter()
            .filter(|p| !self.zen.is_on() || p.id == self.state.active())
            .map(|p| p.active)
            .collect();
        let mut linked = Vec::new();
        for &id in &active {
            if self.views.contains_key(&id) {
                continue;
            }
            // Materialize Markdown, HTML and legacy JSON tree sessions as editors.
            // Reuse any restored draft for this path before reading the disk.
            if let Resource::Media { path, state } = &self.state.tabs()[&id].resource {
                let markdown = matches!(state, MediaState::Markdown {})
                    && omni_core::viewer::markdown_format_from_extension(path).is_some();
                let json = matches!(state, MediaState::Json {})
                    && path
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("json"));
                let html =
                    matches!(state, MediaState::Html {}) && omni_core::viewer::is_html_path(path);
                if markdown || html || json {
                    let doc = self.state.ensure_document_for_path(path.clone());
                    self.state.set_tab_resource(id, Resource::Editor(doc));
                    linked.push(id);
                }
            }
            // Sessions saved before EPUB became a viewer kind (#475) hold
            // books as paged file tabs; reopen those in the EPUB viewer.
            // Scores packed as `.mxl` were archive listings before #667.
            if let Resource::File(path) = &self.state.tabs()[&id].resource
                && let omni_core::viewer::FileRoute::Viewer(
                    kind @ (omni_core::ViewerKind::Epub | omni_core::ViewerKind::Score),
                ) = omni_core::viewer::file_route(path)
            {
                let path = path.clone();
                self.state.set_tab_resource(
                    id,
                    Resource::Media {
                        path,
                        state: MediaState::for_kind(kind),
                    },
                );
            }
            let view = match self.state.tabs()[&id].resource.clone() {
                Resource::Editor(d) => match self.editor(id, d, w, cx) {
                    view if view.is_error()
                        && self.state.docs()[&d]
                            .path
                            .as_ref()
                            .is_some_and(|p| p.is_file()) =>
                    {
                        TabView::paged(self.state.docs()[&d].path.clone().unwrap(), id, w, cx)
                    }
                    view => view,
                },
                Resource::File(path) => TabView::paged(path, id, w, cx),
                Resource::Media { path, state } => TabView::media(path, state, id, w, cx),
                Resource::Directory(p) => {
                    let f = Self::files(vec![], Some(p), w, cx);
                    cx.observe(&f, |_, _, cx| cx.notify()).detach();
                    TabView::Directory(f)
                }
                Resource::Terminal(p) => {
                    let t = cx.new(|cx| Terminal::new(p, w, cx));
                    cx.observe(&t, |_, _, cx| cx.notify()).detach();
                    TabView::Terminal(t)
                }
                Resource::Browser(url) => {
                    let b = cx.new(|cx| Browser::new(url, w, cx));
                    cx.subscribe_in(&b, w, |this, _, event: &browser::NewTab, w, cx| {
                        this.add(Resource::Browser(event.0.clone()), false, w, cx)
                    })
                    .detach();
                    cx.observe(&b, |this, _, cx| this.changed(cx)).detach();
                    TabView::Browser(b)
                }
            };
            // A score document that was restored or reopened shows its pages.
            if let Resource::Editor(doc) = self.state.tabs()[&id].resource
                && view.as_editor().is_some()
                && !self.previews.contains_key(&id)
                && self
                    .path(id)
                    .is_some_and(|path| self.is_score_document(id, doc, path))
            {
                linked.push(id);
            }
            self.views.insert(id, view);
        }
        if !linked.is_empty() {
            self.refresh_previews(cx);
            for tab in linked {
                if let Some(p) = self.previews.get_mut(&tab) {
                    p.open_rendered();
                }
            }
        }
        let unobscured = omni_core::browser_visibility::browser_visible(
            self.overlay.is_some(),
            self.drag_target.is_some(),
            self.open_popovers.open_count(),
        );
        self.sync_html_surfaces(w, cx);
        self.sync_score_views(w, cx);
        let visible = if unobscured { active } else { vec![] };
        for (&id, view) in &self.views {
            if let Some(b) = view.as_browser() {
                let show = visible.contains(&id);
                if show != self.visible.contains(&id) {
                    b.update(cx, |b, cx| b.set_visible(show, cx));
                }
            }
        }
        self.visible = visible;
        // #408: execute the video host policy. Every live video tab gets
        // its two workspace-owned inputs — whether it is its pane's active
        // tab and whether that pane is visible (zen collapses the others);
        // the third input (window activation) is read by the view itself,
        // which also observes the window's activation edges directly.
        for (&id, view) in &self.views {
            if let Some(v) = view.as_video() {
                let Some(pane) = self
                    .state
                    .layout()
                    .panes()
                    .into_iter()
                    .find(|p| p.tabs.contains(&id))
                else {
                    continue;
                };
                let tab_active = pane.active == id;
                let pane_visible = !self.zen.is_on() || pane.id == self.state.active();
                v.update(cx, |v, cx| {
                    v.set_obscured(!unobscured);
                    v.set_host_inputs(tab_active, pane_visible, w, cx)
                });
            }
        }
    }

    pub(super) fn focus_current(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.focus_current_inner(OpenFocusPolicy::Always, OpenRevealPolicy::Reveal, w, cx);
    }

    pub(super) fn start_inline_rename(
        &mut self,
        target: crate::RenameTarget,
        path: PathBuf,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::files::rename::{InlineEditEvent, InlineEditOutcome, inline_edit_transition};
        if inline_edit_transition(InlineEditEvent::Open) != InlineEditOutcome::Editing {
            return;
        }
        let current_name = name(&path);
        let is_dir = path.is_dir();
        let input = cx.new(|cx| gpui_component::input::InputState::new(w, cx));
        input.update(cx, |input, cx| {
            input.set_text(current_name.clone(), w, cx);
            input.focus(w, cx);
            crate::files::rename::select_stem(input, &current_name, is_dir, cx);
        });
        let sub = cx.subscribe_in(&input, w, |this, _input, event, w, cx| match event {
            gpui_component::input::InputEvent::PressEnter { .. } => {
                this.finish_inline_rename(InlineEditEvent::CommitEnter, w, cx);
            }
            gpui_component::input::InputEvent::Blur => {
                this.finish_inline_rename(InlineEditEvent::CommitBlur, w, cx);
            }
            _ => {}
        });
        self.inline_rename = Some(crate::InlineRename {
            target,
            path,
            input,
            _sub: sub,
        });
        cx.notify();
    }

    pub(super) fn finish_inline_rename(
        &mut self,
        event: crate::files::rename::InlineEditEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::files::rename::{InlineEditEvent, InlineEditOutcome, inline_edit_transition};
        let Some(rename) = self.inline_rename.take() else {
            return;
        };
        match inline_edit_transition(event) {
            InlineEditOutcome::Submit => {
                let candidate = rename.input.read(cx).value().to_string();
                let renamed = self.explorer.update(cx, |files, cx| {
                    files.rename_item(rename.path.clone(), &candidate, cx)
                });
                // Return keeps a refused name to correct.
                if !renamed && event == InlineEditEvent::CommitEnter {
                    self.inline_rename = Some(rename);
                    cx.notify();
                    return;
                }
            }
            InlineEditOutcome::CloseRevert => {}
            InlineEditOutcome::Editing => {
                self.inline_rename = Some(rename);
                return;
            }
        }
        self.focus_current(w, cx);
        cx.notify();
    }

    /// Window-local native warning confirmation prompt: runs `on_confirm` only
    /// when the user picks `confirm_label` (choice 0); any other choice, or a
    /// dismissed prompt, cancels.
    pub(super) fn confirm(
        &mut self,
        title: String,
        body: String,
        confirm_label: &'static str,
        cancel_label: &'static str,
        on_confirm: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let options = [confirm_label, cancel_label];
        let answer = w.prompt(PromptLevel::Warning, &title, Some(&body), &options, cx);
        cx.spawn_in(w, async move |weak, cx| {
            let Ok(choice) = answer.await else { return };
            if choice != 0 {
                return;
            }
            let _ = weak.update_in(cx, |this, w, cx| {
                on_confirm(this, w, cx);
            });
        })
        .detach();
    }

    pub(super) fn explorer_focus(&self, cx: &App) -> gpui::FocusHandle {
        gpui::Focusable::focus_handle(self.explorer.read(cx), cx)
    }

    /// Windowed-test access to the sidebar tree for emitting its events (#228).
    #[cfg(test)]
    pub(crate) fn sidebar(&self) -> &Entity<Files> {
        &self.explorer
    }

    #[cfg(test)]
    pub(super) fn active_view_focus(&self, cx: &App) -> Option<gpui::FocusHandle> {
        self.views
            .get(&self.state.current())
            .and_then(|v| v.focus_handle(cx))
    }

    pub(super) fn focus_current_if_interactive(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.focus_current_inner(
            OpenFocusPolicy::Interactive,
            OpenRevealPolicy::Reveal,
            w,
            cx,
        );
    }

    fn focus_current_inner(
        &mut self,
        focus: OpenFocusPolicy,
        reveal: OpenRevealPolicy,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ensure_visible(w, cx);
        // #228: sidebar-originated opens skip the reveal so the tree stays
        // as the user arranged it (no refresh churn).
        if reveal == OpenRevealPolicy::Reveal
            && self.state.explorer()
            && let Some(path) = self.path(self.state.current()).cloned()
            && self
                .explorer
                .read(cx)
                .roots()
                .iter()
                .any(|root| path.starts_with(root))
        {
            self.explorer.update(cx, |e, cx| e.reveal(path, cx));
        }
        let should_focus = match focus {
            OpenFocusPolicy::Unchanged => false,
            OpenFocusPolicy::Interactive => self
                .state
                .tab(self.state.current())
                .is_some_and(|tab| tab.resource.needs_keyboard_input()),
            OpenFocusPolicy::Always => true,
        };
        if should_focus {
            let handle = self
                .views
                .get(&self.state.current())
                .filter(|_| !self.preview_only(self.state.current()))
                .and_then(|v| v.focus_handle(cx))
                .or_else(|| self.score_pages_focus(self.state.current(), cx))
                .unwrap_or_else(|| self.focus.clone());
            w.focus(&handle, cx);
        }
        self.changed(cx);
    }

    pub(super) fn activate(&mut self, id: Id, w: &mut Window, cx: &mut Context<Self>) {
        self.activate_with_policies(id, OpenFocusPolicy::Always, OpenRevealPolicy::Reveal, w, cx);
    }

    fn activate_with_policies(
        &mut self,
        id: Id,
        focus: OpenFocusPolicy,
        reveal: OpenRevealPolicy,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut _t = omni_core::workflow::span("tab_activate");
        // #309/#519: activating another tab drops the unpinned Get Info
        // override so the Inspector falls back to the now-active tab.
        self.inspected.on_tab_activated();
        if !self.inspected.is_pinned() {
            self.inspected_multi = None;
        }
        if let Some(p) = self
            .state
            .layout()
            .panes()
            .into_iter()
            .find(|p| p.tabs.contains(&id))
        {
            self.state.activate(p.id, id);
            self.focus_current_inner(focus, reveal, w, cx);
        }
    }

    /// #510: open a clone of `source` as a permanent tab right after it. An
    /// editor clone is a new document carrying the source's draft, saved
    /// baseline and position.
    pub(super) fn duplicate_tab(&mut self, source: Id, w: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.state.tab(source) else {
            return;
        };
        let resource = match tab.resource {
            Resource::Editor(doc) => self.duplicate_document(source, doc, cx),
            // Every other kind reopens from what its view reports now: the
            // folder, the shell's working directory, the URL, or the media
            // path with its zoom, page, sheet and playback state.
            ref stored => Some(
                self.views
                    .get(&source)
                    .and_then(|view| view.live_resource(cx))
                    .unwrap_or_else(|| stored.clone()),
            ),
        };
        let Some(resource) = resource else {
            return;
        };
        if self.state.duplicate_tab(source, resource).is_some() {
            self.inspected.on_tab_activated();
            if !self.inspected.is_pinned() {
                self.inspected_multi = None;
            }
            self.focus_current(w, cx);
        }
    }

    fn duplicate_document(&mut self, source: Id, doc: Id, cx: &App) -> Option<Resource> {
        let document = self.state.doc(doc)?.clone();
        // A never-materialized document has only what the session kept.
        let draft = self
            .buffers
            .get(doc)
            .map(|b| (b.text().to_owned(), b.saved().to_owned()))
            .or(document.recovery);
        let view = self
            .views
            .get(&source)
            .and_then(TabView::as_editor)
            .map(|input| crate::editor::view_of(input.read(cx)))
            .or(document.view);
        let new = match document.path {
            Some(path) => {
                let new = self.state.create_document(path);
                self.state.set_doc_recovery(new, draft);
                if let Some(view) = view {
                    self.state.set_doc_view(new, view);
                }
                new
            }
            None => {
                let new = self.state.alloc_scratch();
                let text = draft.map(|(text, _)| text).unwrap_or_default();
                self.state
                    .set_doc_recovery(new, Some((text, String::new())));
                new
            }
        };
        Some(Resource::Editor(new))
    }

    pub(super) fn scratch(&mut self) -> Resource {
        Resource::Editor(self.state.alloc_scratch())
    }

    /// Apply a model removal verdict: drop the removed tab's view (when any)
    /// and release orphaned in-memory buffers.
    pub(super) fn apply_removed_verdict(
        &mut self,
        removed_tab: Option<Id>,
        verdict: omni_core::CloseVerdict,
    ) {
        if let Some(tab) = removed_tab {
            self.readings.remove(&tab);
            self.views.remove(&tab);
            self.previews.remove(&tab);
            self.scores.remove(&tab);
            self.auto_pairs.remove(&tab);
            self.editor_positions.remove(&tab);
            self.editor_indents.remove(&tab);
            // The tab's wrap choice is runtime state; closing forgets it, so
            // a reopened tab starts wrapped again (#733).
            self.tab_wrap.remove(&tab);
            self.toolbar_nav.borrow_mut().remove(&tab);
        }
        for doc in verdict.orphaned_docs {
            self.buffers.remove(doc);
        }
    }

    pub(super) fn has_overlay(&self) -> bool {
        self.overlay.is_some()
    }

    /// Register a controlled popover opening (intent-named; callers never
    /// touch the counter directly). Re-synchronizes browser visibility so the
    /// popover cannot be covered by an embedded native view.
    #[allow(dead_code)]
    pub(super) fn popover_opened(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.open_popovers.open();
        self.ensure_visible(w, cx);
        cx.notify();
    }

    /// Register a controlled popover closing — via command dispatch, dismissal
    /// or teardown (intent-named). The counter saturates at zero, so stray
    /// closes cannot underflow and strand browsers hidden.
    pub(super) fn popover_closed(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.open_popovers.close();
        self.ensure_visible(w, cx);
        cx.notify();
    }

    /// Tear down the pane `⋯` popover if one is live, notifying the shell
    /// through [`Self::popover_closed`]. Called when a full workspace overlay
    /// opens or dismisses so the two never stack.
    #[allow(dead_code)]
    pub(super) fn teardown_pane_menu_popover(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.pane_menu_popover.take().is_some() {
            self.popover_closed(w, cx);
        }
        if self.style_popover.take().is_some() {
            self.popover_closed(w, cx);
        }
    }

    /// Drop any live pane `⋯` popover and rebalance the open-popover counter
    /// (saturating) without the full visibility resync — used on overlay
    /// open/dismiss, where a render pass follows anyway. Runtime-only state;
    /// nothing here is persisted.
    fn teardown_pane_menu_popover_plain(&mut self) {
        self.pane_menu_popover = None;
        self.style_popover = None;
        while self.open_popovers.has_open() {
            self.open_popovers.close();
        }
    }

    /// Focus after the user backs out of an overlay. A screen reader is
    /// returned to where it was; otherwise the current tab takes focus.
    pub(super) fn focus_after_overlay(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        match self.focus_before_overlay.take() {
            Some((focus, tab)) if w.is_a11y_active() && tab == self.state.current() => {
                // Web pages and videos come out from behind the overlay.
                self.ensure_visible(w, cx);
                w.focus(&focus, cx);
                self.changed(cx);
            }
            _ => self.focus_current(w, cx),
        }
    }

    pub(super) fn dismiss_overlay(&mut self) {
        self.teardown_pane_menu_popover_plain();
        self.overlay = None;
        self.palette_files_focus = None;
        self.palette_prior_focus = None;
    }

    pub(super) fn overlay(&self) -> Option<&crate::Overlay> {
        self.overlay.as_ref()
    }

    pub(super) fn overlay_mut(&mut self) -> Option<&mut crate::Overlay> {
        self.overlay.as_mut()
    }

    pub(super) fn set_overlay(&mut self, overlay: crate::Overlay) {
        self.teardown_pane_menu_popover_plain();
        // The palette assigns `overlay` itself, so anything arriving here
        // replaces it and its remembered focus is stale.
        self.palette_files_focus = None;
        self.palette_prior_focus = None;
        self.overlay = Some(overlay);
    }

    pub(super) fn settings(&self) -> &omni_core::Settings {
        &self.settings
    }

    pub(super) fn buffer_texts_by_path(&self) -> Vec<(PathBuf, String)> {
        self.buffers
            .iter()
            .filter_map(|(id, buffer)| {
                self.state
                    .doc(id)
                    .and_then(|d| d.path.clone())
                    .map(|path| (path, buffer.text().to_owned()))
            })
            .collect()
    }

    pub(super) fn open_document_for_replace(&mut self, path: &Path) -> Id {
        self.state
            .document_for_path(path)
            .unwrap_or_else(|| self.state.create_document(path.to_path_buf()))
    }

    pub(super) fn doc_for_path(&self, path: &Path) -> Option<Id> {
        self.state.document_for_path(path)
    }

    pub(super) fn has_live_buffer(&self, doc: Id) -> bool {
        self.buffers.contains(doc)
    }

    /// Whether a document without a live buffer still has unsaved text from
    /// the last session.
    pub(super) fn has_draft(&self, doc: Id) -> bool {
        self.state
            .doc(doc)
            .is_some_and(omni_core::Document::has_unsaved_recovery)
    }

    pub(super) fn show_document(&mut self, doc: Id) {
        self.state.show_document(doc);
    }

    pub(super) fn active_view(&self) -> Option<&TabView> {
        self.views.get(&self.state.current())
    }

    /// Windowed-test access to the active audio viewer (#371).
    #[cfg(test)]
    pub(crate) fn active_audio_view(&self) -> Option<Entity<crate::audio::AudioView>> {
        match self.active_view() {
            Some(TabView::Audio(view)) => Some(view.clone()),
            _ => None,
        }
    }

    fn insert(&mut self, resource: Resource, preview: bool) -> Id {
        self.state.insert_tab(resource, preview)
    }

    pub(super) fn add(
        &mut self,
        resource: Resource,
        preview: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.add_with_policies(
            resource,
            preview,
            OpenFocusPolicy::Interactive,
            OpenRevealPolicy::Reveal,
            w,
            cx,
        );
    }

    /// The active pane's tabs whose close would discard unsaved content —
    /// the shell's live-buffer judgment (a dirty editor buffer or an
    /// editable viewer with unsaved edits), gathered before a model
    /// transition that may remove one of them so a preview replacement
    /// refuses to drop such a tab silently.
    pub(super) fn active_pane_dirty_tabs(&self, cx: &App) -> Vec<Id> {
        self.state
            .layout()
            .pane(self.state.active())
            .tabs
            .iter()
            .copied()
            .filter(|&id| self.close_dirty(id, cx))
            .collect()
    }

    /// Tab insertion with the caller's focus and reveal policies (#228);
    /// preview-replacement semantics stay in the model. When the model
    /// refuses the replacement because the doomed preview tab is dirty
    /// (unsaved viewer edits — the same judgment the close prompt protects),
    /// the open is diverted to that prompt: Save or Discard close the tab
    /// exactly like an ordinary close and then run the open, Cancel
    /// abandons it with the tab and its edits untouched.
    fn add_with_policies(
        &mut self,
        resource: Resource,
        preview: bool,
        focus: OpenFocusPolicy,
        reveal: OpenRevealPolicy,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Without a web view, a page belongs in the default browser.
        if !crate::platform::WEB_VIEWS
            && let Resource::Browser(url) = &resource
        {
            if !url.is_empty() {
                cx.open_url(url);
            }
            return;
        }
        // The model owns preview-replacement semantics and refuses to drop
        // a dirty preview silently; the shell answers the refusal with the
        // ordinary close prompt and applies verdicts only for consenting
        // closes. The dirty set is captured before the call; the closure
        // must not borrow `self` across the model mutation.
        let dirty = if preview {
            self.active_pane_dirty_tabs(cx)
        } else {
            Vec::new()
        };
        // #228: when a sidebar-originated preview replaces the previous
        // preview tab, dropping the old view can release GPUI's window focus.
        // Snapshot Explorer focus so we can restore it after the swap.
        let keep_explorer_focus = focus == OpenFocusPolicy::Unchanged
            && gpui::Focusable::focus_handle(self.explorer.read(cx), cx).is_focused(w);
        match self
            .state
            .try_append_to_active(resource.clone(), preview, &|id| dirty.contains(&id))
        {
            Ok((_id, replaced)) => {
                if let Some((old_tab, verdict)) = replaced {
                    self.apply_removed_verdict(Some(old_tab), verdict);
                }
            }
            Err(doomed) => {
                self.prompt_replace_dirty_preview(
                    doomed,
                    PendingOpen::Add {
                        resource,
                        focus,
                        reveal,
                    },
                    w,
                    cx,
                );
                return;
            }
        }
        self.inspected.on_tab_activated();
        if !self.inspected.is_pinned() {
            self.inspected_multi = None;
        }
        self.focus_current_inner(focus, reveal, w, cx);
        if keep_explorer_focus {
            let explorer_handle = gpui::Focusable::focus_handle(self.explorer.read(cx), cx);
            if !explorer_handle.is_focused(w) {
                w.focus(&explorer_handle, cx);
            }
        }
    }

    /// Re-run the open a refused dirty-preview replacement deferred to the
    /// close prompt. It re-enters its guarded entry path, so a
    /// consented close that still leaves another dirty preview prompts again
    /// instead of dropping it.
    fn run_pending_open(&mut self, pending: PendingOpen, w: &mut Window, cx: &mut Context<Self>) {
        match pending {
            PendingOpen::Add {
                resource,
                focus,
                reveal,
            } => {
                // A refusal only happens for preview opens; re-add as one.
                self.add_with_policies(resource, true, focus, reveal, w, cx);
            }
        }
    }

    /// The model refused to replace the pane's dirty preview tab (unsaved
    /// viewer edits). Run the ordinary close prompt for it: Save or Discard
    /// close the tab exactly like an ordinary close (closed-tab capture
    /// included) and then run the deferred open; Cancel abandons the open
    /// with the tab and its edits untouched.
    pub(super) fn prompt_replace_dirty_preview(
        &mut self,
        doomed: Id,
        pending: PendingOpen,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let answer = w.prompt(
            PromptLevel::Warning,
            "Save changes before closing?",
            Some(&self.title(doomed, cx)),
            &["Save", "Cancel", "Discard"],
            cx,
        );
        cx.spawn_in(w, async move |weak, cx| {
            let Ok(choice) = answer.await else {
                return;
            };
            let _ = weak.update_in(cx, |this, w, cx| {
                if this.state.tab(doomed).is_none() {
                    // Closed by other means while the prompt was up.
                    this.run_pending_open(pending, w, cx);
                    return;
                }
                match choice {
                    0 => this.save_doomed_then_open(doomed, pending, w, cx),
                    2 => {
                        this.finish_close(doomed, w, cx);
                        this.run_pending_open(pending, w, cx);
                    }
                    _ => {} // Cancel: keep the tab and its unsaved edits.
                }
            });
        })
        .detach();
    }

    /// The Save arm of the refused-replacement prompt. Editable viewers save
    /// through `TabView::save_edits` (the write runs on the background
    /// executor): close only on Ok — exactly like the ordinary close prompt —
    /// then run the deferred open; a failed write (already reported as a
    /// toast) keeps the tab and abandons the open. Editors save
    /// synchronously through `save`, so save, close and open run inline; a
    /// failed save keeps the tab and abandons the open the same way.
    fn save_doomed_then_open(
        &mut self,
        doomed: Id,
        pending: PendingOpen,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(task) = self.views.get(&doomed).and_then(|v| v.save_edits(cx)) {
            cx.spawn_in(w, async move |weak, cx| {
                let result = task.await;
                let _ = weak.update_in(cx, |this, w, cx| match result {
                    Ok(()) => {
                        if this.state.tab(doomed).is_some() && this.dirty(doomed, cx) {
                            this.report_toast("Newer edits kept open", cx);
                            return;
                        }
                        if this.state.tab(doomed).is_some() {
                            this.finish_close(doomed, w, cx);
                        }
                        this.run_pending_open(pending, w, cx);
                    }
                    Err(error) => this.report_failure(error, cx),
                });
            })
            .detach();
            return;
        }
        self.save(doomed, false, false, w, cx).detach();
        if !self.dirty(doomed, cx) {
            self.finish_close(doomed, w, cx);
            self.run_pending_open(pending, w, cx);
        }
    }

    pub(super) fn open_paths(
        &mut self,
        paths: Vec<PathBuf>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for path in paths {
            if path.is_dir() && omni_core::bundles::resolve_lpdf_bundle(&path).is_none() {
                self.state.set_explorer(true);
                self.explorer.update(cx, |e, cx| {
                    e.add_root(
                        omni_core::file_ops::canonical(&path).unwrap_or_else(|_| path.clone()),
                        cx,
                    )
                });
            }
            self.open_path(path, false, w, cx);
        }
    }

    /// Explorer tree click: enter `path` in the active pane without touching
    /// other panes. Reuses the pane's directory tab, replaces an empty scratch
    /// editor, or opens a directory tab beside the document.
    pub(super) fn navigate_explorer(
        &mut self,
        path: PathBuf,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let path = omni_core::file_ops::canonical(&path).unwrap_or(path);
        if !path.is_dir() || omni_core::bundles::resolve_lpdf_bundle(&path).is_some() {
            self.open_path(path, false, w, cx);
            return;
        }
        let pane = self.state.active();
        if let Some((_target_pane, id)) = self.state.directory_tab_to_reuse() {
            // Activating materializes the view if the tab was not visible yet.
            self.activate(id, w, cx);
            if let Some(files) = self.views.get(&id).and_then(|v| v.as_directory()) {
                // Navigating a reused tab to a different folder is a new
                // open of that folder; the tab's own drill-down path also
                // records through Navigated, so this only fires for the
                // tree-click navigation (where the tab has not moved yet).
                if files.read(cx).directory().as_ref() != Some(&path) {
                    self.state.record_recent(&path);
                    files.update(cx, |files, cx| files.navigate(path, cx));
                }
            }
            return;
        }
        let active = self.state.layout().pane(pane).active;
        // Both creation branches are user-initiated folder opens and
        // record.
        self.state.record_recent(&path);
        if self.scratch_tab(active, cx) {
            let id = self.insert(Resource::Directory(path), false);
            let verdict = self.state.replace_tab(active, id);
            self.apply_removed_verdict(Some(active), verdict);
            self.focus_current_if_interactive(w, cx);
        } else {
            self.add(Resource::Directory(path), false, w, cx);
        }
    }

    /// An empty, unmodified, unpinned scratch editor shown by exactly one tab.
    pub(super) fn scratch_tab(&self, id: Id, cx: &App) -> bool {
        matches!(&self.state.tabs()[&id], Tab {
            resource: Resource::Editor(doc),
            pinned: false,
            ..
        } if self.state.docs()[doc].path.is_none()
            && self.state.docs()[doc].recovery.as_ref().is_none_or(|(text, _)| text.is_empty())
            && !self.dirty(id, cx)
            && self.state.tabs().values().filter(|tab| tab.resource == Resource::Editor(*doc)).count() == 1)
    }

    /// Turn a preview tab permanent so later edits, drags or pins keep it.
    pub(super) fn promote(&mut self, id: Id, cx: &mut Context<Self>) {
        self.state.promote_preview(id);
        self.changed(cx);
    }

    pub(super) fn open_path(
        &mut self,
        path: PathBuf,
        preview: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_path_with_policies(
            path,
            preview,
            OpenFocusPolicy::Interactive,
            OpenRevealPolicy::Reveal,
            None,
            w,
            cx,
        );
    }

    /// Sidebar-originated open (#228): previews (preview tab replacement,
    /// already-open activation) or opens permanently while keeping Explorer
    /// keyboard focus unchanged and skipping the sidebar reveal/refresh.
    /// Reuses the same canonicalization, already-open lookup, resource
    /// classification and insertion path as an ordinary open.
    pub(super) fn open_from_sidebar(
        &mut self,
        path: PathBuf,
        preview: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_path_with_policies(
            path,
            preview,
            OpenFocusPolicy::Unchanged,
            OpenRevealPolicy::Skip,
            None,
            w,
            cx,
        );
    }

    /// `recovery` seeds the reopened editor's document with
    /// recovery-protected draft content (discarded-dirty reopen): the view
    /// builds from it instead of the disk text, and saving stays explicit.
    fn open_path_with_recovery(
        &mut self,
        path: PathBuf,
        preview: bool,
        recovery: Option<(String, String)>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_path_with_policies(
            path,
            preview,
            OpenFocusPolicy::Interactive,
            OpenRevealPolicy::Reveal,
            recovery,
            w,
            cx,
        );
    }

    /// The single path-open seam (#228): canonicalization, already-open
    /// lookup, resource classification and insertion are shared; callers
    /// pick the focus and reveal policies.
    fn open_path_with_policies(
        &mut self,
        path: PathBuf,
        preview: bool,
        focus: OpenFocusPolicy,
        reveal: OpenRevealPolicy,
        recovery: Option<(String, String)>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut _t = omni_core::workflow::span("tab_open");
        let path = omni_core::file_ops::canonical(&path).unwrap_or(path);
        // Capture the span fields before classification moves the values.
        let open_ext = omni_core::workflow::path_ext(&path);
        let open_recovery = recovery.is_some();
        // An LPDF bundle opens as its localized PDF (#435), so that file
        // identifies an already-open bundle tab.
        let bundle_pdf = omni_core::bundles::resolve_lpdf_bundle(&path);
        // Already open: activate instead of duplicating; a non-preview open
        // clears the existing tab's preview flag (model work). A draft needs
        // an editor, so a viewer of the same file is no place for it.
        let open = match &recovery {
            Some(_) => self.state.editor_for_path(&path),
            None => self
                .state
                .tab_for_path(bundle_pdf.as_deref().unwrap_or(&path)),
        };
        if let Some(id) = open {
            if !preview {
                self.state.clear_preview(id);
            }
            self.activate_with_policies(id, focus, reveal, w, cx);
            return;
        }
        // A new open of any kind — editor, media or directory — records.
        self.state.record_recent(&path);
        let resource = if let Some(recovery) = recovery {
            // Reopening a discarded editor draft must win over suffix and
            // content detection, including Markdown and changed binary files.
            let doc = self.state.create_document(path);
            self.state.set_doc_recovery(doc, Some(recovery));
            Resource::Editor(doc)
        } else if let Some(pdf) = bundle_pdf {
            // Apple Localized PDF bundles (#435) resolve their best-matching
            // localized PDF (system locale → English → first available) and
            // open read-only in the PDF viewer.
            Resource::Media {
                path: pdf,
                state: MediaState::for_kind(omni_core::viewer::ViewerKind::Pdf),
            }
        } else if path.is_dir() {
            Resource::Directory(path)
        } else {
            use omni_core::viewer::{FileRoute, file_route};
            match file_route(&path) {
                FileRoute::Paged => Resource::File(path),
                FileRoute::Viewer(omni_core::ViewerKind::Model3d) => Resource::Media {
                    path,
                    state: self.settings.model3d.initial_state(),
                },
                FileRoute::Viewer(kind) => Resource::Media {
                    path,
                    state: MediaState::for_kind(kind),
                },
                FileRoute::Editor => Resource::Editor(self.state.create_document(path)),
            }
        };
        let current = self.state.current();
        if let Some(span) = _t.as_mut() {
            span.set_field("kind", resource_kind(&resource));
            span.set_field("ext", open_ext);
            if open_recovery {
                span.set_field("recovery", "true");
            }
        }
        // The emptiness judgment (live buffer inspection) stays in the
        // shell; the replacement itself is shared model removal semantics.
        let replace = !preview && self.scratch_tab(current, cx);
        if replace {
            // Drop the replaced scratch's view alongside the model swap.
            let tab = self.state.insert_tab(resource, false);
            let verdict = self.state.replace_tab(current, tab);
            self.apply_removed_verdict(Some(current), verdict);
            self.inspected.on_tab_activated();
            if !self.inspected.is_pinned() {
                self.inspected_multi = None;
            }
            self.focus_current_inner(focus, reveal, w, cx);
        } else {
            self.add_with_policies(resource, preview, focus, reveal, w, cx)
        }
    }

    /// Every open editor view of this document, regardless of which pane
    /// or split hosts it — the one document-view scan in the codebase.
    pub(super) fn editor_views_of(&self, doc: Id) -> Vec<Entity<EditorState>> {
        self.views
            .iter()
            .filter_map(|(&id, view)| {
                if self
                    .state
                    .tab(id)
                    .is_some_and(|tab| tab.resource == Resource::Editor(doc))
                {
                    if let Some(input) = view.as_editor() {
                        return Some(input.clone());
                    }
                }
                None
            })
            .collect()
    }

    pub(super) fn path(&self, id: Id) -> Option<&PathBuf> {
        match &self.state.tabs()[&id].resource {
            Resource::Editor(d) => self.state.docs()[d].path.as_ref(),
            Resource::Directory(p) | Resource::File(p) | Resource::Media { path: p, .. } => Some(p),
            _ => None,
        }
    }

    /// The active tab's filesystem path for Copy Path purposes: a terminal
    /// tab is pathless even though its shell has a working directory, and so
    /// is an unsaved import, whose staged file is internal storage.
    pub(super) fn copyable_active_path(&self, id: Id) -> Option<&PathBuf> {
        match &self.state.tabs()[&id].resource {
            Resource::Terminal(_) => None,
            _ if self.is_import(id) => None,
            _ => self.path(id),
        }
    }

    /// Whether `id` is an unsaved import (#460): a tab over a staged file,
    /// dirty until Save As gives it a path of the user's own.
    pub(super) fn is_import(&self, id: Id) -> bool {
        matches!(
            self.state.tab(id).map(|tab| &tab.resource),
            Some(Resource::Media { path, .. }) if omni_core::clipboard_import::is_staged(path)
        )
    }

    /// The Explorer surface currently holding keyboard focus: the active
    /// directory tab's Files view, else the sidebar tree when visible.
    pub(super) fn focused_files(&self, w: &Window, cx: &App) -> Option<Entity<Files>> {
        if let Some(dir) = self
            .views
            .get(&self.state.current())
            .and_then(|v| v.as_directory())
            .cloned()
            && gpui::Focusable::focus_handle(dir.read(cx), cx).is_focused(w)
        {
            return Some(dir);
        }
        if self.state.explorer()
            && gpui::Focusable::focus_handle(self.explorer.read(cx), cx).is_focused(w)
        {
            return Some(self.explorer.clone());
        }
        None
    }

    /// The Files surface the `ExplorerSelection` commands act on, resolving
    /// exactly what the dispatch arms do: a focused directory tab's Files
    /// view first, else the visible sidebar Explorer. Shared verbatim by
    /// dispatch (`DeleteFile`, `Duplicate`, `GetInfo`) and the palette gate
    /// so the two can never drift.
    pub(super) fn selection_files(&self, w: &Window, cx: &App) -> Option<Entity<Files>> {
        self.views
            .get(&self.state.current())
            .and_then(|v| v.as_directory())
            .filter(|dir| {
                // While the palette holds focus, the surface remembered at
                // open time still counts as focused (#494).
                gpui::Focusable::focus_handle(dir.read(cx), cx).is_focused(w)
                    || self.palette_files_focus.as_ref() == Some(*dir)
            })
            .cloned()
            .or_else(|| self.state.explorer().then(|| self.explorer.clone()))
    }

    /// The Files surface creation and Paste act on, with no selection
    /// required: [`Self::selection_files`], else the active directory tab.
    /// Shared by dispatch and the palette's `FilesSurface` gate.
    pub(super) fn files_surface(&self, w: &Window, cx: &App) -> Option<Entity<Files>> {
        self.selection_files(w, cx).or_else(|| {
            self.views
                .get(&self.state.current())
                .and_then(|v| v.as_directory())
                .cloned()
        })
    }

    /// Gather the live copy-path inputs and run the GPUI-free resolver.
    pub(super) fn resolve_copy_targets(&self, w: &Window, cx: &App) -> Vec<PathBuf> {
        let focused = self
            .focused_files(w, cx)
            .or_else(|| self.palette_files_focus.clone());
        let directory = self
            .views
            .get(&self.state.current())
            .and_then(|v| v.as_directory())
            .cloned();
        // #335: the multi-selection flows through `directory_selection`; the
        // single-path focused slot is suppressed when it would just mirror
        // the focused directory tab (it outranks the slice in the resolver).
        let focused_is_directory = focused.as_ref() == directory.as_ref();
        let focused_selection = if focused_is_directory {
            None
        } else {
            focused
                .as_ref()
                .and_then(|files| files.read(cx).selected().map(Path::to_owned))
        };
        let directory_selection: Vec<PathBuf> = directory
            .as_ref()
            .map(|dir| dir.read(cx).selected_paths())
            .unwrap_or_default();
        let active_path = self.copyable_active_path(self.state.current()).cloned();
        let explorer_selection = if self.state.explorer() {
            self.explorer.read(cx).selected().map(Path::to_owned)
        } else {
            None
        };
        crate::copy_target::resolve_copy_targets(crate::copy_target::CopyTargetInput {
            focused_selection: focused_selection.as_deref(),
            directory_selection: &directory_selection,
            active_path: active_path.as_deref(),
            explorer_selection: explorer_selection.as_deref(),
        })
    }

    /// Gather the live external-handoff inputs (#321) and run the GPUI-free
    /// resolver: focused Explorer surface's selection, the active directory
    /// tab's selection (falling back to its current folder), the active
    /// tab's filesystem path, then a visible Explorer selection.
    pub(super) fn resolve_file_targets(
        &self,
        w: &Window,
        cx: &App,
    ) -> Vec<crate::file_target::FileTarget> {
        let focused = self
            .focused_files(w, cx)
            .or_else(|| self.palette_files_focus.clone());
        let directory = self
            .views
            .get(&self.state.current())
            .and_then(|v| v.as_directory())
            .cloned();
        // #335: as in `resolve_copy_targets`, keep the single-path focused
        // slot from mirroring the focused directory tab's multi-selection.
        let focused_is_directory = focused.as_ref() == directory.as_ref();
        let focused_selection = if focused_is_directory {
            None
        } else {
            focused
                .as_ref()
                .and_then(|files| files.read(cx).selected().map(Path::to_owned))
        };
        let directory_selection: Vec<PathBuf> = directory
            .as_ref()
            .map(|dir| dir.read(cx).selected_paths())
            .unwrap_or_default();
        let directory_folder = directory.as_ref().and_then(|dir| dir.read(cx).directory());
        let active_path = self.copyable_active_path(self.state.current()).cloned();
        let explorer_selection = if self.state.explorer() {
            self.explorer.read(cx).selected().map(Path::to_owned)
        } else {
            None
        };
        crate::file_target::resolve_file_targets(crate::file_target::FileTargetInput {
            focused_selection: focused_selection.as_deref(),
            directory_selection: &directory_selection,
            directory_folder: directory_folder.as_deref(),
            active_path: active_path.as_deref(),
            explorer_selection: explorer_selection.as_deref(),
        })
    }

    pub(super) fn cwd(&self, cx: &App) -> PathBuf {
        let id = self.state.current();
        if let Some(t) = self.views.get(&id).and_then(|v| v.as_terminal()) {
            return t.read(cx).cwd();
        }
        self.copyable_active_path(id)
            .map(|p| {
                if p.is_dir() {
                    p.clone()
                } else {
                    p.parent().unwrap_or(p).to_owned()
                }
            })
            .or_else(|| self.explorer.read(cx).roots().first().cloned())
            // Default working directory rides the shared fallback chain
            // (#316): remembered last folder, then Downloads, then Home.
            .or_else(crate::files::fallback_folder)
            .unwrap_or_else(home)
    }

    pub(super) fn title(&self, id: Id, cx: &App) -> String {
        if let Some(Resource::Media {
            path,
            state: MediaState::Compare { other },
        }) = self.state.tab(id).map(|tab| &tab.resource)
        {
            return format!("{} ↔ {}", name(path), name(other));
        }
        if let Some(p) = self.path(id) {
            return name(p);
        }
        if let Some(title) = self.views.get(&id).and_then(|v| v.live_title(cx)) {
            return title;
        }
        match &self.state.tabs()[&id].resource {
            Resource::Editor(d) => format!("Untitled {}", self.state.docs()[d].number),
            Resource::Browser(s) => s.clone(),
            _ => "Terminal".into(),
        }
    }

    pub(super) fn duplicate(&self, cx: &App) -> Resource {
        let id = self.state.current();
        self.views
            .get(&id)
            .and_then(|v| v.live_resource(cx))
            .unwrap_or_else(|| self.state.tabs()[&id].resource.clone())
    }

    pub(super) fn split(
        &mut self,
        vertical: bool,
        before: bool,
        source: Option<Id>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dest = self.state.active();
        // Duplicate decisions need live views (shell work); the layout
        // mutation, ids and activation are model work.
        let id = if let Some(id) = source {
            id
        } else {
            self.insert(self.duplicate(cx), false)
        };
        let Some((_pane, _divider)) = self.state.split_pane(dest, id, vertical, before) else {
            return;
        };
        // Zen survives splits: the render-time collapse follows the
        // window's active pane.
        self.focus_current(w, cx);
    }

    pub(super) fn sort_pins(&mut self) {
        let places = |state: &Session| -> Vec<(Id, Option<usize>)> {
            state
                .layout()
                .panes()
                .iter()
                .map(|pane| {
                    (
                        pane.id,
                        pane.tabs.iter().position(|&tab| tab == pane.active),
                    )
                })
                .collect()
        };
        let before = places(&self.state);
        self.state.sort_tabs_pin_aware();
        for (before, after) in before.into_iter().zip(places(&self.state)) {
            if before != after {
                self.forget_tab_frames(after.0);
            }
        }
    }

    /// Activate a pane by its own id — the intent-named pane-level path
    /// for keyboard focus navigation, where the model hands back pane ids
    /// (the tab-id path is `activate`). Activates the pane's active tab
    /// through the model and focuses it like mouse activation.
    pub(super) fn activate_pane(&mut self, pane: Id, w: &mut Window, cx: &mut Context<Self>) {
        if !self.state.focus_pane(pane) {
            return;
        }
        self.focus_current(w, cx);
    }

    /// Every text transform rides this path: resolve the active editor's
    /// buffer and selection (UTF-16 offsets converted to bytes), apply the
    /// pure transform, and land the result through the shared single-undo
    /// rewrite. Inert outside editors; a no-op transform costs nothing; a
    /// missing buffer (oversized or unmaterialized) is skipped with a
    /// transient note; a strict failure reports its reason transiently.
    pub(super) fn apply_transform(
        &mut self,
        success: &'static str,
        transform: impl Fn(
            &str,
            Option<(usize, usize)>,
        ) -> Result<String, omni_core::transforms::TransformError>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use gpui::EntityInputHandler;
        let current = self.state.current();
        let Some(Resource::Editor(doc)) = self.state.tab(current).map(|t| t.resource.clone())
        else {
            return;
        };
        let Some(text) = self.editor_text(doc) else {
            self.report_toast("This buffer is not editable as text", cx);
            return;
        };
        // The 16 MiB editor cap also guards transforms: a pasted
        // oversized buffer skips instead of transforming.
        if omni_core::buffers::exceeds_transform_cap(text.len()) {
            self.report_toast(
                "This buffer is too large to transform (the 16 MiB editor cap applies)",
                cx,
            );
            return;
        }
        // The active editor's selection, reported in UTF-16 offsets.
        let range = if let Some(input) = self.views.get(&current).and_then(|v| v.as_editor()) {
            input.update(cx, |input, cx| {
                input
                    .selected_text_range(true, w, cx)
                    .map(|selection| {
                        let value = input.value().to_string();
                        (
                            omni_core::buffers::utf16_offset_to_byte(&value, selection.range.start),
                            omni_core::buffers::utf16_offset_to_byte(&value, selection.range.end),
                        )
                    })
                    .filter(|(start, end)| start < end)
            })
        } else {
            None
        };
        let transformed = match transform(&text, range) {
            Ok(transformed) => transformed,
            Err(error) => {
                let logged = format!("{success} failed");
                self.report_private_failure(format!("{logged}: {error}"), &logged, cx);
                return;
            }
        };
        if transformed == text {
            // No-op transform: no undo entry, no dirty state.
            return;
        }
        self.rewrite_editor_buffer(doc, transformed, w, cx);
        self.report_toast(success, cx);
    }

    /// Whether `tab`'s editor wraps long lines (#733). Wrapping is runtime
    /// state of a tab that starts on, so a tab without an entry wraps, and
    /// nothing about it is ever persisted.
    pub(crate) fn tab_wrapped(&self, tab: Id) -> bool {
        self.tab_wrap.get(&tab).copied().unwrap_or(true)
    }

    /// The JSON gate languages for `doc`: the pathed derivation, except
    /// that an untitled scratchpad whose buffer content sniffs as JSON
    /// (first non-whitespace character `{` or `[`) counts as JSON on
    /// content alone. A linked tree keeps its source action during invalid edits.
    pub(super) fn json_gate_languages(&self, doc: Id) -> (String, String) {
        let pathed = self.editor_language(doc);
        let sniffs = self.state.docs()[&doc].path.is_none()
            && self.buffers.revision(doc).is_some_and(|revision| {
                self.command_gate_cache
                    .borrow_mut()
                    .json_sniffs(doc, revision, || {
                        self.buffers
                            .text(doc)
                            .is_some_and(omni_core::buffers::json_content_sniffs)
                    })
            });
        if sniffs || (self.state.docs()[&doc].path.is_none() && self.json_split_of(doc)) {
            ("json".to_owned(), pathed)
        } else {
            (pathed.clone(), pathed)
        }
    }

    /// Keyboard focus navigation: move to the pane adjacent in
    /// `direction` via the model's directional neighbor lookup. A Zen
    /// pane escapes to the restored layout when a neighbor exists; without
    /// one the command is a silent no-op.
    pub(super) fn focus_directional(
        &mut self,
        direction: Direction,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane = self.state.active();
        let Some(target) = self.state.layout().neighbor(pane, direction) else {
            return;
        };
        self.exit_zen();
        self.activate_pane(target, w, cx);
    }

    /// Cyclic focus navigation over the window's pane order. Wraps at both
    /// ends; in a single-pane window the wrap lands on the same pane and
    /// the command is a silent no-op.
    pub(super) fn focus_cyclic(&mut self, forward: bool, w: &mut Window, cx: &mut Context<Self>) {
        let pane = self.state.active();
        let target = if forward {
            self.state.layout().cyclic_next(pane)
        } else {
            self.state.layout().cyclic_previous(pane)
        };
        let Some(target) = target.filter(|target| *target != pane) else {
            return;
        };
        self.exit_zen();
        self.activate_pane(target, w, cx);
    }

    /// Push a transient report onto the window's toast stack and arm its
    /// lifetime timer.
    pub(super) fn report_toast(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        self.toasts.push(text, crate::epoch_ms());
        self.arm_toast_expiry(omni_core::ToastStack::LIFETIME_MS, cx);
        cx.notify();
    }

    /// [`Self::report_toast`] for a failure that needs attention. Its first
    /// line is logged; [`Self::report_private_failure`] is for text that
    /// quotes a document there.
    pub(super) fn report_failure(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        let text = text.into();
        let logged = omni_core::observability::first_line(&text);
        self.report_private_failure(text, &logged, cx);
    }

    /// [`Self::report_failure`], logging `logged` in place of the text.
    pub(super) fn report_private_failure(
        &mut self,
        text: impl Into<String>,
        logged: &str,
        cx: &mut Context<Self>,
    ) {
        omni_core::observability::error("omni_pane::workspace", "failure_toast", logged, None);
        self.toasts.push_failure(text, crate::epoch_ms());
        self.arm_toast_expiry(omni_core::ToastStack::LIFETIME_MS, cx);
        cx.notify();
    }

    /// Push a toast carrying a clickable action (label + typed payload)
    /// with its own lifetime.
    pub(super) fn report_toast_action(
        &mut self,
        text: impl Into<String>,
        action_label: &str,
        action: omni_core::ToastAction,
        lifetime_ms: u64,
        cx: &mut Context<Self>,
    ) {
        self.toasts.push_with_action(
            text,
            Some(action_label),
            Some(action),
            lifetime_ms,
            crate::epoch_ms(),
        );
        self.arm_toast_expiry(lifetime_ms, cx);
        cx.notify();
    }

    fn arm_toast_expiry(&self, lifetime_ms: u64, cx: &mut Context<Self>) {
        let lifetime = Duration::from_millis(lifetime_ms);
        cx.spawn(async move |weak, cx| {
            cx.background_executor().timer(lifetime).await;
            let _ = weak.update(cx, |this, cx| {
                this.toasts.expire(crate::epoch_ms());
                cx.notify();
            });
        })
        .detach();
    }

    /// A toast action button was clicked: dismiss the pill and run its
    /// action. Undo dispatches to every Explorer surface — the one holding
    /// the matching undo entry restores the item to its original location.
    pub(super) fn run_toast_action(
        &mut self,
        toast_id: u64,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let action = self
            .toasts
            .toasts()
            .iter()
            .find(|toast| toast.id == toast_id)
            .and_then(|toast| toast.action.clone());
        self.toasts.dismiss(toast_id);
        if action == Some(omni_core::ToastAction::ShowUpdate) {
            self.show_update_dialog(w, cx);
        } else if let Some(omni_core::ToastAction::Undo(undo_id)) = action {
            self.explorer
                .update(cx, |files, cx| files.undo_by_id(undo_id, cx));
            for view in self.views.values() {
                if let Some(files) = view.as_directory() {
                    files.update(cx, |files, cx| files.undo_by_id(undo_id, cx));
                }
            }
        }
        cx.notify();
    }

    /// Leave Zen, restoring the snapshotted sidebar visibility. A no-op
    /// when Zen is off.
    pub(super) fn exit_zen(&mut self) {
        self.state.exit_zen(&mut self.zen);
    }

    fn remove(&mut self, id: Id) {
        let verdict = self.state.close_tab(id);
        // The shell does only what only it can: drop the removed tab's view
        // and release orphaned buffers.
        self.apply_removed_verdict(Some(id), verdict);
        // Zen survives pane closes: the collapse retargets the window's
        // active pane at render time.
    }

    /// True when closing `id` would discard unsaved content: it is the
    /// last view of a dirty resource.
    fn close_dirty(&self, id: Id, cx: &App) -> bool {
        // A duplicated import (#460) may show another page or zoom; the
        // staged file is what closing would discard.
        let import = self.is_import(id).then(|| self.path(id)).flatten();
        let last = self
            .state
            .tabs()
            .iter()
            .filter(|(other, t)| match import {
                Some(staged) => self.path(**other) == Some(staged),
                None => t.resource == self.state.tabs()[&id].resource,
            })
            .count()
            == 1;
        last && self.dirty(id, cx)
    }

    /// True when closing `id` must go through a confirmation prompt: it is
    /// the last view of a dirty resource, or it runs a busy process.
    fn close_protected(&self, id: Id, cx: &App) -> bool {
        self.close_dirty(id, cx) || self.views.get(&id).is_some_and(|v| v.is_busy(cx))
    }

    pub(super) fn close(&mut self, id: Id, w: &mut Window, cx: &mut Context<Self>) {
        let dirty = self.close_dirty(id, cx);
        let busy = self.views.get(&id).is_some_and(|v| v.is_busy(cx));
        if dirty || busy {
            let options = if dirty {
                vec!["Save", "Cancel", "Discard"]
            } else {
                vec!["Terminate", "Cancel"]
            };
            let answer = w.prompt(
                PromptLevel::Warning,
                if dirty {
                    "Save changes before closing?"
                } else {
                    "Terminate the running process?"
                },
                Some(&self.title(id, cx)),
                &options,
                cx,
            );
            cx.spawn_in(w, async move |weak, cx| {
                let Ok(choice) = answer.await else { return };
                let _ = weak.update_in(cx, |this, w, cx| {
                    if this.state.tab(id).is_none() {
                        return;
                    }
                    match choice {
                        0 if dirty => this.save_then_close(id, w, cx).detach(),
                        0 | 2 => this.finish_close(id, w, cx),
                        _ => {}
                    }
                });
            })
            .detach();
        } else {
            self.finish_close(id, w, cx)
        }
    }

    /// Save `id` for a close prompt and close it once saved. The task ends
    /// when any Save panel or overwrite question is answered, so a next
    /// prompt never joins it.
    fn save_then_close(
        &mut self,
        id: Id,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Task<()> {
        let scratch = match self.state.tab(id).map(|tab| &tab.resource) {
            Some(&Resource::Editor(doc)) => {
                self.path(id).is_none().then(|| (doc, self.title(id, cx)))
            }
            _ => None,
        };
        if scratch.is_none() && !self.is_import(id) {
            return self.save(id, false, true, w, cx);
        }
        // The panel covers a tab the user can see, whichever was in front.
        let before = self.state.current();
        if before != id {
            self.activate(id, w, cx);
        }
        let saved = match scratch {
            Some((doc, title)) => {
                let answer = crate::file_dialog::new_path(cx, &home(), Some(&title));
                cx.spawn_in(w, async move |weak, cx| {
                    if let Ok(Ok(Some(path))) = answer.await {
                        let written = weak.update_in(cx, |this, w, cx| {
                            this.save_scratch_and_close(id, doc, path, w, cx)
                        });
                        if let Ok(written) = written {
                            written.await;
                        }
                    }
                })
            }
            None => self.save_import(id, true, w, cx),
        };
        cx.spawn_in(w, async move |weak, cx| {
            saved.await;
            let _ = weak.update_in(cx, |this, w, cx| {
                if before != id && this.state.tab(before).is_some() {
                    this.activate(before, w, cx);
                }
            });
        })
    }

    /// Batch close for Close Others / Close Tabs to the Right. Clean
    /// targets close immediately; each protected target prompts one at a
    /// time, waiting for the previous prompt's answer before presenting
    /// the next, because two AppKit sheets on one window back-to-back
    /// raise an exception or lose the second prompt.
    pub(super) fn close_many(&mut self, targets: Vec<Id>, w: &mut Window, cx: &mut Context<Self>) {
        let mut queue: std::collections::VecDeque<Id> = targets
            .into_iter()
            .filter(|id| self.state.tab(*id).is_some())
            .collect();
        while let Some(&id) = queue.front() {
            if self.close_protected(id, cx) {
                break;
            }
            queue.pop_front();
            self.finish_close(id, w, cx);
        }
        if queue.is_empty() {
            return;
        }
        cx.spawn_in(w, async move |weak, cx| {
            while let Some(id) = queue.pop_front() {
                let Ok(Some((dirty, answer))) = weak.update_in(cx, |this, w, cx| {
                    // The tab may have been closed by another means while
                    // an earlier prompt in this batch was answered.
                    if this.state.tab(id).is_none() || !this.close_protected(id, cx) {
                        return None;
                    }
                    let dirty = this.close_dirty(id, cx);
                    let options = if dirty {
                        vec!["Save", "Cancel", "Discard"]
                    } else {
                        vec!["Terminate", "Cancel"]
                    };
                    let answer = w.prompt(
                        PromptLevel::Warning,
                        if dirty {
                            "Save changes before closing?"
                        } else {
                            "Terminate the running process?"
                        },
                        Some(&this.title(id, cx)),
                        &options,
                        cx,
                    );
                    Some((dirty, answer))
                }) else {
                    return;
                };
                let Ok(choice) = answer.await else { return };
                let saving = weak.update_in(cx, |this, w, cx| {
                    this.state.tab(id)?;
                    match choice {
                        0 if dirty => return Some(this.save_then_close(id, w, cx)),
                        0 | 2 => this.finish_close(id, w, cx),
                        _ => {}
                    }
                    None
                });
                if let Ok(Some(saving)) = saving {
                    saving.await;
                }
            }
        })
        .detach();
    }

    /// #460: the staged paths backing unsaved clipboard imports, for tests.
    #[cfg(test)]
    pub(super) fn clipboard_import_paths(&self) -> Vec<PathBuf> {
        let mut paths: Vec<PathBuf> = self
            .state
            .tabs()
            .keys()
            .filter(|id| self.is_import(**id))
            .filter_map(|id| self.path(*id).cloned())
            .collect();
        paths.sort();
        paths
    }

    pub(super) fn finish_close(&mut self, id: Id, w: &mut Window, cx: &mut Context<Self>) {
        self.close_unfocused(id, w, cx);
        self.focus_current(w, cx);
    }

    /// Close the tabs on a file the Explorer moved to the Trash, except those
    /// holding unsaved work. A file list keeps the keyboard.
    fn close_removed(&mut self, removed: &Path, w: &mut Window, cx: &mut Context<Self>) {
        let ids: Vec<Id> = self
            .state
            .tabs()
            .iter()
            .filter(|(_, tab)| !matches!(tab.resource, Resource::Directory(_)))
            .map(|(&id, _)| id)
            .filter(|&id| self.path(id).is_some_and(|path| path.starts_with(removed)))
            .filter(|&id| !self.dirty(id, cx))
            .collect();
        if ids.is_empty() {
            return;
        }
        for id in ids {
            self.close_unfocused(id, w, cx);
        }
        if self.focused_files(w, cx).is_some() {
            self.ensure_visible(w, cx);
        } else {
            self.focus_current(w, cx);
        }
    }

    fn close_unfocused(&mut self, id: Id, w: &mut Window, cx: &mut Context<Self>) {
        let mut _t = omni_core::workflow::span("tab_close");
        // #462: closing any tab in the deck leaves the slideshow, so the
        // restored layout never shows a stale presentation.
        if self.slideshow.active() && self.slideshow.note_tab_closed(id) {
            self.stop_slideshow(w, cx);
        }
        // #464: speech halts immediately when its tab closes.
        crate::speech::note_tab_closed(id);
        // #460: an unsaved import's staged file never outlives its last tab,
        // so there is nothing for Reopen Closed Tab to reopen. A saved
        // import is an ordinary file tab by now.
        let staged = self.is_import(id).then(|| self.path(id).cloned()).flatten();
        if staged.is_none() {
            self.capture_closed(id, cx);
        }
        self.remove(id);
        self.persist(cx);
        if let Some(staged) = staged {
            self.release_staged(&staged);
        }
    }

    /// Delete a staged file once no tab shows it. Runs after the session is
    /// persisted, so a crash in between can strand a file but never leave a
    /// restored tab without one.
    fn release_staged(&self, staged: &Path) {
        let shown = self
            .state
            .tabs()
            .keys()
            .any(|id| self.path(*id).is_some_and(|path| path == staged));
        if !shown {
            omni_core::clipboard_import::remove_staged(staged);
        }
    }

    /// New from Clipboard (#460): read the clipboard's image or PDF data,
    /// stage it, and open a new untitled tab over the staged file. The tab
    /// is registered as an unsaved import — dirty from birth, close-protected,
    /// promoted by Save As — until the user saves or discards it. An empty
    /// or incompatible clipboard leaves the workspace untouched with a
    /// transient pill.
    pub(super) fn new_from_clipboard(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some((flavor, bytes)) = crate::clipboard_import::clipboard_media() else {
            self.report_toast("Clipboard holds no image or PDF", cx);
            return;
        };
        let staged = match omni_core::clipboard_import::stage(flavor, &bytes) {
            Ok(staged) => staged,
            Err(error) => {
                self.report_failure(format!("Cannot stage clipboard content: {error}"), cx);
                return;
            }
        };
        self.open_staged_import(staged, w, cx);
    }

    /// Open a staged import (#460/#461) as a new untitled tab. Shared by
    /// the clipboard, screenshot, scanner and device paths. The staged path
    /// itself marks the tab unsaved ([`Self::is_import`]).
    fn open_staged_import(
        &mut self,
        staged: omni_core::clipboard_import::StagedImport,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let resource = Resource::Media {
            path: staged.path,
            state: MediaState::for_kind(staged.flavor.viewer_kind()),
        };
        self.add(resource, false, w, cx);
        self.changed(cx);
    }

    /// Take Screenshot (#461): gate honestly on Screen Recording
    /// permission (the system request fires only on invocation), then run
    /// `screencapture` off the main thread — the interactive Selection and
    /// Window modes block until the user finishes or cancels — and land a
    /// captured PNG in a staged, dirty, saveable tab like a clipboard
    /// import. A cancellation (Esc) opens nothing and raises nothing.
    pub(super) fn take_screenshot(
        &mut self,
        target: omni_core::device_import::CaptureTarget,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use omni_core::device_import::{ScreenCapturePermission, capture_permission_pill};
        if crate::device_import::preflight_screen_capture_permission()
            == ScreenCapturePermission::Denied
            && crate::device_import::request_screen_capture_permission()
                == ScreenCapturePermission::Denied
        {
            self.report_toast(capture_permission_pill(), cx);
            return;
        }
        // A unique capture output inside the staging directory; on
        // success the bytes restage under the Untitled convention and
        // this file never lingers.
        let output = omni_core::clipboard_import::staging_dir().join(format!(
            "omni-capture-{}-{}.png",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|since| since.as_nanos())
                .unwrap_or_default(),
        ));
        let capture_output = output.clone();
        let work = cx
            .background_executor()
            .spawn(async move { crate::device_import::capture_to_file(target, &capture_output) });
        cx.spawn_in(w, async move |weak, cx| {
            let result = work.await;
            let _ = weak.update_in(cx, |this, w, cx| {
                this.finish_screenshot(output, result, w, cx);
            });
        })
        .detach();
    }

    /// The capture outcome, back on the main thread: stage and open the
    /// tab on success, stay silent on a cancellation, raise the honest
    /// pill otherwise. The raw capture output never outlives this.
    fn finish_screenshot(
        &mut self,
        output: PathBuf,
        result: omni_core::device_import::CaptureResult,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match result {
            omni_core::device_import::CaptureResult::Captured => {
                match omni_core::device_import::import_file(&output) {
                    Ok(staged) => self.open_staged_import(staged, w, cx),
                    Err(error) => {
                        self.report_failure(format!("Cannot stage screenshot: {error}"), cx)
                    }
                }
            }
            // The user backed out of an interactive capture: no stray tab,
            // no error pill.
            omni_core::device_import::CaptureResult::Cancelled => {}
            omni_core::device_import::CaptureResult::Failed => {
                self.report_failure("Screenshot capture failed", cx);
            }
        }
        omni_core::clipboard_import::remove_staged(&output);
    }

    /// Start Speaking (#464): resolve the active tab's text — the editor
    /// selection when one exists, else the buffer; the active PDF page via
    /// PDFKit (deferred, main thread); the document, rendered-Markdown or
    /// EPUB-chapter text the tab already exposes — and start the local
    /// session. Surfaces the `Speakable` scope excludes never reach here;
    /// text-bearing surfaces with no readable text are quiet no-ops.
    pub(super) fn start_speaking(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        use gpui::EntityInputHandler as _;
        let current = self.state.current();
        let Some(tab) = self.state.tab(current).cloned() else {
            return;
        };
        match &tab.resource {
            Resource::Editor(doc) => {
                let selection = self
                    .views
                    .get(&current)
                    .and_then(|v| v.as_editor())
                    .and_then(|input| {
                        input.update(cx, |input, cx| {
                            input.selected_text_range(true, w, cx).map(|sel| {
                                let value = input.value().to_string();
                                let start = omni_core::buffers::utf16_offset_to_byte(
                                    &value,
                                    sel.range.start,
                                );
                                let end =
                                    omni_core::buffers::utf16_offset_to_byte(&value, sel.range.end);
                                (start < end).then(|| value[start..end].to_owned())
                            })
                        })
                    })
                    .flatten();
                let full = self.editor_text(*doc).unwrap_or_default();
                let Some(text) = omni_core::speech::speech_text(selection.as_deref(), &full) else {
                    return;
                };
                crate::speech::start_speaking(current, &text);
            }
            Resource::Media { path, state } => {
                if let MediaState::Pdf { page, .. } = state {
                    if let Some(crate::tab_view::TabView::Pdf(view)) = self.views.get(&current)
                        && let Some(selected) = view.update(cx, |view, _| view.selection_text())
                        && let Some(text) = omni_core::speech::speech_text(Some(&selected), "")
                    {
                        crate::speech::start_speaking(current, &text);
                        return;
                    }
                    // No active selection: fall back to the active page via
                    // PDFKit extraction deferred on the main thread.
                    let path = path.clone();
                    let page = *page;
                    cx.spawn_in(w, async move |weak, cx| {
                        let text = crate::speech::pdf_page_text(&path, page).unwrap_or_default();
                        let _ = weak.update(cx, |this, _cx| {
                            if this.state.tab(current).is_some() {
                                crate::speech::start_speaking(current, &text);
                            }
                        });
                    })
                    .detach();
                    return;
                }
                let kind = state.kind();
                if !omni_core::speech::speech_applies(false, Some(kind)) {
                    return;
                }
                let text = match self.views.get(&current) {
                    Some(crate::tab_view::TabView::Doc(view)) => {
                        view.update(cx, |view, cx| view.speech_text(w, cx))
                    }
                    Some(crate::tab_view::TabView::Markdown(view)) => view.read(cx).speech_text(),
                    Some(crate::tab_view::TabView::Epub(view)) => view.read(cx).speech_text(),
                    _ => None,
                };
                let Some(text) = text else { return };
                let Some(text) = omni_core::speech::speech_text(None, &text) else {
                    return;
                };
                crate::speech::start_speaking(current, &text);
            }
            _ => {}
        }
    }

    /// Share… (#464): hand the resolved file targets to the system
    /// `NSSharingServicePicker`. The `FileTarget` scope (every resolved
    /// target an existing regular file) already keeps the row off pathless
    /// unsaved tabs and folder selections; dispatch re-resolves exactly
    /// like Show in Finder, and the picker presents deferred with no GPUI
    /// App borrow held. No network call of our own — the system picker
    /// owns the sharing.
    pub(super) fn share(
        &mut self,
        explicit: Option<Vec<PathBuf>>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let targets = match &explicit {
            Some(paths) => crate::file_target::probe_paths(paths),
            None => self.resolve_file_targets(w, cx),
        };
        if !crate::file_target::file_target_applies(&targets) {
            return;
        }
        let files: Vec<_> = targets.iter().map(|t| t.path.clone()).collect();
        crate::share::share_files(files, w, cx);
    }

    /// Import from Scanner / iPhone or iPad (#461): each delivered page or
    /// photo opens in its own saveable tab; missing hardware raises a pill.
    pub(super) fn import_from_device(
        &mut self,
        source: omni_core::device_import::DeviceSource,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use omni_core::device_import::{DeviceOutcome, DeviceSource};
        if source == DeviceSource::Scanner {
            self.report_toast("Looking for scanners…", cx);
        }
        let outcome = crate::device_import::request(source, true, w, cx);
        cx.spawn_in(w, async move |weak, cx| {
            let Ok(outcome) = outcome.await else {
                return;
            };
            let _ = weak.update_in(cx, |this, w, cx| match outcome.into_files() {
                DeviceOutcome::Files(files) => {
                    this.import_device_files(files.clone(), w, cx);
                    // The tabs hold their own staged copies.
                    for file in files {
                        let _ = std::fs::remove_file(file);
                    }
                }
                DeviceOutcome::Unavailable(notice) => this.report_toast(notice, cx),
                DeviceOutcome::Failed(reason) => {
                    this.report_failure(format!("Import failed: {reason}"), cx)
                }
                DeviceOutcome::Cancelled | DeviceOutcome::Data { .. } => {}
            });
        })
        .detach();
    }

    /// Ingest delivered scanner / camera files: each importable file stages
    /// and opens as its own saveable tab; a file that refuses (unknown
    /// suffix, junk bytes) raises a pill and the rest still import.
    pub(super) fn import_device_files(
        &mut self,
        paths: Vec<PathBuf>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for path in paths {
            match omni_core::device_import::import_file(&path) {
                Ok(staged) => self.open_staged_import(staged, w, cx),
                Err(error) => {
                    self.report_failure(format!("Cannot import {}: {error}", path.display()), cx)
                }
            }
        }
    }

    /// Save As for an unsaved clipboard import (#460): the panel picks the
    /// destination (no path exists to save over), the edited document is
    /// written there, and only then is the tab promoted in place to a normal
    /// file-backed viewer tab and the staged file removed. Any failure on
    /// the way leaves the import as it was. A close-prompt Save passes
    /// `close`, so the tab closes after a successful promotion.
    pub(super) fn save_import_as(
        &mut self,
        tab: Id,
        close: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.save_import(tab, close, w, cx).detach();
    }

    fn save_import(
        &mut self,
        tab: Id,
        close: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Task<()> {
        let Some(entry) = self.state.tab(tab) else {
            return gpui::Task::ready(());
        };
        let Resource::Media { path, state } = entry.resource.clone() else {
            return gpui::Task::ready(());
        };
        let directory = home();
        let suggested = path
            .file_name()
            .and_then(|name| name.to_str())
            .map(str::to_owned);
        let answer = crate::file_dialog::new_path(cx, &directory, suggested.as_deref());
        cx.spawn_in(w, async move |weak, cx| {
            let Ok(Ok(Some(destination))) = answer.await else {
                return;
            };
            // Fold recorded edits into the staged file first, through the
            // viewer's own atomic, conflict-checked save. A refusal (pending
            // redactions, a format that can't hold the edit) leaves the
            // import open and unsaved.
            let Ok(edits) = weak.update(cx, |this, cx| {
                this.views.get(&tab).and_then(|view| view.save_edits(cx))
            }) else {
                return;
            };
            if let Some(edits) = edits
                && let Err(reason) = edits.await
            {
                let _ = weak.update(cx, |this, cx| this.report_toast(reason, cx));
                return;
            }
            let (from, to) = (path.clone(), destination.clone());
            let published = cx
                .background_executor()
                .spawn(async move { omni_core::clipboard_import::publish_staged(&from, &to) })
                .await;
            let _ = weak.update_in(cx, |this, w, cx| match published {
                Ok(()) => this.promote_import(tab, &path, destination, state, close, w, cx),
                Err(error) => {
                    crate::save_flow::log_error(&destination, &error);
                    this.report_failure(
                        format!("Cannot save {}: {error}", destination.display()),
                        cx,
                    );
                }
            });
        })
    }

    /// The Save As promotion itself, once the edited document is safely at
    /// `destination`: re-point the tab and its live view (watch and decode)
    /// at it, then delete the staged file.
    fn promote_import(
        &mut self,
        tab: Id,
        staged: &Path,
        destination: PathBuf,
        state: MediaState,
        close: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.state.tab(tab).is_none() || self.path(tab).is_none_or(|path| path != staged) {
            return;
        }
        // Re-pointing reloads the view, which would drop an edit made while
        // the file was being written.
        if self.views.get(&tab).is_some_and(|view| view.is_dirty(cx)) {
            self.report_toast("Edited while saving · save again to include the change", cx);
            return;
        }
        // A user-initiated save to a new path records, like an editor's
        // Save As (canonicalized so the entry matches walked paths).
        self.state.record_recent(
            &omni_core::file_ops::canonical(&destination).unwrap_or_else(|_| destination.clone()),
        );
        let mut resource = Resource::Media {
            path: destination.clone(),
            state,
        };
        if let Some(view) = self.views.get(&tab) {
            view.set_path(destination, w, cx);
            resource = view.live_resource(cx).unwrap_or(resource);
        }
        self.state.set_tab_resource(tab, resource);
        self.persist(cx);
        self.release_staged(staged);
        if close {
            self.finish_close(tab, w, cx);
        } else {
            self.changed(cx);
        }
    }

    /// Build the closed-stack entry for a tab about to be removed by a
    /// user close: editors by path (or scratch number), with the buffer
    /// text kept as a draft only when the content was discarded dirty;
    /// every other kind by its resource descriptor. Pure and GPUI-free so
    /// the capture mapping is testable without a window.

    fn capture_closed(&mut self, id: Id, cx: &App) {
        let Some(tab) = self.state.tab(id) else {
            return;
        };
        let resource = self
            .views
            .get(&id)
            .and_then(|v| v.live_resource(cx))
            .unwrap_or_else(|| tab.resource.clone());
        let dirty = self.dirty(id, cx);
        let editor_doc = match &resource {
            Resource::Editor(doc) => {
                let document = &self.state.docs()[doc];
                Some((document.path.as_deref(), document.number))
            }
            _ => None,
        };
        let buffer = match &resource {
            Resource::Editor(doc) => self.buffers.get(*doc).map(|b| (b.text(), b.saved())),
            _ => None,
        };
        let entry = Session::closed_entry_for(&resource, editor_doc, buffer, dirty);
        self.state.push_closed(entry);
    }

    /// ⌘⇧T / Reopen Closed Tab: restore the most recent entry into the
    /// active pane through the ordinary insertion path. Repeated presses
    /// walk down the stack; an empty stack is a no-op. A file-backed entry
    /// whose file is gone reports a transient message and is dropped so the
    /// next reopen reaches older entries. A file that exists but cannot be
    /// read as text (over the editor cap, non-UTF-8 or binary content,
    /// permissions) is not gone: with a discarded-dirty draft the tab is
    /// restored from the draft alone, and without one the tab is rebuilt
    /// through the ordinary open with the entry pushed back so a later
    /// reopen can still restore it. A file already open in another tab is
    /// activated, and when its entry carries a draft the entry is pushed
    /// back and reported — the draft only lives there.
    pub(super) fn reopen_closed(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        while let Some(entry) = self.state.pop_closed() {
            use omni_core::ClosedTabDescriptor;
            match entry.descriptor {
                ClosedTabDescriptor::File(path) => {
                    // Already open elsewhere: activate instead of stacking a
                    // duplicate. A discarded-dirty draft only lives on this
                    // entry, so the entry goes back with a report; a
                    // draftless entry loses nothing by being consumed.
                    let draft = entry.draft;
                    // What the draft was edited from, never what the file
                    // holds now: saving must refuse when they differ. With
                    // no record, assume the file moved.
                    let baseline = entry.baseline;
                    let canonical =
                        omni_core::file_ops::canonical(&path).unwrap_or_else(|_| path.clone());
                    // A viewer of the file has no draft of its own to lose.
                    let open = match draft {
                        Some(_) => self.state.editor_for_path(&canonical),
                        None => self.state.tab_for_path(&canonical),
                    };
                    if let Some(open) = open {
                        if draft.is_some() {
                            self.state.push_closed(omni_core::ClosedTab {
                                descriptor: ClosedTabDescriptor::File(path.clone()),
                                draft,
                                baseline,
                            });
                            self.report_toast("Already open — draft kept in Reopen Closed Tab", cx);
                        }
                        self.state.clear_preview(open);
                        self.activate_with_policies(
                            open,
                            OpenFocusPolicy::Interactive,
                            OpenRevealPolicy::Reveal,
                            w,
                            cx,
                        );
                        return;
                    }
                    match classify_reopen_read(&path) {
                        ReopenRead::Text => {
                            let recovery = draft.map(|draft| (draft, baseline.unwrap_or_default()));
                            self.open_path_with_recovery(path, false, recovery, w, cx);
                            return;
                        }
                        ReopenRead::Missing => {
                            self.report_failure(
                                format!("Cannot reopen {}: the file is gone", path.display()),
                                cx,
                            );
                            continue;
                        }
                        ReopenRead::Unreadable if draft.is_some() => {
                            // The file exists but its text is not readable;
                            // the discarded edits are the only content at
                            // risk, so restore the tab from the draft alone
                            // as unsaved, recovery-protected buffer content.
                            self.open_path_with_recovery(
                                path,
                                false,
                                Some((draft.unwrap_or_default(), baseline.unwrap_or_default())),
                                w,
                                cx,
                            );
                            return;
                        }
                        ReopenRead::Unreadable => {
                            // Nothing was discarded, so no content is at
                            // risk: rebuild the tab through the ordinary
                            // open (the viewer's own load shows the file's
                            // current state or its error card) and keep the
                            // entry for a later reopen.
                            self.state.push_closed(omni_core::ClosedTab {
                                descriptor: ClosedTabDescriptor::File(path.clone()),
                                draft,
                                baseline,
                            });
                            self.report_toast(
                                format!("{} kept in Reopen Closed Tab", path.display()),
                                cx,
                            );
                            self.open_path(path, false, w, cx);
                            return;
                        }
                    }
                }
                ClosedTabDescriptor::Scratch { number } => {
                    let doc = self
                        .state
                        .restore_scratch(number, entry.draft.map(|draft| (draft, String::new())));
                    self.add(Resource::Editor(doc), false, w, cx);
                    return;
                }
                ClosedTabDescriptor::Media { path, state } => {
                    // Rebuild with the persisted viewer state exactly as
                    // session restore does — a vanished file shows the
                    // viewer's inline error card with Retry.
                    self.add(Resource::Media { path, state: state }, false, w, cx);
                    return;
                }
                ClosedTabDescriptor::Directory(path) => {
                    self.open_path(path, false, w, cx);
                    return;
                }
                ClosedTabDescriptor::Browser(url) => {
                    self.add(Resource::Browser(url), false, w, cx);
                    return;
                }
                ClosedTabDescriptor::Terminal(cwd) => {
                    self.add(Resource::Terminal(cwd), false, w, cx);
                    return;
                }
            }
        }
    }

    /// What closing this window costs: the one judgment behind the close
    /// prompt and the app-wide quit prompt.
    pub(crate) fn exit_risk(&self, cx: &App) -> omni_core::exit_risk::ExitRisk {
        let mut risk = omni_core::exit_risk::ExitRisk::default();
        for (&id, tab) in self.state.tabs() {
            if matches!(tab.resource, Resource::Editor(_)) {
                risk.recovered |= self.dirty(id, cx);
            } else {
                risk.recovered |= self.is_import(id);
                risk.discarded |= self.views.get(&id).is_some_and(|v| v.is_dirty(cx));
            }
        }
        risk.running = self.views.values().any(|v| v.is_busy(cx));
        risk
    }

    pub(super) fn close_window(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        // #464: speech halts when its window closes, whatever the close
        // path takes from here (prompt, immediate removal, quit).
        crate::speech::stop_speaking();
        self.persist(cx);
        let risk = self.exit_risk(cx);
        if !risk.any() {
            self.leave_window(w, cx);
            return;
        }
        // Nothing brings viewer edits back, so the default answer saves them.
        let (title, answers): (_, &[&str]) = if risk.discarded {
            (
                "Save changes before closing this window?",
                &["Save", "Cancel", "Discard"],
            )
        } else {
            ("Close this window?", &["Close", "Cancel"])
        };
        let response = w.prompt(
            PromptLevel::Warning,
            title,
            Some(&risk.detail()),
            answers,
            cx,
        );
        cx.spawn_in(w, async move |weak, cx| {
            match response.await {
                Ok(0) if risk.discarded => {
                    let Ok(saved) = weak.update_in(cx, |this, w, cx| this.save_viewers(w, cx))
                    else {
                        return;
                    };
                    if !saved.await {
                        return;
                    }
                }
                Ok(0) => {}
                Ok(2) => {}
                _ => return,
            }
            let _ = weak.update_in(cx, |this, w, cx| this.leave_window(w, cx));
        })
        .detach();
    }

    /// Close the window for good, keeping its session only while that holds
    /// something the next launch should bring back.
    fn leave_window(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.persist(cx);
        if !self.exit_risk(cx).any() {
            let _ = cx.global::<Database>().0.forget(self.id);
        }
        w.remove_window();
    }

    /// Save every viewer's edits, one after the other. Answers `false`, with
    /// that tab in front and the reason shown, as soon as one stays unsaved.
    pub(crate) fn save_viewers(
        &mut self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Task<bool> {
        let mut dirty: Vec<Id> = (self.views.iter())
            .filter(|(id, view)| {
                let editor = (self.state.tab(**id))
                    .is_none_or(|tab| matches!(tab.resource, Resource::Editor(_)));
                !editor && view.is_dirty(cx)
            })
            .map(|(&id, _)| id)
            .collect();
        dirty.sort_unstable();
        cx.spawn_in(w, async move |weak, cx| {
            for id in dirty {
                let Ok(save) = weak.update(cx, |this, cx| {
                    // A save of the same view may have covered it meanwhile.
                    (this.views.get(&id))
                        .filter(|view| view.is_dirty(cx))
                        .and_then(|view| view.save_edits(cx))
                }) else {
                    return false;
                };
                let Some(save) = save else { continue };
                let result = save.await;
                let saved = weak.update_in(cx, |this, w, cx| {
                    let dirty = this.views.get(&id).is_some_and(|view| view.is_dirty(cx));
                    if result.is_ok() && !dirty {
                        this.changed(cx);
                        return true;
                    }
                    if this.state.tab(id).is_some() {
                        this.activate(id, w, cx);
                    }
                    let reason = result.err();
                    this.report_failure(
                        reason.unwrap_or_else(|| "Newer edits kept open".into()),
                        cx,
                    );
                    false
                });
                if !matches!(saved, Ok(true)) {
                    return false;
                }
            }
            true
        })
    }
}

/// Coarse tab kind for `tab_open` timing fields: the resource variant, and
/// for media tabs the viewer kind plus the file's extension.
fn resource_kind(resource: &omni_core::Resource) -> String {
    match resource {
        omni_core::Resource::Editor(_) => "editor".to_owned(),
        omni_core::Resource::File(_) => "file".to_owned(),
        omni_core::Resource::Directory(_) => "directory".to_owned(),
        omni_core::Resource::Terminal(_) => "terminal".to_owned(),
        omni_core::Resource::Browser(_) => "browser".to_owned(),
        omni_core::Resource::Media { path, state } => {
            format!("{:?}:{}", state.kind(), omni_core::workflow::path_ext(path))
        }
    }
}

#[cfg(test)]
mod closed_entry_tests {
    use super::*;
    use omni_core::{ClosedTabDescriptor, MediaState, ZoomState};

    #[test]
    fn clean_file_editor_captures_by_path_without_draft() {
        let resource = Resource::Editor(7);
        let entry = omni_core::Session::closed_entry_for(
            &resource,
            Some((Some(Path::new("/tmp/one.py")), 0)),
            Some(("ignored", "ignored")),
            false,
        );
        assert_eq!(
            entry.descriptor,
            ClosedTabDescriptor::File(PathBuf::from("/tmp/one.py"))
        );
        // A clean close keeps no draft even though buffer text exists.
        assert_eq!(entry.draft, None);
    }

    #[test]
    fn dirty_discarded_editor_captures_by_path_with_draft() {
        let resource = Resource::Editor(7);
        let entry = omni_core::Session::closed_entry_for(
            &resource,
            Some((Some(Path::new("/tmp/one.py")), 0)),
            Some(("discarded text", "disk text")),
            true,
        );
        assert_eq!(
            entry.descriptor,
            ClosedTabDescriptor::File(PathBuf::from("/tmp/one.py"))
        );
        assert_eq!(entry.draft, Some("discarded text".to_owned()));
        assert_eq!(entry.baseline, Some("disk text".to_owned()));
    }

    #[test]
    fn dirty_scratch_captures_by_number_with_draft() {
        let resource = Resource::Editor(7);
        let entry = omni_core::Session::closed_entry_for(
            &resource,
            Some((None, 3)),
            Some(("scratch text", "")),
            true,
        );
        assert_eq!(entry.descriptor, ClosedTabDescriptor::Scratch { number: 3 });
        assert_eq!(entry.draft, Some("scratch text".to_owned()));
    }

    #[test]
    fn media_captures_path_with_persisted_state_and_others_by_descriptor() {
        let media = Resource::Media {
            path: PathBuf::from("/tmp/pic.png"),
            state: MediaState::Image {
                page: 0,
                zoom: ZoomState::default(),
                view: Default::default(),
                frame: None,
            },
        };
        let entry = omni_core::Session::closed_entry_for(&media, None, None, true);
        assert_eq!(
            entry.descriptor,
            ClosedTabDescriptor::Media {
                path: PathBuf::from("/tmp/pic.png"),
                state: MediaState::Image {
                    page: 0,
                    zoom: ZoomState::default(),
                    view: Default::default(),
                    frame: None,
                }
            }
        );
        assert_eq!(entry.draft, None);
        for (resource, descriptor) in [
            (
                Resource::Directory(PathBuf::from("/tmp/dir")),
                ClosedTabDescriptor::Directory(PathBuf::from("/tmp/dir")),
            ),
            (
                Resource::Browser("https://x".into()),
                ClosedTabDescriptor::Browser("https://x".into()),
            ),
            (
                Resource::Terminal(PathBuf::from("/tmp")),
                ClosedTabDescriptor::Terminal(PathBuf::from("/tmp")),
            ),
        ] {
            let entry = omni_core::Session::closed_entry_for(&resource, None, None, false);
            assert_eq!(entry.descriptor, descriptor);
            assert_eq!(entry.draft, None);
        }
    }

    #[test]
    fn oversized_draft_is_trimmed_by_the_model_cap() {
        let resource = Resource::Editor(7);
        let entry = omni_core::Session::closed_entry_for(
            &resource,
            Some((Some(Path::new("/tmp/big.py")), 0)),
            Some((&"x".repeat(omni_core::ClosedTab::DRAFT_CAP + 1), "")),
            true,
        );
        assert_eq!(entry.draft, None);
    }

    #[test]
    fn reopen_read_classifies_text_missing_and_unreadable() {
        let dir = std::env::temp_dir().join(format!(
            "omni-reopen-read-{}-{}",
            std::process::id(),
            crate::epoch_ms()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let text_path = dir.join("text.txt");
        std::fs::write(&text_path, "hello").expect("write text");
        let binary_path = dir.join("blob.bin");
        std::fs::write(&binary_path, b"\x00binary").expect("write binary");
        let missing_path = dir.join("gone.txt");
        match classify_reopen_read(&text_path) {
            ReopenRead::Text => {}
            other => panic!("readable text classified as {other:?}"),
        }
        assert!(
            matches!(classify_reopen_read(&binary_path), ReopenRead::Unreadable),
            "an existing but non-text file is unreadable, not missing"
        );
        assert!(
            matches!(classify_reopen_read(&missing_path), ReopenRead::Missing),
            "a vanished file is missing"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[gpui::test]
    fn capture_closed_reads_live_directory_before_debounce_flushes(cx: &mut gpui::TestAppContext) {
        let unique = format!(
            "omni-capture-live-{}-{}",
            std::process::id(),
            crate::epoch_ms()
        );
        let dir_a = std::env::temp_dir().join(format!("{unique}-a"));
        let dir_b = std::env::temp_dir().join(format!("{unique}-b"));
        let _ = std::fs::create_dir_all(&dir_a);
        let _ = std::fs::create_dir_all(&dir_b);
        let dir_a = dir_a.canonicalize().expect("dir_a");
        let dir_b = dir_b.canonicalize().expect("dir_b");
        let initial = dir_a.clone();
        let target = dir_b.clone();

        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Preferences(Default::default()));
            cx.set_global(Database(
                omni_core::Store::open(Path::new(":memory:")).expect("store"),
            ));
            crate::commands::install(cx);
        });
        let window = cx.add_window(move |window, cx| {
            let workspace =
                cx.new(|cx| Workspace::new(1, Session::default(), vec![initial], window, cx));
            gpui_component::Root::new(workspace, window, cx)
        });

        let _ = window.update(cx, |root: &mut gpui_component::Root, window, cx| {
            let entity = root
                .view()
                .clone()
                .downcast::<Workspace>()
                .expect("workspace");
            entity.update(cx, |workspace, cx| {
                workspace.add(Resource::Directory(dir_a.clone()), false, window, cx);
                let id = workspace.state.current();
                let files = workspace
                    .views
                    .get(&id)
                    .and_then(|v| v.as_directory())
                    .expect("directory view")
                    .clone();
                // Navigate live view directly without persisting tab.resource.
                files.update(cx, |f, cx| f.navigate(target.clone(), cx));
                assert_eq!(
                    workspace.state.tab(id).map(|t| &t.resource),
                    Some(&Resource::Directory(dir_a.clone())),
                    "persisted tab.resource should still be stale before capture_closed"
                );
                workspace.capture_closed(id, cx);
                assert_eq!(
                    workspace.state.closed().first().map(|e| &e.descriptor),
                    Some(&ClosedTabDescriptor::Directory(target))
                );
            });
        });

        let _ = std::fs::remove_dir_all(&dir_a);
        let _ = std::fs::remove_dir_all(&dir_b);
    }

    /// Shared harness for the reopen_closed windowed tests: one workspace
    /// rooted at a unique temp directory.
    fn reopen_test_workspace(
        cx: &mut gpui::TestAppContext,
        unique: &str,
    ) -> (gpui::WindowHandle<gpui_component::Root>, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "omni-reopen-{}-{}-{}",
            unique,
            std::process::id(),
            crate::epoch_ms()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let dir = dir.canonicalize().expect("canonical temp dir");
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Preferences(Default::default()));
            cx.set_global(Database(
                omni_core::Store::open(Path::new(":memory:")).expect("store"),
            ));
            crate::commands::install(cx);
        });
        let root_dir = dir.clone();
        let window = cx.add_window(move |window, cx| {
            let workspace = cx.new(|cx| {
                Workspace::new(1, Session::default(), vec![root_dir.clone()], window, cx)
            });
            gpui_component::Root::new(workspace, window, cx)
        });
        (window, dir)
    }

    fn file_entry(path: &Path, draft: Option<&str>) -> omni_core::ClosedTab {
        omni_core::ClosedTab {
            descriptor: ClosedTabDescriptor::File(path.to_path_buf()),
            draft: draft.map(str::to_owned),
            baseline: None,
        }
    }

    #[gpui::test]
    fn reopening_a_file_already_open_keeps_a_discarded_draft_on_the_stack(
        cx: &mut gpui::TestAppContext,
    ) {
        let (window, dir) = reopen_test_workspace(cx, "already-open");
        let file = dir.join("note.txt");
        std::fs::write(&file, "disk text").expect("write file");

        window
            .update(cx, |root: &mut gpui_component::Root, window, cx| {
                let entity = root
                    .view()
                    .clone()
                    .downcast::<Workspace>()
                    .expect("workspace");
                entity.update(cx, |workspace, cx| {
                    workspace.open_path(file.clone(), false, window, cx);
                    let opened = workspace
                        .state
                        .tab_for_path(&file)
                        .expect("the file opened as an editor");
                    workspace
                        .state
                        .push_closed(file_entry(&file, Some("discarded edits")));

                    workspace.reopen_closed(window, cx);

                    // The existing tab was activated, not duplicated, and the
                    // entry came back with its draft so a later reopen can
                    // still restore the discarded text.
                    assert_eq!(workspace.state.current(), opened);
                    let editors_of_path = workspace
                        .state
                        .tabs()
                        .keys()
                        .filter(|&id| workspace.path(*id) == Some(&file))
                        .count();
                    assert_eq!(editors_of_path, 1, "no duplicate editor tab");
                    let restored = workspace.state.closed().first().expect("entry kept");
                    assert_eq!(restored.descriptor, ClosedTabDescriptor::File(file.clone()));
                    assert_eq!(restored.draft.as_deref(), Some("discarded edits"));
                    assert!(workspace.toasts.toasts().iter().any(|t| {
                        t.text
                            .contains("Already open — draft kept in Reopen Closed Tab")
                    }));
                });
            })
            .expect("window update");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[gpui::test]
    fn reopening_an_unreadable_file_restores_a_discarded_draft_alone(
        cx: &mut gpui::TestAppContext,
    ) {
        let (window, dir) = reopen_test_workspace(cx, "unreadable");
        // Exists, but cannot be read as text: the draft is the only content
        // at risk and must come back as unsaved recovery-protected text.
        let file = dir.join("blob.bin");
        std::fs::write(&file, b"\x00not text").expect("write file");

        window
            .update(cx, |root: &mut gpui_component::Root, window, cx| {
                let entity = root
                    .view()
                    .clone()
                    .downcast::<Workspace>()
                    .expect("workspace");
                entity.update(cx, |workspace, cx| {
                    workspace
                        .state
                        .push_closed(file_entry(&file, Some("draft edits")));

                    workspace.reopen_closed(window, cx);

                    let id = workspace
                        .state
                        .tab_for_path(&file)
                        .expect("the tab was rebuilt");
                    let Resource::Editor(doc) = workspace.state.tabs()[&id].resource else {
                        panic!("the rebuilt tab is an editor");
                    };
                    assert_eq!(
                        workspace.state.docs()[&doc].recovery,
                        Some(("draft edits".to_owned(), String::new())),
                        "the draft is restored as recovery-protected content"
                    );
                    assert!(
                        workspace.state.closed().is_empty(),
                        "the entry is consumed once its content is restored"
                    );
                });
            })
            .expect("window update");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[gpui::test]
    fn reopening_a_missing_file_still_reports_and_drops_the_entry(cx: &mut gpui::TestAppContext) {
        let (window, dir) = reopen_test_workspace(cx, "missing");
        let file = dir.join("gone.txt");

        window
            .update(cx, |root: &mut gpui_component::Root, window, cx| {
                let entity = root
                    .view()
                    .clone()
                    .downcast::<Workspace>()
                    .expect("workspace");
                entity.update(cx, |workspace, cx| {
                    let tabs_before = workspace.state.tabs().len();
                    workspace
                        .state
                        .push_closed(file_entry(&file, Some("orphaned draft")));

                    workspace.reopen_closed(window, cx);

                    assert_eq!(workspace.state.tabs().len(), tabs_before, "no tab built");
                    assert!(workspace.state.closed().is_empty(), "the entry is dropped");
                    assert!(
                        workspace
                            .toasts
                            .toasts()
                            .iter()
                            .any(|t| t.text.contains("the file is gone"))
                    );
                });
            })
            .expect("window update");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
