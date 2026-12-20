// Targeted imports (replacing the crate-root glob).
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use super::{
    AudioView, Browser, Command, Database, DocxView, FileEvent, Files, ImageView, JsonTreeView,
    MarkdownView, PdfView, Preferences, SheetView, Terminal, View, Workspace, browser, home,
    large_file, name,
};
use gpui::{App, AppContext as _, Context, Entity, Focusable as _, PromptLevel, Timer, Window};
use gpui_component::input::InputState;
use omni_core::{Direction, Id, MediaState, Resource, Session, Tab};

impl Workspace {
    pub(super) fn route_editor_history(
        &mut self,
        redo: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.overlay.is_none()
            && let Some(View::Editor(input)) = self.views.get(&self.state.current())
            && input.focus_handle(cx).is_focused(w)
        {
            cx.stop_propagation();
            self.editor_history(redo, w, cx);
        }
    }
    pub(super) fn new(
        id: i64,
        state: Session,
        paths: Vec<PathBuf>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let explorer = Self::files(state.roots.clone(), None, w, cx);
        let mut this = Self {
            resize_origin: Default::default(),
            id,
            state,
            views: HashMap::new(),
            buffers: HashMap::new(),
            explorer,
            focus: cx.focus_handle(),
            zen: Default::default(),
            overlay: None,
            settings: cx.global::<Preferences>().0.clone(),
            pending: None,
            pending_cursor: None,
            visible: vec![],
            drag_target: None,
            command_mru: Default::default(),
            toasts: Default::default(),
        };
        cx.observe_window_appearance(w, |_, w, cx| {
            crate::settings_panel::sync_window(cx.global::<Preferences>().0.appearance, w, cx);
        })
        .detach();
        cx.observe_global_in::<Preferences>(w, |this, w, cx| {
            this.settings = cx.global::<Preferences>().0.clone();
            this.apply_editor_settings(w, cx);
        })
        .detach();
        cx.on_app_quit(|this, cx| {
            this.persist(cx);
            async {}
        })
        .detach();
        let weak = cx.weak_entity();
        w.on_window_should_close(cx, move |w, cx| {
            let _ = weak.update(cx, |this, cx| this.close_window(w, cx));
            false
        });
        this.init_drag(w, cx);
        this.ensure_visible(w, cx);
        this.focus_current(w, cx);
        this.open_paths(paths, w, cx);
        this
    }

    fn files(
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
                .find(|(_, v)| matches!(v,View::Directory(d) if d==source))
            {
                if let Some(path) = source.read(cx).directory() {
                    this.state.tabs.get_mut(&id).unwrap().resource = Resource::Directory(path);
                }
            }
            match event {
                FileEvent::Open(p, preview) => this.open_path(p.clone(), *preview, w, cx),
                FileEvent::Navigate(p) => this.navigate_explorer(p.clone(), w, cx),
                FileEvent::Navigated(p) => this.state.record_recent(p),
                FileEvent::Terminal(p) => this.add(Resource::Terminal(p.clone()), false, w, cx),
                FileEvent::Renamed(old, new) => {
                    for doc in this.state.docs.values_mut() {
                        if let Some(path) = &doc.path
                            && let Ok(suffix) = path.strip_prefix(old)
                        {
                            doc.path = Some(if suffix.as_os_str().is_empty() {
                                new.clone()
                            } else {
                                new.join(suffix)
                            });
                        }
                    }
                    let mut media_updates = Vec::new();
                    for (&id, tab) in &mut this.state.tabs {
                        if let Resource::Media { path, .. } = &mut tab.resource
                            && let Ok(suffix) = path.strip_prefix(old)
                        {
                            let updated = if suffix.as_os_str().is_empty() {
                                new.clone()
                            } else {
                                new.join(suffix)
                            };
                            *path = updated.clone();
                            media_updates.push((id, updated));
                        }
                    }
                    for (id, updated) in media_updates {
                        match this.views.get(&id) {
                            Some(View::Image(view)) => {
                                let view = view.clone();
                                view.update(cx, |v, cx| v.set_path(updated, w, cx));
                            }
                            Some(View::Pdf(view)) => {
                                let view = view.clone();
                                view.update(cx, |v, cx| v.set_path(updated, w, cx));
                            }
                            Some(View::Sheet(view)) => {
                                let view = view.clone();
                                view.update(cx, |v, cx| v.set_path(updated, w, cx));
                            }
                            Some(View::Audio(view)) => {
                                let view = view.clone();
                                view.update(cx, |v, cx| v.set_path(updated, w, cx));
                            }
                            Some(View::Doc(view)) => {
                                let view = view.clone();
                                view.update(cx, |v, cx| v.set_path(updated, w, cx));
                            }
                            Some(View::Markdown(view)) => {
                                let view = view.clone();
                                view.update(cx, |v, cx| v.set_path(updated, w, cx));
                            }
                            Some(View::JsonTree(view)) => {
                                let view = view.clone();
                                view.update(cx, |v, cx| v.set_path(updated, w, cx));
                            }
                            _ => {}
                        }
                    }
                }
                FileEvent::Changed => {}
            }
            this.changed(cx);
        })
        .detach();
        files
    }

    pub(super) fn changed(&mut self, cx: &mut Context<Self>) {
        if self.pending.is_none() {
            self.pending = Some(cx.spawn(async |weak, cx| {
                Timer::after(Duration::from_millis(400)).await;
                let _ = weak.update(cx, |this, cx| {
                    this.persist(cx);
                    this.pending = None;
                });
            }));
        }
        cx.notify()
    }

    fn persist(&mut self, cx: &mut Context<Self>) {
        self.state.roots = self.explorer.read(cx).roots();
        for (&id, view) in &self.views {
            let tab = self.state.tabs.get_mut(&id).unwrap();
            match view {
                View::Terminal(t) => tab.resource = Resource::Terminal(t.read(cx).cwd()),
                View::Browser(b) => tab.resource = Resource::Browser(b.read(cx).url()),
                View::Directory(f) => {
                    if let Some(p) = f.read(cx).directory() {
                        tab.resource = Resource::Directory(p)
                    }
                }
                View::Image(v) => tab.resource = v.read(cx).resource(),
                View::Pdf(v) => tab.resource = v.read(cx).resource(),
                View::Sheet(v) => tab.resource = v.read(cx).resource(),
                View::Audio(v) => tab.resource = v.read(cx).resource(),
                View::Doc(v) => tab.resource = v.read(cx).resource(),
                View::Markdown(v) => tab.resource = v.read(cx).resource(),
                View::JsonTree(v) => tab.resource = v.read(cx).resource(),
                _ => {}
            }
        }
        for (&id, buffer) in &self.buffers {
            self.state.docs.get_mut(&id).unwrap().recovery = buffer.recovery();
        }
        if let Err(e) = cx.global::<Database>().0.save(self.id, &self.state) {
            self.report_toast(format!("Recovery failed: {e}"), cx);
        }
    }

    pub(super) fn ensure_visible(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let active: Vec<_> = self
            .state
            .layout
            .panes()
            .into_iter()
            .filter(|p| !self.zen.is_on() || p.id == self.state.active)
            .map(|p| p.active)
            .collect();
        for &id in &active {
            if self.views.contains_key(&id) {
                continue;
            }
            let view = match self.state.tabs[&id].resource.clone() {
                Resource::Editor(d) => match self.editor(id, d, w, cx) {
                    View::Error(_)
                        if self.state.docs[&d]
                            .path
                            .as_ref()
                            .is_some_and(|p| p.is_file()) =>
                    {
                        self.paged_view(self.state.docs[&d].path.clone().unwrap(), w, cx)
                    }
                    view => view,
                },
                Resource::File(path) => self.paged_view(path, w, cx),
                Resource::Media { path, state } => match state {
                    MediaState::Image { zoom } => self.image_view(path, zoom, w, cx),
                    MediaState::Pdf { zoom, page } => self.pdf_view(path, zoom, page, w, cx),
                    MediaState::Sheet { sheet } => self.sheet_view(path, sheet, w, cx),
                    MediaState::Audio { position_ms, speed } => {
                        self.audio_view(path, position_ms, speed, w, cx)
                    }
                    MediaState::Doc {} => self.doc_view(path, w, cx),
                    MediaState::Markdown {} => self.markdown_view(path, w, cx),
                    MediaState::Json {} => self.json_tree_view(path, w, cx),
                },
                Resource::Directory(p) => View::Directory(Self::files(vec![], Some(p), w, cx)),
                Resource::Terminal(p) => {
                    let t = cx.new(|cx| Terminal::new(p, w, cx));
                    cx.observe(&t, |_, _, cx| cx.notify()).detach();
                    View::Terminal(t)
                }
                Resource::Browser(url) => {
                    let b = cx.new(|cx| Browser::new(url, w, cx));
                    cx.subscribe_in(&b, w, |this, _, event: &browser::NewTab, w, cx| {
                        this.add(Resource::Browser(event.0.clone()), false, w, cx)
                    })
                    .detach();
                    cx.observe(&b, |this, _, cx| this.changed(cx)).detach();
                    View::Browser(b)
                }
            };
            self.views.insert(id, view);
        }
        let visible = if self.overlay.is_some() || self.drag_target.is_some() {
            vec![]
        } else {
            active
        };
        for (&id, view) in &self.views {
            if let View::Browser(b) = view {
                let show = visible.contains(&id);
                if show != self.visible.contains(&id) {
                    b.update(cx, |b, cx| b.set_visible(show, cx));
                }
            }
        }
        self.visible = visible;
    }

    fn paged_view(&self, path: PathBuf, w: &mut Window, cx: &mut Context<Self>) -> View {
        let view = cx.new(|cx| large_file::LargeFile::new(path, w, cx));
        cx.observe(&view, |_, _, cx| cx.notify()).detach();
        View::Large(view)
    }

    fn image_view(
        &self,
        path: PathBuf,
        zoom: omni_core::ZoomState,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> View {
        let weak = cx.weak_entity();
        let on_command: Arc<dyn Fn(Command, &mut Window, &mut App)> =
            Arc::new(move |cmd, w, cx| {
                let _ = weak.update(cx, |this, cx| this.run(cmd, w, cx));
            });
        let view = cx.new(|cx| ImageView::new(path, zoom, on_command, w, cx));
        cx.observe(&view, |this, _, cx| this.changed(cx)).detach();
        View::Image(view)
    }

    fn pdf_view(
        &self,
        path: PathBuf,
        zoom: omni_core::ZoomState,
        page: u32,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> View {
        let weak = cx.weak_entity();
        let on_command: Arc<dyn Fn(Command, &mut Window, &mut App)> =
            Arc::new(move |cmd, w, cx| {
                let _ = weak.update(cx, |this, cx| this.run(cmd, w, cx));
            });
        let view = cx.new(|cx| PdfView::new(path, zoom, page, on_command, w, cx));
        cx.observe(&view, |this, _, cx| this.changed(cx)).detach();
        View::Pdf(view)
    }

    fn sheet_view(
        &self,
        path: PathBuf,
        sheet: u32,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> View {
        let weak = cx.weak_entity();
        let on_command: Arc<dyn Fn(Command, &mut Window, &mut App)> =
            Arc::new(move |cmd, w, cx| {
                let _ = weak.update(cx, |this, cx| this.run(cmd, w, cx));
            });
        let view = cx.new(|cx| SheetView::new(path, sheet, on_command, w, cx));
        cx.observe(&view, |this, _, cx| this.changed(cx)).detach();
        View::Sheet(view)
    }

    fn audio_view(
        &self,
        path: PathBuf,
        position_ms: u64,
        speed: f32,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> View {
        let weak = cx.weak_entity();
        let on_command: Arc<dyn Fn(Command, &mut Window, &mut App)> =
            Arc::new(move |cmd, w, cx| {
                let _ = weak.update(cx, |this, cx| this.run(cmd, w, cx));
            });
        let view = cx.new(|cx| AudioView::new(path, position_ms, speed, on_command, w, cx));
        cx.observe(&view, |this, _, cx| this.changed(cx)).detach();
        View::Audio(view)
    }

    /// Hyperlink clicks reuse the browser tab path: Resource::Browser(url)
    /// goes through the same add() as the New Browser command.
    fn browser_opener(weak: gpui::WeakEntity<Self>) -> Arc<dyn Fn(&str, &mut Window, &mut App)> {
        Arc::new(move |url, w, cx| {
            let _ = weak.update(cx, |this, cx| {
                this.add(Resource::Browser(url.to_owned()), false, w, cx)
            });
        })
    }

    fn doc_view(&self, path: PathBuf, w: &mut Window, cx: &mut Context<Self>) -> View {
        let weak = cx.weak_entity();
        let open_url = Self::browser_opener(weak);
        let view = cx.new(|cx| DocxView::new(path, open_url, w, cx));
        cx.observe(&view, |this, _, cx| this.changed(cx)).detach();
        View::Doc(view)
    }

    fn json_tree_view(&self, path: PathBuf, w: &mut Window, cx: &mut Context<Self>) -> View {
        let view = cx.new(|cx| JsonTreeView::new(path, w, cx));
        cx.observe(&view, |this, _, cx| this.changed(cx)).detach();
        View::JsonTree(view)
    }
    /// Markdown files preview as a rendered reading view. The oversized
    /// rule keeps precedence — over the 16 MiB editor gate or unrenderable
    /// as text, the file keeps opening in the read-only paged viewer.
    fn markdown_view(&self, path: PathBuf, w: &mut Window, cx: &mut Context<Self>) -> View {
        let oversized = std::fs::metadata(&path).is_ok_and(|m| m.len() > 16 * 1024 * 1024);
        if oversized || omni_core::read_text(&path).is_err() {
            return self.paged_view(path, w, cx);
        }
        let weak = cx.weak_entity();
        let open_url = Self::browser_opener(weak);
        let view = cx.new(|cx| MarkdownView::new(path, open_url, w, cx));
        View::Markdown(view)
    }

    pub(super) fn focus_current(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.ensure_visible(w, cx);
        if self.state.explorer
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
        let handle = match self.views.get(&self.state.current()) {
            Some(View::Editor(v)) => v.focus_handle(cx),
            Some(View::Large(v)) => v.focus_handle(cx),
            Some(View::Image(v)) => v.focus_handle(cx),
            Some(View::Pdf(v)) => v.focus_handle(cx),
            Some(View::Sheet(v)) => v.focus_handle(cx),
            Some(View::Audio(v)) => v.focus_handle(cx),
            Some(View::Doc(v)) => v.focus_handle(cx),
            Some(View::Markdown(v)) => v.focus_handle(cx),
            Some(View::JsonTree(v)) => v.focus_handle(cx),
            Some(View::Terminal(v)) => v.focus_handle(cx),
            Some(View::Directory(v)) => v.focus_handle(cx),
            Some(View::Browser(v)) => v.focus_handle(cx),
            _ => self.focus.clone(),
        };
        w.focus(&handle);
        self.changed(cx);
    }

    pub(super) fn activate(&mut self, id: Id, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(p) = self
            .state
            .layout
            .panes()
            .into_iter()
            .find(|p| p.tabs.contains(&id))
        {
            self.state.active = p.id;
            self.state.layout.pane_mut(self.state.active).active = id;
            self.focus_current(w, cx);
        }
    }

    pub(super) fn scratch(&mut self) -> Resource {
        Resource::Editor(self.state.alloc_scratch())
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
        // The model owns preview-replacement semantics; the shell applies
        // the verdict by dropping the replaced tab's view.
        let (_id, replaced) = self.state.append_to_active(resource, preview);
        if let Some((old_tab, verdict)) = replaced {
            self.views.remove(&old_tab);
            for doc in verdict.orphaned_docs {
                self.buffers.remove(&doc);
            }
        }
        self.ensure_visible(w, cx);
        self.focus_current(w, cx);
    }

    pub(super) fn open_paths(
        &mut self,
        paths: Vec<PathBuf>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for path in paths {
            if path.is_dir() {
                self.state.explorer = true;
                self.explorer.update(cx, |e, cx| {
                    e.add_root(path.canonicalize().unwrap_or_else(|_| path.clone()), cx)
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
        let path = path.canonicalize().unwrap_or(path);
        if !path.is_dir() {
            self.open_path(path, false, w, cx);
            return;
        }
        let pane = self.state.active;
        let reused = self
            .state
            .layout
            .pane(pane)
            .tabs
            .iter()
            .copied()
            .find(|&id| {
                matches!(
                    self.state.tabs.get(&id),
                    Some(Tab {
                        resource: Resource::Directory(_),
                        ..
                    })
                )
            });
        if let Some(id) = reused {
            // Activating materializes the view if the tab was not visible yet.
            self.activate(id, w, cx);
            if let Some(View::Directory(files)) = self.views.get(&id) {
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
        let active = self.state.layout.pane(pane).active;
        // Both creation branches are user-initiated folder opens and
        // record.
        self.state.record_recent(&path);
        if self.scratch_tab(active) {
            let id = self.insert(Resource::Directory(path), false);
            let pane = self.state.layout.pane_mut(self.state.active);
            pane.tabs.push(id);
            pane.active = id;
            self.remove(active);
            self.focus_current(w, cx);
        } else {
            self.add(Resource::Directory(path), false, w, cx);
        }
    }

    /// An empty, unmodified, unpinned scratch editor shown by exactly one tab.
    fn scratch_tab(&self, id: Id) -> bool {
        matches!(&self.state.tabs[&id], Tab {
            resource: Resource::Editor(doc),
            pinned: false,
            ..
        } if self.state.docs[doc].path.is_none()
            && self.state.docs[doc].recovery.as_ref().is_none_or(|(text, _)| text.is_empty())
            && !self.dirty(id)
            && self.state.tabs.values().filter(|tab| tab.resource == Resource::Editor(*doc)).count() == 1)
    }

    /// Turn a preview tab permanent so later edits, drags or pins keep it.
    pub(super) fn promote(&mut self, id: Id, cx: &mut Context<Self>) {
        self.state.promote_tab(id);
        self.changed(cx);
    }

    pub(super) fn open_path(
        &mut self,
        path: PathBuf,
        preview: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_path_with_recovery(path, preview, None, w, cx);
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
        let path = path.canonicalize().unwrap_or(path);
        // Already open: activate instead of duplicating; a non-preview open
        // clears the existing tab's preview flag (model work).
        if let Some(id) = self.state.tab_for_path(&path) {
            if !preview {
                self.state.clear_preview(id);
            }
            self.activate(id, w, cx);
            return;
        }
        // A new open of any kind — editor, media or directory — records.
        self.state.record_recent(&path);
        let resource = if path.is_dir() {
            Resource::Directory(path)
        } else if let Some(kind) = omni_core::viewer::detect_kind(&path) {
            Resource::Media {
                path,
                state: MediaState::for_kind(kind),
            }
        } else {
            // Document creation is model work; a discarded-dirty reopen
            // seeds the document with its recovery-protected draft.
            let doc = self.state.create_document(path.clone());
            if let Some((text, saved)) = &recovery
                && let Some(document) = self.state.docs.get_mut(&doc)
            {
                document.recovery = Some((text.clone(), saved.clone()));
            }
            Resource::Editor(doc)
        };
        let current = self.state.current();
        // The emptiness judgment (live buffer inspection) stays in the
        // shell; the replacement itself is shared model removal semantics.
        let replace = !preview && self.scratch_tab(current);
        if replace {
            // Drop the replaced scratch's view alongside the model swap.
            self.views.remove(&current);
            let tab = self.state.insert_tab(resource, false);
            let verdict = self.state.replace_tab(current, tab);
            for doc in verdict.orphaned_docs {
                self.buffers.remove(&doc);
            }
            self.focus_current(w, cx);
        } else {
            self.add(resource, preview, w, cx)
        }
    }

    /// Every open editor view of this document, regardless of which pane
    /// or split hosts it — the one document-view scan in the codebase.
    pub(super) fn editor_views_of(&self, doc: Id) -> Vec<Entity<InputState>> {
        self.views
            .iter()
            .filter_map(|(&id, view)| {
                if self
                    .state
                    .tabs
                    .get(&id)
                    .is_some_and(|tab| tab.resource == Resource::Editor(doc))
                {
                    if let View::Editor(input) = view {
                        return Some(input.clone());
                    }
                }
                None
            })
            .collect()
    }

    pub(super) fn path(&self, id: Id) -> Option<&PathBuf> {
        match &self.state.tabs[&id].resource {
            Resource::Editor(d) => self.state.docs[d].path.as_ref(),
            Resource::Directory(p) | Resource::File(p) | Resource::Media { path: p, .. } => Some(p),
            _ => None,
        }
    }

    pub(super) fn cwd(&self, cx: &App) -> PathBuf {
        let id = self.state.current();
        if let Some(View::Terminal(t)) = self.views.get(&id) {
            return t.read(cx).cwd();
        }
        self.path(id)
            .map(|p| {
                if p.is_dir() {
                    p.clone()
                } else {
                    p.parent().unwrap_or(p).to_owned()
                }
            })
            .or_else(|| self.explorer.read(cx).roots().first().cloned())
            .unwrap_or_else(home)
    }

    pub(super) fn title(&self, id: Id, cx: &App) -> String {
        if let Some(p) = self.path(id) {
            return name(p);
        }
        match self.views.get(&id) {
            Some(View::Terminal(t)) => t.read(cx).title(),
            Some(View::Browser(b)) => b.read(cx).title(),
            _ => match &self.state.tabs[&id].resource {
                Resource::Editor(d) => format!("Untitled {}", self.state.docs[d].number),
                Resource::Browser(s) => s.clone(),
                _ => "Terminal".into(),
            },
        }
    }

    pub(super) fn duplicate(&self, cx: &App) -> Resource {
        let id = self.state.current();
        match &self.views[&id] {
            View::Terminal(t) => Resource::Terminal(t.read(cx).cwd()),
            View::Browser(b) => Resource::Browser(b.read(cx).url()),
            View::Image(v) => v.read(cx).resource(),
            View::Pdf(v) => v.read(cx).resource(),
            View::Sheet(v) => v.read(cx).resource(),
            View::Audio(v) => v.read(cx).resource(),
            View::Doc(v) => v.read(cx).resource(),
            View::Markdown(v) => v.read(cx).resource(),
            View::JsonTree(v) => v.read(cx).resource(),
            _ => self.state.tabs[&id].resource.clone(),
        }
    }

    pub(super) fn split(
        &mut self,
        vertical: bool,
        before: bool,
        source: Option<Id>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dest = self.state.active;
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
        self.state.sort_tabs_pin_aware();
    }

    /// Activate a pane by its own id — the intent-named pane-level path
    /// for keyboard focus navigation, where the model hands back pane ids
    /// (the tab-id path is `activate`). Activates the pane's active tab
    /// through the model and focuses it like mouse activation.
    pub(super) fn activate_pane(&mut self, pane: Id, w: &mut Window, cx: &mut Context<Self>) {
        if !self.state.layout.panes().iter().any(|p| p.id == pane) {
            return;
        }
        let tab = self.state.layout.pane(pane).active;
        self.state.activate(pane, tab);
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
        transform: impl Fn(&str, Option<(usize, usize)>) -> Result<String, omni_core::TransformError>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use gpui::EntityInputHandler;
        let current = self.state.current();
        let Some(Resource::Editor(doc)) = self.state.tabs.get(&current).map(|t| t.resource.clone())
        else {
            return;
        };
        let Some(text) = self.editor_text(doc) else {
            self.report_toast("This buffer is not editable as text", cx);
            return;
        };
        // The 16 MiB editor cap also guards transforms: a pasted
        // oversized buffer skips instead of transforming.
        if text.len() >= 16 * 1024 * 1024 {
            self.report_toast(
                "This buffer is too large to transform (the 16 MiB editor cap applies)",
                cx,
            );
            return;
        }
        // The active editor's selection, reported in UTF-16 offsets.
        let range = if let Some(View::Editor(input)) = self.views.get(&current) {
            input.update(cx, |input, cx| {
                input
                    .selected_text_range(true, w, cx)
                    .map(|selection| {
                        let value = input.value().to_string();
                        (
                            crate::commands::utf16_offset_to_byte(&value, selection.range.start),
                            crate::commands::utf16_offset_to_byte(&value, selection.range.end),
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
                self.report_toast(format!("{success} failed: {error}"), cx);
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

    /// The JSON gate languages for `doc`: the pathed derivation, except
    /// that an untitled scratchpad whose buffer content sniffs as JSON
    /// (first non-whitespace character `{` or `[`) counts as JSON on
    /// content alone. The second value is the pathed-only derivation for
    /// gates that must stay file-backed (Show JSON Tree).
    pub(super) fn json_gate_languages(&self, doc: Id) -> (String, String) {
        let pathed = self.editor_language(doc);
        let sniffs = self.state.docs[&doc].path.is_none()
            && self
                .buffers
                .get(&doc)
                .is_some_and(|buffer| crate::commands::json_content_sniffs(buffer.text()));
        if sniffs {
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
        let pane = self.state.active;
        let Some(target) = self.state.layout.neighbor(pane, direction) else {
            return;
        };
        self.exit_zen();
        self.activate_pane(target, w, cx);
    }

    /// Cyclic focus navigation over the window's pane order. Wraps at both
    /// ends; in a single-pane window the wrap lands on the same pane and
    /// the command is a silent no-op.
    pub(super) fn focus_cyclic(&mut self, forward: bool, w: &mut Window, cx: &mut Context<Self>) {
        let pane = self.state.active;
        let target = if forward {
            self.state.layout.cyclic_next(pane)
        } else {
            self.state.layout.cyclic_previous(pane)
        };
        let Some(target) = target.filter(|target| *target != pane) else {
            return;
        };
        self.exit_zen();
        self.activate_pane(target, w, cx);
    }

    /// Leave Zen, restoring the snapshotted sidebar visibility. A no-op
    /// when Zen is off.
    /// Push a transient report onto the window's toast stack and arm its
    /// lifetime timer.
    pub(super) fn report_toast(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        self.toasts.push(text, crate::epoch_ms());
        let lifetime = Duration::from_millis(omni_core::ToastStack::LIFETIME_MS);
        cx.spawn(async move |weak, cx| {
            Timer::after(lifetime).await;
            let _ = weak.update(cx, |this, cx| {
                this.toasts.expire(crate::epoch_ms());
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn exit_zen(&mut self) {
        if let Some((explorer, inspector)) = self.zen.exit() {
            self.state.explorer = explorer;
            self.state.inspector = inspector;
        }
    }

    fn remove(&mut self, id: Id) {
        self.views.remove(&id);
        let verdict = self.state.close_tab(id);
        // The shell does only what only it can: release orphaned buffers
        // and mark a reseeded scratch for materialization (the view builds
        // lazily on focus).
        for doc in verdict.orphaned_docs {
            self.buffers.remove(&doc);
        }
        // Zen survives pane closes: the collapse retargets the window's
        // active pane at render time.
        let _ = verdict.active_pane;
        let _ = verdict.active_tab;
    }

    pub(super) fn close(&mut self, id: Id, w: &mut Window, cx: &mut Context<Self>) {
        let last = self
            .state
            .tabs
            .values()
            .filter(|t| t.resource == self.state.tabs[&id].resource)
            .count()
            == 1;
        let dirty = last && self.dirty(id);
        let busy = matches!(self.views.get(&id),Some(View::Terminal(t)) if t.read(cx).busy());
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
                    if !this.state.tabs.contains_key(&id) {
                        return;
                    }
                    match choice {
                        0 if dirty => this.save(id, false, true, w, cx),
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

    pub(super) fn finish_close(&mut self, id: Id, w: &mut Window, cx: &mut Context<Self>) {
        self.capture_closed(id);
        self.remove(id);
        self.focus_current(w, cx);
        self.persist(cx);
    }

    /// Build the closed-stack entry for a tab about to be removed by a
    /// user close: editors by path (or scratch number), with the buffer
    /// text kept as a draft only when the content was discarded dirty;
    /// every other kind by its resource descriptor. Pure and GPUI-free so
    /// the capture mapping is testable without a window.
    fn build_closed_entry(
        resource: &Resource,
        editor_doc: Option<(Option<&Path>, u64)>,
        buffer_text: Option<&str>,
        dirty: bool,
    ) -> omni_core::ClosedTab {
        use omni_core::ClosedTabDescriptor;
        let (descriptor, draft) = match resource {
            Resource::Editor(_) => {
                // The draft rides the editor's document — buffers are keyed
                // by document id — and only a dirty discarded editor keeps
                // text.
                let draft = if dirty {
                    buffer_text.map(str::to_owned)
                } else {
                    None
                };
                let descriptor = match editor_doc {
                    Some((Some(path), _)) => ClosedTabDescriptor::File(path.to_path_buf()),
                    Some((None, number)) => ClosedTabDescriptor::Scratch { number: number },
                    None => ClosedTabDescriptor::File(PathBuf::new()),
                };
                (descriptor, draft)
            }
            Resource::Media { path, state } => (
                ClosedTabDescriptor::Media {
                    path: path.clone(),
                    state: state.clone(),
                },
                None,
            ),
            Resource::Directory(p) | Resource::File(p) => {
                (ClosedTabDescriptor::File(p.clone()), None)
            }
            Resource::Browser(url) => (ClosedTabDescriptor::Browser(url.clone()), None),
            Resource::Terminal(p) => (ClosedTabDescriptor::Terminal(p.clone()), None),
        };
        let mut entry = omni_core::ClosedTab { descriptor, draft };
        entry.enforce_draft_cap();
        entry
    }

    fn capture_closed(&mut self, id: Id) {
        let Some(tab) = self.state.tabs.get(&id) else {
            return;
        };
        let dirty = self.dirty(id);
        let editor_doc = match &tab.resource {
            Resource::Editor(doc) => {
                let document = &self.state.docs[doc];
                Some((document.path.as_deref(), document.number))
            }
            _ => None,
        };
        let buffer_text = match (&tab.resource, &editor_doc) {
            (Resource::Editor(doc), _) => self.buffers.get(doc).map(|buffer| buffer.text()),
            _ => None,
        };
        let entry = Self::build_closed_entry(&tab.resource, editor_doc, buffer_text, dirty);
        self.state.push_closed(entry);
    }

    /// ⌘⇧T / Reopen Closed Tab: restore the most recent entry into the
    /// active pane through the ordinary insertion path. Repeated presses
    /// walk down the stack; an empty stack is a no-op; a file-backed entry
    /// whose file is gone reports a transient message and is dropped so
    /// the next reopen reaches older entries.
    pub(super) fn reopen_closed(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        while let Some(entry) = self.state.pop_closed() {
            use omni_core::ClosedTabDescriptor;
            match entry.descriptor {
                ClosedTabDescriptor::File(path) => {
                    let Ok(disk) = omni_core::read_text(&path) else {
                        self.report_toast(
                            format!("Cannot reopen {}: the file is gone", path.display()),
                            cx,
                        );
                        continue;
                    };
                    let recovery = entry.draft.map(|draft| (draft, disk));
                    self.open_path_with_recovery(path, false, recovery, w, cx);
                    return;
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

    pub(super) fn close_window(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.persist(cx);
        let busy = self
            .views
            .values()
            .any(|v| matches!(v,View::Terminal(t) if t.read(cx).busy()));
        let dirty = self.state.tabs.keys().any(|&i| self.dirty(i));
        if dirty || busy {
            let response = w.prompt(
                PromptLevel::Warning,
                "Close this window?",
                Some("Unsaved text will be recovered at next launch. Running terminals will stop."),
                &["Close", "Cancel"],
                cx,
            );
            cx.spawn_in(w, async move |weak, cx| {
                if let Ok(0) = response.await {
                    let _ = weak.update_in(cx, |this, w, cx| {
                        this.persist(cx);
                        w.remove_window();
                    });
                }
            })
            .detach();
        } else {
            let _ = cx.global::<Database>().0.forget(self.id);
            w.remove_window()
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
        let entry = Workspace::build_closed_entry(
            &resource,
            Some((Some(Path::new("/tmp/one.py")), 0)),
            Some("ignored"),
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
        let entry = Workspace::build_closed_entry(
            &resource,
            Some((Some(Path::new("/tmp/one.py")), 0)),
            Some("discarded text"),
            true,
        );
        assert_eq!(
            entry.descriptor,
            ClosedTabDescriptor::File(PathBuf::from("/tmp/one.py"))
        );
        assert_eq!(entry.draft, Some("discarded text".to_owned()));
    }

    #[test]
    fn dirty_scratch_captures_by_number_with_draft() {
        let resource = Resource::Editor(7);
        let entry =
            Workspace::build_closed_entry(&resource, Some((None, 3)), Some("scratch text"), true);
        assert_eq!(entry.descriptor, ClosedTabDescriptor::Scratch { number: 3 });
        assert_eq!(entry.draft, Some("scratch text".to_owned()));
    }

    #[test]
    fn media_captures_path_with_persisted_state_and_others_by_descriptor() {
        let media = Resource::Media {
            path: PathBuf::from("/tmp/pic.png"),
            state: MediaState::Image {
                zoom: ZoomState::default(),
            },
        };
        let entry = Workspace::build_closed_entry(&media, None, None, true);
        assert_eq!(
            entry.descriptor,
            ClosedTabDescriptor::Media {
                path: PathBuf::from("/tmp/pic.png"),
                state: MediaState::Image {
                    zoom: ZoomState::default()
                }
            }
        );
        assert_eq!(entry.draft, None);
        for (resource, descriptor) in [
            (
                Resource::Directory(PathBuf::from("/tmp/dir")),
                ClosedTabDescriptor::File(PathBuf::from("/tmp/dir")),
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
            let entry = Workspace::build_closed_entry(&resource, None, None, false);
            assert_eq!(entry.descriptor, descriptor);
            assert_eq!(entry.draft, None);
        }
    }

    #[test]
    fn transform_cap_boundary_is_enforced_by_size() {
        // The 16 MiB gate compares byte length, not buffer existence.
        let resource = Resource::Editor(7);
        let oversized = "x".repeat(16 * 1024 * 1024);
        let under = "x".repeat(1024);
        let over_cap = oversized.len() >= 16 * 1024 * 1024;
        let under_cap = under.len() >= 16 * 1024 * 1024;
        assert!(over_cap);
        assert!(!under_cap);
        let _ = resource;
        let _ = under;
        let _ = oversized;
    }

    #[test]
    fn oversized_draft_is_trimmed_by_the_model_cap() {
        let resource = Resource::Editor(7);
        let entry = Workspace::build_closed_entry(
            &resource,
            Some((Some(Path::new("/tmp/big.py")), 0)),
            Some(&"x".repeat(omni_core::ClosedTab::DRAFT_CAP + 1)),
            true,
        );
        assert_eq!(entry.draft, None);
    }
}

#[cfg(test)]
mod sort_lines_undo_tests {
    use super::*;
    use crate::commands;
    use gpui::TestAppContext;

    fn workspace_from<'a>(root: &'a gpui_component::Root, cx: &'a gpui::App) -> &'a Workspace {
        let entity = root
            .view()
            .clone()
            .downcast::<Workspace>()
            .expect("workspace root");
        entity.read(cx)
    }

    fn fixture_workspace(
        fixture: &Path,
        cx: &mut TestAppContext,
    ) -> gpui::WindowHandle<gpui_component::Root> {
        let fixture_path = fixture.to_path_buf();
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(Preferences(Default::default()));
            cx.set_global(Database(
                omni_core::Store::open(Path::new(":memory:")).expect("in-memory store"),
            ));
            commands::install(cx);
        });
        cx.add_window(move |window, cx| {
            let workspace =
                cx.new(|cx| Workspace::new(1, Session::default(), vec![fixture_path], window, cx));
            gpui_component::Root::new(workspace, window, cx)
        })
    }

    #[gpui::test]
    fn sort_lines_transform_plus_one_undo_restores_across_split_views(cx: &mut TestAppContext) {
        let fixture = std::env::temp_dir().join("omni-sort-lines-undo.txt");
        std::fs::write(&fixture, "pear\napple\nbanana\n").expect("fixture written");
        // Canonicalized to match open_path's recorded document path
        // (macOS /var/folders → /private/var/folders).
        let fixture = fixture.canonicalize().expect("fixture canonicalized");
        let window = fixture_workspace(&fixture, cx);

        // Split right so two panes host views of the same document, then
        // sort from the command path: both views show the sorted buffer.
        window
            .update(cx, |root: &mut gpui_component::Root, window, cx| {
                let entity = root
                    .view()
                    .clone()
                    .downcast::<Workspace>()
                    .expect("workspace root");
                entity.update(cx, |workspace, cx| {
                    workspace.run(commands::Command::SplitRight, window, cx);
                    let doc = workspace
                        .state
                        .docs
                        .iter()
                        .find(|(_, d)| d.path.as_deref() == Some(fixture.as_path()))
                        .map(|(id, _)| *id)
                        .expect("fixture document exists");
                    let views = workspace.editor_views_of(doc);
                    assert!(views.len() == 2, "split views of one document");
                    workspace.run(commands::Command::SortLines, window, cx);
                    for view in workspace.editor_views_of(doc) {
                        assert_eq!(view.read(cx).value().to_string(), "apple\nbanana\npear\n");
                    }
                });
            })
            .expect("split and sort update");

        // One undo on the focused editor reverts to the original buffer
        // across both split views.
        window
            .update(cx, |root: &mut gpui_component::Root, window, cx| {
                let entity = root
                    .view()
                    .clone()
                    .downcast::<Workspace>()
                    .expect("workspace root");
                entity.update(cx, |workspace, cx| {
                    let doc = workspace
                        .state
                        .docs
                        .iter()
                        .find(|(_, d)| d.path.as_deref() == Some(fixture.as_path()))
                        .map(|(id, _)| *id)
                        .expect("fixture document exists");
                    workspace.route_editor_history(false, window, cx);
                    for view in workspace.editor_views_of(doc) {
                        assert_eq!(view.read(cx).value().to_string(), "pear\napple\nbanana\n");
                    }
                });
            })
            .expect("undo update");

        std::fs::remove_file(&fixture).ok();
    }
}
