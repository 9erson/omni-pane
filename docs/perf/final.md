# Performance results — post-optimization measurement

Baseline: [baseline.md](baseline.md) (main @ c0abfe52, debug build, harness `cargo run -p omni-core --bin perf`, N=20 medians, Apple M2). Final: main with the four optimization slices merged plus a dev-profile change for hot dependencies. Raw runs: [final.json](final.json) (one representative run; the parent also ran a second confirming run and two pre-profile-change runs).

## Workflows (harness, debug build, N=20 medians, ms)

| Workflow | Baseline | Final | Speedup |
|---|---:|---:|---:|
| python_completions_2mib | 1748.83 | 37.26 | **46.9x** |
| image_resize50_png_2048 | 2498.60 | 256.38 | **9.75x** |
| json_minify_2mib | 143.83 | 40.33 | 3.57x |
| json_format_2mib | 163.15 | 48.48 | 3.37x |
| json_validate_2mib | 89.21 | 26.85 | 3.32x |
| markdown_parse_2mib | 131.77 | 42.79 | 3.08x |
| tsv_parse_100k_rows | 191.71 | 74.69 | 2.57x |
| csv_parse_100k_rows | 190.81 | 74.62 | 2.56x |
| transform_dedupe_lines_2mib | 13.69 | 5.51 | 2.48x |
| json_tree_model_2mib | 88.28 | 56.41 | 1.56x |
| transform_base64_encode_2mib | 36.86 | 19.86 | 1.86x |
| transform_base64_decode_2mib | 54.51 | 30.88 | 1.77x |
| transform_sort_lines_2mib | 22.57 | 17.24 | 1.31x |
| read_text / buffer_load / store / explorer_startup | — | unchanged | ~1x |

## UI flows (5 trials, median, debug build; measured on the slice branches, same method as baseline)

| Flow | Baseline | After | App-side change |
|---|---:|---:|---|
| ⌘K palette open | 742 ms | 418 ms measured | candidates O(n²) dedup 380 ms → 2 ms; dispatch→visible ~40 ms (vsync floor). The measured delta is capped by ~200 ms osascript + ~90 ms screencapture method floors present in both numbers. |
| Directory tab, 10,000 entries | 1160 ms | 1132 ms measured | listing compute eliminated (60k realpath syscalls, 266k sort allocations, per-frame O(rows) shell work): ~100–150 ms compute, first open 875 → 726 ms (best 469). The remaining ~1 s is GPUI-internal debug rendering. |
| Cold start | 228 ms | 228 ms | no change; addressable omni-pane code is ~7 ms, the rest is GPUI/Metal init (stage-instrumented). |

## Build-recipe change

`[profile.dev.package.<name>] opt-level = 3` for `serde_json`, `pulldown-cmark`, `png` in the root Cargo.toml — keeps hot third-party parsers optimized in dev builds (omni-core itself stays debug). Without it markdown/json-tree rows are dominated by opt-level-0 dep code; with it markdown went 123.5 → 42.8 ms and the image row 403 → 256 ms. The wave-3 text/JSON slice added `memchr` (SIMD byte search behind the completions/find/JSON-string scans) and `ryu` (serde_json's float rendering) to the same list.

## Slices and evidence

- Slice 1 omni-core compute (`t3/perf-slice-1-omni-core-compute` @ 238547d9): byte-level identifier walk for completions (47.6x), strict single-pass JSON scanner with differential tests proving byte-identical output to serde_json (bails to serde on anything unprovable), byte-level CSV FSM, borrowed-slice transforms, streaming markdown events.
- Slice 2 directory listing (`t3/perf-slice-2-directory-tab-10k-listing` @ 2dea5930): per-load canonical favorites index + canonical-dir cache replacing per-row realpath, sort-key decoration, fingerprint-guarded footer/menu caches.
- Slice 3 image pipeline (`t3/perf-slice-3-image-resize-convert` @ e5497749): exact integer area-average 2x/4x downscale fast path, Up PNG filter (lossless, ~2x encode).
- Slice 4 palette (`t3/perf-slice-4-palette-cold-start` @ 6355c15e): HashSet dedup in files_candidates, mode-gated walk-completion repaint.

## Known gaps / recommendations

- Find-across-roots scan, PDF text extraction, xlsx load remain unmeasured (bin-only omni-pane crate / libpdfium) — a lib target unblocks them.
- Directory-tab wall time is GPUI-internal in debug builds; a release-mode measurement suite is the next lever.
- (Since applied, with other hot dependencies, to cut test compute; see the root `Cargo.toml`.) Deps opt-level for the `image` crate (decode) was not applied — disk space was exhausted during this effort (17.5 GiB was freed by removing the merged slice worktrees); revisit if decode still dominates after the png change.
- Cold start beyond ~230 ms requires gpui-level work (deferred Metal init), outside this workspace.
