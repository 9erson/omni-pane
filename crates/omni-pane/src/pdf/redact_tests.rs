//! Engine round trips for partial image redaction, document-level text and
//! text-range marks (#445). Fixtures are built with `lopdf` so every object
//! is known, saved through the worker, and re-read from the written bytes.

use super::super::*;
use lopdf::{Dictionary, Document, Object, Stream, dictionary};
use omni_core::pdf_redact::RedactionMark;

const WIDTH: u32 = 60;
const HEIGHT: u32 = 80;

fn send<T>(worker: &WorkerClient, req: WorkerReq, rx: oneshot::Receiver<T>) -> T {
    worker.tx.send(req).expect("worker alive");
    smol::block_on(rx).expect("reply")
}

/// Bake the marks as the viewer does, then save a redacted copy.
fn redact(
    worker: &WorkerClient,
    doc_id: u64,
    bytes: &[u8],
    marks: &[RedactionMark],
) -> Result<Vec<u8>, String> {
    let dir = std::env::temp_dir().join(format!("omni-redact-{doc_id}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let source = dir.join("in.pdf");
    fs::write(&source, bytes).unwrap();
    let (tx, rx) = oneshot::channel();
    let open = WorkerReq::Open {
        doc_id,
        path: source.clone(),
        password: None,
        reply: tx,
    };
    send(worker, open, rx).result.expect("open");
    let (tx, rx) = oneshot::channel();
    let bake = WorkerReq::MutatePages {
        doc_id,
        mutation: PageMutation::Shapes {
            page: 0,
            tail: 0,
            overlays_before: 0,
            shapes: Vec::new(),
            signatures: Vec::new(),
            contents: Vec::new(),
            redactions: marks.to_vec(),
            overlays: Vec::new(),
        },
        marked: true,
        reply: tx,
    };
    send(worker, bake, rx).map(|_| ()).expect("bake");
    let (tx, rx) = oneshot::channel();
    let save = WorkerReq::SaveCopy {
        doc_id,
        source,
        suffix: "redacted",
        redactions: vec![PageRedaction {
            page: 0,
            marks: marks.to_vec(),
        }],
        check: None,
        reply: tx,
    };
    let out = send(worker, save, rx).map(|path| fs::read(path).unwrap());
    worker.tx.send(WorkerReq::Close { doc_id }).unwrap();
    let _ = fs::remove_dir_all(dir);
    out
}

/// A one-or-more page document from raw content streams. `resources` and
/// `extra` let a case add objects before the pages are assembled.
fn document(contents: &[&str], resources: Dictionary, rotate: i64, mut doc: Document) -> Vec<u8> {
    let pages = doc.new_object_id();
    let kids: Vec<Object> = contents
        .iter()
        .map(|content| {
            let content =
                doc.add_object(Stream::new(Dictionary::new(), content.as_bytes().to_vec()));
            doc.add_object(dictionary! {
                "Type" => "Page", "Parent" => pages, "Contents" => content, "Rotate" => rotate,
            })
            .into()
        })
        .collect();
    let font = doc.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
    });
    let mut resources = resources;
    resources.set("Font", dictionary! { "F1" => font });
    doc.objects.insert(
        pages,
        Object::Dictionary(dictionary! {
            "Type" => "Pages", "Count" => kids.len() as i64, "Kids" => kids,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => resources,
        }),
    );
    let root = match doc.trailer.get(b"Root").and_then(Object::as_reference) {
        Ok(root) => root,
        Err(_) => {
            let root = doc.add_object(dictionary! { "Type" => "Catalog" });
            doc.trailer.set("Root", root);
            root
        }
    };
    doc.get_dictionary_mut(root).unwrap().set("Pages", pages);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    bytes
}

/// Printable, never zero, and different from pixel to pixel.
fn samples(len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| 33 + ((i * 7 + i / 61) % 90) as u8)
        .collect()
}

fn image(colorspace: &str, bits: i64, data: Vec<u8>) -> Stream {
    Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image",
            "Width" => i64::from(WIDTH), "Height" => i64::from(HEIGHT),
            "ColorSpace" => colorspace, "BitsPerComponent" => bits,
        },
        data,
    )
}

fn plain(stream: &Stream) -> Vec<u8> {
    if stream.dict.has(b"Filter") {
        stream.decompressed_content().unwrap()
    } else {
        stream.content.clone()
    }
}

fn contains(bytes: &[u8], needle: &[u8]) -> bool {
    let find = |hay: &[u8]| hay.windows(needle.len()).any(|w| w == needle);
    if find(bytes) {
        return true;
    }
    Document::load_mem(bytes)
        .unwrap()
        .objects
        .values()
        .filter_map(|o| o.as_stream().ok())
        .any(|s| find(&plain(s)))
}

/// Every image XObject in the saved file, soft masks included.
fn saved_images(bytes: &[u8]) -> Vec<(Dictionary, Vec<u8>)> {
    Document::load_mem(bytes)
        .unwrap()
        .objects
        .values()
        .filter_map(|o| o.as_stream().ok())
        .filter(|s| {
            s.dict.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"Image".as_slice())
        })
        .map(|s| (s.dict.clone(), plain(s)))
        .collect()
}

/// The mark whose box is `rect` (PDF points) on a 612×792 page shown with
/// `rotate`: the forward rotation, the inverse of what the scrub undoes.
fn mark_for(rect: (f64, f64, f64, f64), rotate: i64) -> RedactionMark {
    let (l, b, r, t) = rect;
    let (u0, u1) = (l / 612., r / 612.);
    let (v0, v1) = (b / 792., t / 792.);
    let (x0, y0, x1, y1) = match rotate {
        90 => (v0, u0, v1, u1),
        180 => (1. - u1, v0, 1. - u0, v1),
        270 => (1. - v1, 1. - u1, 1. - v0, 1. - u0),
        _ => (u0, 1. - v1, u1, 1. - v0),
    };
    RedactionMark::new((x0, y0, x1 - x0, y1 - y0)).unwrap()
}

/// Check one rewritten plane against the original: a sample whose center is
/// in `rect` holds `covered`, one whose whole footprint is outside is
/// untouched. The footprint comes straight from the placement matrix.
fn check_plane(
    original: &[u8],
    saved: &[u8],
    channels: usize,
    matrix: [f64; 6],
    rect: (f64, f64, f64, f64),
    covered: u8,
) -> (usize, usize) {
    let [a, b, c, d, e, f] = matrix;
    let at = |u: f64, v: f64| (a * u + c * v + e, b * u + d * v + f);
    let (mut inside, mut outside) = (0, 0);
    for row in 0..HEIGHT {
        for col in 0..WIDTH {
            let i = (row * WIDTH + col) as usize * channels;
            let (w, h) = (f64::from(WIDTH), f64::from(HEIGHT));
            let u = |k: f64| (f64::from(col) + k) / w;
            let v = |k: f64| 1. - (f64::from(row) + k) / h;
            let center = at(u(0.5), v(0.5));
            let corners = [(0., 0.), (0., 1.), (1., 0.), (1., 1.)].map(|(x, y)| at(u(x), v(y)));
            let lo = |p: fn(&(f64, f64)) -> f64| corners.iter().map(p).fold(f64::MAX, f64::min);
            let hi = |p: fn(&(f64, f64)) -> f64| corners.iter().map(p).fold(f64::MIN, f64::max);
            let apart = hi(|p| p.0) <= rect.0 + 0.01
                || lo(|p| p.0) >= rect.2 - 0.01
                || hi(|p| p.1) <= rect.1 + 0.01
                || lo(|p| p.1) >= rect.3 - 0.01;
            let within =
                center.0 > rect.0 && center.0 < rect.2 && center.1 > rect.1 && center.1 < rect.3;
            if within {
                inside += 1;
                assert!(
                    saved[i..i + channels].iter().all(|&s| s == covered),
                    "covered sample {col},{row} survived: {matrix:?}"
                );
            } else if apart {
                outside += 1;
                assert_eq!(
                    saved[i..i + channels],
                    original[i..i + channels],
                    "outside sample {col},{row} changed: {matrix:?}"
                );
            }
        }
    }
    (inside, outside)
}

#[::core::prelude::v1::test]
fn partial_image_redaction_blacks_only_covered_pixels() {
    let Ok(worker) = ensure_engine() else {
        return;
    };
    // The image fills x 100..400, y 200..600 in every placement.
    let placements: [[f64; 6]; 4] = [
        [300., 0., 0., 400., 100., 200.],  // upright
        [0., 400., -300., 0., 400., 200.], // turned 90°
        [-300., 0., 0., 400., 400., 200.], // mirrored
        [300., 0., 0., -400., 100., 600.], // flipped
    ];
    let rect = (150., 250., 262., 333.);
    let original = samples((WIDTH * HEIGHT) as usize);
    let mask = vec![128u8; original.len()];
    let alternate = b"alternate-rendition-of-the-scan".to_vec();
    for (case, matrix) in placements.into_iter().enumerate() {
        for rotate in [0, 90, 180, 270] {
            let mut doc = Document::with_version("1.7");
            let smask = doc.add_object(image("DeviceGray", 8, mask.clone()));
            let other = doc.add_object(Stream::new(Dictionary::new(), alternate.clone()));
            let mut scan = image("DeviceGray", 8, original.clone());
            scan.dict.set("SMask", smask);
            scan.dict.set(
                "Alternates",
                vec![Object::Dictionary(dictionary! { "Image" => other })],
            );
            let scan = doc.add_object(scan);
            let [a, b, c, d, e, f] = matrix;
            let content = format!("q {a} {b} {c} {d} {e} {f} cm /Scan Do Q");
            let bytes = document(
                &[&content],
                dictionary! { "XObject" => dictionary! { "Scan" => scan } },
                rotate,
                doc,
            );
            let id = 4600 + case as u64 * 10 + rotate as u64 / 90;
            let saved = redact(&worker, id, &bytes, &[mark_for(rect, rotate)]).expect("redacted");

            assert!(
                !contains(&saved, &original),
                "original image stream remains"
            );
            assert!(!contains(&saved, &mask), "original soft mask remains");
            assert!(!contains(&saved, &alternate), "alternate image remains");
            let images = saved_images(&saved);
            assert_eq!(images.len(), 2, "one image and its mask");
            let (dict, pixels) = images
                .iter()
                .find(|(d, _)| d.has(b"SMask"))
                .expect("image with its mask");
            assert!(!dict.has(b"Alternates"));
            assert_eq!(pixels.len(), original.len());
            let (inside, outside) = check_plane(&original, pixels, 1, matrix, rect, 0);
            assert!(inside > 100 && outside > 3000, "{inside} {outside}");
            let (_, new_mask) = images.iter().find(|(d, _)| !d.has(b"SMask")).expect("mask");
            check_plane(&mask, new_mask, 1, matrix, rect, 255);
        }
    }
}

#[::core::prelude::v1::test]
fn rgb_and_one_bit_images_keep_their_outside_pixels() {
    let Ok(worker) = ensure_engine() else {
        return;
    };
    let matrix = [300., 0., 0., 400., 100., 200.];
    let rect = (100., 200., 250., 400.);
    let content = "q 300 0 0 400 100 200 cm /Scan Do Q";
    let pixels = (WIDTH * HEIGHT) as usize;
    let rgb = samples(pixels * 3);
    // 60 bits round up to 8 bytes a row.
    let bits = samples(8 * HEIGHT as usize);
    let expanded: Vec<u8> = (0..pixels)
        .map(|i| {
            let (col, row) = (i % WIDTH as usize, i / WIDTH as usize);
            255 * ((bits[row * 8 + col / 8] >> (7 - col % 8)) & 1)
        })
        .collect();
    let flat = vec![200u8; pixels];
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 100)
        .encode(&flat, WIDTH, HEIGHT, image::ExtendedColorType::L8)
        .unwrap();
    let mut scanned = image("DeviceGray", 8, jpeg);
    scanned.dict.set("Filter", "DCTDecode");
    scanned.allows_compression = false;
    for (id, stream, expect, channels) in [
        (4652, scanned, flat, 1),
        (4650, image("DeviceRGB", 8, rgb.clone()), rgb, 3),
        (4651, image("DeviceGray", 1, bits.clone()), expanded, 1),
    ] {
        let source_data = stream.content.clone();
        let mut doc = Document::with_version("1.7");
        let scan = doc.add_object(stream);
        let bytes = document(
            &[content],
            dictionary! { "XObject" => dictionary! { "Scan" => scan } },
            0,
            doc,
        );
        let saved = redact(&worker, id, &bytes, &[mark_for(rect, 0)]).expect("redacted");
        assert!(!contains(&saved, &source_data));
        let images = saved_images(&saved);
        assert_eq!(images.len(), 1);
        check_plane(&expect, &images[0].1, channels, matrix, rect, 0);
    }
}

#[::core::prelude::v1::test]
fn images_that_cannot_be_rewritten_safely_refuse_the_save() {
    let Ok(worker) = ensure_engine() else {
        return;
    };
    let rect = (100., 200., 250., 400.);
    let data = samples((WIDTH * HEIGHT) as usize);
    let draw = "q 300 0 0 400 100 200 cm /Scan Do Q";
    let case = |id: u64, pages: &[&str], wrap: bool| {
        let mut doc = Document::with_version("1.7");
        let scan = doc.add_object(image("DeviceGray", 8, data.clone()));
        let target = if wrap {
            doc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject", "Subtype" => "Form",
                    "BBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                    "Resources" => dictionary! { "XObject" => dictionary! { "Scan" => scan } },
                },
                draw.as_bytes().to_vec(),
            ))
        } else {
            scan
        };
        let name = if wrap { "Group" } else { "Scan" };
        let bytes = document(
            pages,
            dictionary! { "XObject" => dictionary! { name => target } },
            0,
            doc,
        );
        redact(&worker, id, &bytes, &[mark_for(rect, 0)])
    };
    // A scan grouped inside a form must not be deleted wholesale.
    let grouped = case(4660, &["/Group Do"], true).unwrap_err();
    assert!(grouped.contains("grouped content"), "{grouped}");
    // Inline image data lives in the content stream and is not rewritten.
    let inline = "q 300 0 0 400 100 200 cm BI /W 2 /H 1 /CS /G /BPC 8 ID ab EI Q";
    assert!(case(4662, &[inline], false).is_err());
    // The same image on an unmarked page would keep the covered pixels.
    let shared = case(4661, &[draw, draw], false).unwrap_err();
    assert!(shared.contains("used elsewhere"), "{shared}");
}

#[::core::prelude::v1::test]
fn redacted_save_strips_document_level_text() {
    let Ok(worker) = ensure_engine() else {
        return;
    };
    let mut doc = Document::with_version("1.7");
    let info = doc.add_object(dictionary! { "Title" => Object::string_literal("leak-title") });
    let xmp = doc.add_object(Stream::new(
        dictionary! { "Type" => "Metadata", "Subtype" => "XML" },
        b"<x>leak-xmp</x>".to_vec(),
    ));
    let element = doc.add_object(dictionary! {
        "Type" => "StructElem", "S" => "P",
        "ActualText" => Object::string_literal("leak-actual"),
        "Alt" => Object::string_literal("leak-alt"),
    });
    let tree = doc.add_object(dictionary! { "Type" => "StructTreeRoot", "K" => element });
    let outlines = doc.new_object_id();
    let entry = doc.add_object(dictionary! {
        "Title" => Object::string_literal("leak-bookmark"), "Parent" => outlines,
    });
    doc.objects.insert(
        outlines,
        Object::Dictionary(dictionary! { "Type" => "Outlines", "First" => entry, "Last" => entry }),
    );
    let root = doc.add_object(dictionary! {
        "Type" => "Catalog", "Metadata" => xmp, "StructTreeRoot" => tree, "Outlines" => outlines,
    });
    doc.trailer.set("Root", root);
    doc.trailer.set("Info", info);
    let bytes = document(
        &[
            "BT /F1 24 Tf 72 720 Td (leak-body) Tj ET",
            "/Span << /ActualText (leak-inline) >> BDC BT /F1 24 Tf 72 720 Td (kept) Tj ET EMC",
        ],
        Dictionary::new(),
        0,
        doc,
    );
    let leaks = [
        "leak-title",
        "leak-xmp",
        "leak-actual",
        "leak-alt",
        "leak-bookmark",
        "leak-inline",
        "leak-body",
    ];
    for leak in leaks {
        assert!(contains(&bytes, leak.as_bytes()), "fixture: {leak}");
    }
    let saved = redact(
        &worker,
        4670,
        &bytes,
        &[mark_for((60., 700., 300., 750.), 0)],
    )
    .expect("redacted");
    for leak in leaks {
        assert!(!contains(&saved, leak.as_bytes()), "{leak} survives");
    }
}

/// Marks made from a selected line, with the geometry highlights use, take
/// that line and leave its neighbors at ordinary line spacing.
#[::core::prelude::v1::test]
fn selected_line_marks_remove_that_line_only() {
    let Ok(worker) = ensure_engine() else {
        return;
    };
    let bytes = document(
        &[concat!(
            "BT /F1 12 Tf 72 700 Td (first stays here) Tj ET ",
            "BT /F1 12 Tf 72 685.6 Td (second goes away) Tj ET ",
            "BT /F1 12 Tf 72 671.2 Td (third stays too) Tj ET",
        )],
        Dictionary::new(),
        0,
        Document::with_version("1.7"),
    );
    let dir = std::env::temp_dir().join(format!("omni-redact-line-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let source = dir.join("lines.pdf");
    fs::write(&source, &bytes).unwrap();
    let layout = |doc_id: u64, path: &Path| {
        let (tx, rx) = oneshot::channel();
        let open = WorkerReq::Open {
            doc_id,
            path: path.to_path_buf(),
            password: None,
            reply: tx,
        };
        send(&worker, open, rx).result.expect("open");
        let (tx, rx) = oneshot::channel();
        let req = WorkerReq::ExtractText {
            doc_id,
            page_index: 0,
            expected_gen: 1,
            active_gen: Arc::new(AtomicU64::new(1)),
            reply: tx,
        };
        send(&worker, req, rx).unwrap().layout.unwrap()
    };
    let before = layout(4680, &source);
    let start = before.text.find("second").unwrap();
    let selection = omni_core::pdf_selection::Selection {
        start,
        end: start + "second goes away".len(),
    };
    let marks: Vec<_> = omni_core::pdf_selection::selection_rects(&before, selection)
        .into_iter()
        .map(|line| {
            let r = line.rect;
            RedactionMark::from_text_line((r.x.into(), r.y.into(), r.w.into(), r.h.into())).unwrap()
        })
        .collect();
    assert_eq!(marks.len(), 1);
    let saved = redact(&worker, 4681, &bytes, &marks).expect("redacted");
    let out = dir.join("out.pdf");
    fs::write(&out, &saved).unwrap();
    let text = layout(4682, &out).text;
    assert!(!text.contains("second"), "{text}");
    assert!(
        text.contains("first stays here") && text.contains("third stays too"),
        "{text}"
    );
    fs::remove_dir_all(dir).ok();
}
