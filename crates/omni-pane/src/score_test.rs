//! Windowed tests for the Score tab (#667): routing, footer, Inspector and
//! sessions that saved a packed score as an archive.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use gpui::{AppContext as _, Entity, TestAppContext};
use gpui_component::Root;
use omni_core::{Resource, Store, ViewerKind};

use crate::tab_view::TabView;
use crate::{Database, Preferences, Workspace};

const SCORE: &str = r#"<score-partwise version="4.0">
<work><work-title>Evening Hymn</work-title></work>
<identification><creator type="composer">A. Composer</creator></identification>
<part-list><score-part id="P1"><part-name>Soprano</part-name></score-part></part-list>
<part id="P1"><measure number="1"><attributes><divisions>1</divisions>
<key><fifths>-1</fifths></key><time><beats>4</beats><beat-type>4</beat-type></time></attributes>
<note><pitch><step>F</step><octave>4</octave></pitch><duration>4</duration></note></measure>
<measure number="2">
<note><pitch><step>H</step><octave>4</octave></pitch><duration>4</duration></note></measure></part>
</score-partwise>"#;

fn packed() -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    zip.start_file("score.xml", zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(SCORE.as_bytes()).unwrap();
    zip.finish().unwrap().into_inner()
}

struct Harness {
    workspace: Entity<Workspace>,
    path: PathBuf,
    _dir: tempfile::TempDir,
}

fn open(cx: &mut TestAppContext, name: &str, bytes: &[u8]) -> Harness {
    open_with(cx, name, bytes, |_| omni_core::Session::default(), true)
}

fn open_with(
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
    cx.add_window(|window, cx| {
        let entity = cx.new(|cx| Workspace::new(1, session, paths, window, cx));
        workspace = Some(entity.clone());
        Root::new(entity, window, cx)
    });
    cx.run_until_parked();
    Harness {
        workspace: workspace.unwrap(),
        path,
        _dir: dir,
    }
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

#[gpui::test]
fn plain_and_packed_scores_open_in_the_score_tab(cx: &mut TestAppContext) {
    for (name, bytes, format) in [
        ("hymn.musicxml", SCORE.as_bytes().to_vec(), "MusicXML"),
        ("hymn.xml", SCORE.as_bytes().to_vec(), "MusicXML"),
        ("hymn.mxl", packed(), "MXL"),
    ] {
        let h = open(cx, name, &bytes);
        let (left, right, rows) = shown(&h, cx);
        assert_eq!(left, "1 part · 2 measures · ⚠ 1 problem", "{name}");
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
    assert_eq!(left, "1 part · 1 measure · ⚠ 1 problem");

    let h = open(cx, "junk.musicxml", b"not a score");
    let (left, _, _) = shown(&h, cx);
    assert_eq!(left, "⚠ 1 problem");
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
