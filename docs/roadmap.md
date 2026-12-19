# Acceptance checks

Unchecked items are targets awaiting evidence. Record the build, macOS version and test result when checking them off.

## Verified on macOS 27.2.1, Apple Silicon, 2026-12-19

- [x] Both 0.1.0 debug and release bundles built, passed local ad hoc signature verification and opened on this Mac.
- [x] In the debug app, typing into one split updated the other view. The explorer, inspector, shell prompt and blank browser address field opened from keyboard shortcuts.
- [x] In the release app, an edit to a temporary UTF-8 file reached disk after ⌘S. Typing `spr` in ⌘K and pressing Return opened a second view of that file.
- [x] An unsaved scratch document and its stacked split layout returned after ⌘Q and relaunch.
- [x] After correcting drag origin tracking, dragging the divider from x=522 to x=650 moved it to x=650 in the debug build.
- [x] Opening a temporary directory in the release build showed its tree and directory tab. ⌘P found and opened a text file. An `@` query matched its tab.
- [x] All 14 workspace tests passed, including page boundaries, malformed input, stale reload protection, download names, nested geometry, recovery after database corruption and a live PTY test.
- [x] A separate debug session showed tab icons and synchronized typing in two panes. Undo from the opposite pane changed both views.
- [ ] A local server received the test attachment request. Desktop automation disconnected before the native save dialog and final file could be checked.

## Media viewers — verified on macOS 27.2.1, Apple Silicon, 2026-12-19

- [x] Images (png, jpg, webp, gif, bmp, tiff, svg) open in a zoom/pan viewer; animated GIF/WebP advance frames; EXIF orientation applies; a corrupt file shows the inline error card with Retry and Reveal in Finder; session restore reopens image tabs with zoom and pan. Debug build, screenshot-verified.
- [x] PDFs open in a continuous-scroll viewer with fit-width pages, zoom, page navigation and text search with highlight rects; the packaged bundle binds `Contents/Frameworks/libpdfium.dylib` (lsof-verified); encrypted PDFs show a clear error card; the pdfium worker test covers open/raster/search/corrupt/encrypted against the real dylib.
- [x] XLSX/XLSM/XLS open in a virtualized value grid with sheet tabs, sticky header and row gutter, builtin value formats, range selection and TSV copy (pasteboard-verified via `pbpaste`); oversized sheets show a cell-count error card; the watcher recovers from corrupt/oversized/restored file states live.
- [x] Audio (wav, mp3, flac, ogg-vorbis, m4a/aac) plays with a waveform transport, seek, 0.5–2× speed and an animated playing-tab indicator; playback survives tab switches, stops on tab close and restores paused at the saved position; a real-device rodio test covers position/seek/speed semantics.
- [x] DOCX opens as a reading view with headings, run emphasis, nested lists, tables, inline images and in-app hyperlink tabs; a 3,000-paragraph document scrolls without freezing; corrupt archives show the error card; detection handles real-world archives whose size defeats infer's OOXML scan.

## Known limits

The editor accepts regular UTF-8 files up to 16 MiB. Larger files use read-only 64 KiB pages loaded on demand. Split views share bounded undo and redo history. File search is bounded. File-backed editors check for changes about once per second. Settings shortcut changes apply on restart. Downloads require a new destination and report status without a percentage indicator.

Media viewers are read-only. Images decode in sRGB without ICC profile or HEIC support. PDF text selection, copy, forms and annotations are not implemented, and password-protected files open only as an error card. Spreadsheet display caps at 2,000,000 cells per sheet with builtin number formats only. symphonia ships no Opus codec, so .opus files open with an error card; waveform peaks stop computing after 30 minutes. DOCX renders a subset — no headers, footers, footnotes, comments, row spans or file fonts/colors — and legacy .doc keeps the text pager. PDF pages raster through a checksum-pinned `libpdfium.dylib` fetched on first package run.

## Workspace

- [ ] Start with clean state. Confirm a numbered scratch editor accepts typing, sidebars are collapsed, appearance follows macOS, text is 13 px and no permanent toolbar or status bar appears.
- [ ] Create two windows. Nest splits in both directions, drag dividers and tabs, then close a leaf. Confirm the other window stays unchanged.
- [ ] Preview two files in succession. Pin one and edit another. Verify subsequent previews preserve both.
- [ ] Fuzzy-search with ⌘K, execute by keyboard and compare the result with the same context command.
- [ ] Change a TOML preference, quit and reopen. Verify SQLite restores windows, tabs, layout and drafts. Check offline startup and absence of telemetry.

## Files and tools

- [ ] Add roots and favorites. Check native icons, directory details and inspector updates across panes. Create, rename, move, copy and trash disposable files. Verify cancellation and collision handling.
- [ ] Edit UTF-8 text in two views. Check shared changes, syntax highlighting, undo, redo, find and replace. Verify disk contents change only on explicit save.
- [ ] Modify a dirty file externally and attempt save. Verify conflict handling preserves both versions. Force quit with unsaved edits and recover them. Open binary input and confirm editing is disabled.
- [ ] Open a terminal from a folder, check the working directory, run an interactive program, resize and interrupt it. Confirm closing releases the PTY.
- [ ] Open a URL in Wry, switch tabs and resize splits. Verify page scripts cannot invoke app commands or the shell.

## Packaging and performance

- [x] Local source check passed with `scripts/package-macos.sh check` on 2026-12-19. Plist lint and ICNS round trip only.
- [ ] Build both profiles, verify signatures and launch from Finder. Use Open With on a file and a folder. Check existing defaults remain unchanged.
- [ ] On a release build record hardware, macOS, display refresh rate and sample counts. Measure cold launch to editable scratch under 500 ms, warm tab switching within one display frame and idle CPU near zero over one minute with no active workloads.
