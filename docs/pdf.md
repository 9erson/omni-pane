# Reading and exporting PDFs

Open the PDF context menu or the command palette to toggle thumbnails, bookmarks, reading layouts, or the current page’s annotations and forms. Bookmarks navigate to pages in the same document. The annotations panel lists comments and form field names for inspection. Form fields are filled directly on the canvas (see **Fill PDF forms** below).

Four reading layouts (#437) switch live from the palette, shortcuts (⌥⌘1–4), or the context menu: **Continuous Scroll** stacks every page in one track, **Single Page** turns one page at a time (wheel and trackpad scrolling page through the document instead of scrolling between pages), **Two Pages** pairs consecutive pages starting with pages 1 and 2, and **Contact Sheet** shows a four-across overview grid. Click either page of a spread to make it current. Page jumps, search results, selection, and the single-page PNG command still address individual pages.

**Use Dark Appearance for PDF** (⌥⌘D) renders bright pages comfortably in dark themes by inverting each rastered page at display time. It is a live, non-destructive transform — the file on disk is never modified, and toggling off restores the original colors.

Documents that define logical page labels (a `/PageLabels` tree, such as roman-numeral front matter) show those labels in the HUD page indicator, the footer, thumbnails, the Table of Contents, and Go to Page. There an entry means the first page carrying that label (`iv`, or `1` after roman front matter); digits no page carries are physical page numbers. Documents without labels keep plain 1-based numbering everywhere.

Personal **Bookmarks** (⌘B adds or removes one on the current page; ⌥⌘B opens their rail) are your own page marks, listed separately from the document's read-only Table of Contents outline. Both rails jump to pages and feed Go Back / Go Forward. Name a bookmark with **Rename Bookmark on Current Page…**, the ✎ button, or a double-click on its row; Enter keeps the name, Esc cancels, and a blank name restores the page label. The bin button removes it.

**Use Logical Page Numbers** (palette or context menu, on by default) switches between the document's page labels and physical page numbers.

A PDF tab restores its layout, dark appearance, page-numbering choice and personal bookmarks with the session and with Reopen Closed Tab. They are stored in the local session record, not in the PDF, so closing a tab for good discards them. Jump history, crop drags and unsaved page edits are not restored this way.

**PDF Metrics** in the Inspector shows the Media Box, Crop Box, and the active selection's coordinates and size. A palette command cycles the unit between points, inches, and centimeters (⌥⌘M); every value carries its unit.

PDF-compatible **Adobe Illustrator** files (`.ai` with an embedded PDF stream) open here with the full viewer — search, zoom and text selection included. Illustrator files saved without a PDF stream stay out of the viewer and open as a read-only notice in the paged viewer instead. Apple **Localized PDF bundles** (`.lpdf`) resolve the localized PDF matching the preferred macOS language (falling back to the same language in another region, English, then the first PDF inside the bundle) and open read-only here, including when activated from Files or the Explorer; the bundle's other locales stay untouched on disk.

The Inspector also shows dimensions, rotation, text coverage, fonts, and annotation and form counts for the current page as it loads. It also shows the PDF version, access state, producer, creator, and document dates when available. The viewer examines the first 2,048 bookmarks and lists up to 256 annotations and 16 fonts per page.

For a locked PDF, enter the password in the masked field. An explicit unlock reads up to 128 MiB and lasts only until the document reloads or closes. Protected documents remain view only for ordinary page edits, copying, exports, and OCR. Changing their security settings requires the current owner password, even when the PDF opens without a prompt.

## Fill PDF forms

AcroForm widgets — text fields, checkboxes, radio groups, dropdowns and list boxes — are editable directly on the page. Click a widget to use it: text fields open an inline editor anchored to the widget, checkboxes and radio buttons toggle on click, and dropdowns open their option menu. Every write goes through the shared PDF edit session, so form entries count toward the dirty tab, share the ⌘Z / ⌘⇧Z history with every other edit, and save with ⌘S into the file. Reopening a saved filled PDF reads every value back.

**Tab** and **Shift-Tab** cycle through the fields in tab order (page order, then reading order; the PDF's explicit `/Tabs` metadata is not available) and skip read-only fields. A focused field keeps the editing keys: **Space** or Enter toggles a checkbox, chooses a radio button or opens a dropdown, the arrow keys step a dropdown's selection, and Backspace and the clipboard shortcuts do not reach the document. In an open text field those keys edit the text; Enter commits, Tab commits and moves on, and Esc cancels. Clicking elsewhere or saving also commits. Text the built-in form font cannot show (anything outside the Latin WinAnsi set) is refused and stays in the open field.

Read-only fields are outlined but refuse writes honestly. Permission-restricted documents and read-only sources (Illustrator files, localized bundles) disable form filling entirely.

**Detect Form Fields** (palette) serves flat PDFs with no AcroForm widgets: it scans every page for ruled blanks (wide, thin horizontal lines) and places editable text overlays on them, one undoable batch per page. Click an overlay, or Tab between them, to type. Overlay text becomes page content when saved, after which it is no longer editable as a field. **Delete Detected Form Field** removes the overlay being edited. A page with placed overlays must be saved before it can be cropped. Detection is a heuristic and will not find every kind of flat layout.

**Contacts AutoFill** is local and opt-in. Turn on *PDF form AutoFill from local Contacts* in Settings (default off). The first time you then open a text field named like a name, email, phone, address, city, state, ZIP or organization, Omni Pane asks before reading anything; macOS shows its own permission dialog too. Only your own card (the one Contacts marks as yours) is read. Suggestions appear under the field and fill it only when clicked. Nothing leaves the Mac, is logged or is saved apart from the values you accept.

**Flatten PDF Copy…** bakes every filled value into page content in a sibling copy with no editable widgets.

## Redact PDF

Mark content with **Redact Region** (drag a rectangle) or select text and choose **Redact Selection** (one region per selected line). Marks are previews: nothing is removed until you confirm, and you can delete or undo them. **Apply Redactions…** or ⌘S asks for confirmation, then saves in place and clears undo history. **Save Redacted Copy…** leaves the original and the open document unchanged.

What the confirmed save does:

- Text and drawings touching or within 1 pt of a region are removed whole, so a long text run or a background shape can disappear entirely. Annotations touching a region are deleted.
- A fully covered image is removed. A partly covered image keeps its other pixels; the covered ones are blacked out, rounded outward to whole pixels, in a new image that replaces the original. It is stored losslessly as 8-bit gray or RGB, so the file can grow and a CMYK or ICC color profile is not kept. Its soft mask is made opaque over the region and alternate images are dropped.
- Document properties, XMP metadata, bookmarks, the accessibility structure tree, and alternate and replacement text are removed from the saved file, whether or not they mention the redacted words.

The save is refused, and nothing is written, if a mark covers a form field; grouped content (a form XObject) holding an image; an inline image; a stencil or separately masked image; a soft mask that is not plain 8-bit gray; or an image also drawn somewhere unmarked.

**Search & Redact…** looks through every page for email addresses, phone numbers, US Social Security numbers, credit card numbers (Luhn-checked), IPv4 addresses, and your own text or regular expression, ignoring case. Untick any match you want to keep, then **Mark for Redaction**: the rest become ordinary pending marks, undone in one step, and nothing is destroyed until you confirm. Pages without searchable text are counted and skipped, so scans and pictures of text are never searched.

Before a redacted file is written, and again after, Omni Pane looks for every marked string in the text layer, page content, decompressed data streams, document strings, metadata and raw bytes. If one survives, nothing is written and the message says where. If it survives only because you also left a match of it unticked or deleted its mark, the file is saved and the message lists what remains. Redaction always drops document properties, XMP and earlier revisions; the ticked-by-default option in the confirmation also removes document IDs and other hidden data.

Not scrubbed: attached files, named destinations, page labels, form field values away from the marks, images used only inside pattern fills or Type 3 fonts, and the same words anywhere outside the marked regions. While marks are pending, export, permissions and flattened copy are unavailable, and marked pages cannot be cropped.

## Crop PDF

Choose **Crop PDF** in the palette or PDF context menu. Drag across the page to draw a rectangle, then drag any corner to adjust it. The bar shows width and height in points as you drag. The Inspector previews the Crop Box coordinates in your chosen unit. Press Esc or choose **Cancel** to discard the draft.

Choose **Current Page** to trim the displayed page or **Entire Document** to use the same PDF coordinates on every page. Each page clips the box to its own Media Box. If the rectangle misses any page, the entire edit fails. Both choices create one undo step. Save updates the original, and Save Copy writes a sibling while keeping pending edits in the tab.

Cropping changes the visible area only. The original Media Box and hidden content remain in the file. Use a redaction tool to remove sensitive information.

## Toolbar

The toolbar under the tab strip holds Undo, Redo, Highlight, Note, Draw and Redact, and a Save menu with Save, Save Copy and Revert. They work with the sidebars closed; a new note opens Highlights & Notes, where it is typed. A PDF has no Edit mode. A tool that can't run right now is grayed out and its tooltip says why: Highlight waits for selected text, and a protected PDF blocks edits until it is unlocked.

## Draw shapes and sketches

Pick a tool — Rectangle, Square, Oval, Circle, Line, Arrow, Ink Sketch, Polygon, Star, Speech Bubble, Text Box or Loupe Callout — from the command palette or the docked PDF toolbar's **Markup** group, then drag on the page. Square and Circle keep their sides equal. The tool stays active so you can draw several in a row; pick it again, or choose **Cancel Draw Tool**, to stop.

- **Polygon:** click once per corner, then press Enter or double-click to close it. Esc discards the corners.
- **Smart Shapes:** with the toggle on, a sketched line, rectangle, oval or corner shape (such as a triangle) becomes that shape. Other sketches stay as drawn.
- **Text Box:** typing starts as soon as you place it. Enter breaks the line; ⌘↩ or clicking elsewhere finishes; Esc drops what you typed. Editing keys, including Space, Backspace, arrows and ⌘A/C/V/Z, stay in the box. Double-click a box to edit it again. Words wrap inside the box, and lines that do not fit are not drawn. Only Latin characters are supported, as in form fields.
- **Loupe:** a ringed circle showing the page content under it at twice the size. It magnifies the page itself, not other markup drawn over it.

Click a shape to select it, drag to move it and drag its handles to resize (lines and arrows by their endpoints). With a shape selected, **Change Markup Color**, **Cycle Shape Fill**, **Cycle Shape Line Width** and **Cycle Text Box Size** restyle it, and Delete or Backspace removes it (not the page). The sidebar lists every shape with **Change color** and **Delete** under the `Shapes` filter. Each change is one undo step in the same history as page edits and highlights.

Shapes are drawn into the page when you save (⌘S) or export a copy, so they print and open everywhere. Omni Pane also stores a small description of them in the page, so shapes and signatures stay selectable and editable after reopening. If another program changes that page's content, they remain visible but are no longer editable. **Flatten PDF Copy…** and redacted saves leave the description out.

## Signatures

Choose **Capture Signature** from the palette to open the signature panel. Draw your signature with the pointer in the box (single dots are kept — press Clear to start over), or switch to the **Type** tab, type your name, and cycle through the built-in slanted fonts (Times Italic, Helvetica Oblique, Courier Oblique). Give the signature a name (or leave the default) and choose **Save & Place**.

Saved signatures persist locally in one encrypted container under `Library/Application Support/Omni Pane/signatures/` — AES-256 with every write authenticated (encrypt-then-MAC), the master key held in the macOS Keychain (this device only, never synced). No plain-text signature data is ever written to disk, nothing leaves the machine, and a flipped byte or a foreign key fails honestly instead of decrypting garbage. The panel doubles as the manager: it lists saved signatures with **Place** (centered on the page being viewed) and **Delete** (permanent removal from the encrypted store; the key can stay for future captures).

A placed signature behaves like any other markup object: click to select, drag to move, drag a corner handle to resize, delete from the Highlights & Notes sidebar under the `Shapes` filter. Every place, move, resize and delete is one undo step in the shared history. Ink signatures bake into the page as a black vector stroke; typed signatures bake as a text object sized to the placement — both survive ⌘S and **Flatten PDF Copy…** as page content, and already-placed signatures keep saving even after their library entry is deleted.

## Edit Permissions

Choose **Edit Permissions…** from the PDF context menu, palette, or Inspector. Set an open password to require it on every reopen. Set a separate owner password to restrict printing, copying text and graphics, adding annotations, inserting or deleting pages, or filling forms. Allowing annotations also permits form filling. Readers enforce these restrictions, so use an open password for confidentiality. An owner password alone lets anyone read the document.

New settings replace the entire security configuration. Enter any passwords you want to keep again. Passwords may use any language: they are SASLprep-normalized UTF-8 of up to 127 bytes, without control characters. If you set only an open password, it also authorizes later security changes. To remove protection, enter the current owner password, leave both new fields empty, and allow every action.

**Save PDF** updates the original and reloads it, prompting for the new open password if set. **Export Copy** writes all pages to a new sibling and keeps unsaved page edits in the current tab. Both include pending page edits. Cancel discards the dialog. Rewriting a signed document can invalidate its signature.

**Protect PDF…** opens the same settings ready for new passwords and needs at least one. **Unlock PDF…** asks only for the current owner password and removes all protection with **Save PDF** or **Export Copy**. A file with an open password has to be opened first.

## Digital signatures

The Inspector's **Signatures** section lists each signature in a signed PDF: signer, signing time (the signer's own clock), integrity, and the certificate's validity dates and issuer. Integrity reads as valid, valid for its revision and followed by a later signing (only when what was appended is nothing but signature fields; otherwise it says content changed and was then signed again), modified after signing, or altered. Verification is local. Certificate trust and revocation are **not** checked, so a valid signature shows the document is unchanged, not who to believe.

**Sign PDF with Certificate…** takes a `.p12`/`.pfx` file and its passphrase, or a Keychain signing identity (RSA 2048 bits or more, P-256 or P-384). Reason and location are optional. Enter a page number for a visible box in one of four corners, or leave it blank for an invisible signature. **Sign and Save** or **Sign a Copy** (`name-signed.pdf`) appends a new revision, so earlier signatures stay intact. Save or revert edits and remove password protection first. Editing and saving a signed PDF afterwards rewrites it and breaks its signatures.

Signing is offline. Only if you type a timestamp authority address is a hash of the signature sent there (RFC 3161) for that one signature; the address is not remembered. Passphrases are never stored or logged. Keychain signing includes only the signing certificate, not its chain. `scripts/test-keychain-signing.sh` signs with throwaway identities in a temporary keychain under its own `HOME`, so your Keychain is not searched; it does not cover the macOS permission prompt.

## Flatten a copy

**Flatten PDF Copy…** writes `name-flattened.pdf` with annotations and form fields baked into fixed page content, using PDFium's page flatten. **Display** keeps what is shown on screen; **Print** keeps only what is marked for printing. Links, the form and pop-up note windows are removed. Unsaved edits are included, existing files are never overwritten and the original is untouched. Locked PDFs and pending redactions are refused.

## Export a copy

Choose an export in File > Export, the palette or the context menu. Enter a one-based page list such as `4, 1-3` to put page 4 first. A batch accepts up to 100 distinct pages. Reversed ranges, repeats, and invalid page numbers produce an error. The current-page and all-pages PNG shortcuts start immediately. After a full consecutive batch, the completion panel offers the next range, for example pages 101–150.

- PDF copies preserve the requested page order. Rotated copies turn the chosen pages 90° clockwise. Merge appends a second unprotected PDF to the selection, subject to the same total page limit. Forms, links, signatures, metadata, and bookmarks may be lost. Page copying does not redact sensitive content.
- On macOS, a PDF copy export offers the locally installed Quartz filters (Reduce File Size, Gray Tone, Black & White, Sepia Tone, and any user-installed filters). Pick one before exporting; the chosen filter restyles the copy as it renders, and the file name carries the filter (`report-gray-tone.pdf`). The original document is never modified, and machines without local filters hide the selector.
- PNG and JPEG produce a separate image per page at two pixels per PDF point. PNG uses the PNG encoder's fast compression (larger files than the slowest setting, the same pixels); JPEG uses quality 90. Pages raster on the PDFium worker and encode side by side on other cores. Exports reject pages exceeding 8,192 pixels on either side or 16,777,216 pixels in total.
- TXT extracts the existing text layer with form feeds between pages. Reading order depends on the document. Markdown extracts annotation comments as indented text under page headings. Neither command creates an empty file for a selection with no matching content. Both have a 16 MiB output limit.
- Review PDF OCR runs macOS Vision on this Mac, one page at a time, over as many pages as you list (all by default), with progress and Cancel. **Pages** chooses *Scanned pages only* (pages with no text, or a mostly-image page carrying up to 200 characters of header, stamp or Bates text), *Mixed text + image pages* (also pages with a sizeable image) or *Re-OCR all pages*. **Language** is Auto-Detect or an ordered list taken from what this Mac's Vision supports; a language it lacks is refused, never replaced with English. The review shows pages recognized and skipped, mean confidence and detected languages, previewing the first 25 pages. Save TXT, Save Markdown, Searchable PDF or Apply to Document (undoable; ⌘S writes it), or pick **Then:** up front to save as soon as recognition finishes. Searchable copies keep every listed page (skipped ones unchanged) and carry invisible Unicode text (an embedded subset of Arial or Arial Unicode) placed by word where Vision reports word boxes, on pages turned by any `/Rotate`; a character neither font can draw is reported instead of dropped. Words over text the page already has are not added twice, except with Re-OCR, which lays all recognized text over the page and keeps the old text too. Protected PDFs are refused. Check the result against the scan before relying on it.

Each completed file appears beside the original, with a numbered suffix if needed. Cancel stops between pages or before publication. A failed or cancelled image batch keeps completed images and reports how many were saved. The source stays unchanged.

## Implementation notes

The PDFium worker owns document handles. The app reaches it only through the typed client in `pdf/client.rs`, which owns every reply channel. The document session (`pdf/session.rs`) holds the open document, its page list and history, and lets one edit run at a time; the viewer keeps scroll, zoom, caches, selections and panels, and `pdf/form_state.rs` keeps form filling. If the engine stops, each request fails with the same message, the tab stays open, and reloading starts a new engine. For permission writes (#440), `omni_core::pdf_permissions` validates the plan and uses `lopdf` for standard PDF 2.0 AES-256 encryption with a fresh file key. Protected sources require owner authentication against the original file. The worker reopens the output in PDFium and checks its page count before replacing the file or publishing a copy. Passwords stay in memory for the operation and never enter session state.

Page saves, permission changes and in-place signing replace the file through the shared save flow (#690), like every other editor: an outside change before or during the write is refused, a link is never replaced, file permissions are kept, and only one write runs at a time. A failure leaves the file and the unsaved edits, redaction marks and undo history as they were. The result is reported even if the tab refreshes meanwhile. If the tab moved to another file, the new document's edits stay unsaved. Protected and signed copies hold back other saves until they finish but never change the original or its unsaved state.

The viewer maps visible rows to physical page indices and requests only visible thumbnails, with a separate 8 MiB bitmap cache. Page metadata loads alongside the selection layout. Review data and navigation panels are transient.

`omni_core::pdf_export` validates and expands ranges and publishes completed files through a no-replace hard link from a synced temporary sibling. Filesystems that disallow hard links refuse the export. The worker checks the source stamp captured on open before and during export. The fingerprint covers the file ends, so a change confined to the middle with preserved size and modification time can go undetected. PDF assembly and rotation operate on a fresh PDFium document. The original is never opened for writing.

Quartz filters (#441) are one GPUI-free seam in `omni_core::quartz_filters`: `available_filters` scans the system (`/System/Library/Filters`) and per-user (`~/Library/Filters`) `.qfilter` domains and resolves display names through the QuartzFilters C API (`QuartzFilterCreateWithURL`/`QuartzFilterGetName`, linked via the umbrella Quartz framework), and `apply_filter_to_file` re-renders selected pages through `QuartzFilterApplyToContext` into a caller-supplied file, honoring a cancellation check between pages. The registry parity test compares the scan against what `QuartzFilterManager.filtersInDomains:` enumerates. `omni-pane::pdf::export::Export::quartz_copy` runs it on the PDFium worker through the same `publish_copy` path as every other export, so a cancelled or failed run never publishes; off macOS the registry is empty and the selector stays hidden.
