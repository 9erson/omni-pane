use std::borrow::Cow;
use std::io::Write;
use std::path::PathBuf;

use super::*;
use crate::viewer::{FileRoute, ViewerKind, file_route};

const HEADER: &str = r#"<work><work-title>Evening Hymn</work-title></work>
<movement-title>Chorale</movement-title>
<identification><creator type="composer">A. Composer</creator>
<creator type="lyricist">B. Poet</creator><rights>Public domain</rights>
<encoding><software>Test Suite</software><encoding-date>2026-01-02</encoding-date></encoding></identification>
<defaults><scaling><millimeters>7</millimeters><tenths>40</tenths></scaling>
<page-layout><page-height>1600</page-height><page-width>1200</page-width></page-layout></defaults>
<part-list><score-part id="P1"><part-name>Soprano</part-name><part-abbreviation>S.</part-abbreviation></score-part>
<score-part id="P2"><part-name>Piano</part-name></score-part></part-list>"#;

fn note(step: &str, duration: u32) -> String {
    format!(
        "<note><pitch><step>{step}</step><octave>4</octave></pitch><duration>{duration}</duration></note>"
    )
}

/// The music of three measures for two parts: `[part][measure]`.
fn music() -> [[String; 3]; 2] {
    let voice = |first: &str| {
        [
            format!(
                "<attributes><divisions>2</divisions><key><fifths>-3</fifths><mode>minor</mode></key>\
                 <time><beats>3</beats><beat-type>4</beat-type></time>{first}</attributes>\
                 <direction><direction-type><words>Andante</words></direction-type>\
                 <direction-type><metronome><beat-unit>quarter</beat-unit><per-minute>72</per-minute></metronome></direction-type></direction>\n{}",
                note("C", 6)
            ),
            format!(
                "<direction><direction-type><rehearsal>A</rehearsal></direction-type></direction>\n{}{}",
                note("D", 2),
                note("E", 4)
            ),
            format!(
                "<attributes><key><fifths>1</fifths></key><time><beats>4</beats><beat-type>4</beat-type></time></attributes>\n{}",
                note("G", 8)
            ),
        ]
    };
    [voice(""), voice("<staves>2</staves>")]
}

fn partwise() -> String {
    let parts: String = music()
        .iter()
        .zip(["P1", "P2"])
        .map(|(cells, id)| {
            let measures: String = cells
                .iter()
                .enumerate()
                .map(|(i, cell)| format!("<measure number=\"{}\">{cell}</measure>\n", i + 1))
                .collect();
            format!("<part id=\"{id}\">\n{measures}</part>\n")
        })
        .collect();
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE score-partwise PUBLIC \"-//Recordare//DTD MusicXML 4.0 Partwise//EN\" \"http://www.musicxml.org/dtds/partwise.dtd\">\n<score-partwise version=\"4.0\">\n{HEADER}\n{parts}</score-partwise>\n"
    )
}

fn timewise() -> String {
    let [soprano, piano] = music();
    let measures: String = (0..3)
        .map(|i| {
            format!(
                "<measure number=\"{}\"><part id=\"P1\">{}</part>\n<part id=\"P2\">{}</part></measure>\n",
                i + 1,
                soprano[i],
                piano[i]
            )
        })
        .collect();
    format!(
        "<?xml version=\"1.0\"?>\n<score-timewise version=\"4.0\">\n{HEADER}\n{measures}</score-timewise>\n"
    )
}

fn messages(score: &Score) -> Vec<&str> {
    score
        .diagnostics
        .iter()
        .map(|d| d.message.as_str())
        .collect()
}

fn write(dir: &tempfile::TempDir, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.path().join(name);
    std::fs::write(&path, bytes).unwrap();
    path
}

fn package(members: &[(&str, &str)]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default();
    for (name, text) in members {
        zip.start_file(*name, options).unwrap();
        zip.write_all(text.as_bytes()).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

fn container(path: &str) -> String {
    format!(
        "<?xml version=\"1.0\"?><container><rootfiles>\
         <rootfile full-path=\"cover.pdf\" media-type=\"application/pdf\"/>\
         <rootfile full-path=\"{path}\" media-type=\"application/vnd.recordare.musicxml+xml\"/>\
         </rootfiles></container>"
    )
}

// --- Routing ---

#[test]
fn scores_route_to_the_score_viewer() {
    let dir = tempfile::tempdir().unwrap();
    let mxl = package(&[
        ("META-INF/container.xml", &container("music/score.xml")),
        ("music/score.xml", &partwise()),
    ]);
    let bare = package(&[("score.musicxml", &timewise())]);
    let comments = format!("<!-- {} -->{}", "x".repeat(20_000), partwise());
    for (name, bytes) in [
        ("a.musicxml", partwise().into_bytes()),
        ("a.MusicXML", timewise().into_bytes()),
        ("a.xml", partwise().into_bytes()),
        ("b.xml", timewise().into_bytes()),
        ("far.xml", comments.into_bytes()),
        ("a.mxl", mxl),
        ("no-container.mxl", bare),
        ("plain.mxl", partwise().into_bytes()),
        ("damaged.musicxml", b"<score-partwise><part".to_vec()),
        ("garbage.musicxml", b"not a score at all".to_vec()),
    ] {
        let path = write(&dir, name, &bytes);
        assert_eq!(
            file_route(&path),
            FileRoute::Viewer(ViewerKind::Score),
            "{name}"
        );
    }
}

#[test]
fn everything_else_keeps_its_route() {
    let dir = tempfile::tempdir().unwrap();
    let other = package(&[("readme.txt", "hello"), ("data.xml", "<data/>")]);
    for (name, bytes, route) in [
        ("pom.xml", b"<project/>".to_vec(), FileRoute::Editor),
        (
            "talk.xml",
            b"<doc><score-partwise/></doc>".to_vec(),
            FileRoute::Editor,
        ),
        ("broken.xml", b"<score".to_vec(), FileRoute::Editor),
        ("empty.xml", Vec::new(), FileRoute::Editor),
        ("new.musicxml", b"\n".to_vec(), FileRoute::Editor),
        ("notes.txt", partwise().into_bytes(), FileRoute::Editor),
        ("other.mxl", other.clone(), FileRoute::Paged),
        ("other.zip", other, FileRoute::Paged),
    ] {
        let path = write(&dir, name, &bytes);
        assert_eq!(file_route(&path), route, "{name}");
    }
    assert_eq!(detect(dir.path()), None);
    assert_eq!(detect(&dir.path().join("missing.musicxml")), None);
}

// --- Files ---

#[test]
fn packed_and_plain_files_give_the_same_text() {
    let dir = tempfile::tempdir().unwrap();
    let packed = package(&[
        ("other.xml", "<data/>"),
        ("META-INF/container.xml", &container("music/score.xml")),
        ("music/score.xml", &partwise()),
    ]);
    // A container that points nowhere falls back to the shallowest score.
    let dangling = package(&[
        ("deep/er/z.xml", "<data/>"),
        ("META-INF/container.xml", &container("gone.xml")),
        ("score.xml", &partwise()),
    ]);
    for (name, bytes) in [
        ("a.musicxml", partwise().into_bytes()),
        ("a.mxl", packed),
        ("b.mxl", dangling),
    ] {
        assert_eq!(source_of(&write(&dir, name, &bytes)).unwrap(), partwise());
    }
    assert!(source_of(&write(&dir, "e.mxl", &package(&[("a.txt", "x")]))).is_err());
    assert!(source_of(&write(&dir, "t.mxl", b"PK\x03\x04truncated")).is_err());
}

#[test]
fn other_encodings_become_utf_8() {
    let dir = tempfile::tempdir().unwrap();
    let text = partwise().replace("Evening Hymn", "Été");
    let declared = |name: &str| text.replace("UTF-8", name);
    let utf16: Vec<u8> = std::iter::once(0xFEFF)
        .chain(declared("UTF-16").encode_utf16())
        .flat_map(u16::to_le_bytes)
        .collect();
    let latin: Vec<u8> = declared("ISO-8859-1").chars().map(|c| c as u8).collect();
    for (name, bytes) in [("u.musicxml", utf16), ("l.musicxml", latin)] {
        let path = write(&dir, name, &bytes);
        assert_eq!(detect(&path), Some(ScoreFormat::MusicXml), "{name}");
        let source = source_of(&path).unwrap();
        assert!(source.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>"));
        assert_eq!(read(&source).score.metadata.title.as_deref(), Some("Été"));
    }
}

/// A draft is recognized as the file it is saved to would be.
#[test]
fn drafts_are_recognized_like_files() {
    let dir = tempfile::tempdir().unwrap();
    let long = format!("<!--{}-->{}", "é".repeat(40_000), partwise());
    for (name, text, expected) in [
        ("a.musicxml", partwise(), true),
        ("a.XML", format!("\u{feff}{}", timewise()), true),
        ("typing.musicxml", "<score-par".into(), true),
        ("typing.xml", "<score-par".into(), false),
        ("blank.musicxml", " \n".into(), false),
        ("pom.xml", "<project/>".into(), false),
        ("long.xml", long, false),
        ("notes.txt", partwise(), false),
    ] {
        let path = write(&dir, name, text.as_bytes());
        assert_eq!(is_source(&path, &text), expected, "{name}");
        assert_eq!(detect(&path).is_some(), expected, "{name}");
    }
    // A package name never holds text to edit, whatever is inside.
    let path = write(&dir, "plain.mxl", partwise().as_bytes());
    assert!(!has_source_name(&path) && !is_source(&path, &partwise()));
}

#[test]
fn extraction_writes_a_numbered_sibling_and_leaves_the_package() {
    let dir = tempfile::tempdir().unwrap();
    let bytes = package(&[
        ("META-INF/container.xml", &container("score.xml")),
        ("score.xml", &partwise()),
    ]);
    let path = write(&dir, "hymn.mxl", &bytes);
    write(&dir, "hymn.musicxml", b"mine");
    let (written, error) = crate::pdf_extract::tests::execute(extract_job(path.clone()), false);
    assert_eq!(error, None);
    assert_eq!(written, [dir.path().join("hymn-1.musicxml")]);
    assert_eq!(std::fs::read_to_string(&written[0]).unwrap(), partwise());
    let taken = dir.path().join("hymn.musicxml");
    assert_eq!(std::fs::read(taken).unwrap(), b"mine");
    assert_eq!(std::fs::read(&path).unwrap(), bytes);

    let broken = write(&dir, "bad.mxl", b"PK\x03\x04truncated");
    let (written, error) = crate::pdf_extract::tests::execute(extract_job(broken), false);
    assert!(written.is_empty() && error.is_some());
    let files = std::fs::read_dir(dir.path()).unwrap().count();
    assert_eq!(files, 4, "nothing half-written");
}

// --- Reading ---

#[test]
fn partwise_and_timewise_read_the_same() {
    let (by_part, by_time) = (partwise(), timewise());
    let mut expected = read(&by_part).score;
    let mut timewise = read(&by_time).score;
    for score in [&mut expected, &mut timewise] {
        assert_eq!(messages(score), [] as [&str; 0]);
        score.measures.iter_mut().for_each(|m| m.line = 0);
    }
    assert_eq!(expected, timewise);

    let score = expected;
    assert_eq!(score.metadata.title.as_deref(), Some("Evening Hymn"));
    assert_eq!(score.metadata.movement.as_deref(), Some("Chorale"));
    assert_eq!(score.metadata.composer(), Some("A. Composer"));
    assert_eq!(score.metadata.creator("lyricist"), Some("B. Poet"));
    assert_eq!(score.metadata.rights.as_deref(), Some("Public domain"));
    assert_eq!(score.metadata.software.as_deref(), Some("Test Suite"));
    assert_eq!(score.metadata.version.as_deref(), Some("4.0"));
    assert_eq!(score.page.size_mm, Some((210., 280.)));
    assert_eq!(score.page.staff_mm, Some(7.));
    let parts: Vec<_> = score
        .parts
        .iter()
        .map(|p| (p.id.as_str(), p.name.as_str(), p.staves))
        .collect();
    assert_eq!(parts, [("P1", "Soprano", 1), ("P2", "Piano", 2)]);
    assert_eq!(score.parts[0].abbreviation.as_deref(), Some("S."));
    let measures: Vec<_> = score
        .measures
        .iter()
        .map(|m| {
            (
                m.number.as_str(),
                m.key.unwrap().name(),
                m.time.as_deref().unwrap(),
                m.tempo.as_ref().unwrap().label(),
                m.rehearsal.as_deref(),
            )
        })
        .collect();
    let andante = || "Andante ♩ = 72".to_owned();
    assert_eq!(
        measures,
        [
            ("1", "C minor".into(), "3/4", andante(), None),
            ("2", "C minor".into(), "3/4", andante(), Some("A")),
            ("3", "G major".into(), "4/4", andante(), None),
        ]
    );
    let outline: Vec<_> = score
        .outline
        .iter()
        .map(|e| (e.kind, e.label.as_str(), e.measure))
        .collect();
    assert_eq!(
        outline,
        [
            (OutlineKind::Movement, "Chorale", 0),
            (OutlineKind::Section, "Andante", 0),
            (OutlineKind::Rehearsal, "A", 1),
        ]
    );
}

#[test]
fn measures_know_their_source_line() {
    let source = partwise();
    for measure in read(&source).score.measures {
        let line = source.lines().nth(measure.line - 1).unwrap();
        let tag = format!("<measure number=\"{}\"", measure.number);
        assert!(line.starts_with(&tag), "{line}");
    }
}

/// The engraver reads partwise only, so timewise music is handed over as the
/// partwise equivalent; a partwise source is handed over untouched.
#[test]
fn the_engraver_gets_partwise_music() {
    let source = partwise();
    assert!(matches!(
        read(&source).engravable,
        Some(Cow::Borrowed(text)) if text == source
    ));
    let source = timewise();
    let converted = read(&source).engravable.unwrap().into_owned();
    let reread = read(&converted);
    assert!(matches!(reread.engravable, Some(Cow::Borrowed(_))));
    assert_eq!(messages(&reread.score), [] as [&str; 0]);
    assert_eq!(reread.score.parts, read(&source).score.parts);
    assert_eq!(converted.matches("<measure number=").count(), 6);
    assert_eq!(
        converted.matches("<note>").count(),
        source.matches("<note>").count()
    );
}

#[test]
fn a_part_missing_from_a_timewise_measure_stays_aligned() {
    let [_, piano] = music();
    let source = timewise().replace(&format!("<part id=\"P2\">{}</part>", piano[1]), "");
    let converted = read(&source).engravable.unwrap().into_owned();
    assert_eq!(
        converted
            .matches("<measure number=\"2\"></measure>")
            .count(),
        1
    );
    assert_eq!(converted.matches("<measure number=\"3\">").count(), 2);
}

#[test]
fn the_shown_key_is_a_concert_part_key() {
    let source = partwise().replacen(
        "<fifths>-3</fifths><mode>minor</mode></key>",
        "<fifths>-1</fifths><mode>minor</mode></key><transpose><chromatic>-2</chromatic></transpose>",
        1,
    );
    assert_eq!(read(&source).score.measures[0].key.unwrap().fifths, -3);
}

#[test]
fn restarted_numbering_starts_a_movement() {
    let movements = |numbers: [&str; 3]| -> Vec<(String, usize)> {
        let mut source = partwise().replace("<movement-title>Chorale</movement-title>", "");
        for (at, number) in numbers.iter().enumerate() {
            let tag = format!("<measure number=\"{}\">", at + 1);
            source = source.replace(&tag, &format!("<measure number='{number}'>"));
        }
        let outline = read(&source).score.outline.into_iter();
        outline
            .filter(|e| e.kind == OutlineKind::Movement)
            .map(|e| (e.label, e.measure))
            .collect()
    };
    let two = |at| vec![("Movement 1".to_owned(), 0), ("Movement 2".to_owned(), at)];
    assert_eq!(movements(["1", "2", "1"]), two(2));
    // The second movement opens with a pickup.
    assert_eq!(movements(["8", "0", "1"]), two(1));
    // One movement: a pickup, a split measure, an unnumbered measure.
    for numbers in [["0", "1", "2"], ["1", "1", "2"], ["1", "X1", "2"]] {
        assert_eq!(movements(numbers), [], "{numbers:?}");
    }
}

#[test]
fn keys_are_named() {
    let name = |fifths, minor| Key { fifths, minor }.name();
    assert_eq!(name(0, false), "C major");
    assert_eq!(name(0, true), "A minor");
    assert_eq!(name(-7, false), "C♭ major");
    assert_eq!(name(7, true), "A♯ minor");
    assert_eq!(name(-1, true), "D minor");
    assert_eq!(name(12, false), "12 fifths, major");
}

#[test]
fn tempo_marks_read_as_quarter_notes() {
    let marked = |beat: &str, rate: &str| {
        let source = partwise().replace(
            "<beat-unit>quarter</beat-unit><per-minute>72</per-minute>",
            &format!("{beat}<per-minute>{rate}</per-minute>"),
        );
        let tempo = read(&source).score.measures[0].tempo.clone();
        tempo.and_then(|t| t.quarters)
    };
    let dotted = "<beat-unit>quarter</beat-unit><beat-unit-dot/>";
    assert_eq!(marked(dotted, "60"), Some(90.));
    assert_eq!(
        marked("<beat-unit>half</beat-unit>", "ca. 60-66"),
        Some(120.)
    );
    assert_eq!(marked("<beat-unit>quarter</beat-unit>", "fast"), None);
}

// --- Problems ---

#[test]
fn a_broken_measure_is_reported_and_the_rest_still_reads() {
    // The soprano's second measure closes the wrong tag.
    let source = partwise().replacen("<step>D</step>", "<step>D</stem>", 1);
    let line = source.lines().position(|l| l.contains("</stem>")).unwrap() + 1;
    let reading = read(&source);
    let score = reading.score;
    let [problem] = &score.diagnostics[..] else {
        panic!("{:?}", score.diagnostics);
    };
    assert_eq!(
        (problem.line, problem.measure.as_deref(), problem.index),
        (line, Some("2"), Some(1))
    );
    assert!(
        problem.message.starts_with("Broken XML: "),
        "{}",
        problem.message
    );
    assert_eq!(score.measures.len(), 3);
    assert_eq!(score.parts.len(), 2);
    assert_eq!(score.measures[2].key.unwrap().name(), "G major");
    // Only that measure is blank, and lines keep their numbers.
    let text = reading.engravable.unwrap();
    assert_eq!(text.lines().count(), source.lines().count());
    assert_eq!(
        text.matches("<note>").count(),
        source.matches("<note>").count() - 2
    );
}

#[test]
fn a_truncated_file_reads_up_to_the_break() {
    for whole in [partwise(), timewise()] {
        let cut = whole.rfind("<measure number=\"3\"").unwrap() + 40;
        let reading = read(&whole[..cut]);
        assert_eq!(reading.score.metadata.composer(), Some("A. Composer"));
        assert!(reading.score.measures.len() >= 2);
        let broken = |d: &&Diagnostic| d.message.starts_with("Broken XML");
        let problem = reading.score.diagnostics.iter().find(broken).unwrap();
        assert_eq!(problem.line, whole[..cut].lines().count());
        assert!(reading.engravable.is_some());
    }
}

/// Every prefix of a score, and every score with one line missing, reads
/// without panicking and says what is wrong when XML broke.
#[test]
fn damaged_text_never_panics() {
    for whole in [partwise(), timewise()] {
        for cut in (0..whole.len()).step_by(7) {
            if let Some(text) = whole.get(..cut) {
                assert!(!read(text).score.diagnostics.is_empty(), "{cut}");
            }
        }
        let lines: Vec<_> = whole.lines().collect();
        for skip in 0..lines.len() {
            let kept = [&lines[..skip], &lines[skip + 1..]].concat().join("\n");
            let reading = read(&kept);
            if let Some(text) = reading.engravable {
                assert!(read(&text).engravable.is_some(), "line {skip}");
            }
        }
    }
    for text in [
        "",
        "<",
        "<html/>",
        "\0",
        "<score-partwise/>",
        "<score-timewise><measure/></score-timewise>",
    ] {
        assert!(!read(text).score.diagnostics.is_empty(), "{text:?}");
    }
    assert!(read("<html/>").engravable.is_none());
}

#[test]
fn musical_mistakes_name_their_line_and_measure() {
    let cases = [
        (
            note("G", 8),
            format!("{}{}", note("G", 8), note("A", 2)),
            "5 quarter notes of music in a 4/4 measure",
        ),
        (note("G", 8), note("H", 8), "“H4” is not a pitch"),
        (
            note("G", 8),
            format!("{}<backup><duration>10</duration></backup>", note("G", 8)),
            "The music backs up past the start of the measure",
        ),
        (
            note("G", 8),
            "<note><rest/></note>".to_owned(),
            "<note> has no duration",
        ),
        (
            "<beats>4</beats>".to_owned(),
            "<beats>four</beats>".to_owned(),
            "<time> has an unusable value: four4",
        ),
    ];
    for (from, to, message) in cases {
        let source = partwise().replacen(&from, &to, 1);
        let score = read(&source).score;
        let problem = score
            .diagnostics
            .iter()
            .find(|d| d.message == message)
            .unwrap_or_else(|| panic!("{message}: {:?}", score.diagnostics));
        assert_eq!(problem.measure.as_deref(), Some("3"), "{message}");
        let line = source.lines().nth(problem.line - 1).unwrap();
        assert!(
            line.contains(to.split('\n').next().unwrap())
                || line.contains("<measure number=\"3\">"),
            "{message}: {line}"
        );
    }
}

/// Pickup measures, grace notes, chords and extra voices are not mistakes.
#[test]
fn ordinary_notation_is_not_reported() {
    let grace = "<note><grace/><pitch><step>C</step><octave>5</octave></pitch></note>";
    let chord = "<note><chord/><pitch><step>E</step><octave>5</octave></pitch><duration>8</duration></note>";
    let source = partwise()
        .replace(
            &note("G", 8),
            &format!(
                "{grace}{}{chord}<backup><duration>8</duration></backup><forward><duration>4</duration></forward>{}",
                note("G", 8),
                note("C", 4)
            ),
        )
        .replace(&note("C", 6), &note("C", 2));
    assert_eq!(messages(&read(&source).score), [] as [&str; 0]);
}

#[test]
fn part_list_and_music_must_agree() {
    let unlisted = partwise().replace("<part id=\"P2\">", "<part id=\"P9\">");
    let score = read(&unlisted).score;
    assert_eq!(
        messages(&score),
        [
            "Part “P2” is listed but has no music",
            "Part “P9” is not in the part list",
        ]
    );
    assert_eq!(score.parts.len(), 3);
    let source = partwise();
    let last = source.rfind("<measure number=\"3\">").unwrap();
    let end = last + source[last..].find("</measure>").unwrap() + "</measure>".len();
    let short = [&source[..last], &source[end..]].concat();
    assert_eq!(
        messages(&read(&short).score),
        ["Part “P2” has 2 measures, but the first part has 3"]
    );
}

#[test]
fn a_flood_of_problems_is_capped() {
    let source = partwise().replace(&note("G", 8), &note("H", 0).repeat(400));
    let diagnostics = read(&source).score.diagnostics;
    assert_eq!(diagnostics.len(), MAX_DIAGNOSTICS + 1);
    assert_eq!(
        diagnostics.last().unwrap().message,
        "600 more problems are not listed"
    );
}

// --- Finding measures ---

/// Two movements numbered 1 to 3 each, with marks in both.
fn two_movements() -> Score {
    let mark = |label: &str| {
        format!(
            "<direction><direction-type><rehearsal>{label}</rehearsal></direction-type></direction>"
        )
    };
    let measures: String = [
        ("1", String::new()),
        ("2", mark("A")),
        ("3", String::new()),
        ("1", String::new()),
        ("2", mark("Coda")),
        ("3", mark("7")),
    ]
    .iter()
    .map(|(n, mark)| format!("<measure number=\"{n}\">{mark}{}</measure>", note("C", 4)))
    .collect();
    let source = format!(
        "<score-partwise><part-list><score-part id=\"P1\"><part-name>S</part-name></score-part>\
         </part-list><part id=\"P1\">{measures}</part></score-partwise>"
    );
    read(&source).score
}

#[test]
fn go_to_measure_takes_numbers_and_rehearsal_marks() {
    let score = two_movements();
    for (entry, near, found) in [
        ("2", 0, Some(1)),
        (" 2 ", 2, Some(1)),
        // Repeated numbers stay in the movement on screen.
        ("2", 3, Some(4)),
        ("a", 5, Some(1)),
        ("CODA", 0, Some(4)),
        ("7", 0, Some(5)),
        ("99", 0, Some(5)),
        ("0", 0, None),
        ("B", 0, None),
        ("", 0, None),
    ] {
        assert_eq!(score.find_measure(entry, near), found, "{entry:?}");
    }
    assert_eq!(Score::default().find_measure("1", 0), None);
}

#[test]
fn a_position_names_the_measure_its_mark_and_what_is_in_force() {
    let score = read(&partwise()).score;
    let label = |at| score.position_label(at).unwrap();
    assert_eq!(label(0), "m. 1 · C minor · 3/4 · Andante ♩ = 72");
    assert_eq!(
        label(2),
        "m. 3 · Rehearsal A · G major · 4/4 · Andante ♩ = 72"
    );
    assert_eq!(score.position_label(3), None);
}

#[test]
fn problems_know_their_measure_in_every_part() {
    let bad = "<step>H</step>";
    let source = partwise();
    // The last note of the second part, in its third measure.
    let at = source.rfind("<step>G</step>").unwrap();
    let source = format!("{}{bad}{}", &source[..at], &source[at + bad.len()..]);
    let score = read(&source).score;
    assert_eq!(score.diagnostics.len(), 1, "{:?}", score.diagnostics);
    assert_eq!(score.diagnostics[0].index, Some(2));
}

// --- Engraved positions ---

#[test]
fn tagging_replaces_ids_and_changes_nothing_else() {
    let source = partwise().replacen("<measure number=\"1\">", "<measure id='x' number=\"1\">", 1);
    let tagged = tag_measures(&source);
    for index in 0..3 {
        let id = format!("<measure id=\"omni-measure-{index}\"");
        assert_eq!(tagged.matches(&id).count(), 2, "one per part");
    }
    assert!(!tagged.contains("id='x'"));
    assert_eq!(read(&tagged).score.measures, read(&source).score.measures);
    assert_eq!(tag_measures("<broken"), "<broken");
}

/// An engraved page holding `measures` as `(index, left, top)`.
fn page_svg(measures: &[(usize, u32, u32)]) -> String {
    let groups: String = measures
        .iter()
        .map(|(index, x, y)| {
            let staff = |y: u32| {
                format!(
                    "<g class=\"staff\"><path d=\"M{x} {y} L{r} {y}\"/><path d=\"M{x} {b} L{r} {b}\"/>\
                     <g class=\"note\"><path d=\"M0 0 L9999 9999\"/></g></g>",
                    r = x + 200,
                    b = y + 40
                )
            };
            let (upper, lower) = (staff(*y), staff(y + 60));
            format!("<g id=\"omni-measure-{index}\" class=\"measure\">{upper}{lower}</g>")
        })
        .collect();
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\"><svg viewBox=\"0 0 1000 2000\">\
         <g class=\"page-margin\" transform=\"translate(50, 100)\">\
         <g class=\"system\">{groups}<g id=\"other\" class=\"measure\"/></g></g></svg></svg>"
    )
}

#[test]
fn boxes_span_the_staves_in_fractions_of_the_page() {
    let boxes = engraved_page(&page_svg(&[(4, 50, 100), (5, 250, 100)])).measures;
    let first = MeasureBox {
        measure: 4,
        x: 0.1,
        y: 0.1,
        width: 0.2,
        height: 0.05,
    };
    assert_eq!(boxes[0], first);
    assert_eq!((boxes[1].measure, boxes[1].x), (5, 0.3));
    assert_eq!(boxes.len(), 2);
    assert_eq!(engraved_page("not svg").measures, []);
}

/// An overfull page is a taller canvas, fitted to the paper's height.
#[test]
fn boxes_follow_a_page_that_was_shrunk() {
    let page = page_svg(&[(0, 0, 100), (1, 700, 100)]);
    let page = page.replacen("<svg ", "<svg width=\"500px\" height=\"500px\" ", 1);
    let boxes = engraved_page(&page).measures;
    // Half as wide as the paper, so a quarter is left on either side.
    let near = |a: f64, b: f64| (a - b).abs() < 1e-9;
    assert!(near(boxes[0].x, 0.25 + 0.05 / 2.), "{boxes:?}");
    assert!(near(boxes[1].x, 0.25 + 0.75 / 2.), "{boxes:?}");
    assert!(near(boxes[0].width, 0.1) && near(boxes[0].y, 0.1));
}

#[test]
fn a_page_map_finds_measures_as_pages_arrive() {
    let boxes = |list: &[(usize, u32, u32)]| engraved_page(&page_svg(list)).measures;
    let mut map = PageMap::new(3);
    assert_eq!(map.locate(0), None);
    // Measures 2 to 4 rest together, engraved as measure 2.
    map.insert(0, boxes(&[(0, 0, 100), (1, 200, 100), (2, 0, 900)]));
    let place = |map: &PageMap, at| map.locate(at).map(|(page, found)| (page, found.measure));
    assert_eq!(place(&map, 1), Some((0, 1)));
    assert_eq!(place(&map, 3), None, "a later page may hold it");
    map.insert(2, boxes(&[(7, 0, 100)]));
    assert_eq!(place(&map, 7), None, "page 2 is still unread");
    map.insert(1, boxes(&[(5, 0, 100), (6, 0, 900)]));
    assert!(map.is_complete());
    assert_eq!(place(&map, 3), Some((0, 2)));
    assert_eq!(place(&map, 7), Some((2, 7)));
    assert_eq!(place(&map, 9), Some((2, 7)));

    assert_eq!(map.first_visible(0, 0.), Some(0));
    assert_eq!(map.first_visible(0, 0.3), Some(2));
    assert_eq!(map.first_visible(0, 0.9), Some(5), "next page");
    assert_eq!(map.first_visible(2, 0.9), Some(7), "nothing follows");
}

const LAUGHS: &str = r#"<!DOCTYPE score-partwise [<!ENTITY m '<measure number="2"/>'>
<!ENTITY a "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"><!ENTITY b "&a;&a;&a;&a;&a;&a;&a;&a;">]>"#;

#[test]
fn entity_declarations_are_refused() {
    let source = format!(
        "{LAUGHS}\n<score-partwise><part id=\"P1\"><measure number=\"1\">&b;</measure>&m;</part></score-partwise>"
    );
    // A measure from an entity sits in the DOCTYPE, which used to panic.
    assert_eq!(tag_measures(&source), source);
    let reading = read(&source);
    assert!(reading.engravable.is_none() && reading.score.measures.is_empty());
    assert_eq!(
        messages(&reading.score),
        ["Entity declarations (<!ENTITY) are not supported"]
    );
}

#[test]
fn a_container_with_entities_is_not_expanded() {
    let container = r#"<!DOCTYPE container [<!ENTITY p "other.musicxml">]>
<container><rootfiles><rootfile full-path="&p;"/></rootfiles></container>"#;
    let [first, other] =
        ["partwise", "timewise"].map(|layout| format!("<score-{layout}></score-{layout}>"));
    let bytes = package(&[
        ("META-INF/container.xml", container),
        ("a.musicxml", &first),
        ("other.musicxml", &other),
    ]);
    let dir = tempfile::tempdir().unwrap();
    let path = write(&dir, "laughs.mxl", &bytes);
    // Read as if there were no container.
    assert_eq!(source_of(&path).unwrap(), first);
}

#[test]
fn an_oversized_timewise_score_is_not_converted() {
    let score = |measures: usize, parts: usize, attribute: usize| {
        let parts: String = (0..parts).map(|i| format!("<part id=\"{i}\"/>")).collect();
        format!(
            "<score-timewise><measure number=\"1\" width=\"{}\">{parts}</measure>{}</score-timewise>",
            "1".repeat(attribute),
            "<measure/>".repeat(measures - 1)
        )
    };
    for (what, source) in [
        ("parts", score(1, 1_001, 0)),
        ("cells", score(1_000, 501, 0)),
        ("bytes", score(1, 700, 100_000)),
    ] {
        let reading = read(&source);
        assert!(reading.engravable.is_none(), "{what}");
        assert_eq!(
            messages(&reading.score),
            ["The timewise score is too large to convert"],
            "{what}"
        );
    }
    assert!(read(&score(1_000, 500, 0)).engravable.is_some());
}

#[test]
fn prefixed_measures_are_tagged_and_converted() {
    let source = r#"<score-partwise xmlns:mus="urn:m"><part id="P1"><mus:measure number="1" id="own"></mus:measure><mus:measure/></part></score-partwise>"#;
    assert_eq!(
        tag_measures(source),
        r#"<score-partwise xmlns:mus="urn:m"><part id="P1"><mus:measure id="omni-measure-0" number="1" ></mus:measure><mus:measure id="omni-measure-1"/></part></score-partwise>"#
    );
    let timewise = r#"<score-timewise xmlns:mus="urn:m"><mus:measure number="7"><part id="P1"/></mus:measure></score-timewise>"#;
    let partwise = read(timewise).engravable.unwrap();
    assert!(partwise.contains(r#"<measure number="7">"#), "{partwise}");
    assert!(super::read::parse(&partwise).is_ok(), "{partwise}");
}
