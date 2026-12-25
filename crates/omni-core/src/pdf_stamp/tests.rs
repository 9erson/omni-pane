use lopdf::{Document, Object, Stream, dictionary};

use super::*;
use crate::watermark::{Anchor, Placement};

/// A document with one page per `(rotate, crop)`, each 612×792.
pub(super) fn sample(pages: &[(i64, Option<[i64; 4]>)]) -> Vec<u8> {
    let mut doc = Document::with_version("1.7");
    let tree = doc.new_object_id();
    let mut kids = Vec::new();
    for &(rotate, crop) in pages {
        // Leaves a `q` open, as sloppy producers do.
        let content = doc.add_object(Stream::new(
            dictionary! {},
            b"q 1 0 0 1 5 5 cm 0 0 m 10 10 l S".to_vec(),
        ));
        let mut page = dictionary! {
            "Type" => "Page",
            "Parent" => tree,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Contents" => content,
            "Rotate" => rotate,
        };
        if let Some(crop) = crop {
            page.set("CropBox", crop.map(Object::from).to_vec());
        }
        kids.push(Object::Reference(doc.add_object(page)));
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

/// Decoded content of each stream of page `index`, in drawing order.
pub(super) fn streams(bytes: &[u8], index: usize) -> Vec<String> {
    let doc = Document::load_mem(bytes).unwrap();
    let page = *doc.get_pages().values().nth(index).unwrap();
    doc.get_page_contents(page)
        .into_iter()
        .map(|id| {
            let stream = doc.get_object(id).unwrap().as_stream().unwrap();
            let data = stream
                .decompressed_content()
                .unwrap_or_else(|_| stream.content.clone());
            String::from_utf8_lossy(&data).into_owned()
        })
        .collect()
}

fn text(content: &str) -> Watermark {
    Watermark {
        mark: Mark::Text {
            content: content.into(),
            font: FontChoice::default(),
            size: 48.,
            color: [200, 0, 0],
        },
        placement: Placement::Anchor(Anchor::Center),
        opacity: 0.3,
        rotation_deg: -45.,
        margin: 36.,
        layer: Layer::Over,
        pages: String::new(),
    }
}

#[test]
fn frames_keep_visual_corners_on_every_rotation_and_crop() {
    let bounds = [10., 20., 110., 220.];
    // The user-space point each visual bottom-left corner lands on.
    for (quarters, corner, size) in [
        (0, (10., 20.), (100., 200.)),
        (1, (110., 20.), (200., 100.)),
        (2, (110., 220.), (100., 200.)),
        (3, (10., 220.), (200., 100.)),
    ] {
        let frame = PageFrame { bounds, quarters };
        assert_eq!(frame.visual_size(), size);
        assert_eq!(frame.to_user((0., 0.)), corner);
        let (x, y) = frame.to_user(size);
        assert_eq!((x + corner.0, y + corner.1), (120., 240.), "{quarters}");
    }
}

#[test]
fn anchors_and_mosaic_stay_where_asked() {
    let at = |anchor| {
        place(
            (600., 800.),
            (100., 20.),
            0.,
            Placement::Anchor(anchor),
            30.,
        )[0]
        .center
    };
    assert_eq!(at(Anchor::TopLeft), (80., 760.));
    assert_eq!(at(Anchor::Center), (300., 400.));
    assert_eq!(at(Anchor::BottomRight), (520., 40.));
    let tiles = place(
        (600., 800.),
        (100., 20.),
        0.,
        Placement::Tile { spacing: 40 },
        0.,
    );
    assert!(tiles.len() > 20);
    assert!(tiles.iter().all(|t| t.center.0 > -50. && t.center.0 < 650.));
}

#[test]
fn text_stamps_over_or_under_isolated_content_on_the_chosen_pages() {
    let input = sample(&[(0, None), (90, None), (0, None)]);
    for layer in [Layer::Over, Layer::Under] {
        let spec = Watermark {
            pages: "2-end".into(),
            layer,
            ..text("Ünïcode © 机密")
        };
        let out = apply(&input, &Rewrite::Watermark(spec)).unwrap();
        assert_eq!(streams(&out, 0).len(), 1);
        let page = streams(&out, 1);
        assert_eq!(page.len(), 4);
        let stamp = if layer == Layer::Under { 0 } else { 3 };
        assert!(page[stamp].contains("Tj"), "{page:?}");
        // The rotated page's frame.
        assert!(page[stamp].starts_with("q\n0 1 -1 0 612 0 cm"));
        // The unclosed `q` is closed besides our own.
        let close = page.iter().rfind(|s| s.trim().starts_with('Q')).unwrap();
        assert_eq!(close.matches('Q').count(), 2);
        let doc = Document::load_mem(&out).unwrap();
        assert!(doc.objects.values().any(|o| o.as_dict().is_ok_and(|d| {
            d.get(b"ca")
                .and_then(Object::as_float)
                .is_ok_and(|a| (a - 0.3).abs() < 1e-6)
        })));
    }
}

#[test]
fn png_alpha_becomes_a_soft_mask_and_jpeg_passes_through() {
    let dir = tempfile::tempdir().unwrap();
    let png = dir.path().join("logo.png");
    ::image::RgbaImage::from_fn(4, 2, |x, _| ::image::Rgba([255, 0, 0, (x * 60) as u8]))
        .save(&png)
        .unwrap();
    let jpg = dir.path().join("logo.jpg");
    ::image::RgbImage::from_pixel(8, 4, ::image::Rgb([0, 90, 0]))
        .save(&jpg)
        .unwrap();
    for (path, masked) in [(&png, true), (&jpg, false)] {
        let spec = Watermark {
            mark: Mark::Image {
                path: path.clone(),
                width: ImageWidth::Fraction(0.5),
            },
            placement: Placement::Tile { spacing: 20 },
            ..text("x")
        };
        let out = apply(&sample(&[(0, None)]), &Rewrite::Watermark(spec)).unwrap();
        let doc = Document::load_mem(&out).unwrap();
        let images: Vec<_> = doc
            .objects
            .values()
            .filter_map(|o| o.as_stream().ok())
            .filter(|s| {
                s.dict
                    .get(b"Subtype")
                    .and_then(Object::as_name)
                    .is_ok_and(|n| n == b"Image")
            })
            .collect();
        assert_eq!(images.iter().any(|s| s.dict.has(b"SMask")), masked);
        if !masked {
            assert_eq!(images[0].content, std::fs::read(path).unwrap());
        }
    }
}

#[test]
fn refuses_bad_input() {
    let input = sample(&[(0, None)]);
    assert!(apply(&input, &Rewrite::Watermark(text("  "))).is_err());
    let spec = Watermark {
        pages: "3".into(),
        ..text("x")
    };
    assert!(apply(&input, &Rewrite::Watermark(spec)).is_err());
    assert!(apply(b"not a pdf", &Rewrite::Watermark(text("x"))).is_err());
}

#[test]
fn a_preview_page_stamps_only_when_in_range() {
    let input = sample(&[(0, None)]);
    let spec = Rewrite::Watermark(Watermark {
        pages: "3".into(),
        ..text("x")
    });
    let at = |index| apply_preview(&input, &spec, AsPage { index, count: 5 }).unwrap();
    assert_eq!(streams(&at(2), 0).len(), 4);
    assert_eq!(streams(&at(1), 0).len(), 1);
}

#[test]
fn the_batch_watermark_route_accepts_pdfs() {
    use crate::convert::batch::{BatchRequest, BatchSource, ItemPlan, OutputPolicy, plan_batch};
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.pdf");
    std::fs::write(&file, sample(&[(0, None)])).unwrap();
    let request = BatchRequest {
        operation: crate::convert::OperationKind::Watermark,
        target: None,
        values: Default::default(),
        output: OutputPolicy::Sibling,
    };
    let plan = plan_batch(
        &[BatchSource::probe(&file)],
        &request,
        &crate::tools::ToolCapabilities::with([]),
    );
    assert!(matches!(&plan.items[0].plan, ItemPlan::Run { wanted, .. }
        if wanted.extension().is_some_and(|e| e == "pdf") && *wanted != file));
}

#[test]
fn page_labels_round_trip_and_fill_the_first_page() {
    let input = sample(&[(0, None), (0, None), (0, None)]);
    let appendix = PageLabelRange {
        start: 1,
        style: LabelStyle::LettersUpper,
        prefix: "Anhang–".into(),
        value: 3,
    };
    let out = apply(&input, &Rewrite::Labels(vec![appendix.clone()])).unwrap();
    assert_eq!(
        read_page_labels(&out).unwrap(),
        [PageLabelRange::default(), appendix.clone()]
    );
    let cleared = apply(&out, &Rewrite::Labels(Vec::new())).unwrap();
    assert!(read_page_labels(&cleared).unwrap().is_empty());
}

#[test]
fn page_labels_refuse_shared_or_missing_start_pages() {
    let at = |start| PageLabelRange {
        start,
        ..Default::default()
    };
    assert!(validate(&[at(0), at(2)], 3).is_ok());
    assert!(validate(&[at(0), at(0)], 3).is_err());
    assert!(validate(&[at(3)], 3).is_err());
    let zero = PageLabelRange {
        value: 0,
        ..Default::default()
    };
    assert!(validate(&[zero], 3).is_err());
}

fn numbers(bottom_left: &str) -> HeaderFooter {
    let mut zones: [String; 6] = Default::default();
    zones[3] = bottom_left.into();
    HeaderFooter {
        zones,
        facing: false,
        margin: (36., 36.),
        start: 1,
        skip_first: false,
        pages: String::new(),
        font: FontChoice::default(),
        size: 12.,
        color: [0, 0, 0],
        filename: "brief".into(),
        date: "2026-12-25".into(),
    }
}

#[test]
fn templates_fill_every_token_and_leave_other_braces() {
    assert_eq!(
        expand(
            "{filename} {date} p{n} of {total} {roman}/{ROMAN} EX-{n:06} {x} {",
            14,
            20,
            "brief",
            "2026-12-25"
        ),
        "brief 2026-12-25 p14 of 20 xiv/XIV EX-000014 {x} {"
    );
}

/// The x of the first glyph on a stamped page.
fn first_x(out: &[u8], page: usize) -> f64 {
    let stamp = streams(out, page).pop().unwrap();
    let line = stamp.lines().find(|l| l.contains("Tm <")).unwrap();
    line.split_whitespace().nth(4).unwrap().parse().unwrap()
}

#[test]
fn facing_pages_mirror_and_a_skipped_cover_stays_bare() {
    let input = sample(&[(0, None), (0, None), (0, None)]);
    let spec = HeaderFooter {
        facing: true,
        skip_first: true,
        ..numbers("{n}")
    };
    let out = apply(&input, &Rewrite::HeaderFooter(spec)).unwrap();
    assert_eq!(streams(&out, 0).len(), 1);
    // Page 2 is even, so bottom left moves to the right edge.
    assert!(first_x(&out, 1) > 500.);
    assert_eq!(first_x(&out, 2), 36.);
}

#[test]
fn bates_numbers_run_on_across_files_without_collisions() {
    let spec = HeaderFooter {
        start: 100,
        skip_first: true,
        ..numbers("{n:06}")
    };
    assert_eq!(
        bates_starts(&spec, &[Ok(3), Err("unreadable".into()), Ok(1), Ok(4)]),
        [Ok(100), Err("unreadable".into()), Ok(102), Ok(102)]
    );
    assert!(apply(&sample(&[(0, None)]), &Rewrite::HeaderFooter(numbers(" "))).is_err());
}
