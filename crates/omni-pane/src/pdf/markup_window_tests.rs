//! Windowed tests for the canvas markup primitives (#443): the real window
//! and pdfium worker, save and reopen, and keyboard isolation while typing
//! in a text box. Tests skip when the engine dylib is absent.

use super::PdfView;
use super::form_window_tests::{Harness, build_form_test_pdf};
use crate::viewer_commands::PdfCommand;
use gpui::TestAppContext;
use omni_core::pdf_markup::{
    CanvasShape, DEFAULT_COLOR, ShapeGeometry, ShapeKind, ShapeStyle, baked_object_count,
};
use pdfium_render::prelude::PdfPageObjectsCommon as _;

const KINDS: [ShapeKind; 8] = [
    ShapeKind::Rectangle,
    ShapeKind::Arrow,
    ShapeKind::Polygon,
    ShapeKind::Star,
    ShapeKind::Bubble,
    ShapeKind::Text,
    ShapeKind::Loupe,
    ShapeKind::Oval,
];

fn shape(kind: ShapeKind, slot: usize) -> CanvasShape {
    let x = 0.1 + 0.1 * (slot % 4) as f64;
    let y = 0.2 + 0.2 * (slot / 4) as f64;
    CanvasShape {
        kind,
        color: DEFAULT_COLOR,
        geometry: if kind == ShapeKind::Polygon {
            ShapeGeometry::Ink {
                points: vec![(x, y), (x + 0.08, y), (x + 0.04, y + 0.1)],
            }
        } else {
            ShapeGeometry::Corners {
                from: (x, y),
                to: (x + 0.3, y + 0.15),
            }
        },
        style: ShapeStyle::for_kind(kind),
        text: if kind == ShapeKind::Text {
            "Read\nthis".to_owned()
        } else {
            String::new()
        },
    }
}

fn idle(view: &PdfView) -> bool {
    !view.page_mutation && !view.is_saving() && view.form_queue.is_empty()
}

/// Page objects in the saved file, as pdfium counts them.
fn saved_objects(h: &mut Harness) -> usize {
    let path = h.path.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    h.read(|view| {
        view.doc
            .as_ref()
            .expect("open document")
            .worker
            .tx
            .send(super::WorkerReq::OnEngine(Box::new(move |pdfium| {
                let doc = pdfium.load_pdf_from_file(&path, None).expect("saved PDF");
                let count = doc.pages().get(0).expect("page").objects().len();
                let _ = tx.send(usize::from(count));
            })))
            .ok()
            .expect("worker");
    });
    rx.recv().expect("count")
}

fn save(h: &mut Harness) {
    h.update(|view, _, cx| view.save_edits(cx).detach());
    h.settle(|view| idle(view) && !view.is_dirty());
}

fn reopen(h: &mut Harness) {
    h.update(|view, window, cx| view.reload(window, cx));
    h.settle(|view| view.probed && !view.page_sizes.is_empty() && view.doc.is_some());
}

fn shapes(h: &mut Harness) -> Vec<CanvasShape> {
    h.read(|view| view.shape_list(0))
}

#[gpui::test]
fn every_primitive_saves_reopens_and_stays_editable(cx: &mut TestAppContext) {
    let Some(mut h) = Harness::open(cx, "primitives", &build_form_test_pdf()) else {
        return;
    };
    let original = saved_objects(&mut h);
    for (slot, kind) in KINDS.into_iter().enumerate() {
        h.update(|view, window, cx| view.add_shape(0, shape(kind, slot), window, cx));
        h.settle(idle);
        h.update(|view, _, cx| view.close_shape_text(cx));
    }
    let added = shapes(&mut h);
    assert_eq!(added.len(), KINDS.len());
    let baked = |shapes: &[CanvasShape]| {
        shapes
            .iter()
            .map(|shape| baked_object_count(shape, 612., 792.))
            .sum::<usize>()
    };
    save(&mut h);
    assert_eq!(saved_objects(&mut h), original + baked(&added));

    reopen(&mut h);
    assert_eq!(shapes(&mut h), added, "the model comes back");
    assert!(!h.read(|view| view.is_dirty()), "restoring is not an edit");
    assert!(!h.read(|view| view.can_undo()));

    // Move the text box, then delete the loupe: the bake replaces itself.
    h.update(|view, window, cx| {
        view.selected_shape = Some((0, 5));
        view.restyle_selected_shape(|shape| shape.moved(0.05, 0.05), window, cx);
    });
    h.settle(idle);
    h.update(|view, window, cx| {
        view.selected_shape = Some((0, 6));
        view.apply_pdf_command(PdfCommand::DeletePages, window, cx);
    });
    h.settle(idle);
    assert_eq!(h.read(|view| view.session.page_count()), 1);
    let edited = shapes(&mut h);
    assert_eq!(edited.len(), KINDS.len() - 1);
    save(&mut h);
    assert_eq!(saved_objects(&mut h), original + baked(&edited));

    // A turned page keeps its shapes on their content, and editing after
    // the turn still replaces exactly what was baked.
    h.update(|view, window, cx| view.apply_pdf_command(PdfCommand::RotatePagesRight, window, cx));
    h.settle(idle);
    assert_eq!(shapes(&mut h)[0], edited[0].turned(1));
    save(&mut h);
    reopen(&mut h);
    assert_eq!(shapes(&mut h).len(), edited.len());
    while !shapes(&mut h).is_empty() {
        h.update(|view, window, cx| view.delete_shape(0, 0, window, cx));
        h.settle(idle);
    }
    save(&mut h);
    assert_eq!(saved_objects(&mut h), original);
}

#[gpui::test]
fn typing_in_a_text_box_stays_in_the_box(cx: &mut TestAppContext) {
    let Some(mut h) = Harness::open(cx, "textbox", &build_form_test_pdf()) else {
        return;
    };
    let mut blank = shape(ShapeKind::Text, 0);
    blank.text = omni_core::pdf_markup::PLACEHOLDER_TEXT.to_owned();
    h.update(|view, window, cx| view.add_shape(0, blank, window, cx));
    h.settle(idle);
    assert!(h.read(|view| view.shape_text_editing.is_some()));

    h.type_text("abc");
    assert!(h.read(|view| view.is_dirty()), "a draft is unsaved content");
    h.keys("space backspace left right cmd-a");
    h.type_text("Fresh");
    h.keys("enter");
    h.type_text("words");
    h.keys("cmd-c cmd-v cmd-z");
    assert_eq!(h.read(|view| view.current_page), 0);
    assert_eq!(shapes(&mut h).len(), 1, "no key reached the page");

    h.keys("cmd-a");
    h.type_text("Fresh");
    h.keys("enter");
    h.type_text("words");
    h.keys("cmd-enter");
    assert_eq!(h.read(|view| view.shape_text_editing), None);
    let words = shapes(&mut h)[0].text.clone();
    assert!(words.starts_with("Fresh\n"), "{words:?}");

    // Saving with the editor open puts the typed words in the file.
    h.update(|view, window, cx| view.begin_shape_text_edit(0, 0, window, cx));
    h.keys("cmd-a");
    h.type_text("Saved while typing");
    save(&mut h);
    reopen(&mut h);
    assert_eq!(shapes(&mut h)[0].text, "Saved while typing");

    // Words the built-in font cannot draw stay in the editor.
    h.update(|view, window, cx| view.begin_shape_text_edit(0, 0, window, cx));
    h.keys("cmd-a");
    h.type_text("日本");
    h.keys("cmd-enter");
    assert!(h.read(|view| view.shape_text_editing.is_some()));
    h.keys("escape");
    assert_eq!(h.read(|view| view.shape_text_editing), None);
    assert_eq!(shapes(&mut h)[0].text, "Saved while typing");
}

#[gpui::test]
fn polygon_clicks_and_smart_sketches_commit_shapes(cx: &mut TestAppContext) {
    let Some(mut h) = Harness::open(cx, "polygon", &build_form_test_pdf()) else {
        return;
    };
    h.update(|view, window, cx| {
        view.apply_pdf_command(PdfCommand::DrawPolygon, window, cx);
        view.poly_points = vec![(0, (0.1, 0.1)), (0, (0.4, 0.1)), (0, (0.25, 0.4))];
    });
    h.keys("enter");
    h.settle(idle);
    assert_eq!(shapes(&mut h)[0].kind, ShapeKind::Polygon);
    assert!(h.read(|view| view.draw_tool == Some(ShapeKind::Polygon)));
    h.update(|view, window, cx| {
        view.apply_pdf_command(PdfCommand::ToggleSmartShapes, window, cx);
        view.apply_pdf_command(PdfCommand::DrawInk, window, cx);
        let mut draft = omni_core::pdf_markup::ShapeDraft::begin(ShapeKind::Ink);
        draft.press((0.2, 0.6));
        for step in 1..=20 {
            draft.drag((0.2 + 0.02 * f64::from(step), 0.6));
        }
        view.draw_draft = Some((0, draft));
        view.draw_release(window, cx);
    });
    h.settle(idle);
    assert_eq!(shapes(&mut h)[1].kind, ShapeKind::Line);
}
