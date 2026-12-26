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

/// The work title is centered at the top of the page, not at its corner.
#[test]
fn the_title_is_drawn_where_the_engraver_put_it() {
    if !available() {
        return;
    }
    let titled = score("").replacen(
        "<part-list>",
        "<work><work-title>Hymn</work-title></work><part-list>",
        1,
    );
    let engraving = engrave(&titled, &EngraveOptions::default()).unwrap();
    let raster = crate::svg_raster::rasterize_svg(&engraving.page_svg(0).unwrap()).unwrap();
    let width = raster.target.0 as usize;
    let pixels = raster.image.as_bytes(0).unwrap();
    // The first inked rows are the title's.
    let inked = |pixel: &[u8]| pixel[3] > 127;
    let first = pixels.chunks_exact(4).position(inked).unwrap() / width;
    let rows = &pixels[first * width * 4..(first + 20) * width * 4];
    let columns = rows.chunks_exact(4).enumerate();
    let columns = columns.filter(|(_, p)| inked(p)).map(|(i, _)| i % width);
    let (left, right) = (columns.clone().min().unwrap(), columns.max().unwrap());
    let center = (left + right) as f64 / 2. / width as f64;
    assert!(first > 10, "cut off at the top");
    assert!((center - 0.5).abs() < 0.05, "centered at {center}");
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

/// More systems than a page holds, all on one page by the file's breaks, are
/// shrunk to fit it rather than cut off.
#[test]
fn an_overfull_page_is_shrunk_onto_the_paper() {
    if !available() {
        return;
    }
    let measures: String = (2..=60)
        .map(|n| {
            let page = if n == 40 { " new-page=\"yes\"" } else { "" };
            format!(
                "<measure number=\"{n}\"><print new-system=\"yes\"{page}/><note><rest/>\
                 <duration>4</duration><type>half</type></note></measure>"
            )
        })
        .collect();
    let source = score("").replacen(
        "</measure></part>",
        &format!("</measure>{measures}</part>"),
        1,
    );
    let source = omni_core::score::tag_measures(&source);
    let engraving = engrave(&source, &EngraveOptions::default()).unwrap();
    assert_eq!(engraving.page_count(), 2);
    let boxes = omni_core::score::engraved_page(&engraving.page_svg(0).unwrap()).measures;
    assert_eq!(boxes.last().unwrap().measure, 39);
    for b in boxes {
        assert!(b.x > 0. && b.x + b.width < 1., "{b:?}");
        assert!(b.y > 0. && b.y + b.height < 1., "{b:?}");
    }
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

/// Ends the engraving's worker with `signal` and waits until it is gone, or
/// it could still answer.
fn kill(engraving: &Engraving, signal: c_int) {
    let worker = engraving.worker.lock().unwrap();
    let mut child = worker.child.lock().unwrap();
    // SAFETY: signals the child the calling test just started.
    unsafe { libc::kill(child.id() as i32, signal) };
    child.wait().unwrap();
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
        kill(&doomed, signal);
        assert_eq!(doomed.page_svg(0).unwrap_err(), message);
        assert!(doomed.page_svg(0).is_err(), "it stays failed");
    }
    assert!(healthy.page_svg(0).is_ok());
}

/// The next page after a crash comes from a fresh worker, a few times over.
#[test]
fn an_engraver_starts_over_when_its_worker_dies() {
    if !available() {
        return;
    }
    let engraver = Engraver::new(score(""), EngraveOptions::default(), &Stop::default()).unwrap();
    let kill = |signal| kill(&engraver.engraving.lock().unwrap().0, signal);
    let first = engraver.page_svg(0).unwrap();
    for _ in 1..MAX_RESTARTS {
        kill(libc::SIGSEGV);
        assert_eq!(engraver.page_svg(0).unwrap(), first, "the same page again");
    }
    kill(libc::SIGALRM);
    assert_eq!(engraver.page_svg(0).unwrap_err(), ENGINE_TIMEOUT);
    assert!(engraver.page_svg(0).is_ok(), "other requests go on");
    kill(libc::SIGSEGV);
    assert_eq!(engraver.page_svg(0).unwrap_err(), ENGINE_FAILED);
}

/// The ids from `tag_measures` come back at the measures' places, also when
/// the engraver folds a multi-measure rest into one.
#[test]
fn tagged_measures_are_found_on_the_page() {
    if !available() {
        return;
    }
    let rest = "<note><rest measure=\"yes\"/><duration>4</duration></note>";
    let many =
        "<attributes><measure-style><multiple-rest>3</multiple-rest></measure-style></attributes>";
    let measures: String = (3..=8)
        .map(|n| {
            let start = if n == 4 { many } else { "" };
            format!("<measure number=\"{n}\" id=\"own{n}\">{start}{rest}</measure>")
        })
        .collect();
    let source = score("").replace("</part><", "</part>\n<").replacen(
        "</measure></part>",
        &format!("</measure>{measures}</part>"),
        1,
    );
    let reading = omni_core::score::read(&source);
    let tagged = omni_core::score::tag_measures(&reading.engravable.unwrap());
    let engraving = engrave(&tagged, &EngraveOptions::default()).unwrap();
    let boxes = omni_core::score::engraved_page(&engraving.page_svg(0).unwrap()).measures;
    let found: Vec<_> = boxes.iter().map(|b| b.measure).collect();
    assert_eq!(found, [0, 1, 2, 3, 6, 7]);
    for pair in boxes.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        assert!(b.y > a.y || b.x >= a.x + a.width - 0.01, "{a:?} {b:?}");
    }
    for b in boxes {
        assert!(b.x > 0. && b.x + b.width < 1. && b.y > 0. && b.y + b.height < 1.);
        assert!(b.width > 0.01 && b.height > 0.01, "{b:?}");
    }
}

#[test]
fn dropping_an_engraving_stops_its_worker() {
    if !available() {
        return;
    }
    let engraving = engrave(&score(""), &EngraveOptions::default()).unwrap();
    let pid = engraving.worker.lock().unwrap().child.lock().unwrap().id() as i32;
    drop(engraving);
    // SAFETY: signal 0 only asks whether the process exists.
    assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
}

/// A draft typed over must not keep an engraver busy, or wait for a hung one.
#[test]
fn an_abandoned_engraving_ends_at_once() {
    if !available() {
        return;
    }
    let guard = StopOnDrop::default();
    let stop = guard.token();
    let work = std::thread::spawn({
        let stop = stop.clone();
        move || Engraver::new(score(""), EngraveOptions::default(), &stop).map(drop)
    });
    let pid = loop {
        if let Some(child) = &lock(&stop.0).child {
            let pid = lock(child).id() as i32;
            // Hung, as the engine is on some damaged scores.
            // SAFETY: signals the child this test just started.
            unsafe { libc::kill(pid, libc::SIGSTOP) };
            break pid;
        }
        std::thread::yield_now();
    };
    drop(guard);
    assert_eq!(work.join().unwrap(), Err(ENGINE_FAILED.into()));
    // SAFETY: signal 0 only asks whether the process exists.
    assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
    // Stopped before it began: no worker is left behind either.
    assert!(Engraver::new(score(""), EngraveOptions::default(), &stop).is_err());

    // One that is kept outlives its guard.
    let guard = StopOnDrop::default();
    let kept = Engraver::new(score(""), EngraveOptions::default(), &guard.token()).unwrap();
    guard.keep();
    assert!(kept.page_svg(0).is_ok());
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

/// #669: the notes of the performance are the notes on the page, and asking
/// for it leaves the pages as they were.
#[test]
fn a_performance_names_the_notes_on_the_page() {
    if !available() {
        return;
    }
    let reading = omni_core::score::read(&score("")).score;
    let source = omni_core::score::tag_measures(&score(""));
    let engraver = Engraver::new(source, EngraveOptions::default(), &Stop::default()).unwrap();
    let before = engraver.page_svg(0).unwrap();
    let (timemap, midi) = engraver.performance().unwrap();
    assert_eq!(engraver.page_svg(0).unwrap(), before);

    let played = omni_core::score::Performance::new(&reading, &timemap, &midi).unwrap();
    let starts: Vec<_> = played.notes.iter().map(|n| (n.at, n.key)).collect();
    // F and C are sharp in D major, but these notes carry no alteration.
    assert_eq!(
        starts,
        [(0., 65), (250., 67), (500., 69), (750., 71), (1000., 74)]
    );
    assert_eq!(played.length, 2000.);
    let page = omni_core::score::engraved_page(&before);
    let times: Vec<_> = page.notes.iter().map(|n| played.onset(&n.id, 0.)).collect();
    assert_eq!(
        times,
        [0., 250., 500., 750., 1000.].map(Some),
        "{:?}",
        page.notes
    );
}
