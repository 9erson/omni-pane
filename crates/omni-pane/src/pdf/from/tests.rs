//! End to end on the shared pdfium worker (#581). Skips without the dylib.

use std::fs;

use lopdf::{Document, Object, Stream, dictionary};
use omni_core::convert::{OptionValue, OptionValues, PdfExportKind};
use omni_core::jobs::{Job, JobItemOutcome, JobQueue};
use omni_core::pdf_raster::RasterFormat;

use super::*;

/// One 612×792 page per content stream, with Helvetica as `F1`, Helvetica
/// Bold as `F2`, Courier as `F3` and `xobjects` on every page.
pub(crate) fn fixture(contents: &[&str], xobjects: Vec<(&str, Stream)>) -> Vec<u8> {
    let mut doc = Document::with_version("1.7");
    let pages = doc.new_object_id();
    let mut fonts = lopdf::Dictionary::new();
    for (name, base) in [
        ("F1", "Helvetica"),
        ("F2", "Helvetica-Bold"),
        ("F3", "Courier"),
    ] {
        let id = doc.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "BaseFont" => base,
            "Encoding" => "WinAnsiEncoding",
        });
        fonts.set(name, id);
    }
    let mut objects = lopdf::Dictionary::new();
    for (name, stream) in xobjects {
        objects.set(name, doc.add_object(stream));
    }
    let kids: Vec<Object> = contents
        .iter()
        .map(|content| {
            let content = doc.add_object(Stream::new(dictionary! {}, content.as_bytes().to_vec()));
            doc.add_object(dictionary! {
                "Type" => "Page", "Parent" => pages, "Contents" => content,
                "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                "Resources" => dictionary! { "Font" => fonts.clone(), "XObject" => objects.clone() },
            })
            .into()
        })
        .collect();
    let count = kids.len() as i64;
    doc.objects.insert(
        pages,
        dictionary! { "Type" => "Pages", "Count" => count, "Kids" => kids }.into(),
    );
    let root = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    doc.trailer.set("Root", root);
    let mut out = Vec::new();
    doc.save_to(&mut out).unwrap();
    out
}

/// Run `job` here: the files it wrote and its failure.
pub(crate) fn execute(job: Job) -> (Vec<PathBuf>, Option<String>) {
    let mut queue = JobQueue::default();
    let id = queue.enqueue(job, 0);
    let report = queue.start_ready(0).pop().unwrap().run();
    queue.finish(id, report, 0);
    let (mut files, mut error) = (Vec::new(), None);
    for outcome in queue.get(id).unwrap().outcomes() {
        match outcome {
            JobItemOutcome::Written { output, .. } => files.push(output.clone()),
            JobItemOutcome::Failed { message, .. } => error = Some(message.clone()),
            JobItemOutcome::Skipped { .. } => {}
        }
    }
    (files, error)
}

pub(crate) fn engine() -> bool {
    let present = on_engine(|_| Ok(())).is_ok();
    if !present {
        eprintln!("skipped: no pdfium library");
    }
    present
}

fn export(
    source: &Path,
    kind: PdfExportKind,
    values: OptionValues,
) -> (Vec<PathBuf>, Option<String>) {
    execute(job("Export".into(), source.to_path_buf(), kind, values))
}

#[test]
fn markdown_keeps_headings_lists_links_and_tables_and_refuses_scans() {
    if !engine() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("report.pdf");
    fs::write(&source, report()).unwrap();
    let (files, error) = export(&source, PdfExportKind::Markdown, OptionValues::new());
    assert_eq!(files, [dir.path().join("report.md")], "{error:?}");
    let text = fs::read_to_string(&files[0]).unwrap();
    for expected in [
        "# Quarterly Report",
        "Revenue grew in every region this quarter.",
        "- North",
        "- South",
        "[our site](<https://example.com/>)",
        "| Part | Count |",
        "| 007 | 12 |",
    ] {
        assert!(text.contains(expected), "{expected}\n{text}");
    }
    use pulldown_cmark::{Event, Options, Parser, Tag};
    let events: Vec<_> = Parser::new_ext(&text, Options::ENABLE_TABLES).collect();
    let has = |want: fn(&Tag<'_>) -> bool| {
        events
            .iter()
            .any(|e| matches!(e, Event::Start(tag) if want(tag)))
    };
    assert!(has(|t| matches!(t, Tag::Heading { .. })));
    assert!(has(|t| matches!(t, Tag::List(None))));
    assert!(has(|t| matches!(t, Tag::Link { .. })));
    assert!(has(|t| matches!(t, Tag::Table(_))));

    let scan = dir.path().join("scan.pdf");
    fs::write(&scan, fixture(&["0 0 612 792 re f"], Vec::new())).unwrap();
    let (files, error) = export(&scan, PdfExportKind::Markdown, OptionValues::new());
    assert!(files.is_empty());
    assert_eq!(error.as_deref(), Some(omni_core::pdf_layout::NO_TEXT));
}

/// A heading, a paragraph, a list, a link and a ruled two-column table.
pub(crate) fn report() -> Vec<u8> {
    let text = |font: &str, size: u32, x: u32, y: u32, text: &str| {
        format!("BT /{font} {size} Tf {x} {y} Td ({text}) Tj ET\n")
    };
    let mut page = [
        text("F1", 24, 72, 720, "Quarterly Report"),
        text(
            "F1",
            11,
            72,
            690,
            "Revenue grew in every region this quarter.",
        ),
        text("F1", 11, 72, 660, "- North"),
        text("F1", 11, 72, 645, "- South"),
        text("F1", 11, 72, 615, "our site"),
        text("F1", 11, 80, 565, "Part"),
        text("F1", 11, 200, 565, "Count"),
        text("F1", 11, 80, 545, "007"),
        text("F1", 11, 200, 545, "12"),
    ]
    .concat();
    for y in [580, 560, 540] {
        page.push_str(&format!("72 {y} m 320 {y} l S\n"));
    }
    for x in [72, 190, 320] {
        page.push_str(&format!("{x} 580 m {x} 540 l S\n"));
    }
    let mut doc = Document::load_mem(&fixture(&[&page], Vec::new())).unwrap();
    let link = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Link",
        "Rect" => vec![70.into(), 612.into(), 130.into(), 627.into()],
        "A" => dictionary! {
            "S" => "URI", "URI" => Object::string_literal("https://example.com/"),
        },
    });
    let first = *doc.get_pages().values().next().unwrap();
    doc.get_dictionary_mut(first)
        .unwrap()
        .set("Annots", vec![link.into()]);
    let mut out = Vec::new();
    doc.save_to(&mut out).unwrap();
    out
}

#[test]
fn pdfa_copy_passes_the_checklist_reopens_and_leaves_the_source() {
    if !engine() || omni_core::pdf_archive::system_font("Helvetica").is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("report.pdf");
    let input = report();
    fs::write(&source, &input).unwrap();
    let (files, error) = export(&source, PdfExportKind::PdfA, OptionValues::new());
    assert_eq!(files, [dir.path().join("report-pdfa.pdf")], "{error:?}");
    let out = fs::read(&files[0]).unwrap();
    assert_eq!(omni_core::pdf_archive::verify(&out), Ok(()));
    let text = on_engine(move |pdfium| {
        let doc = pdfium.load_pdf_from_byte_slice(&out, None).unwrap();
        let page = doc.pages().get(0).unwrap();
        Ok(page.text().unwrap().all())
    })
    .unwrap();
    assert!(text.contains("Quarterly Report"), "{text}");
    assert_eq!(fs::read(&source).unwrap(), input);
}

#[test]
fn docx_opens_in_the_viewer_reader_and_tables_keep_leading_zeros() {
    if !engine() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("report.pdf");
    fs::write(&source, report()).unwrap();

    let (files, error) = export(&source, PdfExportKind::Docx, OptionValues::new());
    assert_eq!(files, [dir.path().join("report.docx")], "{error:?}");
    let model = crate::docx::read_text_model(&files[0]).unwrap();
    let outline = omni_core::document_text::outline(&model);
    let text = omni_core::document_text::plain_text(&model);
    assert_eq!(outline.len(), 1, "{outline:?}");
    for expected in [
        "Quarterly Report",
        "Revenue grew",
        "North",
        "our site",
        "007",
    ] {
        assert!(text.contains(expected), "{expected}\n{text}");
    }
    let debug = format!("{model:?}");
    for expected in ["https://example.com/", "Bullet", "Table"] {
        assert!(debug.contains(expected), "{expected}\n{debug}");
    }

    let (files, error) = export(&source, PdfExportKind::Xlsx, OptionValues::new());
    assert_eq!(files, [dir.path().join("report-tables.xlsx")], "{error:?}");
    use calamine::{Data, Reader};
    let mut book: calamine::Xlsx<_> = calamine::open_workbook(&files[0]).unwrap();
    let range = book.worksheet_range("Table 1").unwrap();
    assert_eq!(range.get_value((1, 0)), Some(&Data::String("007".into())));
    assert_eq!(range.get_value((1, 1)), Some(&Data::Float(12.0)));

    let (files, error) = export(&source, PdfExportKind::Csv, OptionValues::new());
    assert_eq!(files, [dir.path().join("report-tables.csv")], "{error:?}");
    assert_eq!(
        fs::read_to_string(&files[0]).unwrap(),
        "Part,Count\n007,12\n"
    );

    let prose = dir.path().join("prose.pdf");
    fs::write(
        &prose,
        fixture(&["BT /F1 11 Tf 72 700 Td (Only prose.) Tj ET"], Vec::new()),
    )
    .unwrap();
    let before = fs::read_dir(dir.path()).unwrap().count();
    let (files, error) = export(&prose, PdfExportKind::Xlsx, OptionValues::new());
    assert!(files.is_empty());
    assert_eq!(error.as_deref(), Some(omni_core::pdf_layout::NO_TABLES));
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), before);
}

#[test]
fn raster_and_embedded_images_round_trip_through_pdfium() {
    if !engine() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("deck.pdf");
    let mut picture = Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image", "Width" => 20, "Height" => 20,
            "ColorSpace" => "DeviceRGB", "BitsPerComponent" => 8,
        },
        [0, 0, 255].repeat(400),
    );
    picture.compress().unwrap();
    let bytes = fixture(
        &[
            "q 100 0 0 100 0 0 cm /Im Do Q",
            "BT /F1 12 Tf 72 700 Td (two) Tj ET",
        ],
        vec![("Im", picture)],
    );
    fs::write(&source, &bytes).unwrap();

    let values: OptionValues = [
        ("dpi".to_owned(), OptionValue::Choice("150".into())),
        ("page_range".to_owned(), OptionValue::Text("1".into())),
    ]
    .into_iter()
    .collect();
    let (files, error) = export(&source, PdfExportKind::Raster(RasterFormat::Png), values);
    assert_eq!(files, [dir.path().join("deck-page-1.png")], "{error:?}");
    let page = image::open(&files[0]).unwrap().into_rgb8();
    assert_eq!(page.dimensions(), (1275, 1650));
    assert_eq!(page.get_pixel(50, 1600).0, [0, 0, 255]);
    assert_eq!(page.get_pixel(600, 50).0, [255, 255, 255]);

    let (files, error) = export(&source, PdfExportKind::Images, OptionValues::new());
    assert_eq!(
        files,
        [dir.path().join("deck-images/image-001.png")],
        "{error:?}"
    );
    assert_eq!(fs::read(&source).unwrap(), bytes);
}

#[test]
fn text_exports_keep_only_what_the_page_shows_and_invisible_ocr_text() {
    if !engine() {
        return;
    }
    let text = |x: i32, y: i32, mode: u8, text: &str| {
        format!("BT /F1 12 Tf {mode} Tr {x} {y} Td ({text}) Tj ET\n")
    };
    let content = [
        text(72, 700, 0, "Visible words"),
        text(72, 660, 3, "Searchable scan layer"),
        text(72, 100, 0, "Cropped secret"),
        text(900, 700, 0, "Offpage secret"),
        format!("/OC /MC0 BDC {}EMC\n", text(72, 620, 0, "Layer secret")),
        "/Fm0 Do\n".into(),
    ]
    .concat();
    let form = Stream::new(
        dictionary! { "Type" => "XObject", "Subtype" => "Form",
        "BBox" => vec![0.into(), 0.into(), 612.into(), 792.into()] },
        format!("/OC /MC0 BDC {}EMC", text(72, 580, 0, "Form secret")).into_bytes(),
    );
    let mut doc = Document::load_mem(&fixture(&[&content], vec![("Fm0", form)])).unwrap();
    let layer = doc.add_object(dictionary! {
        "Type" => "OCG", "Name" => Object::string_literal("off"),
    });
    let page = *doc.get_pages().get(&1).unwrap();
    let dict = doc.get_dictionary_mut(page).unwrap();
    dict.set(
        "CropBox",
        vec![0.into(), 300.into(), 612.into(), 792.into()],
    );
    let resources = dict.get_mut(b"Resources").unwrap().as_dict_mut().unwrap();
    resources.set("Properties", dictionary! { "MC0" => layer });
    doc.catalog_mut().unwrap().set(
        "OCProperties",
        dictionary! {
            "OCGs" => vec![layer.into()],
            "D" => dictionary! { "OFF" => vec![Object::from(layer)] },
        },
    );
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("layers.pdf");
    doc.save(&source).unwrap();
    let (files, error) = export(&source, PdfExportKind::Markdown, OptionValues::new());
    assert_eq!(files.len(), 1, "{error:?}");
    let out = fs::read_to_string(&files[0]).unwrap();
    assert!(out.contains("Visible words"), "{out}");
    assert!(out.contains("Searchable scan layer"), "{out}");
    assert!(!out.contains("secret"), "{out}");
}
