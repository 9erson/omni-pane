//! Practice playback in the Score tab (#669): the transport verbs, the
//! playhead, click to seek and the controls over the pages.
//!
//! The model is in `omni_core::score`: a `Performance` knows what sounds
//! when, a `Sequencer` plays it. [`synth`](super::synth) makes the sound. As
//! in the Video tab, playback pauses when the tab stops being the active one
//! of a visible pane in an active window, ends with the view, and leaves
//! nothing behind in the session.

use super::{synth::Deck, *};
use crate::commands::tooltip_text;
use crate::media_inspector::PartToggle;
use crate::viewer_commands::PlaybackCommand;
use gpui::{ClickEvent, Subscription};
use gpui_component::Selectable;
use omni_core::{
    score::{MeasureBox, NoteSpot, Performance, Sequencer},
    video_host_policy::{VideoPlaybackAction, video_playback_policy},
    viewer::format_audio_time,
};
use std::time::Duration;

/// How often the playhead moves.
const TICK: Duration = Duration::from_millis(33);
/// How far from a notehead a click still means it, in points of paper: a
/// little over the space between two staff lines.
const CLICK_REACH: f64 = 7.;

fn command(command: PlaybackCommand) -> Command {
    Command::Viewer(ViewerCommand::Score(ScoreCommand::Playback(command)))
}

pub(super) struct Playback {
    deck: Option<Arc<Deck>>,
    /// The deck plays pages that have been replaced. It only holds the
    /// settings until the new pages have theirs.
    stale: bool,
    /// The deck has its sound, or is getting it.
    connected: bool,
    /// Play was asked for before there was something to play.
    wanted: bool,
    /// Why nothing plays.
    error: Option<String>,
    /// The notes on each page.
    notes: Vec<Vec<NoteSpot>>,
    /// Something was played or sought, so the page shows where.
    placed: bool,
    /// The measure the playhead was last seen in.
    seen: Option<usize>,
    ticking: Option<Task<()>>,
    /// Whether the tab is its pane's active one and shows the pages, and the
    /// pane visible.
    host: (bool, bool),
    _activation: Subscription,
}

impl Drop for Playback {
    fn drop(&mut self) {
        if let Some(deck) = &self.deck {
            deck.close();
        }
    }
}

impl Playback {
    pub(super) fn new(window: &mut Window, cx: &mut Context<ScoreView>) -> Self {
        Self {
            deck: None,
            stale: false,
            connected: false,
            wanted: false,
            error: None,
            notes: Vec::new(),
            placed: false,
            seen: None,
            ticking: None,
            host: (true, true),
            _activation: cx.observe_window_activation(window, |this, window, cx| {
                this.apply_playback_policy(window, cx);
            }),
        }
    }

    /// Stop for a newly engraved score of `pages` pages.
    pub(super) fn retire(&mut self, pages: usize) {
        if let Some(deck) = &self.deck {
            deck.lock().pause();
            deck.close();
        }
        self.stale = true;
        self.connected = false;
        self.wanted = false;
        self.error = None;
        self.notes = vec![Vec::new(); pages];
        self.seen = None;
        self.ticking = None;
    }

    pub(super) fn set_notes(&mut self, page: usize, notes: Vec<NoteSpot>) {
        if let Some(slot) = self.notes.get_mut(page) {
            *slot = notes;
        }
    }

    /// The deck of the score on screen.
    fn deck(&self) -> Option<&Arc<Deck>> {
        self.deck.as_ref().filter(|_| !self.stale)
    }

    pub(super) fn is_ready(&self) -> bool {
        self.deck().is_some()
    }

    pub(super) fn is_playing(&self) -> bool {
        self.deck().is_some_and(|deck| deck.lock().is_playing())
    }
}

/// A position or length as "0:12". Negative and NaN moments read as zero
/// (the `as` cast already saturates them there).
fn time_text(ms: f64) -> String {
    format_audio_time(ms.max(0.) as u64)
}

/// "0:12 / 3:45", and the tempo where it is not the written one.
fn time_label(sequencer: &Sequencer) -> String {
    let length = sequencer.performance().length;
    let mut label = format!(
        "{} / {}",
        time_text(sequencer.position()),
        time_text(length)
    );
    if sequencer.tempo() != 1. {
        label.push_str(&format!(" · {}", tempo_label(sequencer)));
    }
    label
}

fn tempo_label(sequencer: &Sequencer) -> String {
    format!("{}%", (sequencer.tempo() * 100.).round())
}

/// "Loop m. 3–8", or what is marked of it so far.
fn loop_label(sequencer: &Sequencer, score: &Score) -> Option<String> {
    let number = |at: f64| {
        let measure = sequencer.performance().measure_at(at)?.measure;
        Some(score.measures.get(measure)?.number.clone())
    };
    let (start, end) = sequencer.marks();
    // The passage ends where the next measure starts.
    let end = end.and_then(|at| number(at - 1.));
    match (start.and_then(number), end) {
        (Some(start), Some(end)) if start == end => Some(format!("Loop m. {start}")),
        (Some(start), Some(end)) => Some(format!("Loop m. {start}–{end}")),
        (Some(start), None) => Some(format!("Loop from m. {start}…")),
        (None, Some(end)) => Some(format!("Loop to m. {end}…")),
        (None, None) => None,
    }
}

impl ScoreView {
    /// Work out the timing of `engraver`'s score, in the background.
    pub(super) fn load_performance(&mut self, engraver: Arc<Engraver>, cx: &mut Context<Self>) {
        let Some(score) = self.score.clone() else {
            return;
        };
        let source = engraver.clone();
        let work = cx.background_executor().spawn(async move {
            let (timemap, midi) = source.performance()?;
            let performance = Performance::new(&score, &timemap, &midi)?;
            Ok::<_, String>(Sequencer::new(Arc::new(performance)))
        });
        cx.spawn(async move |weak, cx| {
            let loaded = work.await;
            let _ = weak.update(cx, |this, cx| {
                if !this.is_showing(&engraver) {
                    return;
                }
                let playback = &mut this.playback;
                let old = playback.deck.take();
                playback.stale = false;
                match loaded {
                    Ok(mut sequencer) => {
                        if let Some(old) = old {
                            sequencer.adopt(&old.lock());
                        }
                        playback.deck = Some(Deck::new(sequencer));
                        if std::mem::take(&mut playback.wanted) {
                            this.play(cx);
                        }
                    }
                    Err(error) => playback.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn apply_playback(&mut self, command: PlaybackCommand, cx: &mut Context<Self>) {
        self.reveal_hud(cx);
        cx.notify();
        let Some(deck) = self.playback.deck().cloned() else {
            if command == PlaybackCommand::PlayPause && self.engraver.is_some() {
                self.playback.wanted = !self.playback.wanted && self.playback.error.is_none();
            }
            return;
        };
        let mut sequencer = deck.lock();
        match command {
            PlaybackCommand::PlayPause => {
                let playing = sequencer.is_playing();
                drop(sequencer);
                if playing {
                    self.pause(cx);
                } else {
                    self.play(cx);
                }
            }
            PlaybackCommand::ReturnToStart => {
                drop(sequencer);
                self.seek(0., cx);
            }
            PlaybackCommand::Slower => sequencer.step_tempo(false),
            PlaybackCommand::Faster => sequencer.step_tempo(true),
            PlaybackCommand::OriginalTempo => sequencer.set_tempo(1.),
            PlaybackCommand::LoopStart => sequencer.mark_start(),
            PlaybackCommand::LoopEnd => sequencer.mark_end(),
            PlaybackCommand::ClearLoop => sequencer.clear_marks(),
            PlaybackCommand::ToggleCountIn => {
                let on = !sequencer.counts_in();
                sequencer.set_count_in(on);
            }
            PlaybackCommand::ToggleMute(part) => sequencer.toggle_mute(part),
            PlaybackCommand::ToggleSolo(part) => sequencer.toggle_solo(part),
        }
    }

    fn play(&mut self, cx: &mut Context<Self>) {
        let Some(deck) = self.playback.deck().cloned() else {
            return;
        };
        deck.lock().play();
        self.playback.placed = true;
        self.playback.error = None;
        if !self.playback.connected {
            self.playback.connected = true;
            self.connect(deck, cx);
        }
        self.reveal_playhead(cx);
        self.playback.ticking = Some(cx.spawn(async move |weak, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let playing = weak.update(cx, |this, cx| {
                    this.follow_playhead(cx);
                    cx.notify();
                    this.playback.is_playing()
                });
                if !playing.unwrap_or(false) {
                    return;
                }
            }
        }));
        cx.notify();
    }

    /// Give the deck its sound. It waits at its place until then.
    #[cfg(not(test))]
    fn connect(&self, deck: Arc<Deck>, cx: &mut Context<Self>) {
        let source = deck.clone();
        let work = cx
            .background_executor()
            .spawn(async move { super::synth::connect(source) });
        cx.spawn(async move |weak, cx| {
            let Err(error) = work.await else { return };
            deck.lock().pause();
            let _ = weak.update(cx, |this, cx| {
                let shown = this.playback.deck();
                if shown.is_some_and(|shown| Arc::ptr_eq(shown, &deck)) {
                    this.playback.connected = false;
                    this.playback.error = Some(error);
                    this.reveal_hud(cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Tests listen to the deck themselves, not through the speakers.
    #[cfg(test)]
    fn connect(&self, _: Arc<Deck>, _: &mut Context<Self>) {}

    fn pause(&mut self, cx: &mut Context<Self>) {
        self.playback.wanted = false;
        if let Some(deck) = self.playback.deck() {
            deck.lock().pause();
        }
        self.playback.ticking = None;
        cx.notify();
    }

    fn seek(&mut self, to: f64, cx: &mut Context<Self>) {
        if let Some(deck) = self.playback.deck() {
            deck.lock().seek(to);
            self.playback.placed = true;
            self.reveal_playhead(cx);
            cx.notify();
        }
    }

    /// What the workspace knows of the tab: whether it is its pane's active
    /// one and shows the pages, and whether that pane is visible.
    pub(crate) fn set_host_inputs(
        &mut self,
        tab_active: bool,
        pane_visible: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.playback.host != (tab_active, pane_visible) {
            self.playback.host = (tab_active, pane_visible);
            self.apply_playback_policy(window, cx);
        }
    }

    fn apply_playback_policy(&mut self, window: &Window, cx: &mut Context<Self>) {
        let (tab, pane) = self.playback.host;
        let action = video_playback_policy(tab, pane, window.is_window_active());
        if action != VideoPlaybackAction::Attach
            && (self.playback.wanted || self.playback.is_playing())
        {
            self.pause(cx);
        }
    }

    /// The measure playing, while one is.
    pub(super) fn playing_measure(&self) -> Option<usize> {
        let deck = self.playback.deck()?.lock();
        let at = deck.is_playing().then(|| deck.position())?;
        Some(deck.performance().measure_at(at)?.measure)
    }

    /// The page, engraved measure and distance across the page of the
    /// playhead.
    pub(super) fn playhead(&self) -> Option<(usize, MeasureBox, f64)> {
        let deck = self.playback.deck()?.lock();
        let (at, performance) = (deck.position(), deck.performance());
        let measure = performance.measure_at(at)?.measure;
        let (page, place) = self.map.locate(measure)?;
        let notes = self.playback.notes.get(page)?;
        Some((page, place, performance.playhead_x(at, &place, notes)))
    }

    /// Scroll to the playhead unless it is in view.
    fn reveal_playhead(&mut self, cx: &mut Context<Self>) {
        let Some((page, place, _)) = self.playhead() else {
            return;
        };
        self.playback.seen = Some(place.measure);
        if !self.is_in_view(page, &place) {
            self.goal = Some(Goal::Follow(place.measure));
            cx.notify();
        }
    }

    /// Keep up with the playhead as it enters a measure, unless the user has
    /// scrolled away from the one it left.
    fn follow_playhead(&mut self, cx: &mut Context<Self>) {
        let Some((_, place, _)) = self.playhead() else {
            return;
        };
        let left = self.playback.seen.replace(place.measure);
        if left == Some(place.measure) || self.goal.is_some() {
            return;
        }
        let left = left.and_then(|measure| self.map.locate(measure));
        if left.is_none_or(|(page, place)| self.is_in_view(page, &place)) {
            self.reveal_playhead(cx);
        }
    }

    /// Seek to the note clicked, if there is one.
    pub(super) fn click_page(&mut self, page: usize, event: &ClickEvent, cx: &mut Context<Self>) {
        let (x, y) = self.place_on_page(page, event.position());
        let (width, height) = self.page_size;
        let far = |note: &NoteSpot| ((note.x - x) * width).hypot((note.y - y) * height);
        let notes = self.playback.notes.get(page).into_iter().flatten();
        let nearest = notes.min_by(|a, b| far(a).total_cmp(&far(b)));
        let Some(note) = nearest.filter(|note| far(note) <= CLICK_REACH) else {
            return;
        };
        let at = self.playback.deck().and_then(|deck| {
            let deck = deck.lock();
            deck.performance().onset(&note.id, deck.position())
        });
        if let Some(at) = at {
            self.seek(at, cx);
        }
    }

    pub(super) fn render_playhead(
        &self,
        page: usize,
        (width, height): (f64, f64),
        cx: &App,
    ) -> Option<AnyElement> {
        if !self.playback.placed {
            return None;
        }
        let (_, place, x) = self.playhead().filter(|(on, ..)| *on == page)?;
        let line = div()
            .debug_selector(|| "score-playhead".into())
            .absolute()
            .left(px((x * width - 1.) as f32))
            .top(px((place.y * height - 6.) as f32))
            .w(px(2.))
            .h(px((place.height * height + 12.) as f32))
            .rounded(px(1.))
            .bg(cx.theme().primary);
        Some(line.into_any_element())
    }

    /// The footer's elapsed and total time.
    pub(super) fn playback_time(&self) -> Option<String> {
        self.playback.deck().map(|deck| time_label(&deck.lock()))
    }

    /// The Inspector's mute and solo buttons of a part.
    pub(super) fn part_toggles(&self, part: usize) -> Vec<PartToggle> {
        let Some(deck) = self.playback.deck() else {
            return Vec::new();
        };
        let sequencer = deck.lock();
        vec![
            PartToggle {
                label: "M",
                tooltip: "Mute",
                on: sequencer.is_muted(part),
                command: command(PlaybackCommand::ToggleMute(part)),
            },
            PartToggle {
                label: "S",
                tooltip: "Solo",
                on: sequencer.is_solo(part),
                command: command(PlaybackCommand::ToggleSolo(part)),
            },
        ]
    }

    /// The transport over the pages.
    pub(super) fn render_transport(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let theme = cx.theme();
        let pill = div()
            .id("score-transport")
            .debug_selector(|| "score-transport".into())
            .occlude()
            .on_hover(cx.listener(|this, hovered: &bool, _, _| this.hud_hover = *hovered))
            .flex()
            .flex_wrap()
            .items_center()
            .justify_center()
            .gap_2()
            .px_3()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .shadow_md()
            .text_size(px(12.));
        let error = self.playback.error.clone();
        let error = error.map(|error| div().text_color(theme.danger).child(error));
        let (Some(deck), Some(score)) = (self.playback.deck(), &self.score) else {
            return error.map(|error| pill.child(error).into_any_element());
        };
        let sequencer = deck.lock();
        let button = |id: &'static str, label: String, tip: &'static str, to| {
            let run = self.shell.workspace_run.clone();
            crate::ui::labeled_button(id, gpui_component::Size::XSmall)
                .label(label)
                .accessibility_label(tip)
                .tooltip(tooltip_text(tip, command(to), window))
                .on_click(move |_, window, cx| {
                    if let Some(run) = &run {
                        run(command(to), window, cx);
                    }
                })
        };
        let rule = || div().w(px(1.)).h(px(16.)).bg(theme.border);
        let play = match () {
            _ if sequencer.is_counting_in() => "Counting in…",
            _ if sequencer.is_playing() => "Pause",
            _ => "Play",
        };
        let pill = pill
            .child(button(
                "score-to-start",
                "|‹".into(),
                "Return to Start",
                PlaybackCommand::ReturnToStart,
            ))
            .child(button(
                "score-play",
                play.into(),
                "Play/Pause",
                PlaybackCommand::PlayPause,
            ))
            .child(format!(
                "{} / {}",
                time_text(sequencer.position()),
                time_text(sequencer.performance().length)
            ))
            .child(rule())
            .child(button(
                "score-slower",
                "-".into(),
                "Slow Down",
                PlaybackCommand::Slower,
            ))
            .child(button(
                "score-tempo",
                tempo_label(&sequencer),
                "Original Tempo",
                PlaybackCommand::OriginalTempo,
            ))
            .child(button(
                "score-faster",
                "+".into(),
                "Speed Up",
                PlaybackCommand::Faster,
            ))
            .child(rule())
            .child(
                button(
                    "score-count-in",
                    "Count-In".into(),
                    "Count In One Bar",
                    PlaybackCommand::ToggleCountIn,
                )
                .selected(sequencer.counts_in())
                .toggled(sequencer.counts_in()),
            )
            .child(
                button(
                    "score-loop-start",
                    "[".into(),
                    "Loop from This Measure",
                    PlaybackCommand::LoopStart,
                )
                .selected(sequencer.marks().0.is_some())
                .toggled(sequencer.marks().0.is_some()),
            )
            .child(
                button(
                    "score-loop-end",
                    "]".into(),
                    "Loop to This Measure",
                    PlaybackCommand::LoopEnd,
                )
                .selected(sequencer.marks().1.is_some())
                .toggled(sequencer.marks().1.is_some()),
            )
            .children(loop_label(&sequencer, score).map(|label| {
                button(
                    "score-loop-clear",
                    format!("{label} ×"),
                    "Clear Loop",
                    PlaybackCommand::ClearLoop,
                )
            }))
            .children(error);
        Some(pill.into_any_element())
    }
}

/// What tests read, and how they let time pass: the deck has no sound there.
#[cfg(test)]
impl ScoreView {
    pub(crate) fn deck_for_test(&self) -> Option<Arc<Deck>> {
        self.playback.deck().cloned()
    }

    /// Where on the screen the note at `index` of `page` is.
    pub(crate) fn note_for_test(&self, page: usize, index: usize) -> gpui::Point<Pixels> {
        let note = &self.playback.notes[page][index];
        self.point_for_test(page, (note.x, note.y))
    }
}
