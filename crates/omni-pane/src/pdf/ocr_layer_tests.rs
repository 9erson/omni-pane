//! The searchable-PDF text layer (#584), read back through PDFium.

use super::WorkerReq;
use super::form_window_tests::{Harness, build_form_test_pdf};
use super::stamp::tests::rotated_pages;
use gpui::TestAppContext;
use omni_core::pdf_ocr::{Span, add_text_layer};
use pdfium_render::prelude::*;

const TEXT: &str = "café naïve — € “quoted” Привет Ελλάδα 中文 かな 한글";

struct Seen {
    text: String,
    found: bool,
    /// Union of the glyph boxes in PDF user space: left, bottom, right, top.
    bounds: [f64; 4],
    inked: bool,
}

fn inspect(h: &mut Harness, bytes: Vec<u8>) -> Vec<Seen> {
    let (tx, rx) = std::sync::mpsc::channel();
    h.read(|view| {
        view.doc
            .as_ref()
            .expect("open document")
            .tx
            .send(WorkerReq::OnEngine(Box::new(move |pdfium| {
                let doc = pdfium.load_pdf_from_byte_vec(bytes, None).expect("PDF");
                let seen: Vec<_> = (0..doc.pages().len())
                    .map(|index| {
                        let page = doc.pages().get(index).expect("page");
                        let (w, h) = (page.width().value as u32, page.height().value as u32);
                        let text = page.text().expect("text");
                        let mut bounds = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
                        let mut all = String::new();
                        for c in text.chars().iter() {
                            let Some(ch) = c.unicode_char() else { continue };
                            all.push(ch);
                            if ch.is_whitespace() {
                                continue;
                            }
                            let r = c.tight_bounds().expect("bounds");
                            bounds = [
                                bounds[0].min(r.left().value.into()),
                                bounds[1].min(r.bottom().value.into()),
                                bounds[2].max(r.right().value.into()),
                                bounds[3].max(r.top().value.into()),
                            ];
                        }
                        let search = text.search("Привет", &PdfSearchOptions::new());
                        let found = search.is_ok_and(|s| s.find_next().is_some());
                        let bitmap =
                            super::raster_page_in_worker(&doc, index.into(), w, h).expect("render");
                        Seen {
                            text: all,
                            found,
                            bounds,
                            inked: bitmap.bgra.chunks(4).any(|p| p[0] < 250),
                        }
                    })
                    .collect();
                let _ = tx.send(seen);
            })))
            .ok()
            .expect("worker");
    });
    rx.recv().expect("inspection")
}

#[gpui::test]
fn unicode_text_lands_over_the_same_visual_box_on_turned_cropped_pages(cx: &mut TestAppContext) {
    let Some(mut h) = Harness::open(cx, "ocr-layer", &build_form_test_pdf()) else {
        return;
    };
    let span = Span {
        text: TEXT.into(),
        x: 0.1,
        y: 0.8,
        width: 0.7,
        height: 0.05,
    };
    let pages: Vec<_> = (0..4).map(|page| (page, vec![span.clone()])).collect();
    let layered = add_text_layer(&rotated_pages(&[0, 90, 180, 270]), &pages).unwrap();

    // The crop box is 400×600 at (50, 60). These are the box's corners in
    // user space, worked by hand for each clockwise quarter turn.
    let expected = [
        [90., 540., 370., 570.],
        [110., 120., 130., 540.],
        [130., 150., 410., 180.],
        [370., 180., 390., 600.],
    ];
    for (turn, (seen, want)) in inspect(&mut h, layered)
        .into_iter()
        .zip(expected)
        .enumerate()
    {
        assert_eq!(seen.text, TEXT, "turn {turn}");
        assert!(seen.found, "turn {turn}: search");
        assert!(!seen.inked, "turn {turn}: the layer must stay invisible");
        let got = seen.bounds;
        // Glyph ink sits inside the box and spans its length.
        for (side, inward) in [(0, 1.), (1, 1.), (2, -1.), (3, -1.)] {
            let slack = (got[side] - want[side]) * inward;
            assert!(
                (-3. ..12.).contains(&slack),
                "turn {turn} side {side}: {got:?} vs {want:?}"
            );
        }
    }
}

/// A one-page scan per `(lines, /Rotate)`: the lines are rendered upright, then
/// stored as an image turned against the page's rotation.
pub(super) fn scan_pdf(h: &mut Harness, pages: &[(&[&str], i64)]) -> Vec<u8> {
    use lopdf::{Object, Stream, dictionary};
    let blank = rotated_pages(&[0]);
    let mut doc = lopdf::Document::with_version("1.7");
    let tree = doc.new_object_id();
    let mut kids: Vec<Object> = Vec::new();
    for &(lines, turn) in pages {
        // Typeset the lines with the layer writer itself, but visibly.
        let spans = lines
            .iter()
            .enumerate()
            .map(|(row, line)| Span {
                text: (*line).into(),
                x: 0.08,
                y: 0.8 - 0.12 * row as f64,
                width: (line.chars().count() as f64 * 0.035).min(0.85),
                height: 0.06,
            })
            .collect();
        let typeset = add_text_layer(&blank, &[(0, spans)]).unwrap();
        let mut typeset = lopdf::Document::load_mem(&typeset).unwrap();
        let ids: Vec<_> = typeset.objects.keys().copied().collect();
        for id in ids {
            if let Ok(stream) = typeset.get_object_mut(id).and_then(Object::as_stream_mut) {
                let Ok(content) = stream.decompressed_content() else {
                    continue;
                };
                let text = String::from_utf8_lossy(&content);
                if text.starts_with("q\n1 0 0 1") && text.contains("3 Tr") {
                    let visible = text.replace("3 Tr", "0 Tr");
                    stream.set_plain_content(visible.into_bytes());
                }
            }
        }
        let mut bytes = Vec::new();
        typeset.save_to(&mut bytes).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        h.read(|view| {
            view.doc
                .as_ref()
                .expect("open document")
                .tx
                .send(WorkerReq::OnEngine(Box::new(move |pdfium| {
                    let doc = pdfium.load_pdf_from_byte_vec(bytes, None).expect("PDF");
                    let bitmap = super::raster_page_in_worker(&doc, 0, 1200, 1800).expect("render");
                    let _ = tx.send((bitmap.width, bitmap.height, bitmap.bgra));
                })))
                .ok()
                .expect("worker");
        });
        let (width, height, bgra) = rx.recv().expect("raster");
        let gray: Vec<u8> = bgra.chunks(4).map(|p| p[1]).collect();
        let upright = image::GrayImage::from_raw(width, height, gray).unwrap();
        // Store it turned counter-clockwise so /Rotate brings it back.
        let stored = match turn {
            90 => image::imageops::rotate270(&upright),
            180 => image::imageops::rotate180(&upright),
            270 => image::imageops::rotate90(&upright),
            _ => upright,
        };
        let (pw, ph) = (stored.width(), stored.height());
        let mut xobject = Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => pw as i64,
                "Height" => ph as i64,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
            },
            stored.into_raw(),
        );
        xobject.compress().unwrap();
        let image = doc.add_object(xobject);
        let (mw, mh) = (pw / 3, ph / 3);
        let content = doc.add_object(Stream::new(
            dictionary! {},
            format!("q {mw} 0 0 {mh} 0 0 cm /Scan Do Q").into_bytes(),
        ));
        kids.push(
            doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => tree,
                "MediaBox" => vec![0.into(), 0.into(), (mw as i64).into(), (mh as i64).into()],
                "Rotate" => turn,
                "Contents" => content,
                "Resources" => dictionary! { "XObject" => dictionary! { "Scan" => image } },
            })
            .into(),
        );
    }
    let count = kids.len() as i64;
    doc.objects.insert(
        tree,
        Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => count }),
    );
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => tree });
    doc.trailer.set("Root", catalog);
    let mut out = Vec::new();
    doc.save_to(&mut out).unwrap();
    out
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn a_rotated_scan_exports_a_searchable_copy(cx: &mut TestAppContext) {
    let Some(mut h) = Harness::open(cx, "ocr-rotated", &build_form_test_pdf()) else {
        return;
    };
    let bytes = scan_pdf(&mut h, &[(&["INVOICE NUMBER", "PAYMENT DUE"], 90)]);
    std::fs::write(&h.path, bytes).unwrap();
    let path = h.path.clone();
    let layered = {
        let (tx, rx) = std::sync::mpsc::channel();
        h.read(|view| {
            view.doc
                .as_ref()
                .expect("open document")
                .tx
                .send(WorkerReq::OnEngine(Box::new(move |pdfium| {
                    let doc = pdfium.load_pdf_from_file(&path, None).expect("scan");
                    let png = super::ocr::prepare(&doc, 0).expect("raster");
                    let _ = tx.send(png);
                })))
                .ok()
                .expect("worker");
        });
        let png = rx.recv().expect("png");
        let scan = super::ocr::recognize(0, &png).expect("Vision");
        add_text_layer(&std::fs::read(&h.path).unwrap(), &[(0, scan.spans())]).unwrap()
    };
    let seen = inspect(&mut h, layered).remove(0);
    assert!(seen.text.contains("INVOICE NUMBER"), "{:?}", seen.text);
    assert!(seen.text.contains("PAYMENT DUE"), "{:?}", seen.text);
}
