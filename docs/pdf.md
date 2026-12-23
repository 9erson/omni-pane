# Reading and exporting PDFs

Open the PDF context menu or the command palette to toggle thumbnails, bookmarks, two-page reading, or the current page’s annotations and forms. Bookmarks navigate to pages in the same document. The annotations panel lists comments and form field names for inspection. Use Open in Preview for editing or filling a form.

PDF-compatible **Adobe Illustrator** files (`.ai` with an embedded PDF stream) open here with the full viewer — search, zoom and text selection included. Illustrator files saved without a PDF stream stay out of the viewer and open as a read-only notice in the paged viewer instead. Apple **Localized PDF bundles** (`.lpdf`) resolve the localized PDF matching the system locale (falling back to English, then the first PDF inside the bundle) and open read-only here; the bundle's other locales stay untouched on disk.

Two-page reading pairs consecutive pages starting with pages 1 and 2. Click either page to make it current. Page jumps, search results, selection, and the single-page PNG command still address individual pages. The Inspector shows dimensions, rotation, text coverage, fonts, and annotation and form counts for the current page as it loads. It also shows the PDF version, access state, producer, creator, and document dates when available. The viewer examines the first 2,048 bookmarks and lists up to 256 annotations and 16 fonts per page.

For a locked PDF, enter the password in the masked field. An explicit unlock reads up to 128 MiB and lasts only until the document reloads or closes. Protected documents are view only. Copy, export, and OCR are unavailable even after unlocking.

## Export a copy

Choose an export in the palette or the Inspector. Enter a one-based page list such as `4, 1-3` to put page 4 first. A batch accepts up to 100 distinct pages. Reversed ranges, repeats, and invalid page numbers produce an error. The current-page and all-pages PNG shortcuts start immediately. After a full consecutive batch, the completion panel offers the next range, for example pages 101–150.

- PDF copies preserve the requested page order. Rotated copies turn the chosen pages 90° clockwise. Merge appends a second unprotected PDF to the selection, subject to the same total page limit. Forms, links, signatures, metadata, and bookmarks may be lost. Page copying does not redact sensitive content.
- PNG and JPEG produce a separate image per page at two pixels per PDF point. JPEG uses quality 90. Exports reject pages exceeding 8,192 pixels on either side or 16,777,216 pixels in total.
- TXT extracts the existing text layer with form feeds between pages. Reading order depends on the document. Markdown extracts annotation comments as indented text under page headings. Neither command creates an empty file for a selection with no matching content. Both have a 16 MiB output limit.
- Review PDF OCR uses macOS Vision locally on up to 10 scanned pages without text layers. Review English text and mean confidence per page, then choose Save TXT or Searchable PDF. Searchable copies use invisible text with approximate line positions and require upright pages and ASCII text. Check the result against the scan before relying on it.

Each completed file appears beside the original, with a numbered suffix if needed. Cancel stops between pages or before publication. A failed or cancelled image batch keeps completed images and reports how many were saved. The source stays unchanged.

## Implementation notes

The PDFium worker owns document handles. The viewer maps visible rows to physical page indices and requests only visible thumbnails, with a separate 8 MiB bitmap cache. Page metadata loads alongside the selection layout. Review data and navigation panels are transient.

`omni_core::pdf_export` validates and expands ranges and publishes completed files through a no-replace hard link from a synced temporary sibling. Filesystems that disallow hard links refuse the export. The worker checks the source stamp captured on open before and during export. The fingerprint covers the file ends, so a change confined to the middle with preserved size and modification time can go undetected. PDF assembly and rotation operate on a fresh PDFium document. The original is never opened for writing.
