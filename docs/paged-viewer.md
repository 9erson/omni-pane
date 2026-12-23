# Read-only file viewer

The paged viewer displays local snapshots. Editing the search or location fields never edits the file. **Refresh** reads the source again. **Auto** returns to the initial view, including an archive or database catalog when detected by signature. **Hex** opens the bytes even when a container is damaged. A failed read clears the previous page and export actions. Each export uses the displayed snapshot and requires a new destination.

## Bytes and text

- Pages are 64 KiB with adjustments for split Unicode characters. The footer reports the current range (zero-based, end exclusive) or hexadecimal offset and length. The percentage measures the end of the page. Encoding evidence applies only to the displayed page. The Inspector shows the file signature and byte-order mark.
- **Go** accepts a byte such as `100` or `0x64`, a byte selection such as `0x64+16`, a one-based line such as `#10`, or an inclusive line range such as `#10-15`. Selections fit one page. Line jumps scan from the beginning and count LF bytes in byte-oriented text. Use byte navigation for UTF-16.
- **Find UTF-8** scans forward for a literal byte sequence across page boundaries. Repeat for the next occurrence. **Filter page** shows matching lines on the current page, including partial lines at its edges. Clear the field and filter again to remove the filter. **Follow** tracks the last page as the file grows. **Pause** freezes that snapshot.
- Invalid UTF-8 or NUL data in automatic byte mode opens as hex with an ASCII column and the first problem offset. Try Windows-1252, UTF-8, UTF-16LE or UTF-16BE without changing the original. A decoding warning reports replacement characters. The UTF-8 export covers the displayed page or filtered text, dropping an initial BOM on unfiltered output. **Bytes** preserves the exact unfiltered slice. Copy hex or Base64 and compare the same range in another file.

## Archives

Classic ZIP, ustar TAR, gzip, gzipped TAR and 7z show a filterable list. Select a regular member for a one-page preview. **Extract copy** writes that whole member to a new file you choose. No archive path becomes a destination. A JSON manifest describes all entries, including unsafe or encrypted ones. Nested archives are never opened recursively.

Limits are 128 MiB on disk, 64 MiB expanded, 2,048 entries, 32 path components and 8 MiB per selected member or single gzip payload. ZIP directories are limited to 4 MiB. ZIP64, multi-volume ZIP, encrypted content, links and unsafe paths cannot be extracted. ZIP decoding supports stored and deflated data. The TAR and gzip readers stream through the archive without unpacking a directory. 7z archives index from header metadata only, so archives with encrypted content still list their entries as **Encrypted**; selecting such a member fails until the password flow unlocks it, and 7z decoding covers COPY, LZMA, LZMA2, bzip2, PPMd and AES256 (encrypted-header archives need the password flow first).

## SQLite

The catalog pairs ordinary tables with the schema SQL. Views, shadow tables and virtual tables are excluded from data browsing. Select a table to see 50 rows per page. A literal case-sensitive filter searches across columns. The Inspector shows journal mode, columns and foreign keys. Each page uses its own read-only transaction, including committed WAL data. Refresh for changes in the WAL. Concurrent updates can shift rows between pages.

Export schema SQL from the catalog or export the displayed rows as CSV or JSON Lines. JSON Lines preserves nulls and represents blobs with a Base64 object. CSV renders nulls as blank fields and prefixes formula-like text with an apostrophe. The reader limits schema size and page outputs to 2 MiB, visible columns to 128, and schema objects to 2,048. A progress callback stops long queries after roughly three seconds. No user SQL is executed.

## EPUB packages

EPUB archives (`.epub` or ZIP containers with `mimetype` `application/epub+zip`) parse `META-INF/container.xml`, the OPF metadata/manifest/spine, and EPUB 3 navigation (`nav`) or EPUB 2 NCX (`toc.ncx`) tables of contents under the same archive caps. Chapters list in spine reading order alongside a readable outline preview and **Export outline** (`outline.md`). Selecting a chapter extracts plain reading text (stripping `<head>`, `<script>`, `<style>` and DTD declarations) with **Export text** (`chapter.txt`) and **Export Markdown** (`chapter.md`). Every package and TOC reference is percent-decoded and normalized against zip-slip escapes before matching an enabled archive entry; unsafe links are ignored and reported.

The dedicated reading surface replaces the pager preview: a themed reading column with **Previous**/**Next** (also ←/→ and PageUp/PageDown, only while the surface is focused), a chapter picker over the resolved navigation-backed chapter list in reading order, and **Auto**/**Hex**/**Refresh** for the underlying pager. A chapter whose file is missing or unextractable shows an inline notice instead of a blank surface.

**Export PDF** writes the whole book — every readable chapter in reading order — as a paginated Letter-size PDF to a new file you choose; it never overwrites an existing path. The write runs in the background and completes with a summary pill reporting pages written, skipped (unreadable) chapters, replaced characters and a truncation notice when the 1,000-page cap hit. Output text is WinAnsi-encoded: characters outside cp1252 are replaced, so non-Latin scripts do not survive the export. A book with zero readable chapters refuses the export with a clear error and writes no file.

Chapter text is selectable (#394): dragging across the reading column highlights whole rendered lines, shift-click or shift-drag extends the selection from the original anchor (PDF-viewer semantics, including direction reversals), and **Copy Selection** — ⌘C while the surface is focused, outside any edit input — copies the passage with a line break between rendered lines and multi-byte characters intact. The row appears in the palette and the reader context menu only while a selection exists; an empty or cleared selection makes the copy a silent no-op. Starting a new selection replaces the previous one and switching chapters clears it. The surface stays read-only: selection never dirties the tab or writes the book.

## Video containers

MP4, M4V, MOV, MKV and WebM files classify by container signature (keeping M4A audio and HEIC/AVIF images on their own paths, with extension fallback for damaged headers) and open as a read-only metadata card without editing or clobbering the source. Bounded pure-Rust ISO-BMFF and EBML walkers (capped at 2 MiB of metadata reads, skipping media payloads) summarize container brand/DocType, dimensions, duration, frame rate, rotation, video/audio codecs, track counts, languages and approximate bitrate in the card, pane footer and Inspector (including Get Info). **Open With…**, **Show in Finder**, **Copy details**, **Metadata JSON** (no-clobber export) and **Inspect Hex** stay available on the card.

## Document bundles

Preview's bundle formats never dead-end in raw hex or the editor. **PSET printer presets** (`.pset`) parse as property lists — Apple XML or binary — into a readable XML preview with **Export XML**, under the same 8 MiB cap as binary plists; malformed presets fall back to the bounded byte view. **Adobe Illustrator PostScript** files (`.ai` without an embedded PDF stream) open as a read-only notice in the byte/text viewer so they never blank the PDF viewer; use **Open With…** to hand them to a drawing app. **OFD fixed-layout packages** (`.ofd`, GB/T 33190) open under the archive caps: a bounded parse of `OFD.xml` → `DocRoot` → `Document.xml` surfaces the document's pages in reading order as **Read page N** choices; selecting one extracts the page's `TextCode` text. A broken or unrecognized OFD keeps the plain archive list. Apple **Localized PDF bundles** (`.lpdf` directories) resolve their best-matching localized PDF (system locale, then English, then the first available) straight into the PDF viewer; the bundle itself stays untouched.

## Subtitles

SubRip (`.srt`) and WebVTT (`.vtt`) files edit as ordinary UTF-8 text. **Show Reading Snapshot Beside Source** renders a bounded cue timeline (capped at 5,000 cues) with cleaned inline formatting, WebVTT voice labels, malformed-block counts and time span; Inspector reports subtitle format, cue count, duration and span; and plain-text export writes the cleaned cue transcript to a new file.
