# Architecture

The Cargo workspace contains two crates. The responsibilities below guide implementation. See the [acceptance checks](roadmap.md) for verification status.

- `omni-core` owns pure Rust models and transitions for layout, tabs, document identity and session state. Keep native handles and UI types out of the models.
- `omni-pane` integrates GPUI 0.2.2, GPUI Component 0.5.1 and Lucide assets with macOS. It owns rendering, input, native dialogs, file access and persistence.

Represent each window as a tree of splits with tab groups at the leaves. Keep focus and sidebars at window scope. Resolve a command against the active window, pane and selection regardless of how it was invoked.

Share a UTF-8 buffer and undo history across views of the same document. Keep selection and scroll position per view. Check the disk revision before replacing a file. Keep recovery data separate from explicit saves. Treat binary data as read-only. Classify supported images, PDFs, spreadsheets and audio files and persist viewer zoom, pan, page, sheet and audio playback state in `omni-core::viewer`; render images in `omni-pane::viewer` with EXIF orientation, per-tab bounded caching and downscaled previews for oversized bitmaps, render PDFs in `omni-pane::pdf` via runtime-loaded PDFium with continuous scroll, a bounded page-bitmap LRU cache and text-layer search, render spreadsheets in `omni-pane::xlsx` via calamine on a background executor with sheet tabs, a virtualized used-range grid and TSV copy of the selection, and play audio in `omni-pane::audio` via rodio on a shared lazily opened output stream with per-tab `Player`s that never auto-play (session restore resumes paused at the saved position), a symphonia streaming waveform decode capped at fixed peak buckets, and a transport pill that stays visible while playing and fades when paused.

Connect a real PTY to alacritty_terminal with a working directory derived from the current context. Keep Wry web content isolated from application commands, filesystem access and the shell. Close native resources when their tabs close.

Use TOML for editable local preferences (`Settings` in `omni-core`) and SQLite for local sessions. `Settings` stores `appearance` (`System`, `Light`, `Dark`) alongside separate `light_theme` and `dark_theme` selections so both are remembered when switching modes; `System` follows macOS appearance and `omni-pane` applies preference changes live across open windows (showing both theme rows in `System` and only the matching preview row in `Light` or `Dark` in `⌘,`). Persist reconstructible state such as paths, layout and drafts. Recreate native resources on restore without replaying shell commands. Avoid speculative plugin hosts.
