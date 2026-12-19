<img src="assets/icon.svg" width="64" height="64" alt="">

# Omni Pane

Omni Pane is a macOS-first Rust workspace for editing text, browsing files, running a shell and opening URLs side by side. The intended starting point is a numbered scratch document. Press ⌘K to find a command.

Development is in progress. The [product brief](docs/product.md) describes the intended experience. The [roadmap](docs/roadmap.md) tracks acceptance checks. Unchecked behavior is unverified.

| Shortcut | Action |
| --- | --- |
| ⌘K | Search commands, or prefix a query with `@` for tabs, `/` for workspace files or `:` for a line number |
| ⌘P | Find a workspace file |
| ⌘D / ⇧⌘D | Split right / down |
| ⌘B / ⌥⌘B | Toggle explorer / inspector |
| ⌘J / ⇧⌘B | Open a terminal / browser |
| ⌘T / ⌘W | Create / close a tab |
| ⌘N | Open a window |
| ⌘O / ⌘S / ⇧⌘S | Open / save / save as |
| ⌘, | Change editor settings |

Local settings, sessions and draft recovery live in `~/Library/Application Support/Omni Pane`. Quit with ⌘Q to restore the workspace on relaunch. Closing a clean window removes it from restoration.

Use **Move Tab to Pane** in ⌘K to choose another pane. Escape returns to command search. In Settings, search for a shortcut, edit its binding and apply it. Restart Omni Pane to load new bindings.

Edits and undo history follow a document across splits. Clean files reload when they change on disk. If you have unsaved changes, choose Keep, Reload or Save As. Files larger than 16 MiB open in a read-only paged viewer. For downloads, choose an unused filename in the macOS save dialog.

## Local development

Use macOS with Xcode, a Rust toolchain supporting edition 2024 and Cargo. Run from the repository root.

```sh
cargo test --workspace --locked
cargo run -p omni-pane
```

For a Finder bundle, install librsvg for `rsvg-convert` and use the macOS tools `iconutil`, `plutil` and `codesign`.

```sh
scripts/package-macos.sh check
scripts/package-macos.sh debug
open "target/Omni Pane.app"
```

The check validates the plist and round-trips the icon without compiling. Use `release` (the default) for an optimized build. Both profiles replace the same locally ad hoc signed bundle. It declares alternate Finder handlers for files and folders. Distribution signing and notarization are outside this script.

See [architecture](docs/architecture.md) for ownership boundaries.
