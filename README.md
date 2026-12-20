<img src="assets/icon.svg" width="64" height="64" alt="Omni Pane icon">

# Omni Pane

A macOS-first workspace written in Rust, built with [GPUI](https://github.com/zed-industries/zed). Start typing in a numbered scratch editor, then bring files, a shell, a web page, a PDF, a spreadsheet or an audio player alongside your work — in the same window, split any way you like.

Press <kbd>⌘K</kbd> to find any command.

> [!NOTE]
> Development is in progress. The [product brief](docs/product.md) describes the intended experience, and the [roadmap](docs/roadmap.md) tracks acceptance checks — unchecked behavior there is unverified.

## Features

- **Splits and tabs** — split any pane horizontally or vertically, drag dividers, and move tabs between panes. Each window owns its layout; multiple windows stay independent.
- **File explorer and inspector** — browse multiple roots and favorites with native file icons. Single-click previews a file, double-click keeps it. The inspector follows the selection.
- **Media viewers** — read-only viewers for images (zoom, pan, animated formats), PDFs (continuous scroll, text search), spreadsheets (sheet tabs, virtualized grid, selection copied as TSV) and audio (waveform seek bar, playback speed).
- **Shared editing** — edits and undo history follow a document across splits. Clean files reload when they change on disk; conflicting changes are never silently overwritten.
- **Terminal and browser** — a real PTY shell whose working directory follows your context, and an isolated web view that cannot reach app commands, the filesystem or the shell.
- **Command palette** — fuzzy search commands from <kbd>⌘K</kbd>, with `@` for tabs, `/` for workspace files and `:` for line numbers. Shortcuts are editable in Settings.
- **Local everything** — settings in TOML, sessions in SQLite, draft recovery included. No telemetry. Cloud sync, LSP, converters and plugins are deliberately deferred.

## Keyboard shortcuts

| Shortcut | Action |
| --- | --- |
| <kbd>⌘K</kbd> | Search commands, or prefix a query with `@` for tabs, `/` for workspace files or `:` for a line number |
| <kbd>⌘P</kbd> | Find a workspace file (recent opens listed first) |
| <kbd>⇧⌘F</kbd> | Find & replace across all explorer roots |
| <kbd>⇧⌥⌘→</kbd> / <kbd>⇧⌥⌘↓</kbd> / <kbd>⇧⌥⌘←</kbd> / <kbd>⇧⌥⌘↑</kbd> | Split right / down / left / up |
| <kbd>⌥⌘←→↑↓</kbd> | Focus the pane left / right / above / below |
| <kbd>⌃⌥→</kbd> / <kbd>⌃⌥←</kbd> | Focus next / previous pane |
| <kbd>⌃1</kbd>–<kbd>⌃8</kbd> / <kbd>⌃9</kbd> | Focus the tab at that strip position / the last tab |
| <kbd>⇧⌘T</kbd> | Reopen the most recently closed tab |
| <kbd>⌥⌘Z</kbd> | Toggle Zen focus mode |
| <kbd>⌘B</kbd> / <kbd>⌥⌘B</kbd> | Toggle explorer / inspector |
| <kbd>⌘J</kbd> / <kbd>⇧⌘B</kbd> | Open a terminal / browser |
| <kbd>⌘T</kbd> / <kbd>⌘W</kbd> | Create / close a tab |
| <kbd>⌘N</kbd> | Open a window |
| <kbd>⌘O</kbd> / <kbd>⌘S</kbd> / <kbd>⇧⌘S</kbd> | Open / save / save as |
| <kbd>⌘,</kbd> | Change editor settings |

## Getting started

Requires macOS with Xcode, a Rust toolchain supporting edition 2024, and Cargo.

```sh
cargo test --workspace --locked
cargo run -p omni-pane
```

Quit with <kbd>⌘Q</kbd> to restore the workspace on relaunch; closing a clean window removes it from restoration. Local settings, sessions and draft recovery live in `~/Library/Application Support/Omni Pane`.

### macOS app bundle

For a Finder bundle, install librsvg for `rsvg-convert`; the script also uses the macOS tools `iconutil`, `plutil` and `codesign`.

```sh
scripts/package-macos.sh check   # validates the plist and round-trips the icon, no compile
scripts/package-macos.sh debug   # or: release (the default) for an optimized build
open "target/Omni Pane.app"
```

Both profiles replace the same locally ad hoc signed bundle, which declares alternate Finder handlers for files and folders. Distribution signing and notarization are out of scope for this script.

> [!TIP]
> See [architecture](docs/architecture.md) for ownership boundaries between the two crates.

## Project structure

The workspace stays small — two crates:

- [`crates/omni-core`](crates/omni-core) — pure Rust models and transitions for layout, tabs, document identity, viewer state and sessions. No native handles or UI types.
- [`crates/omni-pane`](crates/omni-pane) — the GPUI application: rendering, input, native dialogs, file access, viewers, terminal and persistence.
