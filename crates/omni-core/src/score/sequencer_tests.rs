use super::*;
use crate::score::performance::tests::performance;

fn sequencer() -> Sequencer {
    Sequencer::new(Arc::new(performance()))
}

fn on(part: usize, key: u8) -> Sound {
    let velocity = 64;
    Sound::On {
        part,
        key,
        velocity,
    }
}

fn off(part: usize, key: u8) -> Sound {
    Sound::Off { part, key }
}

/// What sounds in the next `ms`, taken in one stretch.
fn play(sequencer: &mut Sequencer, ms: f64) -> Vec<(f64, Sound)> {
    let mut out = Vec::new();
    sequencer.advance(ms, &mut out);
    assert!(out.iter().all(|(at, _)| (0. ..=ms).contains(at)), "{out:?}");
    out
}

/// The same in many small stretches, as the audio thread takes it.
fn play_in_blocks(sequencer: &mut Sequencer, ms: f64) -> Vec<(f64, Sound)> {
    let blocks = (ms / 5.) as usize;
    let mut out = Vec::new();
    for block in 0..blocks {
        let start = block as f64 * 5.;
        let sounds = play(sequencer, 5.);
        out.extend(sounds.into_iter().map(|(at, sound)| (start + at, sound)));
    }
    out
}

fn starts(sounds: &[(f64, Sound)]) -> Vec<(f64, usize, u8)> {
    let starts = sounds.iter().filter_map(|(at, sound)| match sound {
        Sound::On { part, key, .. } => Some((at.round(), *part, *key)),
        _ => None,
    });
    starts.collect()
}

/// Every key struck was let go.
fn balanced(sounds: &[(f64, Sound)]) -> bool {
    let mut held = std::collections::HashSet::new();
    for (_, sound) in sounds {
        match sound {
            Sound::On { part, key, .. } => drop(held.insert((*part, *key))),
            Sound::Off { part, key } => drop(held.remove(&(*part, *key))),
            Sound::Click { .. } => {}
        }
    }
    held.is_empty()
}

#[test]
fn it_plays_to_the_end_and_starts_over() {
    let mut whole = sequencer();
    assert_eq!(play(&mut whole, 100.), [], "paused");
    whole.play();
    let all = play(&mut whole, 20_000.);
    assert_eq!(starts(&all).len(), 9);
    assert_eq!(starts(&all)[2], (500., 0, 62));
    assert!(balanced(&all));
    assert!(!whole.is_playing());
    assert_eq!(whole.position(), 12_000.);

    let mut blocks = sequencer();
    blocks.play();
    assert_eq!(starts(&play_in_blocks(&mut blocks, 20_000.)), starts(&all));

    whole.play();
    assert_eq!(starts(&play(&mut whole, 1.)), [(0., 0, 60), (0., 1, 48)]);
}

#[test]
fn tempo_stretches_time_and_steps_between_limits() {
    let mut half = sequencer();
    half.set_tempo(0.5);
    half.play();
    let sounds = play(&mut half, 1500.);
    assert_eq!(starts(&sounds)[2], (1000., 0, 62));
    assert_eq!(half.position(), 750.);
    // From here on at double speed.
    half.set_tempo(2.);
    assert_eq!(starts(&play(&mut half, 200.))[0].0, 125.);

    half.set_tempo(1.);
    half.step_tempo(false);
    assert_eq!(half.tempo(), 0.9);
    for _ in 0..20 {
        half.step_tempo(true);
    }
    assert_eq!(half.tempo(), 2.);
    for _ in 0..20 {
        half.step_tempo(false);
    }
    assert_eq!(half.tempo(), 0.25);
}

#[test]
fn seeking_and_pausing_let_go_of_what_sounds() {
    let mut player = sequencer();
    player.play();
    play(&mut player, 100.);
    player.seek(500.);
    let sounds = play(&mut player, 1.);
    assert_eq!(
        sounds,
        [(0., off(0, 60)), (0., off(1, 48)), (0., on(0, 62))],
        "the note sought sounds at once"
    );
    player.pause();
    assert_eq!(play(&mut player, 10.), [(0., off(0, 62))]);
    assert_eq!(player.position(), 501.);
    assert_eq!(play(&mut player, 10.), []);
    player.seek(1e9);
    assert_eq!(player.position(), 12_000.);
}

#[test]
fn mute_and_solo_act_while_playing() {
    let mut player = sequencer();
    player.play();
    play(&mut player, 100.);
    player.toggle_mute(1);
    assert_eq!(play(&mut player, 100.), [(0., off(1, 48))]);
    assert_eq!(
        starts(&play(&mut player, 1000.)),
        [(300., 0, 62), (800., 0, 60)]
    );
    // Solo wins over mute, and silences the others.
    player.seek(0.);
    player.toggle_solo(1);
    assert!(player.is_audible(1) && !player.is_audible(0));
    assert_eq!(
        starts(&play(&mut player, 1200.)),
        [(0., 1, 48), (1000., 1, 48)]
    );
    player.toggle_solo(1);
    player.toggle_mute(1);
    assert!((0..3).all(|part| player.is_audible(part)));
    player.toggle_mute(99);
}

#[test]
fn a_passage_repeats_without_a_gap() {
    let mut player = sequencer();
    player.seek(1200.);
    player.mark_start();
    assert_eq!(player.marks(), (Some(1000.), None));
    assert_eq!(player.passage(), None);
    player.mark_end();
    assert_eq!(player.passage(), Some((1000., 2000.)));
    player.seek(5000.);
    player.play();
    assert_eq!(player.position(), 1000., "starts inside the passage");
    let sounds = play(&mut player, 2600.);
    assert_eq!(
        starts(&sounds),
        [
            (0., 0, 60),
            (0., 1, 48),
            (500., 0, 62),
            (1000., 0, 60),
            (1000., 1, 48),
            (1500., 0, 62),
            (2000., 0, 60),
            (2000., 1, 48),
            (2500., 0, 62),
        ]
    );
    assert_eq!(player.position(), 1600.);
    // Unmarked, it plays on.
    player.clear_marks();
    assert_eq!(starts(&play(&mut player, 500.)).len(), 2);
    assert!(player.position() > 2000.);

    // An end before the start leaves only the end.
    player.mark_start();
    player.seek(0.);
    player.mark_end();
    assert_eq!(player.marks(), (None, Some(1000.)));
    player.seek(5000.);
    player.mark_start();
    assert_eq!(player.marks(), (Some(4000.), None));
}

#[test]
fn a_bar_is_clicked_before_the_music() {
    let mut player = sequencer();
    player.set_count_in(true);
    player.set_tempo(0.5);
    player.play();
    assert!(player.is_counting_in());
    let sounds = play_in_blocks(&mut player, 2005.);
    let rounded: Vec<_> = sounds.iter().map(|(at, s)| (at.round(), *s)).collect();
    assert_eq!(
        rounded,
        [
            (0., Sound::Click { accent: true }),
            (1000., Sound::Click { accent: false }),
            (2000., on(0, 60)),
            (2000., on(1, 48)),
        ]
    );
    assert!(!player.is_counting_in());
    // Pausing during the count leaves the place alone.
    player.pause();
    player.seek(500.);
    player.play();
    play(&mut player, 100.);
    player.pause();
    assert_eq!((player.position(), player.is_counting_in()), (500., false));
}

#[test]
fn voices_sharing_a_key_let_go_together() {
    let mut shared = performance();
    let mut second = shared.notes[0];
    (second.at, second.end) = (200., 700.);
    shared.notes = vec![shared.notes[0], second];
    let mut player = Sequencer::new(Arc::new(shared));
    player.play();
    assert_eq!(
        play(&mut player, 1000.),
        [
            (0., on(0, 60)),
            (200., off(0, 60)),
            (200., on(0, 60)),
            (700., off(0, 60)),
        ]
    );
}

#[test]
fn a_new_reading_keeps_the_settings_but_not_the_playing() {
    let mut old = sequencer();
    old.set_tempo(0.5);
    old.set_count_in(true);
    old.toggle_mute(2);
    old.seek(1000.);
    old.play();
    let mut new = sequencer();
    new.adopt(&old);
    assert_eq!((new.tempo(), new.position()), (0.5, 1000.));
    assert!(new.counts_in() && new.is_muted(2) && !new.is_playing());
}
