# Baseline before the GPUI 0.3 upgrade (#675)

Recorded on gpui 0.2.2 and gpui-component 0.5.1 so the upgrade (#676) can be
compared against it.

## Pinned by tests

| Behaviour | Test |
|---|---|
| Match highlights, active match | `editor_find_test.rs` |
| Reveal without moving cursor or focus; restore without focus or scroll | `editor_find_test.rs` |
| Cursor and scroll round trip, with soft wrap | `editor_view_test.rs` |
| Pairs, selection, Tab, Return, undo/redo, completions, gutter, wrap | `editor_pin_test.rs`, `editor_token_test.rs` |
| ⌘F opens the app find bar | `editor_find_test.rs` |
| Title strip clicks and sidebar toggles | `title_strip_test.rs` |
| Focus after opening viewers and editors | `viewer_focus_test.rs` |
| Escape cancels a tab drag | `drag_cancel_test.rs` |
| One zoom step per pinch event | `viewer_commands_test.rs` |

## Check by hand after the upgrade

- Highlight colours: the active match is distinct from the others and both are
  readable in light and dark. Tests see which ranges are highlighted, not the
  paint. Compare the `find-bar` screenshots.
- Double-clicking empty title strip space performs the System Settings action.
  The test platform ignores it; the routing test uses a replica of the strip.
- Dragging the empty strip moves the window; pressing or dragging either toggle
  button does not.
- Return on an open completion adds no newline. Verified on 0.2.2 in the app;
  the test dispatches the action because the test platform types a newline.
- Trackpad pinch and smart zoom apply once. The test injects at
  `gestures::broadcast`, so it cannot see GPUI delivering the same pinch again.

## Screenshots

In [`gpui-upgrade-baseline/`](gpui-upgrade-baseline/), each in light and dark:
editor, find bar, palette, Settings, Markdown, 10,000-entry directory and both
sidebars.

## Timings

Host: Apple M2, macOS 27.2, debug build (`cargo build -p omni-pane`), measured
2026-12-25. Each figure is the median of 5 runs, each with a fresh `HOME`.

| Measure | Median | Runs (ms) |
|---|---:|---|
| Startup with one `.py` file | 560 ms | 710, 575, 560, 486, 478 |
| Palette open (⌘K) | 154 ms | 148, 134, 154, 223, 196 |
| Launch into a 10,000-entry directory | 645 ms | 516, 662, 667, 645, 582 |

Method: a reference capture of the finished window is taken first. Each run
starts the clock at process launch (or when ⌘K is posted to the process), then
repeats `screencapture -l<window id>` until fewer than 1% of sampled bytes
differ from the reference. The clock stops at the start of the matching capture.

Limits: one capture takes about 176 ms, so differences under that are noise, and
the palette figure only says it was open within about one capture. The machine
was shared with other builds (load average 6 to 10). Compare by running old and
new builds back to back.

## Result of the upgrade (#676)

gpui 0.3.0 and gpui-component 1.1.0 against a build of the commit before, both
debug, run alternately on 2026-12-25 with the method above (load average 4).

| Measure | Before | After | Runs each |
|---|---:|---:|---:|
| Startup with one `.py` file | 484 ms | 530 ms | 14 |
| Palette open (⌘K) | 180 ms | 198 ms | 5 |
| Launch into a 10,000-entry directory | 660 ms | 703 ms | 5 |

All three differences are below what one capture resolves. The window itself
appears 15 ms later (502 against 517 ms, 10 runs).

### With accessibility on (#677)

No assistive technology connected, against the upgrade above, both debug, run
alternately on 2026-12-25. These runs compare sampled bytes of an uncompressed
capture, so compare within this table only.

| Measure | Off | On | Runs each |
|---|---:|---:|---:|
| Startup with one `.py` file | 339 ms | 347 ms | 8 |
| Palette open (⌘K) | 104 ms | 109 ms | 8 |
| Launch into a 10,000-entry directory | 509 ms | 514 ms | 20 |

### Appearance

What looks different, comparing the scenes above and other viewers side by side:

- The editor's line numbers sit about 5 px further right and the current-line
  band starts 6 px further left. The text itself has not moved.
- Text fields inset their text by 10 px instead of 12.
- The editor's right-click menu is a native menu, no longer painted.
- Indent guides in a file with tab characters follow the tabs, eight columns
  apart.
- Tab characters outside editors, as in a Word preview, span four columns
  instead of eight.
- Checkbox labels are slightly smaller.
- New windows open 11 px higher.
