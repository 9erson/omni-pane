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
            .worker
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
    let layered = add_text_layer(&rotated_pages(&[0, 90, 180, 270]), &pages, &|| Ok(())).unwrap();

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
fn scan_pdf(pages: &[(&[&str], i64)]) -> Option<Vec<u8>> {
    let engine = super::ensure_engine().ok()?;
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
        let typeset = add_text_layer(&blank, &[(0, spans)], &|| Ok(())).unwrap();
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
        engine
            .tx
            .send(WorkerReq::OnEngine(Box::new(move |pdfium| {
                let doc = pdfium.load_pdf_from_byte_vec(bytes, None).expect("PDF");
                let bitmap = super::raster_page_in_worker(&doc, 0, 1200, 1800).expect("render");
                let _ = tx.send((bitmap.width, bitmap.height, bitmap.bgra));
            })))
            .ok()
            .expect("worker");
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
    Some(out)
}

#[cfg(target_os = "macos")]
mod vision {
    use super::super::export::Format;
    use super::super::ocr_panel::Then;
    use super::super::stamp::tests::text_of;
    use super::*;
    use crate::viewer_commands::PdfCommand;
    use omni_core::pdf_ocr::OcrPageMode;

    fn sibling(h: &Harness, suffix: &str) -> std::path::PathBuf {
        let stem = h.path.file_stem().unwrap().to_string_lossy();
        h.path.with_file_name(format!("{stem}{suffix}"))
    }

    /// Open the OCR panel on a scan of `pages` and start recognizing.
    fn recognize(
        cx: &mut TestAppContext,
        tag: &str,
        pages: &[(&[&str], i64)],
        setup: impl FnOnce(&mut super::super::PdfView),
    ) -> Option<Harness> {
        let mut h = Harness::open(cx, tag, &scan_pdf(pages)?)?;
        h.update(|view, window, cx| {
            view.apply_pdf_command(PdfCommand::RecognizeText, window, cx);
            setup(view);
            view.confirm_export(window, cx);
        });
        Some(h)
    }

    fn settle_review(h: &mut Harness) {
        h.settle(|view| view.exporting.is_none());
        let message = h.read(|view| view.export_message.clone());
        assert!(h.read(|view| view.ocr.review.is_some()), "{message:?}");
    }

    #[gpui::test]
    fn a_long_rotated_french_scan_becomes_searchable_and_applies_undoably(cx: &mut TestAppContext) {
        let pages: Vec<(&[&str], i64)> = (0..12)
            .map(|i| {
                let lines: &[&str] = &["Voilà un résumé détaillé", "Première année à côté"];
                (lines, [0, 90, 180, 270][i % 4])
            })
            .collect();
        let Some(mut h) = recognize(cx, "ocr-long", &pages, |view| {
            view.ocr.options.languages = vec!["fr-FR".into()];
        }) else {
            return;
        };
        settle_review(&mut h);
        h.read(|view| {
            let review = view.ocr.review.as_ref().unwrap();
            assert_eq!(review.scans.len(), 12);
            let summary = review.summary(&view.ocr.options.languages);
            assert!(summary.contains("Detected French"), "{summary}");
        });

        let source = std::fs::read(&h.path).unwrap();
        h.update(|view, window, cx| {
            let pages = view.ocr.review.as_ref().unwrap().pages.clone();
            view.start_export(Format::Searchable, pages, None, window, cx);
        });
        h.settle(|view| view.exporting.is_none());
        let copy = sibling(&h, "-searchable.pdf");
        for page in [0, 1, 2, 3, 11] {
            let text = text_of(&mut h, copy.clone(), page);
            for word in ["Voilà", "résumé", "détaillé", "Première", "côté"] {
                assert!(text.contains(word), "page {page}: {text:?}");
            }
        }
        assert_eq!(std::fs::read(&h.path).unwrap(), source);

        h.update(|view, window, cx| view.apply_ocr(window, cx));
        h.settle(|view| !view.page_mutation && view.is_dirty());
        h.update(|view, window, cx| view.apply_pdf_command(PdfCommand::Undo, window, cx));
        h.settle(|view| !view.page_mutation && !view.is_dirty());
        assert_eq!(std::fs::read(&h.path).unwrap(), source);
    }

    #[gpui::test]
    fn a_hybrid_document_keeps_native_pages_and_skips_repeating_headers(cx: &mut TestAppContext) {
        // Page 1: a scan carrying a digital Bates stamp. Page 2: digital only.
        let Some(scan) = scan_pdf(&[(&["SCANNED AGREEMENT"], 0), (&["x"], 0)]) else {
            return;
        };
        let mut doc = lopdf::Document::load_mem(&scan).unwrap();
        let second = doc.get_pages()[&2];
        doc.get_object_mut(second)
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .remove(b"Contents");
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        let stamp = |page: usize, text: &str, y: f64| {
            (
                page,
                vec![Span {
                    text: text.into(),
                    x: 0.55,
                    y,
                    width: 0.35,
                    height: 0.03,
                }],
            )
        };
        let bytes = add_text_layer(
            &bytes,
            &[
                stamp(0, "BATES-000001", 0.03),
                stamp(1, &"native words ".repeat(20), 0.5),
            ],
            &|| Ok(()),
        )
        .unwrap();
        let Some(mut h) = Harness::open(cx, "ocr-hybrid", &bytes) else {
            return;
        };
        let path = h.path.clone();
        h.update(|view, window, cx| {
            view.apply_pdf_command(PdfCommand::RecognizeText, window, cx);
            assert_eq!(view.ocr.options.mode, OcrPageMode::ScannedOnly);
            view.ocr.then = Then::Save(Format::Searchable);
            view.confirm_export(window, cx);
        });
        let copy = sibling(&h, "-searchable.pdf");
        h.settle(|view| view.exporting.is_none() && sibling_exists(view));
        h.read(|view| {
            let review = view.ocr.review.as_ref().unwrap();
            assert_eq!((review.pages.len(), review.scans.len()), (2, 1));
        });
        let first = text_of(&mut h, copy.clone(), 0);
        assert!(first.contains("SCANNED AGREEMENT"), "{first:?}");
        assert_eq!(first.matches("BATES").count(), 1, "{first:?}");
        assert_eq!(
            text_of(&mut h, copy, 1),
            text_of(&mut h, path, 1),
            "the digital page is untouched"
        );
    }

    fn sibling_exists(view: &super::super::PdfView) -> bool {
        let stem = view.path.file_stem().unwrap().to_string_lossy();
        view.path
            .with_file_name(format!("{stem}-searchable.pdf"))
            .exists()
    }

    #[gpui::test]
    fn cancelling_part_way_and_unsupported_languages_publish_nothing(cx: &mut TestAppContext) {
        use super::super::export::Export;
        use std::sync::atomic::{AtomicBool, Ordering};

        let pages: &[(&[&str], i64)] = &[(&["ONE"], 0), (&["TWO"], 0), (&["THREE"], 0)];
        let Some(bytes) = scan_pdf(pages) else {
            return;
        };
        let Some(mut h) = Harness::open(cx, "ocr-cancel", &bytes) else {
            return;
        };
        let (doc_id, worker, stamp) = h.read(|view| {
            (
                view.doc.as_ref().unwrap().id,
                view.doc.as_ref().unwrap().worker.tx.clone(),
                view.info.stamp,
            )
        });
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let export = Export {
            review: None,
            source: h.path.clone(),
            folder: None,
            stamp,
            pages: vec![0, 1, 2],
            format: Format::Recognize,
            append: None,
            filter: None,
            cancel: cancel.clone(),
            written: Default::default(),
        };
        let started = std::cell::RefCell::new(Vec::new());
        let outcome = smol::block_on(export.recognize(
            doc_id,
            worker,
            &Default::default(),
            &|page, total| {
                started.borrow_mut().push((page, total));
                if page == 2 {
                    cancel.store(true, Ordering::Relaxed);
                }
            },
        ));
        assert_eq!(outcome.err().as_deref(), Some("Export cancelled"));
        assert_eq!(started.into_inner(), [(1, 3), (2, 3)]);

        h.update(|view, window, cx| {
            view.apply_pdf_command(PdfCommand::RecognizeText, window, cx);
            view.ocr.options.languages = vec!["tlh".into()];
            view.ocr.then = Then::Save(Format::Searchable);
            view.confirm_export(window, cx);
        });
        h.settle(|view| view.exporting.is_none());
        let message = h.read(|view| view.export_message.clone()).unwrap();
        assert!(message.contains("no tlh recognition"), "{message}");
        assert!(h.read(|view| view.ocr.review.is_none()));
        assert!(!sibling(&h, "-searchable.pdf").exists());
    }

    #[::core::prelude::v1::test]
    fn vision_reports_the_languages_it_can_recognize() {
        let languages = super::super::ocr::supported_languages().unwrap();
        assert!(languages.iter().any(|tag| tag == "en-US"), "{languages:?}");
        assert!(languages.len() > 5, "{languages:?}");
    }
}
