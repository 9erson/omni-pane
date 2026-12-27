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
- [ ] SVG files open in the image viewer with safe static inspection (4 MiB cap), in-memory `xmlns` normalization and bounded 2x Retina rasterization through the shared `svg_raster` seam; the Toggle SVG Source split live-previews drafts through the same rasterizer (namespace-less drafts render, malformed drafts keep the stale preview with line/column diagnostics, Save Copy/Reset leave the file byte-identical), and oversized (>2 MiB) or non-UTF-8 sources show a footer notice instead of a blank editor. Verified by automated tests only: 604 omni-pane tests green (7 new windowed `#[gpui::test]` cases in `svg_viewer_test.rs` covering live preview colors/dimensions, stale-preview diagnostics, reset untouched-file, oversized and non-UTF-8 split gates), `cargo fmt --check` clean, `cargo test -p omni-core` 710 green. Skipped: manual macOS packaged launch exercising the split visually.
- [ ] APNG, GIF, animated WebP and HEIF/AVIF sequences play, pause, step, jump from the frame strip and export frames (#433). Automated tests pass and a debug build showed the strip and playback on an APNG; pause, step and export have not been exercised by hand, no packaged launch was checked and no AVCI sequence fixture was tried.
- [x] PDFs open in a continuous-scroll viewer with fit-width pages, zoom, page navigation and text search with highlight rects; the packaged bundle binds `Contents/Frameworks/libpdfium.dylib` (lsof-verified); encrypted PDFs show a clear error card; the pdfium worker test covers open/raster/search/corrupt/encrypted against the real dylib.
- [x] XLSX/XLSM/XLS open in a virtualized value grid with sheet tabs, sticky header and row gutter, builtin value formats, range selection and TSV copy (pasteboard-verified via `pbpaste`); the first data column stays pinned beside the gutter during horizontal scroll (#533, windowed test `leading_column_stays_pinned_while_panning_a_wide_sheet`); oversized sheets show a cell-count error card; the watcher recovers from corrupt/oversized/restored file states live.
- [x] Audio (wav, mp3, flac, ogg-vorbis, m4a/aac) plays with a waveform transport, seek, 0.5–2× speed and an animated playing-tab indicator; playback survives tab switches, stops on tab close and restores paused at the saved position; a real-device rodio test covers position/seek/speed semantics.
- [x] DOCX opens as a reading view with headings, run emphasis, nested lists, tables, inline images and in-app hyperlink tabs; a 3,000-paragraph document scrolls without freezing; corrupt archives show the error card; detection handles real-world archives whose size defeats infer's OOXML scan.

## Python editor — verified on macOS 27.2.1, Apple Silicon, 2026-12-19

- [x] In Python buffers, typing at least three contiguous identifier characters opens a completion popup listing in-document identifiers plus a static keyword/built-in vocabulary; two characters trigger nothing; the list narrows while typing, arrow keys navigate, Esc dismisses and Enter accepts by replacing the typed word as an ordinary edit — the accepted text appears in the other split of the same document. Binary and ≥16 MiB files open read-only through the paged viewer with no editor input state, so no popup appears. Debug build, screenshot-verified during the 2026-12-19 macOS sweep recorded on tickets #4/#5 and spec #1.
- [x] In Python buffers, Enter auto-indents: a line ending with a colon starts the new line one level deeper (four spaces, never tabs), a line starting with `return`, `raise`, `pass`, `break` or `continue` dedents one level (to column 0 at top level), and plain lines inherit the previous non-blank line's indent; scratch and plain-text buffers keep the unchanged same-indent Enter. Debug build, screenshot-verified during the 2026-12-19 macOS sweep recorded on tickets #4/#6 and spec #1.
- [x] Save As refreshes language behavior in place: a scratch document saved as `.py` gains Enter auto-indent (buffer byte counts confirm the four spaces) and the completion popup immediately, without reopening, and `.pyi` maps to Python; the language-derived provider attaches on every open view of the document at save time. Debug build, screenshot- and runtime-trace-verified during the 2026-12-19 macOS sweep recorded on ticket #6 and spec #1.

## Window chrome — verified on macOS 27.2.1, Apple Silicon, 2026-12-19

- [x] The title strip carries persistent Explorer and Inspector toggle buttons at its outer edges (left inset clear of the traffic lights); the icons flip with sidebar state and clicks dispatch the same commands as ⌘B/⌘⌥B without dragging the window. Sidebar visibility survives quit and relaunch. Debug build, screenshot-verified during the 2026-12-19 macOS sweep recorded on ticket #10 (synthetic clicks do not fire the buttons — a documented tooling limit; keyboard and palette parity verified live).

## JSON tools — automated evidence recorded 2026-12-19; macOS flows exercised in the sweep recorded on ticket #13

- [x] A `.json` file opens as the shared text editor with JSON highlighting and explicit save; Format JSON, Minify JSON and Validate JSON run only when the active tab is a JSON editor (never on oversized read-only pages, media viewers or other languages), report results as transient messages, and leave invalid buffers unchanged. omni-core 63 tests green (10 json + 5 tree model), omni-pane bin 49 green (command resolution, qualification and keymap tests).
- [x] JSON commands are palette-only: no global keybinding resolves to any JSON command in any context (keymap test) and the editor builds no context menu items for them. `.json` never classifies as media, so it always opens as the editor; Show JSON Tree opens a read-only, file-backed tree viewer tab for the current JSON document, reactivates an existing tree tab for the same file, renders a bounded node subset (2,000 nodes) with a truncation note, and `MediaState::Json` persists across session restore.

## Audio commands — automated evidence recorded 2026-12-23

- [x] Every audio edit and selection verb (Cut, Copy, Paste, Trim, Normalize, Fade In/Out, Undo, Redo, Select All, the `[`/`]`/Escape pins and Escape clear) is one `AudioCommand` registered in the palette under the Audio viewer scope, with no private edit-action enum left in `AudioView`; the Command Palette, Shortcuts cheatsheet, Inspector and right-click context menu share the registry rows in registry order. Windowed GPUI tests route the standard workspace verbs (⌘Z/⌘⇧Z/⌘X/⌘C/⌘V/⌘A) to the focused audio view, keep inline tag inputs on their text-editing keys, and save through ⌘S with conflict checking. omni-core 700 tests green, omni-pane 569 tests green (4 new in `audio_dispatch_test.rs`), `cargo fmt --check` and `cargo check -p omni-pane` clean.

## Media metadata (#463) — verified on macOS 27.2, 2026-12-24

- [x] Grouped image metadata, PDF Security rows, explicit Show Location in Maps, GPS-only Remove Location Info, image and PDF Keywords and live selection readouts. Core tests search output bytes and re-read tags for JPEG, PNG, TIFF and WebP; `sips` and the Spotlight importer judge HEIC removal and written keywords; windowed GPUI tests cover the Inspector. A debug build with an isolated `HOME` showed the image Inspector, and Save Copy from the Remove Location Info dialog produced a copy with no coordinates while the original stayed byte-identical.
- [ ] Real-window pass over the PDF Keywords field and PDF Security rows, and over a camera-original HEIC.

## Headless CLI (#647) — automated evidence recorded 2026-12-25

- [x] `cargo test -p omni-core --test omni_convert`: listing, dry run, single and batch conversion, SVG, presets, pipelines, encrypted ZIP over stdin, collision refusal, exit codes and SIGINT staging cleanup.
- [ ] Run `omni-convert` from a macOS Shortcuts action.

## E-books and comics (#635) — automated evidence recorded 2026-12-25

- [x] Generated EPUB 3 reopens in Omni Pane's reader with chapters, table of contents, metadata and cover (`epub_write` tests).
- [x] Rich EPUB PDF keeps Unicode text, headings and pictures in a real WebKit render (`web_pdf_epub`); the text-only export is unchanged.
- [x] CBZ and CBR list, page and export to PDF and numbered PNGs with the source unchanged (`comics` and `ebook_test` tests).
- [x] FB2 parses and opens in the reader; MOBI/AZW3/PDB/LRF routes are unavailable without Calibre (route test). No Calibre conversion has been run: it is not installed here.
- [ ] Manual macOS check of comic paging smoothness, the sheet's cover chooser and the new menu rows.

## Convert From PDF (#581) — automated evidence recorded 2026-12-25

- [x] Embedded-image extraction, page images (PNG, JPEG, WebP, multi-page TIFF), Markdown, DOCX, XLSX/CSV and PDF/A-2b: `omni-core` `pdf_extract`, `pdf_raster`, `pdf_layout` and `pdf_archive` tests and PDFium-backed `pdf::from` tests re-read every output.
- [ ] Real-window pass over the conversion sheet for each verb, including Cancel on a long export.
- [ ] Validate PDF/A-2b output with veraPDF; only the built-in structural checks have run.

## PDF stamping (#577) — automated evidence recorded 2026-12-25

- [x] Watermarks, page labels, headers/footers and Bates numbering: `omni-core` `pdf_stamp` tests and PDFium-backed `pdf::stamp` window tests cover preview, Apply/Undo/save, Export Copy, rotated and cropped pages, Unicode extraction and batch continuation.
- [ ] Hands-on macOS check of the stamp panels, context menu, Inspector rows and Explorer Bates item.

## VoiceOver (#251) — evidence recorded 2026-12-25

Release package on macOS 27.2, temporary home folder, driven only through the macOS accessibility API and keys sent to the app.

- [x] Every tab kind and overlay passes the name, repeated-name and focus checks (`accessibility_app_test`).
- [x] Open a folder and a file, edit, save, switch and close tabs, run Split Right from the palette, toggle Wrap in Settings, and answer the unsaved-change prompt with Cancel and then Save.
- [x] Reading order in the live tree is title strip, Explorer, tabs, content, footer, Inspector.
- [x] Focus enters a web page and leaves it by ⌘L and by assistive focus, and returns to it after the palette closes. A terminal that ended and an address that failed are announced.
- [x] A 10,000-entry directory with a client connected: End and Home report the new row within 50 ms, 60 arrow presses take 2.7 s of which 2.4 s is the script's own delay, and idle CPU is 0.1%.
- [x] Audio with the tree active: 20% CPU playing, under 1.5% paused. In a 4 s sample of playback, accessibility code was under 1% of the main thread.
- [ ] A person completes the VoiceOver walkthrough (#687). Nobody has listened to it yet.

## Known limits

The editor accepts regular UTF-8 files up to 16 MiB. Larger files use read-only 64 KiB pages loaded on demand. Split views share bounded undo and redo history. File search is bounded. File-backed editors check for changes about once per second. Downloads report status without a percentage indicator.

Media editing varies by format. HEIC/HEIF/AVIF family, Camera RAW, JPEG XL, JPEG 2000, OpenEXR, Radiance HDR and MPO images decode through the in-process macOS ImageIO seam (#430) into the sRGB working space, color-matching embedded ICC profiles through Core Graphics (#451); HDR tone mapping stays limited to Core Graphics' conversion. Image editing gained ColorSync profile seams (#451): embedded PNG/JPEG profiles are extracted, matched to sRGB at decode, and reported by name in the Inspector; Assign ColorSync Profile and Convert to Profile record undoable session ops that a save embeds (PNG `iCCP`, JPEG APP2 — the only byte streams this build injects), and Soft Proof previews an output profile display-only. Matching runs at a fixed relative-colorimetric intent with no black-point-compensation control; non-RGB conversion targets are refused; TIFF/WebP profile embedding, per-frame representation color management, and Preview-exact reinterpretation of pre-normalization values under Assign stay deferred. Image markup ships (#454): shapes, arrows, sketches, polygons, stars, speech bubbles, free-text callouts, loupe magnifiers and saved signatures place over any full-resolution, honestly-saveable image as undoable session ops that a save or export composites at full resolution, reusing the PDF viewer's markup primitives and encrypted signature library; limits: polygon vertices come from one drag stroke, callout text is a single line, the loupe's magnification is fixed at 2×, and callout/typed-signature glyphs render through whatever system font loads (on a machine with none, text renders nothing while the geometry still bakes). Design, icon, GPU texture and legacy raster formats (PSD, ICNS, ICO, TGA, SGI, Netpbm, XBM, DIB, KTX/KTX2, DDS, ASTC, PVR, PICT, PNTG, FPX, Fax) open the Image viewer (#431): decode follows whatever the host runtimes provide (ImageIO plus an in-process `image`-crate fallback), and formats neither runtime decodes — PFM, XBM, DIB, PNTG, FPX and raw Fax on current macOS — render an honest error card instead of pixels; GPU textures decode only when their container is recognized, never per-block-compression fallbacks. PDF text markup is editable (#442): highlight, underline and strikethrough apply to drag-selected text and sticky notes place at the last canvas press, all through the shared undoable PDF edit session, with an interactive Highlights & Notes sidebar (jump, edit note text, recolor, filter, delete), a local Settings default annotation author, atomic ⌘S saves that keep annotations editable, and a never-overwrite flattened delivery copy — and canvas shapes, saved signatures and permanent redaction share that session (redaction marks rectangles or selected lines, removes touched text and drawings whole, blacks out covered image pixels, strips metadata, bookmarks and tags, and refuses form fields and some image kinds; see [limits](pdf.md#redact-pdf)), PDF forms fill interactively (#446): AcroForm text fields, checkboxes, radio groups, dropdowns and list boxes edit on the canvas with undo, Tab traversal, save and flattened copy; flat forms get overlays on ruled blanks; opt-in AutoFill reads only the user's own Contacts card. Form text is limited to the Latin WinAnsi set, `/Tabs` order is not read, and a packaged-app pass over the macOS Contacts prompt is still unverified, while every other annotation subtype stays unimplemented (text selection and ⌘C copy are implemented), and password-protected files open only as an error card. Spreadsheet display caps at 2,000,000 cells per sheet with builtin number formats only. [Audio editing and conversion](audio.md) shares one Play/Edit timeline canvas with a common `AudioSelection`, decodes compressed formats into a bounded edit buffer, and classifies each source's save capability (`EditCapability`: native WAV, FFmpeg in-place re-encode, Copy only, unavailable) — audio verbs are one registered `AudioCommand` truth shared by palette, shortcuts, context menus and Inspector (#371). Waveform analysis stops after 30 minutes. DOCX renders a subset — no headers, footers, footnotes, comments, row spans or file fonts/colors — and legacy .doc keeps the text pager. PDF pages raster through a checksum-pinned `libpdfium.dylib` fetched on first package run. The Python indent heuristic has no parser: a colon or `#` inside a string literal can mis-indent (repair with Tab/Shift-Tab line indent). Completion is excluded for oversized (≥16 MiB) read-only paged files. An editor keeps the indent it was built with, so after Save As turns a scratch buffer into Python the Tab-key width stays at the old value until the view is reconstructed; Enter auto-indent is unaffected. Enter after a line indented with hard tabs computes the level from tab width but repairs in spaces, so such files can end up with mixed indentation. JSON format and minify re-serialize through the parsed value model, so number formatting can change (`1e2` may reappear as `100.0`) and numbers beyond 64-bit precision do not round-trip exactly. The JSON tree renders a bounded subset of 2,000 nodes and shows a truncation note past that.

## Workspace

- [ ] Start with clean state. Confirm a numbered scratch editor accepts typing, sidebars are collapsed, appearance follows macOS, text is 13 px, and no toolbar (on an untitled scratch tab) or global status bar appears.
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

## Batch and video metadata (#651)

- [x] `(Mixed)` multi-file editing, video stream-copy tagging and the ExifTool adapter. Core tests remux real MP4, M4V, MOV and MKV clips with the local FFmpeg and compare packet hashes; windowed GPUI tests cover multi-selection editing.
- [ ] Run the ExifTool adapter against a real ExifTool (tests use a stand-in script), and check edited videos in QuickTime Player and Finder.

## Packaging and performance

- [x] Local source check passed with `scripts/package-macos.sh check` on 2026-12-19. Plist lint and ICNS round trip only.
- [x] Finder registration, debug bundle on macOS 27.2, 2026-12-27: after registering, Omni Pane was offered for all 44 fixture files and a folder and not for an unknown extension; the only default that changed was `.dxf`, which had none before. A cold and a warm open of files both reached the running app. The bundle was unregistered afterwards.
- [ ] Build both profiles, verify signatures and launch from Finder. Use Open With on a file and a folder. Check existing defaults remain unchanged.
- [ ] A tagged release publishes the macOS zip, its checksum and notes to GitHub Releases. The version gate and notes script pass fixtures (`scripts/test-release-scripts.sh`) and the macOS asset built on 2026-12-27, locally and by the pull request dry run, passed `codesign --verify --strict` and launched; no tag has been pushed.
- [ ] On a release build record hardware, macOS, display refresh rate and sample counts. Measure cold launch to editable scratch under 500 ms, warm tab switching within one display frame and idle CPU near zero over one minute with no active workloads.
