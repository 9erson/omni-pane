# Performance baseline (2026-12-22)

First repeatable performance baseline for Omni Pane's user workflows. No
optimizations are included; later workers re-run the same harness and compare
against these numbers. Host: **Apple M2, macOS 27.2.1, debug build**
(`profile.dev` with `debug = 0`, `incremental = false`). All core numbers come
from the committed harness binary; UI numbers come from scripted synthetic
input with screenshot-verified state transitions (method details below).

## Core workflows — harness

Method: `crates/omni-core/src/bin/perf.rs` (GPUI-free), deterministic seeded
fixtures in a private temp dir (deleted after), 3 warmup iterations then
**N = 20 samples** timed with `std::time::Instant` in-process. Median of
sorted samples (even N: mean of the two middle values); p95 is nearest-rank.
`bytes_or_items` names what each row scales with. **Median ms, run 2** (the
run committed to `baseline.json`); run 1 shown for the stability check.

| Workflow | Median ms (run 2) | Run 1 | p95 | bytes_or_items |
|---|---:|---:|---:|---|
| read_text_4mib | 0.43 | 0.45 | 0.49 | 4 MiB file |
| read_text_16mib | 3.14 | 3.18 | 3.24 | 16 MiB file (exactly at `MAX_EDITABLE_BYTES`) |
| buffer_load_python_2mib | 0.10 | 0.10 | 0.11 | 2 MiB `.py` |
| python_completions_2mib | 1748.83 | 1865.55 | 1769.70 | 50 candidates (query `get`) |
| transform_sort_lines_2mib | 22.57 | 21.59 | 23.02 | 2 MiB buffer |
| transform_dedupe_lines_2mib | 13.69 | 13.63 | 14.49 | 2 MiB buffer |
| transform_base64_encode_2mib | 36.86 | 36.89 | 38.34 | 2 MiB buffer |
| transform_base64_decode_2mib | 54.51 | 54.44 | 55.83 | 2.7 MiB encoded |
| csv_parse_100k_rows | 190.81 | 188.82 | 197.88 | 100,001 rows, delimiter sniffed (`,` + RFC 4180 quoted fields) |
| tsv_parse_100k_rows | 191.71 | 189.97 | 193.73 | 100,001 rows (tab) |
| json_validate_2mib | 89.21 | 88.95 | 91.40 | 2 MiB JSON |
| json_format_2mib | 163.15 | 161.99 | 165.90 | 2 MiB JSON |
| json_minify_2mib | 143.83 | 143.35 | 147.24 | 2 MiB JSON |
| json_tree_model_2mib | 88.28 | 89.22 | 90.63 | 2,003 nodes (2,000-node budget hit; includes the serde parse the app performs first) |
| markdown_parse_2mib | 131.77 | 131.66 | 133.81 | 2,501 blocks (5,000-block budget not hit) |
| store_save_load_round_trip | 0.56 | 0.66 | 0.69 | 1,443-byte session record (insert + save + load + forget, SQLite row) |
| explorer_startup_resolve | 0.03 | 0.03 | 0.03 | 117-byte state file + `resolve_initial_explorer_state` |
| image_resize50_png_2048 | 2498.60 | 2511.96 | 2516.45 | 2048×2048 px (4.2 MP; decode + EXIF bake + resize + encode + write via `media_transforms::resize_image`) |

Stability: every workflow within **±25%** across two back-to-back runs
(worst: `store_save_load_round_trip` at 15.2%, sub-millisecond SQLite jitter;
`python_completions_2mib` at 6.3%; everything else ≤ 4.5%). Compute-heavy
rows are stable to ~1%.

Already-visible hot spots (baseline observations, not optimizations):
`python_completions` on a 2 MiB buffer (~1.8 s) and the image Resize50 path
(~2.5 s) dominate everything else in debug builds; CSV/TSV parse of 100k rows
(~190 ms) and JSON format/minify (~150 ms) are the next tier.

## App measurements

Method: `cargo build -p omni-pane`, launch
`target/debug/omni-pane` directly. `~/Library/Application Support/Omni Pane`
was moved aside and replaced with an empty dir for the measurement window
(every launch was a true first launch: fresh session, no recovery drafts, no
favorites), then the original was restored afterwards. Window visibility =
first on-screen layer-0 `CGWindowList` entry for the pid (polled every 4 ms);
UI flows verified by pixel-diffing `screencapture -R` frames of the window
(64×64 grayscale downsample, mean-abs-diff threshold) — every reported trial
ended in the verified end state. **5 trials each, median.**

| Flow | Median | Trials (ms) | Method |
|---|---:|---|---|
| Cold start (spawn → window visible) | **228 ms** | 2604, 218, 250, 213, 228 | posix_spawn + CGWindowList poll; trial 1 pays one-time first-exec costs (shader/signing caches), trials 2–5 are 213–250 ms |
| ⌘K palette open (keystroke → palette painted) | **742 ms** | 754, 742, 753, 741, 742 | System Events `keystroke "k" using command down` → screenshot diff; ~40 ms osascript spawn overhead included; ≤ 1 poll-interval granularity; palette confirmed visible in the threshold frame |
| Directory tab open on a 10,000-entry folder (double-click the folder row in the Explorer tree → tab + listing visibly painted) | **1160 ms** | 1160, 1159, 1152, 1162, 1167 | synthetic HID double-click on the sidebar row → screenshot diff; threshold frame shows the tab with Name/Date/Size/Kind rows and the `10000 items` footer; each trial closed via tab middle-click and the one-tab strip state re-verified before the next |

Notes on the directory-tab flow: the alternative trigger path (⌘K →
`Open Folder` → native open panel → Go-to-Folder sheet) was measured once,
verified end-to-end at **250 ms** to first repaint after the panel's Open —
but that diff fires on the panel-dismissal repaint, before the 10k listing
has necessarily finished streaming, so it is not comparable to the
rows-visible figure above. That panel flow also proved too racy to script
reliably (see tooling notes), so only the verified sidebar number is
reported as the baseline.

Tooling notes for anyone re-running UI measurements on this app:
- Raw HID `CGEvent` cmd-combos (e.g. ⌘K) intermittently never reach GPUI even
  when the app is verifiably frontmost; System Events keystrokes reach it.
  Plain (unmodified) keys and mouse events work fine as raw CGEvents.
- gpui-component `Button`-based controls (e.g. the tab hover `×`) ignore
  synthetic clicks; the tab strip's middle-click close routes through a raw
  mouse-down handler and works.
- Fixed-sleep scripting of the palette → panel → sheet flow desyncs easily;
  every step needs a state check (screenshot diff / window-list poll) instead
  of a sleep. Trials that fail their end-state verification must be discarded,
  never averaged in.

## Gaps (workflows not measured, with reasons)

These live in `omni-pane`, which is a **bin-only crate** (no lib target):
`omni-core` cannot depend on it, and pulling its modules into the
`omni-core` harness would compile GPUI + `Workspace` into the binary.

| Workflow | Location | Reason |
|---|---|---|
| Find-across-roots scan | `omni-pane::find_roots` (`scan_roots`/`walk_files`/`search_roots`) | Functions are GPUI-free but the crate has no library target; the module also references `crate::Workspace`/`gpui` types in its panel half. |
| Directory entry sort comparator | `omni-pane::files::listing::compare_entries` | `pub(super)`, bin-only crate; uses `NSString localizedStandardCompare` via objc2-foundation. Needs a lib target (structural change) before it can be benched GPUI-free. |
| xlsx (calamine) load | `omni-pane::xlsx::load_workbook_sheet` | Private fn in the bin-only crate; calamine is an omni-pane dependency. |
| PDF text extraction | `omni-pane::pdf` pdfium worker (`extract_page_text_in_worker`) | Private fn in the bin-only crate; additionally requires the runtime-loaded `libpdfium.dylib`. |

If one of these becomes the optimization target, the minimal unblock is a
lib target in `omni-pane` exposing the GPUI-free engine modules; the harness
can then bench them directly.

## Reproduce

```sh
# core workflows (prints one JSON line per workflow)
cargo run -p omni-core --bin perf -- --json /tmp/perf.json
# run twice; medians should agree within ±25%

# app flows (debug binary)
cargo build -p omni-pane
./target/debug/omni-pane
```

UI-flow method summary (helpers are session-local, rebuild as described):
cold start via a small Swift tool that posix_spawns the binary and polls
`CGWindowListCopyWindowInfo` for the pid's first layer-0 window; palette via
System Events keystroke + screenshot-diff polling; directory tab via HID
double-click on the Explorer row + screenshot-diff polling, closing via tab
middle-click. Move `~/Library/Application Support/Omni Pane` aside first and
restore it after.

Raw harness output for run 2: [baseline.json](baseline.json) (includes the
gap list with reasons).
