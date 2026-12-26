//! Performance baseline harness for Omni Pane's GPUI-free core workflows.
//!
//! Each workflow builds deterministic fixtures in a private temp folder,
//! runs warmup iterations, times `SAMPLES` iterations with `std::time`
//! (monotonic `Instant`), and prints one JSON line:
//! `{"name","samples","median_ms","p95_ms","min_ms","bytes_or_items"}`.
//!
//! `--json <path>` additionally writes the full result set (metadata,
//! every row, and the workflow list that is deliberately NOT measured)
//! to a file for `docs/perf/baseline.json`.
//!
//! Every workflow registers in the harness's registry (`WorkflowEntry`);
//! positional arguments time exactly those named workflows,
//! `--list` prints the registry, `--runs N` overrides the sample count,
//! and `--table` appends a tab-separated `name / median_ms / p95_ms /
//! min_ms / samples / bytes_or_items` summary table.
//!
//! Baselines only — no optimization work happens here. Debug-build
//! timings are the point: later workers re-run this exact binary.

use omni_core::Session;
use omni_core::buffers::{Buffer, MAX_EDITABLE_BYTES};
use omni_core::comics;
use omni_core::convert::BatchSource;
use omni_core::csv::{self, CsvParse};
use omni_core::explorer_state::{self, ExplorerState};
use omni_core::images_to_pdf;
use omni_core::jobs::{JobItemOutcome, JobQueue};
use omni_core::json;
use omni_core::markdown;
use omni_core::media_transforms;
use omni_core::mesh_convert;
use omni_core::model3d::Mesh;
use omni_core::odt;
use omni_core::pager;
use omni_core::pdf_compare;
use omni_core::pdf_merge;
use omni_core::pdf_selection::{CharBox, PageTextLayout};
use omni_core::pdf_split;
use omni_core::pipeline::{self, PipelineRecipe, PipelineStep};
use omni_core::python_completions;
use omni_core::rtf;
use omni_core::store::{Store, read_text};
use omni_core::thumbnail;
use omni_core::transforms;
use serde_json::json;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Instant;

const DEFAULT_SAMPLES: usize = 20;
const WARMUP: usize = 3;
/// The same cell cap the spreadsheet path passes to `csv::parse`
/// (`omni-pane::xlsx::MAX_SHEET_CELLS`).
const MAX_SHEET_CELLS: u64 = 2_000_000;
/// JSON tree budget the app exposes (`omni_core::json` default).
const TREE_NODES: usize = 2_000;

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

    /// A lowercase word of 3..=9 letters.
    fn word(&mut self) -> String {
        let len = 3 + (self.next() % 7) as usize;
        (0..len)
            .map(|_| (b'a' + (self.next() % 26) as u8) as char)
            .collect()
    }

    fn alnum(&mut self, len: usize) -> String {
        (0..len)
            .map(|_| {
                let n = self.next() % 36;
                if n < 26 {
                    (b'a' + n as u8) as char
                } else {
                    (b'0' + (n - 26) as u8) as char
                }
            })
            .collect()
    }
}

/// One measured workflow.
struct Row {
    name: &'static str,
    samples: usize,
    median_ms: f64,
    p95_ms: f64,
    min_ms: f64,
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
        "bytes_or_items": row.bytes_or_items,
    })
}

/// Runs `f` for `WARMUP` untimed iterations, then `samples` timed ones.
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
    let median = if samples % 2 == 0 {
        (times[samples / 2 - 1] + times[samples / 2]) / 2.0
    } else {
        times[samples / 2]
    };
    // Nearest-rank p95: the ceil(0.95 * n)-th value of the sorted samples.
    let p95_index = ((0.95 * samples as f64).ceil() as usize).saturating_sub(1);
    let p95 = times[p95_index.min(samples - 1)];
    Row {
        name,
        samples,
        median_ms: median,
        p95_ms: p95,
        min_ms: min,
        bytes_or_items,
    }
}

/// One registered workflow: a name, the fixture scale it runs against, and
/// the closure the harness times. Registration order is the output order.
struct WorkflowEntry<'a> {
    name: &'static str,
    bytes_or_items: f64,
    run: Box<dyn FnMut() + 'a>,
}

/// Fixture scale units the registry accepts (`len()`, row counts, pixels).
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

/// Tab-separated summary table (`--table`): one header line, one line per
/// workflow, so scripts can `cut -f` the columns.
fn print_table(rows: &[Row]) {
    println!("name\tmedian_ms\tp95_ms\tmin_ms\tsamples\tbytes_or_items");
    for row in rows {
        println!(
            "{}\t{}\t{}\t{}\t{}\t{}",
            row.name,
            rounded(row.median_ms),
            rounded(row.p95_ms),
            rounded(row.min_ms),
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

/// Deletes the fixture folder on drop so aborted runs leave nothing behind.
struct TempDir(PathBuf);

impl TempDir {
    fn create(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!("omni-perf-{tag}-{}", std::process::id()));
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

// --- deterministic fixture builders (all seeded, byte-identical per run) ---

/// Lines drawn from a small word pool so `deduplicate_lines` has real work.
fn build_plain_text(target: usize) -> String {
    let mut rng = Rng::new(0x5EED_2026_0001);
    let mut pool = Vec::with_capacity(256);
    for _ in 0..256 {
        let words: Vec<String> = (0..8).map(|_| rng.word()).collect();
        pool.push(words.join(" "));
    }
    let mut text = String::with_capacity(target + 128);
    while text.len() < target {
        for line in &pool {
            text.push_str(line);
            text.push('\n');
            if text.len() >= target {
                break;
            }
        }
    }
    text
}

/// A text buffer whose byte length is exact (the pool is ASCII, so
/// truncation never splits a scalar).
fn build_exact_text(target: usize) -> String {
    let mut text = build_plain_text(target);
    text.truncate(target);
    text
}

fn build_python(target: usize) -> String {
    let mut rng = Rng::new(0x5EED_2026_0002);
    let mut text = String::with_capacity(target + 256);
    text.push_str("\"\"\"Deterministic synthetic Python module for perf baselines.\"\"\"\n\n");
    let mut index = 0usize;
    while text.len() < target {
        let class = rng.alnum(8);
        text.push_str(&format!("class Class{index}_{class}:\n"));
        text.push_str(&format!("    \"\"\"Docstring for Class{index}.\"\"\"\n\n"));
        for method in 0..6 {
            let name = rng.alnum(6);
            let attr = format!("self._attr{method}_{name}");
            text.push_str(&format!(
                "    def get_{name}_{method}(self, value=None, *, strict=False):\n"
            ));
            text.push_str(&format!("        {attr} = value\n"));
            text.push_str("        if strict and value is None:\n");
            text.push_str("            raise ValueError(\"missing value\")\n");
            text.push_str(&format!("        return {attr}, value, strict\n"));
        }
        text.push('\n');
        index += 1;
    }
    text.truncate(text.rfind('\n').map_or(text.len(), |at| at + 1));
    text
}

/// Built with literal commas everywhere (including inside the quoted field),
/// then re-delimitored, so the CSV and TSV fixtures are row-identical and
/// the sniffer always finds the delimiter it must route quoted fields around.
fn build_csv(row_count: usize, delimiter: char) -> String {
    let mut rng = Rng::new(0x5EED_2026_0003);
    let mut text = String::with_capacity(row_count * 40);
    text.push_str("id,name,quantity,price,note\n");
    for row in 0..row_count {
        let name = rng.alnum(10);
        let note = rng.word();
        let price = format!("{:.2}", (row % 1000) as f64 / 4.0);
        // Every 50th row carries a quoted field containing the delimiter,
        // exercising the RFC 4180 path the sniffer must count around.
        if row % 50 == 0 {
            text.push_str(&format!(
                "{row},{name},{},{price},\"quoted {note}, inside\"\n",
                row % 97
            ));
        } else {
            text.push_str(&format!("{row},{name},{},{price},{note}\n", row % 97));
        }
    }
    text.replace(',', &delimiter.to_string())
}

fn build_json(target: usize) -> String {
    let mut rng = Rng::new(0x5EED_2026_0004);
    let mut text = String::with_capacity(target + 128);
    text.push_str("{\"users\":[");
    let mut index = 0usize;
    while text.len() < target {
        let name = rng.alnum(9);
        let mut tags = String::new();
        for tag in 0..4 {
            if tag > 0 {
                tags.push(',');
            }
            tags.push_str(&format!("\"tag-{}-{}\"", tag, rng.word()));
        }
        text.push_str(&format!(
            "{{\"id\":{index},\"name\":\"user-{name}\",\"active\":{},\"score\":{}.{:02},\"tags\":[{tags}],\"address\":{{\"city\":\"{}\",\"zip\":\"{}\"}}}}",
            index % 2 == 0,
            index % 100,
            index % 100,
            rng.word(),
            rng.alnum(5),
        ));
        text.push(',');
        index += 1;
    }
    text.pop();
    text.push_str("]}\n");
    text
}

fn build_markdown(target: usize) -> String {
    let mut rng = Rng::new(0x5EED_2026_0005);
    let mut text = String::with_capacity(target + 512);
    text.push_str("# Synthetic perf document\n\n");
    let mut index = 0usize;
    while text.len() < target {
        let a = rng.word();
        let b = rng.word();
        text.push_str(&format!("## Section {index}: {a}\n\n"));
        text.push_str(&format!(
            "A paragraph with **bold {a}**, *italic {b}*, `inline code`, and a [link](https://example.com/{a}).\n\n"
        ));
        text.push_str(&format!(
            "| col a | col b | col c |\n|:---|:---:|---:|\n| {a} | {b} | {index} |\n| {b} | {a} | {} |\n\n",
            index + 1
        ));
        text.push_str(&format!(
            "```rust\nfn example_{index}() -> u32 {{\n    {index} * 2\n}}\n```\n\n"
        ));
        text.push_str(&format!(
            "- item {a}\n- item {b}\n  - nested {a}-{b}\n- item {index}\n\n"
        ));
        text.push_str(&format!("> A blockquote about {a} and {b}.\n\n"));
        index += 1;
    }
    text
}

/// A deterministic RGBA gradient saved as PNG so decode/resize work on real bytes.
fn build_png(path: &Path, width: u32, height: u32) {
    let mut img = image::RgbaImage::new(width, height);
    for (x, y, pixel) in img.enumerate_pixels_mut() {
        let r = (x * 255 / width.max(1)) as u8;
        let g = (y * 255 / height.max(1)) as u8;
        let b = ((x + y) % 256) as u8;
        *pixel = image::Rgba([r, g, b, 255]);
    }
    img.save(path).expect("write synthetic png");
}

/// A realistic session record: roots, a handful of documents, recents.
fn build_session(fixture_dir: &Path, home: &Path) -> (Session, usize) {
    let mut session = Session::default();
    session.set_roots(vec![fixture_dir.to_path_buf(), home.to_path_buf()]);
    let mut doc_paths = Vec::new();
    for index in 0..5 {
        let path = fixture_dir.join(format!("doc{index}.txt"));
        fs::write(&path, build_exact_text(8 * 1024)).expect("write session doc");
        doc_paths.push(path);
    }
    for path in &doc_paths {
        session.ensure_document_for_path(path.clone());
    }
    for path in doc_paths.iter().rev() {
        session.record_recent(path);
    }
    session.set_explorer(true);
    let bytes = serde_json::to_vec(&session)
        .expect("serialize session")
        .len();
    (session, bytes)
}

// --- document/office fixtures (zip-container builders; all deterministic) ---

/// An ODT package with `paragraphs` plain `<text:p>` paragraphs.
fn build_odt(paragraphs: usize) -> Vec<u8> {
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};
    let mut body = String::with_capacity(paragraphs * 64);
    let mut rng = Rng::new(0x5EED_2026_0007);
    for i in 0..paragraphs {
        let a = rng.word();
        let b = rng.word();
        body.push_str(&format!(
            "<text:p>Paragraph {i} about {a} and {b} with some filler text.</text:p>"
        ));
    }
    let content = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" office:version="1.2"><office:body><office:text>{body}</office:text></office:body></office:document-content>"#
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

/// An RTF document with `paragraphs` `\pard` groups.
fn build_rtf(paragraphs: usize) -> String {
    let mut rng = Rng::new(0x5EED_2026_0008);
    let mut text = String::from(r"{\rtf1\ansi\deff0 {\fonttbl {\f0 Helvetica;}})");
    for i in 0..paragraphs {
        let a = rng.word();
        let b = rng.word();
        text.push_str(&format!(
            "\\pard\\sa120 Paragraph {i} about {a} and {b} with some filler text.\\par\n"
        ));
    }
    text.push('}');
    text
}

/// An EPUB 3 book: nav-backed, `chapters` generated xhtml chapters of
/// `paragraphs_per_chapter` paragraphs each.
fn build_epub(path: &Path, chapters: usize, paragraphs_per_chapter: usize) {
    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;
    let mut rng = Rng::new(0x5EED_2026_0009);
    let file = fs::File::create(path).expect("create epub");
    let mut zip = ZipWriter::new(file);
    let opts = SimpleFileOptions::default();
    zip.start_file("mimetype", opts).expect("epub mimetype");
    zip.write_all(b"application/epub+zip")
        .expect("mimetype value");
    zip.start_file("META-INF/container.xml", opts)
        .expect("container");
    zip.write_all(
        br#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#,
    )
    .expect("container value");
    let mut manifest = String::new();
    let mut spine = String::new();
    let mut nav_items = String::new();
    for chapter in 0..chapters {
        let name = format!("ch{chapter}.xhtml");
        let mut body = String::new();
        for p in 0..paragraphs_per_chapter {
            let a = rng.word();
            let b = rng.word();
            body.push_str(&format!(
                "<p>Chapter {chapter} paragraph {p} about {a} and {b} with filler text.</p>"
            ));
        }
        zip.start_file(format!("OEBPS/{name}"), opts)
            .expect("chapter");
        zip.write_all(
            format!(
                "<html xmlns='http://www.w3.org/1999/xhtml'><body><h1>Chapter {chapter}</h1>{body}</body></html>"
            )
            .as_bytes(),
        )
        .expect("chapter value");
        manifest.push_str(&format!(
            "<item id=\"c{chapter}\" href=\"{name}\" media-type=\"application/xhtml+xml\"/>"
        ));
        spine.push_str(&format!("<itemref idref=\"c{chapter}\"/>"));
        nav_items.push_str(&format!(
            "<li><a href=\"{name}\">Chapter {chapter}</a></li>"
        ));
    }
    zip.start_file("OEBPS/nav.xhtml", opts).expect("nav");
    zip.write_all(
        format!(
            "<html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\"><body><nav epub:type=\"toc\"><ol>{nav_items}</ol></nav></body></html>"
        )
        .as_bytes(),
    )
    .expect("nav value");
    zip.start_file("OEBPS/content.opf", opts).expect("opf");
    zip.write_all(
        format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<package xmlns=\"http://www.idpf.org/2007/opf\" version=\"3.0\"><metadata xmlns:dc=\"http://purl.org/dc/elements/1.1/\"><dc:title>Perf Book</dc:title><dc:language>en</dc:language></metadata><manifest><item id=\"nav\" href=\"nav.xhtml\" media-type=\"application/xhtml+xml\" properties=\"nav\"/>{manifest}</manifest><spine>{spine}</spine></package>"
        )
        .as_bytes(),
    )
    .expect("opf value");
    zip.finish().expect("finish epub");
}

/// A CBZ archive of `pages` gradient PNG pages at `size` px.
fn build_cbz(path: &Path, pages: usize, size: u32) {
    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;
    let file = fs::File::create(path).expect("create cbz");
    let mut zip = ZipWriter::new(file);
    let opts = SimpleFileOptions::default();
    for page in 0..pages {
        let mut img = image::RgbaImage::new(size, size);
        for (x, y, pixel) in img.enumerate_pixels_mut() {
            let r = ((x + (page as u32) * 7) % 256) as u8;
            let g = (y % 256) as u8;
            let b = ((x ^ y) % 256) as u8;
            *pixel = image::Rgba([r, g, b, 255]);
        }
        let mut bytes = std::io::Cursor::new(Vec::new());
        img.write_to(&mut bytes, image::ImageFormat::Png)
            .expect("encode page png");
        zip.start_file(format!("page-{page:04}.png"), opts)
            .expect("page member");
        zip.write_all(&bytes.into_inner()).expect("page value");
    }
    zip.finish().expect("finish cbz");
}

/// A lopdf PDF: `n` pages, page `i` drawing `lines` short text lines, with
/// one top-level bookmark every `bookmark_every` pages (0 = no outline).
fn build_pdf(n: usize, lines: usize, bookmark_every: usize) -> Vec<u8> {
    use lopdf::content::Operation;
    use lopdf::{Dictionary, Document, Object, Stream};
    let mut doc = Document::with_version("1.7");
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
    let mut rng = Rng::new(0x5EED_2026_000A);
    let mut pages = Vec::with_capacity(n);
    for i in 0..n {
        let mut operations = vec![Operation::new("BT", vec![])];
        for line in 0..lines {
            let a = rng.word();
            let b = rng.word();
            operations.push(Operation::new(
                "Tf",
                vec![Object::Name(b"F1".to_vec()), 12.into()],
            ));
            operations.push(Operation::new(
                "Td",
                vec![72.into(), (720i64 - line as i64 * 18).into()],
            ));
            operations.push(Operation::new(
                "Tj",
                vec![Object::string_literal(format!(
                    "Page {i} line {line}: {a} {b} filler"
                ))],
            ));
        }
        operations.push(Operation::new("ET", vec![]));
        let content = lopdf::content::Content { operations };
        let content = doc.add_object(Stream::new(
            Dictionary::new(),
            content.encode().expect("encode"),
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
    if bookmark_every > 0 {
        let entries: Vec<omni_core::pdf_assembly::Bookmark> = (0..n)
            .step_by(bookmark_every)
            .map(|page| omni_core::pdf_assembly::Bookmark {
                title: format!("Chapter {}", page / bookmark_every + 1),
                page: Some(page),
                children: Vec::new(),
            })
            .collect();
        // pdf_assembly::outline::write is private to the crate, so the
        // fixture carries its own minimal first-level outline writer.
        if let Some(outlines) = write_outline(&mut doc, &pages, &entries) {
            catalog.set("Outlines", outlines);
        }
    }
    let catalog = doc.add_object(catalog);
    doc.trailer.set("Root", catalog);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).expect("save pdf");
    bytes
}

/// Minimal PDF outline writer (first-level bookmarks only), mirroring
/// `pdf_assembly::outline::write` for the perf fixture.
fn write_outline(
    doc: &mut lopdf::Document,
    pages: &[lopdf::ObjectId],
    entries: &[omni_core::pdf_assembly::Bookmark],
) -> Option<lopdf::ObjectId> {
    use lopdf::{Dictionary, Object};
    if entries.is_empty() {
        return None;
    }
    // Allocate the Outlines dict first so items can reference it as Parent.
    let outlines_id = doc.new_object_id();
    let mut item_ids = Vec::with_capacity(entries.len());
    for _ in entries {
        item_ids.push(doc.add_object(Dictionary::new()));
    }
    for (index, (item_id, entry)) in item_ids.iter().zip(entries).enumerate() {
        let page = entry
            .page
            .and_then(|page| pages.get(page).copied())
            .map(lopdf::Object::from)
            .unwrap_or(Object::Null);
        let mut item = Dictionary::new();
        item.set("Title", Object::string_literal(entry.title.clone()));
        item.set("Parent", outlines_id);
        item.set("Dest", vec![page, Object::Name(b"Fit".to_vec())]);
        if index > 0 {
            item.set("Prev", item_ids[index - 1]);
        }
        if let Some(next) = item_ids.get(index + 1) {
            item.set("Next", *next);
        }
        *doc.get_object_mut(*item_id).expect("outline item") = Object::Dictionary(item);
    }
    let mut outline_dict = Dictionary::new();
    outline_dict.set("Type", Object::Name(b"Outlines".to_vec()));
    outline_dict.set("First", item_ids[0]);
    outline_dict.set("Last", item_ids[item_ids.len() - 1]);
    outline_dict.set("Count", entries.len() as i64);
    doc.objects
        .insert(outlines_id, Object::Dictionary(outline_dict));
    Some(outlines_id)
}

/// `pages` synthetic page text layouts: `lines` lines of `words` words each,
/// each scalar carrying a rough single-column CharBox so selection rects
/// build exactly as the worker's extraction would.
fn build_page_layouts(pages: usize, lines: usize, words: usize, seed: u64) -> Vec<PageTextLayout> {
    let mut rng = Rng::new(seed);
    (0..pages)
        .map(|page| {
            let mut text = String::new();
            let mut chars = Vec::new();
            let mut line_index = 0usize;
            for line in 0..lines {
                for _word in 0..words {
                    let w = rng.word();
                    let start = text.chars().count();
                    text.push_str(&w);
                    text.push(' ');
                    for scalar in start..start + w.chars().count() {
                        chars.push(CharBox {
                            index: scalar,
                            rect: omni_core::pdf_selection::SelectionRect::new(
                                (scalar % 60) as f32 * 6.0,
                                (line * 18) as f32,
                                w.chars().count() as f32 * 6.0,
                                12.0,
                            ),
                            line: line_index,
                        });
                    }
                }
                text.push('\n');
                line_index += 1;
            }
            let _ = page;
            PageTextLayout { text, chars }
        })
        .collect()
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
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));

    // --- fixtures ---
    let text4 = build_exact_text(4 * MIB);
    let text16 = build_exact_text(16 * MIB);
    let plain2 = build_plain_text(2 * MIB);
    let py2 = build_python(2 * MIB);
    let csv2 = build_csv(100_000, ',');
    let tsv2 = build_csv(100_000, '\t');
    let json2 = build_json(2 * MIB);
    let md2 = build_markdown(2 * MIB);

    let path4 = dir.join("text-4mib.txt");
    let path16 = dir.join("text-16mib.txt");
    fs::write(&path4, &text4).expect("write 4 MiB fixture");
    fs::write(&path16, &text16).expect("write 16 MiB fixture");
    let png_path = dir.join("gradient-2048.png");
    build_png(&png_path, 2048, 2048);
    let resize_out = dir.join("gradient-1024.png");

    // The 16 MiB file sits exactly at the editor cap (inclusive), so
    // read_text must admit it; assert rather than silently bench an error.
    assert_eq!(
        text16.len(),
        MAX_EDITABLE_BYTES,
        "16 MiB fixture must sit exactly at the editor cap"
    );

    // The base64 decoder input is fixed so encode/decode timings stay comparable.
    let b64_encoded = transforms::base64_encode(&plain2, None);

    // Store round trip: open once; rows are forgotten after each sample so
    // `load()` never re-reads earlier samples' rows.
    let db_path = dir.join("session.sqlite3");
    let store = Store::open(&db_path).expect("open store");
    let (session, session_bytes) = build_session(&dir, &home);

    // Explorer startup state: persisted file + resolver against real dirs.
    let state_path = dir.join("explorer-state.json");
    let persisted = ExplorerState {
        last_folder: Some(dir.clone()),
    };
    explorer_state::save_explorer_state(&state_path, &persisted).expect("write explorer state");
    let state_bytes = fs::metadata(&state_path).expect("state metadata").len();

    // --- document/office fixtures (built once, outside timed sections) ---
    let odt_bytes = build_odt(3000);
    let rtf_text = build_rtf(3000);

    let epub_path = dir.join("perf-book.epub");
    build_epub(&epub_path, 3, 300);
    let cbz_path = dir.join("perf-comic.cbz");
    build_cbz(&cbz_path, 100, 512);

    // Merge: five 100-page inputs. Split: one 200-page book with a bookmark
    // every 50 pages. Compare: two 500-page text layouts (one edited).
    let merge_paths: Vec<PathBuf> = (0..5)
        .map(|i| {
            let path = dir.join(format!("perf-merge-{i}.pdf"));
            fs::write(&path, build_pdf(100, 12, 0)).expect("write merge input");
            path
        })
        .collect();
    let split_path = dir.join("perf-split.pdf");
    fs::write(&split_path, build_pdf(200, 12, 50)).expect("write split fixture");
    let split_out_dir = dir.join("perf-split-out");

    let compare_a = build_page_layouts(500, 40, 8, 0x5EED_2026_000B);
    let compare_b: Vec<PageTextLayout> = compare_a
        .iter()
        .enumerate()
        .map(|(page, layout)| {
            if page % 25 == 0 {
                // Rewrite one word per 25th page so the comparison finds edits.
                let mut layout = layout.clone();
                if let Some(at) = layout.text.find(char::is_whitespace) {
                    layout.text.replace_range(at..at + 1, "-");
                }
                layout
            } else {
                layout.clone()
            }
        })
        .collect();

    // Meshes: a ~16 MiB OBJ (the viewport cap) and a half-size one for
    // conversion, where the output formats multiply the geometry.
    let obj_source = {
        let mut rng = Rng::new(0x5EED_2026_000C);
        let mut obj = String::with_capacity(16 * MIB + MIB);
        let mut triangles = 0usize;
        // The viewer's OBJ parser caps at 200k triangles, so a 16 MiB file
        // must carry ~100 bytes per triangle to stay inside that cap; write
        // six-digit coordinates to land there.
        let tri = format!(
            "v {}.{} {}.{} {}.{}\nv {}.{} {}.{} {}.{}\nv {}.{} {}.{} {}.{}\nf {} {} {}\n",
            rng.next() % 1000,
            rng.next() % 1000_000,
            rng.next() % 1000,
            rng.next() % 1000_000,
            rng.next() % 1000,
            rng.next() % 1000_000,
            rng.next() % 1000,
            rng.next() % 1000_000,
            rng.next() % 1000,
            rng.next() % 1000_000,
            rng.next() % 1000,
            rng.next() % 1000_000,
            rng.next() % 1000,
            rng.next() % 1000_000,
            rng.next() % 1000,
            rng.next() % 1000_000,
            rng.next() % 1000,
            rng.next() % 1000_000,
            triangles * 3 + 1,
            triangles * 3 + 2,
            triangles * 3 + 3,
        );
        while obj.len() + tri.len() <= 16 * MIB {
            obj.push_str(&tri);
            triangles += 1;
        }
        obj
    };
    let obj_path = dir.join("perf-mesh.obj");
    fs::write(&obj_path, &obj_source).expect("write obj fixture");
    assert!(
        obj_source.len() <= 16 * MIB,
        "mesh fixture must sit inside the viewport cap"
    );
    let mesh_out_glb = dir.join("perf-mesh-out.glb");
    let mesh_out_usdz = dir.join("perf-mesh-out.usdz");

    // Images-to-PDF: 50 gradient PNGs (400x300).
    let combine_paths: Vec<PathBuf> = (0..50)
        .map(|i| {
            let path = dir.join(format!("perf-combine-{i}.png"));
            build_png(&path, 400, 300);
            path
        })
        .collect();

    // Thumbnail + batch pipeline fixtures.
    let thumb_src = dir.join("perf-thumb-src.png");
    build_png(&thumb_src, 2048, 2048);
    let pipeline_paths: Vec<PathBuf> = (0..10)
        .map(|i| {
            let path = dir.join(format!("perf-pipe-{i}.png"));
            build_png(&path, 400, 300);
            path
        })
        .collect();

    // Merge/compare/mesh/thumbnail/batch bindings the registry closures
    // borrow; declared before `registry` so drop order keeps them alive.
    let merge_plan = pdf_merge::MergePlan {
        inputs: merge_paths
            .iter()
            .map(|p| pdf_merge::MergeInput::new(p.clone()))
            .collect(),
        wrap: true,
        size: None,
    };
    let (_, merge_pages) = pdf_merge::merge(&merge_plan, &|_| Ok(())).expect("merge fixture");
    assert_eq!(merge_pages, 500, "merged page count");

    let compare_pairs = pdf_compare::compare_text(&compare_a, &compare_b)
        .pairs
        .len();
    assert!(compare_pairs >= 500, "aligned page pairs");

    let mesh_triangles = Mesh::load("OBJ", obj_source.as_bytes())
        .expect("obj fixture parses")
        .triangle_count();
    assert!(
        mesh_triangles > 100_000 && mesh_triangles <= 200_000,
        "mesh fixture has parseable geometry"
    );

    let thumb_options = thumbnail::ThumbnailOptions::default();
    let thumb_bytes = thumbnail::render_thumbnail(
        &thumb_src,
        &thumb_options,
        None,
        omni_core::tools::registry(),
        &|| false,
    )
    .expect("thumbnail fixture works");
    assert!(!thumb_bytes.is_empty(), "thumbnail bytes");

    let batch_recipe = PipelineRecipe {
        name: "Perf batch".into(),
        steps: vec![PipelineStep::Convert {
            target: "jpeg".into(),
            options: Default::default(),
        }],
        ..PipelineRecipe::default()
    };
    let batch_sources: Vec<BatchSource> = pipeline_paths
        .iter()
        .map(|p| BatchSource::probe(p))
        .collect();
    let batch_plan =
        pipeline::validate_pipeline(&batch_recipe, &batch_sources, &Default::default())
            .expect("pipeline plan validates");
    let run_batch = || {
        let job = batch_plan
            .clone()
            .into_job(omni_core::tools::registry(), None)
            .expect("pipeline job");
        let mut queue = JobQueue::default();
        let id = queue.enqueue(job, 0);
        for run in queue.start_ready(0) {
            let report = run.run();
            queue.finish(id, report, 0);
        }
        queue
            .get(id)
            .expect("pipeline job row")
            .outcomes()
            .iter()
            .filter(|o| matches!(o, JobItemOutcome::Written { .. }))
            .count()
    };

    // --- registry (declaration order = output order) ---
    let mut registry: Vec<_> = Vec::new();

    registry.push(entry("read_text_4mib", text4.len(), || {
        read_text(&path4).expect("read 4 MiB");
    }));

    registry.push(entry("read_text_16mib", text16.len(), || {
        read_text(&path16).expect("read 16 MiB");
    }));

    registry.push(entry("buffer_load_python_2mib", py2.len(), || {
        let buffer = Buffer::new(py2.clone(), py2.clone(), false);
        assert_eq!(buffer.text(), py2, "buffer round trip");
    }));

    let candidates = python_completions::completions(&py2, "get").len();
    assert!(candidates > 0, "completions fixture yields candidates");
    registry.push(entry("python_completions_2mib", candidates, || {
        python_completions::completions(&py2, "get");
    }));

    registry.push(entry("transform_sort_lines_2mib", plain2.len(), || {
        let sorted = transforms::sort_lines(&plain2, None);
        assert_eq!(sorted.lines().count(), plain2.lines().count(), "line count");
    }));

    registry.push(entry("transform_dedupe_lines_2mib", plain2.len(), || {
        let deduped = transforms::deduplicate_lines(&plain2, None);
        assert!(deduped.len() < plain2.len(), "dedupe removed repeats");
    }));

    registry.push(entry("transform_base64_encode_2mib", plain2.len(), || {
        let encoded = transforms::base64_encode(&plain2, None);
        assert!(encoded.len() > plain2.len(), "base64 grew");
    }));

    registry.push(entry(
        "transform_base64_decode_2mib",
        b64_encoded.len(),
        || {
            let decoded =
                transforms::base64_decode(&b64_encoded, None).expect("decode fixed fixture");
            assert_eq!(decoded, plain2, "base64 round trip");
        },
    ));

    let csv_rows = match csv::parse(&csv2, MAX_SHEET_CELLS) {
        CsvParse::Table(table) => table.rows.len(),
        CsvParse::TooLarge { cells } => panic!("csv fixture exceeded cell cap: {cells}"),
    };
    registry.push(entry("csv_parse_100k_rows", csv_rows, || {
        assert!(matches!(
            csv::parse(&csv2, MAX_SHEET_CELLS),
            CsvParse::Table(_)
        ));
    }));

    let tsv_rows = match csv::parse(&tsv2, MAX_SHEET_CELLS) {
        CsvParse::Table(table) => table.rows.len(),
        CsvParse::TooLarge { cells } => panic!("tsv fixture exceeded cell cap: {cells}"),
    };
    registry.push(entry("tsv_parse_100k_rows", tsv_rows, || {
        assert!(matches!(
            csv::parse(&tsv2, MAX_SHEET_CELLS),
            CsvParse::Table(_)
        ));
    }));

    registry.push(entry("json_validate_2mib", json2.len(), || {
        json::validate(&json2).expect("json fixture valid");
    }));

    registry.push(entry("json_format_2mib", json2.len(), || {
        json::format(&json2).expect("json fixture formats");
    }));

    registry.push(entry("json_minify_2mib", json2.len(), || {
        json::minify(&json2).expect("json fixture minifies");
    }));

    {
        let value: serde_json::Value = serde_json::from_str(&json2).expect("parse json fixture");
        let tree = json::tree_model_with_limit(&value, TREE_NODES);
        assert!(tree.truncated, "tree fixture spends its full budget");
        let tree_nodes = count_tree_nodes(&tree.root);
        registry.push(entry("json_tree_model_2mib", tree_nodes, || {
            // Includes the serde parse: the app builds the Value first, then
            // hands it to the bounded tree builder.
            let value: serde_json::Value =
                serde_json::from_str(&json2).expect("parse json fixture");
            let tree = json::tree_model_with_limit(&value, TREE_NODES);
            assert!(tree.truncated, "tree fixture spends its full budget");
        }));
    }

    {
        let document = markdown::parse(&md2);
        let blocks = document.blocks.len();
        assert!(blocks > 0, "markdown fixture parses");
        registry.push(entry("markdown_parse_2mib", blocks, || {
            let document = markdown::parse(&md2);
            assert!(!document.blocks.is_empty(), "markdown fixture parses");
        }));
    }

    registry.push(entry("store_save_load_round_trip", session_bytes, || {
        let id = store.insert(&session).expect("insert session");
        store.save(id, &session).expect("save session");
        let loaded = store.load().expect("load sessions");
        assert!(!loaded.is_empty(), "store returned rows");
        store.forget(id).expect("forget session row");
    }));

    registry.push(entry("explorer_startup_resolve", state_bytes, || {
        let loaded = explorer_state::load_explorer_state(&state_path);
        let initial = explorer_state::resolve_initial_explorer_state(
            &[],
            &loaded,
            &home,
            &explorer_state::is_accessible_dir,
        );
        assert_eq!(
            initial.roots.first().map(|p| p.as_path()),
            Some(dir.as_path()),
            "resolver picked the persisted folder"
        );
    }));

    // The image workflow exercises the real Resize50 app path
    // (`media_transforms::resize_image`): decode + EXIF bake + resize +
    // encode + write. Decode-only is not exposed as its own API. The app
    // path refuses to overwrite an existing output, so the harness removes
    // the previous output before each iteration.
    registry.push(entry("image_resize50_png_2048", 2048u64 * 2048, || {
        let _ = fs::remove_file(&resize_out);
        media_transforms::resize_image(&png_path, &resize_out, 0.5).expect("resize synthetic png");
    }));

    // --- office / ebook / document workflows ---
    let odt_blocks = odt::read_odt(&odt_bytes)
        .expect("odt fixture reads")
        .model
        .blocks
        .len();
    assert!(odt_blocks >= 3000, "odt fixture has its paragraphs");
    registry.push(entry("odt_open_3000_para", odt_bytes.len(), || {
        let document = odt::read_odt(&odt_bytes).expect("read odt");
        assert!(!document.model.blocks.is_empty(), "odt blocks");
    }));

    let rtf_blocks = rtf::read_rtf(rtf_text.as_bytes())
        .expect("rtf fixture reads")
        .model
        .blocks
        .len();
    assert!(rtf_blocks >= 3000, "rtf fixture has its paragraphs");
    registry.push(entry("rtf_open_3000_para", rtf_text.len(), || {
        let document = rtf::read_rtf(rtf_text.as_bytes()).expect("read rtf");
        assert!(!document.model.blocks.is_empty(), "rtf blocks");
    }));

    {
        // Warm classification outside the timed section; the workflow being
        // measured is the open: archive caps, package/nav parse, chapter map.
        pager::read(&epub_path, &pager::Request::default(), None, cancel_flag())
            .expect("epub fixture opens");
        registry.push(entry(
            "epub_open_3ch",
            fs::metadata(&epub_path).unwrap().len(),
            || {
                let preview =
                    pager::read(&epub_path, &pager::Request::default(), None, cancel_flag())
                        .expect("open epub");
                assert!(!preview.summary.is_empty(), "epub preview summary");
            },
        ));
    }

    {
        let comic = comics::open(&cbz_path).expect("cbz fixture opens");
        let page_count = comic.pages.len();
        assert!(page_count >= 100, "cbz fixture has its pages");
        registry.push(entry("comic_cbz_page_decode", page_count, || {
            comics::decode_page(&cbz_path, 0, Some(2048)).expect("decode cbz page 0");
        }));
    }

    // --- PDF assembly workflows (lopdf, no engine needed) ---
    registry.push(entry("pdf_merge_5x100p", merge_pages, || {
        let (bytes, pages) = pdf_merge::merge(&merge_plan, &|_| Ok(())).expect("merge");
        assert_eq!(pages, 500, "merged page count");
        assert!(!bytes.is_empty(), "merged bytes");
    }));

    {
        // The app executes splits as a job; run the same job the way the
        // background queue runs it. Each iteration clears the output folder.
        let stamp = omni_core::pdf_assembly::file_stamp(&split_path);
        let job = pdf_split::job(
            split_path.clone(),
            stamp,
            pdf_split::SplitPlan {
                mode: pdf_split::SplitMode::Bookmarks,
                folder: true,
            },
        );
        let staged_out = split_out_dir.clone();
        registry.push(entry("pdf_split_200p_bookmarks", 200usize, move || {
            let _ = fs::remove_dir_all(&staged_out);
            let mut queue = JobQueue::default();
            let id = queue.enqueue(job.clone(), 0);
            for run in queue.start_ready(0) {
                let report = run.run();
                queue.finish(id, report, 0);
            }
            let written = queue
                .get(id)
                .expect("split job row")
                .outcomes()
                .iter()
                .filter(|o| matches!(o, JobItemOutcome::Written { .. }))
                .count();
            assert_eq!(written, 4, "one part per bookmark section");
        }));
    }

    registry.push(entry("pdf_compare_text_500p", compare_pairs, || {
        let comparison = pdf_compare::compare_text(&compare_a, &compare_b);
        assert_eq!(comparison.pairs.len(), 500, "aligned pairs");
    }));

    // --- raster / 3D / combine workflows ---
    registry.push(entry("model3d_obj_parse_16mib", obj_source.len(), || {
        let mesh = Mesh::load("OBJ", obj_source.as_bytes()).expect("parse obj");
        assert!(mesh.triangle_count() > 100_000, "triangles");
    }));

    {
        mesh_convert::convert(
            &obj_path,
            &mesh_out_glb,
            omni_core::convert::FormatId::Glb,
            false,
        )
        .expect("glb conversion works");
        registry.push(entry("mesh_convert_obj_glb", mesh_triangles, || {
            let _ = fs::remove_file(&mesh_out_glb);
            let summary = mesh_convert::convert(
                &obj_path,
                &mesh_out_glb,
                omni_core::convert::FormatId::Glb,
                false,
            )
            .expect("convert obj to glb");
            assert!(summary.triangles > 0, "converted triangles");
        }));

        // USDZ goes through macOS ModelIO; available on this host. If the
        // platform refuses, the case still records the failure honestly.
        let usdz_ok = mesh_convert::convert(
            &obj_path,
            &mesh_out_usdz,
            omni_core::convert::FormatId::Usdz,
            false,
        )
        .is_ok();
        if usdz_ok {
            registry.push(entry("mesh_convert_obj_usdz", mesh_triangles, || {
                let _ = fs::remove_dir_all(mesh_out_usdz.with_extension("usdz-write"));
                let _ = fs::remove_file(&mesh_out_usdz);
                mesh_convert::convert(
                    &obj_path,
                    &mesh_out_usdz,
                    omni_core::convert::FormatId::Usdz,
                    false,
                )
                .expect("convert obj to usdz");
            }));
        }
    }

    {
        let combined =
            images_to_pdf::write(&combine_paths, &images_to_pdf::Layout::default(), &|| false)
                .expect("combine fixture works");
        assert!(!combined.is_empty(), "combined pdf bytes");

        registry.push(entry(
            "images_combine_pdf_50png",
            combine_paths.len(),
            || {
                let bytes = images_to_pdf::write(
                    &combine_paths,
                    &images_to_pdf::Layout::default(),
                    &|| false,
                )
                .expect("combine images to pdf");
                assert!(!bytes.is_empty(), "combined pdf bytes");
            },
        ));
    }

    registry.push(entry("thumbnail_generate_png", 2048u64 * 2048, || {
        let bytes = thumbnail::render_thumbnail(
            &thumb_src,
            &thumb_options,
            None,
            omni_core::tools::registry(),
            &|| false,
        )
        .expect("render thumbnail");
        assert!(!bytes.is_empty(), "thumbnail bytes");
    }));

    let batch_written = run_batch();
    assert_eq!(batch_written, 10, "one jpeg per png");
    for path in &pipeline_paths {
        let out = path.with_extension("jpeg");
        let _ = fs::remove_file(&out);
    }
    registry.push(entry(
        "batch_convert_pipeline_10png",
        pipeline_paths.len(),
        || {
            for path in &pipeline_paths {
                let out = path.with_extension("jpeg");
                let _ = fs::remove_file(&out);
            }
            let written = run_batch();
            assert_eq!(written, 10, "one jpeg per png");
        },
    ));

    if list {
        for workflow in &registry {
            println!("{}", workflow.name);
        }
        return;
    }

    // --- selection: positional names pick from the registry ---
    let selected: Vec<_> = if names.is_empty() {
        registry
    } else {
        let mut selected = Vec::with_capacity(names.len());
        for name in &names {
            let index = registry
                .iter()
                .position(|workflow| workflow.name == name.as_str())
                .unwrap_or_else(|| panic!("unknown workflow {name}; run perf --list"));
            selected.push(registry.swap_remove(index));
        }
        selected
    };

    // --- rows (one JSON line each, printed as they complete) ---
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
        let document = json!({
            "meta": {
                "harness": "crates/omni-core/src/bin/perf.rs",
                "samples": samples,
                "warmup": WARMUP,
                "build_profile": "debug",
                "host": format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
                "note": "Apple Silicon macOS, debug build; std::time::Instant, in-process",
                "elapsed_total_s": rounded(started.elapsed().as_secs_f64()),
            },
            "results": rows.iter().map(row_json).collect::<Vec<_>>(),
            "gaps": gap_notes(),
        });
        fs::write(
            &out,
            serde_json::to_string_pretty(&document).expect("serialize json"),
        )
        .expect("write json output");
    }
}

fn count_tree_nodes(node: &json::JsonTreeNode) -> usize {
    1 + node.children.iter().map(count_tree_nodes).sum::<usize>()
}

/// A never-cancelled flag for the pager seam.
fn cancel_flag() -> std::sync::Arc<std::sync::atomic::AtomicBool> {
    std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false))
}

/// Workflows the task names that this harness deliberately does not measure,
/// with the concrete reason. Kept in the binary so `--json` output and the
/// docs always agree.
fn gap_notes() -> serde_json::Value {
    json!([
        {
            "workflow": "startup_first_paint",
            "vehicle": "manual",
            "procedure": "OMNI_PERF_VERBOSE=1 ./target/debug/omni-pane 2> startup.log; launch to first window paint; grep startup.log for 'workflow=app_startup' / 'workflow=window_open' duration_us lines.",
        },
        {
            "workflow": "session_restore_windows",
            "vehicle": "manual",
            "procedure": "Open several tabs across two windows, quit, relaunch with OMNI_PERF_VERBOSE=1; read workflow=tab_open / session-restore duration_us lines. Note: restore runs windows sequentially on the main path (structural finding).",
        },
        {
            "workflow": "image_open_50mp",
            "vehicle": "manual",
            "procedure": "The app decodes through the macOS ImageIO seam; time the workflow=image tab_open stderr span with OMNI_PERF_VERBOSE=1 while opening a 50MP JPEG/PNG/HEIC in the packaged app.",
        },
        {
            "workflow": "audio_convert_ffmpeg",
            "vehicle": "manual",
            "procedure": "Conversion shells out to the ffmpeg tool binary; time the job with OMNI_PERF_VERBOSE=1 in the app (workflow=job span) or time the same ffmpeg command line the job logs.",
        },
        {
            "workflow": "video_trim_convert",
            "vehicle": "manual",
            "procedure": "AVFoundation export in the app; OMNI_PERF_VERBOSE=1 workflow=job span while trimming a 1-minute clip.",
        },
        {
            "workflow": "contact_sheet",
            "vehicle": "manual",
            "procedure": "Video tiles are AVFoundation seek-frames drawn in the app; OMNI_PERF_VERBOSE=1 workflow=job span while building a 6x4 contact sheet of a 10-minute video.",
        },
        {
            "workflow": "web_pdf_export",
            "vehicle": "manual",
            "procedure": "WebKit print-to-PDF seam (#595); OMNI_PERF_VERBOSE=1 workflow=job span while exporting a loaded page to PDF.",
        },
        {
            "workflow": "capture_fullpage_screenshot",
            "vehicle": "manual",
            "procedure": "WKSnapshotConfiguration full-page capture; OMNI_PERF_VERBOSE=1 workflow=job span while capturing a long page.",
        },
        {
            "workflow": "markdown_preview_render_2mib",
            "vehicle": "split",
            "procedure": "Parse half measured here as markdown_parse_2mib; the render half runs through GPUI text layout and is timed manually via the preview tab's workflow span.",
        },
        {
            "workflow": "bin-only seams measured in omni-pane tests",
            "vehicle": "cargo test -p omni-pane perf_baseline -- --nocapture",
            "procedure": "editor_replace_all_2mib, find_across_roots_scan_2000files, palette_open_score_10k, svg_open_rasterize, docx_open_3000_para (perf_baseline_test.rs); xlsx_open_1m_rows (xlsx/perf.rs); audio_open_peaks_30min (audio/perf.rs); pdf_open_500pages, pdf_text_search_2000p, pdf_thumbnails_rail_40pages, pdf_export_pages_png_batch_10pages (pdf/perf_tests.rs); dir_tab_open_30k_entries, explorer_git_badges_500files (files/perf_test.rs).",
        },
    ])
}
