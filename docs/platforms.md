# Platform support

Which targets Omni Pane builds for. **Build support is not feature parity:** a target that builds need not offer the same features.

| Target | Status |
| --- | --- |
| `aarch64-apple-darwin` (macOS, Apple silicon) | Supported, required |
| `x86_64-unknown-linux-gnu` | Supported: CI builds, packages and starts it; not tried on real hardware |
| `x86_64-pc-windows-msvc` | Supported: CI builds, packages and starts it; not tried on real hardware |
| Everything else, including Intel macOS | Not declared |

"Supported" means a release carries a download for the target. Only macOS is required: without its build there is no release, while a failed Linux or Windows build is named in the release notes and the others are published. "Not declared" means no promise either way.

## Required: macOS

CI (`.github/workflows/ci.yml`) checks formatting, builds the locked workspace and checks the app bundle on `macos-26` for every pull request that changes more than docs or Markdown. It can also be started by hand. A pull request with a red macOS check must not be merged; branch protection does not enforce this, so it rests on this rule. CI does not run the test suite and does not run again on pushes to `main`.

## CI for Linux and Windows

`.github/workflows/ci.yml` has one job per target, named after its triple: `ubuntu-24.04` and `windows-2025`. Each builds `omni-core` and the app, makes the package and runs its launch check (`scripts/smoke-linux.sh`, `scripts/smoke-windows.sh`). Both passed on 2026-12-27, for [pull request #827](https://github.com/9erson/omni-pane/pull/827) at `11517bf1`, with MSVC on Windows. The release workflow packages and starts them the same way.

A passing launch check means the package matches its checksum and unpacks, and the app opens and draws one window, loads the PDF library beside it, exits with 0 and leaves the user's data folder alone. Linux does this under a virtual display with a software Vulkan driver. **It proves nothing more.** CI runs no tests on any platform, so editing, saving, the Explorer, the terminal, the palette and the questions about unsaved text are not checked there, and no real Linux or Windows machine has run either build.

## Linux

Beyond CI, the app was tried by hand on 2026-12-27: Rust 1.100.1 in a `linux/amd64` container on an Apple silicon Mac, displayed by Ubuntu 24.04 with Xvfb, openbox and Mesa 25.2's software Vulkan driver. **No real Linux machine has run it.** CI builds the package on Ubuntu 24.04, so it may need a glibc as new as that release's; its `README.txt` names the version.

Seen working there: a window with the system's title bar; creating, editing and saving a text file; the Explorer with folders, context menu, Move to Trash and undo; a terminal running bash, with Ctrl+C reaching the shell; the palette with Ctrl+K and, in a terminal, Ctrl+Shift+K; images, PDF, CSV and Markdown; the questions before quitting and closing with unsaved text; and unsaved text coming back after the process was killed.

What Linux lacks is listed under [Linux and Windows](product.md#linux-and-windows).

- **Display:** X11, or Wayland through XWayland. A native Wayland window has no title bar on GNOME, so it is not built in. Fractional scaling is untested.
- **Vulkan:** needed. With Mesa 22.3's software driver (Debian 12) the window stays black; hardware drivers are untested.
- **File dialogs:** need `xdg-desktop-portal` and a backend for the desktop. The app names them when they are missing; a working portal was not tried.
- **Untested:** sound output, input methods, screen readers, several monitors.

The test suite has parts written for macOS keys and features. On Linux, 1232 tests outside PDF pass; the 191 that fail type `cmd-` shortcuts, expect withheld features, or need sound hardware, macOS image formats or the ImageIO writer. In the core crate five fail: two need a user other than root, one needs ImageIO, one a Chinese font, and one cancels a job that a fast machine has already finished.

## Windows

**Nobody has used the app on Windows.** It has started only in CI's launch check, so what the list below describes has not been tried there, and neither have editing, saving, the terminal or the `%APPDATA%` data folder. A release package can only be built on Windows: GPUI's shaders need the Windows SDK's `fxc.exe`.

Some behaviour was also tested by hand with a `x86_64-pc-windows-gnu` build under Wine 8 in a Linux container. Wine is not Windows: access lists, sharing violations and the Recycle Bin behave differently there.

- The `omni-core` tests for saving, replacing, archives, jobs, ODT, RTF, settings, presets and the Explorer's state pass.
- The app's tests for git badges (with the real `git.exe`), copying and moving files, the Explorer's listing and folder icons pass, given stand-ins for functions Wine 8 lacks in `icuuc.dll` and `bcryptprimitives.dll`. Undoing a copy is not offered on Windows, as it takes a trash. Tests that click with the macOS Command key fail there as on Linux, and the rest of the suite has not been run.

How Windows differs from Linux, apart from what [both lack](product.md#linux-and-windows):

- A terminal starts PowerShell, or the command prompt without it. Closing one asks when the shell has started a program; a loop in the shell itself is not noticed, and the tab does not follow `cd`.
- **Move to Trash is not offered**, nor undo for a file you create or copy. Windows can delete an item for good when the Recycle Bin cannot hold it, and that could not be tried out.
- **Run Python Script is not offered:** the command line it types is a Unix shell's.
- Optional tools such as FFmpeg and LibreOffice are not looked for.
- A save copies the file's access list to its replacement. Alternate data streams are not carried over.
- An open PDF is held in memory, as PDFium would otherwise keep the file from being saved.
- Archive creation opens a link itself and refuses it. Extraction refuses names Windows would write elsewhere, such as `NUL` or a trailing dot, and does not restore Unix permissions.
