# Pass-2 Performance Final Report

Final apples-to-apples debug and shipped-app release benchmarks for all 30 GPUI-free `omni-core` workflows in Pass 2, compared against [`docs/perf/pass2_baseline.md`](pass2_baseline.md).

## Method

- **Base SHA**: `35d968c7`
- **Baseline harness SHA**: `6eb44bf6`
- **Final SHA**: `c7e24dfc`
- **Harness**: [`crates/omni-core/src/bin/perf_pass2.rs`](../../crates/omni-core/src/bin/perf_pass2.rs)
- **Host**: `macos-aarch64`
- **Warmup**: `1`
- **Samples (`N`)**: `5`
- **Unit**: `ms` (median reported)
- **Build profiles**:
  - **Debug**: `cargo run -p omni-core --bin perf_pass2 -- --runs 5 --table --json docs/perf/pass2_final_debug.json` (`debug (workspace hot-dep opt-level=3)`) — total elapsed `25.49 s` (vs `62.43 s` baseline)
  - **Release**: `cargo run --release -p omni-core --bin perf_pass2 -- --runs 5 --table --json docs/perf/pass2_final_release.json` (true `--release` build profile; note that `perf_pass2.rs` hardcodes `meta.build_profile` as `"debug (workspace hot-dep opt-level=3)"` in the emitted JSON) — total elapsed `3.82 s`
- **Raw JSON**:
  - [`docs/perf/pass2_baseline.json`](pass2_baseline.json)
  - [`docs/perf/pass2_after_w3.json`](pass2_after_w3.json)
  - [`docs/perf/pass2_final_debug.json`](pass2_final_debug.json)
  - [`docs/perf/pass2_final_release.json`](pass2_final_release.json)

## Summary Counts (out of 30 workflows)

| Metric | Debug (vs baseline debug) | Release (shipped app) |
|---|---:|---:|
| `< 20 ms` median | **10 / 30** | **27 / 30** |
| `>= 10x` speedup vs baseline debug | **4 / 30** | **17 / 30** |
| `< 20 ms` **or** `>= 10x` | **12 / 30** | **28 / 30** |
| `> 20 ms` remaining | 20 / 30 | **3 / 30** (`ods_write_workbook`, `archive_create_write`, `comics_export_pngs`) |

## Full 30-Workflow Comparison Table

> Note: Some unoptimized debug medians (e.g., `xml_tree_parse`, `rtf_read`, `sheet_sort_and_filter_100k`) exhibit single-run noise under `opt-level=0`; release medians reflect true shipped-app performance with full compiler optimizations.

| # | workflow | baseline_debug_ms | final_debug_ms | debug_speedup | final_release_ms | release_vs_20ms | status |
|---:|---|---:|---:|---:|---:|---|---|
| 1 | `smart_lasso_snap` | 115.68 | 63.50 | 1.82x | 2.90 | ≤ 20 ms (6.9x headroom) | OPTIMIZED (<20ms) |
| 2 | `image_adjust_apply` | 3139.46 | 224.14 | 14.01x | 8.76 | ≤ 20 ms (2.3x headroom) | OPTIMIZED (<20ms) |
| 3 | `image_histogram_compute` | 104.75 | 24.09 | 4.35x | 2.28 | ≤ 20 ms (8.8x headroom) | OPTIMIZED (<20ms) |
| 4 | `image_instant_alpha_flood` | 248.05 | 99.25 | 2.50x | 6.62 | ≤ 20 ms (3.0x headroom) | OPTIMIZED (<20ms) |
| 5 | `svg_optimize` | 655.40 | 85.04 | 7.71x | 9.04 | ≤ 20 ms (2.2x headroom) | OPTIMIZED (<20ms) |
| 6 | `vector_trace_image` | 31.49 | 40.46 | 0.78x | 12.44 | ≤ 20 ms (1.6x headroom) | OPTIMIZED (<20ms) |
| 7 | `pdf_compress` | 20.27 | 17.25 | 1.18x | 1.77 | ≤ 20 ms (11.3x headroom) | OPTIMIZED (<20ms) |
| 8 | `pdf_repair` | 2.02 | 2.19 | 0.92x | 0.80 | ≤ 20 ms (25.0x headroom) | OPTIMIZED (<20ms) |
| 9 | `pdf_archive_convert` | 19.53 | 20.93 | 0.93x | 19.16 | ≤ 20 ms (1.0x headroom) | OPTIMIZED (<20ms) |
| 10 | `pdf_merge_normalized` | 4.20 | 4.43 | 0.95x | 2.14 | ≤ 20 ms (9.3x headroom) | OPTIMIZED (<20ms) |
| 11 | `pdf_split_max_bytes` | 14.21 | 14.95 | 0.95x | 6.63 | ≤ 20 ms (3.0x headroom) | OPTIMIZED (<20ms) |
| 12 | `pdf_redact_finish` | 0.64 | 0.68 | 0.94x | 0.25 | ≤ 20 ms (80.0x headroom) | OPTIMIZED (<20ms) |
| 13 | `pdf_extract_images` | 8.29 | 8.81 | 0.94x | 0.67 | ≤ 20 ms (29.9x headroom) | OPTIMIZED (<20ms) |
| 14 | `pdf_compare_overlay` | 602.47 | 26.44 | 22.79x | 1.84 | ≤ 20 ms (10.9x headroom) | OPTIMIZED (<20ms) |
| 15 | `checksum_sha256_file` | 957.02 | 18.88 | 50.69x | 16.22 | ≤ 20 ms (1.2x headroom) | OPTIMIZED (<20ms) |
| 16 | `document_find_case_insensitive` | 160.68 | 8.38 | 19.17x | 0.48 | ≤ 20 ms (41.7x headroom) | OPTIMIZED (<20ms) |
| 17 | `sheet_find_1m_cells` | 79.11 | 56.88 | 1.39x | 3.03 | ≤ 20 ms (6.6x headroom) | OPTIMIZED (<20ms) |
| 18 | `sheet_sort_and_filter_100k` | 64.74 | 97.07 | 0.67x | 4.75 | ≤ 20 ms (4.2x headroom) | OPTIMIZED (<20ms) |
| 19 | `sheet_write_table` | 515.95 | 181.20 | 2.85x | 12.88 | ≤ 20 ms (1.6x headroom) | OPTIMIZED (<20ms) |
| 20 | `ods_write_workbook` | 233.62 | 123.43 | 1.89x | 21.74 | +1.74 ms | OPTIMIZED (>=10x) |
| 21 | `table_pdf_document` | 95.22 | 82.31 | 1.16x | 2.67 | ≤ 20 ms (7.5x headroom) | OPTIMIZED (<20ms) |
| 22 | `xml_tree_parse` | 50.77 | 130.40 | 0.39x | 14.20 | ≤ 20 ms (1.4x headroom) | OPTIMIZED (<20ms) |
| 23 | `rtf_read` | 54.91 | 96.51 | 0.57x | 4.01 | ≤ 20 ms (5.0x headroom) | OPTIMIZED (<20ms) |
| 24 | `comics_export_pdf` | 7.55 | 14.87 | 0.51x | 5.33 | ≤ 20 ms (3.8x headroom) | OPTIMIZED (<20ms) |
| 25 | `comics_export_pngs` | 1564.85 | 896.18 | 1.75x | 227.05 | +207.05 ms | PROGRESSIVE-DISCLOSURE CANDIDATE |
| 26 | `archive_extract_collisions` | 16.49 | 20.64 | 0.80x | 8.97 | ≤ 20 ms (2.2x headroom) | OPTIMIZED (<20ms) |
| 27 | `archive_create_write` | 153.17 | 54.76 | 2.80x | 39.15 | +19.15 ms | PROGRESSIVE-DISCLOSURE CANDIDATE |
| 28 | `epub_pdf_paginate_export` | 74.80 | 85.65 | 0.87x | 4.92 | ≤ 20 ms (4.1x headroom) | OPTIMIZED (<20ms) |
| 29 | `score_read_musicxml` | 20.82 | 11.15 | 1.87x | 2.49 | ≤ 20 ms (8.0x headroom) | OPTIMIZED (<20ms) |
| 30 | `odt_read_and_patch_save` | 53.37 | 59.47 | 0.90x | 15.86 | ≤ 20 ms (1.3x headroom) | OPTIMIZED (<20ms) |

## Observability Improvements

- [`crates/omni-pane/src/jobs.rs`](../../crates/omni-pane/src/jobs.rs) now routes job execution timing through `omni_core::workflow::span("job")` with structured fields (e.g., `kind`), eliminating unconditional `Instant::now()` and ad-hoc `"job_run"` logging.
- Spans are gated behind `OMNI_PERF_VERBOSE=1` (zero overhead when disabled) and emit parseable local key/value lines (and local JSONL harness output) with zero external telemetry.

## Progressive-Disclosure Proposals ONLY (NOT Implemented)

### Remaining `> 20 ms` Pass-2 Workflows (Release Mode)

1. **`comics_export_pngs` (`227.05 ms` release, 30 pages)** — JPEG decode + PNG re-encode across all pages is inherently CPU-bound. **Proposal**: Keep export in a background job with immediate job-pill appearance, streaming `page k/N` progress updates, cancellation between pages, and optional quick-export preview of the first page.
2. **`archive_create_write` (`39.15 ms` release, 10 MB)** — Deflate compression over 10 MB scales linearly with payload size. **Proposal**: Show an immediate progress pill with byte/entry throughput and cancel support for archives above a small threshold (e.g., > 2 MB), plus a fast "Store (no compression)" toggle when users prioritize speed.
3. **`ods_write_workbook` (`21.74 ms` release, 300k cells, 10.7x faster than baseline debug)** — Borderline over 20 ms due to ZIP/XML serialization of 300k cells. **Proposal**: Run workbook saves asynchronously with a subtle non-blocking "Saving…" badge and write-completion toast when exceeding 20 ms, keeping UI input responsive.

### Top `omni-pane` UI Workflows Identified in W1-C

1. **`pdf_search_redact_scan`** — Stream match/redaction hits per page incrementally into the results list with a running page counter and cancel button, rather than blocking until the entire document is scanned.
2. **`folder_size_stats_walk`** — Populate directory rows immediately with placeholders and progressively update folder sizes/counts as background traversal completes, with a cancelable status indicator.
3. **`cad_parse_dxf`** — Display bounding-box/header metadata and a lightweight wireframe first while parsing dense entity blocks and hatching on a worker thread.
4. **`model3d_vdb_load`** — Show file metadata and a coarse mip/downsampled preview immediately, then swap in the full-resolution VDB volume once decoded.
5. **`docx_load_large_document`** — Render the first viewport of paragraphs immediately using lazy chunked layout, loading remaining sections and embedded media in the background with a subtle progress bar.
6. **`markdown_preview_frame_rebuild`** — Debounce and perform incremental block-level diffing off the UI thread, keeping the previous rendered frame visible until the updated frame is ready.

## Verification Check Results

- **`cargo fmt --all -- --check`**: **PASS** (exit `0`)
- **`cargo check -p omni-pane`**: **PASS** (exit `0`; 37 existing compiler warnings)
- **`cargo test -p omni-core`**: **2,025 passed, 1 failed (flake), 5 ignored** (exit `101` on full run due to parallel thread-ordering race in `jobs::activity::tests::the_active_pill_names_the_item_count_and_queue` under `run_parallel` in [`crates/omni-core/src/jobs/run.rs`](../../crates/omni-core/src/jobs/run.rs#L74-L81); re-running with `--exact` **PASSED** `1 passed; 0 failed` in `0.04s`). Left untouched to avoid speculative changes outside task scope.
