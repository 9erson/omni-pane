mod archive;

use crate::file_watch::{FileWatch, Stamp};
use crate::surface_a11y::OnPress as _;
use crate::tab_capabilities::{Activity, TabCapabilities, TabEdits, ViewerVerbs};
use crate::text_input::{DEFAULT_INDENT, SetText as _, fit_tabs};
use crate::{
    command_registry::{CommandScope, PALETTE_COMMANDS},
    viewer_shell::fill_popup_menu,
};
use gpui::Role;
use gpui::{
    App, ClipboardItem, Context, Entity, FocusHandle, Focusable, PathPromptOptions, Render, Window,
    div, prelude::*, px,
};
use gpui_component::live_region::LiveRegion;
use gpui_component::menu::ContextMenuExt;
use gpui_component::{
    ActiveTheme, Disableable, Sizable,
    button::Button,
    input::{Input, InputState, Textarea, TextareaState},
};
use omni_core::pager::{self, Encoding, Mode, Preview, Request, Search};
use omni_core::tab_footer::{TabFooterInfo, TabSummary};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

pub struct LargeFile {
    watch: FileWatch,
    input: Entity<TextareaState>,
    location: Entity<InputState>,
    query: Entity<InputState>,
    request: Request,
    last_find: Option<String>,
    preview: Option<Preview>,
    size: u64,
    initial_size: Option<u64>,
    error: Option<String>,
    notice: Option<String>,
    cancel: Arc<AtomicBool>,
    extraction: Option<archive::Progress>,
    /// Multi-selection over the archive listing's member names (#414),
    /// Explorer semantics: plain click single-selects, ⌘ toggles, ⇧
    /// extends, ⌘A selects all. Keys are member names, so the set spans
    /// listing pages.
    selection: omni_core::selection_model::SelectionModel,
    /// The verified archive password for this tab's session (#416). Memory
    /// only: dropped with the tab, never persisted, logged or written into
    /// a [`omni_core::pager::Request`].
    pub(crate) password: Option<String>,
    /// The listing auto-offered the password card once (#416); the command
    /// stays available from the toolbar, palette and context menu.
    pub(crate) unlock_offered: bool,
    pub(crate) workspace_run: Option<Arc<dyn Fn(crate::commands::Command, &mut Window, &mut App)>>,
    /// When the current read began, for the delayed Loading… text (spec #776).
    loading_since: Option<std::time::Instant>,
}

impl Drop for LargeFile {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl LargeFile {
    pub fn new(
        path: PathBuf,
        on_command: Arc<dyn Fn(crate::commands::Command, &mut Window, &mut App)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut result = Self {
            watch: FileWatch::for_path(path),
            input: cx.new(|cx| TextareaState::new(window, cx).soft_wrap(false)),
            location: cx
                .new(|cx| InputState::new(window, cx).placeholder("Byte, start+length, #1-3")),
            query: cx.new(|cx| InputState::new(window, cx).placeholder("Literal text")),
            request: Request::default(),
            last_find: None,
            preview: None,
            size: 0,
            initial_size: None,
            error: None,
            notice: None,
            cancel: Arc::default(),
            extraction: None,
            selection: omni_core::selection_model::SelectionModel::default(),
            password: None,
            unlock_offered: false,
            workspace_run: Some(on_command),
            loading_since: None,
        };
        result.load(Request::default(), window, cx);
        crate::file_watch::poll_loop(
            window,
            cx,
            |this| &this.watch,
            |this| &mut this.watch,
            |this, w, cx| {
                if this.request.tail {
                    let request = this.request.clone();
                    this.load(request, w, cx);
                } else {
                    this.notice = Some("File changed · refresh to load the new version".into());
                    cx.notify();
                }
            },
        );
        result
    }

    pub fn summary(&self) -> omni_core::tab_footer::TabSummary {
        let file_type = if let Some(view) = &self.preview {
            if view.raw.is_some() {
                format!(
                    "{} · {}",
                    view.summary,
                    if self.request.tail {
                        "Follow"
                    } else {
                        "Paused"
                    }
                )
            } else {
                view.summary.clone()
            }
        } else {
            self.error.clone().unwrap_or_else(|| "Loading…".into())
        };
        omni_core::tab_footer::TabSummary::LargeFile {
            file_size: self.size,
            file_type,
        }
    }

    pub(super) fn set_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.watch.set_path(path);
        self.initial_size = None;
        self.selection.clear();
        self.load(self.request.clone(), window, cx);
    }

    pub fn metadata(&self) -> Vec<(String, String)> {
        let mut rows = vec![
            ("Path".into(), self.watch.path().display().to_string()),
            ("Size".into(), format!("{} bytes", self.size)),
            ("Access".into(), "Read-only".into()),
        ];
        if let Some(view) = &self.preview {
            rows.push(("View".into(), view.summary.clone()));
            rows.extend(view.metadata.clone());
            if let Some(warning) = &view.warning {
                rows.push(("Preview".into(), warning.clone()));
            }
        }
        if let Some(error) = &self.error {
            rows.push(("Error".into(), error.clone()));
        }
        if let (Some(initial), Some(stamp)) = (self.initial_size, self.watch.observed()) {
            if stamp.exists {
                rows.push((
                    "Growth".into(),
                    format!("{:+} bytes", stamp.len as i128 - initial as i128),
                ));
            }
        }
        rows
    }

    pub(crate) fn load(&mut self, req: Request, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Arc::default();
        let cancelled = self.cancel.clone();
        let session_password = self.password.clone();
        self.watch.bump();
        let generation = self.watch.generation();
        let path = self.watch.path().to_owned();
        self.last_find = None;
        self.request = req.clone();
        // Clear the entire snapshot (including export actions and footer) before
        // submitting the read. A failed read never inherits the previous range.
        self.preview = None;
        self.error = None;
        self.notice = None;
        self.size = 0;
        self.input
            .update(cx, |input, cx| input.set_text("", window, cx));
        cx.notify();
        let work = cx.background_executor().spawn(async move {
            let stamp = Stamp::read(&path);
            let result =
                pager::read(&path, &req, session_password.as_deref(), cancelled).map_err(|e| {
                    let location =
                        if matches!(req.mode, Mode::Sqlite(_) | Mode::Archive(_) | Mode::Video) {
                            "offset"
                        } else {
                            "byte"
                        };
                    format!("At {location} {} · {e}", req.offset)
                });
            (stamp, result)
        });
        cx.spawn_in(window, async move |weak, cx| {
            let (stamp, result) = work.await;
            let _ = weak.update_in(cx, |this, w, cx| {
                if !this.watch.fresh(generation) {
                    return;
                }
                this.watch.observe(stamp);
                this.size = stamp.len;
                if stamp.exists {
                    this.initial_size.get_or_insert(stamp.len);
                }
                match result {
                    Ok(mut view) => {
                        this.request.mode = view.mode.clone();
                        if let Some(search) = this.request.search.take() {
                            match search {
                                Search::Find(needle) => this.last_find = Some(needle),
                                Search::Lines(_, _) => {
                                    this.request.length = view.raw.as_ref().map(|b| b.len() as u64)
                                }
                                _ => {}
                            }
                            this.request.offset = view.offset;
                        } else if this.request.tail {
                            this.request.offset = view.offset;
                        }
                        let text = std::mem::take(&mut view.text);
                        this.input.update(cx, |input, cx| {
                            input.set_text(text, w, cx);
                            fit_tabs(input, DEFAULT_INDENT, cx);
                        });
                        this.preview = Some(view);
                    }
                    Err(error) => {
                        this.error = Some(error);
                        // #416: a listing that cannot open because the
                        // archive is locked gets one password-card offer.
                        // `archive_locked` re-recognizes the signature (a
                        // failed read never promoted the mode) and the
                        // verify call then reports the real reason.
                        if this.password.is_none() && !this.unlock_offered {
                            this.unlock_offered = true;
                            let locked_path = this.watch.path().to_owned();
                            let locked = cx
                                .background_executor()
                                .spawn(async move { pager::archive_locked(&locked_path) });
                            cx.spawn_in(w, async move |weak, cx| {
                                if !locked.await {
                                    return;
                                }
                                let _ = weak.update_in(cx, |this, w, cx| {
                                    if this.error.is_some() && this.password.is_none() {
                                        if let Some(run) = this.workspace_run.clone() {
                                            // Deferred: the command opens the
                                            // card over this very tab, which
                                            // is still mid-update here.
                                            w.defer(cx, move |w, cx| {
                                                run(crate::commands::Command::UnlockArchive, w, cx);
                                            });
                                        }
                                    }
                                });
                            })
                            .detach();
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Switch to the hex byte view from the start of the file.
    pub(crate) fn show_hex(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.load(
            Request {
                mode: Mode::Bytes(Encoding::Hex),
                offset: 0,
                ..Request::default()
            },
            window,
            cx,
        );
    }

    /// Whether the loaded page is the overview of a book whose package parsed.
    pub(crate) fn shows_book_overview(&self) -> bool {
        self.preview.as_ref().is_some_and(|view| {
            view.mode == Mode::Archive(None) && view.summary.starts_with("EPUB")
        })
    }

    /// The file the watch (and any pending extraction) is aimed at.
    pub(crate) fn watched_path(&self) -> &std::path::Path {
        self.watch.path()
    }

    /// Re-read the current request, as the Refresh button does.
    #[cfg(test)]
    pub(crate) fn refresh_for_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.load(self.request.clone(), window, cx);
    }

    fn export(&self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(output) = self.preview.as_ref().and_then(|p| p.outputs.get(i)) else {
            return;
        };
        let data = output.data.clone();
        let directory = self.watch.path().parent().unwrap_or(Path::new("."));
        let answer = crate::file_dialog::new_path(cx, directory, Some(output.filename));
        cx.spawn_in(window, async move |weak, cx| {
            let message = match answer.await {
                Ok(Ok(Some(path))) => {
                    cx.background_executor()
                        .spawn(async move {
                            match pager::export_new(&path, &data) {
                                Ok(()) => {
                                    format!("Exported {} bytes to {}", data.len(), path.display())
                                }
                                Err(e) => format!("Export failed · choose a new file · {e}"),
                            }
                        })
                        .await
                }
                Ok(Ok(None)) => return,
                _ => "Could not open the export dialog".into(),
            };
            let _ = weak.update(cx, |this, cx| {
                this.notice = Some(message);
                cx.notify();
            });
        })
        .detach();
    }

    fn compare(&self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = &self.preview else { return };
        let Some(raw) = view.raw.clone() else { return };
        let offset = view.offset;
        let generation = self.watch.generation();
        let answer = crate::file_dialog::paths(
            cx,
            PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: None,
            },
        );
        cx.spawn_in(w, async move |weak, cx| {
            let Ok(Ok(Some(paths))) = answer.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let status = cx
                .background_executor()
                .spawn(async move {
                    pager::compare(&path, offset, &raw).unwrap_or_else(|e| e.to_string())
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                if this.watch.fresh(generation) {
                    this.notice = Some(status);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn navigate(&mut self, offset: u64, w: &mut Window, cx: &mut Context<Self>) {
        self.load(
            Request {
                offset,
                length: None,
                search: None,
                tail: false,
                ..self.request.clone()
            },
            w,
            cx,
        );
    }
}

/// What a paged file can run: it has no loaded view and no editor buffer.
fn offers_command(command: &crate::commands::Command) -> bool {
    use crate::commands::Command;
    !crate::command_registry::requires_loaded_view(command)
        && !matches!(
            command,
            Command::Undo
                | Command::Redo
                | Command::ExportWebPdf(_)
                | Command::CapturePage
                | Command::ExportEpub
        )
}

impl LargeFile {
    /// The archive listing's context menu.
    pub(crate) fn menu_entries(&self) -> Vec<crate::viewer_shell::ViewerMenuEntry> {
        crate::offer::archive_menu(
            self.watch.path(),
            self.archive_listing(),
            |command| {
                PALETTE_COMMANDS
                    .iter()
                    .any(|row| row.scope == CommandScope::ArchiveListing && row.command == *command)
            },
            offers_command,
        )
        .build()
    }
}

impl TabCapabilities for gpui::Entity<LargeFile> {
    fn edits(&self) -> Option<&dyn TabEdits> {
        None
    }

    fn offers(&self, command: &crate::commands::Command, _: &gpui::App) -> bool {
        offers_command(command)
    }

    fn activity(&self, _: &gpui::App) -> Activity {
        Activity::Idle
    }

    fn is_oversized(&self) -> bool {
        true
    }

    fn summary(&self, _: Option<&std::path::Path>, cx: &gpui::App) -> TabSummary {
        self.read(cx).summary()
    }

    fn inspector_metadata(&self, cx: &gpui::App) -> Vec<(String, String)> {
        self.read(cx).metadata()
    }

    fn footer_detail(
        &self,
        summary: &TabSummary,
        info: &mut TabFooterInfo,
        _: &gpui::App,
    ) -> Option<String> {
        if let TabSummary::LargeFile {
            file_type,
            file_size,
        } = summary
        {
            info.left = file_type.clone();
            info.right = format!(
                "Read-only · {}",
                omni_core::tab_footer::format_bytes(*file_size)
            );
        }
        None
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

    fn set_path(&self, path: std::path::PathBuf, window: &mut gpui::Window, cx: &mut gpui::App) {
        self.update(cx, |view, cx| view.set_path(path, window, cx));
    }

    fn toolbar(&self, _: &gpui::App) -> Option<crate::toolbar::ToolbarLive> {
        None
    }

    fn focus_target(&self, cx: &gpui::App) -> Option<gpui::FocusHandle> {
        Some(gpui::Focusable::focus_handle(self, cx))
    }

    fn element(&self) -> gpui::AnyElement {
        use gpui::IntoElement as _;
        self.clone().into_any_element()
    }
}

impl Focusable for LargeFile {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.read(cx).focus_handle(cx)
    }
}

fn button(
    label: &'static str,
    cx: &Context<LargeFile>,
    run: impl Fn(&mut LargeFile, &mut Window, &mut Context<LargeFile>) + 'static,
) -> Button {
    crate::ui::labeled_button(label, gpui_component::Size::Small)
        .label(label)
        .on_click(cx.listener(move |this, _, w, cx| run(this, w, cx)))
}

fn bar(id: &'static str) -> impl IntoElement + ParentElement {
    div()
        .id(id)
        .flex()
        .flex_wrap()
        .items_center()
        .w_full()
        .flex_shrink_0()
        .gap_1()
        .px_1()
}

impl Render for LargeFile {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = self.preview.as_ref();
        if let Some(view) = view
            && view.mode == Mode::Video
        {
            return self.render_video_card(view, cx).into_any_element();
        }
        let has_text = !self.input.read(cx).value().is_empty();
        let shows_text = view.is_some_and(|v| !matches!(v.mode, Mode::Archive(None)) || has_text);
        let mut nav = bar("page-controls");
        let listing = self.archive_listing();
        let archive_rows = || {
            PALETTE_COMMANDS
                .iter()
                .filter(|row| row.scope == CommandScope::ArchiveListing)
        };
        if let Some(progress) = &self.extraction {
            let stopping = progress.cancelled.load(Ordering::Relaxed);
            let status = if stopping {
                "Cancelling…"
            } else {
                "Extracting…"
            };
            nav = nav
                .child(format!("{status} · {} processed", progress.completed))
                .child(
                    button("Cancel Extraction", cx, |this, _, cx| {
                        if let Some(progress) = &this.extraction {
                            let job_id = progress.job_id;
                            progress.cancelled.store(true, Ordering::Relaxed);
                            crate::jobs::JobManager::global(cx)
                                .update(cx, |jobs, cx| jobs.cancel(job_id, cx));
                            cx.notify();
                        }
                    })
                    .disabled(stopping),
                );
        } else if listing {
            for row in archive_rows() {
                let cmd = row.command;
                nav = nav.child(button(row.label, cx, move |this, w, cx| {
                    if let Some(run) = this.workspace_run.clone() {
                        w.defer(cx, move |w, cx| run(cmd, w, cx));
                    }
                }));
            }
        }
        if let Some(view) = view {
            if matches!(view.mode, Mode::Sqlite(Some(_)) | Mode::Archive(Some(_))) {
                nav = nav.child(button("Contents", cx, |this, w, cx| {
                    this.load(Request::default(), w, cx)
                }));
            }
            if !matches!(view.mode, Mode::Archive(Some(_))) {
                for (label, offset) in [
                    ("Start", Some(0)),
                    ("Previous", view.previous),
                    ("Next", view.next),
                    ("End", view.last),
                ] {
                    if label == "End" && offset.is_none() {
                        continue;
                    }
                    nav = nav.child(
                        button(label, cx, move |this, w, cx| {
                            if let Some(offset) = offset {
                                this.navigate(offset, w, cx)
                            }
                        })
                        .disabled(offset.is_none()),
                    );
                }
            }
            if view.raw.is_some() {
                nav = nav.child(button(
                    if self.request.tail { "Pause" } else { "Follow" },
                    cx,
                    |this, w, cx| {
                        if this.request.tail {
                            this.request.tail = false;
                            cx.notify();
                        } else {
                            this.load(
                                Request {
                                    tail: true,
                                    length: None,
                                    ..this.request.clone()
                                },
                                w,
                                cx,
                            );
                        }
                    },
                ));
            }
            if shows_text {
                nav = nav.child(button("Copy view", cx, |this, _, cx| {
                    let text = this.input.read(cx).value().to_string();
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }));
            }
        }
        nav = nav
            .child(button("Refresh", cx, |this, w, cx| {
                this.load(this.request.clone(), w, cx)
            }))
            .child(button("Auto", cx, |this, w, cx| {
                this.load(Request::default(), w, cx)
            }))
            .child(button("Hex", cx, |this, w, cx| {
                let offset = if matches!(this.request.mode, Mode::Bytes(_)) {
                    this.request.offset
                } else {
                    0
                };
                this.load(
                    Request {
                        mode: Mode::Bytes(Encoding::Hex),
                        offset,
                        ..Request::default()
                    },
                    w,
                    cx,
                );
            }));
        if self.preview.is_none() && self.error.is_none() {
            nav = nav.child(button("Cancel", cx, |this, _, cx| {
                this.cancel.store(true, Ordering::Relaxed);
                this.watch.bump();
                this.error = Some("Read cancelled".into());
                cx.notify();
            }));
        }
        for (label, cmd) in [
            ("Open With…", crate::commands::Command::OpenWith),
            (
                crate::platform::SHOW_IN_FILE_MANAGER,
                crate::commands::Command::ShowInFinder,
            ),
        ] {
            if !crate::platform::offers(&cmd) {
                continue;
            }
            nav = nav.child(button(label, cx, move |this, w, cx| {
                if let Some(run) = &this.workspace_run {
                    run(cmd, w, cx)
                }
            }));
        }
        // The controls sit on the chrome tier, with one line under them; the
        // file's text and listings stay on the content surface.
        let mut chrome = div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap_1()
            .px_1()
            .py_1()
            .bg(cx.theme().muted)
            .border_b_1()
            .border_color(cx.theme().border)
            .child(nav);
        let mut body = div()
            .size_full()
            .flex()
            .flex_col()
            .gap_1()
            .text_size(px(13.))
            .overflow_hidden();
        if let Some(Mode::Bytes(encoding)) = view.map(|v| &v.mode) {
            let encoding = *encoding;
            let mut controls = bar("page-mode")
                .child(
                    div()
                        .w(px(174.))
                        .flex_shrink_0()
                        .child(Input::new(&self.location).aria_label("Location").small()),
                )
                .child(button("Go", cx, move |this, w, cx| {
                    match Request::jump(&this.location.read(cx).value(), encoding) {
                        Ok(req) => this.load(req, w, cx),
                        Err(e) => {
                            this.notice = Some(format!(
                                "Use byte, start+length, #line or #first-last · {e}"
                            ));
                            cx.notify();
                        }
                    }
                }));
            for mode in [
                Encoding::Utf8,
                Encoding::Windows,
                Encoding::Little,
                Encoding::Big,
            ] {
                controls = controls.child(
                    button(mode.label(), cx, move |this, w, cx| {
                        this.load(
                            Request {
                                offset: this.request.offset,
                                mode: Mode::Bytes(mode),
                                ..Request::default()
                            },
                            w,
                            cx,
                        )
                    })
                    .disabled(encoding == mode),
                );
            }
            chrome = chrome.child(controls);
        }
        if let Some(view) = view {
            let mut actions = bar("page-actions");
            if !matches!(view.mode, Mode::Archive(Some(_))) {
                actions = actions.child(
                    div()
                        .w(px(140.))
                        .flex_shrink_0()
                        .child(Input::new(&self.query).aria_label("Find").small()),
                );
                if view.raw.is_some() {
                    actions = actions.child(button("Find UTF-8", cx, |this, w, cx| {
                        let needle = this.query.read(cx).value().to_string();
                        let offset = if this.last_find.as_ref() == Some(&needle) {
                            this.request.offset.saturating_add(1)
                        } else {
                            this.request.offset
                        };
                        this.load(
                            Request {
                                search: Some(Search::Find(needle)),
                                offset,
                                mode: Mode::Bytes(Encoding::Auto),
                                ..Request::default()
                            },
                            w,
                            cx,
                        )
                    }));
                }
                if view.decoded || view.raw.is_none() {
                    actions = actions.child(button(
                        if view.raw.is_some() {
                            "Filter page"
                        } else {
                            "Filter"
                        },
                        cx,
                        |this, w, cx| {
                            let filter = this.query.read(cx).value().to_string();
                            let offset = if matches!(this.request.mode, Mode::Bytes(_)) {
                                this.request.offset
                            } else {
                                0
                            };
                            this.load(
                                Request {
                                    filter,
                                    offset,
                                    ..this.request.clone()
                                },
                                w,
                                cx,
                            );
                        },
                    ));
                }
            }
            for (i, out) in view.outputs.iter().enumerate() {
                actions = actions.child(
                    button(out.label, cx, move |this, w, cx| this.export(i, w, cx))
                        .tooltip(format!("Export {} bytes to a new file", out.data.len())),
                );
            }
            if view.raw.is_some() {
                for label in ["Copy hex", "Copy Base64"] {
                    actions = actions.child(button(label, cx, move |this, _, cx| {
                        if let Some(bytes) = this.preview.as_ref().and_then(|v| v.raw.as_ref()) {
                            let text = if label == "Copy hex" {
                                pager::hex(bytes)
                            } else {
                                pager::base64(bytes)
                            };
                            cx.write_to_clipboard(ClipboardItem::new_string(text));
                        }
                    }));
                }
                actions =
                    actions.child(button("Compare…", cx, |this, w, cx| this.compare(w, cx)));
            }
            chrome = chrome.child(actions);
        }
        body = body.child(chrome);
        if let Some(view) = view {
            if let Some(warning) = &view.warning {
                body = body.child(
                    div()
                        .px_2()
                        .truncate()
                        .child(LiveRegion::new("large-file-warning", warning.clone())),
                );
            }
            if matches!(view.mode, Mode::Sqlite(None) | Mode::Archive(None)) {
                let mut list = div()
                    .id(("entry-list", self.watch.generation()))
                    .role(Role::ListBox)
                    .w_full()
                    .min_h_0()
                    .flex_1()
                    .overflow_y_scroll();
                for (i, (label, key)) in view.choices.iter().enumerate() {
                    let key = key.clone();
                    let sqlite = matches!(view.mode, Mode::Sqlite(_));
                    let selected =
                        !sqlite && !key.is_empty() && self.selection.contains(&PathBuf::from(&key));
                    list = list.child(
                        div()
                            .id(("entry", i))
                            .role(Role::ListBoxOption)
                            .aria_label(label.clone())
                            .aria_selected(selected)
                            .aria_position_in_set(i + 1)
                            .aria_size_of_set(view.choices.len())
                            .truncate()
                            .px_2()
                            .py_1()
                            .when(selected, |row| row.bg(cx.theme().secondary))
                            .child(label.clone())
                            .when(!key.is_empty(), |row| {
                                row.cursor_pointer()
                                    .hover(|s| s.bg(cx.theme().muted))
                                    .on_press(cx.listener(
                                        move |this, event: &gpui::ClickEvent, w, cx| {
                                            if sqlite {
                                                this.query.update(cx, |state, cx| {
                                                    state.set_text("", w, cx)
                                                });
                                                this.load(
                                                    Request {
                                                        mode: Mode::Sqlite(Some(key.clone())),
                                                        ..Request::default()
                                                    },
                                                    w,
                                                    cx,
                                                );
                                            } else {
                                                // #414: Explorer semantics on
                                                // the archive listing — ⌘
                                                // toggles, ⇧ extends, plain
                                                // opens.
                                                let modifiers = event.modifiers();
                                                this.archive_row_clicked(
                                                    &key,
                                                    crate::platform::secondary(&modifiers),
                                                    modifiers.shift,
                                                    w,
                                                    cx,
                                                );
                                            }
                                        },
                                    ))
                            })
                            .when(label.is_empty(), |row| row.child("Unnamed")),
                    );
                }
                if view.choices.is_empty() {
                    list = list.child(crate::ui::empty_state(cx, "No matching entries"));
                }
                if listing {
                    let rows = self.menu_entries();
                    let run = self.workspace_run.clone();
                    body = body.child(
                        list.context_menu(move |menu, w, _| fill_popup_menu(menu, &rows, &run, w)),
                    );
                } else {
                    body = body.child(list);
                }
            }
            if shows_text {
                body = body.child(
                    div().flex_1().min_h_0().font_family("Menlo").child(
                        Textarea::new(&self.input)
                            .appearance(false)
                            .aria_label(format!(
                                "{}, read-only",
                                self.watch
                                    .path()
                                    .file_name()
                                    .unwrap_or_default()
                                    .to_string_lossy()
                            ))
                            .h(gpui::relative(1.))
                            .disabled(true),
                    ),
                );
            }
        } else if let Some(error) = &self.error {
            body = body.child(div().p_2().child(gpui::Text::new(
                "large-file-state".into(),
                error.clone().into(),
            )));
        } else {
            // Spec #776: the read-only large-file view shares the delayed
            // Loading… presentation the other blank-until-read viewers use.
            let due = crate::surface_a11y::loading_due(true, &mut self.loading_since);
            body = body.child(crate::surface_a11y::loading_element(due, cx));
        }
        if let Some(message) = &self.notice {
            body = body.child(
                div()
                    .px_2()
                    .truncate()
                    .child(LiveRegion::new("large-file-notice", message.clone())),
            );
        }
        let name = format!("{}, read-only", crate::name(self.watch.path()));
        body.id("large-file")
            .role(Role::Group)
            .aria_label(name)
            // Without the text to hold it, the keyboard stays on the tab.
            .when(!shows_text, |body| {
                body.track_focus(&self.input.read(cx).focus_handle(cx))
            })
            .into_any_element()
    }
}

impl LargeFile {
    fn render_video_card(&self, view: &Preview, cx: &mut Context<Self>) -> gpui::Div {
        let open_with = crate::platform::offers(&crate::commands::Command::OpenWith).then(|| {
            button("Open With…", cx, |this, w, cx| {
                if let Some(run) = &this.workspace_run {
                    run(crate::commands::Command::OpenWith, w, cx);
                }
            })
        });
        let mut nav = bar("video-controls")
            .children(open_with)
            .child(button(
                crate::platform::SHOW_IN_FILE_MANAGER,
                cx,
                |this, w, cx| {
                    if let Some(run) = &this.workspace_run {
                        run(crate::commands::Command::ShowInFinder, w, cx);
                    }
                },
            ))
            .child(button("Copy details", cx, |this, _, cx| {
                let text = this.input.read(cx).value().to_string();
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }));
        for (i, out) in view.outputs.iter().enumerate() {
            nav = nav.child(
                button(out.label, cx, move |this, w, cx| this.export(i, w, cx))
                    .tooltip(format!("Export {} bytes to a new file", out.data.len())),
            );
        }
        nav = nav
            .child(button("Inspect Hex", cx, |this, w, cx| {
                this.load(
                    Request {
                        mode: Mode::Bytes(Encoding::Hex),
                        offset: 0,
                        ..Request::default()
                    },
                    w,
                    cx,
                );
            }))
            .child(button("Refresh", cx, |this, w, cx| {
                this.load(this.request.clone(), w, cx);
            }));

        let filename = self
            .watch
            .path()
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.watch.path().display().to_string());
        let mut card = div()
            .w_full()
            .max_w(px(560.))
            .rounded_md()
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().muted)
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .child(filename),
                    )
                    .child(
                        div()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .border_1()
                            .border_color(cx.theme().border)
                            .bg(cx.theme().background)
                            .text_size(px(12.))
                            .text_color(cx.theme().muted_foreground)
                            .child("Read-only"),
                    ),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(cx.theme().muted_foreground)
                    .truncate()
                    .child(format!(
                        "{} · {}",
                        view.summary,
                        omni_core::tab_footer::format_bytes(self.size)
                    )),
            );

        if let Some(warning) = &view.warning {
            card = card.child(
                div()
                    .rounded_md()
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().background)
                    .p_2()
                    .text_size(px(12.))
                    .child(warning.clone()),
            );
        }

        let mut rows = div().flex().flex_col().gap_1();
        for (key, value) in &view.metadata {
            rows = rows.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_size(px(12.))
                    .child(
                        div()
                            .w(px(120.))
                            .flex_shrink_0()
                            .text_color(cx.theme().muted_foreground)
                            .truncate()
                            .child(key.clone()),
                    )
                    .child(div().min_w_0().flex_1().truncate().child(value.clone())),
            );
        }
        card = card.child(rows).child(
            div()
                .text_size(px(12.))
                .text_color(cx.theme().muted_foreground)
                .child("Read-only container preview — original file is never modified."),
        );

        let mut body = div()
            .size_full()
            .flex()
            .flex_col()
            .gap_1()
            .text_size(px(13.))
            .overflow_hidden()
            .child(nav)
            .child(
                div()
                    .id(("video-card-scroll", self.watch.generation()))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_4()
                    .child(card),
            );
        if let Some(message) = &self.notice {
            body = body.child(
                div()
                    .px_2()
                    .truncate()
                    .child(LiveRegion::new("large-file-notice", message.clone())),
            );
        }
        body
    }
}
