# Changelog

User-visible changes to Omni Pane, newest first. Headings are times a change reached the main branch (UTC), not version numbers.

## Unreleased

### Added

- Releases include Linux (x86_64) and Windows (x86_64) downloads with checksums beside the macOS one. Both have only passed an automated launch check and have not been tried on real hardware (#828)

## 2026-12-27T13:06:47Z

### Added

- Omni Pane can be built and packaged for Linux (x86_64) with `scripts/package-linux.sh`, with Ctrl shortcuts, the system's title bar, trash and terminal. There is no download yet: it has not been tried on a real machine. It has no web pages, HTML preview, printing, sharing, speech, video playback, score engraving, image text recognition, camera or scanner import, or HEIC and Camera RAW images (#827)
- Omni Pane can be built and packaged for Windows (x86_64) with `scripts/package-windows.sh`. There is no download, and only an automated check has started it. It lacks what Linux lacks, and Move to Trash, Run Python Script and conversions with optional tools (#827)

### Fixed

- Change Color works on markup whose page has been shown, keeps the note colour you chose in the notes list, and refuses an annotation another program drew instead of risking a crash (#827)

## 2026-12-27T06:10:15Z

### Added

- Help > Check for Updates… and a Settings "Updates" section say whether a newer release exists, show its notes and open the download with install steps; Omni Pane also checks once a day and announces a new version once, which "Check for updates automatically" switches off (#826)
- After a crash, including a segfault or abort, the next launch shows a redacted report you can dismiss, copy or open as a GitHub issue draft, and Help > Report Last Crash… shows it again; nothing is sent unless you press a button (#826)

## 2026-12-27T05:26:52Z

### Changed

- The window reads as two levels, content and one quiet chrome around it, with thin dividers, a bar on the focused pane's active tab and matching hover and selected states. Catppuccin Mocha and Tokyo Night borders are easier to see. (#825)
- Inactive tabs recede so the active one stands out, and the tab strip's controls are icons. (#825)
- Toolbar controls hover, focus and show switched-on the same way; switched-on tools no longer use a highlight colour. (#825)
- The find bar and the large-file controls sit with the rest of the chrome, and selected text is easier to see in Atom One Light and Catppuccin Mocha. (#825)
- Viewer bars, sheet tabs, readers and page rails share the chrome surface, and the chosen sheet, page or frame is shown the same way everywhere. (#825)
- The sidebar is easier to scan: heading-like section headers, medium workspace roots, a semibold selected row and a mark on the row for the item open in the active pane. (#825)

### Fixed

- A pinned tab now shows its pin, which was never drawn. (#825)

## 2026-12-27T03:56:47Z

### Added

- Version tags publish a GitHub Release with a downloadable, unsigned macOS build and its checksum (#824)
- Finder offers Omni Pane under Open With for the file types it opens, without taking over any default (#824)

### Changed

- A new app icon showing split panes replaces the "OP" placeholder (#824)

## 2026-12-26T21:21:23Z

### Changed

- Dialogs, Settings, loading, error and empty states, and image and PDF panels share one look; Settings is laid out as grouped rows with real controls, and its shortcut list names commands as ⌘K does. (#787)

## 2026-12-26T19:22:21Z

### Fixed

- After deleting a file, the Explorer selects the neighboring row. (#786)

## 2026-12-26T18:34:15Z

### Added

- A per-tab word wrap toggle in the toolbar of text, scratch, SVG source and 3D source editors. (#785)

### Removed

- The global Wrap setting and its Settings row; tabs now wrap by default, including for people who had Wrap off. (#785)

## 2026-12-26T12:45:40Z

### Fixed

- Images keep valid PNG data after a color profile or DPI change. (#780)
- A malformed XLSX column range no longer crashes the app. (#780)
- The PDF page-number Margin unit control is no longer hidden. (#780)

### Security

- Saving a signature now fails if its folder cannot be restricted to you. (#780)

## 2026-12-26

### Changed

- Large spreadsheets, audio, folders, 3D files, drawings, documents and exports show progress or a preview sooner.
- Many conversions, exports, searches and metrics on large files are much faster.

### Fixed

- Quitting, closing and reopening drafts ask before unsaved work is lost or a changed file is overwritten.
- Fixed crashes when closing a window, using Open With > Other and playing MIDI.
- Fixed problems with saving, file naming, search, menus, tab strips, stale git badges and image, PDF, document, audio and browser handling.

## 2026-12-25T18:46:46Z

### Added

- A grouped toolbar for every file type, with a » menu for tools that don't fit, a Convert menu, and an option to hide it. (#731)

### Changed

- Image, PDF, audio, video, spreadsheet and document tools moved from sidebars and the Inspector to the toolbar; the Inspector now only shows information. (#731)

## 2026-12-25T17:02:43Z

### Fixed

- Cancelled or failed conversions no longer leave partial output. (#730)
- Viewer right-click menus offer the same commands as ⌘K. (#730)
- A failed PDF page edit no longer leaves stray overlay changes, and a slow reload no longer clears the save status. (#730)

## 2026-12-25T14:56:04Z

### Added

- VoiceOver support across tabs, panes, the Explorer, the Inspector, editors, viewers and dialogs. (#689)

### Fixed

- ⌘L in a browser tab no longer crashes the app. (#689)

## 2026-12-25T10:22:21Z

### Security

- PDF signing refuses Keychain RSA identities smaller than 2048 bits. (#673)

## 2026-12-25T09:26:44Z

### Added

- PDF tools: page editing, cropping, markup, forms, signatures, permanent redaction, OCR, compare, split, merge, compress, repair, watermarks, page numbering and pipelines. (#573)
- Image tools: editing with crop, resize and color adjustment, markup, background removal, Live Text, color profiles, slideshow and loupe. (#573)
- Capture from the screen, camera, scanner, iPhone or iPad, and new tabs from clipboard images and PDFs. (#573)
- Conversion of images, vector files, audio, video, documents, spreadsheets and e-books, with presets, batches, multi-step pipelines and the `omni-convert` command line. (#573)
- Archive creation, extraction and conversion, including password-protected archives. (#573)
- Viewers for MusicXML scores, 3D models, DXF drawings, fonts, presentations and comics, and an editable RTF viewer. (#573)
- Sidebar Locations and Mounted Volumes sections, and a File > Export menu. (#573)

### Changed

- Favorites now starts empty. (#573)

## 2026-12-24T07:00:44Z

### Added

- Inspector outline, pinning, folder statistics, git branch and status, preview cards and click-to-copy details. (#570)

## 2026-12-24T06:38:02Z

### Added

- Formatting, find and replace, outline, paragraph and table cell editing for Word and ODT documents, and a read-only RTF viewer. (#569)

### Security

- Saving a Word or ODT document checks the whole file first, so a change made elsewhere is not overwritten. (#569)

## 2026-12-24T06:35:44Z

### Added

- Rendered preview and split view for HTML files, with formatting, a heading outline and Open in Default Browser. (#567)

## 2026-12-24T06:33:24Z

### Added

- Opening of LPDF bundles and fuller OFD page listing, with a notice for AI files. (#568)

## 2026-12-24T06:04:12Z

### Added

- Image viewer folder navigation, slideshow, crop, rotate and flip, resize and export dialogs, Copy as PNG, animation controls and full metadata. (#566)

## 2026-12-24T05:40:15Z

### Added

- Find and replace in the editor, editor font size zoom, bracket pairing, Open Recent, Duplicate Tab, directory column sorting and live shortcut changes. (#565)

### Changed

- Editors restore their cursor and scroll position. (#565)

## 2026-12-24T05:05:34Z

### Added

- ⌘K commands for Explorer file actions, directory navigation, closing other tabs, video playback, editor undo and redo, and word wrap. (#563)

## 2026-12-24T04:48:26Z

### Added

- EPUB files open in their own viewer, with copy, export, reader preference and focused reading commands. (#561)

## 2026-12-24T04:46:01Z

### Added

- Spreadsheet sorting, column filters, column resizing, inserting and deleting rows and columns, find, go-to-cell and a pinned first column. (#560)

## 2026-12-24T04:43:44Z

### Fixed

- Spreadsheet and audio saves no longer fail after the first save or overwrite changes made outside the app. (#562)
- Audio playback no longer replaces unsaved edits with the file on disk. (#562)

## 2026-12-24T03:28:04Z

### Added

- A picker for the sizes inside ICNS and ICO files, HEIC and AVIF auxiliary layers, and PDF page management from the thumbnail rail. (#493)

## 2026-12-24T01:40:26Z

### Added

- Native video playback, and 7z, RAR and whole-archive extraction. (#465)
- Viewing of RAW, HDR, modern and design image formats. (#465)
- ODT documents, EPUB focused reading with saved preferences and position, and EPUB text and Markdown export. (#465)
- PDF reading modes, bookmarks, hyperlinks and Quartz filters on export. (#465)

## 2026-12-23T13:01:53Z

### Added

- A dedicated EPUB reader with chapter navigation and whole-book PDF export. (#385)

## 2026-12-23T12:06:14Z

### Added

- An audio editor with a shared play and edit timeline and saving in more formats. (#376)
- A safe viewer for static SVG files with a live source split. (#376)

### Changed

- Enter renames the selected Explorer file; F2 no longer does. (#376)

## 2026-12-23T04:03:26Z

### Changed

- Markdown preview renders GitHub-flavored Markdown more faithfully, with better typography and an outline in the toolbar. (#364)

## 2026-12-23T03:36:55Z

### Added

- A saved Show Hidden Files setting shared by the Explorer and directory tabs. (#359)

### Changed

- Selected Explorer rows are easier to see in light and dark mode. (#359)

## 2026-12-23

### Changed

- The Explorer selects the next item after Trash, and preview tabs are italic.

## 2026-12-22

### Added

- Text, hex, archive, SQLite, property list, subtitle, video container and EPUB outline browsing.
- HEIC and AVIF images, image transforms, local OCR and range export for PDFs, audio analysis and more export options.
- Source outlines and more details in the Inspector, and JSON validation against a local schema.

### Changed

- Opening the command palette, listing large folders, resizing images and word completion are much faster.

### Fixed

- Unsaved drafts and previews are protected when closing, and external file changes are detected.
- Fixed blank PDF pages and JSON trees, Markdown list text, Trash undo, cross-folder search and a terminal crash.
- Spreadsheet saves that would lose data are refused.

### Security

- Exports and saves no longer overwrite existing files by racing each other.
- Markdown images load only from local files.

## 2026-12-21T17:55:10Z

### Added

- Favorites, a path bar, multi-selection, drag to move or duplicate, undoable Trash, Open With and Show in Finder in the Explorer. (#351)
- A macOS Help menu, a keyboard shortcuts list, PDF text selection and copy, running Python scripts, and image and PDF transforms. (#351)

### Changed

- Explorer rows show system icons and item counts, and folders open reliably on double-click. (#351)

## 2026-12-20T16:01:31Z

### Added

- Delete File, inline rename from the tab and Inspector, pinch and double-tap zoom, and Kind and folder size columns in directory tabs. (#206)

### Changed

- Opening a viewer keeps the keyboard in the Explorer. (#206)

### Fixed

- Image panning stops at the image edges. (#206)

## 2026-12-20T11:25:43Z

### Added

- Zoom for spreadsheets and Word documents, redo in audio and spreadsheet editing, and naming new folders in the Explorer tree. (#171)

### Changed

- A single click selects a folder and a double-click opens it; undo history is no longer capped. (#171)

## 2026-12-20T09:18:47Z

### Added

- Editing of audio files with a waveform. (#159)

## 2026-12-20T09:16:23Z

### Added

- Editing of Word documents. (#158)

## 2026-12-20T09:14:36Z

### Added

- Editing of spreadsheets. (#157)

## 2026-12-20T09:11:19Z

### Added

- A thumbnail preview in the right sidebar. (#156)

## 2026-12-20T09:09:09Z

### Added

- A footer with file type details in each tab. (#155)

## 2026-12-20T09:07:00Z

### Added

- A local log file with a log level setting. (#154)

## 2026-12-20T09:04:25Z

### Fixed

- Media viewers no longer refresh repeatedly, and JPG files display. (#153)

## 2026-12-20T06:52:23Z

### Added

- Find and replace across folders, Markdown preview, CSV and TSV viewing, git status badges, pane focus and layout commands, reopening closed tabs, Zen Mode and text transforms. (#112)

### Changed

- ⌘K ranks recent commands first and shows the ones that fit the active tab. (#112)

## 2026-12-20

### Fixed

- Unsaved changes and changes on disk are handled the same way in every editable viewer.

## 2026-12-19T14:29:55Z

### Added

- JSON format, minify, validate and tree view, and buttons to toggle the sidebars. (#14)

## 2026-12-19T13:27:25Z

### Added

- Word completion and auto-indent in Python files. (#8)

## 2026-12-19

### Added

- A workspace with scratch documents, splits and tabs, a file explorer, terminal, browser and command palette.
- Image, PDF, spreadsheet, audio and Word viewers.
- Appearance and theme settings, and better tab dragging and navigation.
