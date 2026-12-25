//! Practice playback in a real window (#669). The deck makes no sound here:
//! the tests take its sounds themselves and let the view's clock run.

use super::*;
use crate::score::synth::Deck;
use crate::viewer_commands::PlaybackCommand;
use omni_core::score::Sound;
use std::sync::Arc;

fn playback(command: PlaybackCommand) -> Command {
    score_command(ScoreCommand::Playback(command))
}

impl Harness {
    fn deck(&self, cx: &mut TestAppContext) -> Arc<Deck> {
        let view = self.view(cx);
        cx.update(|cx| view.read(cx).deck_for_test())
            .expect("nothing to play")
    }

    /// Let `ms` pass and return the keys struck, as `(part, key)`.
    fn listen(&self, cx: &mut TestAppContext, ms: f64) -> Vec<(usize, u8)> {
        let mut sounds = Vec::new();
        self.deck(cx).lock().advance(ms, &mut sounds);
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(40));
        cx.run_until_parked();
        let struck = sounds.into_iter().filter_map(|(_, sound)| match sound {
            Sound::On { part, key, .. } => Some((part, key)),
            _ => None,
        });
        struck.collect()
    }

    fn activate(&self, cx: &mut TestAppContext) {
        self.window
            .update(cx, |_, window, _| window.activate_window())
            .unwrap();
        cx.run_until_parked();
    }

    /// Whether the active tab shows as playing, and its footer's right side.
    fn footer(&self, cx: &mut TestAppContext) -> (bool, String) {
        cx.update(|cx| {
            let ws = self.workspace.read(cx);
            let view = &ws.views[&ws.state.current()];
            let summary = view.summary(Some(&self.path), cx);
            let mut footer = omni_core::tab_footer::TabFooterInfo::from_summary(&summary);
            view.capabilities().footer_detail(&summary, &mut footer, cx);
            (ws.is_tab_playing(ws.state.current(), cx), footer.right)
        })
    }

    fn bounds(
        &self,
        cx: &mut TestAppContext,
        name: &'static str,
    ) -> Option<gpui::Bounds<gpui::Pixels>> {
        gpui::VisualTestContext::from_window(self.window.into(), cx).debug_bounds(name)
    }

    fn click(&self, cx: &mut TestAppContext, at: gpui::Point<gpui::Pixels>) {
        gpui::VisualTestContext::from_window(self.window.into(), cx)
            .simulate_click(at, gpui::Modifiers::default());
        cx.run_until_parked();
    }
}

fn opened(cx: &mut TestAppContext) -> Harness {
    let h = open(cx, "hymn.musicxml", hymn().as_bytes());
    h.activate(cx);
    h.focus(cx);
    h
}

/// Forty bars of 4/4 at 120: two seconds each.
const BAR: f64 = 2000.;

#[gpui::test]
fn space_plays_and_pauses_with_the_time_in_the_footer(cx: &mut TestAppContext) {
    if !engine() {
        return;
    }
    let h = opened(cx);
    let (playing, right) = h.footer(cx);
    assert!(!playing);
    assert!(right.starts_with("0:00 / 1:20 · MusicXML"), "{right}");
    assert!(h.bounds(cx, "score-playhead").is_none(), "not used yet");

    h.keys(cx, "space");
    assert!(h.footer(cx).0);
    let struck = h.listen(cx, 100.);
    assert_eq!(struck, [(0, 65), (1, 65), (2, 65), (3, 65)]);
    let first = h.bounds(cx, "score-playhead").unwrap();
    h.listen(cx, 900.);
    let later = h.bounds(cx, "score-playhead").unwrap();
    assert!(later.left() > first.left(), "{first:?} {later:?}");
    h.listen(cx, 3. * BAR);
    assert!(h.footer(cx).1.starts_with("0:07 / 1:20"));
    let (left, ..) = shown(&h, cx);
    assert!(left.contains("m. 4"), "{left}");

    h.keys(cx, "space");
    assert!(!h.footer(cx).0);
    assert_eq!(h.listen(cx, BAR), [], "paused");
    h.keys(cx, "cmd-left");
    assert!(h.footer(cx).1.starts_with("0:00"));

    // To the end, where it stops by itself.
    h.keys(cx, "space");
    h.listen(cx, 50. * BAR);
    let (playing, right) = h.footer(cx);
    assert!(!playing && right.starts_with("1:20 / 1:20"), "{right}");
}

#[gpui::test]
fn clicking_a_note_moves_the_playhead_there(cx: &mut TestAppContext) {
    if !engine() {
        return;
    }
    let h = opened(cx);
    let view = h.view(cx);
    let note =
        |cx: &mut TestAppContext, index| cx.update(|cx| view.read(cx).note_for_test(0, index));
    // The page lists the four voices of a measure before the next one.
    let third = note(cx, 8);
    h.click(cx, third);
    assert_eq!(h.deck(cx).lock().position(), 2. * BAR);
    let playhead = h.bounds(cx, "score-playhead").unwrap();
    let off = f32::from(playhead.center().x - third.x).abs();
    assert!(off < 2., "{playhead:?} {third:?}");
    // Between the staves is no note.
    h.click(cx, third + gpui::point(gpui::px(0.), gpui::px(25.)));
    h.click(cx, third + gpui::point(gpui::px(25.), gpui::px(0.)));
    assert_eq!(h.deck(cx).lock().position(), 2. * BAR);
    // It works while playing.
    h.keys(cx, "space");
    h.listen(cx, 300.);
    let first = note(cx, 0);
    h.click(cx, first);
    assert!(h.footer(cx).0);
    assert_eq!(h.listen(cx, 100.).len(), 4);
    assert_eq!(h.deck(cx).lock().position(), 100.);
}

#[gpui::test]
fn the_pages_follow_the_playhead_until_the_user_scrolls_away(cx: &mut TestAppContext) {
    if !engine() {
        return;
    }
    let h = opened(cx);
    for layout in [PdfLayoutMode::Continuous, PdfLayoutMode::SinglePage] {
        h.run(cx, playback(PlaybackCommand::ReturnToStart));
        h.score(cx, ScoreCommand::SetLayout(layout));
        h.run(cx, playback(PlaybackCommand::PlayPause));
        assert_eq!(h.state(cx).page.0, 0, "{layout:?}");
        for _ in 0..12 {
            h.listen(cx, BAR);
        }
        let at = h.state(cx);
        assert_eq!((at.page.0, at.marked), (1, None), "{layout:?}");
        assert!(h.bounds(cx, "score-playhead").is_some(), "{layout:?}");
        // Look at the last page while it plays on.
        h.score(cx, ScoreCommand::ShowMeasure(39));
        h.listen(cx, BAR);
        h.listen(cx, BAR);
        assert_eq!(h.state(cx).page.0, 3, "{layout:?}");
        h.run(cx, playback(PlaybackCommand::PlayPause));
    }
}

#[gpui::test]
fn the_toolbar_mutes_and_solos_parts_while_they_play(cx: &mut TestAppContext) {
    use crate::tab_capabilities::TabCapabilities as _;
    use crate::toolbar::test_support::ToolbarExt as _;
    use omni_core::tab_toolbar::GroupRow;
    if !engine() {
        return;
    }
    let h = opened(cx);
    // Inspector still lists the parts, without mute/solo toggles (#728).
    let view = h.view(cx);
    let media = h
        .window
        .update(cx, |_, window, cx| view.inspector_media(window, cx))
        .unwrap()
        .unwrap();
    assert_eq!(media.parts.len(), 4);
    assert!(media.parts.iter().all(|part| part.toggles.is_empty()));

    let parts = |cx: &mut TestAppContext| {
        let toolbar = h
            .window
            .update(cx, |_, window, cx| {
                let tab = h.workspace.read(cx).state.current();
                h.workspace.read(cx).tab_toolbar(tab, window, cx)
            })
            .unwrap()
            .expect("score toolbar");
        toolbar
            .group(crate::toolbar::score::PARTS_ID)
            .expect("Parts menu")
            .rows()
            .iter()
            .filter_map(|row| match row {
                GroupRow::Tool(tool) => Some((tool.active == Some(true), tool.command)),
                GroupRow::Separator => None,
            })
            .collect::<Vec<_>>()
    };
    let rows = parts(cx);
    assert_eq!(rows.len(), 8);
    h.keys(cx, "space");
    // Each part contributes two rows: Mute then Solo.
    let alto_mute = rows[2].1;
    let bass_solo = rows[7].1;
    h.run(cx, alto_mute);
    assert_eq!(h.listen(cx, BAR), [(0, 65), (2, 65), (3, 65)]);
    h.run(cx, bass_solo);
    assert_eq!(h.listen(cx, BAR), [(3, 65)]);
    let now = parts(cx);
    assert!(now[2].0 && now[7].0 && !now[0].0);
    h.run(cx, bass_solo);
    h.run(cx, alto_mute);
    assert_eq!(h.listen(cx, BAR).len(), 4);
    let toolbar = h
        .window
        .update(cx, |_, window, cx| {
            let tab = h.workspace.read(cx).state.current();
            h.workspace.read(cx).tab_toolbar(tab, window, cx)
        })
        .unwrap()
        .expect("score toolbar");
    assert!(!toolbar.is_on(alto_mute) && !toolbar.is_on(bass_solo));
}

#[gpui::test]
fn tempo_loop_and_count_in_come_from_commands(cx: &mut TestAppContext) {
    if !engine() {
        return;
    }
    let h = opened(cx);
    h.run(cx, playback(PlaybackCommand::Slower));
    h.run(cx, playback(PlaybackCommand::Slower));
    let (_, right) = h.footer(cx);
    assert!(right.starts_with("0:00 / 1:20 · 80% · "), "{right}");
    h.run(cx, playback(PlaybackCommand::OriginalTempo));

    let seek = |cx: &mut TestAppContext, bar: f64| h.deck(cx).lock().seek(bar * BAR);
    seek(cx, 2.);
    h.keys(cx, "[");
    seek(cx, 3.);
    h.keys(cx, "]");
    assert_eq!(h.deck(cx).lock().passage(), Some((2. * BAR, 4. * BAR)));
    seek(cx, 9.);
    h.run(cx, playback(PlaybackCommand::ToggleCountIn));
    h.keys(cx, "space");
    assert_eq!(h.deck(cx).lock().position(), 2. * BAR);
    assert_eq!(h.listen(cx, BAR - 10.), [], "one bar of clicks");
    // Two bars, twice.
    assert_eq!(h.listen(cx, 4. * BAR).len(), 16);
    assert!((2. * BAR..4. * BAR).contains(&h.deck(cx).lock().position()));
    h.run(cx, playback(PlaybackCommand::ClearLoop));
    h.listen(cx, 3. * BAR);
    assert!(h.deck(cx).lock().position() > 4. * BAR);
}

#[gpui::test]
fn playback_pauses_off_screen_ends_with_the_tab_and_is_not_saved(cx: &mut TestAppContext) {
    if !engine() {
        return;
    }
    let h = opened(cx);
    let saved = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let ws = h.workspace.read(cx);
            ws.views[&ws.state.current()].live_resource(cx)
        })
    };
    let fresh = saved(cx);
    h.keys(cx, "space");
    h.listen(cx, 1500.);
    assert_eq!(saved(cx), fresh, "nothing of it is in the session");

    // Another window comes forward.
    let deck = h.deck(cx);
    let window: gpui::AnyWindowHandle = h.window.into();
    gpui::VisualTestContext::from_window(window, cx).deactivate_window();
    cx.run_until_parked();
    assert!(!deck.lock().is_playing());
    h.activate(cx);
    assert!(!deck.lock().is_playing(), "it does not resume by itself");

    // Another tab comes forward in the pane.
    h.keys(cx, "space");
    assert!(deck.lock().is_playing());
    let tab = cx.update(|cx| h.workspace.read(cx).state.current());
    h.run(cx, Command::NewTab);
    assert_ne!(cx.update(|cx| h.workspace.read(cx).state.current()), tab);
    assert!(!deck.lock().is_playing());
    assert!(!deck.is_closed());
    assert_eq!(deck.lock().position(), 1500.);

    h.run(cx, Command::CloseTab(tab));
    assert!(deck.is_closed(), "closing the tab ends the sound");
}

/// The file changed on disk: the music stops, the settings stay.
#[gpui::test]
fn a_reload_stops_the_music_and_keeps_the_settings(cx: &mut TestAppContext) {
    if !engine() {
        return;
    }
    let h = opened(cx);
    h.keys(cx, "space");
    h.listen(cx, 3. * BAR);
    let old = h.deck(cx);
    {
        let mut old = old.lock();
        old.toggle_mute(2);
        old.set_tempo(0.5);
    }
    let view = h.view(cx);
    h.window
        .update(cx, |_, window, cx| {
            view.update(cx, |view, cx| view.reload_for_test(window, cx))
        })
        .unwrap();
    cx.run_until_parked();
    assert!(old.is_closed() && !old.lock().is_playing());
    let new = h.deck(cx);
    assert!(!Arc::ptr_eq(&old, &new));
    {
        let new = new.lock();
        assert_eq!((new.position(), new.tempo()), (3. * BAR, 0.5));
        assert!(new.is_muted(2) && !new.is_playing());
    }

    // A file that is gone has no music left to play.
    h.keys(cx, "space");
    assert!(new.lock().is_playing());
    std::fs::remove_file(&h.path).unwrap();
    h.window
        .update(cx, |_, window, cx| {
            view.update(cx, |view, cx| view.reload_for_test(window, cx))
        })
        .unwrap();
    cx.run_until_parked();
    assert!(new.is_closed() && !h.footer(cx).0);
}

#[gpui::test]
fn a_score_without_notes_says_so_and_offers_no_playback(cx: &mut TestAppContext) {
    if !engine() {
        return;
    }
    let silent = "<score-partwise version=\"4.0\"><part-list><score-part id=\"P1\">\
        <part-name>Rest</part-name></score-part></part-list><part id=\"P1\"><measure number=\"1\">\
        <attributes><divisions>1</divisions></attributes>\
        <note><rest/><duration>4</duration></note></measure></part></score-partwise>";
    let h = open(cx, "rest.musicxml", silent.as_bytes());
    h.focus(cx);
    h.keys(cx, "space");
    let view = h.view(cx);
    let menu = cx.update(|cx| view.read(cx).menu_for_test());
    let offered = menu.iter().any(|row| {
        matches!(row, crate::viewer_shell::ViewerMenuEntry::Row(row)
            if row.command == playback(PlaybackCommand::PlayPause))
    });
    assert!(!offered);
    let (playing, right) = h.footer(cx);
    assert!(!playing && right.starts_with("MusicXML"), "{right}");
    assert!(h.bounds(cx, "score-transport").is_some(), "the reason");
}

fn wait(cx: &mut TestAppContext, ms: u64) {
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(ms));
    cx.run_until_parked();
}

fn is_playing(h: &Harness, cx: &mut TestAppContext) -> bool {
    cx.update(|cx| {
        let ws = h.workspace.read(cx);
        ws.is_tab_playing(ws.state.current(), cx)
    })
}

/// A score document (#671) plays from its pages, in Split and in Preview.
#[gpui::test]
fn a_document_plays_in_split_and_preview_and_pauses_in_edit(cx: &mut TestAppContext) {
    if !engine() {
        return;
    }
    for command in [Command::SplitScore, Command::PreviewScore] {
        // A new window each time: gpui keeps the bounds of what is gone.
        let h = opened(cx);
        let view = h.view(cx).entity_id();
        h.run(cx, Command::SplitScore);
        wait(cx, 200);
        h.run(cx, command);
        wait(cx, 200);
        let deck = h.deck(cx);
        assert!(!is_playing(&h, cx));
        h.run(cx, playback(PlaybackCommand::PlayPause));
        assert!(is_playing(&h, cx), "the tab shows it: {command:?}");
        assert!(h.bounds(cx, "audio-playing-bars").is_some(), "{command:?}");
        assert_eq!(h.listen(cx, 100.).len(), 4, "{command:?}");
        assert!(h.bounds(cx, "score-playhead").is_some(), "{command:?}");

        // Edit hides the pages: they stay alive, silent and in place.
        h.run(cx, Command::EditScoreSource);
        assert!(!deck.lock().is_playing() && !deck.is_closed());
        assert!(!is_playing(&h, cx));
        h.run(cx, command);
        wait(cx, 200);
        assert_eq!(h.view(cx).entity_id(), view);
        assert!(Arc::ptr_eq(&deck, &h.deck(cx)), "nothing was typed");
        assert_eq!(deck.lock().position(), 100.);
        assert!(!deck.lock().is_playing(), "it does not resume by itself");
    }
}

#[gpui::test]
fn a_document_pauses_when_its_tab_or_window_is_not_in_front(cx: &mut TestAppContext) {
    if !engine() {
        return;
    }
    let h = opened(cx);
    h.run(cx, Command::SplitScore);
    wait(cx, 200);
    let deck = h.deck(cx);
    h.run(cx, playback(PlaybackCommand::PlayPause));
    assert!(deck.lock().is_playing());
    let window: gpui::AnyWindowHandle = h.window.into();
    gpui::VisualTestContext::from_window(window, cx).deactivate_window();
    cx.run_until_parked();
    assert!(!deck.lock().is_playing());
    h.activate(cx);

    h.run(cx, playback(PlaybackCommand::PlayPause));
    assert!(deck.lock().is_playing());
    let tab = cx.update(|cx| h.workspace.read(cx).state.current());
    h.run(cx, Command::NewTab);
    assert_ne!(cx.update(|cx| h.workspace.read(cx).state.current()), tab);
    assert!(!deck.lock().is_playing() && !deck.is_closed());

    h.run(cx, Command::CloseTab(tab));
    assert!(deck.is_closed(), "closing the tab ends the sound");
}

/// Every new engraving of the text retires the deck of the old pages.
#[gpui::test]
fn typing_stops_the_music_and_keeps_the_settings(cx: &mut TestAppContext) {
    if !engine() {
        return;
    }
    let h = opened(cx);
    h.run(cx, Command::SplitScore);
    wait(cx, 200);
    let mut old = h.deck(cx);
    old.lock().toggle_mute(2);
    old.lock().seek(3. * BAR);
    // Broken text leaves the pages up, and what they play with them.
    for (text, engraves) in [
        (hymn().replacen("<step>F", "<step>G", 1), true),
        (hymn().replacen("<score-partwise", "<score-part", 1), false),
        (hymn(), true),
    ] {
        h.run(cx, playback(PlaybackCommand::PlayPause));
        assert!(old.lock().is_playing());
        h.window
            .update(cx, |_, window, cx| {
                h.workspace.update(cx, |ws, cx| {
                    let tab = ws.state.current();
                    let Resource::Editor(doc) = ws.state.tabs()[&tab].resource else {
                        panic!("not a document");
                    };
                    assert!(ws.rewrite_editor_buffer(doc, text, window, cx));
                })
            })
            .unwrap();
        cx.run_until_parked();
        assert!(old.lock().is_playing(), "still typing");
        wait(cx, 200);
        let new = h.deck(cx);
        assert_eq!(Arc::ptr_eq(&old, &new), !engraves);
        assert_eq!(old.is_closed(), engraves);
        assert_eq!(is_playing(&h, cx), !engraves);
        if !engraves {
            h.run(cx, playback(PlaybackCommand::PlayPause));
        }
        assert!(new.lock().is_muted(2) && !new.lock().is_playing());
        assert_eq!(new.lock().position(), 3. * BAR);
        old = new;
    }
}
