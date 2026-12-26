//! PDF worker baselines over the real pdfium engine: document open, whole
//! document text search, thumbnails-rail page rendering, and the page → PNG
//! batch export. The engine dylib is fetched during packaging
//! (`scripts/package-macos.sh`); every case prints a SKIP line and returns
//! when it is absent, mirroring the worker tests. Run with
//! `cargo test -p omni-pane perf_baseline -- --nocapture`.

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::Instant;

use lopdf::{Dictionary, Object, Stream};

fn bench(name: &'static str, warmup: usize, samples: usize, mut f: impl FnMut()) {
    for _ in 0..warmup {
        f();
    }
    let mut times = Vec::with_capacity(samples);
    for _ in 0..samples {
        let start = Instant::now();
        f();
        times.push(start.elapsed().as_secs_f64() * 1_000.0);
    }
    times.sort_by(|a, b| a.total_cmp(b));
    let min = times[0];
    let median = if samples % 2 == 0 {
        (times[samples / 2 - 1] + times[samples / 2]) / 2.0
    } else {
        times[samples / 2]
    };
    let p95_index = ((0.95 * samples as f64).ceil() as usize).saturating_sub(1);
    let p95 = times[p95_index.min(samples - 1)];
    println!("perf {name} median_ms={median:.2} p95_ms={p95:.2} min_ms={min:.2} samples={samples}");
}

/// A `n`-page searchable PDF: page `i` carries `lines` short text lines.
fn build_pdf(path: &Path, n: usize, lines: usize) {
    let mut doc = lopdf::Document::with_version("1.7");
    let root = doc.new_object_id();
    let mut font = Dictionary::new();
    font.set("Type", Object::Name(b"Font".to_vec()));
    font.set("Subtype", Object::Name(b"Type1".to_vec()));
    font.set("BaseFont", Object::Name(b"Helvetica".to_vec()));
    let font = doc.add_object(font);
    let mut fonts = Dictionary::new();
    fonts.set("F1", font);
    let mut resources = Dictionary::new();
    resources.set("Font", fonts);
    let resources = doc.add_object(resources);
    let mut pages = Vec::with_capacity(n);
    for i in 0..n {
        let mut operations = vec![lopdf::content::Operation::new("BT", vec![])];
        for line in 0..lines {
            operations.push(lopdf::content::Operation::new(
                "Tf",
                vec![Object::Name(b"F1".to_vec()), 12.into()],
            ));
            operations.push(lopdf::content::Operation::new(
                "Td",
                vec![72.into(), (720i64 - line as i64 * 18).into()],
            ));
            operations.push(lopdf::content::Operation::new(
                "Tj",
                vec![Object::string_literal(format!(
                    "Page {i} line {line}: the quick brown fox jumps over the lazy dog"
                ))],
            ));
        }
        operations.push(lopdf::content::Operation::new("ET", vec![]));
        let content = lopdf::content::Content { operations };
        let content = doc.add_object(Stream::new(
            Dictionary::new(),
            content.encode().expect("encode content"),
        ));
        let mut page = Dictionary::new();
        page.set("Type", Object::Name(b"Page".to_vec()));
        page.set("Parent", root);
        page.set("Contents", content);
        pages.push(doc.add_object(page));
    }
    let mut tree = Dictionary::new();
    tree.set("Type", Object::Name(b"Pages".to_vec()));
    tree.set("Count", n as i64);
    tree.set(
        "Kids",
        pages.iter().map(|&id| id.into()).collect::<Vec<Object>>(),
    );
    tree.set("Resources", resources);
    tree.set("MediaBox", vec![0.into(), 0.into(), 612.into(), 792.into()]);
    doc.objects.insert(root, Object::Dictionary(tree));
    let mut catalog = Dictionary::new();
    catalog.set("Type", Object::Name(b"Catalog".to_vec()));
    catalog.set("Pages", root);
    let catalog = doc.add_object(catalog);
    doc.trailer.set("Root", catalog);
    doc.save(path).expect("save pdf fixture");
}

/// Renders one page through the shared engine thread at `pixel` size —
/// the same worker request the viewer and export paths use.
fn render_page(path: &Path, page: u32, pixel_w: u32, pixel_h: u32) -> (u32, u32) {
    let worker = super::ensure_engine().expect("pdfium engine");
    let active_gen = Arc::new(AtomicU64::new(1));
    let rx = worker.request(|reply| super::WorkerReq::Open {
        doc_id: 7_001,
        password: None,
        path: path.to_path_buf(),
        reply,
    });
    smol::block_on(rx)
        .expect("open reply")
        .result
        .expect("open pdf");
    let rx = worker.request(|reply| super::WorkerReq::Raster {
        doc_id: 7_001,
        page_index: page,
        pixel_w,
        pixel_h,
        expected_gen: 1,
        active_gen: active_gen.clone(),
        reply,
    });
    let bitmap = smol::block_on(rx)
        .expect("raster reply")
        .expect("raster page");
    (bitmap.width, bitmap.height)
}

#[test]
fn perf_baseline_pdf_open_500pages() {
    let Ok(worker) = super::ensure_engine() else {
        println!("perf pdf_open_500pages SKIP: pdfium dylib absent");
        return;
    };
    let dir = std::env::temp_dir().join(format!("omni-perf-pdf-open-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("fixture dir");
    let path = dir.join("perf-500p.pdf");
    build_pdf(&path, 500, 12);

    bench("pdf_open_500pages", 1, 7, || {
        let rx = worker.request(|reply| super::WorkerReq::Open {
            doc_id: 7_002,
            password: None,
            path: path.clone(),
            reply,
        });
        let opened = smol::block_on(rx)
            .expect("open reply")
            .result
            .expect("open");
        assert_eq!(opened.page_sizes.len(), 500, "page count");
    });

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn perf_baseline_pdf_text_search_2000p() {
    let Ok(worker) = super::ensure_engine() else {
        println!("perf pdf_text_search_2000p SKIP: pdfium dylib absent");
        return;
    };
    let dir = std::env::temp_dir().join(format!("omni-perf-pdf-search-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("fixture dir");
    let path = dir.join("perf-2000p.pdf");
    build_pdf(&path, 2000, 4);

    let active_gen = Arc::new(AtomicU64::new(1));
    let rx = worker.request(|reply| super::WorkerReq::Open {
        doc_id: 7_003,
        password: None,
        path: path.clone(),
        reply,
    });
    let opened = smol::block_on(rx)
        .expect("open reply")
        .result
        .expect("open");
    assert_eq!(opened.page_sizes.len(), 2000, "page count");

    bench("pdf_text_search_2000p", 1, 5, || {
        let rx = worker.request(|reply| super::WorkerReq::Search {
            doc_id: 7_003,
            query: "lazy".into(),
            expected_gen: 1,
            active_gen: active_gen.clone(),
            reply,
        });
        let matches = smol::block_on(rx).expect("search reply").expect("matches");
        assert!(!matches.is_empty(), "fixture carries matches");
    });

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn perf_baseline_pdf_thumbnails_rail_40pages() {
    if super::ensure_engine().is_err() {
        println!("perf pdf_thumbnails_rail_40pages SKIP: pdfium dylib absent");
        return;
    }
    let dir = std::env::temp_dir().join(format!("omni-perf-pdf-rail-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("fixture dir");
    let path = dir.join("perf-rail.pdf");
    build_pdf(&path, 40, 12);

    // Rail pages render at the rail's longest-side pixel budget.
    let rail_px = 160u32;
    bench("pdf_thumbnails_rail_40pages", 1, 5, || {
        for page in 0..40u32 {
            let (w, h) = render_page(&path, page, rail_px, rail_px);
            assert!(w > 0 && h > 0, "rail raster");
        }
    });

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn perf_baseline_pdf_export_pages_png_batch_10pages() {
    let Ok(worker) = super::ensure_engine() else {
        println!("perf pdf_export_pages_png_batch_10pages SKIP: pdfium dylib absent");
        return;
    };
    let dir = std::env::temp_dir().join(format!("omni-perf-pdf-export-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("fixture dir");
    let path = dir.join("perf-export.pdf");
    build_pdf(&path, 10, 12);

    // The export workflow draws each page at the batch DPI and encodes PNG.
    let scale = 144f64 / 72.0; // 144 dpi over the 612x792pt fixture page
    let (w, h) = (
        (612.0 * scale).round() as u32,
        (792.0 * scale).round() as u32,
    );
    let active_gen = Arc::new(AtomicU64::new(1));
    let rx = worker.request(|reply| super::WorkerReq::Open {
        doc_id: 7_004,
        password: None,
        path: path.clone(),
        reply,
    });
    let _ = smol::block_on(rx)
        .expect("open reply")
        .result
        .expect("open");

    bench("pdf_export_pages_png_batch_10pages", 1, 5, || {
        let mut encoded = 0usize;
        for page in 0..10u32 {
            let rx = worker.request(|reply| super::WorkerReq::Raster {
                doc_id: 7_004,
                page_index: page,
                pixel_w: w,
                pixel_h: h,
                expected_gen: 1,
                active_gen: active_gen.clone(),
                reply,
            });
            let bitmap = smol::block_on(rx).expect("raster reply").expect("raster");
            let mut rgba = bitmap.bgra;
            for px in rgba.chunks_exact_mut(4) {
                px.swap(0, 2);
            }
            let image = image::RgbaImage::from_raw(bitmap.width, bitmap.height, rgba)
                .expect("bitmap buffer");
            let mut png = std::io::Cursor::new(Vec::new());
            image
                .write_to(&mut png, image::ImageFormat::Png)
                .expect("encode png");
            assert!(!png.get_ref().is_empty(), "png bytes");
            encoded += 1;
        }
        assert_eq!(encoded, 10, "pages exported");
    });

    let _ = fs::remove_dir_all(&dir);
}
