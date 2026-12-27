# Platform support

Which targets Omni Pane builds for. **Build support is not feature parity:** a target that builds need not offer the same features.

| Target | Status |
| --- | --- |
| `aarch64-apple-darwin` (macOS, Apple silicon) | Supported, required |
| `x86_64-unknown-linux-gnu` | Blocked: the app and `omni-core` |
| `x86_64-pc-windows-msvc` | Blocked: the app and `omni-core` |
| Everything else, including Intel macOS | Not declared |

"Not declared" means no promise either way.

## Required: macOS

CI (`.github/workflows/ci.yml`) checks formatting, builds the locked workspace and checks the app bundle on `macos-26` for every pull request that changes more than docs or Markdown. It can also be started by hand. A pull request with a red macOS check must not be merged; branch protection does not enforce this, so it rests on this rule. CI does not run the test suite and does not run again on pushes to `main`.

## Blocked: Linux

Compile attempt of 2026-12-27: Rust 1.100.1 in a `rust:1.100.1-bookworm` `linux/amd64` container.

Prerequisites:

1. `omni-core` must gate its macOS-only code (ImageIO decoding, ColorSync and their callers). `cargo build --locked -p omni-core` stops with 16 errors:

   ```text
   error[E0432]: unresolved import `crate::image_decoder::ImageIODecoder`
    --> crates/omni-core/src/animation.rs:7:5
   error[E0432]: unresolved import `objc2_core_graphics`
     --> crates/omni-core/src/image_colorsync.rs:28:5
   error: could not compile `omni-core` (lib) due to 16 previous errors; 2 warnings emitted
   ```

2. `omni-pane` must stop depending on the Apple bindings and AppKit unconditionally:

   ```text
   error: `objc2` only works on Apple platforms. Pass `--target aarch64-apple-darwin` or similar to compile for macOS.
   ```

3. The build needs the development packages for GTK 3, ATK, Pango, WebKitGTK 4.1, libsoup 3 and ALSA:

   ```text
   The system library `javascriptcoregtk-4.1` required by crate `javascriptcore-rs-sys` was not found.
   The system library `alsa` required by crate `alsa-sys` was not found.
   ```

4. The PDFium and Verovio fetch scripts cover macOS arm64 only. The libraries are loaded at run time, so this blocks features, not compiling.

## Blocked: Windows

Compile attempt of 2026-12-27: `cargo check --target x86_64-pc-windows-gnu` with MinGW in a Linux container. This stands in for `x86_64-pc-windows-msvc`, which has **not** been compiled; errors in Windows-only code paths are the same, but toolchain errors may differ.

Prerequisites:

1. `omni-core` must gate or replace its Unix-only file APIs:

   ```text
   error[E0433]: cannot find `unix` in `os`
     --> crates/omni-core/src/archive_create.rs:11:14
   error[E0433]: cannot find `unix` in `os`
      --> crates/omni-core/src/odt.rs:929:18
   ```

   `archive_extract.rs` and `finder_metadata.rs` fail the same way.

2. `omni-core` must gate its macOS-only code, as for Linux.
3. `omni-pane` must stop depending on the Apple bindings unconditionally (the same `objc2` error as on Linux).
4. The `unrar` C++ sources must build. Under MinGW they stop at `fatal error: PowrProf.h: No such file or directory`; MSVC is untested. The `omni-core` errors above come from a throwaway copy without `unrar`.
