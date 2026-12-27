# Platform support

Which targets Omni Pane builds for. **Build support is not feature parity:** a target that builds need not offer the same features.

| Target | Status |
| --- | --- |
| `aarch64-apple-darwin` (macOS, Apple silicon) | Supported, required |
| `x86_64-unknown-linux-gnu` | Unverified: builds and runs by hand, CI has not confirmed it |
| `x86_64-pc-windows-msvc` | Blocked: the app. `omni-core` unverified: only compiled for `x86_64-pc-windows-gnu` |
| Everything else, including Intel macOS | Not declared |

"Not declared" means no promise either way.

## Required: macOS

CI (`.github/workflows/ci.yml`) checks formatting, builds the locked workspace and checks the app bundle on `macos-26` for every pull request that changes more than docs or Markdown. It can also be started by hand. A pull request with a red macOS check must not be merged; branch protection does not enforce this, so it rests on this rule. CI does not run the test suite and does not run again on pushes to `main`.

## CI for Linux and Windows

`.github/workflows/ci.yml` has one job per target, named after its triple, that builds `omni-core`, and the app on Linux. **Neither job has run yet:** GitHub Actions had no budget left when they were added. Until both have passed, what is known comes from the local attempts below.

## Unverified: Linux

The app builds and runs, but only where it was tried by hand on 2026-12-27: Rust 1.100.1 in a `linux/amd64` container on an Apple silicon Mac, displayed by Ubuntu 24.04 with Xvfb, openbox and Mesa 25.2's software Vulkan driver. **No CI run and no real Linux machine has confirmed it**, so nothing is published.

Seen working there: a window with the system's title bar; creating, editing and saving a text file; the Explorer with folders, context menu, Move to Trash and undo; a terminal running bash, with Ctrl+C reaching the shell; the palette with Ctrl+K and, in a terminal, Ctrl+Shift+K; images, PDF, CSV and Markdown; the questions before quitting and closing with unsaved text; and unsaved text coming back after the process was killed.

What Linux lacks is listed under [Linux and Windows](product.md#linux-and-windows).

- **Display:** X11, or Wayland through XWayland. A native Wayland window has no title bar on GNOME, so it is not built in. Fractional scaling is untested.
- **Vulkan:** needed. With Mesa 22.3's software driver (Debian 12) the window stays black; hardware drivers are untested.
- **File dialogs:** need `xdg-desktop-portal` and a backend for the desktop. The app names them when they are missing; a working portal was not tried.
- **Untested:** sound output, input methods, screen readers, several monitors.

The test suite has parts written for macOS keys and features. On Linux, 1232 tests outside PDF pass; the 191 that fail type `cmd-` shortcuts, expect withheld features, or need sound hardware, macOS image formats or the ImageIO writer. In the core crate five fail: two need a user other than root, one needs ImageIO, one a Chinese font, and one cancels a job that a fast machine has already finished.

## Blocked: Windows

Attempt of 2026-12-27: `cargo check --locked -p omni-core --target x86_64-pc-windows-gnu` with MinGW in a Linux container. It passes. This stands in for `x86_64-pc-windows-msvc`, which has **not** been compiled, and nothing has run on Windows. `unrar` needed links for the mixed-case names of Windows headers, which a Windows machine does not.

What differs in `omni-core` on Windows, so that saves and archives keep their guarantees:

- A save copies the file's access list to its replacement, and clears a read-only flag only once you agreed to overwrite. Alternate data streams are not carried over.
- Archive creation opens a link itself instead of following it, and refuses it. Folders are told apart by their resolved path.
- Extraction refuses names Windows would write elsewhere, such as `NUL` or a trailing dot. Unix permissions in archives are not restored.

The app has the same `objc2` prerequisite as on Linux.
