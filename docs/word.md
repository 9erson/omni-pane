# Word, OpenDocument and RTF documents

DOCX, ODT and RTF files open in the same document viewer (#402): a reflowed Preview to read the body, the tab toolbar's Preview | Edit segments, and shared footer and Inspector summaries shaped like any other document tab. The Inspector lists document properties, editing mode, paragraphs, tables and known limits; the shared rows in the palette and context menu — zoom, Edit / Preview Document, Save Document — carry format-neutral labels. Document Outline lists the headings of any of these formats, indented by level; click one to jump to it. The DOCX-only verbs (comments, revisions, embedded media, draft compare, and the Word exports) stay scoped to `.docx` tabs and never appear on ODT or RTF tabs.

## DOCX specifics

Open a DOCX in Preview to read the reflowed body. The Inspector lists core Word properties, a heading summary, review counts, embedded media and known omissions. Use the Word commands in the palette or the document context menu to see comments, tracked changes, embedded media and objects, or compare the loaded text with your draft by paragraph position.

Preview includes insertions and move destinations and hides deletions and move sources. The review list shows supported changes in the main body, including deleted text. Formatting and table changes are approximate. Headers, footers, footnotes, endnotes, nested tables and some embedded content stay outside the body preview. Review lists are limited to 20,000 entries each. If the 20,000-block or 50-image preview limit truncates the body, editing and body exports are disabled. Use Word to review complex changes, pagination or PDF output.

## ODT specifics

Open an ODT in Preview to read the body mapped through the shared document-text model: headings, styled runs, nested lists, bounded tables and hyperlinks. Inline images show above the paragraph that anchors them, up to 50 per document. Text boxes, embedded objects, images inside table cells, tracked changes and any other markup outside the bounded model surface as omission notices in the notices area and the Inspector's Preview limits row — they never render as silently dropped content. The archive pager's raw `content.xml` preview is retired for `.odt` files; routing uses the `.odt` extension plus the package's zip `mimetype` member, so content wins over misnamed extensions.

## RTF specifics

RTF files open in the same Preview: headings, inline formatting, lists, web links and simple tables, with Unicode escapes and Windows, Mac and East Asian code pages decoded. RTF edits and saves like the other formats (#404). The notice area names anything not shown, such as images, footnotes, headers, comments and hidden text, and the same omissions refuse an in-place save: a document carrying features the bounded model drops is copy-only, and its save refuses with the named reason while the original stays untouched. Reading stops at 32 MiB of source, 16 MiB of text or 20,000 blocks, and says the preview is truncated.

## Edit and Save

The editor starts from the loaded body flattened to plain text; blank lines separate paragraphs. Behind it sits the styled document, so formatting never shows in the text itself. Switching to Preview shows the loaded version and keeps the draft. Save requires a successfully initialized editor and changed content.

Edit mode puts the document controls in the docked tab toolbar, mirrored in the palette and context menu: Undo (⌘Z) and Redo (⇧⌘Z), Bold (⌘B), Italic (⌘I), Underline (⌘U), Strikethrough, Find and Replace (⌘F), and the **Heading**, **List**, **Paragraph** and **Table** menus. **Heading** sets Title (DOCX and RTF only), Heading 1 to 6 or Body Text, and **List** sets Bulleted List, Numbered List or No List, showing the current formatting at the cursor alongside the inline buttons; Cycle Heading and Toggle List stay available in ⌘K. **Paragraph** holds Add ¶ and Remove ¶, and **Table** appears only when the document has a table, graying out Clear Cell with the reason while the cursor is outside a cell. Formatting, Paragraph and Table controls are hidden on copy-only documents, where the refusal notices explain why saving keeps the original untouched. **Convert** is available in both Preview and Edit, and its rows are gone from the Inspector. Table text is editable in place: each row is one line of tab-separated cells. Rows and columns are fixed, so an edit that would join, split or add cells is refused until you undo it. Text typed next to formatted text continues its formatting. Undo and Redo cover typing and formatting in one history that outlives a save.

Find and Replace (⌘F while editing) searches the whole draft, including table text, and starts from the selection. Enter and ⇧Enter, or ⌘G and ⇧⌘G, select one match after another; Aa matches case. Replace changes the selected match and moves on, Replace All changes every match as one undo step, and Escape closes the bar.

Font size, color and alignment show in Preview as authored, for all formats, and survive edits around and inside the text. Two display limits: justified text reads left-aligned, and a color that would vanish into the theme background, such as black on a dark theme, falls back to the theme color. The file keeps the authored values either way.

Your reading position comes back when you reopen a tab or restart the app. It is stored with the session as a block and an offset into it, so it holds across window sizes and zoom, and lands on the last block when the document got shorter.

DOCX and ODT save by patching the original markup. Paragraphs you did not change keep their exact bytes, and changed text keeps the fonts, spacing, links and styles it came from.

- Paragraph breaks can be added and removed anywhere outside tables.
- A DOCX saves in place when its body holds only markup this editor can keep: styled paragraphs and runs, lists, tabs, line breaks and plain tables. Heading styles and list definitions are added only when the document lacks them.
- A DOCX with images, merged or nested tables, links, tracked changes, comments, bookmarks, fields, page breaks or styles the editor cannot keep is refused, and the editor and Inspector name every one of them. Documents with headers, footers, notes or embedded media, and protected, signed, macro or change-tracking documents, are refused too. Use Save Simplified Copy or Extract Text to keep your edits; the original is never touched.
- An ODT saves by rewriting only the changed paragraphs of `content.xml`; every other package member is copied byte-for-byte. The save-honesty classifier runs first: a document whose parsed features would drop on save is refused with a clear message and the original stays untouched. Image frames no longer refuse (#545): they keep their markup and their place in the text, even when Preview cannot decode the picture. There is no way to add, move or delete an image here.
- An RTF save regenerates the body text, inline styles, web links, headings, lists and simple tables as canonical RTF. The save-honesty classifier runs first: a document whose features would drop (images, embedded objects, footnotes, unsupported fields, and the like) is copy-only and refuses with the named reason. A draft that is semantically unchanged leaves the file byte-untouched, so its header, encoding and formatting quirks survive a no-op save. The staged file is verified by reparsing it and must hold the entire draft before it takes the original's place.
- Before replacing a file, every format compares its whole content with the version you opened, once before reading it and again right before the rename. The staged data is re-read first and must hold the entire draft.

A clean reload resets the editor and its undo history. Disk changes during editing keep the draft open and block conflicting saves, and the close prompt protects unsaved content exactly as for any other document. Save checks the loaded revision before writing and again after verifying the temporary package. The shared file stamp uses metadata and a bounded content fingerprint. It cannot exclude every race with an external writer. If typing continues during a save, the newer draft stays unsaved.

## Export

DOCX exports choose a new filename with the indicated extension and leave the original and its dirty state unchanged.

- Extract Text and Save Simplified Copy write body text as TXT or a new plain DOCX. Tables become tab-separated text.
- Markdown and HTML approximate supported headings, lists, emphasis, links and tables. If there is a draft, they export the edited text without the original styling.
- Table CSV uses loaded tables, separates them with blank rows and flattens merged cells. Formula-like values receive a leading apostrophe.
- Media ZIP copies original media bytes from the package, including unused media. The archive uses numbered, sanitized filenames and a 256 MiB total limit. Embedded objects are listed separately from media and remain in the source package.

Body exports omit page layout, images, comments and revision history. Review the export prompt for the source version and known omissions before choosing a destination.
