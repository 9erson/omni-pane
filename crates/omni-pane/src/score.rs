//! Score tab (#668): a MusicXML file as engraved pages. `omni_core::score`
//! reads the file, [`crate::score_engine`] lays it out, and this view shows
//! the pages with the PDF viewer's layouts, zoom and keys. It never changes the
//! file: editing is the workspace's (`score_source`), which gives the text of
//! an open document to the same view (`live`).
//!
//! Measures are named by their index in [`Score::measures`] throughout;
//! [`PageMap`] says where each one is on the pages.

mod hud;
mod live;
mod pages;
mod playback;
pub(crate) mod synth;
#[cfg(test)]
pub(crate) mod testing;
mod track;

use crate::{
    commands::Command,
    file_watch,
    pdf::PageBitmapLru,
    score_engine::{EngraveOptions, Engraver, Stop},
    tab_capabilities::{Activity, TabCapabilities, TabEdits, ViewerVerbs, ZoomGesture},
    viewer_commands::{ScoreCommand, ViewerCommand},
    viewer_shell::{ViewerMenuEntry, ViewerShell, fill_popup_menu, render_error_card},
};
use gpui::{
    AnyElement, App, Bounds, Context, Entity, FocusHandle, Focusable, Pixels, RenderImage, Task,
    UniformListScrollHandle, Window, div, prelude::*, px,
};
use gpui_component::{
    ActiveTheme,
    input::{InputEvent, InputState},
    menu::ContextMenuExt,
};
use omni_core::{
    MediaState, Resource,
    pdf_reading::PdfLayoutMode,
    score::{self, Diagnostic, OutlineKind, PageMap, Score, ScoreFormat},
    source_info::{OUTLINE_CAP, OutlineData, OutlineEntry},
    tab_footer::{TabFooterInfo, TabSummary},
    viewer::ZoomState,
};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
};

/// Rows shown per list; long scores have thousands of marks.
const MAX_ROWS: usize = 200;
/// Paper for files that name none: A4.
const DEFAULT_PAGE_MM: (f64, f64) = (210., 297.);
/// Points per millimetre: as in a PDF, 100% shows a point as a pixel.
const POINTS_PER_MM: f64 = 72. / 25.4;

/// The command that jumps to a measure by its index.
pub(crate) fn show_measure(measure: usize) -> Command {
    Command::Viewer(ViewerCommand::Score(ScoreCommand::ShowMeasure(measure)))
}

/// A score read and laid out, or the reason it was not.
pub(crate) struct Engraved {
    score: Score,
    engraver: Result<Engraver, String>,
    /// Paper width and height in points.
    page_size: (f64, f64),
}

impl Engraved {
    /// The pages alone, for an export.
    pub(crate) fn into_engraver(self) -> Result<Engraver, String> {
        self.engraver
    }
}

/// Read and engrave MusicXML text. Blocks for as long as the engraver takes,
/// or until `stop`.
pub(crate) fn engrave_source(source: &str, stop: &Stop) -> Engraved {
    let source = source.trim_start_matches('\u{feff}');
    let reading = score::read(source);
    let paper = reading.score.page;
    let mut options = EngraveOptions {
        page_mm: paper.size_mm.unwrap_or(DEFAULT_PAGE_MM),
        ..Default::default()
    };
    if let Some(staff) = paper.staff_mm {
        options.staff_mm = staff;
    }
    let engraver = match &reading.engravable {
        Some(text) => Engraver::new(score::tag_measures(text), options, stop),
        None => Err("There is no music in this score".into()),
    };
    let (width, height) = options.page_mm;
    Engraved {
        score: reading.score,
        engraver,
        page_size: (width * POINTS_PER_MM, height * POINTS_PER_MM),
    }
}

/// A row in the problem list.
#[derive(Clone, Debug, PartialEq)]
struct Problem {
    label: String,
    /// One-based line in the source, for a problem the reader found.
    line: Option<usize>,
    /// Where the row jumps to in a score without editable source.
    measure: Option<usize>,
}

/// What the reader found, then what the engraver reported.
fn problems(score: &Score, warnings: &[String]) -> Vec<Problem> {
    let mut rows: Vec<_> = score
        .diagnostics
        .iter()
        .map(|problem| Problem {
            label: problem_label(problem),
            line: Some(problem.line),
            measure: problem.index,
        })
        .collect();
    let mut seen = HashSet::new();
    for warning in warnings {
        let text = warning.trim_start_matches("[Warning]").trim();
        // The reader reports every such note, with its line.
        let known = text.contains("Unsupported step value");
        if !known && seen.insert(text) && seen.len() <= MAX_ROWS {
            rows.push(Problem {
                label: format!("Engraving: {text}"),
                line: None,
                measure: None,
            });
        }
    }
    rows
}

/// Where the next layout scrolls to.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Goal {
    Page(usize),
    Measure(usize),
    /// A measure the playhead reached, which is not highlighted.
    Follow(usize),
    /// The foot of a page turned back to.
    Foot(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GoTo {
    Page,
    Measure,
}

pub(crate) struct ScoreView {
    shell: ViewerShell,
    /// The pages come from an open document's text, not from the file.
    hosted: bool,
    /// Why the pages are older than the text.
    stale: Option<String>,
    /// The place to return to once a draft has that many pages again.
    resume: Option<live::Resume>,
    format: ScoreFormat,
    score: Option<Arc<Score>>,
    problems: Vec<Problem>,
    problems_open: bool,
    engraver: Option<Arc<Engraver>>,
    /// Why there are no pages.
    engrave_error: Option<String>,
    map: PageMap,
    page_size: (f64, f64),

    zoom: ZoomState,
    layout: PdfLayoutMode,
    page: usize,
    /// The measure in view, which the footer describes.
    measure: Option<usize>,
    /// The measure last jumped to, highlighted until the user scrolls.
    marked: Option<usize>,
    goal: Option<Goal>,
    /// The scroll position a jump led to. `page` and `measure` stay on its
    /// target until the user scrolls away.
    pinned: Option<f64>,
    scroll: UniformListScrollHandle,
    viewport: Bounds<Pixels>,
    backing_scale: f64,
    /// Points per pixel at 100%, from the Actual Size preference.
    print_unit: f64,
    /// The scroll position at the last layout.
    laid_out_at: f64,
    /// Wheel travel towards the next page in Single Page.
    wheel_travel: f64,

    /// Page bitmaps by page and [`Self::raster_key`].
    rasters: PageBitmapLru<Arc<RenderImage>>,
    in_flight: HashSet<(u32, u32)>,
    failed: HashMap<usize, String>,
    /// Counts engravings, so a new one replaces old bitmaps as it arrives.
    edition: u32,
    /// The scale bitmaps are made at; follows the zoom once it rests.
    settled: Option<f64>,
    settling: Option<Task<()>>,

    hud_visible: bool,
    hud_hover: bool,
    hud_timer: Option<Task<()>>,
    go_to: Option<GoTo>,
    go_to_input: Entity<InputState>,
    go_to_error: Option<String>,

    playback: playback::Playback,
}

impl ScoreView {
    pub(crate) fn new(
        path: PathBuf,
        zoom: ZoomState,
        page: u32,
        layout: PdfLayoutMode,
        run: Arc<dyn Fn(Command, &mut Window, &mut App)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::build(path, zoom, page, layout, run, window, cx);
        this.reload(window, cx);
        file_watch::poll_loop(
            window,
            cx,
            |this| &this.shell.watch,
            |this| &mut this.shell.watch,
            Self::reload,
        );
        this
    }

    fn build(
        path: PathBuf,
        zoom: ZoomState,
        page: u32,
        layout: PdfLayoutMode,
        run: Arc<dyn Fn(Command, &mut Window, &mut App)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.on_release(|this, cx| {
            for image in this.rasters.clear() {
                cx.drop_image(image, None);
            }
        })
        .detach();
        let go_to_input = cx.new(|cx| InputState::new(window, cx));
        cx.subscribe_in(&go_to_input, window, |this, _, event, _, cx| {
            if matches!(event, InputEvent::Change) && this.go_to_error.take().is_some() {
                cx.notify();
            }
        })
        .detach();
        Self {
            shell: ViewerShell::new(&path, run, cx),
            hosted: false,
            stale: None,
            resume: None,
            format: ScoreFormat::MusicXml,
            score: None,
            problems: Vec::new(),
            problems_open: false,
            engraver: None,
            engrave_error: None,
            map: PageMap::default(),
            page_size: (0., 0.),
            zoom,
            layout,
            page: page as usize,
            measure: None,
            marked: None,
            goal: Some(Goal::Page(page as usize)),
            pinned: None,
            scroll: UniformListScrollHandle::new(),
            viewport: Bounds::default(),
            backing_scale: 2.,
            print_unit: 1.,
            laid_out_at: 0.,
            wheel_travel: 0.,
            rasters: PageBitmapLru::new(crate::pdf::PAGE_CACHE_BUDGET_BYTES),
            in_flight: HashSet::new(),
            failed: HashMap::new(),
            edition: 0,
            settled: None,
            settling: None,
            hud_visible: false,
            hud_hover: false,
            hud_timer: None,
            go_to: None,
            go_to_input,
            go_to_error: None,
            playback: playback::Playback::new(window, cx),
        }
    }

    /// Read the file again. Pages on screen stay until new ones are ready.
    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The document notices changes on disk and settles conflicts.
        if self.hosted {
            return;
        }
        self.shell.watch.bump();
        self.shell.load.error = None;
        let generation = self.shell.watch.generation();
        let path = self.shell.watch.path().to_owned();
        cx.notify();
        let work = cx.background_executor().spawn(async move {
            let stamp = file_watch::Stamp::read(&path);
            let format = score::detect(&path).unwrap_or(ScoreFormat::MusicXml);
            let engraved =
                score::source_of(&path).map(|source| engrave_source(&source, &Stop::default()));
            (stamp, format, engraved)
        });
        cx.spawn_in(window, async move |weak, cx| {
            let (stamp, format, engraved) = work.await;
            let _ = weak.update_in(cx, |this, _, cx| {
                if !this.shell.watch.fresh(generation) {
                    return;
                }
                this.shell.watch.observe(stamp);
                this.shell.load.probed = true;
                this.shell.load.file_size = stamp.len;
                this.format = format;
                match engraved {
                    Ok(engraved) => this.show(engraved, cx),
                    Err(error) => {
                        this.score = None;
                        this.engraver = None;
                        this.problems.clear();
                        this.playback.retire(0);
                        this.shell.load.error = Some(error);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Put a newly engraved score on screen, at the place the old one was.
    fn show(&mut self, engraved: Engraved, cx: &mut Context<Self>) {
        let (engraver, error) = match engraved.engraver {
            Ok(engraver) => (Some(Arc::new(engraver)), None),
            Err(error) => (None, Some(error)),
        };
        let warnings = engraver.as_ref().map_or(&[][..], |e| e.warnings());
        self.problems = problems(&engraved.score, warnings);
        self.problems_open &= !self.problems.is_empty();
        let pages = engraver.as_ref().map_or(0, |e| e.page_count());
        self.score = Some(Arc::new(engraved.score));
        self.engraver = engraver;
        self.engrave_error = error;
        self.page_size = engraved.page_size;
        self.map = PageMap::new(pages);
        self.playback.retire(pages);
        self.page = self.page.min(pages.saturating_sub(1));
        self.measure = None;
        self.marked = None;
        self.failed.clear();
        self.in_flight.clear();
        self.edition += 1;
        self.index_pages(cx);
        cx.notify();
    }

    fn pages(&self) -> usize {
        self.engraver.as_ref().map_or(0, |e| e.page_count())
    }

    fn is_showing(&self, engraver: &Arc<Engraver>) -> bool {
        let shown = self.engraver.as_ref();
        shown.is_some_and(|shown| Arc::ptr_eq(shown, engraver))
    }

    /// Find the measures on every page, in the background.
    fn index_pages(&mut self, cx: &mut Context<Self>) {
        let Some(engraver) = self.engraver.clone() else {
            return;
        };
        cx.spawn(async move |weak, cx| {
            for page in 0..engraver.page_count() {
                let source = engraver.clone();
                let found = cx
                    .background_executor()
                    .spawn(
                        async move { source.page_svg(page).map(|svg| score::engraved_page(&svg)) },
                    )
                    .await;
                let current = weak.update(cx, |this, cx| {
                    if !this.is_showing(&engraver) {
                        return false;
                    }
                    if let Err(error) = &found {
                        this.failed.insert(page, error.clone());
                    }
                    let found = found.unwrap_or_default();
                    this.map.insert(page, found.measures);
                    this.playback.set_notes(page, found.notes);
                    // A jump may have waited for this page.
                    if this.measure.is_none() || this.goal.is_some() {
                        cx.notify();
                    }
                    true
                });
                if !matches!(current, Ok(true)) {
                    return;
                }
            }
            let _ = weak.update(cx, |this, cx| this.load_performance(engraver, cx));
        })
        .detach();
    }

    pub(crate) fn apply(
        &mut self,
        command: ScoreCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match command {
            ScoreCommand::NextPage => self.turn(1, cx),
            ScoreCommand::PreviousPage => self.turn(-1, cx),
            ScoreCommand::ZoomIn => self.rescale(None, cx, |zoom, now, _| zoom.zoom_in(now)),
            ScoreCommand::ZoomOut => self.rescale(None, cx, |zoom, now, _| zoom.zoom_out(now)),
            ScoreCommand::ZoomBy(factor) => self.rescale(None, cx, |zoom, now, _| {
                zoom.zoom_by_factor(now, factor);
            }),
            ScoreCommand::ZoomFit => self.rescale(None, cx, |zoom, _, _| zoom.reset_fit()),
            ScoreCommand::ZoomFitPage => self.rescale(None, cx, |zoom, _, _| zoom.set_fit_page()),
            ScoreCommand::ZoomActual => {
                self.rescale(None, cx, |zoom, _, unit| zoom.set_scale(unit));
            }
            ScoreCommand::SetLayout(layout) => self.set_layout(layout, cx),
            ScoreCommand::GoToPage => self.open_go_to(GoTo::Page, window, cx),
            ScoreCommand::GoToMeasure => self.open_go_to(GoTo::Measure, window, cx),
            ScoreCommand::CommitGoTo => self.commit_go_to(window, cx),
            ScoreCommand::Dismiss => {
                if self.go_to.is_some() {
                    self.close_go_to(window, cx);
                } else if self.problems_open {
                    self.problems_open = false;
                    cx.notify();
                }
            }
            ScoreCommand::ShowMeasure(measure) => self.show_measure(measure, cx),
            ScoreCommand::Playback(command) => self.apply_playback(command, cx),
            ScoreCommand::ToggleProblems => {
                self.problems_open = !self.problems_open && !self.problems.is_empty();
                cx.notify();
            }
        }
    }

    /// Jump to a measure, as soon as its page is known.
    pub(crate) fn show_measure(&mut self, measure: usize, cx: &mut Context<Self>) {
        let count = self.score.as_ref().map_or(0, |s| s.measures.len());
        if measure < count && self.engraver.is_some() {
            self.goal = Some(Goal::Measure(measure));
            self.reveal_hud(cx);
            cx.notify();
        }
    }

    /// What was read from the score on screen.
    pub(crate) fn score(&self) -> Option<&Score> {
        self.score.as_deref()
    }

    /// The Inspector's outline; an entry's offset is its measure.
    pub(crate) fn inspector_outline(&self) -> OutlineData {
        // Without pages there is nothing to jump to.
        let Some(score) = self.score.as_ref().filter(|_| self.engraver.is_some()) else {
            return OutlineData::default();
        };
        let movements = score
            .outline
            .iter()
            .any(|e| e.kind == OutlineKind::Movement);
        let entries = score.outline.iter().take(OUTLINE_CAP).map(|entry| {
            let nested = movements && entry.kind != OutlineKind::Movement;
            let number = &score.measures[entry.measure].number;
            OutlineEntry {
                label: format!("{} · m. {number}", entry.label),
                line: entry.measure,
                byte_offset: entry.measure,
                level: if nested { 2 } else { 1 },
            }
        });
        OutlineData {
            entries: entries.collect(),
            truncated: score.outline.len() > OUTLINE_CAP,
        }
    }

    /// Toolbar rows for muting and soloing each part during playback (#728).
    pub(crate) fn part_toolbar_rows(&self) -> Vec<crate::toolbar::LiveRow> {
        let Some(score) = self.score.as_ref() else {
            return Vec::new();
        };
        score
            .parts
            .iter()
            .enumerate()
            .flat_map(|(index, part)| {
                self.part_toggles(index)
                    .into_iter()
                    .map(move |toggle| crate::toolbar::LiveRow {
                        label: format!("{} {}", toggle.tooltip, part.name),
                        command: toggle.command,
                        active: Some(toggle.on),
                    })
            })
            .collect()
    }

    /// What the view can run right now: its pages, problems and playback.
    /// Whether the score is plain or packed is the registry's scope.
    pub(crate) fn offers_command(&self, command: &Command) -> bool {
        let Command::Viewer(ViewerCommand::Score(command)) = command else {
            return true;
        };
        match command {
            ScoreCommand::ToggleProblems => !self.problems.is_empty(),
            ScoreCommand::NextPage | ScoreCommand::PreviousPage | ScoreCommand::GoToPage => {
                self.pages() > 1
            }
            ScoreCommand::Playback(_) => self.playback.is_ready(),
            _ => self.pages() > 0,
        }
    }

    fn menu_rows(&self) -> Vec<ViewerMenuEntry> {
        crate::offer::menu(
            self.shell.watch.path(),
            omni_core::ViewerKind::Score,
            crate::score_source::ScoreGate {
                hosted: false,
                source: self.has_source(),
                packed: self.is_packed(),
            },
            &self.shell.facts,
            |command| {
                matches!(
                    command,
                    Command::PreviewScore
                        | Command::EditScoreSource
                        | Command::SplitScore
                        | Command::ExtractScore
                        | Command::ExportScorePdf
                        | Command::ExportScoreMidi
                        | Command::ExportScoreMxl
                        | Command::TransposeScore
                        | Command::ExtractScorePart
                        | Command::ExplodeScore
                        | Command::ImplodeScore
                        | Command::Viewer(ViewerCommand::Score(_))
                )
            },
            |command| self.offers_command(command),
        )
        .build()
    }

    /// What was read from a score that has no pages, and why it has none.
    fn render_overview(&self, score: &Score, cx: &App) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let section = |title: String, rows: Vec<String>| {
            let hidden = rows.len().saturating_sub(MAX_ROWS);
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_color(muted).child(title))
                .children(rows.into_iter().take(MAX_ROWS))
                .when(hidden > 0, |list| {
                    list.child(
                        div()
                            .text_color(muted)
                            .child(format!("… and {hidden} more")),
                    )
                })
        };
        let heading = score
            .metadata
            .title
            .clone()
            .unwrap_or_else(|| crate::name(self.shell.watch.path()));
        let outline = score
            .outline
            .iter()
            .map(|entry| {
                let number = &score.measures[entry.measure].number;
                format!("{} · measure {number}", entry.label)
            })
            .collect::<Vec<_>>();
        div()
            .id("score-overview")
            .size_full()
            .overflow_y_scroll()
            .p_4()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .child(
                        div()
                            .text_size(px(18.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(heading),
                    )
                    .children(
                        score
                            .metadata
                            .composer()
                            .map(|name| div().text_color(muted).child(name.to_owned())),
                    ),
            )
            .children(
                self.engrave_error
                    .clone()
                    .map(|error| div().text_color(cx.theme().danger).child(error)),
            )
            .child(section(
                format!("Parts · {} measures", score.measures.len()),
                score.parts.iter().map(|part| part.name.clone()).collect(),
            ))
            .when(!outline.is_empty(), |column| {
                column.child(section("Outline".into(), outline))
            })
    }
}

/// "Line 12, measure 3: …"
fn problem_label(problem: &Diagnostic) -> String {
    let measure = problem
        .measure
        .as_ref()
        .map_or_else(String::new, |number| format!(", measure {number}"));
    format!("Line {}{measure}: {}", problem.line, problem.message)
}

impl Focusable for ScoreView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.shell.focus.clone()
    }
}

impl Render for ScoreView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let settings = crate::slideshow::viewer_settings(cx);
        let canvas = crate::slideshow::canvas_color(settings, cx);
        self.print_unit = omni_core::presentation::pdf_points_per_point(
            settings.actual_size,
            crate::slideshow::display_metrics(window, cx),
        );
        let title = crate::name(self.shell.watch.path());
        let theme = cx.theme();
        let (muted, background) = (theme.muted_foreground, theme.background);
        let surface = self
            .shell
            .surface("score-surface", crate::command_registry::KEY_CTX_SCORE)
            .relative()
            .flex()
            .flex_col()
            .text_color(theme.foreground)
            .text_size(px(13.))
            .overflow_hidden();
        let engraved = self.engraver.is_some() && self.shell.load.error.is_none();
        let content: AnyElement = if let Some(error) = self.shell.load.error.as_deref() {
            render_error_card(
                &title,
                &[self.format.label().into()],
                None,
                None,
                error,
                Self::reload,
                &self.shell,
                cx,
            )
        } else if engraved {
            self.render_pages(cx)
        } else if let Some(score) = self.score.clone() {
            self.render_overview(&score, cx).into_any_element()
        } else {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(muted)
                .child(gpui::Text::new(
                    "score-loading".into(),
                    "Engraving score…".into(),
                ))
                .into_any_element()
        };
        let rows = self.menu_rows();
        let run = self.shell.workspace_run.clone();
        surface
            .bg(if engraved { canvas } else { background })
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(content)
                    .when(engraved, |area| area.children(self.render_hud(window, cx))),
            )
            .children(self.render_stale(cx))
            .when(self.problems_open, |surface| {
                surface.child(self.render_problems(cx))
            })
            .context_menu(move |menu, window, _| fill_popup_menu(menu, &rows, &run, window))
    }
}

impl ViewerVerbs for Entity<ScoreView> {
    fn file_facts<'a>(&self, cx: &'a gpui::App) -> &'a crate::offer::SharedFacts {
        &self.read(cx).shell.facts
    }

    fn zoom_command(&self, gesture: ZoomGesture) -> Option<ViewerCommand> {
        Some(ViewerCommand::Score(match gesture {
            ZoomGesture::Magnify(factor) => ScoreCommand::ZoomBy(factor),
            ZoomGesture::SmartMagnify => ScoreCommand::ZoomFit,
        }))
    }

    fn dispatch(&self, command: ViewerCommand, window: &mut Window, cx: &mut App) -> bool {
        let ViewerCommand::Score(command) = command else {
            return false;
        };
        self.update(cx, |view, cx| view.apply(command, window, cx));
        true
    }
}

impl TabCapabilities for Entity<ScoreView> {
    fn edits(&self) -> Option<&dyn TabEdits> {
        None
    }
    fn viewer(&self) -> Option<&dyn ViewerVerbs> {
        Some(self)
    }
    fn offers(&self, command: &crate::commands::Command, cx: &gpui::App) -> bool {
        self.read(cx).offers_command(command)
    }

    fn activity(&self, cx: &App) -> Activity {
        if self.read(cx).playback.is_playing() {
            Activity::Playing
        } else {
            Activity::Idle
        }
    }
    fn is_oversized(&self) -> bool {
        false
    }
    fn summary(&self, _: Option<&Path>, cx: &App) -> TabSummary {
        let view = self.read(cx);
        let score = view.score.as_deref();
        TabSummary::Score {
            format: view.format.label().into(),
            title: score.and_then(|s| s.metadata.title.clone()),
            parts: score.map_or(0, |s| s.parts.len()),
            measures: score.map_or(0, |s| s.measures.len()),
            page: (view.pages() > 0).then(|| (view.page + 1, view.pages())),
            position: score
                .zip(view.playing_measure().or(view.measure))
                .and_then(|(score, measure)| score.position_label(measure)),
            file_size: view.shell.load.file_size,
        }
    }
    fn inspector_metadata(&self, cx: &App) -> Vec<(String, String)> {
        let view = self.read(cx);
        let mut rows = vec![("Format".to_owned(), view.format.label().to_owned())];
        let Some(score) = view.score.as_deref() else {
            return rows;
        };
        let meta = &score.metadata;
        let mut row = |label: &str, value: Option<String>| {
            rows.extend(value.map(|value| (label.to_owned(), value)));
        };
        row("Title", meta.title.clone());
        row("Movement", meta.movement.clone());
        for (role, name) in &meta.creators {
            let mut label = role.clone();
            if let Some(first) = label.get_mut(..1) {
                first.make_ascii_uppercase();
            }
            row(&label, Some(name.clone()));
        }
        row("Rights", meta.rights.clone());
        row("Parts", Some(score.parts.len().to_string()));
        row("Measures", Some(score.measures.len().to_string()));
        if let Some(first) = score.measures.first() {
            row("Key", first.key.map(|key| key.name()));
            row("Time", first.time.clone());
            row("Tempo", first.tempo.as_ref().map(|tempo| tempo.label()));
        }
        row("Software", meta.software.clone());
        row("Encoded", meta.encoded.clone());
        row("MusicXML Version", meta.version.clone());
        rows
    }
    fn inspector_media(
        &self,
        _: &mut Window,
        cx: &mut App,
    ) -> Option<crate::media_inspector::InspectorMedia> {
        let view = self.read(cx);
        let score = view.score.clone()?;
        let parts = score.parts.iter().map(|part| {
            let staves = match part.staves {
                1 => String::new(),
                n => format!("{n} staves"),
            };
            crate::media_inspector::InspectorPart {
                name: part.name.clone(),
                details: staves,
                toggles: Vec::new(),
            }
        });
        Some(crate::media_inspector::InspectorMedia {
            keywords: None,
            parts: parts.collect(),
            actions: Vec::new(),
        })
    }
    fn footer_action(&self, cx: &App) -> Option<(String, Command)> {
        let label = match self.read(cx).problems.len() {
            0 => return None,
            1 => "⚠ 1 problem".into(),
            n => format!("⚠ {n} problems"),
        };
        let command = ViewerCommand::Score(ScoreCommand::ToggleProblems);
        Some((label, Command::Viewer(command)))
    }
    fn footer_detail(&self, _: &TabSummary, info: &mut TabFooterInfo, cx: &App) -> Option<String> {
        let view = self.read(cx);
        if let Some(time) = view.playback_time() {
            info.right = format!("{time} · {}", info.right);
        }
        let load = &view.shell.load;
        // Until then there is nothing to count or name.
        let waiting = (!load.probed).then(|| "Engraving score…".into());
        load.error.clone().or(waiting)
    }
    fn live_resource(&self, cx: &App) -> Option<Resource> {
        let view = self.read(cx);
        Some(Resource::Media {
            path: view.shell.watch.path().to_owned(),
            state: MediaState::Score {
                zoom: view.zoom,
                page: view.page as u32,
                layout: view.layout,
            },
        })
    }
    fn live_title(&self, _: &App) -> Option<String> {
        None
    }
    fn set_path(&self, path: PathBuf, window: &mut Window, cx: &mut App) {
        self.update(cx, |view, cx| {
            if path != view.shell.watch.path() {
                view.shell.watch.set_path(path);
                view.reload(window, cx);
            }
        });
    }
    fn toolbar(&self, cx: &gpui::App) -> Option<crate::toolbar::ToolbarLive> {
        let view = self.read(cx);
        let decl = if view.has_source() {
            &crate::toolbar::score::DECL
        } else {
            &crate::toolbar::score::PACKED
        };
        Some(crate::toolbar::ToolbarLive {
            editing: false,
            rows: vec![(crate::toolbar::score::PARTS_ID, view.part_toolbar_rows())],
            ..crate::toolbar::ToolbarLive::new(decl)
        })
    }
    fn focus_target(&self, cx: &App) -> Option<FocusHandle> {
        Some(self.read(cx).focus_handle(cx))
    }
    fn element(&self) -> gpui::AnyElement {
        self.clone().into_any_element()
    }
}
