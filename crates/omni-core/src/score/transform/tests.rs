use super::*;
use crate::jobs::JobQueue;
use crate::score::{read, source_of};
use roxmltree::Document;

// --- Fixtures ---

/// `C4`, `F#5`, `Bb3` or `R` for a rest.
fn note(name: &str, duration: u32, voice: u32, extra: &str) -> String {
    note_on(name, duration, voice, "", extra)
}

fn note_on(name: &str, duration: u32, voice: u32, before: &str, extra: &str) -> String {
    let sound = if name == "R" {
        "<rest/>".to_owned()
    } else {
        let alter = match &name[1..name.len() - 1] {
            "#" => "<alter>1</alter>",
            "b" => "<alter>-1</alter>",
            "##" => "<alter>2</alter>",
            _ => "",
        };
        let (step, octave) = (&name[..1], &name[name.len() - 1..]);
        format!("<pitch><step>{step}</step>{alter}<octave>{octave}</octave></pitch>")
    };
    format!(
        "<note>{before}{sound}<duration>{duration}</duration><voice>{voice}</voice>\
         <type>quarter</type>{extra}</note>\n"
    )
}

fn attributes(fifths: i32, clef: &str) -> String {
    format!(
        "<attributes><divisions>2</divisions><key><fifths>{fifths}</fifths></key>\
         <time><beats>4</beats><beat-type>4</beat-type></time>{clef}</attributes>\n"
    )
}

const TREBLE: &str = "<clef><sign>G</sign><line>2</line></clef>";
const BASS: &str = "<clef><sign>F</sign><line>4</line></clef>";
const BACKUP: &str = "<backup><duration>8</duration></backup>\n";

fn lyric(text: &str) -> String {
    format!("<lyric number=\"1\"><syllabic>single</syllabic><text>{text}</text></lyric>")
}

fn score(parts: &[(&str, &str, String)]) -> String {
    let list: String = parts
        .iter()
        .map(|(id, name, _)| {
            format!(
                "<score-part id=\"{id}\"><part-name>{name}</part-name>\
                 <score-instrument id=\"{id}-I1\"><instrument-name>Choir</instrument-name></score-instrument>\
                 <midi-instrument id=\"{id}-I1\"><midi-program>53</midi-program></midi-instrument></score-part>\n"
            )
        })
        .collect();
    let music: String = parts
        .iter()
        .map(|(id, _, measures)| format!("<part id=\"{id}\">\n{measures}</part>\n"))
        .collect();
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE score-partwise PUBLIC \"-//Recordare//DTD MusicXML 4.0 Partwise//EN\" \"http://www.musicxml.org/dtds/partwise.dtd\">\n\
         <!-- kept --><score-partwise version=\"4.0\">\n<work><work-title>Hymn &amp; more</work-title></work>\n\
         <part-list>{list}</part-list>\n{music}</score-partwise>\n"
    )
}

fn measure(number: u32, music: &str) -> String {
    format!("<measure number=\"{number}\">{music}</measure>\n")
}

/// Soprano, alto, tenor and bass on a staff each: two measures with words, a
/// tie over the barline and a common rest.
fn open_satb() -> String {
    let tie = "<notations><tied type=\"start\"/></notations>";
    let tied = "<notations><tied type=\"stop\"/></notations>";
    let start = "<tie type=\"start\"/>";
    let stop = "<tie type=\"stop\"/>";
    let voice = |clef: &str, notes: [&str; 3], words: [&str; 2], mark: &str| {
        let long = note(notes[1], 6, 1, &format!("{tie}{}", lyric(words[1]))).replacen(
            "</duration>",
            &format!("</duration>{start}"),
            1,
        );
        let held =
            note(notes[1], 4, 1, tied).replacen("</duration>", &format!("</duration>{stop}"), 1);
        measure(
            1,
            &format!(
                "{}{mark}{}{long}",
                attributes(-1, clef),
                note(notes[0], 2, 1, &lyric(words[0]))
            ),
        ) + &measure(
            2,
            &format!(
                "<print new-system=\"yes\"/>{held}{}{}<barline location=\"right\"><bar-style>light-heavy</bar-style></barline>",
                note(notes[2], 2, 1, ""),
                note("R", 2, 1, "")
            ),
        )
    };
    let tempo = "<direction placement=\"above\"><direction-type><metronome><beat-unit>quarter</beat-unit>\
                 <per-minute>72</per-minute></metronome></direction-type><sound tempo=\"72\"/></direction>";
    score(&[
        (
            "P1",
            "Soprano",
            voice(TREBLE, ["F4", "A4", "Bb4"], ["Lo,", "how"], tempo),
        ),
        (
            "P2",
            "Alto",
            voice(TREBLE, ["C4", "F4", "F4"], ["Lo,", "how"], ""),
        ),
        (
            "P3",
            "Tenor",
            voice(BASS, ["A3", "C4", "D4"], ["Lo,", "a"], ""),
        ),
        (
            "P4",
            "Bass",
            voice(BASS, ["F3", "F3", "Bb2"], ["Lo,", "rose"], ""),
        ),
    ])
}

/// The same kind of score on two staves of one part.
fn closed_one_part() -> String {
    let staff = |notes: String, staff: u32| {
        notes.replace(
            "<type>quarter</type>",
            &format!("<type>quarter</type><staff>{staff}</staff>"),
        )
    };
    let lines = [
        staff(
            note("G4", 4, 1, &lyric("A")) + &note("A4", 4, 1, &lyric("men")),
            1,
        ),
        staff(note("E4", 4, 2, "") + &note("F4", 4, 2, ""), 1),
        staff(note("C4", 4, 5, "") + &note("C4", 4, 5, ""), 2),
        staff(note("C3", 4, 6, "") + &note("F3", 4, 6, ""), 2),
    ]
    .join(BACKUP);
    let clefs = "<staves>2</staves><clef number=\"1\"><sign>G</sign><line>2</line></clef>\
                 <clef number=\"2\"><sign>F</sign><line>4</line></clef>";
    score(&[("P1", "Choir", measure(1, &(attributes(0, clefs) + &lines)))])
}

fn piano() -> String {
    let right = note("C5", 4, 1, "<staff>1</staff>")
        + &note_on("E5", 4, 1, "<chord/>", "<staff>1</staff>")
        + &note("D5", 4, 1, "<staff>1</staff>");
    let left = note("C3", 8, 5, "<staff>2</staff>");
    let clefs = "<staves>2</staves><clef number=\"1\"><sign>G</sign><line>2</line></clef>\
                 <clef number=\"2\"><sign>F</sign><line>4</line></clef>";
    let harmony = "<harmony><root><root-step>C</root-step></root><kind>major</kind>\
                   <bass><bass-step>E</bass-step></bass></harmony>";
    score(&[(
        "P1",
        "Piano",
        measure(
            1,
            &format!("{}{harmony}{right}{BACKUP}{left}", attributes(0, clefs)),
        ),
    )])
}

// --- Reading results ---

/// What a listener and a singer get from a part: measure, voice, onset and
/// length in quarter notes, pitches, words, and ties.
#[derive(Clone, Debug, PartialEq)]
struct Sung {
    measure: usize,
    voice: String,
    at: f64,
    length: f64,
    pitch: String,
    words: String,
    ties: String,
}

fn sung(xml: &str, name: &str) -> Vec<Sung> {
    let doc = parse(xml).unwrap();
    let root = doc.root_element();
    let id = root
        .descendants()
        .filter(|n| n.has_tag_name("score-part"))
        .find(|n| child(*n, "part-name").and_then(text_of).as_deref() == Some(name))
        .unwrap_or_else(|| panic!("no part {name} in {xml}"))
        .attribute("id")
        .unwrap();
    let part = elements(root, "part")
        .find(|p| p.attribute("id") == Some(id))
        .unwrap();
    let mut divisions = 1.;
    let mut all = Vec::new();
    for (index, measure) in elements(part, "measure").enumerate() {
        let (mut at, mut last) = (0f64, 0f64);
        for node in measure.children().filter(|n| n.is_element()) {
            if let Some(value) = child(node, "divisions").and_then(text_of) {
                divisions = value.parse().unwrap();
            }
            let length = child(node, "duration")
                .and_then(text_of)
                .map_or(0., |d| d.parse::<f64>().unwrap() / divisions);
            match node.tag_name().name() {
                "backup" => at -= length,
                "forward" => at += length,
                "note" => {
                    let start = if child(node, "chord").is_some() {
                        last
                    } else {
                        at
                    };
                    let words: Vec<_> = elements(node, "lyric")
                        .filter_map(|l| child(l, "text").and_then(text_of))
                        .collect();
                    let ties: Vec<_> = elements(node, "tie")
                        .filter_map(|t| t.attribute("type"))
                        .collect();
                    if child(node, "rest").is_none() || node.attribute("print-object") != Some("no")
                    {
                        all.push(Sung {
                            measure: index,
                            voice: child(node, "voice").and_then(text_of).unwrap_or_default(),
                            at: start,
                            length,
                            pitch: pitch_name(node),
                            words: words.join("|"),
                            ties: ties.join(" "),
                        });
                    }
                    last = start;
                    at = start + length;
                }
                _ => {}
            }
        }
    }
    all.sort_by(|a, b| {
        (a.measure, &a.voice)
            .cmp(&(b.measure, &b.voice))
            .then(a.at.total_cmp(&b.at))
    });
    all
}

fn pitch_name(note: Node) -> String {
    let Some(pitch) = child(note, "pitch") else {
        return "R".into();
    };
    let get = |name| child(pitch, name).and_then(text_of).unwrap_or_default();
    let sign = match get("alter").as_str() {
        "1" => "#",
        "2" => "##",
        "-1" => "b",
        "-2" => "bb",
        _ => "",
    };
    format!("{}{sign}{}", get("step"), get("octave"))
}

fn pitches(xml: &str, name: &str) -> Vec<String> {
    sung(xml, name).into_iter().map(|s| s.pitch).collect()
}

fn texts(xml: &str, tag: &str) -> Vec<String> {
    let doc = parse(xml).unwrap();
    doc.descendants()
        .filter(|n| n.has_tag_name(tag))
        .filter_map(text_of)
        .collect()
}

fn run(xml: &str, transform: Transform) -> (String, String) {
    let (suffix, text) = apply(xml, &transform).unwrap();
    assert!(!text.contains("<!ENTITY"));
    let reading = read(&text);
    assert_eq!(reading.score.diagnostics, [], "{text}");
    assert!(reading.engravable.is_some());
    (suffix, text)
}

fn names(xml: &str) -> Vec<String> {
    read(xml).score.parts.into_iter().map(|p| p.name).collect()
}

// --- Transpose ---

#[test]
fn transposing_moves_notes_keys_chords_and_names_the_key() {
    let (suffix, up) = run(&piano(), Transform::Transpose(-2));
    assert_eq!(suffix, "Bb");
    assert_eq!(pitches(&up, "Piano"), ["Bb4", "D5", "C5", "Bb2"]);
    assert_eq!(texts(&up, "fifths"), ["-2"]);
    assert_eq!(
        (texts(&up, "root-step"), texts(&up, "root-alter")),
        (vec!["B".into()], vec!["-1".into()])
    );
    assert_eq!(texts(&up, "bass-step"), ["D"]);
    // Everything else is the source's, to the byte.
    assert!(up.starts_with(&piano()[..piano().find("<part id").unwrap()]));

    let (suffix, up) = run(&open_satb(), Transform::Transpose(2));
    assert_eq!(suffix, "G");
    assert_eq!(pitches(&up, "Soprano"), ["G4", "B4", "B4", "C5", "R"]);
    assert_eq!(texts(&up, "text"), texts(&open_satb(), "text"));
}

#[test]
fn a_round_trip_restores_the_notes() {
    let source = open_satb();
    for semitones in (-12..=12).filter(|s| *s != 0) {
        let (_, there) = run(&source, Transform::Transpose(semitones));
        let (_, back) = run(&there, Transform::Transpose(-semitones));
        for part in ["Soprano", "Alto", "Tenor", "Bass"] {
            assert_eq!(sung(&back, part), sung(&source, part), "{semitones} {part}");
        }
        assert_eq!(texts(&back, "fifths"), texts(&source, "fifths"));
    }
}

#[test]
fn an_octave_keeps_the_key_and_says_so_in_the_name() {
    let (suffix, up) = run(&piano(), Transform::Transpose(12));
    assert_eq!(suffix, "up-12");
    assert_eq!(texts(&up, "fifths"), ["0"]);
    assert_eq!(pitches(&up, "Piano"), ["C6", "E6", "D6", "C4"]);
}

#[test]
fn printed_accidentals_follow_the_note() {
    let sharp = "<accidental parentheses=\"yes\">sharp</accidental>";
    let music = attributes(0, TREBLE) + &note("F#4", 4, 1, sharp) + &note("F#4", 4, 1, "");
    let source = score(&[("P1", "Solo", measure(1, &music))]);
    let (_, flat) = run(&source, Transform::Transpose(-2));
    assert_eq!(pitches(&flat, "Solo"), ["E4", "E4"]);
    // E natural against the E flat of the key, printed once as before.
    assert!(flat.contains("<accidental parentheses=\"yes\">natural</accidental>"));
    assert_eq!(texts(&flat, "accidental").len(), 1);
}

#[test]
fn a_score_without_a_key_gets_one_that_keeps_its_accidentals_right() {
    let music =
        "<attributes><divisions>2</divisions><clef><sign>G</sign><line>2</line></clef></attributes>"
            .to_owned() + &note("C4", 8, 1, "");
    let source = score(&[("P1", "Solo", measure(1, &music))]);
    let (suffix, up) = run(&source, Transform::Transpose(2));
    assert_eq!(suffix, "up-2");
    assert!(up.contains("<divisions>2</divisions><key><fifths>2</fifths></key><clef>"));
}

#[test]
fn transposing_instruments_keep_their_own_transposition() {
    let transpose = "<transpose><diatonic>-1</diatonic><chromatic>-2</chromatic></transpose>";
    let concert = measure(1, &(attributes(0, TREBLE) + &note("C4", 8, 1, "")));
    let clarinet = measure(
        1,
        &(attributes(2, &format!("{TREBLE}{transpose}")) + &note("D4", 8, 1, "")),
    );
    // Listed first, but the key in the name is the one that sounds.
    let source = score(&[("P1", "Clarinet", clarinet), ("P2", "Flute", concert)]);
    let (suffix, up) = run(&source, Transform::Transpose(3));
    assert_eq!(suffix, "Eb");
    assert_eq!(texts(&up, "fifths"), ["-1", "-3"]);
    assert_eq!(
        (pitches(&up, "Clarinet"), pitches(&up, "Flute")),
        (vec!["F4".into()], vec!["Eb4".into()])
    );
    assert!(up.contains(transpose));
}

#[test]
fn keys_past_six_accidentals_are_respelled_with_their_notes() {
    // C, then E flat: up a semitone they are D flat and E.
    let later = "<attributes><key><fifths>-3</fifths></key></attributes>";
    let music = measure(1, &(attributes(0, TREBLE) + &note("C4", 8, 1, "")))
        + &measure(2, &(later.to_owned() + &note("Eb4", 8, 1, "")));
    let (suffix, up) = run(&score(&[("P1", "Solo", music)]), Transform::Transpose(1));
    assert_eq!(suffix, "Db");
    assert_eq!(texts(&up, "fifths"), ["-5", "4"]);
    assert_eq!(pitches(&up, "Solo"), ["Db4", "E4"]);
}

#[test]
fn a_note_that_would_need_three_sharps_is_respelled_and_marked() {
    let music = attributes(-5, TREBLE)
        + &note("F##4", 4, 1, "<accidental>double-sharp</accidental>")
        + &note("G4", 4, 1, "");
    let (_, up) = run(
        &score(&[("P1", "Solo", measure(1, &music))]),
        Transform::Transpose(-2),
    );
    // D flat to B: F double sharp would be D triple sharp.
    assert_eq!(texts(&up, "fifths"), ["5"]);
    assert_eq!(pitches(&up, "Solo"), ["E#4", "E#4"]);
    assert_eq!(texts(&up, "accidental"), ["sharp", "sharp"]);
}

#[test]
fn transposing_reports_what_it_cannot_do() {
    let high = score(&[(
        "P1",
        "Solo",
        measure(7, &(attributes(0, TREBLE) + &note("C9", 8, 1, ""))),
    )]);
    let error = apply(&high, &Transform::Transpose(12)).unwrap_err();
    assert!(error.contains("Measure 7"), "{error}");
    let odd = high.replace("<step>C</step>", "<step>H</step>");
    let error = apply(&odd, &Transform::Transpose(1)).unwrap_err();
    assert!(error.contains("H9"), "{error}");
}

/// F sharp down a semitone is F, ten fifths away; a part in C goes to B.
#[test]
fn a_part_without_a_key_gets_one_within_reach() {
    let bare = "<attributes><divisions>2</divisions></attributes>".to_owned();
    let source = score(&[
        (
            "P1",
            "Flute",
            measure(1, &(attributes(6, TREBLE) + &note("F#4", 8, 1, ""))),
        ),
        (
            "P2",
            "Horn",
            measure(1, &(bare + &note("C4", 4, 1, "") + &note("F4", 4, 1, ""))),
        ),
    ]);
    for semitones in (-11..=11).filter(|s| *s != 0) {
        let (_, moved) = run(&source, Transform::Transpose(semitones));
        for fifths in texts(&moved, "fifths") {
            let fifths: i32 = fifths.parse().unwrap();
            assert!(fifths.abs() <= 6, "{semitones}: {fifths}");
        }
    }
    let (_, down) = run(&source, Transform::Transpose(-2));
    assert_eq!(texts(&down, "fifths"), ["4", "-2"]);
    assert_eq!(pitches(&down, "Horn"), ["Bb3", "Eb4"]);
}

#[test]
fn a_cancelled_key_is_the_one_that_was_written() {
    // C, then E flat, then C again: up a semitone D flat, E and D flat.
    let change = |cancel: i32, fifths: i32| {
        format!(
            "<attributes><key><cancel>{cancel}</cancel><fifths>{fifths}</fifths></key></attributes>"
        )
    };
    let music = measure(1, &(attributes(0, TREBLE) + &note("C4", 8, 1, "")))
        + &measure(2, &(change(0, -3) + &note("Eb4", 8, 1, "")))
        + &measure(3, &(change(-3, 0) + &note("C4", 8, 1, "")));
    let (_, up) = run(&score(&[("P1", "Solo", music)]), Transform::Transpose(1));
    assert_eq!(texts(&up, "fifths"), ["-5", "4", "-5"]);
    assert_eq!(texts(&up, "cancel"), ["-5", "4"]);
}

#[test]
fn a_chord_symbol_without_a_root_does_not_get_one() {
    let harmony = "<harmony><root><root-step text=\"\">C</root-step></root>\
                   <kind text=\"N.C.\">none</kind></harmony>";
    let music = attributes(0, TREBLE) + harmony + &note("C4", 8, 1, "");
    let source = score(&[("P1", "Solo", measure(1, &music))]);
    let (_, up) = run(&source, Transform::Transpose(2));
    assert!(up.contains("<root-step text=\"\">D</root-step>"), "{up}");
    let (_, up) = run(&source, Transform::Transpose(1));
    assert!(
        up.contains(
            "<root-step text=\"\">D</root-step><root-alter print-object=\"no\">-1</root-alter>"
        ),
        "{up}"
    );
}

// --- Extract ---

#[test]
fn a_part_comes_out_alone_with_the_tempo_of_the_score() {
    let source = open_satb();
    let (suffix, alto) = run(&source, Transform::ExtractPart("P2".into()));
    assert_eq!(suffix, "alto");
    assert_eq!(names(&alto), ["Alto"]);
    assert_eq!(sung(&alto, "Alto"), sung(&source, "Alto"));
    assert_eq!(texts(&alto, "per-minute"), ["72"]);
    assert_eq!(texts(&alto, "work-title"), ["Hymn & more"]);
    assert!(!alto.contains("new-system"), "the full score's layout");

    let (_, soprano) = run(&source, Transform::ExtractPart("P1".into()));
    assert_eq!(texts(&soprano, "per-minute"), ["72"], "not doubled");
    let missing = apply(&source, &Transform::ExtractPart("P9".into()));
    assert!(missing.is_err());
}

#[test]
fn a_mark_inside_a_long_note_keeps_its_time() {
    let mark = "<direction><direction-type><rehearsal>B</rehearsal></direction-type></direction>";
    let top = attributes(0, TREBLE) + &note("C5", 4, 1, "") + mark + &note("C5", 4, 1, "");
    let low = attributes(0, BASS).replace("<divisions>2", "<divisions>4") + &note("C3", 16, 1, "");
    let source = score(&[
        ("P1", "Flute", measure(1, &top)),
        ("P2", "Cello", measure(1, &low)),
    ]);
    let (_, cello) = run(&source, Transform::ExtractPart("P2".into()));
    assert_eq!(texts(&cello, "rehearsal"), ["B"]);
    assert_eq!(texts(&cello, "offset"), ["8"], "in the cello's divisions");
}

#[test]
fn an_extracted_piano_keeps_both_staves() {
    let mut parts = piano();
    let solo = "<part id=\"P0\"><measure number=\"1\"><note><rest/><duration>4</duration></note></measure></part>";
    parts = parts
        .replacen("<part id", &format!("{solo}<part id"), 1)
        .replacen("<score-part id", "<part-group number=\"1\" type=\"start\"/><score-part id=\"P0\"><part-name>Solo</part-name></score-part><part-group number=\"1\" type=\"stop\"/><score-part id", 1);
    let (suffix, piano_part) = run(&parts, Transform::ExtractPart("P1".into()));
    assert_eq!(suffix, "piano");
    assert_eq!(names(&piano_part), ["Piano"]);
    assert!(!piano_part.contains("part-group"));
    assert_eq!(sung(&piano_part, "Piano"), sung(&piano(), "Piano"));
}

// --- SATB ---

const VOICES: [&str; 4] = ["Soprano", "Alto", "Tenor", "Bass"];

#[test]
fn imploding_and_exploding_restores_every_voice_word_and_tie() {
    let source = open_satb();
    let (suffix, closed) = run(&source, Transform::Implode);
    assert_eq!(suffix, "closed");
    assert_eq!(names(&closed), ["Soprano / Alto", "Tenor / Bass"]);
    assert_eq!(
        texts(&closed, "voice").iter().filter(|v| *v == "2").count(),
        10
    );
    assert_eq!(texts(&closed, "sign"), ["G", "F"]);
    assert_eq!(texts(&closed, "per-minute"), ["72"]);
    // The words the women share are printed once, the men's differ.
    assert_eq!(
        texts(&closed, "text"),
        ["Lo,", "how", "Lo,", "a", "Lo,", "rose"]
    );

    let (suffix, open) = run(&closed, Transform::Explode);
    assert_eq!(suffix, "open");
    assert_eq!(names(&open), VOICES);
    for part in VOICES {
        assert_eq!(sung(&open, part), sung(&source, part), "{part}");
    }
    assert_eq!(texts(&open, "per-minute"), ["72"]);
    assert_eq!(texts(&open, "bar-style").len(), 4);
    assert_eq!(texts(&open, "clef-octave-change"), ["-1"], "the tenor's");
}

/// Programs repeat a tempo on every part it may be printed over.
#[test]
fn a_tempo_written_on_both_parts_is_kept_once() {
    let source = open_satb();
    let start = source.find("<direction ").unwrap();
    let end = source.find("</direction>").unwrap() + "</direction>".len();
    let mark = &source[start..end];
    let first = mark.replacen("<direction ", "<direction system=\"only-top\" ", 1);
    let second = mark.replacen("<direction ", "<direction system=\"also-top\" ", 1);
    let alto = source.find("<part id=\"P2\"").unwrap();
    let place = alto + source[alto..].find("<note").unwrap();
    let source = source[..place].to_owned() + &second + &source[place..];
    let source = source.replacen(mark, &first, 1);
    let (_, closed) = run(&source, Transform::Implode);
    assert_eq!(texts(&closed, "per-minute"), ["72"]);
    let (_, part) = run(&source, Transform::ExtractPart("P2".into()));
    assert_eq!(texts(&part, "per-minute"), ["72"]);
}

#[test]
fn one_part_with_two_staves_explodes() {
    let (_, open) = run(&closed_one_part(), Transform::Explode);
    assert_eq!(names(&open), VOICES);
    let expected = [["G4", "A4"], ["E4", "F4"], ["C4", "C4"], ["C3", "F3"]];
    for (part, notes) in VOICES.iter().zip(expected) {
        assert_eq!(pitches(&open, part), notes, "{part}");
    }
    let words: Vec<_> = sung(&open, "Alto").into_iter().map(|s| s.words).collect();
    assert_eq!(words, ["A", "men"], "shared by the staff");
    assert!(!open.contains("<staves>") && !open.contains("<staff>"));
}

#[test]
fn chords_split_and_single_notes_are_sung_by_both() {
    let chord = |top: &str, low: &str, words: &str| {
        note(
            low,
            4,
            1,
            &format!("<accidental>natural</accidental>{}", lyric(words)),
        ) + &note_on(top, 4, 1, "<chord/>", "")
    };
    let women = attributes(0, TREBLE) + &chord("G4", "E4", "A") + &note("C5", 4, 1, &lyric("men"));
    let men = attributes(0, BASS) + &chord("C4", "C3", "A") + &note("F3", 4, 1, "");
    let source = score(&[
        ("P1", "Women", measure(1, &women)),
        ("P2", "Men", measure(1, &men)),
    ]);
    let (_, open) = run(&source, Transform::Explode);
    assert_eq!(pitches(&open, "Soprano"), ["G4", "C5"]);
    assert_eq!(pitches(&open, "Alto"), ["E4", "C5"]);
    assert_eq!(pitches(&open, "Tenor"), ["C4", "F3"]);
    assert_eq!(pitches(&open, "Bass"), ["C3", "F3"]);
    for part in ["Soprano", "Alto"] {
        let words: Vec<_> = sung(&open, part).into_iter().map(|s| s.words).collect();
        assert_eq!(words, ["A", "men"], "{part}");
    }
    assert!(!open.contains("<chord/>"));
}

#[test]
fn a_rest_in_one_voice_is_not_filled_with_the_other() {
    let women = attributes(0, TREBLE) + &note("G4", 8, 1, "") + BACKUP + &note("R", 8, 2, "") + "";
    let more = note("G4", 8, 1, "") + BACKUP + &note("E4", 8, 2, "");
    let women = measure(1, &women) + &measure(2, &more);
    let men = measure(
        1,
        &(attributes(0, BASS) + &note("C4", 8, 1, "") + BACKUP + &note("C3", 8, 2, "")),
    ) + &measure(2, &(note("C4", 8, 1, "") + BACKUP + &note("C3", 8, 2, "")));
    let (_, open) = run(
        &score(&[("P1", "", women), ("P2", "", men)]),
        Transform::Explode,
    );
    assert_eq!(pitches(&open, "Alto"), ["R", "E4"]);
}

#[test]
fn an_accompaniment_stays_where_it_is() {
    let choir = open_satb();
    let accompaniment = piano();
    let part = &accompaniment
        [accompaniment.find("<part id").unwrap()..accompaniment.find("</score-partwise>").unwrap()];
    let part = part.replace("P1", "P5").replace("</part>", "<measure number=\"2\"><note><rest/><duration>8</duration><voice>1</voice></note></measure></part>");
    let source = choir
        .replace(
            "</part-list>",
            "<score-part id=\"P5\"><part-name>Piano</part-name></score-part></part-list>",
        )
        .replace("</score-partwise>", &format!("{part}</score-partwise>"));
    let (_, closed) = run(&source, Transform::Implode);
    assert_eq!(names(&closed), ["Soprano / Alto", "Tenor / Bass", "Piano"]);
    assert!(closed.contains(part.trim_end()), "byte for byte");
    let (_, open) = run(&closed, Transform::Explode);
    assert_eq!(names(&open), ["Soprano", "Alto", "Tenor", "Bass", "Piano"]);
    assert_eq!(sung(&open, "Tenor"), sung(&source, "Tenor"));
    assert_eq!(sung(&open, "Piano"), sung(&source, "Piano"));
}

#[test]
fn divided_voices_survive_both_ways() {
    let divided = note("F4", 8, 1, "") + BACKUP + &note("D4", 8, 2, "");
    let line = |clef: &str, name: &str| attributes(0, clef) + &note(name, 8, 1, "");
    let source = score(&[
        ("P1", "S.", measure(1, &line(TREBLE, "A4"))),
        ("P2", "A.", measure(1, &(attributes(0, TREBLE) + &divided))),
        ("P3", "T.", measure(1, &line(BASS, "A3"))),
        ("P4", "B.", measure(1, &line(BASS, "D3"))),
    ]);
    let (_, closed) = run(&source, Transform::Implode);
    assert_eq!(pitches(&closed, "S. / A."), ["A4", "F4", "D4"]);
    let (_, open) = run(&closed, Transform::Explode);
    assert_eq!(pitches(&open, "Alto"), ["F4", "D4"]);
    assert_eq!(pitches(&open, "Soprano"), ["A4"]);
}

#[test]
fn parts_in_other_divisions_line_up() {
    let source = open_satb();
    let at = source.find("<part id=\"P2\"").unwrap();
    let end = at + source[at..].find("</part>").unwrap();
    let mut alto = source[at..end].replace("<divisions>2<", "<divisions>6<");
    for (from, to) in [("6", "18"), ("4", "12"), ("2", "6")] {
        alto = alto.replace(&format!("<duration>{from}<"), &format!("<duration>#{to}<"));
    }
    let finer = source[..at].to_owned() + &alto.replace('#', "") + &source[end..];
    let (_, closed) = run(&finer, Transform::Implode);
    let (_, open) = run(&closed, Transform::Explode);
    assert_eq!(sung(&open, "Alto"), sung(&source, "Alto"));
}

#[test]
fn slurs_of_both_voices_keep_their_own_numbers() {
    let slur = |kind: &str| format!("<notations><slur type=\"{kind}\" number=\"1\"/></notations>");
    let line = |clef: &str, name: &str| {
        measure(
            1,
            &(attributes(0, clef)
                + &note(name, 4, 1, &slur("start"))
                + &note(name, 4, 1, &slur("stop"))),
        )
    };
    let source = score(&[
        ("P1", "Soprano", line(TREBLE, "A4")),
        ("P2", "Alto", line(TREBLE, "F4")),
        ("P3", "Tenor", line(BASS, "A3")),
        ("P4", "Bass", line(BASS, "D3")),
    ]);
    let (_, closed) = run(&source, Transform::Implode);
    let doc = parse(&closed).unwrap();
    let numbers: Vec<_> = doc
        .descendants()
        .filter(|n| n.has_tag_name("slur"))
        .filter_map(|n| n.attribute("number"))
        .collect();
    assert_eq!(numbers, ["1", "1", "4", "4", "1", "1", "4", "4"]);
}

/// The notes of a part with the accidental printed on each.
fn signs(xml: &str, name: &str) -> Vec<String> {
    let doc = parse(xml).unwrap();
    let entry = doc
        .descendants()
        .filter(|n| n.has_tag_name("score-part"))
        .find(|n| child(*n, "part-name").and_then(text_of).as_deref() == Some(name));
    let id = entry.unwrap().attribute("id");
    let part = elements(doc.root_element(), "part").find(|p| p.attribute("id") == id);
    elements(part.unwrap(), "measure")
        .flat_map(|m| elements(m, "note"))
        .filter(|n| child(*n, "pitch").is_some())
        .map(|n| {
            let sign = child(n, "accidental").and_then(text_of);
            format!("{} {}", pitch_name(n), sign.unwrap_or_default())
        })
        .map(|s| s.trim_end().to_owned())
        .collect()
}

const SHARP: &str = "<accidental>sharp</accidental>";

fn men() -> String {
    attributes(0, BASS) + &note("C4", 8, 1, "") + BACKUP + &note("C3", 8, 2, "")
}

#[test]
fn exploded_voices_print_the_accidentals_they_shared() {
    // The alto's sharp comes first and also counts for the soprano; the
    // alto's natural only answers the soprano's sharp.
    let women = attributes(0, TREBLE)
        + &note("A4", 2, 1, "")
        + &note("F#4", 2, 1, "")
        + &note("G#4", 4, 1, SHARP)
        + BACKUP
        + &note("F#4", 2, 2, SHARP)
        + &note("E4", 4, 2, "")
        + &note("G4", 2, 2, "<accidental>natural</accidental>");
    let source = score(&[
        ("P1", "Women", measure(1, &women)),
        ("P2", "Men", measure(1, &men())),
    ]);
    let (_, open) = run(&source, Transform::Explode);
    assert_eq!(signs(&open, "Soprano"), ["A4", "F#4 sharp", "G#4 sharp"]);
    assert_eq!(signs(&open, "Alto"), ["F#4 sharp", "E4", "G4"]);
    let (_, closed) = run(&open, Transform::Implode);
    assert_eq!(
        signs(&closed, "Soprano / Alto"),
        ["A4", "F#4", "G#4 sharp", "F#4 sharp", "E4", "G4 natural"]
    );
}

#[test]
fn imploded_voices_cancel_each_others_accidentals() {
    let courtesy = "<accidental cautionary=\"yes\">natural</accidental>";
    let tie = |kind: &str| format!("<notations><tied type=\"{kind}\"/></notations>");
    let line = |clef: &str, notes: String| attributes(0, clef) + &notes;
    let soprano = measure(
        1,
        &line(
            TREBLE,
            note("F#4", 4, 1, SHARP) + &note("C#5", 4, 1, &format!("{SHARP}{}", tie("start"))),
        ),
    ) + &measure(
        2,
        &(note("C#5", 4, 1, &tie("stop")) + &note("C#5", 4, 1, SHARP)),
    );
    let alto = measure(
        1,
        &line(
            TREBLE,
            note("D4", 2, 1, "") + &note("F4", 2, 1, "") + &note("E4", 4, 1, courtesy),
        ),
    ) + &measure(2, &note("E4", 8, 1, ""));
    let low = |name: &str| {
        measure(1, &line(BASS, note(name, 8, 1, ""))) + &measure(2, &note(name, 8, 1, ""))
    };
    let source = score(&[
        ("P1", "Soprano", soprano),
        ("P2", "Alto", alto),
        ("P3", "Tenor", low("C4")),
        ("P4", "Bass", low("C3")),
    ]);
    let (_, closed) = run(&source, Transform::Implode);
    assert_eq!(
        signs(&closed, "Soprano / Alto"),
        [
            "F#4 sharp",
            "C#5 sharp",
            "D4",
            "F4 natural",
            "E4 natural",
            "C#5",
            "C#5 sharp",
            "E4"
        ]
    );
    let (_, open) = run(&closed, Transform::Explode);
    for part in ["Soprano", "Alto"] {
        assert_eq!(signs(&open, part), signs(&source, part), "{part}");
    }
}

#[test]
fn accidentals_follow_the_key_and_clashes_are_spelled_out() {
    // In A major, F sharp needs nothing and F natural does; both at once
    // are both marked, and so is what comes next.
    let later = "<attributes><key><fifths>0</fifths></key></attributes>";
    let line = |name: &str, last: &str| {
        measure(
            1,
            &(attributes(3, TREBLE) + &note(name, 4, 1, "") + &note(last, 4, 1, "")),
        ) + &measure(2, &(later.to_owned() + &note("F#4", 8, 1, SHARP)))
    };
    let source = score(&[
        ("P1", "Soprano", line("F#4", "A4")),
        ("P2", "Alto", line("F4", "F#4")),
        ("P3", "Tenor", line("A3", "A3")),
        ("P4", "Bass", line("A2", "A2")),
    ]);
    let (_, closed) = run(&source, Transform::Implode);
    assert_eq!(
        signs(&closed, "Soprano / Alto"),
        [
            "F#4 sharp",
            "A4",
            "F4 natural",
            "F#4 sharp",
            "F#4 sharp",
            "F#4"
        ]
    );
}

/// The verse numbers and words of a part, by measure.
fn verse_words(xml: &str, name: &str) -> Vec<String> {
    let doc = parse(xml).unwrap();
    let entry = doc
        .descendants()
        .filter(|n| n.has_tag_name("score-part"))
        .find(|n| child(*n, "part-name").and_then(text_of).as_deref() == Some(name));
    let id = entry.unwrap().attribute("id");
    let part = elements(doc.root_element(), "part").find(|p| p.attribute("id") == id);
    part.unwrap()
        .descendants()
        .filter(|n| n.has_tag_name("lyric"))
        .map(|l| {
            let text = child(l, "text").and_then(text_of).unwrap_or_default();
            format!("{}{text}", l.attribute("number").unwrap_or("?"))
        })
        .collect()
}

#[test]
fn verses_shared_and_not_survive_both_ways() {
    let verses = |words: &[(u32, &str)]| -> String {
        let one = |(n, text): &(u32, &str)| {
            lyric(text).replace("number=\"1\"", &format!("number=\"{n}\""))
        };
        words.iter().map(one).collect()
    };
    let line = |clef: &str, name: &str, second: &[(u32, &str)]| {
        measure(
            1,
            &(attributes(0, clef) + &note(name, 8, 1, &verses(&[(1, "one"), (2, "two")]))),
        ) + &measure(2, &note(name, 8, 1, &verses(second)))
    };
    // The alto's own words are for both verses, the bass's for the second.
    let source = score(&[
        ("P1", "Soprano", line(TREBLE, "A4", &[(1, "la"), (2, "lo")])),
        ("P2", "Alto", line(TREBLE, "F4", &[(1, "oo"), (2, "ah")])),
        ("P3", "Tenor", line(BASS, "A3", &[(1, "la"), (2, "lo")])),
        ("P4", "Bass", line(BASS, "F3", &[(2, "hm")])),
    ]);
    let (_, closed) = run(&source, Transform::Implode);
    assert_eq!(
        verse_words(&closed, "Soprano / Alto"),
        ["1one", "2two", "1la", "2lo", "3oo", "4ah"]
    );
    let (_, open) = run(&closed, Transform::Explode);
    for part in VOICES {
        assert_eq!(
            verse_words(&open, part),
            verse_words(&source, part),
            "{part}"
        );
    }
}

#[test]
fn an_absurd_verse_number_does_not_overflow() {
    let absurd = lyric("A").replace("\"1\"", &format!("\"{}\"", i64::MIN));
    let women = attributes(0, TREBLE) + &note("E4", 8, 1, "") + BACKUP + &note("C4", 8, 2, &absurd);
    let source = score(&[
        ("P1", "Women", measure(1, &women)),
        ("P2", "Men", measure(1, &men())),
    ]);
    let (_, open) = run(&source, Transform::Explode);
    assert_eq!(names(&open), VOICES);
}

#[test]
fn an_absurd_alteration_does_not_overflow() {
    // Chords are split by height, which reads the alteration.
    let women = attributes(0, TREBLE)
        + &note("E4", 8, 1, "")
        + &note_on("G#4", 8, 1, "<chord/>", "").replace("<alter>1<", "<alter>1e30<");
    let source = score(&[
        ("P1", "Women", measure(1, &women)),
        ("P2", "Men", measure(1, &men())),
    ]);
    let (_, open) = run(&source, Transform::Explode);
    assert_eq!(names(&open), VOICES);
}

#[test]
fn copies_never_repeat_an_id() {
    let source = closed_one_part().replacen("<note>", "<note id=\"n1\">", 1);
    let (_, open) = run(&source, Transform::Explode);
    let doc = Document::parse_with_options(
        &open,
        roxmltree::ParsingOptions {
            allow_dtd: true,
            ..Default::default()
        },
    )
    .unwrap();
    let mut ids: Vec<_> = doc
        .descendants()
        .filter(|n| !n.has_tag_name("midi-instrument"))
        .filter(|n| !n.has_tag_name("part"))
        .filter_map(|n| n.attribute("id"))
        .collect();
    let count = ids.len();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), count);
}

#[test]
fn scores_of_another_shape_are_refused_with_the_reason() {
    let solo = score(&[(
        "P1",
        "Solo",
        measure(1, &(attributes(0, TREBLE) + &note("C4", 8, 1, ""))),
    )]);
    assert!(
        apply(&solo, &Transform::Explode)
            .unwrap_err()
            .contains("two staves")
    );
    assert!(
        apply(&solo, &Transform::Implode)
            .unwrap_err()
            .contains("four")
    );
    assert!(apply(&open_satb(), &Transform::Explode).is_err());
    let keys = open_satb().replacen("<fifths>-1</fifths>", "<fifths>2</fifths>", 1);
    let error = apply(&keys, &Transform::Implode).unwrap_err();
    assert!(error.contains("key"), "{error}");
}

// --- All of them ---

fn all() -> [Transform; 4] {
    [
        Transform::Transpose(2),
        Transform::ExtractPart("P1".into()),
        Transform::Explode,
        Transform::Implode,
    ]
}

/// Reading leaves broken measures blank; a copy made that way would lose
/// music without a word.
#[test]
fn damaged_scores_and_entities_are_refused() {
    let broken = open_satb().replacen("</note>", "", 1);
    let entities = open_satb().replacen(
        "\"http://www.musicxml.org/dtds/partwise.dtd\">",
        "\"x\" [<!ENTITY a \"b\">]>",
        1,
    );
    for transform in all() {
        let error = apply(&broken, &transform).unwrap_err();
        assert!(error.contains("ine "), "{error}");
        assert!(apply(&entities, &transform).unwrap_err().contains("ENTITY"));
        assert!(apply("<project/>", &transform).is_err());
        assert!(apply("", &transform).is_err());
    }
}

#[test]
fn timewise_scores_transform_too() {
    let cell = |id: &str, n: &str| {
        format!(
            "<part id=\"{id}\">{}{}</part>",
            attributes(0, TREBLE),
            note(n, 8, 1, "")
        )
    };
    let parts: String = [("P1", "C5"), ("P2", "G4"), ("P3", "E4"), ("P4", "C3")]
        .iter()
        .map(|(id, n)| cell(id, n))
        .collect();
    let list: String = ["P1", "P2", "P3", "P4"]
        .iter()
        .map(|id| format!("<score-part id=\"{id}\"><part-name>{id}</part-name></score-part>"))
        .collect();
    let source = format!(
        "<score-timewise><part-list>{list}</part-list><measure number=\"1\">{parts}</measure></score-timewise>"
    );
    let (_, up) = run(&source, Transform::Transpose(2));
    assert_eq!(pitches(&up, "P3"), ["F#4"]);
    let (_, closed) = run(&source, Transform::Implode);
    assert_eq!(names(&closed), ["P1 / P2", "P3 / P4"]);
}

#[test]
fn jobs_write_numbered_siblings_of_the_file_or_its_draft() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("hymn.xml");
    std::fs::write(&source, open_satb()).unwrap();
    std::fs::write(dir.path().join("hymn-G.musicxml"), "mine").unwrap();
    let run = |transform, draft: Option<String>| {
        let mut queue = JobQueue::default();
        queue.enqueue(transform_job(source.clone(), transform, draft), 0);
        for started in queue.start_ready(0) {
            started.run();
        }
    };
    run(Transform::Transpose(2), None);
    run(
        Transform::ExtractPart("P4".into()),
        Some(open_satb().replace("Hymn", "Draft")),
    );
    run(Transform::Implode, None);
    run(Transform::Explode, None);
    let mut found: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    found.sort();
    assert_eq!(
        found,
        [
            "hymn-G-1.musicxml",
            "hymn-G.musicxml",
            "hymn-bass.musicxml",
            "hymn-closed.musicxml",
            "hymn.xml"
        ]
    );
    let read = |name: &str| source_of(&dir.path().join(name)).unwrap();
    assert_eq!(read("hymn-G.musicxml"), "mine");
    assert!(read("hymn-bass.musicxml").contains("Draft"));
    assert_eq!(read("hymn.xml"), open_satb());
}
