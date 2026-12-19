# Product intent

Omni Pane should let someone start typing immediately, then bring files, a shell or a reference page alongside their work. macOS comes first. Follow the system appearance, use 13 px interface text and Lucide icons, and leave out permanent toolbars and status bars.

A fresh window opens a numbered scratch editor with both sidebars collapsed. Returning users resume their session. Each window owns its layout. Split any pane horizontally or vertically, drag dividers and move tabs between panes. A preview can be replaced until pinned, edited or dragged.

The explorer and metadata inspector each serve the whole window. Browse multiple roots and favorites with native file icons. In the tree, single-click opens a folder in the active pane's directory tab (replacing only an empty scratch editor) and the disclosure arrow expands it; single-click previews a file and double-click keeps it. Directory tabs list one folder Finder-style with context commands for file operations. Images open in a read-only zoom and pan viewer. PDFs open in a scrollable, searchable viewer. Spreadsheets open in a read-only viewer with sheet tabs, a virtualized grid and selection copied as TSV. Audio files open in a read-only player with a transport pill, a waveform seek bar, playback speed and a per-tab playing indicator. The inspector follows the current selection.

Use ⌘K to search commands by fuzzy match. Keep common actions available from the keyboard and show context commands where they apply. Editing a file in two panes should feel like editing one document. Saving is explicit. Recovery protects drafts without silently overwriting files.

Settings and sessions stay local. Open Settings with `⌘,` to configure local preferences, including appearance (`System` following macOS, `Light`, or `Dark`) and light/dark theme presets. In `System`, Settings shows both light and dark theme rows; in `Light` or `Dark`, it shows only the matching preview row while remembering both selections. Appearance and theme changes apply live across open windows. No telemetry. Network access for a requested web page belongs to that page. Cloud sync, LSP, converters and plugins are deferred.
