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
use omni_core::csv::{self, CsvParse};
use omni_core::explorer_state::{self, ExplorerState};
use omni_core::json;
use omni_core::markdown;
use omni_core::media_transforms;
use omni_core::python_completions;
use omni_core::store::{Store, read_text};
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

/// Workflows the task names that this harness deliberately does not measure,
/// with the concrete reason. Kept in the binary so `--json` output and the
/// docs always agree.
fn gap_notes() -> serde_json::Value {
    json!([
        {
            "workflow": "find_across_roots_scan",
            "location": "omni-pane::find_roots (scan_roots/walk_files/search_roots)",
            "reason": "omni-pane is a bin-only crate (no lib target); omni-core cannot depend on it, and including the module would compile GPUI + Workspace into the harness binary. The scan functions themselves are GPUI-free but unreachable from here.",
        },
        {
            "workflow": "directory_entry_sort_comparator",
            "location": "omni-pane::files::listing::compare_entries",
            "reason": "pub(super) inside the bin-only omni-pane crate; uses NSString localizedStandardCompare via objc2-foundation. Unreachable from omni-core without adding a lib target (structural change beyond a baseline harness).",
        },
        {
            "workflow": "xlsx_calamine_load",
            "location": "omni-pane::xlsx::load_workbook_sheet",
            "reason": "Private fn in the bin-only omni-pane crate; calamine is omni-pane's dependency, not omni-core's.",
        },
        {
            "workflow": "pdf_text_extraction",
            "location": "omni-pane::pdf (pdfium worker, extract_page_text_in_worker)",
            "reason": "Private fn in the bin-only omni-pane crate; requires the runtime-loaded libpdfium.dylib.",
        },
    ])
}
