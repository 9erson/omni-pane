# Pass-2 Performance Baseline

Deterministic, synthetic, in-process baselines for 30 additional GPUI-free `omni-core` workflows, distinct from pass 1 (`baseline.md`).

- **Git SHA**: `35d968c7`
- **Harness**: [`crates/omni-core/src/bin/perf_pass2.rs`](../../crates/omni-core/src/bin/perf_pass2.rs)
- **Raw JSON**: [`docs/perf/pass2_baseline.json`](pass2_baseline.json)
- **Build profile**: `debug (workspace hot-dep opt-level=3)`
- **Host**: `macos-aarch64`
- **Warmup**: `1`
- **Samples (`N`)**: `5`
- **Unit**: `ms`
- **Total elapsed**: `62.43 s`

## Summary

- **22 workflows > 20 ms** (optimization candidates for pass 2)
- **8 workflows ≤ 20 ms** (already fast on synthetic baseline)

## All 30 Workflows (registry order)

| # | Workflow | Median (ms) | Min (ms) | P95 (ms) | Scale (`bytes_or_items`) | Threshold |
|---:|---|---:|---:|---:|---:|---|
| 1 | `smart_lasso_snap` | 115.68 | 115.16 | 120.62 | 1,048,576 px | > 20 ms |
| 2 | `image_adjust_apply` | 3139.46 | 3135.89 | 3152.38 | 4,194,304 px | > 20 ms |
| 3 | `image_histogram_compute` | 104.75 | 104.45 | 104.99 | 4,194,304 px | > 20 ms |
| 4 | `image_instant_alpha_flood` | 248.05 | 246.70 | 250.96 | 4,194,304 px | > 20 ms |
| 5 | `svg_optimize` | 655.40 | 652.89 | 661.93 | 702,064 B | > 20 ms |
| 6 | `vector_trace_image` | 31.49 | 31.43 | 31.53 | 262,144 px | > 20 ms |
| 7 | `pdf_compress` | 20.27 | 20.23 | 20.30 | 500,243 B | > 20 ms |
| 8 | `pdf_repair` | 2.02 | 2.00 | 2.05 | 23,183 B | ≤ 20 ms |
| 9 | `pdf_archive_convert` | 19.53 | 19.32 | 20.43 | 9,421 B | ≤ 20 ms |
| 10 | `pdf_merge_normalized` | 4.20 | 4.11 | 4.60 | 100 pages | ≤ 20 ms |
| 11 | `pdf_split_max_bytes` | 14.21 | 13.89 | 14.64 | 23,197 B | ≤ 20 ms |
| 12 | `pdf_redact_finish` | 0.64 | 0.64 | 0.66 | 11,695 B | ≤ 20 ms |
| 13 | `pdf_extract_images` | 8.29 | 8.27 | 8.34 | 150,105 B | ≤ 20 ms |
| 14 | `pdf_compare_overlay` | 602.47 | 599.77 | 610.73 | 1,920,000 px | > 20 ms |
| 15 | `checksum_sha256_file` | 957.02 | 950.64 | 962.32 | 33,554,432 B | > 20 ms |
| 16 | `document_find_case_insensitive` | 160.68 | 159.80 | 162.92 | 2,097,152 B | > 20 ms |
| 17 | `sheet_find_1m_cells` | 79.11 | 78.91 | 79.29 | 1,000,000 cells | > 20 ms |
| 18 | `sheet_sort_and_filter_100k` | 64.74 | 63.97 | 69.59 | 100,000 rows | > 20 ms |
| 19 | `sheet_write_table` | 515.95 | 510.72 | 517.57 | 800,000 cells | > 20 ms |
| 20 | `ods_write_workbook` | 233.62 | 230.87 | 234.50 | 300,000 cells | > 20 ms |
| 21 | `table_pdf_document` | 95.22 | 95.08 | 96.09 | 100,000 cells | > 20 ms |
| 22 | `xml_tree_parse` | 50.77 | 50.70 | 60.66 | 1,463,512 B | > 20 ms |
| 23 | `rtf_read` | 54.91 | 54.64 | 56.08 | 969,546 B | > 20 ms |
| 24 | `comics_export_pdf` | 7.55 | 7.45 | 8.05 | 40 pages | ≤ 20 ms |
| 25 | `comics_export_pngs` | 1564.85 | 1563.03 | 1577.08 | 30 pages | > 20 ms |
| 26 | `archive_extract_collisions` | 16.49 | 16.41 | 16.56 | 2,000 entries | ≤ 20 ms |
| 27 | `archive_create_write` | 153.17 | 152.98 | 154.33 | 10,240,000 B | > 20 ms |
| 28 | `epub_pdf_paginate_export` | 74.80 | 74.66 | 74.86 | 2,048,000 B | > 20 ms |
| 29 | `score_read_musicxml` | 20.82 | 20.52 | 20.87 | 574,373 B | > 20 ms |
| 30 | `odt_read_and_patch_save` | 53.37 | 52.65 | 54.72 | 29,882 B | > 20 ms |

## Notes & Fixture Adjustments

- `archive_extract_collisions`: Fixture set to `2,000` entries (1,000 pre-existing collisions) because `archive_extract::collisions` enforces a 2,048-entry safety cap.
- `pdf_archive_convert`: Uses `omni_core::pdf_archive::system_font` matching `crates/omni-pane/src/pdf/from.rs`.
- `pdf_extract_images`: Uses seed stride `i * 2` so `Rng::new(seed | 1)` produces 40 unique embedded images across 60 pages.
- `comics_export_pdf` / `comics_export_pngs`: CBZ pages encoded as RGB JPEG (JPEG does not support `Rgba8`).
- `smart_lasso_snap`: Asserts `!out.is_empty()` since `snap` resamples the rough 40-point polygon along snapped edges (578 points).
- `odt_read_and_patch_save`: Reads raw parts via `odt::raw_parts(&odt_bytes)` and calls `odt::save_odt_guarded`, restoring original bytes between iterations.
- **Observability**: `crates/omni-pane/src/jobs.rs` now uses `omni_core::workflow::span("job")` with `kind` field instead of unconditionally calling `Instant::now()` and emitting `"job_run"`.
