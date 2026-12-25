//! Windowed tests for transposing a score, taking a part out of it and
//! moving SATB between two staves and four (#672). The music itself is
//! tested in `omni_core::score`.

use crate::text_input::SetText as _;
use gpui::TestAppContext;
use omni_core::score::{read, source_of};

use crate::commands::{Command, Overlay};
use crate::score_test::{Harness, SCORE, engine, hymn, open, packed};

const ROWS: [&str; 4] = [
    "Transpose Score…",
    "Extract Part…",
    "Explode SATB to Four Staves",
    "Implode SATB to Two Staves",
];

fn palette(h: &Harness, cx: &mut TestAppContext) -> Vec<(String, Command)> {
    h.window
        .update(cx, |_, window, cx| {
            h.workspace.read(cx).palette_matches(window, cx)
        })
        .unwrap()
}

/// Type into the open palette and take the first row.
fn choose(h: &Harness, cx: &mut TestAppContext, text: &str) -> String {
    h.window
        .update(cx, |_, window, cx| {
            let ws = h.workspace.read(cx);
            let Some(Overlay::Palette { input, .. }) = ws.overlay() else {
                panic!("the palette is closed");
            };
            let input = input.clone();
            input.update(cx, |input, cx| {
                let value = format!("{}{text}", input.value());
                input.set_text(value, window, cx);
            });
        })
        .unwrap();
    // Setting a value is silent; typing is not.
    h.workspace.update(cx, |ws, cx| {
        if let Some(Overlay::Palette { input, palette, .. }) = ws.overlay_mut() {
            let value = input.read(cx).value().to_string();
            palette.set_query(&value);
        }
    });
    let (label, command) = palette(h, cx).first().expect("no rows").clone();
    h.run(cx, command);
    label
}

fn sibling(h: &Harness, name: &str) -> String {
    source_of(&h.path.with_file_name(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
}

#[gpui::test]
fn every_transform_is_in_the_palette_the_menus_and_only_for_scores(cx: &mut TestAppContext) {
    for (name, bytes) in [("hymn.xml", hymn().into_bytes()), ("hymn.mxl", packed())] {
        let h = open(cx, name, &bytes);
        let rows = palette(&h, cx);
        let exports = h
            .window
            .update(cx, |_, window, cx| {
                h.workspace.read(cx).export_rows(window, cx)
            })
            .unwrap();
        let view = h.view(cx);
        let menu = cx.update(|cx| format!("{:?}", view.read(cx).menu_for_test()));
        for row in ROWS {
            assert!(rows.iter().any(|(label, _)| label == row), "{name} {row}");
            assert!(exports.iter().any(|(label, _)| *label == row), "{row}");
            assert!(menu.contains(&format!("\"{row}\"")), "{name} {row}");
        }
    }
    let h = open(cx, "pom.xml", b"<project/>");
    assert!(
        palette(&h, cx)
            .iter()
            .all(|(l, _)| !ROWS.contains(&l.as_str()))
    );
    h.run(cx, Command::ImplodeScore);
    assert_eq!(
        std::fs::read_dir(h.path.parent().unwrap()).unwrap().count(),
        1
    );
}

#[gpui::test]
fn choosing_an_interval_or_a_part_writes_a_sibling(cx: &mut TestAppContext) {
    // The hymn has a bad note in its bass, which only transposing minds.
    let source = hymn().replace("<step>H</step>", "<step>F</step>");
    let h = open(cx, "hymn.musicxml", source.as_bytes());
    std::fs::write(h.path.with_file_name("hymn-G.musicxml"), "mine").unwrap();
    h.run(cx, Command::TransposeScore);
    assert_eq!(palette(&h, cx).len(), 24);
    let label = choose(&h, cx, "up 2 ");
    assert_eq!(label, "Up 2 semitones, major second → G major");
    assert_eq!(
        std::fs::read_to_string(h.path.with_file_name("hymn-G.musicxml")).unwrap(),
        "mine"
    );
    let up = sibling(&h, "hymn-G-1.musicxml");
    assert_eq!(read(&up).score.measures[0].key.unwrap().fifths, 1);

    h.run(cx, Command::ExtractScorePart);
    let names: Vec<_> = palette(&h, cx).into_iter().map(|row| row.0).collect();
    assert_eq!(names, ["Soprano", "Alto", "Tenor", "Bass"]);
    assert_eq!(choose(&h, cx, "ten"), "Tenor");
    assert_eq!(
        read(&sibling(&h, "hymn-tenor.musicxml")).score.parts.len(),
        1
    );

    h.run(cx, Command::ImplodeScore);
    assert_eq!(
        read(&sibling(&h, "hymn-closed.musicxml")).score.parts.len(),
        2
    );
    assert_eq!(std::fs::read_to_string(&h.path).unwrap(), source);
}

/// The engraver takes what the transforms write, both ways.
#[gpui::test]
fn transformed_scores_engrave(cx: &mut TestAppContext) {
    if !engine() {
        return;
    }
    let source = hymn().replace("<step>H</step>", "<step>F</step>");
    let h = open(cx, "hymn.musicxml", source.as_bytes());
    h.run(cx, Command::ImplodeScore);
    let closed = sibling(&h, "hymn-closed.musicxml");
    let h = open(cx, "closed.musicxml", closed.as_bytes());
    assert!(h.state(cx).page.1 >= 1);
    let view = h.view(cx);
    assert_eq!(cx.update(|cx| view.read(cx).problems_for_test()), []);
    h.run(cx, Command::ExplodeScore);
    let again = sibling(&h, "closed-open.musicxml");
    let h = open(cx, "open.musicxml", again.as_bytes());
    assert!(h.state(cx).page.1 >= 1);
    let view = h.view(cx);
    assert_eq!(cx.update(|cx| view.read(cx).problems_for_test()), []);
}

#[gpui::test]
fn a_document_is_transformed_from_its_draft(cx: &mut TestAppContext) {
    let source = SCORE.replace("<step>H</step>", "<step>G</step>");
    let h = open(cx, "hymn.musicxml", source.as_bytes());
    h.run(cx, Command::EditScoreSource);
    let draft = source.replace("Evening Hymn", "Draft Hymn");
    let tab = cx.update(|cx| h.workspace.read(cx).state.current());
    let omni_core::Resource::Editor(doc) =
        cx.update(|cx| h.workspace.read(cx).state.tabs()[&tab].resource.clone())
    else {
        panic!("not a document");
    };
    h.window
        .update(cx, |_, window, cx| {
            h.workspace.update(cx, |ws, cx| {
                assert!(ws.rewrite_editor_buffer(doc, draft.clone(), window, cx));
            })
        })
        .unwrap();
    cx.run_until_parked();
    // The pages are hidden, and the parts still known.
    h.run(cx, Command::ExtractScorePart);
    assert_eq!(choose(&h, cx, ""), "Soprano");
    assert!(sibling(&h, "hymn-soprano.musicxml").contains("Draft Hymn"));
    h.run(cx, Command::TransposeScoreBy(-2));
    assert!(sibling(&h, "hymn-Eb.musicxml").contains("Draft Hymn"));
    assert_eq!(
        std::fs::read_to_string(&h.path).unwrap(),
        source,
        "not saved"
    );
    cx.update(|cx| {
        let ws = h.workspace.read(cx);
        assert_eq!(ws.buffers.text(doc), Some(draft.as_str()));
        assert!(ws.dirty(tab, cx));
    });
}
