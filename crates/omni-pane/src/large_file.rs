use crate::epub_reader::{ReaderContent, ReaderState};
use crate::file_watch::{FileWatch, Stamp};
use gpui::{
    App, ClipboardItem, Context, Entity, FocusHandle, Focusable, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, PathPromptOptions, Pixels, Point, Render, Window, div, prelude::*, px, rgba,
};
use gpui_component::{
    ActiveTheme, Disableable, Sizable,
    button::Button,
    input::{Input, InputState},
    menu::{ContextMenuExt, DropdownMenu, PopupMenuItem},
};
use omni_core::epub_selection::{ChapterLineMap, ChapterSelectionModel};
use omni_core::pager::{self, Encoding, Mode, Preview, Request, Search};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

pub struct LargeFile {
    watch: FileWatch,
    input: Entity<InputState>,
    location: Entity<InputState>,
    query: Entity<InputState>,
    request: Request,
    last_find: Option<String>,
    preview: Option<Preview>,
    /// The dedicated EPUB reading surface's state (#383): `Some` once the
    /// pager classifies the file as an EPUB book and its resolved chapter
    /// list is parsed; purely additive over the pager surfaces.
    reader: Option<ReaderState>,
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
    size: u64,
    initial_size: Option<u64>,
    error: Option<String>,
    notice: Option<String>,
    cancel: Arc<AtomicBool>,
    pub(crate) workspace_run: Option<Arc<dyn Fn(crate::commands::Command, &mut Window, &mut App)>>,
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
            input: cx.new(|cx| {
                InputState::new(window, cx)
                    .multi_line(true)
                    .soft_wrap(false)
            }),
            location: cx
                .new(|cx| InputState::new(window, cx).placeholder("Byte, start+length, #1-3")),
            query: cx.new(|cx| InputState::new(window, cx).placeholder("Literal text")),
            request: Request::default(),
            last_find: None,
            preview: None,
            reader: None,
            epub_sel: ChapterSelectionModel::new(),
            epub_sel_map: None,
            epub_sel_drag: false,
            epub_sel_line_bounds: Arc::new(Mutex::new(Vec::new())),
            prefs_generation: 0,
            epub_scroll: gpui::ScrollHandle::new(),
            size: 0,
            initial_size: None,
            error: None,
            notice: None,
            cancel: Arc::default(),
            workspace_run: Some(on_command),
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

    fn load(&mut self, req: Request, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Arc::default();
        let cancelled = self.cancel.clone();
        self.watch.bump();
        let generation = self.watch.generation();
        let path = self.watch.path().to_owned();
        self.last_find = None;
        self.request = req.clone();
        // Clear the entire snapshot (including export actions and footer) before
        // submitting the read. A failed read never inherits the previous range.
        self.preview = None;
        self.reader = None;
        self.error = None;
        self.notice = None;
        self.size = 0;
        self.input
            .update(cx, |input, cx| input.set_value("", window, cx));
        cx.notify();
        let work = cx.background_executor().spawn(async move {
            let stamp = Stamp::read(&path);
            let result = pager::read(&path, &req, cancelled).map_err(|e| {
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
                        // The pager classified the file as an EPUB book
                        // overview (#383): swap in the dedicated reading
                        // surface and parse its resolved chapter list.
                        if view.mode == Mode::Archive(None) && view.summary.starts_with("EPUB") {
                            this.open_reader(cx);
                        }
                        let text = std::mem::take(&mut view.text);
                        this.input
                            .update(cx, |input, cx| input.set_value(text, w, cx));
                        this.preview = Some(view);
                    }
                    Err(error) => this.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn export(&self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(output) = self.preview.as_ref().and_then(|p| p.outputs.get(i)) else {
            return;
        };
        let data = output.data.clone();
        let directory = self.watch.path().parent().unwrap_or(Path::new("."));
        let answer = cx.prompt_for_new_path(directory, Some(output.filename));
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
        let answer = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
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

    // --- EPUB reading surface (#383) ---

    /// The live reader state, for dispatch tests and toolbar rendering.
    pub(crate) fn reader(&self) -> Option<&ReaderState> {
        self.reader.as_ref()
    }

    /// The whole-book PDF export plan (#384): the reading surface's
    /// resolved `(title, member)` pairs in reading order, or `None` without
    /// a reader or with zero chapters (which refuses the export).
    pub(crate) fn epub_export_plan(&self) -> Option<Vec<(String, String)>> {
        self.reader.as_ref().and_then(ReaderState::export_plan)
    }

    /// Parse the book's package + navigation off the main thread and adopt
    /// the resolved chapter list. A book that no longer parses keeps the
    /// pager's own surface (reader stays `None`).
    fn open_reader(&mut self, cx: &mut Context<Self>) {
        let generation = self.watch.generation();
        let path = self.watch.path().to_owned();
        let cancel = Arc::new(AtomicBool::new(false));
        let work = cx
            .background_executor()
            .spawn(async move { omni_core::pager::epub_book(&path, &cancel).ok().flatten() });
        cx.spawn(async move |weak, cx| {
            let book = work.await;
            let _ = weak.update(cx, |this, cx| {
                if !this.watch.fresh(generation) {
                    return;
                }
                let Some(book) = book else {
                    return;
                };
                // #396: restore this book's reader preferences from its
                // sidecar before the first render — a corrupt, truncated or
                // missing sidecar degrades to the validated defaults, so
                // reading never blocks on local state.
                let mut reader = ReaderState::from_book(&book);
                let path = this.watch.path().to_owned();
                let canonical = path.canonicalize().unwrap_or(path);
                reader.prefs =
                    omni_core::epub_prefs::load_reader_prefs(&omni_core::epub_prefs::sidecar_path(
                        &crate::files::reader_prefs_dir(),
                        &canonical,
                    ));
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
        let path = self.watch.path().to_owned();
        let cancel = Arc::new(AtomicBool::new(false));
        let work = cx
            .background_executor()
            .spawn(async move { omni_core::pager::epub_chapter_content(&path, &member, &cancel) });
        cx.spawn(async move |weak, cx| {
            let result = work.await;
            let _ = weak.update(cx, |this, cx| {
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
    pub(crate) fn chapter_command(
        &mut self,
        cmd: crate::commands::Command,
        cx: &mut Context<Self>,
    ) {
        let Some(reader) = &mut self.reader else {
            return;
        };
        match cmd {
            crate::commands::Command::NextChapter => reader.go_next(),
            crate::commands::Command::PreviousChapter => reader.go_previous(),
            _ => return,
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
    pub(crate) fn toggle_epub_focused(&mut self, cx: &mut Context<Self>) {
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
    pub(crate) fn reader_pref_command(
        &mut self,
        cmd: crate::commands::Command,
        cx: &mut Context<Self>,
    ) {
        let Some(reader) = &mut self.reader else {
            return;
        };
        let changed = match cmd {
            crate::commands::Command::IncreaseReaderFontSize => reader.prefs.step_font_size(true),
            crate::commands::Command::DecreaseReaderFontSize => reader.prefs.step_font_size(false),
            crate::commands::Command::CycleReaderFontFamily => reader.prefs.cycle_font_family(),
            crate::commands::Command::CycleReaderAppearance => reader.prefs.cycle_appearance(),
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
                let path = this.watch.path().to_owned();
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

    /// Copy the chapter selection to the clipboard in reading order (#394).
    /// An empty or cleared selection is a silent no-op (no toast), and a
    /// successful copy shows no toast either, mirroring the PDF and
    /// spreadsheet copy paths. Read-only: never dirties the tab.
    pub(crate) fn copy_epub_selection(&mut self, cx: &mut Context<Self>) {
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
    Button::new(label)
        .label(label)
        .small()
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

impl Render for LargeFile {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = self.preview.as_ref();
        if let Some(view) = view
            && view.mode == Mode::Video
        {
            return self.render_video_card(view, cx).into_any_element();
        }
        // The dedicated EPUB reading surface (#383): replaces the generic
        // pager body only once the resolved chapter list is parsed; the
        // Auto/Hex/Archive pager paths stay reachable from its toolbar.
        if self.reader.is_some() {
            return self.render_epub_reader(cx).into_any_element();
        }
        let has_text = !self.input.read(cx).value().is_empty();
        let mut nav = bar("page-controls");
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
            if !matches!(view.mode, Mode::Archive(None)) || has_text {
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
            ("Show in Finder", crate::commands::Command::ShowInFinder),
        ] {
            nav = nav.child(button(label, cx, move |this, w, cx| {
                if let Some(run) = &this.workspace_run {
                    run(cmd, w, cx)
                }
            }));
        }
        let mut body = div()
            .size_full()
            .flex()
            .flex_col()
            .gap_1()
            .text_size(px(13.))
            .overflow_hidden()
            .child(nav);
        if let Some(Mode::Bytes(encoding)) = view.map(|v| &v.mode) {
            let encoding = *encoding;
            let mut controls = bar("page-mode")
                .child(
                    div()
                        .w(px(174.))
                        .flex_shrink_0()
                        .child(Input::new(&self.location).small()),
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
            body = body.child(controls);
        }
        if let Some(view) = view {
            let mut actions = bar("page-actions");
            if !matches!(view.mode, Mode::Archive(Some(_))) {
                actions = actions.child(
                    div()
                        .w(px(140.))
                        .flex_shrink_0()
                        .child(Input::new(&self.query).small()),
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
            body = body.child(actions);
            if let Some(warning) = &view.warning {
                body = body.child(div().px_2().truncate().child(warning.clone()));
            }
            if matches!(view.mode, Mode::Sqlite(None) | Mode::Archive(None)) {
                let mut list = div()
                    .id(("entry-list", self.watch.generation()))
                    .w_full()
                    .min_h_0()
                    .flex_1()
                    .overflow_y_scroll();
                for (i, (label, key)) in view.choices.iter().enumerate() {
                    let key = key.clone();
                    let sqlite = matches!(view.mode, Mode::Sqlite(_));
                    list = list.child(
                        div()
                            .id(("entry", i))
                            .truncate()
                            .px_2()
                            .py_1()
                            .child(label.clone())
                            .when(!key.is_empty(), |row| {
                                row.cursor_pointer()
                                    .hover(|s| s.bg(cx.theme().muted))
                                    .on_click(cx.listener(move |this, _, w, cx| {
                                        let mode = if sqlite {
                                            Mode::Sqlite(Some(key.clone()))
                                        } else {
                                            Mode::Archive(Some(key.clone()))
                                        };
                                        this.query
                                            .update(cx, |state, cx| state.set_value("", w, cx));
                                        this.load(
                                            Request {
                                                mode,
                                                ..Request::default()
                                            },
                                            w,
                                            cx,
                                        );
                                    }))
                            })
                            .when(label.is_empty(), |row| row.child("Unnamed")),
                    );
                }
                if view.choices.is_empty() {
                    list = list.child(div().p_2().child("No matching entries"));
                }
                body = body.child(list);
            }
            if !matches!(view.mode, Mode::Archive(None)) || has_text {
                body = body.child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .font_family("Menlo")
                        .child(Input::new(&self.input).h_full().disabled(true)),
                );
            }
        } else {
            body = body.child(
                div()
                    .p_2()
                    .child(self.error.clone().unwrap_or_else(|| "Loading…".into())),
            );
        }
        if let Some(message) = &self.notice {
            body = body.child(div().px_2().truncate().child(message.clone()));
        }
        body.into_any_element()
    }
}

impl LargeFile {
    /// The dedicated EPUB reading surface (#383): compact themed toolbar
    /// (previous / chapter picker / next, plus the pager's Auto and Hex
    /// entries) over a reading column, with an inline notice for a missing
    /// or unextractable chapter. Every color and size comes from the GPUI
    /// theme so both appearances stay legible.
    fn render_epub_reader(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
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
        let picker = Button::new("chapter-picker")
            .label(format!(
                "{} / {} · {}",
                reader.current + 1,
                entries.len(),
                current_title
            ))
            .small()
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
                    button("Previous", cx, |this, _, cx| {
                        this.chapter_command(crate::commands::Command::PreviousChapter, cx)
                    })
                    .disabled(!reader.can_previous()),
                )
                .child(picker)
                .child(
                    button("Next", cx, |this, _, cx| {
                        this.chapter_command(crate::commands::Command::NextChapter, cx)
                    })
                    .disabled(!reader.can_next()),
                )
                .child(
                    button("Copy Selection", cx, |this, w, cx| {
                        if let Some(run) = &this.workspace_run {
                            run(crate::commands::Command::CopyEpubSelection, w, cx)
                        }
                    })
                    .disabled(!has_selection),
                )
                .child(button("Exit Focus", cx, |this, w, cx| {
                    if let Some(run) = &this.workspace_run {
                        run(crate::commands::Command::ToggleFocusedReading, w, cx)
                    }
                }))
        } else {
            let mut nav = bar("epub-controls")
                .child(
                    button("Previous", cx, |this, _, cx| {
                        this.chapter_command(crate::commands::Command::PreviousChapter, cx)
                    })
                    .disabled(!reader.can_previous()),
                )
                .child(picker)
                .child(
                    button("Next", cx, |this, _, cx| {
                        this.chapter_command(crate::commands::Command::NextChapter, cx)
                    })
                    .disabled(!reader.can_next()),
                )
                .child(button("Auto", cx, |this, w, cx| {
                    this.load(Request::default(), w, cx)
                }))
                .child(button("Hex", cx, |this, w, cx| {
                    this.load(
                        Request {
                            mode: Mode::Bytes(Encoding::Hex),
                            offset: 0,
                            ..Request::default()
                        },
                        w,
                        cx,
                    )
                }))
                .child(button("Refresh", cx, |this, w, cx| {
                    this.load(this.request.clone(), w, cx)
                }));
            // #384: Export PDF rides the same registry command as the keyboard,
            // palette and context menu, so every entry point stays identical.
            nav = nav.child(
                button("Export PDF", cx, |this, w, cx| {
                    if let Some(run) = &this.workspace_run {
                        run(crate::commands::Command::ExportEpubPdf, w, cx)
                    }
                })
                .disabled(!navigable),
            );
            // #396: per-book reader preferences ride the same registry
            // commands as every other entry point — bounded size stepping,
            // family cycling within the installed list, and the
            // Light/Dark/Sepia reader appearance.
            let prefs = &reader.prefs;
            nav = nav
                .child(button("A−", cx, |this, _, cx| {
                    this.reader_pref_command(crate::commands::Command::DecreaseReaderFontSize, cx)
                }))
                .child(button("A+", cx, |this, _, cx| {
                    this.reader_pref_command(crate::commands::Command::IncreaseReaderFontSize, cx)
                }))
                .child(
                    Button::new("reader-font")
                        .label(format!("Font: {}", prefs.font_family))
                        .small()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.reader_pref_command(
                                crate::commands::Command::CycleReaderFontFamily,
                                cx,
                            )
                        })),
                )
                .child(
                    Button::new("reader-appearance")
                        .label(format!("Appearance: {}", prefs.appearance.label()))
                        .small()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.reader_pref_command(
                                crate::commands::Command::CycleReaderAppearance,
                                cx,
                            )
                        })),
                );
            for (label, cmd) in [
                ("Open With…", crate::commands::Command::OpenWith),
                ("Show in Finder", crate::commands::Command::ShowInFinder),
            ] {
                nav = nav.child(button(label, cx, move |this, w, cx| {
                    if let Some(run) = &this.workspace_run {
                        run(cmd, w, cx)
                    }
                }));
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
            .on_scroll_wheel(cx.listener(|this, _: &gpui::ScrollWheelEvent, _, cx| {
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
                    content = content.child(div().child("Loading chapter…"));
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
        // show, plus the shared external-handoff tail. Copy Selection
        // appears only while a chapter selection is live (#394); the
        // focused-reading toggle is present in both surfaces (#395).
        let rows = crate::viewer_shell::ViewerMenuBuilder::registry(|c| {
            if matches!(c, crate::commands::Command::CopyEpubSelection) {
                return has_selection;
            }
            matches!(
                c,
                crate::commands::Command::NextChapter
                    | crate::commands::Command::PreviousChapter
                    | crate::commands::Command::ExportEpubPdf
                    | crate::commands::Command::ToggleFocusedReading
                    | crate::commands::Command::ExportEpubText(_)
                    | crate::commands::Command::ExportEpubMarkdown(_)
            )
        })
        .build();
        let run_cb = self.workspace_run.clone();
        div()
            .id("epub-surface")
            .key_context(crate::command_registry::KEY_CTX_EPUB)
            .size_full()
            .flex()
            .flex_col()
            .gap_1()
            .bg(theme.background)
            .text_color(theme.foreground)
            .text_size(px(13.))
            .overflow_hidden()
            .child(nav)
            .child(content)
            .when_some(self.notice.clone(), |surface, message| {
                surface.child(div().px_2().truncate().child(message))
            })
            .context_menu(move |menu, w, _cx| {
                crate::viewer_shell::fill_popup_menu(menu, &rows, &run_cb, w)
            })
            .into_any_element()
    }

    fn render_video_card(&self, view: &Preview, cx: &mut Context<Self>) -> gpui::Div {
        let mut nav = bar("video-controls")
            .child(button("Open With…", cx, |this, w, cx| {
                if let Some(run) = &this.workspace_run {
                    run(crate::commands::Command::OpenWith, w, cx);
                }
            }))
            .child(button("Show in Finder", cx, |this, w, cx| {
                if let Some(run) = &this.workspace_run {
                    run(crate::commands::Command::ShowInFinder, w, cx);
                }
            }))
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
            body = body.child(div().px_2().truncate().child(message.clone()));
        }
        body
    }
}
