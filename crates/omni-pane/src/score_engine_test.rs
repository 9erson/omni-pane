//! These need the engraving library from `scripts/fetch-verovio.sh`; without
//! it they say so and pass, like the pdfium tests.

use super::*;
use core::prelude::v1::test;

/// Two measures: beamed eighths with lyrics and a dynamic, then a half note
/// and a rest, with a forced page break between them when asked.
fn score(second_measure_print: &str) -> String {
    let eighth = |step: &str, beam: &str| {
        format!(
            "<note><pitch><step>{step}</step><octave>4</octave></pitch><duration>1</duration>\
             <type>eighth</type><beam number=\"1\">{beam}</beam>\
             <lyric><text>la</text></lyric></note>"
        )
    };
    format!(
        "<?xml version=\"1.0\"?><score-partwise version=\"4.0\"><part-list><score-part id=\"P1\">\
         <part-name>Soprano</part-name></score-part></part-list><part id=\"P1\">\
         <measure number=\"1\"><print new-page=\"yes\"/><attributes><divisions>2</divisions>\
         <key><fifths>2</fifths></key>\
         <time><beats>2</beats><beat-type>4</beat-type></time>\
         <clef><sign>G</sign><line>2</line></clef></attributes>\
         <direction placement=\"below\"><direction-type><dynamics><mf/></dynamics></direction-type></direction>\
         {}{}{}{}</measure><measure number=\"2\">{second_measure_print}\
         <note><pitch><step>D</step><octave>5</octave></pitch><duration>2</duration><type>quarter</type></note>\
         <note><rest/><duration>2</duration><type>quarter</type></note></measure></part></score-partwise>",
        eighth("F", "begin"),
        eighth("G", "continue"),
        eighth("A", "continue"),
        eighth("B", "end"),
    )
}

/// Not a test of its own: [`Worker::start`] runs this as the worker process.
#[test]
fn worker_process() {
    if std::env::var_os(WORKER_ARG).is_some() {
        serve();
    }
}

fn available() -> bool {
    let found = engraving_assets::installed().is_some();
    if !found {
        eprintln!("skipped: run scripts/fetch-verovio.sh");
    }
    found
}

#[test]
fn a_score_engraves_as_music_and_rasterizes() {
    if !available() {
        return;
    }
    let engraving = engrave(&score(""), &EngraveOptions::default()).unwrap();
    assert_eq!(engraving.page_count(), 1);
    assert_eq!(engraving.warnings(), [] as [String; 0]);
    let svg = engraving.page_svg(0).unwrap();
    for class in [
        "clef", "keySig", "notehead", "beam", "rest", "dynam", "verse",
    ] {
        assert!(svg.contains(&format!("class=\"{class}\"")), "no {class}");
    }
    let raster = crate::svg_raster::rasterize_svg(&svg).unwrap();
    // A4 at 96 units per inch.
    assert!(raster.logical.0.abs_diff(794) <= 3, "{:?}", raster.logical);
    assert!(raster.logical.1.abs_diff(1123) <= 4, "{:?}", raster.logical);
}

/// Every glyph the page refers to is defined by an outline inside it and
/// puts ink on the page.
#[test]
fn smufl_glyphs_are_drawn_from_bravura_outlines() {
    if !available() {
        return;
    }
    let engraving = engrave(&score(""), &EngraveOptions::default()).unwrap();
    let svg = engraving.page_svg(0).unwrap();
    // G clef, black notehead, sharp and quarter rest, by SMuFL code point.
    for code in ["E050", "E0A4", "E262", "E4E5"] {
        assert!(
            svg.contains(&format!("id=\"{code}")),
            "U+{code} is not defined"
        );
        assert!(
            svg.contains(&format!("href=\"#{code}")),
            "U+{code} is not used"
        );
        let without = svg.replace(&format!("href=\"#{code}"), "href=\"#absent");
        assert!(ink(&svg) > ink(&without), "U+{code} draws nothing");
    }
}

fn ink(svg: &str) -> usize {
    let raster = crate::svg_raster::rasterize_svg(svg).unwrap();
    let bytes = raster.image.as_bytes(0).unwrap();
    bytes.chunks_exact(4).filter(|p| p[3] > 127).count()
}

/// Bravura is in the shared font database for symbols inside SVG text.
#[test]
fn bravura_is_in_the_svg_font_database() {
    if !available() {
        return;
    }
    let options = crate::svg_raster::svg_usvg_options();
    assert!(
        options
            .fontdb
            .faces()
            .any(|face| face.families.iter().any(|(name, _)| name == "Bravura"))
    );
}

#[test]
fn page_breaks_in_the_file_are_kept_unless_turned_off() {
    if !available() {
        return;
    }
    let source = score("<print new-page=\"yes\"/>");
    let mut options = EngraveOptions::default();
    assert_eq!(engrave(&source, &options).unwrap().page_count(), 2);
    options.encoded_breaks = false;
    let engraving = engrave(&source, &options).unwrap();
    assert_eq!(engraving.page_count(), 1);
    assert!(engraving.page_svg(1).is_err(), "past the last page");
}

/// System breaks alone keep their lines, and pages still end at the paper.
#[test]
fn system_breaks_without_page_breaks_fill_pages() {
    if !available() {
        return;
    }
    let measures: String = (2..=60)
        .map(|n| {
            format!(
                "<measure number=\"{n}\"><print new-system=\"yes\"/><note><rest/>\
                 <duration>4</duration><type>half</type></note></measure>"
            )
        })
        .collect();
    let source = score("").replace("</part><", "</part>\n<").replacen(
        "</measure></part>",
        &format!("</measure>{measures}</part>"),
        1,
    );
    let engraving = engrave(&source, &EngraveOptions::default()).unwrap();
    assert!(
        engraving.page_count() > 2,
        "{} pages",
        engraving.page_count()
    );
    let systems: usize = (0..engraving.page_count())
        .map(|page| engraving.page_svg(page).unwrap())
        .map(|svg| svg.matches("class=\"system\"").count())
        .sum();
    assert_eq!(systems, 60);
}

/// The engine reads only partwise files; `omni_core::score` converts.
#[test]
fn a_timewise_score_engraves_after_reading() {
    if !available() {
        return;
    }
    let measure = |number: u32, attributes: &str| {
        let note = "<note><rest/><duration>4</duration><type>whole</type></note>";
        format!(
            "<measure number=\"{number}\"><part id=\"P1\">{attributes}{note}</part>\
             <part id=\"P2\">{attributes}{note}</part></measure>"
        )
    };
    let source = format!(
        "<score-timewise><part-list><score-part id=\"P1\"><part-name>Alto</part-name></score-part>\
         <score-part id=\"P2\"><part-name>Bass</part-name></score-part></part-list>{}{}</score-timewise>",
        measure(1, "<attributes><divisions>1</divisions></attributes>"),
        measure(2, ""),
    );
    let reading = omni_core::score::read(&source);
    assert_eq!(reading.score.diagnostics, []);
    let options = EngraveOptions::default();
    let engraving = engrave(&reading.engravable.unwrap(), &options).unwrap();
    let svg = engraving.page_svg(0).unwrap();
    assert_eq!(svg.matches("class=\"measure\"").count(), 2);
    assert_eq!(svg.matches("class=\"staff\"").count(), 4);
    assert!(svg.contains("Alto") && svg.contains("Bass"));
}

#[test]
fn unusable_input_is_an_error_not_a_crash() {
    if !available() {
        return;
    }
    for source in ["", "not xml", "<score-partwise/>", "<html/>", "a\0b"] {
        assert!(
            engrave(source, &EngraveOptions::default()).is_err(),
            "{source:?}"
        );
    }
}

/// A dead worker is an error for its own score and nobody else's.
#[test]
fn an_engine_crash_is_contained() {
    if !available() {
        return;
    }
    let healthy = engrave(&score(""), &EngraveOptions::default()).unwrap();
    for (signal, message) in [
        (libc::SIGSEGV, ENGINE_FAILED),
        (libc::SIGABRT, ENGINE_FAILED),
        (libc::SIGALRM, ENGINE_TIMEOUT),
    ] {
        let doomed = engrave(&score(""), &EngraveOptions::default()).unwrap();
        let pid = doomed.worker.lock().unwrap().child.id();
        // SAFETY: signals the child this test just started.
        unsafe { libc::kill(pid as i32, signal) };
        assert_eq!(doomed.page_svg(0).unwrap_err(), message);
        assert!(doomed.page_svg(0).is_err(), "it stays failed");
    }
    assert!(healthy.page_svg(0).is_ok());
}

#[test]
fn dropping_an_engraving_stops_its_worker() {
    if !available() {
        return;
    }
    let engraving = engrave(&score(""), &EngraveOptions::default()).unwrap();
    let pid = engraving.worker.lock().unwrap().child.id() as i32;
    drop(engraving);
    // SAFETY: signal 0 only asks whether the process exists.
    assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
}

#[test]
fn engravings_are_usable_from_any_thread() {
    if !available() {
        return;
    }
    let workers: Vec<_> = (0..4)
        .map(|_| {
            std::thread::spawn(|| {
                let engraving = engrave(&score(""), &EngraveOptions::default()).unwrap();
                engraving.page_svg(0).unwrap()
            })
        })
        .collect();
    let pages: Vec<_> = workers.into_iter().map(|w| w.join().unwrap()).collect();
    assert!(pages.iter().all(|page| page.contains("notehead")));
}
