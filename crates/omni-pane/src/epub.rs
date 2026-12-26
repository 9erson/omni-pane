//! The EPUB viewer (#475): the reading surface for books — chapter picker in
//! navigation order, prev/next, selectable chapter text, focused reading,
//! per-book preferences and reading position. The GPUI-free navigation state
//! lives in [`crate::epub_reader`]. The paged viewer is embedded only for the
//! toolbar's Hex inspection and for a book whose package no longer parses.

use crate::Workspace;
use crate::commands::Command;
use crate::epub_reader::{ReaderContent, ReaderState};
use crate::large_file::LargeFile;
use crate::surface_a11y::OnPress as _;
use crate::surface_a11y::announce;
use crate::tab_capabilities::{Activity, TabCapabilities, TabEdits, ViewerVerbs, ZoomGesture};
use crate::viewer_commands::{EpubCommand, EpubExportScope, ViewerCommand};
use crate::viewer_shell::{ViewerMenuEntry, ViewerShell};
use gpui::{
    App, ClipboardItem, Context, Entity, FocusHandle, Focusable, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, Point, Render, WeakEntity, Window, div, prelude::*, px, rgba,
};
use gpui_component::live_region::LiveRegion;
use gpui_component::{
    ActiveTheme, Disableable,
    button::Button,
    menu::{ContextMenuExt, DropdownMenu, PopupMenuItem},
};
use omni_core::epub_selection::{ChapterLineMap, ChapterSelectionModel};
use omni_core::pager::{self, EpubTextFormat, Preview, Request};
use omni_core::tab_footer::{TabFooterInfo, TabSummary};
use omni_core::{MediaState, Resource};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, atomic::AtomicBool},
};

/// The embedded paged view: `hex` marks a user-requested byte inspection;
/// otherwise the book did not parse and the pager's own surface stands in.
/// Either way, reaching the pager's book overview re-opens the book.
struct Fallback {
    view: Entity<LargeFile>,
    hex: bool,
}

pub struct EpubView {
    shell: ViewerShell,
    /// Where export summaries are reported.
    workspace: WeakEntity<Workspace>,
    /// The resolved chapter list and reading state; `None` while loading or
    /// when the pager fallback stands in.
    reader: Option<ReaderState>,
    /// The pager's book overview, feeding the footer and Inspector.
    preview: Option<Preview>,
    fallback: Option<Fallback>,
    /// Chapter text selection (#394): the pure omni-core model over the
    /// current chapter's line map, plus the rendered line bounds captured at
    /// prepaint so pointer events map into (line, byte-in-line)
    /// coordinates. Strictly read-only — selection never dirties the tab or
    /// writes the book.
    epub_sel: ChapterSelectionModel,
    epub_sel_map: Option<ChapterLineMap>,
    epub_sel_drag: bool,
    epub_sel_line_bounds: Arc<Mutex<Vec<gpui::Bounds<Pixels>>>>,
    /// #396: trailing-edge debounce for per-book preference saves. Bumped
    /// on every preference change so a superseded timer never writes.
    prefs_generation: u64,
    /// #397: scroll state of the chapter body. GPUI applies wheel deltas
    /// to this handle's shared offset; the debounced save reads the final
    /// offset here at wake time, so listener-vs-scroller ordering never
    /// matters and the saved value is always the settled scroll position.
    epub_scroll: gpui::ScrollHandle,
    initial_size: Option<u64>,
    notice: Option<String>,
}

impl EpubView {
    pub(crate) fn new(
        path: PathBuf,
        on_command: Arc<dyn Fn(Command, &mut Window, &mut App)>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut result = Self {
            shell: ViewerShell::new(&path, on_command, cx),
            workspace,
            reader: None,
            preview: None,
            fallback: None,
            epub_sel: ChapterSelectionModel::new(),
            epub_sel_map: None,
            epub_sel_drag: false,
            epub_sel_line_bounds: Arc::new(Mutex::new(Vec::new())),
            prefs_generation: 0,
            epub_scroll: gpui::ScrollHandle::new(),
            initial_size: None,
            notice: None,
        };
        result.load(window, cx);
        crate::file_watch::poll_loop(
            window,
            cx,
            |this| &this.shell.watch,
            |this| &mut this.shell.watch,
            |this, _, cx| {
                this.notice = Some("File changed · refresh to load the new version".into());
                cx.notify();
            },
        );
        result
    }

    /// Read the book's overview, package and navigation off the main thread
    /// and adopt the resolved chapter list.
    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.shell.watch.bump();
        let generation = self.shell.watch.generation();
        let path = self.shell.watch.path().to_owned();
        self.reader = None;
        self.preview = None;
        self.fallback = None;
        self.notice = None;
        self.shell.load = Default::default();
        cx.notify();
        let work = cx.background_executor().spawn(async move {
            let stamp = crate::file_watch::Stamp::read(&path);
            let cancel = Arc::new(AtomicBool::new(false));
            let preview = pager::read(&path, &Request::default(), None, cancel.clone()).ok();
            // A book the pager refuses (its archive caps) stays refused: the
            // paged view states why instead of the reader bypassing the cap.
            let book = preview
                .as_ref()
                .and_then(|_| pager::epub_book(&path, &cancel).ok().flatten());
            (stamp, preview, book)
        });
        cx.spawn_in(window, async move |weak, cx| {
            let (stamp, preview, book) = work.await;
            let _ = weak.update_in(cx, |this, window, cx| {
                if !this.shell.watch.fresh(generation) {
                    return;
                }
                this.shell.watch.observe(stamp);
                this.shell.load.probed = true;
                this.shell.load.file_size = stamp.len;
                if stamp.exists {
                    this.initial_size.get_or_insert(stamp.len);
                }
                this.preview = preview;
                let Some(book) = book else {
                    this.open_fallback(false, window, cx);
                    return;
                };
                // #396: restore this book's reader preferences from its
                // sidecar before the first render — a corrupt, truncated or
                // missing sidecar degrades to the validated defaults, so
                // reading never blocks on local state.
                let mut reader = ReaderState::from_book(&book);
                reader.prefs = omni_core::epub_prefs::load_reader_prefs(&this.sidecar());
                // #397: land where reading stopped — the clamped chapter
                // and the staged scroll offset. A moved book has a new
                // canonical path, hence no sidecar, hence defaults: it
                // starts fresh instead of mis-restoring.
                reader.restore_position();
                this.reader = Some(reader);
                this.fetch_chapter(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// This book's preference sidecar, keyed by canonical path.
    fn sidecar(&self) -> PathBuf {
        let path = self.shell.watch.path().to_owned();
        let canonical = path.canonicalize().unwrap_or(path);
        omni_core::epub_prefs::sidecar_path(&crate::files::reader_prefs_dir(), &canonical)
    }

    fn open_fallback(&mut self, hex: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(on_command) = self.shell.workspace_run.clone() else {
            return;
        };
        let path = self.shell.watch.path().to_owned();
        let view = cx.new(|cx| LargeFile::new(path, on_command, window, cx));
        if hex {
            view.update(cx, |large, cx| large.show_hex(window, cx));
        }
        cx.observe_in(&view, window, |this, view, window, cx| {
            // The pager's book overview means the package parses: leaving Hex,
            // or refreshing a book that was missing or broken and is readable
            // again, returns to the reading surface.
            if view.read(cx).shows_book_overview() {
                let refocus = this.fallback.as_ref().is_some_and(|f| f.hex)
                    || view.focus_handle(cx).is_focused(window);
                this.load(window, cx);
                // A book recovering in a background pane never takes focus.
                if refocus {
                    window.focus(&this.shell.focus, cx);
                }
            }
            cx.notify();
        })
        .detach();
        // An unparseable book may be loading in a background pane, so it only
        // passes on focus this view already held; its own handle is not
        // rendered while the pager stands in.
        if hex || self.shell.focus.is_focused(window) {
            window.focus(&view.focus_handle(cx), cx);
        }
        self.fallback = Some(Fallback { view, hex });
        cx.notify();
    }

    fn show_hex(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reader = None;
        self.epub_sel.clear();
        self.epub_sel_map = None;
        self.open_fallback(true, window, cx);
    }

    /// Dispatch a command through the owning tab.
    fn run(&self, command: Command, window: &mut Window, cx: &mut App) {
        if let Some(run) = self.shell.workspace_run.clone() {
            // Deferred: the owning tab's dispatch updates this view.
            window.defer(cx, move |window, cx| run(command, window, cx));
        }
    }

    /// Whether the chapter list is in, which the exports read.
    pub(crate) fn is_loaded(&self) -> bool {
        self.reader.is_some()
    }

    /// Owning-tab dispatch of the EPUB viewer's registry verbs.
    pub(crate) fn apply_epub_command(
        &mut self,
        cmd: EpubCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match cmd {
            EpubCommand::PreviousChapter | EpubCommand::NextChapter => {
                self.chapter_command(cmd, cx)
            }
            EpubCommand::CopySelection => self.copy_epub_selection(cx),
            EpubCommand::ToggleFocusedReading => self.toggle_focused(cx),
            EpubCommand::IncreaseFontSize
            | EpubCommand::DecreaseFontSize
            | EpubCommand::CycleFontFamily
            | EpubCommand::CycleAppearance => self.preference_command(cmd, cx),
            EpubCommand::ExportPdf => self.export_pdf(window, cx),
            // The workspace opens the print sheet for this one.
            EpubCommand::ExportRichPdf => {}
            EpubCommand::ExportText(scope) => {
                self.export_text(scope, EpubTextFormat::Text, window, cx)
            }
            EpubCommand::ExportMarkdown(scope) => {
                self.export_text(scope, EpubTextFormat::Markdown, window, cx)
            }
        }
    }

    pub(crate) fn resource(&self) -> Resource {
        Resource::Media {
            path: self.shell.watch.path().to_owned(),
            state: MediaState::Epub {},
        }
    }

    pub(crate) fn set_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.shell.watch.set_path(path);
        self.initial_size = None;
        self.load(window, cx);
    }

    pub(crate) fn summary(&self, cx: &App) -> omni_core::tab_footer::TabSummary {
        if let Some(fallback) = &self.fallback {
            return fallback.view.read(cx).summary();
        }
        omni_core::tab_footer::TabSummary::LargeFile {
            file_size: self.shell.load.file_size,
            file_type: self
                .preview
                .as_ref()
                .map_or_else(|| "Loading…".into(), |view| view.summary.clone()),
        }
    }

    pub(crate) fn metadata(&self, cx: &App) -> Vec<(String, String)> {
        if let Some(fallback) = &self.fallback {
            return fallback.view.read(cx).metadata();
        }
        let mut rows = vec![
            ("Path".into(), self.shell.watch.path().display().to_string()),
            (
                "Size".into(),
                format!("{} bytes", self.shell.load.file_size),
            ),
            ("Access".into(), "Read-only".into()),
        ];
        if let Some(view) = &self.preview {
            rows.push(("View".into(), view.summary.clone()));
            rows.extend(view.metadata.clone());
            if let Some(warning) = &view.warning {
                rows.push(("Preview".into(), warning.clone()));
            }
        }
        if let (Some(initial), Some(stamp)) = (self.initial_size, self.shell.watch.observed())
            && stamp.exists
        {
            rows.push((
                "Growth".into(),
                format!("{:+} bytes", stamp.len as i128 - initial as i128),
            ));
        }
        rows
    }

    /// The embedded paged view, for fallback tests.
    #[cfg(test)]
    pub(crate) fn fallback_view(&self) -> Option<&Entity<LargeFile>> {
        self.fallback.as_ref().map(|fallback| &fallback.view)
    }

    /// The live reader state, for dispatch tests and toolbar rendering.
    #[cfg(test)]
    pub(crate) fn reader(&self) -> Option<&ReaderState> {
        self.reader.as_ref()
    }

    /// The whole-book PDF export plan (#384): the reading surface's
    /// resolved `(title, member)` pairs in reading order, or `None` without
    /// a reader or with zero chapters (which refuses the export).
    pub(crate) fn epub_export_plan(&self) -> Option<Vec<(String, String)>> {
        self.reader.as_ref().and_then(ReaderState::export_plan)
    }

    /// Fetch the current chapter's content off the main thread. A stale
    /// result (the selection moved mid-read) is dropped by the generation
    /// guard inside the reader state.
    fn fetch_chapter(&mut self, cx: &mut Context<Self>) {
        let Some(reader) = &self.reader else {
            return;
        };
        let Some(member) = reader.current_member().map(str::to_owned) else {
            return;
        };
        let generation = reader.current;
        let loaded = self.shell.watch.generation();
        let path = self.shell.watch.path().to_owned();
        let cancel = Arc::new(AtomicBool::new(false));
        let work = cx
            .background_executor()
            .spawn(async move { omni_core::pager::epub_chapter_content(&path, &member, &cancel) });
        cx.spawn(async move |weak, cx| {
            let result = work.await;
            let _ = weak.update(cx, |this, cx| {
                if !this.shell.watch.fresh(loaded) {
                    return;
                }
                // New chapter content invalidates any selection (#394).
                this.epub_sel.clear();
                this.epub_sel_drag = false;
                *this.epub_sel_line_bounds.lock().unwrap() = Vec::new();
                if let Some(reader) = &mut this.reader {
                    match result {
                        Ok(content) => reader.apply_seam(generation, content),
                        Err(_) => reader.apply_unavailable(generation),
                    }
                    this.epub_sel_map = match &reader.content {
                        ReaderContent::Available(text) => Some(ChapterLineMap::new(text)),
                        _ => None,
                    };
                    // #397: apply the staged scroll offset when the
                    // chapter's content arrives — a restore target on open,
                    // a reset to the top on navigation. GPUI clamps the
                    // offset against the available content at paint, so an
                    // out-of-range offset lands at the end instead of
                    // breaking the restore. Dropped when the chapter is
                    // unavailable so it can never leak to another chapter.
                    let scroll_top = reader.take_pending_scroll().unwrap_or(0.0);
                    this.epub_scroll
                        .set_offset(gpui::point(gpui::px(0.), gpui::px(-scroll_top)));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Registry-routed chapter navigation (#383): prev/next clamp at both
    /// ends and trigger the chapter reload. A no-op without a reader.
    fn chapter_command(&mut self, cmd: EpubCommand, cx: &mut Context<Self>) {
        let Some(reader) = &mut self.reader else {
            return;
        };
        match cmd {
            EpubCommand::NextChapter => reader.go_next(),
            EpubCommand::PreviousChapter => reader.go_previous(),
            EpubCommand::CopySelection
            | EpubCommand::ExportPdf
            | EpubCommand::ExportRichPdf
            | EpubCommand::ExportText(_)
            | EpubCommand::ExportMarkdown(_)
            | EpubCommand::ToggleFocusedReading
            | EpubCommand::IncreaseFontSize
            | EpubCommand::DecreaseFontSize
            | EpubCommand::CycleFontFamily
            | EpubCommand::CycleAppearance => return,
        }
        // A chapter switch clears the text selection (#394).
        self.epub_sel.clear();
        self.epub_sel_drag = false;
        self.fetch_chapter(cx);
        self.schedule_position_save_if_dirty(cx);
        cx.notify();
    }

    /// A chapter picker pick: jump to the entry and reload its content.
    pub(crate) fn chapter_selected(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(reader) = &mut self.reader else {
            return;
        };
        reader.select(index);
        // A chapter switch clears the text selection (#394).
        self.epub_sel.clear();
        self.epub_sel_drag = false;
        self.fetch_chapter(cx);
        self.schedule_position_save_if_dirty(cx);
        cx.notify();
    }

    /// #395: flip the per-tab focused reading mode through the shared
    /// command registry. Runtime-only: the chapter, its content state and
    /// any live selection are untouched, and the flag never persists — a
    /// reopened book always lands in the chapter-picker surface. A no-op
    /// without a reader.
    fn toggle_focused(&mut self, cx: &mut Context<Self>) {
        let Some(reader) = &mut self.reader else {
            return;
        };
        reader.toggle_focused();
        cx.notify();
    }

    /// The live reader's per-book preferences (#396), for dispatch tests.
    #[cfg(test)]
    pub(crate) fn reader_prefs(&self) -> Option<&omni_core::epub_prefs::ReaderPreferences> {
        self.reader.as_ref().map(|reader| &reader.prefs)
    }

    /// Registry-routed preference changes (#396): the omni-core model owns
    /// the bounded stepping and validation; a real change schedules the
    /// debounced atomic sidecar save. A no-op without a reader.
    fn preference_command(&mut self, cmd: EpubCommand, cx: &mut Context<Self>) {
        let Some(reader) = &mut self.reader else {
            return;
        };
        let changed = match cmd {
            EpubCommand::IncreaseFontSize => reader.prefs.step_font_size(true),
            EpubCommand::DecreaseFontSize => reader.prefs.step_font_size(false),
            EpubCommand::CycleFontFamily => reader.prefs.cycle_font_family(),
            EpubCommand::CycleAppearance => reader.prefs.cycle_appearance(),
            _ => return,
        };
        if changed {
            self.schedule_prefs_save(cx);
        }
        cx.notify();
    }

    /// #397: a navigation or scroll marked the position dirty — schedule
    /// the same debounced save the preferences ride, so chapter moves and
    /// scroll drifts collapse into one atomic write.
    fn schedule_position_save_if_dirty(&mut self, cx: &mut Context<Self>) {
        let dirty = self
            .reader
            .as_mut()
            .is_some_and(ReaderState::take_position_dirty);
        if dirty {
            self.schedule_prefs_save(cx);
        }
    }

    /// Trailing-edge debounced save (#396): one atomic write
    /// [`omni_core::epub_prefs::SAVE_DEBOUNCE_MS`] after the last
    /// preference change. Each change bumps a generation; a superseded
    /// timer's wake-up finds itself stale and skips before touching disk,
    /// so rapid toolbar edits collapse into a single disk write of the
    /// latest values — and never a stale overwrite of them. The write
    /// itself is the core store's atomic temp-file-plus-rename of a tiny
    /// JSON sidecar, on the wake-up path like the explorer-state store.
    fn schedule_prefs_save(&mut self, cx: &mut Context<Self>) {
        let Some(reader) = &self.reader else {
            return;
        };
        let prefs = reader.prefs.clone();
        self.prefs_generation += 1;
        let generation = self.prefs_generation;
        let delay = std::time::Duration::from_millis(omni_core::epub_prefs::SAVE_DEBOUNCE_MS);
        let timer = cx.background_executor().timer(delay);
        cx.spawn(async move |weak, cx| {
            timer.await;
            let _ = weak.update(cx, |this, cx| {
                if this.prefs_generation != generation {
                    return;
                }
                let mut prefs = prefs;
                // #397: the position rides the same sidecar. GPUI applies
                // wheel deltas to the scroll handle in its own event
                // handler, so the offset is read here at wake time — after
                // the last event — rather than racing the listener; the
                // chapter index is likewise read fresh so a save never
                // persists a stale one.
                if let Some(reader) = &this.reader
                    && matches!(reader.content, ReaderContent::Available(_))
                {
                    prefs.last_chapter = reader.prefs.last_chapter;
                    prefs.last_scroll_offset =
                        f32::from((-this.epub_scroll.offset().y).max(px(0.)));
                }
                let path = this.shell.watch.path().to_owned();
                let canonical = path.canonicalize().unwrap_or(path);
                let sidecar = omni_core::epub_prefs::sidecar_path(
                    &crate::files::reader_prefs_dir(),
                    &canonical,
                );
                if let Err(error) = omni_core::epub_prefs::save_reader_prefs(&sidecar, &prefs) {
                    // A failed save never surfaces as a blocker: the
                    // in-memory preferences still rule the surface.
                    this.notice = Some(format!("Could not save reader preferences · {error}"));
                }
                cx.notify();
            });
        })
        .detach();
    }

    // --- Exports (#384/#398) ---

    /// Export the book as a bounded PDF (#384). The completion summary
    /// carries the page, skipped-chapter, replacement and truncation counts;
    /// a book with zero readable chapters refuses and writes no file.
    fn export_pdf(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = self.shell.watch.path().to_owned();
        let suggested = format!("{}.pdf", file_stem(&path));
        self.export_file(
            omni_core::jobs::JobKind::PdfExport,
            "Export book as PDF",
            suggested,
            None,
            move |plan, cancelled| {
                let export = pager::export_book_pdf(&path, plan, &cancelled)?;
                Ok((
                    export.bytes.clone(),
                    omni_core::epub_pdf::export_summary(&export),
                ))
            },
            window,
            cx,
        );
    }

    /// Export the book or its current chapter as plain text or Markdown
    /// (#398), straight from the pager seam's per-chapter extraction.
    fn export_text(
        &mut self,
        scope: EpubExportScope,
        format: EpubTextFormat,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(reader) = &self.reader else {
            return;
        };
        let path = self.shell.watch.path().to_owned();
        let stem = file_stem(&path);
        let ext = format.extension();
        let (suggested, chapter, title) = match scope {
            EpubExportScope::Book => (
                format!("{stem}.{ext}"),
                None,
                format!("Export book as {}", ext.to_uppercase()),
            ),
            EpubExportScope::Chapter => {
                let chapter_title = reader
                    .chapters
                    .get(reader.current)
                    .map_or("chapter", |ch| ch.title.as_str())
                    .replace(['/', ':'], " ");
                (
                    format!("{stem} - {chapter_title}.{ext}"),
                    Some(reader.current),
                    format!("Export chapter as {}", ext.to_uppercase()),
                )
            }
        };
        self.export_file(
            omni_core::jobs::JobKind::Convert,
            title,
            suggested,
            chapter,
            move |plan, cancelled| {
                let export = match chapter {
                    Some(index) => {
                        pager::export_chapter_text(&path, index, plan, format, &cancelled)?
                    }
                    None => pager::export_book_text(&path, plan, format, &cancelled)?,
                };
                let summary = pager::text_export_summary(&export);
                Ok((export.bytes, summary))
            },
            window,
            cx,
        );
    }

    /// Validate off the UI thread before opening the save panel. Conversion
    /// runs through [`crate::jobs::JobManager`] after confirmation and uses
    /// the same reading order.
    fn export_file(
        &mut self,
        kind: omni_core::jobs::JobKind,
        title: impl Into<String>,
        suggested: String,
        chapter: Option<usize>,
        convert: impl Fn(&[(String, String)], Arc<AtomicBool>) -> anyhow::Result<(Vec<u8>, String)>
        + Send
        + Sync
        + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(plan) = self.epub_export_plan() else {
            return;
        };
        let source = self.shell.watch.path().to_owned();
        let workspace = self.workspace.clone();
        let title = title.into();
        cx.spawn_in(window, async move |weak, cx| {
            let source_for_val = source.clone();
            let validation = cx
                .background_executor()
                .spawn(async move {
                    pager::validate_epub_export_plan(&source_for_val, &plan, chapter).map(|_| plan)
                })
                .await;
            let result = match validation {
                Err(error) => Err(error),
                Ok(plan) => {
                    let Ok(answer) = weak.update(cx, |this, cx| {
                        let directory = this
                            .shell
                            .watch
                            .path()
                            .parent()
                            .map_or_else(crate::home, Path::to_owned);
                        cx.prompt_for_new_path(&directory, Some(&suggested))
                    }) else {
                        return;
                    };
                    let Ok(Ok(Some(dest))) = answer.await else {
                        return;
                    };
                    let convert = Arc::new(convert);
                    let Ok(rx) = cx.update(|_, cx| {
                        let managed = omni_core::jobs::Job::new(
                            kind,
                            omni_core::jobs::ConcurrencyClass::CpuBounded,
                            title,
                            vec![source],
                            move |ctx, _| {
                                ctx.check()?;
                                let (bytes, summary) = convert(&plan, ctx.cancel_token().flag())
                                    .map_err(|e| format!("{e:#}"))?;
                                ctx.check()?;
                                let stage = omni_core::jobs::JobStage::beside(&dest)
                                    .map_err(|e| e.to_string())?;
                                let staged = stage.file("export");
                                std::fs::write(&staged, &bytes).map_err(|e| e.to_string())?;
                                ctx.publish(&staged, &dest, omni_core::jobs::Collision::Refuse)
                                    .map_err(|e| {
                                        if e.contains("already exists") {
                                            "Choose a new file name. Existing files are protected"
                                                .to_owned()
                                        } else {
                                            e
                                        }
                                    })?;
                                ctx.completion_message(summary);
                                Ok(())
                            },
                        );
                        crate::jobs::JobManager::global(cx)
                            .update(cx, |jobs, cx| jobs.submit_observed(managed, cx).1)
                    }) else {
                        return;
                    };
                    let Ok(outcome) = rx.await else {
                        return;
                    };
                    match outcome.state {
                        omni_core::jobs::JobState::Succeeded => {
                            Ok(outcome.message.unwrap_or_else(|| "Exported".into()))
                        }
                        omni_core::jobs::JobState::Cancelled => Err(anyhow::anyhow!("Cancelled")),
                        _ => Err(anyhow::anyhow!(
                            outcome
                                .first_error
                                .unwrap_or_else(|| "Export failed".into())
                        )),
                    }
                }
            };
            let _ = workspace.update(cx, |workspace, cx| {
                let message = match result {
                    Ok(summary) => summary,
                    Err(e) => format!("Export failed — {e:#}"),
                };
                workspace.report_toast(message, cx);
            });
        })
        .detach();
    }

    // --- Chapter text selection (#394) ---

    /// Whether a live (non-collapsed) chapter selection exists — the gate
    /// for the Copy Selection registry row and the copy dispatch itself.
    pub(crate) fn epub_selection_live(&self) -> bool {
        self.epub_sel_map.is_some() && self.epub_sel.selection().is_some_and(|s| s.end > s.start)
    }

    /// Map a window point into the chapter's (line, byte-in-line)
    /// coordinates: nearest rendered line vertically (using the bounds
    /// captured at prepaint), then nearest glyph boundary horizontally via
    /// the text system's line layout. `None` without a live chapter map or
    /// rendered lines.
    fn epub_sel_hit(&self, position: Point<Pixels>, window: &Window) -> Option<(usize, usize)> {
        let map = self.epub_sel_map.as_ref()?;
        let bounds = self.epub_sel_line_bounds.lock().ok()?;
        if bounds.is_empty() {
            return None;
        }
        // Nearest line vertically by distance to its bounds.
        let mut best = (0usize, Pixels::MAX);
        for (i, b) in bounds.iter().enumerate() {
            let d = if position.y < b.origin.y {
                b.origin.y - position.y
            } else if position.y > b.bottom() {
                position.y - b.bottom()
            } else {
                Pixels::ZERO
            };
            if d < best.1 {
                best = (i, d);
            }
        }
        let line_no = best.0.min(map.line_count().saturating_sub(1));
        let line = map.line_text(line_no);
        if line.is_empty() {
            return Some((line_no, 0));
        }
        // Measure with the live reader typography (#396) so hit-testing
        // stays accurate as family and size change.
        let (family, size) = self
            .reader
            .as_ref()
            .map(|reader| {
                (
                    reader.prefs.font_family.clone(),
                    f32::from(reader.prefs.font_size),
                )
            })
            .unwrap_or_else(|| (".SystemUIFont".to_owned(), 14.0));
        let local_x = position.x - bounds[best.0].origin.x;
        let run = gpui::TextRun {
            len: line.len(),
            font: gpui::font(family),
            color: gpui::black(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let layout = window
            .text_system()
            .layout_line(line, px(size), &[run], None);
        Some((line_no, layout.closest_index_for_x(local_x).min(line.len())))
    }

    /// Left-press on the reading column: plain press starts a new selection
    /// at the hit point; shift-press extends the existing selection from
    /// its fixed anchor (PDF-viewer semantics). State half of the mouse
    /// handler, testable without GPUI.
    pub(crate) fn epub_selection_press(
        &mut self,
        position: Point<Pixels>,
        shift: bool,
        window: &Window,
    ) {
        if self.epub_sel_map.is_none() {
            return;
        }
        let Some((line, byte)) = self.epub_sel_hit(position, window) else {
            return;
        };
        let Some(map) = self.epub_sel_map.as_ref() else {
            return;
        };
        if shift && !self.epub_sel.is_empty() {
            self.epub_sel.extend(map, line, byte);
        } else {
            self.epub_sel.begin(map, line, byte);
        }
        self.epub_sel_drag = true;
    }

    /// Press-drag move: extends the selection head while the drag is live.
    pub(crate) fn epub_selection_drag(
        &mut self,
        position: Point<Pixels>,
        dragging: bool,
        window: &Window,
    ) {
        if !self.epub_sel_drag {
            return;
        }
        if !dragging {
            self.epub_sel_drag = false;
            return;
        }
        if self.epub_sel_map.is_none() {
            return;
        }
        let Some((line, byte)) = self.epub_sel_hit(position, window) else {
            return;
        };
        let Some(map) = self.epub_sel_map.as_ref() else {
            return;
        };
        self.epub_sel.extend(map, line, byte);
    }

    /// Release ends the drag but keeps the selection.
    pub(crate) fn epub_selection_release(&mut self) {
        self.epub_sel_drag = false;
    }

    /// The text Start Speaking reads (#464): the live chapter selection
    /// when one exists, else the current chapter's text. A loading or
    /// unavailable reader honestly offers nothing. Read-only.
    pub(crate) fn speech_text(&self) -> Option<String> {
        if let (Some(sel), Some(map)) = (self.epub_sel.selection(), self.epub_sel_map.as_ref()) {
            let text = omni_core::epub_selection::selection_text(map, sel);
            if !text.trim().is_empty() {
                return Some(text);
            }
        }
        let Some(reader) = &self.reader else {
            return None;
        };
        let ReaderContent::Available(text) = &reader.content else {
            return None;
        };
        let text = text.trim().to_owned();
        (!text.is_empty()).then_some(text)
    }

    /// Copy the chapter selection to the clipboard in reading order (#394).
    /// An empty or cleared selection is a silent no-op (no toast), and a
    /// successful copy shows no toast either, mirroring the PDF and
    /// spreadsheet copy paths. Read-only: never dirties the tab.
    fn copy_epub_selection(&mut self, cx: &mut Context<Self>) {
        if !self.epub_selection_live() {
            return;
        }
        let Some(map) = self.epub_sel_map.as_ref() else {
            return;
        };
        let Some(sel) = self.epub_sel.selection() else {
            return;
        };
        let text = omni_core::epub_selection::selection_text(map, sel);
        if text.is_empty() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    /// Test seam: build a live multi-char selection over the first line so
    /// windowed dispatch tests can exercise the Copy Selection gates
    /// without synthesizing pointer geometry.
    #[cfg(test)]
    pub(crate) fn epub_selection_set_for_test(&mut self) {
        let Some(map) = self.epub_sel_map.clone() else {
            return;
        };
        let len = map.line_text(0).len();
        if len == 0 {
            return;
        }
        self.epub_sel.begin(&map, 0, 0);
        self.epub_sel.extend(&map, 0, len);
    }

    /// The dedicated EPUB reading surface (#383): compact themed toolbar
    /// (previous / chapter picker / next, plus the pager's Auto and Hex
    /// entries) over a reading column, with an inline notice for a missing
    /// or unextractable chapter. Every color and size comes from the GPUI
    /// theme so both appearances stay legible.
    fn render_reader(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let reader = self.reader.as_ref().expect("reader present");
        let navigable = reader.navigable();
        let current_title = reader
            .chapters
            .get(reader.current)
            .map(|ch| ch.title.clone())
            .unwrap_or_else(|| "No chapters".to_owned());

        // Chapter picker: a bounded dropdown over the resolved chapter
        // list, disabled when there is nothing to navigate.
        let weak = cx.weak_entity();
        let entries = reader.chapters.clone();
        let picker = crate::ui::labeled_button("chapter-picker", gpui_component::Size::Small)
            .label(format!(
                "{} / {} · {}",
                reader.current + 1,
                entries.len(),
                current_title
            ))
            .disabled(!navigable)
            .dropdown_menu(move |menu, _, _| {
                let mut menu = menu;
                for (index, chapter) in entries.iter().enumerate() {
                    let weak = weak.clone();
                    let title = chapter.title.clone();
                    menu = menu.item(
                        PopupMenuItem::new(format!("{}. {}", index + 1, title)).on_click(
                            move |_, _, cx| {
                                let _ =
                                    weak.update(cx, |this, cx| this.chapter_selected(index, cx));
                            },
                        ),
                    );
                }
                menu
            });

        // #395: focused mode swaps the full chrome bar for a compact
        // reading strip — prev/next, the chapter picker, Copy Selection and
        // the exit toggle — so navigation and copy stay reachable inside
        // the mode while the pager controls fade away. Every entry point
        // rides the same registry commands as the default surface.
        let has_selection = self.epub_selection_live();
        let nav = if reader.focused {
            bar("epub-controls")
                .child(
                    button("Previous", cx, |this, w, cx| {
                        this.run(
                            Command::Viewer(ViewerCommand::Epub(EpubCommand::PreviousChapter)),
                            w,
                            cx,
                        )
                    })
                    .disabled(!reader.can_previous()),
                )
                .child(picker)
                .child(
                    button("Next", cx, |this, w, cx| {
                        this.run(
                            Command::Viewer(ViewerCommand::Epub(EpubCommand::NextChapter)),
                            w,
                            cx,
                        )
                    })
                    .disabled(!reader.can_next()),
                )
                .child(
                    button("Copy Selection", cx, |this, w, cx| {
                        this.run(
                            Command::Viewer(ViewerCommand::Epub(EpubCommand::CopySelection)),
                            w,
                            cx,
                        )
                    })
                    .disabled(!has_selection),
                )
                .child(button("Exit Focus", cx, |this, w, cx| {
                    this.run(
                        Command::Viewer(ViewerCommand::Epub(EpubCommand::ToggleFocusedReading)),
                        w,
                        cx,
                    )
                }))
        } else {
            let mut nav = bar("epub-controls")
                .child(
                    button("Previous", cx, |this, w, cx| {
                        this.run(
                            Command::Viewer(ViewerCommand::Epub(EpubCommand::PreviousChapter)),
                            w,
                            cx,
                        )
                    })
                    .disabled(!reader.can_previous()),
                )
                .child(picker)
                .child(
                    button("Next", cx, |this, w, cx| {
                        this.run(
                            Command::Viewer(ViewerCommand::Epub(EpubCommand::NextChapter)),
                            w,
                            cx,
                        )
                    })
                    .disabled(!reader.can_next()),
                )
                .child(button("Auto", cx, |this, w, cx| this.load(w, cx)))
                .child(button("Hex", cx, |this, w, cx| this.show_hex(w, cx)))
                .child(button("Refresh", cx, |this, w, cx| this.load(w, cx)));
            // #384: Export PDF rides the same registry command as the keyboard,
            // palette and context menu, so every entry point stays identical.
            nav = nav.child(
                button("Export PDF", cx, |this, w, cx| {
                    this.run(
                        Command::Viewer(ViewerCommand::Epub(EpubCommand::ExportPdf)),
                        w,
                        cx,
                    )
                })
                .disabled(!navigable),
            );
            // #396: per-book reader preferences ride the same registry
            // commands as every other entry point — bounded size stepping,
            // family cycling within the installed list, and the
            // Light/Dark/Sepia reader appearance.
            let prefs = &reader.prefs;
            nav = nav
                .child(button("A−", cx, |this, w, cx| {
                    this.run(
                        Command::Viewer(ViewerCommand::Epub(EpubCommand::DecreaseFontSize)),
                        w,
                        cx,
                    )
                }))
                .child(button("A+", cx, |this, w, cx| {
                    this.run(
                        Command::Viewer(ViewerCommand::Epub(EpubCommand::IncreaseFontSize)),
                        w,
                        cx,
                    )
                }))
                .child(
                    crate::ui::labeled_button("reader-font", gpui_component::Size::Small)
                        .label(format!("Font: {}", prefs.font_family))
                        .on_press(cx.listener(move |this, _, w, cx| {
                            this.run(
                                Command::Viewer(ViewerCommand::Epub(EpubCommand::CycleFontFamily)),
                                w,
                                cx,
                            )
                        })),
                )
                .child(
                    crate::ui::labeled_button("reader-appearance", gpui_component::Size::Small)
                        .label(format!("Appearance: {}", prefs.appearance.label()))
                        .on_press(cx.listener(move |this, _, w, cx| {
                            this.run(
                                Command::Viewer(ViewerCommand::Epub(EpubCommand::CycleAppearance)),
                                w,
                                cx,
                            )
                        })),
                );
            for (label, cmd) in [
                ("Open With…", Command::OpenWith),
                ("Show in Finder", Command::ShowInFinder),
            ] {
                nav = nav.child(button(label, cx, move |this, w, cx| this.run(cmd, w, cx)));
            }
            nav
        };

        // Chapter body: themed reading column, or an inline notice when
        // the chapter file is missing / unextractable — never a blank
        // surface, never a panic. Text renders as selectable line boxes
        // (#394): pointer events on the scroll container map into the pure
        // selection model, and selected lines get per-line highlights.
        //
        // #396: the reader appearance is reader-scoped — family, size and
        // Light/Dark/Sepia colors land on this one shared element that both
        // the chapter-picker and focused modes render through, and never
        // touch the app-wide appearance setting or any other surface.
        let theme = cx.theme();
        let reader_prefs = reader.prefs.clone();
        let (reader_bg, reader_fg) = reader_prefs.appearance.colors();
        let mut content = div()
            .id("epub-content")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.epub_scroll)
            .px_2()
            .py_3()
            // #397: wheel events over a displayed chapter mark the reading
            // position dirty for the debounced save. GPUI's own handler
            // applies the delta to the tracked scroll handle; the save reads
            // the settled offset at wake time, so this listener only marks.
            .on_scroll(cx.listener(|this, _: &gpui::ScrollEvent, _, cx| {
                if let Some(reader) = &mut this.reader
                    && matches!(reader.content, ReaderContent::Available(_))
                {
                    reader.position_dirty = true;
                    this.schedule_prefs_save(cx);
                }
            }))
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    this.epub_selection_press(event.position, event.modifiers.shift, window);
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
                let was_drag = this.epub_sel_drag;
                this.epub_selection_drag(event.position, event.dragging(), window);
                if this.epub_sel_drag || (was_drag && !this.epub_sel_drag) {
                    cx.notify();
                }
            }))
            .on_mouse_up(
                gpui::MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, _| {
                    this.epub_selection_release();
                }),
            )
            .bg(rgba(reader_bg))
            .text_color(rgba(reader_fg))
            .font_family(reader_prefs.font_family.clone())
            .text_size(px(f32::from(reader_prefs.font_size)));
        if !navigable {
            content = content.child(
                div()
                    .rounded_md()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.muted)
                    .p_2()
                    .text_color(theme.muted_foreground)
                    .child("This book has no navigable chapters."),
            );
        } else {
            match &reader.content {
                ReaderContent::Loading => {
                    // Inherits the reader-scoped foreground (#396).
                    content = content.child(div().child(gpui::Text::new(
                        "epub-loading-chapter".into(),
                        "Loading chapter…".into(),
                    )));
                }
                ReaderContent::Available(text) => {
                    // Selectable line boxes (#394): one div per rendered
                    // line, in reading order, so hit-testing and highlights
                    // are line-accurate. Bounds are captured at prepaint so
                    // the pointer handlers can map into (line, byte)
                    // coordinates without re-walking the element tree.
                    let map = ChapterLineMap::new(text);
                    let mut selected = vec![false; map.line_count()];
                    if self.epub_selection_live()
                        && let Some(sel) = self.epub_sel.selection()
                    {
                        for (line, _, _) in
                            omni_core::epub_selection::selection_line_spans(&map, sel)
                        {
                            if let Some(flag) = selected.get_mut(line) {
                                *flag = true;
                            }
                        }
                    }
                    let bounds_arc = self.epub_sel_line_bounds.clone();
                    let mut column = div()
                        .max_w(px(720.))
                        // Family, size and reader-scoped color inherit from
                        // the shared chapter-body container (#396).
                        .on_children_prepainted(move |children, _, _| {
                            if let Ok(mut slot) = bounds_arc.lock() {
                                *slot = children;
                            }
                        });
                    for i in 0..map.line_count() {
                        let line = map.line_text(i).to_owned();
                        column = column.child(
                            div()
                                .id(("epub-line", i))
                                .w_full()
                                .when(selected[i], |row| row.bg(rgba(0x3b82f633)))
                                .child(if line.is_empty() {
                                    "\u{00a0}".to_owned()
                                } else {
                                    line
                                }),
                        );
                    }
                    content = content.child(column);
                }
                ReaderContent::Unavailable => {
                    content = content.child(
                        div()
                            .rounded_md()
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.muted)
                            .p_2()
                            .text_color(theme.muted_foreground)
                            .child(
                                "This chapter's file is missing or could not be extracted. \
                                 Use the chapter picker to choose another chapter.",
                            ),
                    );
                }
            }
        }

        // Context menu: the same registry rows the palette and shortcuts
        // show, plus the shared external-handoff tail.
        let rows = self.menu_entries();
        let run_cb = self.shell.workspace_run.clone();
        self.shell
            .surface("epub-surface", crate::command_registry::KEY_CTX_EPUB)
            .flex()
            .flex_col()
            .gap_1()
            .bg(theme.background)
            .text_color(theme.foreground)
            .text_size(px(13.))
            .overflow_hidden()
            .child(nav)
            .child(content)
            .children(self.reader.as_ref().and_then(|reader| {
                let chapter = reader.chapters.get(reader.current)?;
                Some(announce(
                    "chapter-announcement",
                    format!(
                        "Chapter {} of {}: {}",
                        reader.current + 1,
                        reader.chapters.len(),
                        chapter.title
                    ),
                ))
            }))
            .when_some(self.notice.clone(), |surface, message| {
                surface.child(
                    div()
                        .px_2()
                        .truncate()
                        .child(LiveRegion::new("epub-notice", message)),
                )
            })
            .context_menu(move |menu, w, _cx| {
                crate::viewer_shell::fill_popup_menu(menu, &rows, &run_cb, w)
            })
            .into_any_element()
    }
}

impl EpubView {
    /// What the view can run right now: exports need the opened book, and
    /// Copy Selection (#394) a live chapter selection.
    fn offers_command(&self, command: &Command) -> bool {
        if *command == Command::Viewer(ViewerCommand::Epub(EpubCommand::CopySelection)) {
            return self.epub_selection_live();
        }
        !crate::command_registry::is_export(command) || self.is_loaded()
    }

    /// The reading surface's context menu.
    pub(crate) fn menu_entries(&self) -> Vec<ViewerMenuEntry> {
        menu_for(self.shell.watch.path(), &self.shell.facts, |command| {
            self.offers_command(command)
        })
    }
}

fn menu_for(
    path: &Path,
    facts: &crate::offer::SharedFacts,
    view: impl Fn(&Command) -> bool,
) -> Vec<ViewerMenuEntry> {
    crate::offer::menu(
        path,
        omni_core::ViewerKind::Epub,
        Default::default(),
        facts,
        |command| {
            matches!(
                command,
                Command::Viewer(ViewerCommand::Epub(_)) | Command::EditMetadata | Command::Convert
            )
        },
        view,
    )
    .build()
}

/// The menu of a loaded book, with or without a selection.
#[cfg(test)]
pub(crate) fn menu_entries(has_selection: bool) -> Vec<ViewerMenuEntry> {
    let copy = Command::Viewer(ViewerCommand::Epub(EpubCommand::CopySelection));
    menu_for(Path::new("book.epub"), &Default::default(), |command| {
        has_selection || *command != copy
    })
}

fn file_stem(path: &Path) -> String {
    path.file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("book")
        .to_owned()
}

impl TabCapabilities for gpui::Entity<EpubView> {
    fn edits(&self) -> Option<&dyn TabEdits> {
        None
    }

    fn offers(&self, command: &crate::commands::Command, cx: &gpui::App) -> bool {
        self.read(cx).offers_command(command)
    }

    fn activity(&self, _: &gpui::App) -> Activity {
        Activity::Idle
    }

    fn is_oversized(&self) -> bool {
        false
    }

    fn summary(&self, _: Option<&std::path::Path>, cx: &gpui::App) -> TabSummary {
        self.read(cx).summary(cx)
    }

    fn inspector_metadata(&self, cx: &gpui::App) -> Vec<(String, String)> {
        self.read(cx).metadata(cx)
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
        Some(self)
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
        Some(crate::toolbar::ToolbarLive::new(
            &crate::toolbar::reader::DECL,
        ))
    }

    fn focus_target(&self, cx: &gpui::App) -> Option<gpui::FocusHandle> {
        Some(gpui::Focusable::focus_handle(self, cx))
    }

    fn element(&self) -> gpui::AnyElement {
        use gpui::IntoElement as _;
        self.clone().into_any_element()
    }
}

impl ViewerVerbs for gpui::Entity<EpubView> {
    fn file_facts<'a>(&self, cx: &'a gpui::App) -> &'a crate::offer::SharedFacts {
        &self.read(cx).shell.facts
    }

    fn zoom_command(&self, _: ZoomGesture) -> Option<crate::viewer_commands::ViewerCommand> {
        None
    }

    fn dispatch(
        &self,
        command: crate::viewer_commands::ViewerCommand,
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) -> bool {
        let crate::viewer_commands::ViewerCommand::Epub(command) = command else {
            return false;
        };
        self.update(cx, |view, cx| view.apply_epub_command(command, window, cx));
        true
    }
}

impl Focusable for EpubView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match &self.fallback {
            Some(fallback) => fallback.view.focus_handle(cx),
            None => self.shell.focus.clone(),
        }
    }
}

fn button(
    label: &'static str,
    cx: &Context<EpubView>,
    run: impl Fn(&mut EpubView, &mut Window, &mut Context<EpubView>) + 'static,
) -> Button {
    crate::ui::labeled_button(label, gpui_component::Size::Small)
        .label(label)
        .on_click(cx.listener(move |this, _, w, cx| run(this, w, cx)))
}

fn bar(id: &'static str) -> impl IntoElement + ParentElement {
    div()
        .id(id)
        .flex()
        .items_center()
        .w_full()
        .flex_shrink_0()
        .overflow_x_scroll()
        .gap_1()
        .px_1()
}

impl Render for EpubView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(fallback) = &self.fallback {
            return div()
                .size_full()
                .child(fallback.view.clone())
                .into_any_element();
        }
        if self.reader.is_some() {
            return self.render_reader(cx);
        }
        self.shell
            .surface("epub-loading-surface", "EpubReader")
            .p_2()
            .text_size(px(13.))
            .child(gpui::Text::new("epub-loading".into(), "Loading…".into()))
            .into_any_element()
    }
}
