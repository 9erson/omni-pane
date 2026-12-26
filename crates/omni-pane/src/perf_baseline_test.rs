//! Performance baseline measurements for GPUI-free seams that live in the
//! bin-only app crate (find/replace engine, palette scoring, SVG raster,
//! DOCX open). `omni_core::bin/perf` cannot reach these, so each case is a
//! `perf_baseline_*` test that prints
//!
//! ```text
//! perf <name> median_ms=<n> p95_ms=<n> min_ms=<n> samples=<n>
//! ```
//!
//! Run them with `cargo test -p omni-pane perf_baseline -- --nocapture`.
//! Baselines only — nothing here optimizes or changes behavior.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::time::Instant;

/// Median/p95/min over `samples` timed runs after `warmup` untimed ones.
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

/// A unique temp directory the test removes when done.
struct TempDir(PathBuf);

impl TempDir {
    fn create(tag: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("omni-perf-baseline-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create fixture dir");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Lines from a small word pool with a marked needle every 40th line, so
/// match/replace work is real but bounded.
fn build_replace_text(target: usize) -> String {
    let mut text = String::with_capacity(target + 128);
    let mut line = 0usize;
    while text.len() < target {
        if line % 40 == 0 {
            text.push_str("needle token for replace all\n");
        } else {
            text.push_str(&format!("plain filler line {line} with words\n"));
        }
        line += 1;
    }
    text
}

#[test]
fn perf_baseline_editor_replace_all_2mib() {
    let text = build_replace_text(2 * 1024 * 1024);
    let query = crate::find_roots::FindQuery {
        text: "needle".into(),
        exact_case: false,
    };
    let offsets = crate::find_roots::match_offsets(&text, &query);
    assert!(!offsets.is_empty(), "fixture carries matches");
    bench("editor_replace_all_2mib", 3, 11, || {
        let offsets = crate::find_roots::match_offsets(&text, &query);
        let replaced =
            crate::find_roots::apply_replacements(&text, &offsets, query.text.len(), "marker!")
                .expect("replace applies");
        assert!(replaced.len() > text.len(), "replacement grew the text");
    });
}

#[test]
fn perf_baseline_find_across_roots_scan_2000files() {
    let dir = TempDir::create("find-roots");
    let root = dir.0.clone();
    for folder in 0..100 {
        let folder = root.join(format!("folder-{folder:03}"));
        fs::create_dir_all(&folder).expect("create folder");
        for file in 0..20 {
            let mut text = String::with_capacity(4 * 1024);
            for line in 0..80 {
                if line % 40 == 0 {
                    text.push_str("needle token for cross root search\n");
                } else {
                    text.push_str("plain filler line with words\n");
                }
            }
            fs::write(folder.join(format!("file-{file:02}.txt")), text)
                .expect("write scan fixture");
        }
    }
    let query = crate::find_roots::FindQuery {
        text: "needle".into(),
        exact_case: false,
    };
    let limits = crate::find_roots::ScanLimits::default();
    bench("find_across_roots_scan_2000files", 1, 5, || {
        let outcome =
            crate::find_roots::scan_roots(&[root.clone()], &HashMap::new(), &query, &limits);
        assert!(!outcome.matches.is_empty(), "scan found matches");
        assert_eq!(outcome.matches.len(), limits.max_matches, "cap reached");
    });
}

#[test]
fn perf_baseline_palette_open_score_10k() {
    let candidates: Vec<(String, usize)> = (0..10_000)
        .map(|index| (format!("file-{index:05}-report.txt"), index))
        .collect();
    bench("palette_open_score_10k", 3, 11, || {
        let ranked = crate::palette::rank_matched(
            "rep",
            candidates
                .iter()
                .map(|(name, payload)| (name.clone(), *payload)),
            &|_| None,
        );
        assert!(!ranked.is_empty(), "candidates ranked");
    });
}

#[test]
fn perf_baseline_svg_open_rasterize() {
    let mut svg = String::from(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024" viewBox="0 0 1024 1024">"##,
    );
    for i in 0..2000 {
        let x = (i * 7) % 1000;
        let y = (i * 13) % 1000;
        let r = 3 + (i % 20);
        svg.push_str(&format!(
            r#"<circle cx="{x}" cy="{y}" r="{r}" fill="rgb({},{}{})"/><rect x="{x}" y="{y}" width="8" height="8" fill="blue"/>"#,
            i % 255,
            (i * 3) % 255,
            (i * 7) % 255,
        ));
    }
    svg.push_str("</svg>");
    let preview = crate::svg_raster::rasterize_svg_preview(&svg, 256).expect("svg preview");
    assert!(preview.target.0 <= 256 && preview.capped, "preview capped");
    bench("svg_open_rasterize_preview", 2, 7, || {
        let raster = crate::svg_raster::rasterize_svg_preview(&svg, 256).expect("preview");
        assert!(raster.target.0 > 0, "preview target");
    });
    let raster = crate::svg_raster::rasterize_svg(&svg).expect("svg fixture rasterizes");
    assert!(raster.target.0 >= 1024, "raster target sane");
    bench("svg_open_rasterize", 2, 7, || {
        let raster = crate::svg_raster::rasterize_svg(&svg).expect("rasterize");
        assert!(raster.target.0 > 0, "raster target");
    });
}

#[test]
fn perf_baseline_docx_open_3000_para() {
    let dir = TempDir::create("docx");
    let path = dir.0.join("perf.docx");
    let mut paragraphs = String::new();
    for i in 0..3000 {
        paragraphs.push_str(&format!(
            "\n\nParagraph {i} of the synthetic perf document."
        ));
    }
    let xml = crate::docx_edit::build_document_xml(&paragraphs);
    {
        use std::io::Write as _;
        use zip::write::SimpleFileOptions;
        let file = fs::File::create(&path).expect("create docx");
        let mut zip = zip::ZipWriter::new(file);
        zip.start_file("word/document.xml", SimpleFileOptions::default())
            .expect("document member");
        zip.write_all(xml.as_bytes()).expect("document value");
        zip.finish().expect("finish docx");
    }
    let (model, _) = crate::docx::load_docx(&path).expect("docx fixture loads");
    assert!(
        model.blocks.len() >= 3000,
        "docx fixture has its paragraphs"
    );
    bench("docx_open_3000_para", 2, 7, || {
        let (doc, _) = crate::docx::load_docx(&path).expect("load docx");
        assert!(doc.blocks.len() >= 3000, "paragraphs");
    });
}
