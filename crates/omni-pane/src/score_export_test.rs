//! Windowed tests for exporting a score (#670). PDF and MIDI need the
//! engraving library from `scripts/fetch-verovio.sh` and pass without it.

use std::path::Path;

use gpui::TestAppContext;

use crate::commands::Command;
use crate::score_test::{Harness, SCORE, engine, hymn, open, packed};

const PDF: &str = "Export Score as PDF";
const MIDI: &str = "Export Score as MIDI";
const MXL: &str = "Export Score as .mxl";

/// The export commands the palette, File > Export and the pages' menu offer.
fn offered(h: &Harness, cx: &mut TestAppContext) -> [Vec<&'static str>; 3] {
    let (palette, menu_bar) = h
        .window
        .update(cx, |_, window, cx| {
            let ws = h.workspace.read(cx);
            let rows = ws.palette_matches(window, cx);
            let palette: Vec<String> = rows.into_iter().map(|row| row.0).collect();
            let exports = ws.export_rows(window, cx);
            (palette, exports.into_iter().map(|row| row.0).collect())
        })
        .unwrap();
    let menu_bar: Vec<&str> = menu_bar;
    let view = h.view(cx);
    let menu = cx.update(|cx| format!("{:?}", view.read(cx).menu_for_test()));
    let all = [PDF, MIDI, MXL];
    [
        all.into_iter()
            .filter(|label| palette.iter().any(|row| row == label))
            .collect(),
        all.into_iter()
            .filter(|label| menu_bar.contains(label))
            .collect(),
        all.into_iter()
            .filter(|label| menu.contains(&format!("\"{label}\"")))
            .collect(),
    ]
}

fn pdf_pages(path: &Path) -> usize {
    let bytes = std::fs::read(path).unwrap();
    omni_core::pdf_assembly::Source::load(&bytes)
        .unwrap()
        .page_count()
}

#[gpui::test]
fn a_score_exports_to_numbered_siblings(cx: &mut TestAppContext) {
    let h = open(cx, "hymn.musicxml", hymn().as_bytes());
    for rows in offered(&h, cx) {
        assert_eq!(rows, [PDF, MIDI, MXL]);
    }
    let sibling = |name: &str| h.path.with_file_name(name);

    std::fs::write(sibling("hymn.mxl"), "mine").unwrap();
    h.run(cx, Command::ExportScoreMxl);
    assert_eq!(
        std::fs::read_to_string(sibling("hymn.mxl")).unwrap(),
        "mine"
    );
    let copy = sibling("hymn-1.mxl");
    assert_eq!(omni_core::score::source_of(&copy).unwrap(), hymn());

    if !engine() {
        return;
    }
    for name in ["hymn.pdf", "hymn.mid"] {
        std::fs::write(sibling(name), "mine").unwrap();
    }
    h.run(cx, Command::ExportScorePdf);
    h.run(cx, Command::ExportScoreMidi);
    let pages = h.state(cx).page.1;
    assert!(pages > 1);
    assert_eq!(pdf_pages(&sibling("hymn-1.pdf")), pages);
    let midi = std::fs::read(sibling("hymn-1.mid")).unwrap();
    assert!(midi.starts_with(b"MThd"));
    for name in ["hymn.pdf", "hymn.mid"] {
        assert_eq!(std::fs::read_to_string(sibling(name)).unwrap(), "mine");
    }
    assert_eq!(std::fs::read_to_string(&h.path).unwrap(), hymn());
}

/// The exports of a document are of its text, in every view.
#[gpui::test]
fn a_document_exports_its_draft(cx: &mut TestAppContext) {
    let h = open(cx, "hymn.musicxml", SCORE.as_bytes());
    h.run(cx, Command::EditScoreSource);
    let draft = SCORE.replace("Evening Hymn", "Draft Hymn");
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

    h.run(cx, Command::ExportScoreMxl);
    let copy = h.path.with_file_name("hymn.mxl");
    assert_eq!(omni_core::score::source_of(&copy).unwrap(), draft);
    assert_eq!(std::fs::read_to_string(&h.path).unwrap(), SCORE);

    if engine() {
        h.run(cx, Command::ExportScorePdf);
        assert_eq!(pdf_pages(&h.path.with_file_name("hymn.pdf")), 1);
    }
}

/// A package converts to text by extracting; it cannot be packed again.
#[gpui::test]
fn a_package_exports_pages_and_sound(cx: &mut TestAppContext) {
    let h = open(cx, "hymn.mxl", &packed());
    for rows in offered(&h, cx) {
        assert_eq!(rows, [PDF, MIDI]);
    }
    if !engine() {
        return;
    }
    h.run(cx, Command::ExportScoreMidi);
    let midi = std::fs::read(h.path.with_file_name("hymn.mid")).unwrap();
    assert!(midi.starts_with(b"MThd"));
}
