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
    let Ok(worker) = super::ensure_engine() else {
        println!("perf pdf_thumbnails_rail_40pages SKIP: pdfium dylib absent");
        return;
    };
    let dir = std::env::temp_dir().join(format!("omni-perf-pdf-rail-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("fixture dir");
    let path = dir.join("perf-rail.pdf");
    build_pdf(&path, 40, 12);

    // Rail pages render at the rail's longest-side pixel budget. The rail
    // opens its document once and raster every page through that handle —
    // the viewer rail via `spawn_page_raster`, thumbnail jobs via the
    // worker's cached `ThumbRender` document.
    let rail_px = 160u32;
    bench("pdf_thumbnails_rail_40pages", 1, 5, || {
        let orx = worker.request(|reply| super::WorkerReq::Open {
            doc_id: 7_005,
            password: None,
            path: path.clone(),
            reply,
        });
        smol::block_on(orx)
            .expect("open reply")
            .result
            .expect("open pdf");
        let active_gen = Arc::new(AtomicU64::new(1));
        for page in 0..40u32 {
            let rrx = worker.request(|reply| super::WorkerReq::Raster {
                doc_id: 7_005,
                page_index: page,
                pixel_w: rail_px,
                pixel_h: rail_px,
                expected_gen: 1,
                active_gen: active_gen.clone(),
                reply,
            });
            let bitmap = smol::block_on(rrx).expect("raster reply").expect("raster");
            assert!(bitmap.width > 0 && bitmap.height > 0, "rail raster");
        }
        assert!(worker.send(super::WorkerReq::Close { doc_id: 7_005 }));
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

    // The batch export runs through the worker's `ExportPages` request —
    // the same `Export::run` the viewer's export flow uses, including its
    // raster pipeline and PNG encoder settings.
    let out_dir = dir.join("out");
    bench("pdf_export_pages_png_batch_10pages", 1, 5, || {
        let _ = fs::remove_dir_all(&out_dir);
        fs::create_dir_all(&out_dir).expect("export folder");
        let export = super::export::Export {
            review: None,
            source: path.clone(),
            folder: Some(out_dir.clone()),
            stamp: super::Stamp::read(&path),
            pages: (0..10).collect(),
            format: super::export::Format::Png,
            append: None,
            filter: None,
            cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            written: Arc::new(std::sync::Mutex::new(Vec::new())),
        };
        let written = export.written.clone();
        let erx = worker.request(|reply| super::WorkerReq::ExportPages {
            doc_id: 7_004,
            export,
            reply,
        });
        smol::block_on(erx)
            .expect("export reply")
            .expect("export runs");
        assert_eq!(written.lock().unwrap().len(), 10, "ten pngs written");
    });

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn thumb_requests_reuse_one_document_across_pages_when_engine_present() {
    let Ok(worker) = super::ensure_engine() else {
        println!("perf thumb_requests_reuse SKIP: pdfium dylib absent");
        return;
    };
    let dir = std::env::temp_dir().join(format!("omni-pdf-thumb-cache-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("fixture dir");
    let path = dir.join("thumb-cache.pdf");
    build_pdf(&path, 3, 12);

    let crx = worker.request(|reply| super::WorkerReq::ThumbPages {
        path: path.clone(),
        reply,
    });
    assert_eq!(smol::block_on(crx).expect("count reply").expect("count"), 3);

    let render = |page: u32| -> image::RgbaImage {
        let rrx = worker.request(|reply| super::WorkerReq::ThumbRender {
            path: path.clone(),
            page,
            longest_px: 160,
            reply,
        });
        smol::block_on(rrx).expect("render reply").expect("render")
    };
    let first = render(0);
    // The second render rides the document the worker kept open.
    let again = render(0);
    assert_eq!(first.dimensions(), again.dimensions());
    assert_eq!(first.as_raw(), again.as_raw(), "same page, same pixels");
    assert_ne!(first.as_raw(), render(2).as_raw(), "pages differ");

    // A changed file on disk must be re-read, not served from the cache.
    build_pdf(&path, 2, 12);
    let crx = worker.request(|reply| super::WorkerReq::ThumbPages {
        path: path.clone(),
        reply,
    });
    assert_eq!(smol::block_on(crx).expect("count reply").expect("count"), 2);
    let rrx = worker.request(|reply| super::WorkerReq::ThumbRender {
        path: path.clone(),
        page: 2,
        longest_px: 160,
        reply,
    });
    assert!(
        smol::block_on(rrx).expect("render reply").is_err(),
        "page 3 is gone"
    );

    let _ = fs::remove_dir_all(&dir);
}
