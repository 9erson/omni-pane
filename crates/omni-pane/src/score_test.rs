//! Windowed tests for the Score tab (#667, #668): routing, footer, Inspector,
//! navigation through the registry's keys and commands, and sessions that
//! saved a packed score as an archive. Page tests need the engraving library
//! from `scripts/fetch-verovio.sh` and pass without it.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use gpui::{AppContext as _, Entity, TestAppContext};
use gpui_component::Root;
use omni_core::pdf_reading::PdfLayoutMode;
use omni_core::{MediaState, Resource, Store, ViewerKind};

use crate::commands::Command;
use crate::score::testing::Shown;
use crate::tab_view::TabView;
use crate::viewer_commands::{ScoreCommand, ViewerCommand};
use crate::{Database, Preferences, Workspace};

pub(crate) const SCORE: &str = r#"<score-partwise version="4.0">
<work><work-title>Evening Hymn</work-title></work>
<identification><creator type="composer">A. Composer</creator></identification>
<part-list><score-part id="P1"><part-name>Soprano</part-name></score-part></part-list>
<part id="P1"><measure number="1"><attributes><divisions>1</divisions>
<key><fifths>-1</fifths></key><time><beats>4</beats><beat-type>4</beat-type></time></attributes>
<note><pitch><step>F</step><octave>4</octave></pitch><duration>4</duration></note></measure>
<measure number="2">
<note><pitch><step>H</step><octave>4</octave></pitch><duration>4</duration></note></measure></part>
</score-partwise>"#;

pub(crate) fn packed() -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    zip.start_file("score.xml", zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(SCORE.as_bytes()).unwrap();
    zip.finish().unwrap().into_inner()
}

pub(crate) struct Harness {
    pub(crate) window: gpui::WindowHandle<Root>,
    pub(crate) workspace: Entity<Workspace>,
    pub(crate) path: PathBuf,
    _dir: tempfile::TempDir,
}

pub(crate) fn open(cx: &mut TestAppContext, name: &str, bytes: &[u8]) -> Harness {
    open_with(cx, name, bytes, |_| omni_core::Session::default(), true)
}

pub(crate) fn open_with(
    cx: &mut TestAppContext,
    name: &str,
    bytes: &[u8],
    session: impl FnOnce(&Path) -> omni_core::Session,
    open: bool,
) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().canonicalize().unwrap().join(name);
    std::fs::write(&path, bytes).unwrap();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(Preferences(Default::default()));
        cx.set_global(Database(Store::open(Path::new(":memory:")).unwrap()));
        crate::commands::install(cx);
    });
    let session = session(&path);
    let paths = if open { vec![path.clone()] } else { vec![] };
    let mut workspace = None;
    let window = cx.add_window(|window, cx| {
        let entity = cx.new(|cx| Workspace::new(1, session, paths, window, cx));
        workspace = Some(entity.clone());
        Root::new(entity, window, cx)
    });
    cx.run_until_parked();
    Harness {
        window,
        workspace: workspace.unwrap(),
        path,
        _dir: dir,
    }
}

pub(crate) fn engine() -> bool {
    let found = omni_core::engraving_assets::installed().is_some();
    if !found {
        eprintln!("skipped: run scripts/fetch-verovio.sh");
    }
    found
}

/// The active tab's footer left and right text and Inspector rows.
fn shown(h: &Harness, cx: &mut TestAppContext) -> (String, String, Vec<(String, String)>) {
    cx.update(|cx| {
        let ws = h.workspace.read(cx);
        let view = &ws.views[&ws.state.current()];
        assert!(matches!(view, TabView::Score(_)), "not a Score tab");
        let summary = view.summary(Some(&h.path), cx);
        let footer = omni_core::tab_footer::TabFooterInfo::from_summary(&summary);
        (footer.left, footer.right, view.inspector_metadata(cx))
    })
}

/// The label of the footer's button.
fn problems(h: &Harness, cx: &mut TestAppContext) -> Option<String> {
    cx.update(|cx| {
        let ws = h.workspace.read(cx);
        let view = &ws.views[&ws.state.current()];
        let (label, command) = view.capabilities().footer_action(cx)?;
        assert_eq!(command, score_command(ScoreCommand::ToggleProblems));
        Some(label)
    })
}

#[gpui::test]
fn plain_and_packed_scores_open_in_the_score_tab(cx: &mut TestAppContext) {
    for (name, bytes, format) in [
        ("hymn.musicxml", SCORE.as_bytes().to_vec(), "MusicXML"),
        ("hymn.xml", SCORE.as_bytes().to_vec(), "MusicXML"),
        ("hymn.mxl", packed(), "MXL"),
    ] {
        let h = open(cx, name, &bytes);
        let (left, right, rows) = shown(&h, cx);
        let position = "Page 1/1 · m. 1 · F major · 4/4";
        let expected = if engine() {
            position
        } else {
            "1 part · 2 measures"
        };
        assert_eq!(left, expected, "{name}");
        assert_eq!(problems(&h, cx).as_deref(), Some("⚠ 1 problem"), "{name}");
        assert!(right.starts_with(format), "{name}: {right}");
        let row = |label: &str| {
            let found = rows.iter().find(|(l, _)| l == label);
            found.map(|(_, value)| value.as_str())
        };
        assert_eq!(row("Title"), Some("Evening Hymn"));
        assert_eq!(row("Composer"), Some("A. Composer"));
        assert_eq!(row("Key"), Some("F major"));
        assert_eq!(row("Time"), Some("4/4"));
        assert_eq!(std::fs::read(&h.path).unwrap(), bytes, "never written");
    }
}

#[gpui::test]
fn damaged_scores_open_with_their_problems(cx: &mut TestAppContext) {
    let cut = SCORE.find("<measure number=\"2\">").unwrap() + 30;
    let h = open(cx, "cut.musicxml", &SCORE.as_bytes()[..cut]);
    let (left, _, _) = shown(&h, cx);
    let position = "Page 1/1 · m. 1 · F major · 4/4";
    let expected = if engine() {
        position
    } else {
        "1 part · 1 measure"
    };
    assert_eq!(left, expected);
    assert_eq!(problems(&h, cx).as_deref(), Some("⚠ 1 problem"));

    let h = open(cx, "junk.musicxml", b"not a score");
    let (left, _, _) = shown(&h, cx);
    assert_eq!(left, "No music");
    assert_eq!(problems(&h, cx).as_deref(), Some("⚠ 1 problem"));
}

#[gpui::test]
fn other_xml_still_opens_as_text(cx: &mut TestAppContext) {
    let h = open(cx, "pom.xml", b"<project/>");
    cx.update(|cx| {
        let ws = h.workspace.read(cx);
        assert!(ws.views[&ws.state.current()].as_editor().is_some());
    });
}

/// Before scores had a viewer, `.mxl` files were saved as archive tabs.
#[gpui::test]
fn a_session_that_listed_a_packed_score_reopens_it_as_music(cx: &mut TestAppContext) {
    let h = open_with(
        cx,
        "old.mxl",
        &packed(),
        |path| {
            let mut session = omni_core::Session::default();
            let tab = session.current();
            session.set_tab_resource(tab, Resource::File(path.to_owned()));
            session
        },
        false,
    );
    shown(&h, cx);
    cx.update(|cx| {
        let ws = h.workspace.read(cx);
        let tab = &ws.state.tabs()[&ws.state.current()];
        assert!(
            matches!(&tab.resource, Resource::Media { state, .. } if state.kind() == ViewerKind::Score)
        );
    });
}

// --- Pages (#668) ---

/// A four-voice hymn of four pages of ten measures, broken by the file, with
/// marks in measures 11 and 25 and a bad note in the bass of measure 30.
pub(crate) fn hymn() -> String {
    const PARTS: [&str; 4] = ["Soprano", "Alto", "Tenor", "Bass"];
    let list: String = (0..4)
        .map(|p| {
            let name = PARTS[p];
            format!("<score-part id=\"P{p}\"><part-name>{name}</part-name></score-part>\n")
        })
        .collect();
    let part = |p: usize| -> String {
        (1..=40)
            .map(|n| {
                let page = if n > 1 && n % 10 == 1 {
                    "<print new-page=\"yes\"/>"
                } else {
                    ""
                };
                let start = if n == 1 {
                    "<attributes><divisions>1</divisions><key><fifths>-1</fifths></key>\
                     <time><beats>4</beats><beat-type>4</beat-type></time></attributes>"
                } else {
                    ""
                };
                let mark = match n {
                    11 => "<direction><direction-type><rehearsal>A</rehearsal></direction-type></direction>",
                    25 => "<direction><direction-type><rehearsal>B</rehearsal></direction-type></direction>",
                    _ => "",
                };
                let step = if p == 3 && n == 30 { "H" } else { "F" };
                let note = format!(
                    "<note><pitch><step>{step}</step><octave>4</octave></pitch>\
                     <duration>4</duration><type>whole</type><lyric><text>la</text></lyric></note>"
                );
                format!("<measure number=\"{n}\">{page}{start}{mark}{note}</measure>\n")
            })
            .collect()
    };
    let parts: String = (0..4)
        .map(|p| format!("<part id=\"P{p}\">\n{}</part>\n", part(p)))
        .collect();
    format!(
        "<score-partwise version=\"4.0\"><part-list>{list}</part-list>\n{parts}</score-partwise>"
    )
}

pub(crate) fn score_command(command: ScoreCommand) -> Command {
    Command::Viewer(ViewerCommand::Score(command))
}

impl Harness {
    pub(crate) fn view(&self, cx: &mut TestAppContext) -> Entity<crate::score::ScoreView> {
        cx.update(|cx| {
            let ws = self.workspace.read(cx);
            ws.score_view(ws.state.current())
                .expect("no pages shown")
                .clone()
        })
    }

    pub(crate) fn state(&self, cx: &mut TestAppContext) -> Shown {
        let view = self.view(cx);
        cx.update(|cx| view.read(cx).shown_for_test())
    }

    pub(crate) fn run(&self, cx: &mut TestAppContext, command: Command) {
        self.window
            .update(cx, |_, window, cx| {
                self.workspace
                    .update(cx, |ws, cx| ws.run_palette_command(command, window, cx));
            })
            .unwrap();
        cx.run_until_parked();
    }

    pub(crate) fn score(&self, cx: &mut TestAppContext, command: ScoreCommand) -> Shown {
        self.run(cx, score_command(command));
        self.state(cx)
    }

    pub(crate) fn keys(&self, cx: &mut TestAppContext, keys: &str) -> Shown {
        for key in keys.split(' ') {
            crate::untyped(self.window)
                .update(cx, |_, window, cx| {
                    window.dispatch_keystroke(crate::commands::parse_keystroke(key).unwrap(), cx);
                })
                .unwrap();
            cx.run_until_parked();
        }
        self.state(cx)
    }

    pub(crate) fn focus(&self, cx: &mut TestAppContext) {
        let view = self.view(cx);
        self.window
            .update(cx, |_, window, cx| {
                window.focus(&gpui::Focusable::focus_handle(&view, cx), cx);
            })
            .unwrap();
        cx.run_until_parked();
    }
}

#[gpui::test]
fn keys_and_commands_move_through_pages_and_measures(cx: &mut TestAppContext) {
    if !engine() {
        return;
    }
    let h = open(cx, "hymn.musicxml", hymn().as_bytes());
    h.focus(cx);
    let start = h.state(cx);
    assert_eq!((start.page, start.measure), ((0, 4), Some(0)));
    assert!(start.indexed && start.bitmaps > 0, "{start:?}");

    let next = h.keys(cx, "pagedown");
    assert_eq!((next.page.0, next.measure), (1, Some(10)));
    assert!(next.scroll > start.scroll);
    let (left, ..) = shown(&h, cx);
    assert_eq!(left, "Page 2/4 · m. 11 · Rehearsal A · F major · 4/4");
    assert_eq!(h.keys(cx, "left").page.0, 0);
    assert_eq!(h.keys(cx, "left").page.0, 0, "the first page stays");

    // A number, a mark, and an entry that names nothing.
    let found = h.keys(cx, "cmd-g 3 4 enter");
    assert_eq!(
        (found.page.0, found.measure, found.marked),
        (3, Some(33), Some(33))
    );
    let found = h.keys(cx, "cmd-g b enter");
    assert_eq!((found.page.0, found.measure), (2, Some(24)));
    let (left, ..) = shown(&h, cx);
    assert_eq!(left, "Page 3/4 · m. 25 · Rehearsal B · F major · 4/4");
    let missing = h.keys(cx, "cmd-g x enter");
    assert_eq!(
        missing.go_to_error.as_deref(),
        Some("No measure or mark “x”")
    );
    assert_eq!(missing.page.0, 2);
    assert_eq!(h.keys(cx, "escape").go_to_error, None);
    // Focus is back on the pages, so a plain key turns them.
    assert_eq!(h.keys(cx, "pageup").page.0, 1);

    assert_eq!(h.keys(cx, "cmd-alt-g 4 enter").page.0, 3);
    assert_eq!(h.keys(cx, "cmd-alt-g 1 enter").page.0, 0);
    assert_eq!(h.keys(cx, "cmd-alt-g 9 9 enter").page.0, 3, "clamped");
}

#[gpui::test]
fn layouts_and_zoom_keep_the_place(cx: &mut TestAppContext) {
    if !engine() {
        return;
    }
    let h = open(cx, "hymn.musicxml", hymn().as_bytes());
    for layout in [
        PdfLayoutMode::SinglePage,
        PdfLayoutMode::TwoPages,
        PdfLayoutMode::Continuous,
    ] {
        h.score(cx, ScoreCommand::SetLayout(layout));
        for (measure, page) in [(0, 0), (37, 3), (14, 1), (29, 2)] {
            let at = h.score(cx, ScoreCommand::ShowMeasure(measure));
            assert_eq!(at.page.0, page, "{layout:?} {measure}");
            assert_eq!(at.measure, Some(measure), "{layout:?}");
        }
        let fit = h.score(cx, ScoreCommand::ZoomFit).scale;
        let closer = h.score(cx, ScoreCommand::ZoomIn);
        assert!((closer.scale - fit * 1.25).abs() < 1e-6, "{layout:?}");
        assert_eq!((closer.page.0, closer.measure), (2, Some(29)), "{layout:?}");
        assert_eq!(h.score(cx, ScoreCommand::ZoomActual).page.0, 2);
        let whole = h.score(cx, ScoreCommand::ZoomFitPage);
        assert!(whole.scale <= 1. && whole.page.0 == 2, "{whole:?}");
        h.score(cx, ScoreCommand::ZoomFit);
    }
    // The tab saves where it was.
    h.score(cx, ScoreCommand::SetLayout(PdfLayoutMode::TwoPages));
    h.score(cx, ScoreCommand::ZoomFitPage);
    let saved = cx.update(|cx| {
        let ws = h.workspace.read(cx);
        ws.views[&ws.state.current()].live_resource(cx).unwrap()
    });
    let Resource::Media { state, .. } = &saved else {
        panic!("{saved:?}");
    };
    assert!(
        matches!(state, MediaState::Score { zoom, page: 2, layout: PdfLayoutMode::TwoPages } if zoom.is_fit_page()),
        "{state:?}"
    );
    // And a session with that state opens there.
    let state = state.clone();
    let h = open_with(
        cx,
        "again.musicxml",
        hymn().as_bytes(),
        |path| {
            let mut session = omni_core::Session::default();
            let tab = session.current();
            let path = path.to_owned();
            session.set_tab_resource(tab, Resource::Media { path, state });
            session
        },
        false,
    );
    let restored = h.state(cx);
    assert_eq!((restored.page, restored.measure), ((2, 4), Some(20)));
}

#[gpui::test]
fn scrolling_moves_the_footer_and_drops_the_mark(cx: &mut TestAppContext) {
    if !engine() {
        return;
    }
    let h = open(cx, "hymn.musicxml", hymn().as_bytes());
    let at = h.score(cx, ScoreCommand::ShowMeasure(12));
    assert_eq!(at.marked, Some(12));
    let scroll = |cx: &mut TestAppContext, y: f32| {
        let position = gpui::point(gpui::px(300.), gpui::px(300.));
        let mut window = gpui::VisualTestContext::from_window(h.window.into(), cx);
        window.simulate_mouse_move(position, None, gpui::Modifiers::default());
        window.simulate_event(gpui::ScrollEvent {
            position,
            delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(y))),
            ..Default::default()
        });
        cx.run_until_parked();
        h.state(cx)
    };
    let down = scroll(cx, -100_000.);
    assert_eq!((down.page.0, down.marked), (3, None), "{down:?}");
    assert_eq!(scroll(cx, 100_000.).page.0, 0);

    // Single Page scrolls the page, and turns it at its foot.
    h.score(cx, ScoreCommand::SetLayout(PdfLayoutMode::SinglePage));
    h.score(cx, ScoreCommand::ZoomBy(3.));
    let foot = scroll(cx, -100_000.);
    assert_eq!(foot.page.0, 0, "{foot:?}");
    assert!(foot.scroll > 0.);
    let next = scroll(cx, -100.);
    assert_eq!((next.page.0, next.scroll), (1, 0.));
    let back = scroll(cx, 100.);
    assert_eq!((back.page.0, back.scroll), (0, foot.scroll));
}

#[gpui::test]
fn the_inspector_and_the_problem_list_lead_to_measures(cx: &mut TestAppContext) {
    if !engine() {
        return;
    }
    let h = open(cx, "hymn.musicxml", hymn().as_bytes());
    let view = h.view(cx);
    let outline = cx.update(|cx| view.read(cx).inspector_outline());
    let entries: Vec<_> = outline
        .entries
        .iter()
        .map(|e| (e.label.as_str(), e.byte_offset))
        .collect();
    assert_eq!(entries, [("A · m. 11", 10), ("B · m. 25", 24)]);
    h.run(cx, crate::score::show_measure(24));
    assert_eq!(h.state(cx).measure, Some(24));

    let parts = h
        .window
        .update(cx, |_, window, cx| {
            use crate::tab_capabilities::TabCapabilities as _;
            view.inspector_media(window, cx).unwrap().parts
        })
        .unwrap();
    let names: Vec<_> = parts.iter().map(|part| part.name.as_str()).collect();
    assert_eq!(names, ["Soprano", "Alto", "Tenor", "Bass"]);

    assert_eq!(problems(&h, cx).as_deref(), Some("⚠ 1 problem"));
    assert!(h.score(cx, ScoreCommand::ToggleProblems).problems_open);
    let rows = cx.update(|cx| view.read(cx).problems_for_test());
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1, Some(29), "{rows:?}");
    assert!(rows[0].0.contains("measure 30"), "{rows:?}");
    h.focus(cx);
    assert!(!h.keys(cx, "escape").problems_open);
}

/// The palette and the context menu offer the same verbs, and only here.
#[gpui::test]
fn every_score_verb_is_in_the_menu_of_an_engraved_score(cx: &mut TestAppContext) {
    use crate::viewer_shell::ViewerMenuEntry;
    if !engine() {
        return;
    }
    let h = open(cx, "hymn.musicxml", hymn().as_bytes());
    let menu = |h: &Harness, cx: &mut TestAppContext| -> Vec<Command> {
        let view = h.view(cx);
        let rows = cx.update(|cx| view.read(cx).menu_for_test());
        rows.into_iter()
            .filter_map(|row| match row {
                ViewerMenuEntry::Row(row) => Some(row.command),
                ViewerMenuEntry::Separator => None,
            })
            .filter(|c| matches!(c, Command::Viewer(_)))
            .collect()
    };
    let registered: Vec<_> = crate::command_registry::PALETTE_COMMANDS
        .iter()
        .map(|spec| spec.command)
        .filter(|c| matches!(c, Command::Viewer(ViewerCommand::Score(_))))
        .collect();
    assert_eq!(registered.len(), 22);
    assert_eq!(menu(&h, cx), registered);

    let h = open(cx, "junk.musicxml", b"not a score");
    let only = score_command(ScoreCommand::ToggleProblems);
    assert_eq!(menu(&h, cx), [only], "nothing to turn or zoom");
}

#[path = "score_playback_test.rs"]
mod playback;
