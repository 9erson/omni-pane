<img src="assets/icon.svg" width="64" height="64" alt="Omni Pane icon">

# Omni Pane

A macOS-first workspace written in Rust, built with [GPUI](https://github.com/zed-industries/zed). Start typing in a numbered scratch editor, then bring files, a shell, a web page, a PDF, a spreadsheet, an EPUB, a Word/ODT document, audio or video alongside your work — in the same window, split any way you like.

Press <kbd>⌘K</kbd> to find any command, or <kbd>⌘/</kbd> for the live Keyboard Shortcuts cheatsheet.

> [!NOTE]
> Development is in progress. The [product brief](docs/product.md) describes the intended experience, and the [roadmap](docs/roadmap.md) tracks acceptance checks — unchecked behavior there is unverified.

## Features

- **Splits, tabs and Zen Mode** — split any pane horizontally or vertically, drag dividers, move tabs between panes, reopen closed tabs (including discarded drafts), and toggle Zen Mode to focus on the active pane. Tab strips support middle-click to close, double-click to promote previews, and Sublime-style hover close buttons. Each window owns its layout and compact single-line pane footers show context-aware details.
- **File explorer and inspector** — browse multiple roots and favorites synchronized in real time across windows, with native macOS icons, git status dots, direct item-count badges, a unified in-place breadcrumb/path bar, multi-selection and marquee drag, inline rename (<kbd>↩</kbd> pre-selects the filename stem), undoable Trash, a shared Show Hidden Files toggle and a canonical native context menu (<kbd>Open With…</kbd>, <kbd>Show in Finder</kbd>, <kbd>Copy Path</kbd>, <kbd>Copy Name</kbd>, <kbd>Get Info</kbd>). The collapsible Inspector follows the selection with Preview, contextual Transforms and two-column Metadata sections.
- **Shared editing and developer tools** — edits and undo history follow a document across splits; clean files reload on disk change and conflicts are never silently overwritten. Includes:
  - **Markdown** — Preview, Edit and Split views synced to the same buffer, with YAML front matter hiding, task lists, pipe tables, Outline & tasks drawer and safe local image rendering.
  - **JSON** — Format, Minify and Validate commands, plus a linked JSON Tree (and tabular Records view for uniform arrays) with RFC 6901 pointers.
  - **Python** — heuristic auto-indent, local identifier completions and a **Run Python Script** command that launches a fresh terminal tab using the nearest `.venv`/`venv` (or `python3`).
  - **Text transforms and search** — line sorting/deduplication/trimming, Base64, URL encoding/decoding, timestamp conversion, and background Find & Replace Across Roots (<kbd>⇧⌘F</kbd>).
- **Media, document and data viewers** — local, read-only by default, with trackpad pinch-to-zoom and smart magnify on macOS:
  - **Images & SVG** — zoom/pan viewer with animated GIF/WebP/APNG/HEIF with a frame strip and frame export, EXIF orientation, in-process ImageIO decoding for HEIC/HEIF/AVIF, Camera RAW, JPEG XL, JPEG 2000, EXR/HDR and legacy/design formats (unsupported formats render an honest error card), safe static SVG rasterization with a live **Toggle SVG Source** split, and offline convert/resize/compress transforms.
  - **PDF** — Continuous, Single Page, Two Pages and Contact Sheet layouts, dark appearance inversion, logical page labels, personal bookmarks, clickable hyperlinks with jump history, text search/selection, metrics inspector, and no-clobber exports (PDF copy with macOS Quartz Filters, PNG/JPEG, TXT, Markdown and local Vision OCR).
  - **Word, ODT & EPUB** — reflowed DOCX and ODT Preview/Edit with save-honesty guards (plus DOCX review/export tools); dedicated EPUB reader with chapter picker, selectable text, focused reading mode, per-book font/appearance/position persistence, and PDF/Text/Markdown exports.
  - **Spreadsheets & delimited data** — virtualized grid for XLSX/XLSM/XLS, CSV and TSV with sheet tabs, range selection and TSV copy.
  - **Audio** — shared Play/Edit waveform and spectrogram canvas with A/B looping, markers, registered editing commands (Cut, Copy, Paste, Trim, Normalize, Fade, Undo/Redo), native WAV saves, and optional local FFmpeg/ffprobe support for compressed formats and exports.
  - **Video** — native macOS AVKit playback for MP4, MOV and M4V (automatically pausing when hidden or deactivated), with bounded container metadata and honest unsupported-container cards for MKV and WebM.
  - **Paged viewer** — 64 KiB text/hex viewing for large or binary files, archive browsing/extraction (ZIP, TAR, gzip, 7z, RAR), read-only SQLite table browsing and export, property lists (`.plist`/`.pset`), OFD packages and subtitles (`.srt`/`.vtt`).
- **Terminal and browser** — a real PTY shell whose working directory follows your context, and an isolated web view that cannot reach app commands, the filesystem or the shell (with a one-shot Google search fallback on failed address-bar loads).
- **Command palette and menus** — fuzzy search commands from <kbd>⌘K</kbd> with recency ranking, `@` for tabs, `/` for workspace files and `:` for line numbers. Shortcuts, palette actions, viewer context menus and the native macOS menu bar stay driven by the same command registry, with editable shortcuts in Settings.
- **Local everything** — settings in TOML, sessions in SQLite, draft recovery, per-book EPUB preferences/position sidecars and local crash logs in JSONL. No telemetry. After a crash the app can prefill a redacted GitHub issue, which reaches GitHub only if you press Open GitHub Draft. Check for Updates is the app's own first network request: it asks GitHub for the latest release, once a day unless you switch that off in Settings, sending only the app version and platform; web pages you open make their own requests as before. Cloud sync, LSP and third-party plugin/converter frameworks remain out of scope.

## Keyboard shortcuts

| Shortcut | Action |
| --- | --- |
| <kbd>⌘K</kbd> | Search commands, or prefix a query with `@` for tabs, `/` for workspace files or `:` for a line number |
| <kbd>⌘/</kbd> | Open the searchable Keyboard Shortcuts cheatsheet |
| <kbd>⌘P</kbd> | Find a workspace file (recent opens listed first) |
| <kbd>⇧⌘F</kbd> | Find & replace across all explorer roots |
| <kbd>⇧⌥⌘→</kbd> / <kbd>⇧⌥⌘↓</kbd> / <kbd>⇧⌥⌘←</kbd> / <kbd>⇧⌥⌘↑</kbd> | Split right / down / left / up |
| <kbd>⌥⌘←→↑↓</kbd> | Focus the pane left / right / above / below |
| <kbd>⌃⌥→</kbd> / <kbd>⌃⌥←</kbd> | Focus next / previous pane |
| <kbd>⌃1</kbd>–<kbd>⌃8</kbd> / <kbd>⌃9</kbd> | Focus the tab at that strip position / the last tab |
| <kbd>⇧⌘T</kbd> | Reopen the most recently closed tab |
| <kbd>⌥⌘Z</kbd> | Toggle Zen focus mode |
| <kbd>⌘B</kbd> / <kbd>⌥⌘B</kbd> | Toggle explorer / inspector |
| <kbd>⌘.</kbd> | Toggle hidden files across all explorer surfaces |
| <kbd>⌘L</kbd> | Focus and edit the explorer or directory-tab path bar |
| <kbd>⌥⌘R</kbd> | Show the active item in Finder |
| <kbd>⌥⌘C</kbd> / <kbd>⇧⌥⌘C</kbd> | Copy path / Copy POSIX-quoted path |
| <kbd>⌘J</kbd> / <kbd>⇧⌘B</kbd> | Open a terminal / browser |
| <kbd>⌘T</kbd> / <kbd>⌘W</kbd> | Create / close a tab |
| <kbd>⇧⌘W</kbd> / <kbd>⌘M</kbd> / <kbd>⌘H</kbd> | Close the window / minimize it / hide the app |
| <kbd>⌘N</kbd> | Open a window |
| <kbd>⌘O</kbd> / <kbd>⌘S</kbd> / <kbd>⇧⌘S</kbd> | Open / save / save as |
| <kbd>⌘,</kbd> | Change editor settings |

> [!TIP]
> Viewer-specific bindings (such as PDF reading layouts <kbd>⌥⌘1</kbd>–<kbd>4</kbd>, PDF dark appearance <kbd>⌥⌘D</kbd>, audio transport/editing keys, and image/PDF zoom) are listed in <kbd>⌘/</kbd> and in the topic docs below.

## Getting started

[Platform support](docs/platforms.md) lists which targets build and why others do not.

Requires macOS with Xcode, a Rust toolchain supporting edition 2024, and Cargo. [Linux](#linux-package) needs other packages.

```sh
cargo test --workspace --locked
cargo run -p omni-pane
```

Quit with <kbd>⌘Q</kbd> to restore the workspace on relaunch; closing a clean window removes it from restoration. Local settings, sessions and draft recovery live in `~/Library/Application Support/Omni Pane`, or on Linux in `$XDG_DATA_HOME/Omni Pane` (`~/.local/share/Omni Pane` without it).

### macOS app bundle

For a Finder bundle, install librsvg for `rsvg-convert` and CMake to build the Verovio score engraver; the script also uses the macOS tools `iconutil`, `plutil` and `codesign`.

The first debug or release build fetches PDFium and compiles the pinned Verovio source, which takes several minutes; later builds reuse `target/pdfium` and `target/verovio`. Run `scripts/fetch-verovio.sh` alone to let the score engine tests run instead of skipping.

```sh
scripts/package-macos.sh check   # validates the plist and round-trips the icon, no compile
scripts/package-macos.sh debug   # or: release (the default) for an optimized build
open "target/Omni Pane.app"
```

Both profiles replace the same locally ad hoc signed bundle. It registers Omni Pane as an alternate Finder handler for folders, any file and each family of types it opens, so it appears under **Open With** without taking over a default. Windows and Linux register nothing by themselves. Distribution signing and notarization are out of scope for this script.

### Linux package

> [!NOTE]
> Releases carry this package, though none has been tagged yet. It has run only in CI and containers with software rendering, on no real machine; see [platform support](docs/platforms.md). It lacks what only macOS can do, such as web pages, printing, video playback and score engraving ([the list](docs/product.md#linux-and-windows)).

On Ubuntu 24.04 (x86_64), with a Rust toolchain:

```sh
sudo apt-get install build-essential pkg-config curl python3 librsvg2-bin \
    libasound2-dev libfontconfig-dev libxcb1-dev libxkbcommon-dev libxkbcommon-x11-dev
scripts/package-linux.sh dist
scripts/smoke-linux.sh dist/OmniPane-*-linux-x86_64.tar.gz   # needs xvfb and mesa-vulkan-drivers
```

The script writes `OmniPane-X.Y.Z-linux-x86_64.tar.gz` and its `.sha256`: the app, the PDF library, icons, a desktop entry, licenses and a `README.txt` with the packages it needs. The second one unpacks it and checks that it starts.

### Windows package

> [!WARNING]
> Releases carry this package, though none has been tagged yet. Only CI's launch check has started it on Windows, and nobody has used it there; see [platform support](docs/platforms.md). It lacks what Linux lacks, Move to Trash, Run Python Script and the optional tools too.

In Git Bash on Windows (x86_64), with Python 3, the Visual Studio C++ build tools and a Rust toolchain for `x86_64-pc-windows-msvc`:

```sh
scripts/package-windows.sh dist
scripts/smoke-windows.sh dist/OmniPane-*-windows-x86_64.zip
```

The first script writes `OmniPane-X.Y.Z-windows-x86_64.zip` and its `.sha256`: the app, the PDF library, its icon and the license notices, without an installer or a signature. The second one unpacks it and checks that it starts.

`OMNI_PANE_SMOKE=1` turns a start into that check on any platform: the app uses a temporary data folder, opens and draws one window, loads the PDF library beside it, and exits with 0, or with 1 and the reason.

> [!TIP]
> See [architecture](docs/architecture.md) for ownership boundaries between the two crates.

## Releasing

Releases are built by `.github/workflows/release.yml`. Tagging is a human step.

1. Set the version in `Cargo.toml` (`[workspace.package]`) and both values in `packaging/Info.plist` (`CFBundleShortVersionString`, `CFBundleVersion`), and merge that.
2. Tag that commit `vX.Y.Z` and push the tag.

The run stops before building if the tag and the three values disagree. It publishes these, each with a `.sha256`, and release notes listing every target in `scripts/release-targets.tsv` as available, blocked or failed:

| Asset | Made by | Without it |
| --- | --- | --- |
| `OmniPane-X.Y.Z-macos-arm64.zip` | `scripts/release-macos-arm64.sh` | there is no release |
| `OmniPane-X.Y.Z-linux-x86_64.tar.gz` | `scripts/package-linux.sh` | the rest is published and the run ends red |
| `OmniPane-X.Y.Z-windows-x86_64.zip` | `scripts/package-windows.sh` | the rest is published and the run ends red |

The Linux and Windows packages must also pass their launch check. Re-running a failed job does not add its build to a release already published: publishing refuses an existing release.

The targets follow [platform support](docs/platforms.md). To block one, remove its entry from the workflow's matrix and mark its row `blocked` with a reason, which the notes then show.

A pull request that touches the release workflow, scripts or Linux and Windows packaging files, or a manual run, is a dry run: it uploads the archives and notes as workflow artifacts and publishes nothing.

### Disk space

Every worktree keeps its own `target/`, several gigabytes each. `scripts/clean-stale-targets.sh` lists the ones idle for two days (`--days N`) and deletes them with `--apply`. It leaves the main checkout and the current worktree alone.

## Documentation

- [Product brief](docs/product.md) — intended UX and behavior
- [Platform support](docs/platforms.md) — supported, blocked and undeclared targets
- [Architecture](docs/architecture.md) — module boundaries, invariants and design seams
- [Roadmap](docs/roadmap.md) — acceptance checks and known limits
- [Audio](docs/audio.md) — listening, editing, export and FFmpeg support
- [PDF](docs/pdf.md) — reading layouts, bookmarks, metrics, OCR and Quartz Filters
- [Word & ODT](docs/word.md) — DOCX and OpenDocument reading, editing and exports
- [Paged viewer](docs/paged-viewer.md) — bytes/hex, archives, SQLite, EPUB, video, bundles and subtitles

## Project structure

The workspace stays small — two crates:

- [`crates/omni-core`](crates/omni-core) — pure Rust models and transitions for layout, tabs, document identity, viewer state, editors, exporters and sessions. No native handles or UI types.
- [`crates/omni-pane`](crates/omni-pane) — the GPUI application: rendering, input, native dialogs and menus, file access, viewers, terminal, browser and persistence.
