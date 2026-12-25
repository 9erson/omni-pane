//! Editing a score's MusicXML beside its pages, unpacking `.mxl` (#671) and
//! exporting and transforming it (#670, #672).
//!
//! A plain score opens as a Score tab that reads the file. Asking for its
//! source turns the tab into an ordinary editor document, so saving, undo,
//! conflicts, recovery and closing are the editor's; the same [`ScoreView`]
//! moves along and shows the document's text from then on. There is never a
//! second copy of the text. A package stays read-only.

use crate::{
    Workspace,
    commands::Command,
    live_preview::{Kind, Mode},
    palette::fuzzy_matches,
    score::{ScoreView, engrave_source},
    score_engine::{Engraver, Stop, StopOnDrop},
    tab_capabilities::{Activity, TabCapabilities as _},
    tab_view::{TabView, command_callback},
};
use gpui::{App, AppContext as _, Context, Entity, Focusable, Task, Window};
use gpui_component::input::Position;
use omni_core::{
    Id, Resource,
    jobs::JobContext,
    pdf_assembly::{Assembly, Source},
    score::{self, Transform},
};
use std::{path::Path, time::Duration};

/// How long typing must pause before the pages follow.
const DEBOUNCE: Duration = Duration::from_millis(120);

/// More than a frame.
const FIRST_LAYOUT: Duration = Duration::from_millis(60);

/// What a tab offers the score commands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ScoreGate {
    /// The tab shows an editor document's engraved pages.
    pub(crate) hosted: bool,
    /// Its MusicXML can be edited.
    pub(crate) source: bool,
    /// Its MusicXML is inside a package.
    pub(crate) packed: bool,
}

/// The score laid out as its pages are on screen.
fn engraver(musicxml: &str) -> Result<Engraver, String> {
    engrave_source(musicxml, &Stop::default()).into_engraver()
}

/// Every page as vector PDF, in one document.
fn score_pdf(job: &JobContext, musicxml: &str) -> Result<Vec<u8>, String> {
    let engraver = engraver(musicxml)?;
    let mut pdf = Assembly::default();
    for page in 0..engraver.page_count() {
        job.check()?;
        let svg = engraver.page_svg(page)?;
        let bytes = omni_core::svg_render::engraved_page_to_pdf(&svg)?;
        pdf.append(&Source::load(&bytes)?, &[0], None)?;
    }
    pdf.finish()
}

impl Workspace {
    /// The engraved pages `tab` shows: a Score tab's, or those of a score
    /// document in Preview or Split.
    pub(crate) fn score_view(&self, tab: Id) -> Option<&Entity<ScoreView>> {
        if let Some(TabView::Score(view)) = self.views.get(&tab) {
            return Some(view);
        }
        self.scores
            .get(&tab)
            .filter(|_| self.shows_score_document(tab))
    }

    fn shows_score_document(&self, tab: Id) -> bool {
        self.previews
            .get(&tab)
            .is_some_and(|p| p.kind == Kind::Score && p.mode != Mode::Source)
    }

    /// `(pages alone, split)` for a score document's tab.
    pub(crate) fn score_mode(&self, tab: Id) -> Option<(bool, bool)> {
        let preview = self.previews.get(&tab).filter(|p| p.kind == Kind::Score)?;
        Some((preview.mode == Mode::Preview, preview.mode == Mode::Split))
    }

    pub(crate) fn score_gate(&self, tab: Id, cx: &App) -> ScoreGate {
        if let Some(TabView::Score(view)) = self.views.get(&tab) {
            let view = view.read(cx);
            return ScoreGate {
                hosted: false,
                source: view.has_source(),
                packed: view.is_packed(),
            };
        }
        ScoreGate {
            hosted: self.score_view(tab).is_some(),
            source: self.score_mode(tab).is_some(),
            packed: false,
        }
    }

    /// Whether the document is a score. Once it was, typing over its root
    /// element does not take the pages away.
    pub(crate) fn is_score_document(&self, tab: Id, doc: Id, path: &Path) -> bool {
        let was = self.previews.get(&tab);
        let was = was.is_some_and(|p| p.doc == doc && p.kind == Kind::Score);
        was && score::has_source_name(path)
            || self
                .buffers
                .text(doc)
                .is_some_and(|text| score::is_source(path, text))
    }

    /// Give every score document on screen its view, and drop those of tabs
    /// that no longer hold one. Every score learns whether it is in front.
    pub(crate) fn sync_score_views(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let previews = &self.previews;
        self.scores
            .retain(|tab, _| previews.get(tab).is_some_and(|p| p.kind == Kind::Score));
        let blank: Vec<Id> = self
            .previews
            .keys()
            .copied()
            .filter(|tab| self.shows_score_document(*tab) && !self.scores.contains_key(tab))
            .collect();
        for tab in blank {
            let Some(path) = self.path(tab).cloned() else {
                continue;
            };
            let run = command_callback(cx.weak_entity(), tab);
            let view = cx.new(|cx| ScoreView::for_document(path, run, window, cx));
            cx.observe(&view, |_, _, cx| cx.notify()).detach();
            self.scores.insert(tab, view);
        }
        self.sync_score_playback(window, cx);
    }

    /// Tell every score whether its pages are in front, so that playback
    /// pauses when they are not (#669). Edit keeps a document's pages alive
    /// but hides them.
    fn sync_score_playback(&self, window: &mut Window, cx: &mut Context<Self>) {
        let tabs = self.views.iter().filter_map(|(tab, view)| match view {
            TabView::Score(view) => Some((*tab, view)),
            _ => None,
        });
        let documents = self.scores.iter().map(|(tab, view)| (*tab, view));
        let scores: Vec<_> = tabs.chain(documents).collect();
        if scores.is_empty() {
            return;
        }
        let panes = self.state.layout().panes();
        for (tab, view) in scores {
            let Some(pane) = panes.iter().find(|pane| pane.tabs.contains(&tab)) else {
                continue;
            };
            let shown = pane.active == tab && self.score_view(tab).is_some();
            let pane_visible = !self.zen.is_on() || pane.id == self.state.active();
            view.update(cx, |view, cx| {
                view.set_host_inputs(shown, pane_visible, window, cx);
            });
        }
    }

    /// Whether `tab` is heard: its own view, or a score document's pages.
    pub(crate) fn is_tab_playing(&self, tab: Id, cx: &App) -> bool {
        let pages = self.score_view(tab);
        pages.is_some_and(|pages| pages.activity(cx) == Activity::Playing)
            || self.views.get(&tab).is_some_and(|v| v.is_playing(cx))
    }

    /// Engrave the document's text once typing pauses. Dropping the task ends
    /// the work, down to an engraver that is still busy.
    pub(crate) fn engrave_draft(
        tab: Id,
        doc: Id,
        revision: u64,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        cx.spawn(async move |weak, cx| {
            cx.background_executor().timer(DEBOUNCE).await;
            let text = weak.read_with(cx, |this, _| {
                let buffer = this.buffers.get(doc);
                let buffer = buffer.filter(|b| b.revision() == revision);
                buffer.map(|b| b.text().to_owned())
            });
            let Ok(Some(text)) = text else {
                return;
            };
            let guard = StopOnDrop::default();
            let stop = guard.token();
            let bytes = text.len() as u64;
            let engraved = cx
                .background_executor()
                .spawn(async move { engrave_source(&text, &stop) })
                .await;
            guard.keep();
            let _ = weak.update(cx, |this, cx| {
                let current = this.buffers.get(doc).map(|b| b.revision());
                let Some(preview) = this.previews.get_mut(&tab).filter(|p| {
                    p.doc == doc && p.kind == Kind::Score && p.requested == Some(revision)
                }) else {
                    return;
                };
                if current != Some(revision) {
                    return;
                }
                preview.revision = Some(revision);
                let path = this.path(tab).cloned();
                if let Some((path, view)) = path.zip(this.scores.get(&tab).cloned()) {
                    view.update(cx, |view, cx| view.show_draft(&path, bytes, engraved, cx));
                }
                cx.notify();
            });
        })
    }

    /// Turn the active Score tab into the editor document of its file. The
    /// pages on screen move along.
    fn open_score_document(&mut self, tab: Id, window: &mut Window, cx: &mut Context<Self>) {
        let Some(TabView::Score(view)) = self.views.get(&tab) else {
            return;
        };
        let view = view.clone();
        let path = view.read(cx).path().to_owned();
        // An open document may hold a draft, or outlive its file.
        let open = self.state.document_for_path(&path);
        if !open.is_some_and(|doc| self.has_live_buffer(doc))
            && let Err(error) = omni_core::read_text(&path)
        {
            self.report_failure(format!("This score opens read-only: {error}"), cx);
            return;
        }
        let doc = self.state.ensure_document_for_path(path);
        self.state.set_tab_resource(tab, Resource::Editor(doc));
        self.views.remove(&tab);
        view.update(cx, |view, _| view.host());
        self.scores.insert(tab, view);
        self.ensure_visible(window, cx);
        self.changed(cx);
    }

    /// Preview, Edit Source or Split on the active score.
    pub(crate) fn switch_score(
        &mut self,
        command: Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab = self.state.current();
        let mode = match command {
            Command::PreviewScore => Mode::Preview,
            Command::SplitScore => Mode::Split,
            _ => Mode::Source,
        };
        if !self.score_gate(tab, cx).source {
            return;
        }
        if mode != Mode::Preview {
            self.open_score_document(tab, window, cx);
        }
        self.refresh_previews(cx);
        let Some(preview) = self.previews.get_mut(&tab) else {
            return;
        };
        preview.mode = mode;
        self.refresh_previews(cx);
        self.sync_score_views(window, cx);
        self.focus_score(tab, window, cx);
        cx.notify();
    }

    /// Focus the pages in Preview, else the text.
    fn focus_score(&self, tab: Id, window: &mut Window, cx: &mut App) {
        if let Some(handle) = self.score_pages_focus(tab, cx) {
            window.focus(&handle, cx);
        } else if let Some(input) = self.views.get(&tab).and_then(TabView::as_editor) {
            window.focus(&input.focus_handle(cx), cx);
        }
    }

    /// The focus of a score document's pages when they are all it shows.
    pub(crate) fn score_pages_focus(&self, tab: Id, cx: &App) -> Option<gpui::FocusHandle> {
        self.preview_only(tab)
            .then(|| self.score_view(tab))?
            .map(|view| view.focus_handle(cx))
    }

    /// Put the cursor on a line of the active score's source, showing the
    /// source if only the pages were. In Split the pages follow.
    pub(crate) fn show_score_source(
        &mut self,
        line: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab = self.state.current();
        if self.score_mode(tab).is_none_or(|(_, split)| !split) {
            self.switch_score(Command::EditScoreSource, window, cx);
        } else if let Some(view) = self.score_view(tab).cloned() {
            view.update(cx, |view, cx| {
                if let Some(measure) = view.problem_measure(line) {
                    view.show_measure(measure, cx);
                }
            });
        }
        let Some(input) = self.views.get(&tab).and_then(TabView::as_editor).cloned() else {
            return;
        };
        let row = line.saturating_sub(1).min(u32::MAX as usize) as u32;
        input.update(cx, |input, cx| {
            input.set_cursor_position(Position::new(row, 0), window, cx);
        });
        // An editor that has never been drawn cannot scroll. By the time this
        // runs it has been, and the cursor is still there unless used.
        let at = input.read(cx).cursor();
        cx.spawn_in(window, async move |_, cx| {
            cx.background_executor().timer(FIRST_LAYOUT).await;
            let _ = input.update_in(cx, |input, window, cx| {
                if input.cursor() == at && input.focus_handle(cx).is_focused(window) {
                    input.set_cursor_position(Position::new(row, 0), window, cx);
                }
            });
        })
        .detach();
    }

    /// Write the active score beside its file as PDF, MIDI or `.mxl`. A
    /// document exports its text, saved or not.
    pub(crate) fn export_score(&mut self, command: Command, cx: &mut Context<Self>) {
        let tab = self.state.current();
        let gate = self.score_gate(tab, cx);
        let allowed = match command {
            Command::ExportScoreMxl => gate.source,
            _ => gate.source || gate.packed,
        };
        let Some(path) = self.path(tab).cloned().filter(|_| allowed) else {
            return;
        };
        let draft = self.score_draft(tab);
        let job = match command {
            Command::ExportScorePdf => {
                score::export_job(path, "pdf", "Export Score as PDF", draft, score_pdf)
            }
            Command::ExportScoreMidi => {
                score::export_job(path, "mid", "Export Score as MIDI", draft, |_, text| {
                    engraver(text)?.midi()
                })
            }
            _ => score::export_job(path, "mxl", "Export Score as .mxl", draft, |_, text| {
                score::mxl_package(text)
            }),
        };
        self.jobs.update(cx, |jobs, cx| jobs.submit(job, cx));
    }

    /// The text of a score document, saved or not.
    fn score_draft(&self, tab: Id) -> Option<String> {
        self.score_mode(tab)?;
        let doc = self.previews.get(&tab)?.doc;
        self.buffers.text(doc).map(str::to_owned)
    }

    /// The view of `tab`'s score, also while Edit hides its pages.
    fn known_score(&self, tab: Id) -> Option<&Entity<ScoreView>> {
        self.score_view(tab).or_else(|| self.scores.get(&tab))
    }

    /// The palette's rows for Transpose Score: an octave up and down, with
    /// the key each leads to.
    pub(crate) fn score_intervals(&self, query: &str, cx: &App) -> Vec<(String, Command)> {
        const NAMES: [&str; 12] = [
            "minor second",
            "major second",
            "minor third",
            "major third",
            "fourth",
            "tritone",
            "fifth",
            "minor sixth",
            "major sixth",
            "minor seventh",
            "major seventh",
            "octave",
        ];
        let Some(view) = self.known_score(self.state.current()) else {
            return Vec::new();
        };
        let score = view.read(cx).score();
        let key = score.and_then(|s| s.measures.first()?.key);
        (1..=12)
            .chain((1..=12).map(|n: i8| -n))
            .map(|semitones| {
                let count = semitones.unsigned_abs();
                let way = if semitones > 0 { "Up" } else { "Down" };
                let plural = if count == 1 { "" } else { "s" };
                let name = NAMES[usize::from(count) - 1];
                let to = key.map_or_else(String::new, |key| {
                    let key = score::transposed_key(key, semitones.into());
                    format!(" → {}", key.name())
                });
                let label = format!("{way} {count} semitone{plural}, {name}{to}");
                (label, Command::TransposeScoreBy(semitones))
            })
            .filter(|(label, _)| fuzzy_matches(label, query))
            .collect()
    }

    /// The palette's rows for Extract Part.
    pub(crate) fn score_parts(&self, query: &str, cx: &App) -> Vec<(String, Command)> {
        let view = self.known_score(self.state.current());
        let score = view.and_then(|view| view.read(cx).score());
        let parts = score.iter().flat_map(|s| &s.parts).enumerate();
        parts
            .map(|(index, part)| (part.name.clone(), Command::ExtractPart(index)))
            .filter(|(name, _)| fuzzy_matches(name, query))
            .collect()
    }

    /// Write a changed copy of the active score beside its file. A document
    /// is copied from its text, saved or not, and stays as it is.
    pub(crate) fn transform_score(&mut self, command: Command, cx: &mut Context<Self>) {
        let tab = self.state.current();
        let gate = self.score_gate(tab, cx);
        let transform = match command {
            Command::TransposeScoreBy(semitones) => Transform::Transpose(semitones.into()),
            Command::ExtractPart(index) => {
                let view = self.known_score(tab).map(|view| view.read(cx));
                let part = view.and_then(|v| v.score()?.parts.get(index));
                let Some(part) = part else {
                    return;
                };
                Transform::ExtractPart(part.id.clone())
            }
            Command::ExplodeScore => Transform::Explode,
            Command::ImplodeScore => Transform::Implode,
            _ => return,
        };
        let allowed = gate.source || gate.packed;
        let Some(path) = self.path(tab).cloned().filter(|_| allowed) else {
            return;
        };
        let job = score::transform_job(path, transform, self.score_draft(tab));
        self.jobs.update(cx, |jobs, cx| jobs.submit(job, cx));
    }

    /// Write the active package's score as a `.musicxml` file beside it.
    pub(crate) fn extract_score(&mut self, cx: &mut Context<Self>) {
        let tab = self.state.current();
        if !self.score_gate(tab, cx).packed {
            return;
        }
        if let Some(package) = self.path(tab).cloned() {
            let job = score::extract_job(package);
            self.jobs.update(cx, |jobs, cx| jobs.submit(job, cx));
        }
    }
}
