# Acceptance checks

Unchecked items are targets awaiting evidence. Record the build, macOS version and test result when checking them off.

## Verified on macOS 27.2.1, Apple Silicon, 2026-12-19

- [x] Both 0.1.0 debug and release bundles built, passed local ad hoc signature verification and opened on this Mac.
- [x] In the debug app, typing into one split updated the other view. The explorer, inspector, shell prompt and blank browser address field opened from keyboard shortcuts.
- [x] In the release app, an edit to a temporary UTF-8 file reached disk after ⌘S. Typing `spr` in ⌘K and pressing Return opened a second view of that file.
- [x] An unsaved scratch document and its stacked split layout returned after ⌘Q and relaunch.
- [x] After correcting drag origin tracking, dragging the divider from x=522 to x=650 moved it to x=650 in the debug build.
- [x] Opening a temporary directory in the release build showed its tree and directory tab. ⌘P found and opened a text file. An `@` query matched its tab.
- [x] All 14 workspace tests passed, including page boundaries, malformed input, stale reload protection, download names, nested geometry, recovery after database corruption and a live PTY test.
- [x] A separate debug session showed tab icons and synchronized typing in two panes. Undo from the opposite pane changed both views.
- [ ] A local server received the test attachment request. Desktop automation disconnected before the native save dialog and final file could be checked.

## Known limits

The editor accepts regular UTF-8 files up to 16 MiB. Larger files use read-only 64 KiB pages loaded on demand. Split views share bounded undo and redo history. File search is bounded. File-backed editors check for changes about once per second. Settings shortcut changes apply on restart. Downloads require a new destination and report status without a percentage indicator.

## Workspace

- [ ] Start with clean state. Confirm a numbered scratch editor accepts typing, sidebars are collapsed, appearance follows macOS, text is 13 px and no permanent toolbar or status bar appears.
- [ ] Create two windows. Nest splits in both directions, drag dividers and tabs, then close a leaf. Confirm the other window stays unchanged.
- [ ] Preview two files in succession. Pin one and edit another. Verify subsequent previews preserve both.
- [ ] Fuzzy-search with ⌘K, execute by keyboard and compare the result with the same context command.
- [ ] Change a TOML preference, quit and reopen. Verify SQLite restores windows, tabs, layout and drafts. Check offline startup and absence of telemetry.

## Files and tools

- [ ] Add roots and favorites. Check native icons, directory details and inspector updates across panes. Create, rename, move, copy and trash disposable files. Verify cancellation and collision handling.
- [ ] Edit UTF-8 text in two views. Check shared changes, syntax highlighting, undo, redo, find and replace. Verify disk contents change only on explicit save.
- [ ] Modify a dirty file externally and attempt save. Verify conflict handling preserves both versions. Force quit with unsaved edits and recover them. Open binary input and confirm editing is disabled.
- [ ] Open a terminal from a folder, check the working directory, run an interactive program, resize and interrupt it. Confirm closing releases the PTY.
- [ ] Open a URL in Wry, switch tabs and resize splits. Verify page scripts cannot invoke app commands or the shell.

## Packaging and performance

- [x] Local source check passed with `scripts/package-macos.sh check` on 2026-12-19. Plist lint and ICNS round trip only.
- [ ] Build both profiles, verify signatures and launch from Finder. Use Open With on a file and a folder. Check existing defaults remain unchanged.
- [ ] On a release build record hardware, macOS, display refresh rate and sample counts. Measure cold launch to editable scratch under 500 ms, warm tab switching within one display frame and idle CPU near zero over one minute with no active workloads.
