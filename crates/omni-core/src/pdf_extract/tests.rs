use super::*;
use crate::jobs::{ConcurrencyClass, Job, JobKind, JobQueue};
use lopdf::{Stream, dictionary};

/// Run one job on a private queue: what it wrote and its first failure.
pub(crate) fn execute(job: Job, cancel: bool) -> (Vec<PathBuf>, Option<String>) {
    let mut queue = JobQueue::default();
    let id = queue.enqueue(job, 0);
    let run = queue.start_ready(0).pop().unwrap();
    if cancel {
        queue.cancel(id, 0);
    }
    let report = run.run();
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

fn jpeg(w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut out)
        .encode_image(&image::RgbImage::from_pixel(
            w,
            h,
            image::Rgb([200, 30, 30]),
        ))
        .unwrap();
    out
}

fn image_stream(w: i64, h: i64, space: &str, data: Vec<u8>) -> Stream {
    let mut stream = Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image", "Width" => w, "Height" => h,
            "ColorSpace" => space, "BitsPerComponent" => 8,
        },
        data,
    );
    stream.compress().unwrap();
    stream
}

/// Two pages sharing a JPEG, a masked Flate image (inside a Form), its copy
/// under another object, and a 1px spacer.
fn fixture(photo: &[u8]) -> Vec<u8> {
    let mut doc = Document::with_version("1.7");
    let pages = doc.new_object_id();
    let mut jpg = image_stream(32, 24, "DeviceRGB", Vec::new());
    jpg.dict.set("Filter", "DCTDecode");
    jpg.set_content(photo.to_vec());
    let jpg = doc.add_object(jpg);
    let mask = doc.add_object(image_stream(
        20,
        20,
        "DeviceGray",
        (0..400).map(|i| (i % 256) as u8).collect(),
    ));
    let mut masked = image_stream(20, 20, "DeviceRGB", [10, 20, 30].repeat(400));
    masked.dict.set("SMask", mask);
    let twin = doc.add_object(masked.clone());
    let masked = doc.add_object(masked);
    let spacer = doc.add_object(image_stream(1, 1, "DeviceGray", vec![0]));
    let form = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), 10.into(), 10.into()],
            "Resources" => dictionary! { "XObject" => dictionary! { "Im" => masked } },
        },
        Vec::new(),
    ));
    let kids: Vec<Object> = [
        dictionary! { "A" => jpg, "F" => form, "S" => spacer },
        dictionary! { "A" => jpg, "B" => twin },
    ]
    .into_iter()
    .map(|objects| {
        doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages,
            "Resources" => dictionary! { "XObject" => objects },
        })
        .into()
    })
    .collect();
    doc.objects.insert(
        pages,
        dictionary! {
            "Type" => "Pages", "Count" => 2, "Kids" => kids,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        }
        .into(),
    );
    let root = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    doc.trailer.set("Root", root);
    let mut out = Vec::new();
    doc.save_to(&mut out).unwrap();
    out
}

#[test]
fn extracts_original_jpeg_and_alpha_png_once_each() {
    let photo = jpeg(32, 24);
    let doc = load_unprotected(&fixture(&photo)).unwrap();
    let mut got = Vec::new();
    let summary = extract_images(&doc, &[], 16, &|| Ok(()), &mut |image| {
        got.push(image);
        Ok(())
    })
    .unwrap();
    assert_eq!(
        summary,
        Summary {
            written: 2,
            duplicates: 2,
            small: 1,
            unsupported: 0
        }
    );
    assert_eq!(got[0].extension, "jpg");
    assert_eq!(got[0].bytes, photo);
    assert_eq!(got[1].extension, "png");
    let png = image::load_from_memory(&got[1].bytes).unwrap().into_rgba8();
    assert_eq!(png.dimensions(), (20, 20));
    assert_eq!(png.get_pixel(0, 0).0, [10, 20, 30, 0]);
    assert_eq!(png.get_pixel(5, 1).0, [10, 20, 30, 25]);
}

#[test]
fn job_writes_a_new_folder_and_cancel_leaves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("report.pdf");
    fs::write(&source, fixture(&jpeg(32, 24))).unwrap();
    fs::create_dir(dir.path().join("report-images")).unwrap();
    let run_job = |cancel: bool| {
        let job = Job::new(
            JobKind::PdfExport,
            ConcurrencyClass::CpuBounded,
            "Extract",
            vec![source.clone()],
            |ctx, source| run(ctx, source, &[], 16),
        );
        execute(job, cancel)
    };
    assert!(run_job(true).0.is_empty());
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    let (outputs, error) = run_job(false);
    assert_eq!(outputs.len(), 2, "{error:?}");
    assert!(dir.path().join("report-images-1/image-001.jpg").is_file());
    assert!(dir.path().join("report-images-1/image-002.png").is_file());
}
