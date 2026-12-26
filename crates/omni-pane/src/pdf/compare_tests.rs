//! Compare PDF tab (#599) over a real `Workspace` window and PDFium worker.
//! Tests skip without the engine.

use super::{CompareView, ensure_engine};
use crate::commands::Command;
use crate::presets_test::{Harness, harness};
use crate::tab_view::TabView;
use crate::viewer_commands::{CompareCommand, PdfCommand, ViewerCommand};
use gpui::{Entity, TestAppContext};
use lopdf::{Document, Object, Stream, dictionary};
use std::fs;

/// One page per entry, each line of text on its own row.
pub(crate) fn text_pdf(pages: &[&str]) -> Vec<u8> {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font = doc.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
    });
    let kids: Vec<Object> = pages
        .iter()
        .map(|text| {
            let body: String = text
                .lines()
                .enumerate()
                .map(|(i, line)| format!("BT /F1 12 Tf 40 {} Td ({line}) Tj ET\n", 740 - i * 20))
                .collect();
            let content = doc.add_object(Stream::new(dictionary! {}, body.into_bytes()));
            doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                "Resources" => dictionary! { "Font" => dictionary! { "F1" => font } },
                "Contents" => content,
            })
            .into()
        })
        .collect();
    let count = kids.len() as i64;
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => count }),
    );
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog);
    let mut out = Vec::new();
    doc.save_to(&mut out).unwrap();
    out
}

pub(crate) fn wait(cx: &mut TestAppContext, mut done: impl FnMut(&mut TestAppContext) -> bool) {
    for _ in 0..1000 {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("timed out");
}

/// A window with the Compare tab open over `a` and `b`.
pub(crate) fn open(
    cx: &mut TestAppContext,
    a: &[u8],
    b: &[u8],
) -> Option<(Harness, Entity<CompareView>)> {
    ensure_engine().ok()?;
    let h = harness(cx, &["start.png"], None);
    let paths = [h.file("a.pdf"), h.file("b.pdf")];
    fs::write(&paths[0], a).unwrap();
    fs::write(&paths[1], b).unwrap();
    let view = h.with(cx, |ws, w, cx| {
        ws.run_with_targets(Command::ComparePdfs, Some(paths.to_vec()), w, cx);
        match ws.views.get(&ws.state.current()) {
            Some(TabView::Compare(view)) => view.clone(),
            _ => panic!("no Compare tab"),
        }
    });
    Some((h, view))
}

fn run(h: &Harness, cx: &mut TestAppContext, command: CompareCommand) {
    h.with(cx, |ws, w, cx| {
        ws.run(Command::Viewer(ViewerCommand::Compare(command)), w, cx)
    });
}

const FIRST: &str = "The buyer agrees to purchase the property from the seller";
const SECOND: &str = "The price is ten thousand dollars payable on delivery";
const EXTRA: &str = "Appendix listing fixtures furniture and included appliances";

#[gpui::test]
fn changes_are_listed_stepped_through_and_exported(cx: &mut TestAppContext) {
    let second = "The price is twelve thousand dollars payable on delivery";
    let a = text_pdf(&[FIRST, SECOND]);
    let b = text_pdf(&[FIRST, EXTRA, second]);
    let Some((h, view)) = open(cx, &a, &b) else {
        return;
    };
    wait(cx, |cx| {
        view.read_with(cx, |v, _| v.result_for_test().is_some())
    });
    let found = view.read_with(cx, |v, _| v.result_for_test().unwrap());
    assert_eq!(found.counts(), (1, 0, 1), "{:?}", found.changes);
    assert!(found.changes[0].whole_page);
    assert_eq!(found.changes[1].location(), "p. 2 → 3");
    assert!(!found.changes[1].rects_a.is_empty() && !found.changes[1].rects_b.is_empty());
    assert!(h.drawn(cx, "compare-pages"));
    assert!(h.drawn(cx, "compare-change-1"));

    run(&h, cx, CompareCommand::NextChange);
    let (first, top) = view.read_with(cx, |v, _| v.current_for_test());
    run(&h, cx, CompareCommand::NextChange);
    let (second_at, lower) = view.read_with(cx, |v, _| v.current_for_test());
    assert_eq!((first, second_at), (Some(0), Some(1)));
    assert!(lower > top, "{lower} {top}");
    run(&h, cx, CompareCommand::PreviousChange);
    assert_eq!(view.read_with(cx, |v, _| v.current_for_test().0), Some(0));

    let report = h.file("report.md");
    view.update(cx, |v, cx| v.export_to(report.clone(), cx));
    wait(cx, |_| report.exists());
    let written = fs::read_to_string(&report).unwrap();
    assert!(written.contains("B page 2 (inserted page)"), "{written}");
    assert!(written.contains("Changed: ten → twelve"), "{written}");
    fs::write(&report, "mine").unwrap();
    view.update(cx, |v, cx| v.export_to(report.clone(), cx));
    cx.run_until_parked();
    assert_eq!(fs::read_to_string(&report).unwrap(), "mine");
    // Neither document was touched.
    assert_eq!(fs::read(h.file("a.pdf")).unwrap(), a);
    assert_eq!(fs::read(h.file("b.pdf")).unwrap(), b);
}

#[gpui::test]
fn each_side_reports_its_own_failure_and_a_locked_one_unlocks(cx: &mut TestAppContext) {
    let locked =
        omni_core::pdf_permissions::PermissionPlan::new("open".into(), "owner".into(), [true; 5])
            .unwrap()
            .apply(&text_pdf(&[FIRST]), None)
            .unwrap();
    let Some((h, view)) = open(cx, &locked, b"not a pdf") else {
        return;
    };
    let sides = |cx: &mut TestAppContext| view.read_with(cx, |v, _| v.sides_for_test());
    wait(cx, |cx| !sides(cx).contains(&"loading".to_owned()));
    assert_eq!(sides(cx), ["locked", "Invalid or corrupt PDF format"]);
    assert!(h.drawn(cx, "compare-notice-A"));
    assert!(h.drawn(cx, "compare-notice-B"));
    h.with(cx, |_, w, cx| {
        view.update(cx, |v, cx| v.unlock_for_test(0, "open", w, cx))
    });
    wait(cx, |cx| sides(cx)[0] == "ready");
    assert!(view.read_with(cx, |v, _| v.result_for_test().is_none()));
}

#[gpui::test]
fn the_tab_names_both_documents(cx: &mut TestAppContext) {
    let Some((h, _)) = open(cx, &text_pdf(&["one"]), &text_pdf(&["two"])) else {
        return;
    };
    let title = h.with(cx, |ws, _, cx| ws.title(ws.state.current(), cx));
    assert_eq!(title, "a.pdf ↔ b.pdf");
}

#[gpui::test]
fn compare_verbs_are_offered_where_they_apply(cx: &mut TestAppContext) {
    let h = harness(cx, &["start.png"], None);
    for name in ["a.pdf", "b.pdf", "c.pdf"] {
        fs::write(h.file(name), text_pdf(&[FIRST])).unwrap();
    }
    let pdfs = [h.file("a.pdf"), h.file("b.pdf"), h.file("c.pdf")];
    assert!(omni_core::pdf_compare::selection_applicable(&pdfs[..2]));
    assert!(!omni_core::pdf_compare::selection_applicable(&pdfs));
    assert!(!omni_core::pdf_compare::selection_applicable(&pdfs[..1]));
    let labels = |cx: &mut TestAppContext| {
        h.with(cx, |ws, w, cx| {
            ws.palette_matches(w, cx)
                .into_iter()
                .map(|(label, _)| label)
                .collect::<Vec<_>>()
        })
    };
    assert!(!labels(cx).contains(&"Next Change".to_owned()));
    let menu = crate::command_registry::PALETTE_COMMANDS;
    assert!(menu.iter().any(|s| s.label == "Compare with Another PDF…"
        && s.command == Command::Viewer(ViewerCommand::Pdf(PdfCommand::CompareWithPdf))));
}

#[gpui::test]
fn overlay_reports_each_pairs_changed_pixels(cx: &mut TestAppContext) {
    let a = text_pdf(&[FIRST, SECOND]);
    let b = text_pdf(&[
        FIRST,
        "The price is nine thousand dollars payable on delivery",
    ]);
    let Some((h, view)) = open(cx, &a, &b) else {
        return;
    };
    wait(cx, |cx| {
        view.read_with(cx, |v, _| v.result_for_test().is_some())
    });
    run(&h, cx, CompareCommand::ShowOverlay);
    let ratios = |cx: &mut TestAppContext| view.read_with(cx, |v, _| v.overlays_for_test());
    // Only rows near the viewport are composited, so go to the change.
    h.drawn(cx, "compare-pane-0");
    run(&h, cx, CompareCommand::NextChange);
    wait(cx, |cx| {
        h.drawn(cx, "compare-pane-0");
        ratios(cx).len() == 2
    });
    let found = ratios(cx);
    assert_eq!(found[&0], 0.);
    assert!(found[&1] > 0. && found[&1] < 0.05, "{found:?}");
    // The slider and the diff-only switch redraw without changing the measure.
    view.update(cx, |v, cx| v.set_blend_for_test(0., cx));
    run(&h, cx, CompareCommand::ToggleDiffsOnly);
    h.drawn(cx, "compare-pane-0");
    cx.run_until_parked();
    assert_eq!(ratios(cx), found);

    let report = h.file("visual.txt");
    view.update(cx, |v, cx| v.export_to(report.clone(), cx));
    wait(cx, |_| report.exists());
    let written = fs::read_to_string(&report).unwrap();
    assert!(written.contains("Visual differences"), "{written}");
    assert!(written.contains("- A page 2 / B page 2: "), "{written}");
    assert!(!written.contains("- A page 1 / B page 1"), "{written}");
}

#[gpui::test]
fn side_by_side_stays_locked_until_unlocked_and_takes_an_offset(cx: &mut TestAppContext) {
    let a = text_pdf(&[FIRST, SECOND, FIRST]);
    let b = text_pdf(&[EXTRA, FIRST, SECOND, FIRST]);
    let Some((h, view)) = open(cx, &a, &b) else {
        return;
    };
    wait(cx, |cx| {
        view.read_with(cx, |v, _| v.result_for_test().is_some())
    });
    run(&h, cx, CompareCommand::ShowSideBySide);
    let pairs = |cx: &mut TestAppContext| view.read_with(cx, |v, _| v.pairs_for_test());
    assert_eq!(pairs(cx)[0], (Some(0), Some(0)));
    assert_eq!(pairs(cx)[3], (None, Some(3)));
    run(&h, cx, CompareCommand::OffsetLater);
    assert_eq!(pairs(cx)[0], (None, Some(0)));
    assert_eq!(pairs(cx)[1], (Some(0), Some(1)));

    h.drawn(cx, "compare-pane-0");
    let offsets = |cx: &mut TestAppContext| view.read_with(cx, |v, _| v.offsets_for_test());
    run(&h, cx, CompareCommand::NextPage);
    let (locked, _) = offsets(cx);
    assert!(locked > 0.);
    assert!(!h.drawn(cx, "compare-pane-1"));

    run(&h, cx, CompareCommand::ToggleScrollLock);
    assert!(h.drawn(cx, "compare-pane-1"));
    let (a_before, b_before) = offsets(cx);
    assert_eq!(a_before, b_before);
    // Scrolling one side alone leaves the other where it was.
    view.update(cx, |v, _| v.scroll_b_for_test(0.));
    assert_eq!(offsets(cx), (a_before, 0.));
    // Locked again, a page step moves the shared view only.
    run(&h, cx, CompareCommand::ToggleScrollLock);
    run(&h, cx, CompareCommand::NextPage);
    let (a_after, b_after) = offsets(cx);
    assert!(a_after > a_before);
    assert_eq!(b_after, 0.);
}
