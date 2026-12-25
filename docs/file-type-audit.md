# Omni Pane file support audit

22 December 2026 · source snapshot `5b920bcc` · product research and recommendations

**First make the existing views agree about what is open, what changed and what Save will preserve.** Then prioritize three workflows that fit Omni Pane’s split panes particularly well. Preview a draft beside its source, switch between a table and its raw data, and export a selection without changing the original. The strongest new format candidates are JSON Lines, structured configuration, archives, SQLite and native Mac photos.

[Safety findings](#save-and-fidelity-findings) · [Text and code](#text-and-code) · [Documents](#documents) · [Tables](#tables) · [Images](#images) · [Audio](#audio) · [Other tabs](#other-tabs-and-selections) · [New formats](#formats-to-add) · [App research](#lessons-from-individual-apps) · [Delivery](#delivery-and-verification)

## Scope and evidence

Three parallel source reviews covered text and fallbacks, documents and tables, and images and audio. I cross-checked the routing, command registry, save paths, Inspector and footer, and separately examined non-file tabs and app references. All three reviews returned issues. No worker dropped out. This was a source audit without a packaged Mac session, fixture round-trips or user analytics. Priorities reflect task fit, reuse and data risk. They are hypotheses about demand.

| Area | Result | Key decision |
|---|---|---|
| Text, code, Markdown, JSON and fallback | Issues | Make draft state follow the document through view changes |
| PDF, DOCX and tables | Issues | Separate safe Save from exporting an approximation |
| Images and sound | Issues | Gate controls on actual frame, codec and sample support |
| Directory, browser, terminal, errors | Coverage complete by inspection | Make selection and status useful when panes are narrow |
| New formats and comparable products | Research complete | Reuse existing viewers and add distinct modes only where they change the task |

**Counting support.** The [language table](../crates/omni-core/src/languages.rs) names seven languages. Unknown suffixes can still open as UTF-8 and pass through to highlighting. The [viewer classifier](../crates/omni-core/src/viewer.rs) handles specialized formats, with extension-first Markdown and delimited files, then content detection and extension fallback. JSON has a separate tree command. A recognized signature can override a misleading name. Extensionless Kind labels such as ZIP, Video and WASM in a directory do not guarantee a viewer. A library’s ability to parse a container does not guarantee a route into the app. MP4, MOV, M4V, MKV and WebM containers are viewer-routed into a Video tab: local MP4, MOV and M4V play through macOS's native AVKit player under the GPUI-free host policy (attach only on the pane's active tab in a visible, active window; deactivation edges pause; closing the tab tears the player down and nothing persists), while MKV and WebM open the same tab as an honest unsupported-container card and a corrupt or truncated MP4 surfaces a playback-failure card instead of hanging (misnamed M4A audio and PNG content keep their own routes, and a corrupt header falls back on the extension so the file still reaches the Video tab).

The baseline below uses [product intent](product.md), [architecture](architecture.md) and [known limits](roadmap.md), with source taking precedence. The roadmap’s blanket read-only media description misses editable viewers. Architecture’s palette-only language misses current [toolbar](../crates/omni-core/src/tab_toolbar.rs) and [Inspector](../crates/omni-pane/src/inspector.rs) actions. Update those claims after verifying behavior.

## Save and fidelity findings

The first finding, plain-paragraph regeneration in Word saves, is fixed (#535). These are source-derived risks. No user data was opened or overwritten.

| Priority | Finding and evidence | First acceptance test |
|---|---|---|
| Fixed (#535) | Word saves no longer regenerate the body. [The writer](../crates/omni-pane/src/docx_patch.rs) patches the original markup, and [a classifier](../crates/omni-pane/src/docx_edit.rs) shared in wording with ODT refuses any body holding markup the patch cannot keep, naming each feature. Saving needs an initialized editor, and the staged package is re-read against the draft before it replaces the original. | Covered by `verdicts_match_the_odt_classifier_and_name_what_would_drop`, `styled_saves_change_only_the_edited_run` and the refusal tests beside them, which check the file stays byte-identical. |
| Urgent | [FileWatch](../crates/omni-pane/src/file_watch.rs) records the new stamp before invoking the reload callback. Dirty Word, sheet and audio views can decline reload, then check Save against the already updated stamp. | Edit locally, replace on disk, wait through a poll, then save. Keep both versions. Compare against the last loaded or successfully saved revision. |
| Fixed (#421) | [Sheet save and display](../crates/omni-pane/src/xlsx.rs) resolve edits the same way: one `SheetEdits` session feeds the grid, the TSV copy and the save serializer; a save with no loaded sheet refuses up front; the revision-gated mark-saved keeps typing that lands during an in-flight save dirty; and close runs through that same save, so a consented close lands the exact edited revision before the tab disappears. A declined watcher reload keeps the draft and the next save conflicts instead of clobbering. | Pinned by `sheet_save_close_test`: close-waits-for-exact-revision, typing-during-in-flight-save, failed-save byte identity with dirty retention, declined-reload draft retention, and palette/context-menu refusal parity with the pinned priority order. |
| High | [Markdown switching and JSON Tree](../crates/omni-pane/src/commands.rs) read saved content. Markdown can leave its dirty buffer behind when the tab becomes a viewer. [Dirty checks](../crates/omni-pane/src/editor.rs) then consult the view. | Change a heading without saving, preview, close, replace preview, quit and recover. Check the prompt, undo and cursor independently in two documents. Label disk snapshots until live rendering ships. |
| High | [Spreadsheet writing](../crates/omni-pane/src/xlsx.rs) builds a new workbook from values and limited formats. Guards for formulas and multiple sheets do not protect every merge, style or chart. [Delimited parsing](../crates/omni-core/src/csv.rs) sniffs comma, semicolon or tab, strips BOM and pads rows. Save picks the delimiter from the suffix. | Round-trip styled and merged sheets plus semicolon CSV, BOM, CRLF, ragged rows, embedded newlines and leading zeros. Preserve structure or require explicit export. |
| High | [WAV encoding](../crates/omni-core/src/audio_edit.rs) reconstructs PCM chunks. Cue points and tags can disappear. [Raster transforms](../crates/omni-core/src/media_transforms.rs) can flatten animated WebP or multipage input and lose color or metadata. Resize names can inherit an incorrect suffix. | Use tagged WAV, animated WebP, multipage TIFF and mislabeled JPEG. Preserve ancillary data or show exactly what the copy drops. Match output suffix to encoder. |
| High | [JSON formatting](../crates/omni-core/src/json.rs) can collapse repeated keys and change numeric literals through value serialization. | Format duplicate keys, a large integer and exponent notation. Preserve tokens or show a diff before rewriting. Keep one undo step. |
| Medium | [Paged views](../crates/omni-pane/src/large_file.rs) can show a previous range after a failed read. A page is weak evidence for whole-file encoding. [Command gates](../crates/omni-pane/src/command_registry.rs) can still see the underlying editor resource. | Open oversized Python, JSON and Markdown, invalid first bytes and a later binary page. Disable incompatible Run, Edit and transform commands. Show the failing offset. |

Other checks worth grouping with these fixes include real grid zoom instead of scaling sheet labels alone, and bitrate estimates based on milliseconds for short audio. Spreadsheet save refusals now read the same from every entry point — one shared command path with one pinned priority order (#421).

## How to read the matrices

Each section states **what exists today**. Table cells propose additions. Aliases share a row when behavior is identical. A conversion can be a new file, an explicit extraction or a copyable selection. Code and terminal outputs are intentionally limited to useful representations. A file extension change alone never counts as conversion.

The [current footer](../crates/omni-core/src/tab_footer.rs) and [Inspector preview](../crates/omni-pane/src/tab_view.rs) share a typed summary. The [right sidebar](../crates/omni-pane/src/ui.rs) also has separate metadata and transform sections. Keep the compact single line per pane. In a tight split, replace low-value fields like size with the current position or selection. Show a blocking condition first, then position, then optional details. Keep full values in the Inspector.

For every local file, standardize name, path, detected type, disk size and modified time across Get Info and the active view. Add created time, writability, symlink destination, Git status when known, last loaded revision and explicit draft versus disk size. Hide unavailable fields. Identify the inspected file by name when Get Info targets a different item from the active tab. Scope actions to a clearly named target.

## Text and code

Today the UTF-8 editor accepts up to 16 MiB. It has shared buffers, undo, search, replacement, line transforms, Base64, URL and timestamp operations. The sidebar includes path, size, lines, UTF-8 and modified time when available. The footer has lines, words, language and bytes. Python adds indentation, local completions and Run for .py. [Editor](../crates/omni-pane/src/editor.rs) · [Transforms](../crates/omni-core/src/transforms.rs) · [Run and JSON commands](../crates/omni-pane/src/commands.rs)

Add line and column, selection length and mixed line-ending warnings across editors. Put BOM, final newline, tabs versus spaces, line endings and character count in the sidebar. Offer a read-only view and comparison with the saved version for every buffer. Use syntax-aware outlines only when a parser is available.

| Input | Missing views | Useful new outputs | Inspector additions | Footer priority |
|---|---|---|---|---|
| Untitled scratch | Interpret as Markdown, JSON or pasted table without saving | New typed document, paste table to CSV, text to PDF | Draft recovery state, inferred type with override | Unsaved, selected characters |
| TXT, extensionless text and other UTF-8 | Wrapped reading, visible whitespace, side-by-side changes | LF/CRLF, UTF-8 with or without BOM, UTF-16 copy, print PDF | Paragraphs, reading time, longest line | Cursor or selected words |
| Rust .rs | Module, trait and implementation outline, documentation pane | Selected code as fenced Markdown or highlighted HTML, doc comments to Markdown | Module path, public items, nearby Cargo package | Current item, diagnostic count if available |
| Python .py | Functions/classes and adjacent last-run output | Selection to notebook code cell, source plus output to Markdown | Resolved interpreter, environment, run directory, saved revision used | Running, exit status, stale result |
| Python stub .pyi | API signatures beside matching implementation | Interface reference as Markdown or HTML | Paired module, overloads, public symbols | Current signature, unmatched definitions |
| JavaScript .js | Exports, imports and documentation outline | JSDoc to Markdown, selected object literal to JSON only for safe literal syntax | Module kind, dependencies, exports | Current function, syntax errors |
| TypeScript .ts | Type navigation and optional emitted JS preview | JS or declarations using explicit local compiler settings | Nearest tsconfig, target, module system, exported types | Active type, diagnostic count |
| Shell .sh | Function outline and invisible-character review | Annotated script listing, LF-normalized executable copy preserving mode | Shebang, executable bit, referenced variable names without values | Interpreter, CRLF warning |
| JSON .json and JSON-like scratch | Live Source, Tree and records grid, synchronized path, local schema validation | YAML, compatible TOML, object array to JSONL or CSV, subtree to JSON | Root type, selected JSON Pointer, counts, depth, duplicate keys, validation location | Validity or first error, selected path, shown/total nodes if known |
| Markdown .md, .markdown | Synchronized Source and Preview split, outline, local images, task toggles | HTML, print PDF, plain text, DOCX with fidelity summary | Front matter, headings, unresolved links, images, tasks | Current heading, words, reading time, draft status |
| Large text | Streaming find, jump to byte or indexed line, tail and filter | Exact byte slice, selected lines, filtered text or log records | Encoding evidence, indexed range, file growth, longest sampled line | Byte position, percentage, Follow or Paused |
| Non-UTF-8 text | Encoding picker with reversible preview | UTF-8 copy after showing undecodable characters | Candidate encodings, BOM, replacement count | Encoding, conversion warnings |
| Binary or unknown | Read-only hex and ASCII, byte comparison | Selected bytes to file, hex or Base64 | Signature, offset, selected byte interpretation | Hex offset, selected length, read-only |

JSON already has Format, Minify and Validate, plus a separate file-backed tree capped at 2,000 nodes. The normal tree footer repeats its label. Replace one occurrence with selection context. Markdown already switches between Edit and Preview and reports blocks, truncation and bytes. Its [parser](../crates/omni-core/src/markdown.rs) caps at 5,000 blocks and omits raw HTML and images. Never export a truncated preview as the complete document. The [64 KiB pager](../crates/omni-pane/src/large_file.rs) already has navigation and a byte range in its controls. Move that range into the footer to avoid duplication. Binary pages currently can end at an error and external handoff.

## Documents

[PDF](../crates/omni-pane/src/pdf.rs) already supports page navigation, zoom and fit, search, text selection and copy, Preview handoff, and PNG export for the current page or up to 100 pages in the all-pages action. The Inspector includes title, author, pages, zoom and size. The footer shows total pages, zoom, format and size. Put the current page there even when the HUD fades.

[Word](../crates/omni-pane/src/docx.rs) renders headings, styled runs, lists, simple tables, links and bounded images. It offers a text editor with bold, italic, underline, strikethrough, heading and list controls (#534), adds and removes paragraphs (#552), edits table cells (#555), finds and replaces (#549), and saves in place only when every element of the body survives (#535). The sidebar already has title, creator, zoom, paragraphs, tables, images and size. Counts and size dominate the footer. Reading stops at 20,000 blocks or 50 inline images. Headers, footnotes and revisions need explicit handling. ODT shares the same document viewer (#402): routing by extension plus the package's zip `mimetype` member, a Preview over the shared document-text model, plain-text editing, and honest saves that refuse when the classifier says a feature would drop, rewriting only `content.xml` inside the original package.

| Input | Missing views | Useful new outputs | Inspector additions | Footer priority |
|---|---|---|---|---|
| PDF with text | Thumbnail rail, bookmarks, two-page reading, annotations and forms, rotate or reorder in a copy | Page ranges to PDF, merge PDFs, selected pages to JPEG, text layer to TXT, annotations to Markdown | Page dimensions and rotation, version, producer, dates, fonts, permissions, form and annotation counts | Page 7/42, match 3/12 or selected text length |
| Scanned or locked PDF | Detect absent text, local OCR review, password prompt when supported | Searchable PDF copy, OCR text with page breaks, only after authorized opening | Text coverage by page, OCR language and confidence, lock state | Image only, OCR progress or Locked |
| DOCX | Outline, comments, revisions, embedded assets, compare text, supported rich edits | TXT, Markdown, HTML, tables to CSV, original embedded media. PDF only through a layout-capable renderer | Last editor, dates, language, heading tree, comments, tracked changes, omitted elements | Words, section, zoom or simplified-edit warning |
| ODT | Formatting controls shared with DOCX (#534); inline images render and survive saves (#545), while text boxes, embedded objects and images in table cells still refuse; heading outline with navigation (#547) | Text copy from the reading view; ODT saves are in-place and honesty-gated rather than exports | Format, editing mode, paragraphs, tables, Preview limits naming the refused features | Paragraphs, tables and the save-refusal notice |

For a 150-page export, show the actual range and offer the remaining 50. For a contract with tracked changes, state which revision is being rendered before extracting text. Never infer reliable pagination from a reflowed Word view.

## Tables

[Sheet view](../crates/omni-pane/src/xlsx.rs) already gives workbook tabs, virtualized grid, selection, TSV copy, View/Edit, cell changes and undo/redo. It shows cached formula results. The limit is 2 million cells per sheet. Inspector fields include sheet names or count, active sheet, used dimensions, populated cells, zoom and bytes. Footer fields include active sheet, rows, columns, format and bytes. [CSV parsing](../crates/omni-core/src/csv.rs) handles quoting, embedded newlines and delimiter detection. The edit session spans all seven spreadsheet formats — CSV, TSV, XLSX, XLSM, XLS, XLSB and ODS all open the same editable grid with the shared in-cell overlay and formula bar — and saves stay lossless-only: delimited text writes back verbatim for CSV/TSV, and every other format refuses to rewrite with a named reason (multi-sheet drop, format rewrite, container replacement, formula loss, styles/merges/objects, delimited destination — one pinned priority order surfaced identically from the palette, the context menu and the shortcut, #421). Close waits for the exact edited revision, typing during an in-flight save stays dirty, failed saves leave the file byte-identical, and a declined watcher reload keeps the draft (all pinned in `sheet_save_close_test`).

All tables should gain sort and filter without modifying source order, frozen headers, find, a column profile and a record detail view. Export should ask for selection, visible rows, sheet or workbook. Show the chosen range and whether hidden rows are included. Put cell address or range in the footer first. Show count and sum for numeric selections and never silently coerce identifiers.

| Input | Missing views or edit limits | Useful new outputs | Inspector additions | Footer priority |
|---|---|---|---|---|
| CSV | One shared edit session across the in-cell overlay and a formula bar in Edit mode (#417, #418, #419). Type to replace or double-click to correct a value; the bar shows the cell reference and raw value (formula text when present), and Focus Formula Bar (⌘E) moves the session between hosts without losing the draft. Enter/Tab commit and move, Escape cancels; raw source linked to grid, delimiter and header controls, preserve ragged rows | TSV, XLSX with explicit types, JSON records, JSONL, Markdown table | Detected separator, quoting, BOM, line endings, inconsistent rows, nulls | Separator, visible/total rows, bad rows |
| TSV | One shared edit session across the in-cell overlay and formula bar (#417, #418, #419) with type-to-replace and double-click to preserve; source with visible tabs, paste preview, row detail | Quoted CSV, XLSX, JSONL, HTML or Markdown table | Tab count consistency, embedded tabs, empty fields, header map | Tab, selected range, filtered count |
| XLSX | One shared edit session across the in-cell overlay and formula bar with type-to-replace and double-click to preserve (#417, #418, #419); the bar seeds the formula text; formula and values toggle, named ranges, sheet navigator. Saves stay lossless-only (#421): single-sheet formula-free workbooks refuse to rewrite (styles, merges, objects) and multi-sheet, formula-bearing or richer workbooks refuse with the named reason in pinned priority order | Selected sheet to CSV/TSV, JSON records, range to HTML, each sheet to separate files | Formula text and cached value, data type, merged ranges, hidden sheets, save eligibility | Cell, selection aggregate, values only |
| XLSM | One shared edit session across the in-cell overlay and formula bar with type-to-replace and double-click to preserve (#417, #418, #419), export only. Read-only macro inventory, formula inspection, edit an extracted copy. In-place save refused with the format-rewrite reason, identical from every entry point (#421) | Macro-free values XLSX, individual CSVs with explicit omission warning | Macro presence, external links, hidden sheets, formula count | Macros inactive, export only |
| XLS | One shared edit session across the in-cell overlay and formula bar with type-to-replace and double-click to preserve (#417, #418, #419), export only. Legacy workbook reader with date and formula inspection. In-place save refused with the legacy-container reason, identical from every entry point (#421) | Values XLSX, CSV/TSV per sheet, range to Markdown | Workbook version if known, date system, encoding, unsupported objects | Legacy, active cell, export only |

**Example.** For a semicolon CSV containing `00123`, an empty field and a quoted newline, open the grid with text preserved. Show the raw record when selected. Saving should preserve the dialect. Exporting to JSON should ask whether empty means empty string or null and how to resolve repeated headers. Supply a preview of the first few output records.

## Images

[Image view](../crates/omni-pane/src/viewer.rs) offers pan, fit, actual size and zoom, including animated GIF/WebP handling. The sidebar already includes format, pixel dimensions, bytes, zoom and available camera, ISO, exposure, f-number, focal length and capture date. The footer reports dimensions, zoom, format and size.

[Current transforms](../crates/omni-core/src/media_transforms.rs) accept PNG, JPEG, WebP, BMP and TIFF for PNG/JPEG/WebP conversion excluding self, plus 50% and 25% resize. JPEG and WebP offer compression. WebP is lossless re-encoding and may grow. The input cap is 50 megapixels. JPEG flattens transparency on white. GIF and SVG have no equivalent presets. The following outputs extend those capabilities.

Add crop, rotate, flip, arbitrary target size, before/after comparison and a pixel sampler to raster views. Put bit depth, color model, embedded ICC profile, orientation, resolution, alpha and whether the preview is downsampled in the Inspector. Show location metadata only on explicit reveal. Offer a metadata removal option and report what the encoder actually retains.

| Input | Missing views | Useful new outputs | Inspector additions | Footer priority |
|---|---|---|---|---|
| PNG | Alpha channel, light/dark background, APNG frame detection | Optimized PNG, ICO/ICNS size set, AVIF | Palette, alpha, gamma, animation chunks | Pixel coordinate and RGBA, frame if animated |
| JPG / JPEG | Upright versus original, compression preview, lossless rotation where possible | HEIC, AVIF, TIFF, PDF, privacy-clean copy | Lens, orientation tag, progressive mode, subsampling, GPS present | Crop dimensions, profile warning |
| WebP | Frame strip, pause, step, compare quality | Animated GIF, PNG sequence, quality-controlled WebP | Lossless/lossy, loop count, frame timing, alpha | Frame/total, time, output estimate |
| GIF | Pause, scrub, loop range, frame inspection | Selected frame to PNG, contact sheet, animated WebP or MP4 | Palette size, disposal, timing, loops, duration | Frame/total, elapsed, paused |
| BMP | Pixel grid, indexed palette, channel masks | TIFF, ICO, lossless PNG batch export using existing encoder | DIB variant, compression, row order, palette | Bits per pixel, pixel value |
| TIF / TIFF | Page strip, per-page zoom, high-depth preview | All pages to PDF or numbered PNGs, selected page to TIFF | Page count, per-page depth, compression, resolution and color | Page/total, depth or downsample warning |
| SVG | XML source with live safe preview, element outline, bounds | PNG at chosen scale, vector PDF where supported, optimized SVG copy | viewBox, intrinsic units, element count, fonts and external references | Scale, rendered size or XML error line |

For a transparent icon, preview the JPEG matte and let the user choose its color. For a moving WebP, offer Current Frame and All Frames explicitly. For SVG, disable script and remote resource loading by default and identify omitted dependencies.

## Audio

[Audio](../crates/omni-pane/src/audio.rs) has playback, seeking, speed, waveform and an Edit segment. Only [16-bit PCM WAV](../crates/omni-core/src/audio_edit.rs) has the in-place edit path, including cut, copy, paste, trim, normalize and history. Waveform decoding is capped at 30 minutes. Inspector fields already include duration, codec, sample rate, channels, approximate bitrate and size. The footer has duration, speed, format and sample rate.

Prioritize elapsed/total time in Play and selected duration in Edit. Add channel-separated waveforms, A/B loop, spectrogram, markers and a separate tag editor. Put tags, artwork, loudness, peak, clipping and waveform coverage in the sidebar. Offer Edit a WAV Copy where decoding works. Explain that converting a lossy source to lossless preserves decoded samples without recovering lost detail.

| Input | Missing views or limits | Useful new outputs | Inspector additions | Footer priority |
|---|---|---|---|---|
| WAV | Channel solo, cue list, fades, non-PCM16 conversion preview | Selected audio to WAV, FLAC, AAC or MP3 | PCM/float, bit depth, cues, extra chunks, channel layout | Selection length, peak, unsaved edits |
| MP3 | ID3 and cover review, gapless playback detail | Decoded WAV, clipped listening copy, artwork and tag JSON | ID3 version, VBR/CBR, encoder delay, track and album | Elapsed, bitrate mode |
| FLAC | High-resolution sample inspection and cuesheet tracks | Original-depth WAV, track split, portable AAC copy | Bits per sample, compression ratio, comments and cues | Depth, rate, current track |
| OGG / OGA | Stream selector and comments, identify actual codec first | Supported stream to WAV or FLAC, Opus listening copy | Stream count, Vorbis or Opus, vendor and tags | Codec, stream index |
| Opus | Recognized but decoder missing. First deliver playback, seek and waveform | WAV or FLAC after decoding works, tag extraction independently | Pre-skip, mapping, original rate if recorded, gain | Decoder unavailable, then position |
| M4A | Chapters, artwork, audio track selection, distinguish AAC from unsupported codecs | Compatible AAC stream extraction, WAV, chapter clips | Codec profile, chapter list, gapless flags, cover | Chapter and remaining time |
| AAC | Frame and stream information, seek indexing for raw streams | M4A remux when compatible, decoded WAV or FLAC | Transport, profile, estimated duration confidence | Estimated time marker, profile |

Treat the suffix and codec separately. The [enabled dependencies](../crates/omni-pane/Cargo.toml) and [documented codec limits](roadmap.md) are the starting point for fixture tests. Verify each combination before promising playback. Mark an uncomputed waveform tail as unavailable so it cannot be mistaken for silence.

## Other tabs and selections

These are part of the workspace even though they are not conventional file formats. [Tab summaries](../crates/omni-pane/src/tab_view.rs) · [Selection metadata](../crates/omni-pane/src/inspector.rs) · [Terminal](../crates/omni-pane/src/terminal.rs) · [Browser](../crates/omni-pane/src/browser.rs)

| Surface and current baseline | Missing views | Useful outputs | Inspector additions | Footer additions |
|---|---|---|---|---|
| Folder, list with counts, hidden state, path and single-selection details | Gallery, columns, size breakdown, compare two folders | Relative-path manifest as CSV/JSON, ZIP selected files, contact sheet | Kind distribution, volume, available space, optional recursive size with cancellation | Filtered/total, selected bytes |
| Multiple items, counts and combined known file bytes | Side-by-side compare for two, batch preview for many | Compatible batch conversions, per-item results and skipped reasons | Shared fields versus mixed values, date range, common parent, unreadable count | Selected bytes and pending items |
| Terminal, shell, directory, dimensions and status in sidebar, directory in footer | Searchable scrollback, frozen output, command sections if shell integration exists | Explicitly selected output as TXT, ANSI-free text or fenced Markdown | Session age, local process and last exit status when known | Busy or exit code, scrollback position |
| HTTP(S) browser, URL in sidebar and footer | Reader, find, print preview | PDF, selection to Markdown with source link, local snapshot on request | Page title, origin, content type and load state when exposed | Host, load progress, zoom or find result |
| Error tab, generic unavailable footer | Failure details, retry and alternate viewer | Copy redacted diagnostics, preserve original bytes | Attempted viewer, detection reason, failed stage, recovery actions | Missing, unsupported, locked or unreadable |

Keep browser content isolated from shell and files. Keep terminal export deliberate and local. Avoid persisting secrets from URLs, terminal history or output. For failed opens, never replace protected drafts with an empty document.

## Formats to add

The ranking favors tasks that fit beside existing work, can reuse a current view, and have a credible local implementation. **First** means investigate and prototype after save protection. **Next** means a new decoder or interaction needs validation. **Later** means substantial fidelity or maintenance cost. Generic text availability, extensionless labels and incidental parser recognition are counted separately from dedicated support.

| Order | Format and rationale | First view and output | Inspector and footer |
|---|---|---|---|
| First 1 | JSONL, NDJSON and .log. Omni Pane already writes [local JSON Lines logs](../crates/omni-core/src/observability.rs). | Streaming records, raw line beside tree, severity/time filters, follow. Export visible rows to CSV, JSON array or JSONL. | Fields, timestamp span, malformed lines. Footer shows visible matches and Follow state. |
| First 2 | YAML/YML, TOML, XML and plist. Reuse the tree and source workflow, including Omni Pane preferences. | Source and tree, local validation, XML outline, binary plist reader. Export compatible JSON, XML/binary plist copies. | Schema, duplicates, comments, anchors, namespaces, typed values. Footer shows key path or first error. |
| First 3 | ZIP, TAR, GZ/TGZ, 7z and RAR. Browse, preview, export a manifest or extract the whole archive. RAR (4.x and 5.x) opens read-only in the same bounded listing through the vendored UnRAR library; split / multi-volume sets are refused with a clear message (#411). | Extract Archive… or Extract Here with progress, cancellation, multi-select and the collision sheet (Replace / Skip / apply-to-all / Cancel, #415). | Packed/unpacked size, encryption, method, unsafe paths. Footer shows selected entries and expanded bytes. |
| First 4 | SQLite, DB, SQLite3. A natural extension of the table viewer. | Read-only snapshot, schema tree, paged table and filters. Export visible rows to CSV/JSONL or schema SQL. | Tables, indexes, columns, foreign keys, journal state. Footer shows table and returned rows. |
| First 5 | HEIC/HEIF and AVIF. Close the gap for Mac photo folders. | Native decode where available, primary image and auxiliary item chooser. Export upright JPEG, PNG or TIFF. | Color profile, HDR, depth and image count. Footer shows item and tone-mapping status. |
| Next | ODS and XLSB. Routing and container branches landed: both open the editable sheet grid and refuse saves with their named container reasons (#421). | Round-trip fixtures, export a sheet as CSV or plain XLSX. | Container, formulas, hidden sheets. Footer marks read-only. |
| Next | HTML/HTM, CSS, JSX/TSX, MJS/CJS, SQL and .env. Improve generic source support. | Isolated offline HTML preview, CSS swatches, symbol outlines, SQL formatting and masked environment view. Export print PDF, palette or redacted template. | Dependencies, dialect, missing references or duplicate names. Footer shows mode and diagnostics. |
| Next | Diff and patch. Existing Git status dots create an entry point. | Unified or split comparison, hunk navigation, export selected hunks as patch. | Changed paths and per-file totals. Footer shows hunk index and added/removed lines. |
| Next | MKV/WebM playback beyond the honest fallback card, plus SRT/VTT. MP4, MOV and M4V already play natively in-app with the host-driven lifecycle (#408), Space to play/pause and palette and context menu commands to seek by ten seconds or return to the start (#409). | Frame step, subtitle timeline, export stills, audio or converted subtitles. Start with platform-supported tracks. | Codec, rate, rotation, language and tracks. Footer shows timecode or cue. |
| Next | AIFF/AIF, CAF, ALAC in M4A and Opus decoding | Reuse audio transport and waveform, export WAV/FLAC copy. | Actual codec, depth and channels. Footer shows time and decode state. |
| Shipped (#542, editable #404) | RTF | Open and edit in the document viewer through a bounded control-word parser ([rtf](../crates/omni-core/src/rtf.rs)): text edits, the shared formatting commands, and in-place saves through the RTF writer — guarded, verified by reparse, atomic; semantically unchanged drafts leave the bytes untouched. Documents with features the model drops (images, footnotes, unsupported fields) are copy-only and refuse to save. No export rows. | Format, editing state, omitted features and an explicit truncation note. |
| Next | RTFD, legacy DOC, Pages, PPTX, Keynote and Numbers (ODT landed in the document viewer, #402) | First expose platform preview when available. Add reading or slide thumbnails and asset extraction by format. Export TXT or PDF only where supported. | App, author, pages/slides/sheets and omitted features. Footer shows position and fidelity limit. |
| Partly done | MusicXML (`.musicxml`, `.mxl`, score `.xml`) | Opens in a Score tab with pages engraved by the bundled Verovio engine (#666), PDF-style layouts and zoom, Go to Measure, outline, parts and problem list (#667, #668). Plain files have Preview, Edit and Split over one editor document; `.mxl` is read-only and extracts to `.musicxml` (#671). Practice playback with the system's General MIDI sounds, mute and solo per part, tempo, loop, count-in, playhead and click to seek (#669). | Transposition and exports (#670, #672). |
| Next | EPUB and plain-text books | Reflow reader with selectable, copyable chapter text (drag selection, ⌘C in reading order), chapters, per-book reader preferences (bounded font size, installed font families, Light/Dark/Sepia reader appearance — persisted per book in an atomic Application Support sidecar, corrupt sidecars degrade to defaults), reopening a book restores its last chapter and in-chapter scroll offset from the same sidecar (clamped on restore, moved books start fresh), search, export of the whole book or the current chapter as PDF, plain text or Markdown (#398), and an opt-in focused reading view (Toggle Focused Reading, runtime-only per tab) that hides chrome while keeping the picker, prev/next and copy reachable. | Author, language, cover and contents. Footer shows chapter and progress. |


| Later | Parquet, Arrow, Feather and DuckDB | Project columns, preview samples and filtered results, export CSV/JSONL. | Schema, row groups and compression. Footer distinguishes sampled from total rows. |
| Later | IPYNB and Mermaid/DOT | Static notebook cells or diagram source beside render, export Markdown, SVG or PNG. | Kernel metadata, cached outputs or graph size. Footer shows cell or parse error. |
| Later | ICO/ICNS, camera RAW/DNG, PSD and fonts OTF/TTF/WOFF | Icon-size picker, embedded photo preview, layer composite or type specimen. Export selected raster or specimen PDF. | Sizes, camera data, layers or font axes/license. Footer shows active variant. |
| Later | XZ and Zstandard | Extend archive browsing or decompress a single stream, extract selected entries. | Method and volumes. Footer shows progress or missing volume. |
| Later | EML, MBOX, ICS and VCF | Offline message, calendar and contact preview. Extract attachments, events or contacts. | Sender, dates, timezone or field coverage. Footer shows record and attachment counts. |
| Later | GPX, GeoJSON, KML and FIT | Offline geometry, track and coordinate table, export compatible GeoJSON or CSV. | Bounds, coordinate system and elevation. Footer shows selected point or distance. |
| Later | WASM, executables and app bundles already recognizable in listings | Read-only identity, package contents and hex view. Export metadata report only. | Architecture, version, bundle identifier. Footer shows detected type and offset. |

For configuration conversion, preview unsupported dates, binary values, comments, aliases and mixed XML content. For archives, reject path escapes and cap expanded bytes, entry count and nesting. For SQLite, open user-selected data read-only, account for the WAL and never treat the app’s live session database as a scratch workbook. For native previews, distinguish platform handoff from an editable Omni Pane document.

## Lessons from individual apps

The linked product documentation describes the observed feature. The last column is a proposed adaptation for Omni Pane. These comparisons were researched from published materials, without installing the apps.

| App or tool | Documented behavior | What to borrow |
|---|---|---|
| [VS Code Markdown](https://code.visualstudio.com/docs/languages/markdown) | Editor and preview scroll together, with heading navigation. | A linked split should follow the active heading and let a reader temporarily unlock scrolling. |
| [VS Code JSON](https://code.visualstudio.com/Docs/languages/json) | Associated schemas support suggestions and validation. | Show syntax and schema errors separately, with local schemas and a jump to the exact value. |
| [Obsidian](https://obsidian.md/help/Editing%2Band%2Bformatting/Properties) | Notes expose typed properties including dates, links and checkboxes. | Put front matter in the existing right sidebar, preserving unknown keys and source formatting. |
| [Rons Data Edit](https://www.ronsplace.ca/Products/RonsDataEdit) | Delimiter profiles, text-preserving filtering and export of a file or view. | Treat the dialect as document state. Make Export Visible Rows explicit and protect leading zeros. |
| [DB Browser for SQLite](https://sqlitebrowser.org/) | Visual database browsing, search and SQL facilities. | Deliver schema navigation and data browsing before offering any SQL editing. |
| [lnav](https://lnav.org/features) | Timestamp-based log merging and a timeline view. | Align selected logs by time, retain source and line identity, and jump between errors. |
| [Apple Preview image export](https://support.apple.com/guide/preview/convert-image-file-types-prvw1012/mac) and [PDF annotations](https://support.apple.com/guide/preview/annotate-a-pdf-prvw11580/mac) | Explicit export format choices and editable annotations. | Put settings behind Export Copy and separate editable annotations from flattened delivery copies. |
| [Krita](https://docs.krita.org/en/reference_manual/dockers/animation_timeline.html) | A timeline for frame editing and playback. | Borrow the frame strip, step and range controls for GIF and WebP. A full animation studio would be excessive. |
| [Audacity](https://manual.audacityteam.org/man/spectrogram_view.html) | Spectrograms reveal how frequency energy changes over time. | Switch between waveform and spectrogram while retaining the time selection and transport. |
| [MediaInfo](https://mediaarea.net/en/MediaInfo) | Distinct container and stream fields, with report export. | Separate M4A from AAC, group metadata by track and add Copy Technical Details. |
| [BetterZip](https://macitbetter.com/) | Flat, outline, icon and column views of archives. | Reuse folder navigation and file previews for archive members. Start with selective extraction. |
| [010 Editor](https://www.sweetscape.com/010editor/) | Text and hex views plus structured binary interpretation. | Replace the binary dead end with read-only bytes, ASCII and selection interpretation. |
| [Pandoc](https://pandoc.org/MANUAL.html) | Document readers and writers share an intermediate representation with known fidelity limits. | Define the supported subset for each document export and preview what is omitted. Avoid a promise of identical layout. |

## Delivery and verification

1. **Protect originals.** Gate commands on the loaded view, actual codec or container, successful extraction, dirty revision and save capability. Make refusal reasons visible before editing. Show Save Copy when rewriting could lose content. Test every urgent scenario above with disposable fixtures.
2. **Make the footer immediately useful.** Start with editor line/column, PDF current/total, sheet address, audio elapsed/total and paged offset. Verify at narrow split widths and in Zen. Avoid rescanning a large buffer or decoding media on every frame.
3. **Link source and rendered views.** Start with Markdown and JSON, then CSV/TSV and SVG. Use one authoritative document with a revision number, shared undo and per-view scroll state. Invalid edits should keep the source accessible and label a previous valid preview as stale.
4. **Add a consistent Export Copy workflow.** Offer only applicable targets in the Inspector and palette. Show source revision, selection scope, destination, format settings and expected losses. Start with Markdown to HTML, CSV/TSV to JSONL, JSON records to CSV, PDF ranges and SVG to PNG. Use unique sibling files, cancellation and explicit partial-result reporting.
5. **Expand formats in small groups.** Test JSONL against the app’s own logs, configuration against preferences, ZIP against nested member previews, SQLite against a WAL-backed sample and HEIC against rotated phone photos. Confirm actual demand before taking on full Office or layered-media editing.

**Definition of done for a format.** Test a valid file, a misleading suffix, invalid content, a resource-limit case, a read-only location and an external change. Exercise open, preview replacement, mode switch, selection, copy, save or export, undo, close, reopen and recovery where applicable. Verify exports in an independent reader and compare the original bytes before and after. Test command parity across shortcuts, palette, toolbar, Inspector and context menu. Keep expensive work bounded, cancellable and local.

For future Rust implementation, keep parsing and conversion models in omni-core and UI in omni-pane. Run the repository’s format, core test and application check commands and exercise affected flows on macOS. This report changes no application behavior and marks no roadmap checks complete.
