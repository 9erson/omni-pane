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
