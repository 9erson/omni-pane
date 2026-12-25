use super::*;
use crate::score::{Measure, Part, engraved_page};

fn part(name: &str, staves: u32) -> Part {
    Part {
        id: name.into(),
        name: name.into(),
        abbreviation: None,
        staves,
    }
}

/// A singer, a piano on two staves and drums, in six measures: one repeated,
/// one after it at half speed, three of rest engraved as one, and a last.
pub(crate) fn score() -> Score {
    let measure = |number: usize| Measure {
        number: number.to_string(),
        time: Some("2/4".into()),
        ..Default::default()
    };
    Score {
        parts: vec![part("Voice", 1), part("Piano", 2), part("Drums", 1)],
        measures: (1..=6).map(measure).collect(),
        ..Default::default()
    }
}

const TIMEMAP: &str = r#"[
{"measureOn":"omni-measure-0","on":["a","p"],"qstamp":0.0,"tempo":120.0,"tstamp":0.0},
{"on":["b"],"off":["a"],"qstamp":1.0,"tstamp":500.0},
{"measureOn":"omni-measure-0-rend2","on":["a-rend2","p-rend2"],"off":["b","p"],"qstamp":2.0,"tstamp":1000.0},
{"on":["b-rend2"],"off":["a-rend2"],"qstamp":3.0,"tstamp":1500.0},
{"measureOn":"omni-measure-1","on":["c","d"],"off":["b-rend2","p-rend2"],"qstamp":4.0,"tempo":60.0,"tstamp":2000.0},
{"measureOn":"omni-measure-2","off":["c","d"],"qstamp":6.0,"tstamp":4000.0},
{"measureOn":"omni-measure-5","on":["e"],"qstamp":12.0,"tstamp":10000.0},
{"off":["e"],"qstamp":14.0,"tstamp":12000.0}]"#;

/// Times a little off the time map's, as the engraver's are.
const MIDI: &str = r#"{"header":{},"tracks":[
{"channel":0,"instrument":{"number":52},"name":"Voice","notes":[
 {"id":"a","midi":60,"time":0.0,"duration":0.496,"velocity":0.5},
 {"id":"b","midi":62,"time":0.4996,"duration":0.496,"velocity":0.5},
 {"id":"a-rend2","midi":60,"time":1.0,"duration":0.496,"velocity":0.5},
 {"id":"b-rend2","midi":62,"time":1.5,"duration":0.496,"velocity":0.5},
 {"id":"c","midi":64,"time":2.0,"duration":1.99,"velocity":0.5},
 {"id":"e","midi":65,"time":10.0,"duration":1.99,"velocity":1.0}]},
{"channel":0,"instrument":{"number":0},"name":"Piano","notes":[]},
{"channel":0,"instrument":{"number":0},"name":"Piano","notes":[
 {"id":"p","midi":48,"time":0.0,"duration":0.99,"velocity":0.5},
 {"id":"p-rend2","midi":48,"time":1.0,"duration":0.99,"velocity":0.5}]},
{"channel":9,"instrument":{"number":0},"name":"Drums","notes":[
 {"id":"d","midi":35,"time":2.0,"duration":0.5,"velocity":0.5}]}]}"#;

pub(crate) fn performance() -> Performance {
    Performance::new(&score(), TIMEMAP, MIDI).unwrap()
}

#[test]
fn notes_belong_to_parts_and_start_when_a_click_would_seek_to_them() {
    let played = performance();
    let starts: Vec<_> = played.notes.iter().map(|n| (n.at, n.part, n.key)).collect();
    assert_eq!(
        starts,
        [
            (0., 0, 60),
            (0., 1, 48),
            (500., 0, 62),
            (1000., 0, 60),
            (1000., 1, 48),
            (1500., 0, 62),
            (2000., 0, 64),
            (2000., 2, 35),
            (10000., 0, 65),
        ]
    );
    assert_eq!(played.notes[8].velocity, 127);
    assert_eq!(played.length, 12000.);
    let sound = |program, percussion| Instrument {
        program,
        percussion,
    };
    assert_eq!(
        played.instruments,
        [sound(52, false), sound(0, false), sound(0, true)]
    );
}

#[test]
fn a_repeated_note_is_found_in_the_pass_at_hand() {
    let played = performance();
    assert_eq!(played.onset("b", 0.), Some(500.));
    assert_eq!(played.onset("b", 1400.), Some(1500.));
    assert_eq!(played.onset("c", 0.), Some(2000.));
    assert_eq!(played.onset("nothing", 0.), None);
}

#[test]
fn every_moment_has_its_measure() {
    let played = performance();
    let at = |ms: f64| {
        let m = played.measure_at(ms).unwrap();
        (m.measure, m.at, m.end)
    };
    assert_eq!(at(0.), (0, 0., 1000.));
    assert_eq!(at(1200.), (0, 1000., 2000.));
    assert_eq!(at(2000.), (1, 2000., 4000.));
    // Three measures of rest, engraved as one.
    assert_eq!(at(4000.), (2, 4000., 6000.));
    assert_eq!(at(9999.), (4, 8000., 10000.));
    assert_eq!(at(12000.), (5, 10000., 12000.));
}

/// A measure that is never played is not a rest.
#[test]
fn a_skipped_measure_leaves_the_one_before_it_whole() {
    let skipped = TIMEMAP.replace("\"measureOn\":\"omni-measure-1\",", "");
    let timemap = skipped.replace("omni-measure-0-rend2", "omni-measure-1");
    let played = Performance::new(&score(), &timemap, MIDI).unwrap();
    assert_eq!(played.measures[0].count, 1);
}

#[test]
fn a_bar_is_counted_in_at_the_tempo_in_force() {
    let played = performance();
    assert_eq!(played.count_in(0.), [500., 500.]);
    assert_eq!(played.count_in(2500.), [1000., 1000.]);
    assert_eq!(played.count_in(12000.), [1000., 1000.]);

    assert_eq!(bar_beats("4/4"), [1.; 4]);
    assert_eq!(bar_beats("6/8"), [1.5, 1.5]);
    assert_eq!(bar_beats("3/8"), [0.5; 3]);
    assert_eq!(bar_beats("3+2/8"), [0.5; 5]);
    assert_eq!(bar_beats("2/4 + 3/8"), [1., 1., 0.5, 0.5, 0.5]);
    assert_eq!(bar_beats("Free"), [1.; 4]);
}

#[test]
fn the_playhead_meets_each_note_as_it_sounds() {
    let played = performance();
    let place = |measure| MeasureBox {
        measure,
        x: 0.1,
        y: 0.1,
        width: 0.4,
        height: 0.1,
    };
    let spot = |id: &str, measure, x| NoteSpot {
        id: id.into(),
        measure,
        x,
        y: 0.1,
    };
    let notes = [spot("p", 0, 0.21), spot("a", 0, 0.2), spot("b", 0, 0.4)];
    let x = |at, measure| played.playhead_x(at, &place(measure), &notes);
    let near = |a: f64, b: f64| assert!((a - b).abs() < 1e-9, "{a} {b}");
    near(x(0., 0), 0.2);
    near(x(250., 0), 0.3);
    near(x(500., 0), 0.4);
    near(x(750., 0), 0.45);
    near(x(1500., 0), 0.4);
    // Half way through three measures of rest.
    near(x(7000., 2), 0.3);
    near(x(7000., 0), 0.1);
}

#[test]
fn tracks_that_do_not_match_the_staves_go_by_name() {
    let mut score = score();
    score.parts[1].staves = 3;
    let played = Performance::new(&score, TIMEMAP, MIDI).unwrap();
    assert_eq!(played.notes[1].part, 1);
    assert_eq!(played.notes[7].part, 2);
}

/// Listing them would take 32 GB, so it is given up on before that.
#[test]
fn absurdly_many_staves_cost_nothing() {
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut score = score();
        score.parts[1].staves = 4_000_000_000;
        let played = Performance::new(&score, TIMEMAP, MIDI).unwrap();
        let _ = done.send((played.notes[1].part, played.notes[7].part));
    });
    let parts = finished.recv_timeout(std::time::Duration::from_secs(5));
    assert_eq!(parts, Ok((1, 2)));
}

#[test]
fn damaged_reports_are_errors() {
    let score = score();
    assert!(Performance::new(&score, "", MIDI).is_err());
    assert!(Performance::new(&score, TIMEMAP, "{}").is_err());
    let silent = Performance::new(&score, "[]", r#"{"tracks":[]}"#);
    assert!(silent.unwrap_err().contains("no notes"));
    // Without a time map the notes still play.
    let played = Performance::new(&score, "[]", MIDI).unwrap();
    assert_eq!(played.measure_at(0.), None);
    assert_eq!(played.count_in(0.), [500.; 2]);
}

#[test]
fn notes_are_found_on_the_page() {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink">
<svg viewBox="0 0 1000 2000"><g class="page-margin" transform="translate(50, 100)">
<g id="omni-measure-3" class="measure"><g class="staff"><path d="M0 0 L200 0"/>
<g class="note" id="n1"><g class="notehead"><use xlink:href="#E0A4" transform="translate(143, 300) scale(0.5, 0.5)"/></g></g>
<g class="note" id="hidden"/></g></g></g></svg></svg>"##;
    let notes = engraved_page(svg).notes;
    assert_eq!(notes.len(), 1);
    assert_eq!((notes[0].id.as_str(), notes[0].measure), ("n1", 3));
    assert!((notes[0].x - (143. + 78.5 + 50.) / 1000.).abs() < 1e-9);
    assert!((notes[0].y - 0.2).abs() < 1e-9);
}
