//! Pass-2 performance baseline harness for 30 additional GPUI-free core workflows.
//!
//! Each workflow builds deterministic fixtures in a private temp folder,
//! runs warmup iterations, times `samples` iterations with `std::time::Instant`,
//! and prints one JSON line:
//! `{"name","samples","median_ms","p95_ms","min_ms","max_ms","bytes_or_items"}`.
//!
//! CLI flags mirror `perf.rs`:
//! - positional filter(s)
//! - `--list`
//! - `--runs N` (default 5)
//! - `--table`
//! - `--json <path>`
//!
//! Baselines only — no optimization work happens here.

use image::{Rgba, RgbaImage};
use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Object, Stream};
use omni_core::archive_create::{self, ArchiveFormat, CreateOptions, Entry, ZipMethod};
use omni_core::archive_extract;
use omni_core::checksum;
use omni_core::comics;
use omni_core::document_text;
use omni_core::epub_pdf::{self, EpubChapter};
use omni_core::image_adjust::{ColorAdjustments, Histogram};
use omni_core::image_selection;
use omni_core::ods_write::{self, Cell as OdsCell, Sheet as OdsSheet};
use omni_core::odt;
use omni_core::pdf_archive;
use omni_core::pdf_assembly::Source as PdfSource;
use omni_core::pdf_compare::{self, OverlayStyle};
use omni_core::pdf_compress::{self, Preset as CompressPreset};
use omni_core::pdf_extract;
use omni_core::pdf_merge::{self, MergeInput, MergePlan};
use omni_core::pdf_normalize::PageSize;
use omni_core::pdf_redact::{self, PageScrub};
use omni_core::pdf_repair;
use omni_core::pdf_split::{self, SplitMode};
use omni_core::rtf;
use omni_core::score;
use omni_core::sheet_convert;
use omni_core::sheet_edit::{self, FilterOp, SheetFilter, SheetFilters};
use omni_core::smart_lasso;
use omni_core::table_pdf::{self, Orientation, Table};
use omni_core::vector_convert::{TraceDetail, TraceMode, optimize_svg, trace_image};
use omni_core::xml_tree::XmlTree;
use serde_json::json;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

const DEFAULT_SAMPLES: usize = 5;
const WARMUP: usize = 1;
const MIB: usize = 1024 * 1024;

/// Deterministic xorshift64* so every run generates byte-identical fixtures.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn word(&mut self) -> String {
        let len = 3 + (self.next() % 7) as usize;
        (0..len)
            .map(|_| (b'a' + (self.next() % 26) as u8) as char)
            .collect()
    }
}

struct Row {
    name: &'static str,
    samples: usize,
    median_ms: f64,
    p95_ms: f64,
    min_ms: f64,
    max_ms: f64,
    bytes_or_items: f64,
}

fn rounded(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

fn row_json(row: &Row) -> serde_json::Value {
    json!({
        "name": row.name,
        "samples": row.samples,
        "median_ms": rounded(row.median_ms),
        "p95_ms": rounded(row.p95_ms),
        "min_ms": rounded(row.min_ms),
        "max_ms": rounded(row.max_ms),
        "bytes_or_items": row.bytes_or_items,
    })
}

fn bench(name: &'static str, bytes_or_items: f64, samples: usize, mut f: impl FnMut()) -> Row {
    for _ in 0..WARMUP {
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
    let max = times[times.len() - 1];
    let median = if samples % 2 == 0 {
        (times[samples / 2 - 1] + times[samples / 2]) / 2.0
    } else {
        times[samples / 2]
    };
    let p95_index = ((0.95 * samples as f64).ceil() as usize).saturating_sub(1);
    let p95 = times[p95_index.min(samples - 1)];
    Row {
        name,
        samples,
        median_ms: median,
        p95_ms: p95,
        min_ms: min,
        max_ms: max,
        bytes_or_items,
    }
}

struct WorkflowEntry<'a> {
    name: &'static str,
    bytes_or_items: f64,
    run: Box<dyn FnMut() + 'a>,
}

trait Scale {
    fn scale(self) -> f64;
}
impl Scale for usize {
    fn scale(self) -> f64 {
        self as f64
    }
}
impl Scale for u64 {
    fn scale(self) -> f64 {
        self as f64
    }
}
impl Scale for f64 {
    fn scale(self) -> f64 {
        self
    }
}

fn entry<'a>(
    name: &'static str,
    bytes_or_items: impl Scale,
    run: impl FnMut() + 'a,
) -> WorkflowEntry<'a> {
    WorkflowEntry {
        name,
        bytes_or_items: bytes_or_items.scale(),
        run: Box::new(run),
    }
}

fn print_table(rows: &[Row]) {
    println!("name\tmedian_ms\tp95_ms\tmin_ms\tmax_ms\tsamples\tbytes_or_items");
    for row in rows {
        println!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}",
            row.name,
            rounded(row.median_ms),
            rounded(row.p95_ms),
            rounded(row.min_ms),
            rounded(row.max_ms),
            row.samples,
            row.bytes_or_items,
        );
    }
}

fn emit(row: &Row) {
    println!(
        "{}",
        serde_json::to_string(&row_json(row)).expect("serialize row")
    );
    let _ = std::io::stdout().flush();
}

struct TempDir(PathBuf);

impl TempDir {
    fn create(tag: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("omni-perf-pass2-{tag}-{}", std::process::id()));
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

fn git_sha() -> String {
    Command::new("git")
        .args(["rev-parse", "--short=8", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_owned())
        .unwrap_or_else(|| "unknown".to_owned())
}

// --- Deterministic synthetic fixture builders ---

fn build_sharp_blocks_rgba(width: u32, height: u32) -> RgbaImage {
    let mut img = RgbaImage::new(width, height);
    let block = (width / 8).max(16);
    for (x, y, px) in img.enumerate_pixels_mut() {
        let bx = (x / block) % 4;
        let by = (y / block) % 4;
        let color = match (bx + by) % 4 {
            0 => [24, 38, 64, 255],
            1 => [224, 210, 185, 255],
            2 => [190, 56, 48, 255],
            _ => [42, 138, 122, 255],
        };
        *px = Rgba(color);
    }
    img
}

fn build_rough_polygon(points: usize, width: u32, height: u32) -> Vec<(f64, f64)> {
    let cx = width as f64 * 0.5;
    let cy = height as f64 * 0.5;
    let rx = width as f64 * 0.25;
    let ry = height as f64 * 0.25;
    let mut rng = Rng::new(0x5EED_0200_0001);
    (0..points)
        .map(|i| {
            let angle = std::f64::consts::TAU * (i as f64 / points as f64);
            let jitter_x = ((rng.next() % 11) as f64) - 5.0;
            let jitter_y = ((rng.next() % 11) as f64) - 5.0;
            (
                cx + angle.cos() * rx + jitter_x,
                cy + angle.sin() * ry + jitter_y,
            )
        })
        .collect()
}

fn build_gradient_rgba(width: u32, height: u32, shift: u32) -> RgbaImage {
    let mut img = RgbaImage::new(width, height);
    for (x, y, px) in img.enumerate_pixels_mut() {
        let r = ((x + shift) * 255 / width.max(1)) as u8;
        let g = (y * 255 / height.max(1)) as u8;
        let b = ((x ^ y).wrapping_add(shift) % 256) as u8;
        *px = Rgba([r, g, b, 255]);
    }
    img
}

fn build_flood_rgba(width: u32, height: u32) -> RgbaImage {
    let mut img = RgbaImage::new(width, height);
    let cx = width as i32 / 2;
    let cy = height as i32 / 2;
    let r2 = (width.min(height) as i32 / 3).pow(2);
    for (x, y, px) in img.enumerate_pixels_mut() {
        let dx = x as i32 - cx;
        let dy = y as i32 - cy;
        if dx * dx + dy * dy <= r2 {
            let wobble = ((x + y) % 12) as u8;
            *px = Rgba([180 + wobble, 200 + wobble / 2, 220 + wobble / 2, 255]);
        } else {
            *px = Rgba([20, 30, 50, 255]);
        }
    }
    img
}

fn build_large_svg(elements: usize) -> String {
    let mut rng = Rng::new(0x5EED_0200_0005);
    let mut svg = String::with_capacity(elements * 220 + 256);
    svg.push_str(
        r##"<?xml version="1.0" encoding="UTF-8"?>
<!-- Synthetic SVG for pass-2 optimize baseline -->
<svg xmlns="http://www.w3.org/2000/svg" width="1200" height="800" viewBox="0 0 1200 800">
<defs><linearGradient id="unusedGrad"><stop offset="0%" stop-color="#000"/><stop offset="100%" stop-color="#fff"/></linearGradient></defs>
<g id="layer1">
"##,
    );
    for i in 0..elements {
        let x = (rng.next() % 1100) as f64 + 0.123456;
        let y = (rng.next() % 700) as f64 + 0.654321;
        let w = (rng.next() % 80 + 5) as f64 + 0.333333;
        let h = (rng.next() % 60 + 5) as f64 + 0.777777;
        let r = rng.next() % 256;
        let g = rng.next() % 256;
        let b = rng.next() % 256;
        if i % 5 == 0 {
            svg.push_str(&format!(
                "<!-- comment number {i} filler metadata block -->\n"
            ));
        }
        if i % 2 == 0 {
            svg.push_str(&format!(
                r#"<rect id="r{i}" x="{x:.6}" y="{y:.6}" width="{w:.6}" height="{h:.6}" fill="rgb({r},{g},{b})" stroke="none" opacity="0.950000"/>"#
            ));
        } else {
            svg.push_str(&format!(
                r#"<path id="p{i}" d="M {x:.6} {y:.6} L {:.6} {y:.6} L {:.6} {:.6} Z" fill="rgb({r},{g},{b})"/>"#,
                x + w,
                x + w * 0.5,
                y + h,
            ));
        }
        svg.push('\n');
    }
    svg.push_str("</g>\n</svg>\n");
    svg
}

fn build_trace_png(path: &Path, width: u32, height: u32) {
    let mut img = RgbaImage::new(width, height);
    for (x, y, px) in img.enumerate_pixels_mut() {
        let c = if x > width / 8 && x < width * 3 / 8 && y > height / 8 && y < height * 3 / 8 {
            [220, 48, 40, 255]
        } else if (x as i32 - (width * 2 / 3) as i32).pow(2)
            + (y as i32 - (height / 2) as i32).pow(2)
            < (width as i32 / 5).pow(2)
        {
            [36, 112, 200, 255]
        } else if y > height * 5 / 8 && x < width / 2 {
            [40, 168, 92, 255]
        } else {
            [248, 246, 240, 255]
        };
        *px = Rgba(c);
    }
    img.save(path).expect("write trace png");
}

fn make_raw_rgb_image_stream(width: u32, height: u32, seed: u64) -> Stream {
    let mut rng = Rng::new(seed);
    let mut data = Vec::with_capacity((width * height * 3) as usize);
    for y in 0..height {
        for x in 0..width {
            let r = ((x * 255 / width.max(1)).wrapping_add((rng.next() & 7) as u32)) as u8;
            let g = ((y * 255 / height.max(1)).wrapping_add((rng.next() & 7) as u32)) as u8;
            let b = ((x ^ y) % 256) as u8;
            data.push(r);
            data.push(g);
            data.push(b);
        }
    }
    let mut dict = Dictionary::new();
    dict.set("Type", Object::Name(b"XObject".to_vec()));
    dict.set("Subtype", Object::Name(b"Image".to_vec()));
    dict.set("Width", width as i64);
    dict.set("Height", height as i64);
    dict.set("ColorSpace", Object::Name(b"DeviceRGB".to_vec()));
    dict.set("BitsPerComponent", 8i64);
    Stream::new(dict, data)
}

fn build_pdf_with_images(
    pages: usize,
    distinct_images: usize,
    img_w: u32,
    img_h: u32,
    shared_resources: bool,
) -> Vec<u8> {
    let mut doc = Document::with_version("1.7");
    let root = doc.new_object_id();

    let mut font = Dictionary::new();
    font.set("Type", Object::Name(b"Font".to_vec()));
    font.set("Subtype", Object::Name(b"Type1".to_vec()));
    font.set("BaseFont", Object::Name(b"Helvetica".to_vec()));
    let font_id = doc.add_object(font);

    let mut image_ids = Vec::with_capacity(distinct_images);
    for i in 0..distinct_images {
        image_ids.push(doc.add_object(make_raw_rgb_image_stream(
            img_w,
            img_h,
            0x5EED_0200_1000 + (i as u64) * 2,
        )));
    }

    let shared_res_id = if shared_resources {
        let mut fonts = Dictionary::new();
        fonts.set("F1", font_id);
        let mut xobjects = Dictionary::new();
        for (idx, &img_id) in image_ids.iter().enumerate() {
            xobjects.set(format!("Im{idx}"), img_id);
        }
        let mut res = Dictionary::new();
        res.set("Font", fonts);
        if !image_ids.is_empty() {
            res.set("XObject", xobjects);
        }
        Some(doc.add_object(res))
    } else {
        None
    };

    let mut page_ids = Vec::with_capacity(pages);
    for i in 0..pages {
        let mut ops = vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec![Object::Name(b"F1".to_vec()), 12.into()]),
            Operation::new("Td", vec![72.into(), 720.into()]),
            Operation::new(
                "Tj",
                vec![Object::string_literal(format!(
                    "Pass-2 PDF page {i} synthetic text line for benchmark measurement."
                ))],
            ),
            Operation::new("ET", vec![]),
        ];
        let mut page_xobj = Dictionary::new();
        if !image_ids.is_empty() {
            let img_idx = i % image_ids.len();
            let name = format!("Im{img_idx}");
            if !shared_resources {
                page_xobj.set(name.as_str(), image_ids[img_idx]);
            }
            ops.push(Operation::new("q", vec![]));
            ops.push(Operation::new(
                "cm",
                vec![
                    200.into(),
                    0.into(),
                    0.into(),
                    200.into(),
                    72.into(),
                    400.into(),
                ],
            ));
            ops.push(Operation::new("Do", vec![Object::Name(name.into_bytes())]));
            ops.push(Operation::new("Q", vec![]));
        }
        let content = Content { operations: ops };
        let content_id = doc.add_object(Stream::new(
            Dictionary::new(),
            content.encode().expect("encode pdf content"),
        ));
        let mut page = Dictionary::new();
        page.set("Type", Object::Name(b"Page".to_vec()));
        page.set("Parent", root);
        page.set("Contents", content_id);
        if !shared_resources {
            let mut fonts = Dictionary::new();
            fonts.set("F1", font_id);
            let mut res = Dictionary::new();
            res.set("Font", fonts);
            if !image_ids.is_empty() {
                res.set("XObject", page_xobj);
            }
            page.set("Resources", doc.add_object(res));
        }
        page_ids.push(doc.add_object(page));
    }

    let mut tree = Dictionary::new();
    tree.set("Type", Object::Name(b"Pages".to_vec()));
    tree.set("Count", pages as i64);
    tree.set(
        "Kids",
        page_ids
            .iter()
            .map(|&id| id.into())
            .collect::<Vec<Object>>(),
    );
    tree.set("MediaBox", vec![0.into(), 0.into(), 612.into(), 792.into()]);
    if let Some(res_id) = shared_res_id {
        tree.set("Resources", res_id);
    }
    doc.objects.insert(root, Object::Dictionary(tree));

    let mut catalog = Dictionary::new();
    catalog.set("Type", Object::Name(b"Catalog".to_vec()));
    catalog.set("Pages", root);
    let catalog_id = doc.add_object(catalog);
    doc.trailer.set("Root", catalog_id);

    let mut out = Vec::new();
    doc.save_to(&mut out).expect("save synthetic pdf");
    out
}

fn build_truncated_pdf(pages: usize) -> Vec<u8> {
    let mut bytes = build_pdf_with_images(pages, 0, 0, 0, true);
    if let Some(pos) = bytes.windows(4).rposition(|w| w == b"xref") {
        bytes.truncate(pos + 2);
    } else {
        let len = bytes.len();
        bytes.truncate(len.saturating_sub(64));
    }
    bytes
}

fn build_prose(target: usize) -> String {
    let mut rng = Rng::new(0x5EED_0200_0016);
    let mut out = String::with_capacity(target + 256);
    let mut idx = 0usize;
    while out.len() < target {
        let a = rng.word();
        let b = rng.word();
        let word = if idx % 7 == 0 {
            "Paragraph"
        } else {
            "paragraph"
        };
        out.push_str(&format!(
            "Section {idx} {word} discusses {a} and {b} across local workflows without external telemetry.\n"
        ));
        idx += 1;
    }
    out.truncate(target);
    out
}

fn build_grid_1m(rows: usize, cols: usize) -> Vec<Vec<String>> {
    let mut grid = Vec::with_capacity(rows);
    for r in 0..rows {
        let mut row = Vec::with_capacity(cols);
        for c in 0..cols {
            if r % 997 == 0 && c == 3 {
                row.push(format!("Needle-{r}"));
            } else if c == 0 {
                row.push(format!("{}", (rows - r) as u64 * 13 % 100_000));
            } else if c == 1 {
                row.push(if r % 3 == 0 { "alpha" } else { "beta" }.to_owned());
            } else {
                row.push(format!("v{r}_{c}"));
            }
        }
        grid.push(row);
    }
    grid
}

fn build_quoted_rows(rows: usize, cols: usize) -> Vec<Vec<String>> {
    let mut out = Vec::with_capacity(rows);
    for r in 0..rows {
        let mut row = Vec::with_capacity(cols);
        for c in 0..cols {
            if (r + c) % 4 == 0 {
                row.push(format!("item {r}, \"quoted\" col {c}"));
            } else {
                row.push(format!("cell_{r}_{c}"));
            }
        }
        out.push(row);
    }
    out
}

fn build_ods_sheets(sheet_count: usize, rows: usize, cols: usize) -> Vec<OdsSheet> {
    (0..sheet_count)
        .map(|s| {
            let mut data = Vec::with_capacity(rows);
            for r in 0..rows {
                let mut row = Vec::with_capacity(cols);
                for c in 0..cols {
                    let cell = match c % 3 {
                        0 => OdsCell::Number((r * cols + c) as f64 * 0.5),
                        1 => OdsCell::Bool((r + c) % 2 == 0),
                        _ => OdsCell::Text(format!("s{s}_r{r}_c{c}")),
                    };
                    row.push(cell);
                }
                data.push(row);
            }
            OdsSheet {
                name: format!("Sheet{}", s + 1),
                rows: data,
            }
        })
        .collect()
}

fn build_table_pdf_data(rows: usize, cols: usize) -> Table {
    let header = Some((0..cols).map(|c| format!("Col{c}")).collect());
    let data = (0..rows)
        .map(|r| (0..cols).map(|c| format!("R{r}C{c} val")).collect())
        .collect();
    Table {
        name: "Pass2".to_owned(),
        header,
        rows: data,
    }
}

fn build_xml_2mib(elements: usize) -> String {
    let mut rng = Rng::new(0x5EED_0200_0022);
    let mut xml = String::with_capacity(elements * 140 + 128);
    xml.push_str(r#"<?xml version="1.0" encoding="UTF-8"?><root xmlns="urn:omni:perf">"#);
    for i in 0..elements {
        let a = rng.word();
        let b = rng.word();
        xml.push_str(&format!(
            r#"<item id="{i}" kind="{a}" flag="{}"><title>{a} {b}</title><value>{}</value></item>"#,
            i % 2 == 0,
            i * 3
        ));
    }
    xml.push_str("</root>");
    xml
}

fn build_rtf_styled(paragraphs: usize) -> String {
    let mut rng = Rng::new(0x5EED_0200_0023);
    let mut rtf = String::with_capacity(paragraphs * 400 + 256);
    rtf.push_str(r"{\rtf1\ansi\ansicpg1252\deff0{\fonttbl{\f0 Helvetica;}{\f1 Courier New;}}");
    for i in 0..paragraphs {
        let a = rng.word();
        let b = rng.word();
        rtf.push_str(&format!(
            "\\pard\\sa120\\b Paragraph {i}\\b0  \\i {a}\\i0  caf\\u233? \\u8212? {b} with extra styled words and unicode escapes for pass-2 baseline measurement text padding {a} {b} {a} {b}.\\par\n"
        ));
    }
    rtf.push('}');
    rtf
}

fn build_cbz(path: &Path, pages: usize, width: u32, height: u32) {
    let file = fs::File::create(path).expect("create cbz");
    let mut zip = ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    for page in 0..pages {
        let img =
            image::DynamicImage::ImageRgba8(build_gradient_rgba(width, height, page as u32 * 13))
                .to_rgb8();
        let mut buf = std::io::Cursor::new(Vec::new());
        img.write_to(&mut buf, image::ImageFormat::Jpeg)
            .expect("encode comic page jpeg");
        zip.start_file(format!("page-{page:04}.jpg"), opts)
            .expect("start cbz entry");
        zip.write_all(&buf.into_inner()).expect("write cbz page");
    }
    zip.finish().expect("finish cbz");
}

fn build_collision_fixture(zip_path: &Path, dest_dir: &Path, entries: usize) {
    fs::create_dir_all(dest_dir).expect("create dest dir");
    let file = fs::File::create(zip_path).expect("create collision zip");
    let mut zip = ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    for i in 0..entries {
        let name = format!("dir{}/file_{i:05}.txt", i % 20);
        zip.start_file(&name, opts).expect("start zip entry");
        zip.write_all(b"x").expect("write zip entry");
        if i % 2 == 0 {
            let p = dest_dir.join(&name);
            if let Some(parent) = p.parent() {
                fs::create_dir_all(parent).expect("create subdir");
            }
            fs::write(&p, b"y").expect("write existing file");
        }
    }
    zip.finish().expect("finish collision zip");
}

fn build_archive_create_entries(dir: &Path, count: usize, file_size: usize) -> Vec<Entry> {
    fs::create_dir_all(dir).expect("create archive input dir");
    let mut rng = Rng::new(0x5EED_0200_0027);
    let mut entries = Vec::with_capacity(count);
    let mut block = vec![0u8; file_size];
    for i in 0..count {
        for chunk in block.chunks_mut(8) {
            let v = rng.next().to_le_bytes();
            let n = chunk.len();
            chunk.copy_from_slice(&v[..n]);
        }
        // Make roughly half semi-compressible.
        if i % 2 == 0 {
            for b in block.iter_mut().step_by(2) {
                *b = b'a' + (*b % 8);
            }
        }
        let name = format!("file_{i:04}.bin");
        let path = dir.join(&name);
        fs::write(&path, &block).expect("write archive input");
        entries.push(Entry::file(&path, name).expect("entry"));
    }
    entries
}

fn build_epub_chapters(chapters: usize, target_bytes: usize) -> Vec<EpubChapter> {
    let prose = build_prose(target_bytes);
    (0..chapters)
        .map(|i| EpubChapter::new(format!("Chapter {}", i + 1), prose.clone()))
        .collect()
}

fn build_satb_musicxml(measures: usize) -> String {
    let mut xml = String::with_capacity(measures * 900 + 512);
    xml.push_str(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<score-partwise version="4.0">
  <part-list>
    <score-part id="P1"><part-name>Soprano</part-name></score-part>
    <score-part id="P2"><part-name>Alto</part-name></score-part>
    <score-part id="P3"><part-name>Tenor</part-name></score-part>
    <score-part id="P4"><part-name>Bass</part-name></score-part>
  </part-list>
"#,
    );
    let parts = [
        ("P1", "G", 2, "C", 5),
        ("P2", "G", 2, "G", 4),
        ("P3", "G", 2, "E", 4),
        ("P4", "F", 4, "C", 3),
    ];
    for (id, sign, line, step, octave) in parts {
        xml.push_str(&format!("  <part id=\"{id}\">\n"));
        for m in 1..=measures {
            xml.push_str(&format!("    <measure number=\"{m}\">\n"));
            if m == 1 {
                xml.push_str(&format!(
                    "      <attributes><divisions>1</divisions><key><fifths>0</fifths></key><time><beats>4</beats><beat-type>4</beat-type></time><clef><sign>{sign}</sign><line>{line}</line></clef></attributes>\n"
                ));
            }
            for beat in 0..4 {
                let s = ["C", "D", "E", "F", "G", "A", "B"][(m + beat) % 7];
                let _ = step;
                xml.push_str(&format!(
                    "      <note><pitch><step>{s}</step><octave>{octave}</octave></pitch><duration>1</duration><type>quarter</type></note>\n"
                ));
            }
            xml.push_str("    </measure>\n");
        }
        xml.push_str("  </part>\n");
    }
    xml.push_str("</score-partwise>\n");
    xml
}

fn build_odt_styled(paragraphs: usize) -> Vec<u8> {
    let mut body = String::with_capacity(paragraphs * 120);
    let mut rng = Rng::new(0x5EED_0200_0030);
    for i in 0..paragraphs {
        let a = rng.word();
        let b = rng.word();
        let style = if i % 2 == 0 { "P1" } else { "P2" };
        body.push_str(&format!(
            "<text:p text:style-name=\"{style}\">Paragraph {i} with <text:span text:style-name=\"T1\">{a}</text:span> and {b}.</text:p>"
        ));
    }
    let content = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" xmlns:style="urn:oasis:names:tc:opendocument:xmlns:style:1.0" xmlns:fo="urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0" office:version="1.2">
<office:automatic-styles>
  <style:style style:name="P1" style:family="paragraph"><style:paragraph-properties fo:margin-bottom="0.2cm"/></style:style>
  <style:style style:name="P2" style:family="paragraph"><style:paragraph-properties fo:text-align="center"/></style:style>
  <style:style style:name="T1" style:family="text"><style:text-properties fo:font-weight="bold"/></style:style>
</office:automatic-styles>
<office:body><office:text>{body}</office:text></office:body></office:document-content>"#
    );
    let cursor = std::io::Cursor::new(Vec::new());
    let mut writer = ZipWriter::new(cursor);
    let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    writer
        .start_file("mimetype", stored)
        .expect("mimetype member");
    writer
        .write_all(b"application/vnd.oasis.opendocument.text")
        .expect("write mimetype");
    writer
        .start_file("content.xml", SimpleFileOptions::default())
        .expect("content member");
    writer.write_all(content.as_bytes()).expect("write content");
    writer.finish().expect("finish odt").into_inner()
}

fn main() {
    let started = Instant::now();
    let mut json_out: Option<PathBuf> = None;
    let mut table = false;
    let mut list = false;
    let mut samples = DEFAULT_SAMPLES;
    let mut names: Vec<String> = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--json" => json_out = Some(PathBuf::from(args.next().expect("--json needs a path"))),
            "--table" => table = true,
            "--list" => list = true,
            "--runs" => {
                samples = args
                    .next()
                    .expect("--runs needs a count")
                    .parse()
                    .expect("--runs takes a number");
            }
            _ if arg.starts_with("--") => panic!("unknown flag {arg}"),
            _ => names.push(arg),
        }
    }
    assert!(samples >= 1, "--runs must be at least 1");

    let fixtures = TempDir::create("fixtures");
    let dir = fixtures.0.clone();

    // --- Prepare fixtures once outside timed loops ---
    let lasso_img = build_sharp_blocks_rgba(1024, 1024);
    let lasso_poly = build_rough_polygon(40, 1024, 1024);

    let adjust_img = build_gradient_rgba(2048, 2048, 0);
    let adjust_cfg = ColorAdjustments::default()
        .with_exposure(0.5)
        .with_contrast(0.5)
        .with_highlights(0.5)
        .with_shadows(0.5)
        .with_saturation(0.5)
        .with_sharpness(0.5)
        .with_black_point(0.05)
        .with_mid_point(0.55)
        .with_white_point(0.95);

    let hist_img = build_gradient_rgba(2048, 2048, 17);
    let flood_img = build_flood_rgba(2048, 2048);

    let large_svg = build_large_svg(5_000);
    let trace_png_path = dir.join("trace-512.png");
    build_trace_png(&trace_png_path, 512, 512);

    let compress_pdf_bytes = build_pdf_with_images(20, 10, 128, 128, false);
    let repair_pdf_bytes = build_truncated_pdf(100);
    let archive_pdf_bytes = build_pdf_with_images(40, 0, 0, 0, true);

    let merge_paths: Vec<PathBuf> = (0..5)
        .map(|i| {
            let p = dir.join(format!("merge-norm-{i}.pdf"));
            fs::write(&p, build_pdf_with_images(20, 0, 0, 0, true)).expect("write merge pdf");
            p
        })
        .collect();
    let merge_plan = MergePlan {
        inputs: merge_paths
            .iter()
            .map(|p| MergeInput::new(p.clone()))
            .collect(),
        wrap: true,
        size: Some(PageSize::Letter),
    };

    let split_bytes = build_pdf_with_images(100, 0, 0, 0, true);
    let split_source = PdfSource::load(&split_bytes).expect("load split pdf");
    let split_limit = ((split_bytes.len() / 5).max(8 * 1024)) as u64;

    let redact_bytes = build_pdf_with_images(50, 0, 0, 0, true);
    let redact_scrubs: Vec<PageScrub> = (0..5)
        .map(|i| PageScrub {
            page: (i * 10) as u32,
            rects: vec![(70.0, 710.0, 220.0, 740.0)],
            images: Vec::new(),
        })
        .collect();

    let extract_bytes = build_pdf_with_images(60, 40, 32, 32, false);
    let extract_doc = pdf_extract::load_unprotected(&extract_bytes).expect("load extract pdf");

    let overlay_a = build_gradient_rgba(1200, 1600, 0);
    let overlay_b = build_gradient_rgba(1200, 1600, 5);

    let checksum_path = dir.join("checksum-32mib.bin");
    {
        let mut f = fs::File::create(&checksum_path).expect("create 32mib file");
        let mut rng = Rng::new(0x5EED_0200_0015);
        let mut buf = vec![0u8; 64 * 1024];
        for _ in 0..(32 * MIB / buf.len()) {
            for chunk in buf.chunks_mut(8) {
                chunk.copy_from_slice(&rng.next().to_le_bytes());
            }
            f.write_all(&buf).expect("write checksum chunk");
        }
    }

    let prose_2mib = build_prose(2 * MIB);

    let grid_1m = build_grid_1m(100_000, 10);
    let grid_order: Vec<usize> = (0..grid_1m.len()).collect();
    let mut sheet_filters = SheetFilters::new();
    sheet_filters.add(SheetFilter {
        col: 1,
        op: FilterOp::Eq,
        operand: "alpha".to_owned(),
    });

    let quoted_rows = build_quoted_rows(100_000, 8);
    let ods_sheets = build_ods_sheets(3, 10_000, 10);
    let table_data = build_table_pdf_data(5_000, 20);
    let xml_2mib = build_xml_2mib(15_000);
    let rtf_2mib = build_rtf_styled(5_000);

    let cbz_40_path = dir.join("comic-40.cbz");
    build_cbz(&cbz_40_path, 40, 800, 1200);
    let cbz_30_path = dir.join("comic-30.cbz");
    build_cbz(&cbz_30_path, 30, 800, 1200);
    let cbz_png_out = dir.join("comic-pngs");

    let collision_zip = dir.join("collision-5000.zip");
    let collision_dest = dir.join("collision-dest");
    build_collision_fixture(&collision_zip, &collision_dest, 2_000);

    let archive_in_dir = dir.join("archive-in");
    let archive_entries = build_archive_create_entries(&archive_in_dir, 500, 20 * 1024);
    let archive_out = dir.join("archive-out.zip");

    let epub_chapters = build_epub_chapters(40, 50 * 1024);
    let musicxml = build_satb_musicxml(300);

    let odt_bytes = build_odt_styled(2_000);
    let odt_path = dir.join("roundtrip.odt");
    fs::write(&odt_path, &odt_bytes).expect("write odt fixture");

    // --- Registry (30 pass-2 workflows) ---
    let mut registry: Vec<WorkflowEntry<'_>> = Vec::new();

    registry.push(entry("smart_lasso_snap", 1024usize * 1024, || {
        let out = smart_lasso::snap(&lasso_img, &lasso_poly, 12);
        assert!(!out.is_empty());
    }));

    registry.push(entry("image_adjust_apply", 2048usize * 2048, || {
        let out = adjust_cfg.apply(adjust_img.clone());
        assert_eq!(out.dimensions(), (2048, 2048));
    }));

    registry.push(entry("image_histogram_compute", 2048usize * 2048, || {
        let h = Histogram::compute(&hist_img);
        assert_eq!(h.total(), 2048 * 2048);
    }));

    registry.push(entry("image_instant_alpha_flood", 2048usize * 2048, || {
        let m = image_selection::flood_mask(&flood_img, (1024, 1024), 32);
        assert!(m.is_some());
    }));

    registry.push(entry("svg_optimize", large_svg.len(), || {
        let out = optimize_svg(&large_svg, Some(2)).expect("optimize svg");
        assert!(out.len() < large_svg.len());
    }));

    registry.push(entry("vector_trace_image", 512usize * 512, || {
        let traced = trace_image(
            &trace_png_path,
            TraceMode::Color,
            TraceDetail::Medium,
            &|| false,
        )
        .expect("trace image");
        assert!(!traced.svg.is_empty());
    }));

    registry.push(entry("pdf_compress", compress_pdf_bytes.len(), || {
        let res = pdf_compress::compress(
            &compress_pdf_bytes,
            &CompressPreset::Recommended.settings(),
            &mut |_| Ok(()),
        )
        .expect("compress pdf");
        assert!(!res.bytes.is_empty());
    }));

    registry.push(entry("pdf_repair", repair_pdf_bytes.len(), || {
        let rep = pdf_repair::repair(&repair_pdf_bytes).expect("repair pdf");
        assert_eq!(rep.pages, 100);
    }));

    registry.push(entry(
        "pdf_archive_convert",
        archive_pdf_bytes.len(),
        || {
            let (out, _report) =
                pdf_archive::convert(&archive_pdf_bytes, &pdf_archive::system_font, &|| Ok(()))
                    .expect("pdf/a convert");
            assert!(!out.is_empty());
        },
    ));

    registry.push(entry("pdf_merge_normalized", 100usize, || {
        let (out, pages) = pdf_merge::merge(&merge_plan, &|_| Ok(())).expect("merge normalized");
        assert_eq!(pages, 100);
        assert!(!out.is_empty());
    }));

    registry.push(entry("pdf_split_max_bytes", split_bytes.len(), || {
        let (parts, _notice) = pdf_split::plan_parts(
            &split_source,
            &SplitMode::MaxBytes(split_limit),
            "split",
            &|| Ok(()),
        )
        .expect("plan split max bytes");
        assert!(parts.len() > 1);
    }));

    registry.push(entry("pdf_redact_finish", redact_bytes.len(), || {
        let out =
            pdf_redact::finish_redaction(&redact_bytes, &redact_scrubs).expect("finish redaction");
        assert!(!out.is_empty());
    }));

    registry.push(entry("pdf_extract_images", extract_bytes.len(), || {
        let mut count = 0usize;
        let _summary = pdf_extract::extract_images(&extract_doc, &[], 1, &|| Ok(()), &mut |_img| {
            count += 1;
            Ok(())
        })
        .expect("extract images");
        assert_eq!(count, 40);
    }));

    registry.push(entry("pdf_compare_overlay", 1200usize * 1600, || {
        let ov = pdf_compare::overlay(&overlay_a, &overlay_b, OverlayStyle::default());
        assert_eq!(ov.image.dimensions(), (1200, 1600));
    }));

    registry.push(entry("checksum_sha256_file", 32usize * MIB, || {
        let digest =
            checksum::sha256_file(&checksum_path, (64 * MIB) as u64).expect("sha256 digest");
        assert_eq!(digest.len(), 64);
    }));

    registry.push(entry(
        "document_find_case_insensitive",
        prose_2mib.len(),
        || {
            let matches = document_text::find_matches(&prose_2mib, "paragraph", false);
            assert!(!matches.is_empty());
        },
    ));

    registry.push(entry("sheet_find_1m_cells", 1_000_000usize, || {
        let matches =
            sheet_edit::find_matches(&grid_order, 10, "needle", |r, c| grid_1m[r][c].as_str());
        assert!(!matches.is_empty());
    }));

    registry.push(entry("sheet_sort_and_filter_100k", 100_000usize, || {
        let order = sheet_edit::visible_order(
            grid_1m.len(),
            10,
            false,
            &sheet_filters,
            Some((0, false)),
            |r, c| grid_1m[r][c].as_str(),
        );
        assert!(!order.is_empty());
    }));

    registry.push(entry("sheet_write_table", 800_000usize, || {
        let out = sheet_convert::write_table(&quoted_rows, ',', false, "\n");
        assert!(!out.is_empty());
    }));

    registry.push(entry("ods_write_workbook", 300_000usize, || {
        let out = ods_write::write(&ods_sheets).expect("write ods");
        assert!(!out.is_empty());
    }));

    registry.push(entry("table_pdf_document", 100_000usize, || {
        let (html, _setup) = table_pdf::document(
            "Pass2 Table",
            std::slice::from_ref(&table_data),
            Orientation::Auto,
            false,
        )
        .expect("table pdf document");
        assert!(!html.is_empty());
    }));

    registry.push(entry("xml_tree_parse", xml_2mib.len(), || {
        let tree = XmlTree::parse(&xml_2mib).expect("parse xml tree");
        assert!(tree.local(tree.root()) == Some("root"));
    }));

    registry.push(entry("rtf_read", rtf_2mib.len(), || {
        let doc = rtf::read_rtf(rtf_2mib.as_bytes()).expect("read rtf");
        assert!(doc.model.blocks.len() >= 5_000);
    }));

    registry.push(entry("comics_export_pdf", 40usize, || {
        let pdf = comics::export_pdf(&cbz_40_path, &mut |_, _| Ok(())).expect("comics export pdf");
        assert!(!pdf.is_empty());
    }));

    registry.push(entry("comics_export_pngs", 30usize, || {
        let _ = fs::remove_dir_all(&cbz_png_out);
        fs::create_dir_all(&cbz_png_out).expect("create comic png out");
        let files =
            comics::export_pngs(&cbz_30_path, &cbz_png_out, "page", None, &mut |_, _| Ok(()))
                .expect("comics export pngs");
        assert_eq!(files.len(), 30);
    }));

    registry.push(entry("archive_extract_collisions", 2_000usize, || {
        let found = archive_extract::collisions(&collision_zip, &collision_dest, &[], None)
            .expect("collisions");
        assert_eq!(found.len(), 1_000);
    }));

    registry.push(entry("archive_create_write", 500usize * 20 * 1024, || {
        let _ = fs::remove_file(&archive_out);
        let opts = CreateOptions::new(ArchiveFormat::Zip(ZipMethod::Deflate));
        let skipped = archive_create::write(
            &archive_entries,
            &opts,
            &archive_out,
            &|| false,
            &mut |_| {},
        )
        .expect("archive create write");
        assert!(skipped.is_empty());
    }));

    registry.push(entry(
        "epub_pdf_paginate_export",
        40usize * 50 * 1024,
        || {
            let book = epub_pdf::paginate_chapters(&epub_chapters);
            assert!(!book.pages.is_empty());
        },
    ));

    registry.push(entry("score_read_musicxml", musicxml.len(), || {
        let reading = score::read(&musicxml);
        assert!(!reading.score.parts.is_empty());
    }));

    registry.push(entry("odt_read_and_patch_save", odt_bytes.len(), || {
        let doc = odt::read_odt(&odt_bytes).expect("read odt");
        let raw = odt::raw_parts(&odt_bytes);
        let mut model = doc.model.clone();
        if let Some(first) = model.blocks.first_mut()
            && let Some(runs) = first.runs_mut()
            && let Some(run) = runs.first_mut()
            && let document_text::Run::Span { text, .. } = run
        {
            text.push_str(" (patched)");
        }
        let saved = odt::save_odt_guarded(&odt_path, &raw, &model, &mut |_| Ok(()))
            .expect("save odt guarded");
        assert!(!saved.model.blocks.is_empty());
        // Restore original bytes so every iteration starts identically.
        fs::write(&odt_path, &odt_bytes).expect("restore odt fixture");
    }));

    if list {
        for workflow in &registry {
            println!("{}", workflow.name);
        }
        return;
    }

    let selected: Vec<_> = if names.is_empty() {
        registry
    } else {
        let mut selected = Vec::with_capacity(names.len());
        for name in &names {
            let index = registry
                .iter()
                .position(|workflow| workflow.name == name.as_str())
                .unwrap_or_else(|| panic!("unknown workflow {name}; run perf_pass2 --list"));
            selected.push(registry.swap_remove(index));
        }
        selected
    };

    let mut rows = Vec::with_capacity(selected.len());
    for workflow in selected {
        let row = bench(
            workflow.name,
            workflow.bytes_or_items,
            samples,
            workflow.run,
        );
        emit(&row);
        rows.push(row);
    }

    if table {
        print_table(&rows);
    }

    if let Some(out) = json_out {
        if let Some(parent) = out.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let sha = git_sha();
        let document = json!({
            "meta": {
                "harness": "crates/omni-core/src/bin/perf_pass2.rs",
                "git_sha": sha,
                "build_profile": if cfg!(debug_assertions) {
                    "debug (workspace hot-dep opt-level=3)"
                } else {
                    "release"
                },
                "warmup": WARMUP,
                "samples": samples,
                "unit": "ms",
                "host": format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
                "elapsed_total_s": rounded(started.elapsed().as_secs_f64()),
            },
            "results": rows.iter().map(row_json).collect::<Vec<_>>(),
        });
        fs::write(
            &out,
            serde_json::to_string_pretty(&document).expect("serialize json"),
        )
        .expect("write json output");
    }
}
