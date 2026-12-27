# Platform support

Which targets Omni Pane builds for. **Build support is not feature parity:** a target that builds need not offer the same features.

| Target | Status |
| --- | --- |
| `aarch64-apple-darwin` (macOS, Apple silicon) | Supported, required |
| `x86_64-unknown-linux-gnu` | Blocked: the app. `omni-core` builds, unverified in CI |
| `x86_64-pc-windows-msvc` | Blocked: the app. `omni-core` unverified: only compiled for `x86_64-pc-windows-gnu` |
| Everything else, including Intel macOS | Not declared |

"Not declared" means no promise either way.

## Required: macOS

CI (`.github/workflows/ci.yml`) checks formatting, builds the locked workspace and checks the app bundle on `macos-26` for every pull request that changes more than docs or Markdown. It can also be started by hand. A pull request with a red macOS check must not be merged; branch protection does not enforce this, so it rests on this rule. CI does not run the test suite and does not run again on pushes to `main`.

## CI for Linux and Windows

`.github/workflows/ci.yml` has one job per target, named after its triple, that builds `omni-core`. **Neither job has run yet:** GitHub Actions had no budget left when they were added. Until both have passed, what is known comes from the local attempts below.

## Blocked: Linux

Attempt of 2026-12-27: Rust 1.100.1 in a `rust:1.100.1-bookworm` `linux/amd64` container.

`cargo build --locked -p omni-core` compiles. Of its tests, those that fail there need what the container lacks: Arial and Courier (PDF stamps, OCR text layers, PDF/A), a user other than root (two unwritable-file tests) and the ImageIO encoder (one animation pipeline).

Formats that only ImageIO decodes (HEIC, AVIF, Camera RAW, JPEG XL, JPEG 2000, OpenEXR, Radiance HDR) report that they need macOS, and colour profiles are not applied.

Prerequisites for the app:

1. `omni-pane` must stop depending on the Apple bindings and AppKit unconditionally:

   ```text
   error: `objc2` only works on Apple platforms. Pass `--target aarch64-apple-darwin` or similar to compile for macOS.
   ```

2. The build needs development packages, ALSA among them.
3. The PDFium and Verovio fetch scripts cover macOS arm64 only. The libraries are loaded at run time, so this blocks features, not compiling.

## Blocked: Windows

Attempt of 2026-12-27: `cargo check --locked -p omni-core --target x86_64-pc-windows-gnu` with MinGW in a Linux container. It passes. This stands in for `x86_64-pc-windows-msvc`, which has **not** been compiled, and nothing has run on Windows. `unrar` needed links for the mixed-case names of Windows headers, which a Windows machine does not.

What differs in `omni-core` on Windows, so that saves and archives keep their guarantees:

- A save copies the file's access list to its replacement, and clears a read-only flag only once you agreed to overwrite. Alternate data streams are not carried over.
- Archive creation opens a link itself instead of following it, and refuses it. Folders are told apart by their resolved path.
- Extraction refuses names Windows would write elsewhere, such as `NUL` or a trailing dot. Unix permissions in archives are not restored.

The app has the same `objc2` prerequisite as on Linux.
