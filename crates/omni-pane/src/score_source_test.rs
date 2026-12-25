//! Windowed tests for editing a score's source beside its pages and for
//! unpacking `.mxl` (#671). What needs pages needs the engraving library from
//! `scripts/fetch-verovio.sh` and passes without it.

use std::time::Duration;

use gpui::{Focusable as _, TestAppContext};
use omni_core::{Id, Resource, ViewerKind};

use crate::commands::Command;
use crate::score_test::{Harness, SCORE, engine, hymn, open, open_with, packed, score_command};
use crate::viewer_commands::ScoreCommand;

const SOURCE_ROWS: [&str; 3] = [
    "Preview Score",
    "Edit Score Source",
    "Split Score Source and Preview",
];
const EXTRACT: &str = "Extract to .musicxml";

impl Harness {
    fn tab(&self, cx: &mut TestAppContext) -> Id {
        cx.update(|cx| self.workspace.read(cx).state.current())
    }

    fn resource(&self, cx: &mut TestAppContext) -> Resource {
        let tab = self.tab(cx);
        cx.update(|cx| self.workspace.read(cx).state.tabs()[&tab].resource.clone())
    }

    fn doc(&self, cx: &mut TestAppContext) -> Id {
        match self.resource(cx) {
            Resource::Editor(doc) => doc,
            other => panic!("not a document: {other:?}"),
        }
    }

    fn text(&self, cx: &mut TestAppContext) -> String {
        let doc = self.doc(cx);
        cx.update(|cx| {
            self.workspace
                .read(cx)
                .buffers
                .text(doc)
                .unwrap()
                .to_owned()
        })
    }

    /// Replace the document's text, as typing does, without waiting.
    fn edit(&self, cx: &mut TestAppContext, text: String) {
        let doc = self.doc(cx);
        self.window
            .update(cx, |_, window, cx| {
                self.workspace.update(cx, |ws, cx| {
                    assert!(ws.rewrite_editor_buffer(doc, text, window, cx));
                })
            })
            .unwrap();
        cx.run_until_parked();
    }

    fn title(&self, cx: &mut TestAppContext) -> Option<String> {
        let view = self.view(cx);
        cx.update(|cx| view.read(cx).score_for_test()?.metadata.title.clone())
    }

    fn dirty(&self, cx: &mut TestAppContext) -> bool {
        let tab = self.tab(cx);
        cx.update(|cx| self.workspace.read(cx).dirty(tab, cx))
    }

    fn palette(&self, cx: &mut TestAppContext) -> Vec<String> {
        self.window
            .update(cx, |_, window, cx| {
                let rows = self.workspace.read(cx).palette_matches(window, cx);
                rows.into_iter().map(|(label, _)| label).collect()
            })
            .unwrap()
    }

    /// The label of the active Views segment.
    fn segment(&self, cx: &mut TestAppContext) -> Option<&'static str> {
        cx.update(|cx| {
            let ws = self.workspace.read(cx);
            let toolbar = ws.tab_toolbar_descriptor(ws.state.current(), cx)?;
            toolbar.views()?.iter().find(|v| v.active).map(|v| v.label)
        })
    }

    /// The editor's zero-based cursor line, vertical scroll, and whether it
    /// has focus.
    fn cursor(&self, cx: &mut TestAppContext) -> (u32, f32, bool) {
        self.window
            .update(cx, |_, window, cx| {
                let ws = self.workspace.read(cx);
                let input = ws.views[&ws.state.current()].as_editor().unwrap().read(cx);
                let view = crate::editor::view_of(input);
                (
                    input.cursor_position().line,
                    view.scroll_y,
                    input.focus_handle(cx).is_focused(window),
                )
            })
            .unwrap()
    }
}

fn wait(cx: &mut TestAppContext, ms: u64) {
    cx.executor().advance_clock(Duration::from_millis(ms));
    cx.run_until_parked();
}

fn titled(title: &str) -> String {
    let work = format!("<work><work-title>{title}</work-title></work><part-list>");
    hymn().replacen("<part-list>", &work, 1)
}

#[gpui::test]
fn the_views_share_one_document(cx: &mut TestAppContext) {
    for name in ["hymn.musicxml", "hymn.xml"] {
        let h = open(cx, name, SCORE.as_bytes());
        let view = h.view(cx).entity_id();
        assert_eq!(h.segment(cx), Some("Preview"));
        let rows = h.palette(cx);
        assert!(SOURCE_ROWS.iter().all(|row| rows.iter().any(|r| r == row)));
        assert!(!rows.iter().any(|r| r == EXTRACT));
        // Nothing is loaded into an editor until it is asked for.
        assert!(matches!(h.resource(cx), Resource::Media { .. }));
        h.run(cx, Command::PreviewScore);
        assert!(matches!(h.resource(cx), Resource::Media { .. }));

        h.run(cx, Command::SplitScore);
        let doc = h.doc(cx);
        assert_eq!(h.text(cx), SCORE);
        for (command, segment) in [
            (Command::EditScoreSource, "Edit"),
            (Command::PreviewScore, "Preview"),
            (Command::SplitScore, "Split"),
        ] {
            h.run(cx, command);
            wait(cx, 200);
            assert_eq!((h.doc(cx), h.segment(cx)), (doc, Some(segment)), "{name}");
            let pages = cx.update(|cx| {
                let ws = h.workspace.read(cx);
                ws.score_view(ws.state.current()).map(|v| v.entity_id())
            });
            let expected = (segment != "Edit").then_some(view);
            assert_eq!(pages, expected, "the same pages in {segment}");
        }
        cx.update(|cx| {
            let ws = h.workspace.read(cx);
            assert_eq!(ws.state.docs().len(), 1, "one document");
            assert!(!ws.dirty(ws.state.current(), cx));
        });
        assert_eq!(std::fs::read(&h.path).unwrap(), SCORE.as_bytes());
    }
}

#[gpui::test]
fn the_pages_follow_typing_and_keep_their_place(cx: &mut TestAppContext) {
    if !engine() {
        return;
    }
    let h = open(cx, "hymn.musicxml", titled("One").as_bytes());
    h.score(cx, ScoreCommand::ShowMeasure(24));
    h.run(cx, Command::SplitScore);
    wait(cx, 200);
    // The narrower page track keeps the page.
    let before = h.state(cx);
    assert_eq!(before.page, (2, 4));

    h.edit(cx, titled("Two"));
    wait(cx, 100);
    assert_eq!(h.title(cx).as_deref(), Some("One"), "still typing");
    // A second edit starts the wait again.
    h.edit(cx, titled("Three"));
    wait(cx, 100);
    assert_eq!(h.title(cx).as_deref(), Some("One"), "still typing");
    assert!(h.state(cx).bitmaps > 0, "the old pages stand in");
    wait(cx, 60);
    assert_eq!(h.title(cx).as_deref(), Some("Three"));
    let after = h.state(cx);
    assert_eq!((after.page, after.scroll), (before.page, before.scroll));
    assert!(h.dirty(cx));
    assert_eq!(
        std::fs::read_to_string(&h.path).unwrap(),
        titled("One"),
        "not saved yet"
    );

    // In Source nothing is engraved; the pages catch up when they return.
    h.run(cx, Command::EditScoreSource);
    h.edit(cx, titled("Four"));
    wait(cx, 500);
    h.run(cx, Command::PreviewScore);
    wait(cx, 200);
    assert_eq!(h.title(cx).as_deref(), Some("Four"));
    assert_eq!(h.state(cx).page, (2, 4));

    // ⌘S and ⌘Z work from the pages, which have the focus in Preview.
    h.keys(cx, "cmd-s");
    assert_eq!(std::fs::read_to_string(&h.path).unwrap(), titled("Four"));
    assert!(!h.dirty(cx));
    h.keys(cx, "cmd-z");
    wait(cx, 200);
    assert_eq!(h.title(cx).as_deref(), Some("Three"));
    assert!(h.dirty(cx));
}

#[gpui::test]
fn half_typed_xml_never_loses_the_pages_or_the_place(cx: &mut TestAppContext) {
    if !engine() {
        return;
    }
    let h = open(cx, "hymn.xml", hymn().as_bytes());
    h.score(cx, ScoreCommand::ShowMeasure(34));
    h.run(cx, Command::SplitScore);
    wait(cx, 200);
    let before = h.state(cx);
    assert_eq!(before.page, (3, 4));

    // The root element is being retyped: no longer a score by its text.
    h.edit(cx, hymn().replacen("<score-partwise", "<score-part", 1));
    wait(cx, 200);
    let broken = h.state(cx);
    assert!(broken.stale && broken.page == before.page, "{broken:?}");
    assert_eq!(h.segment(cx), Some("Split"));

    // A draft with fewer pages, then all of them again.
    let short = hymn().replace("<print new-page=\"yes\"/>", "");
    h.edit(cx, short);
    wait(cx, 200);
    let fewer = h.state(cx);
    assert!(!fewer.stale && fewer.page.1 < 4, "{fewer:?}");
    h.edit(cx, hymn());
    wait(cx, 200);
    let after = h.state(cx);
    assert_eq!((after.page, after.scroll), (before.page, before.scroll));
}

#[gpui::test]
fn a_problem_leads_to_its_line(cx: &mut TestAppContext) {
    let h = open(cx, "hymn.musicxml", hymn().as_bytes());
    let view = h.view(cx);
    let line = hymn().split("<step>H").next().unwrap().lines().count();
    let targets = cx.update(|cx| view.read(cx).problem_targets_for_test());
    assert_eq!(targets, [Some(Command::ShowScoreSource(line))]);

    h.run(cx, Command::ShowScoreSource(line));
    wait(cx, 100);
    assert_eq!(h.segment(cx), Some("Edit"));
    let (row, scroll, focused) = h.cursor(cx);
    assert_eq!((row as usize + 1, focused), (line, true));
    assert!(scroll < 0., "the line is in view");

    // In Split it stays Split, and the pages show the measure too.
    h.run(cx, Command::SplitScore);
    wait(cx, 200);
    h.run(cx, Command::ShowScoreSource(3));
    h.run(cx, Command::ShowScoreSource(line));
    wait(cx, 100);
    assert_eq!(h.segment(cx), Some("Split"));
    let (row, _, focused) = h.cursor(cx);
    assert_eq!((row as usize + 1, focused), (line, true));
    if engine() {
        assert_eq!(h.state(cx).measure, Some(29));
    }
    // A line the draft no longer has is the last one, not a crash.
    h.run(cx, Command::ShowScoreSource(1_000_000));
}

/// The real button in the footer and the real row in the list.
#[gpui::test]
fn the_footer_list_is_clickable_in_split(cx: &mut TestAppContext) {
    if !engine() {
        return;
    }
    let h = open(cx, "hymn.musicxml", hymn().as_bytes());
    h.run(cx, Command::SplitScore);
    wait(cx, 200);
    let click = |cx: &mut TestAppContext, selector: &'static str, below: f32| {
        let mut window = gpui::VisualTestContext::from_window(h.window.into(), cx);
        let bounds = window.debug_bounds(selector).expect(selector);
        let at = gpui::point(
            bounds.left() + gpui::px(20.),
            bounds.top() + gpui::px(below),
        );
        window.simulate_click(at, gpui::Modifiers::default());
        cx.run_until_parked();
    };
    click(cx, "footer-action", 5.);
    assert!(h.state(cx).problems_open);
    click(cx, "score-problems", 40.);
    let line = hymn().split("<step>H").next().unwrap().lines().count();
    assert_eq!(h.cursor(cx).0 as usize + 1, line);
}

#[gpui::test]
fn a_draft_survives_a_restart_and_a_conflict(cx: &mut TestAppContext) {
    let draft = SCORE.replace("Evening Hymn", "Draft Hymn");
    let recovery = (draft.clone(), SCORE.to_owned());
    let h = open_with(
        cx,
        "hymn.musicxml",
        SCORE.as_bytes(),
        |path| {
            let mut session = omni_core::Session::default();
            let tab = session.current();
            let doc = session.create_document(path.to_owned());
            session.set_doc_recovery(doc, Some(recovery));
            session.set_tab_resource(tab, Resource::Editor(doc));
            session
        },
        false,
    );
    wait(cx, 200);
    assert_eq!(h.segment(cx), Some("Preview"), "scores reopen as pages");
    assert_eq!(h.title(cx).as_deref(), Some("Draft Hymn"));
    assert!(h.dirty(cx));

    // Someone else saved the file meanwhile: neither version is lost.
    let theirs = SCORE.replace("Evening Hymn", "Their Hymn");
    std::fs::write(&h.path, &theirs).unwrap();
    h.run(cx, Command::Save);
    assert_eq!(std::fs::read_to_string(&h.path).unwrap(), theirs);
    assert_eq!(h.text(cx), draft);
    assert!(h.dirty(cx));

    // Closing keeps asking, whichever view is shown.
    let tab = h.tab(cx);
    h.run(cx, Command::Close);
    assert!(cx.has_pending_prompt() || h.tab(cx) == tab);
    assert_eq!(h.text(cx), draft);
}

/// Text the editor cannot hold stays readable as pages.
#[gpui::test]
fn other_encodings_stay_read_only(cx: &mut TestAppContext) {
    let latin = SCORE.replace("Evening", "Évening");
    let latin = format!("<?xml version=\"1.0\" encoding=\"ISO-8859-1\"?>{latin}");
    let bytes: Vec<u8> = latin.chars().map(|c| c as u8).collect();
    let h = open(cx, "old.musicxml", &bytes);
    h.run(cx, Command::SplitScore);
    assert!(matches!(h.resource(cx), Resource::Media { .. }));
    assert_eq!(h.title(cx).as_deref(), Some("Évening Hymn"));
    assert_eq!(std::fs::read(&h.path).unwrap(), bytes);
}

#[gpui::test]
fn a_package_is_read_only_and_extracts_beside_itself(cx: &mut TestAppContext) {
    let h = open(cx, "hymn.mxl", &packed());
    let rows = h.palette(cx);
    assert!(rows.iter().any(|r| r == EXTRACT));
    assert!(!rows.iter().any(|r| SOURCE_ROWS.contains(&r.as_str())));
    assert_eq!(h.segment(cx), None);
    for command in [
        Command::SplitScore,
        Command::EditScoreSource,
        Command::ShowScoreSource(3),
    ] {
        h.run(cx, command);
        let resource = h.resource(cx);
        assert!(
            matches!(&resource, Resource::Media { state, .. } if state.kind() == ViewerKind::Score),
            "{command:?}: {resource:?}"
        );
    }
    let view = h.view(cx);
    let targets = cx.update(|cx| view.read(cx).problem_targets_for_test());
    let measure = score_command(ScoreCommand::ShowMeasure(1));
    assert_eq!(targets, [engine().then_some(measure)]);
    let menu = cx.update(|cx| format!("{:?}", view.read(cx).menu_for_test()));
    assert!(menu.contains(EXTRACT) && !menu.contains("Edit Score Source"));

    let taken = h.path.with_file_name("hymn.musicxml");
    std::fs::write(&taken, "mine").unwrap();
    h.run(cx, Command::ExtractScore);
    let copy = h.path.with_file_name("hymn-1.musicxml");
    assert_eq!(std::fs::read_to_string(copy).unwrap(), SCORE);
    assert_eq!(std::fs::read_to_string(taken).unwrap(), "mine");
    assert_eq!(std::fs::read(&h.path).unwrap(), packed());
}

/// Score verbs reach the pages of a document, and only while they show.
#[gpui::test]
fn page_commands_work_beside_the_source(cx: &mut TestAppContext) {
    if !engine() {
        return;
    }
    let h = open(cx, "hymn.musicxml", hymn().as_bytes());
    h.run(cx, Command::SplitScore);
    wait(cx, 200);
    assert_eq!(h.score(cx, ScoreCommand::ShowMeasure(33)).page.0, 3);
    assert_eq!(h.score(cx, ScoreCommand::PreviousPage).page.0, 2);
    let toggle = "Toggle Score Problems".to_owned();
    assert!(h.palette(cx).contains(&toggle));
    h.run(cx, Command::PreviewScore);
    assert_eq!(h.keys(cx, "pageup").page.0, 1, "the pages have the focus");
    h.run(cx, Command::EditScoreSource);
    assert!(!h.palette(cx).contains(&toggle));
}
