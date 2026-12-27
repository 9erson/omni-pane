# Platform support

Which targets Omni Pane builds for. **Build support is not feature parity:** a target that builds need not offer the same features.

| Target | Status |
| --- | --- |
| `aarch64-apple-darwin` (macOS, Apple silicon) | Supported, required |
| `x86_64-unknown-linux-gnu` | Unverified: builds and runs by hand, CI has not confirmed it |
| `x86_64-pc-windows-msvc` | Unverified: only built for `x86_64-pc-windows-gnu`, never started |
| Everything else, including Intel macOS | Not declared |

"Not declared" means no promise either way.

## Required: macOS

CI (`.github/workflows/ci.yml`) checks formatting, builds the locked workspace and checks the app bundle on `macos-26` for every pull request that changes more than docs or Markdown. It can also be started by hand. A pull request with a red macOS check must not be merged; branch protection does not enforce this, so it rests on this rule. CI does not run the test suite and does not run again on pushes to `main`.

## CI for Linux and Windows

`.github/workflows/ci.yml` has one job per target, named after its triple, that builds `omni-core` and the app. The Linux job also packages it and starts the package under a virtual display with a software Vulkan driver (`scripts/smoke-linux.sh`), and the Windows job packages it and starts the package on the runner (`scripts/smoke-windows.sh`). **Neither job has run yet:** GitHub Actions had no budget left when they were added. Until both have passed, what is known comes from the local attempts below, and the release workflow does not build either target.

## Unverified: Linux

The app builds and runs, but only where it was tried by hand on 2026-12-27: Rust 1.100.1 in a `linux/amd64` container on an Apple silicon Mac, displayed by Ubuntu 24.04 with Xvfb, openbox and Mesa 25.2's software Vulkan driver. **No CI run and no real Linux machine has confirmed it**, so nothing is published.

Seen working there: a window with the system's title bar; creating, editing and saving a text file; the Explorer with folders, context menu, Move to Trash and undo; a terminal running bash, with Ctrl+C reaching the shell; the palette with Ctrl+K and, in a terminal, Ctrl+Shift+K; images, PDF, CSV and Markdown; the questions before quitting and closing with unsaved text; and unsaved text coming back after the process was killed.

The package was built by `scripts/package-linux.sh` on Debian 12 and passed `scripts/smoke-linux.sh` on Ubuntu 24.04, both in containers.

What Linux lacks is listed under [Linux and Windows](product.md#linux-and-windows).

- **Display:** X11, or Wayland through XWayland. A native Wayland window has no title bar on GNOME, so it is not built in. Fractional scaling is untested.
- **Vulkan:** needed. With Mesa 22.3's software driver (Debian 12) the window stays black; hardware drivers are untested.
- **File dialogs:** need `xdg-desktop-portal` and a backend for the desktop. The app names them when they are missing; a working portal was not tried.
- **Untested:** sound output, input methods, screen readers, several monitors.

The test suite has parts written for macOS keys and features. On Linux, 1232 tests outside PDF pass; the 191 that fail type `cmd-` shortcuts, expect withheld features, or need sound hardware, macOS image formats or the ImageIO writer. In the core crate five fail: two need a user other than root, one needs ImageIO, one a Chinese font, and one cancels a job that a fast machine has already finished.

## Unverified: Windows

The app has **never been started on Windows, and never compiled with MSVC**: no Windows machine or CI run was available on 2026-12-27. What is known:

- The app builds for `x86_64-pc-windows-gnu` with MinGW in a Linux container. Windows-only code paths are the same for `x86_64-pc-windows-msvc`; toolchain errors may differ.
- The `omni-core` tests for saving, replacing, archives, jobs, ODT, RTF, settings, presets and the Explorer's state, built for `x86_64-pc-windows-gnu`, pass under Wine 8. Wine is not Windows: access lists, sharing violations and the Recycle Bin behave differently there.
- The app's own tests build for it too. Those for git badges (with the real `git.exe`), copying and moving files, the Explorer's listing and folder icons pass under Wine 8, given a stand-in for the one function they need from `icuuc.dll` and for `bcryptprimitives.dll`. Undoing a copy is not offered on Windows, as it takes a trash. Tests that click with the macOS Command key fail there as on Linux, and the rest of the suite has not been run.
- `scripts/package-windows.sh dist debug`, for `x86_64-pc-windows-gnu`, compiled and linked the whole app and made the zip, with the icon in the executable. A release package needs the Windows SDK's `fxc.exe` for GPUI's shaders, so it can only be built on Windows, and was not.
- The launch check has not passed. A build made off Windows cannot draw, and Wine 8 does not load it, for want of `icuuc.dll`, which is part of Windows 10 since version 1703.

MinGW needed links for the mixed-case names of Windows headers and two functions that `unrar` leaves out with it; neither concerns MSVC.

How Windows differs from Linux, apart from what [both lack](product.md#linux-and-windows):

- A terminal starts PowerShell, or the command prompt without it. Closing one asks when the shell has started a program; a loop in the shell itself is not noticed, and the tab does not follow `cd`.
- **Move to Trash is not offered**, nor undo for a file you create or copy. Windows can delete an item for good when the Recycle Bin cannot hold it, and that could not be tried out.
- **Run Python Script is not offered:** the command line it types is a Unix shell's.
- Optional tools such as FFmpeg and LibreOffice are not looked for.
- A save copies the file's access list to its replacement. Alternate data streams are not carried over.
- An open PDF is held in memory, as PDFium would otherwise keep the file from being saved.
- Archive creation opens a link itself and refuses it. Extraction refuses names Windows would write elsewhere, such as `NUL` or a trailing dot, and does not restore Unix permissions.
