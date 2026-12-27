# Working on Omni Pane

In a new worktree, run `scripts/seed-target.sh` before the first cargo command. It clones the main checkout's build cache, so dependencies need not compile again; it reuses the most when the main checkout has built the same tests.

Before changing behavior, read [product](docs/product.md) and [architecture](docs/architecture.md) by section, not whole: list headings with `grep -n '^##' docs/product.md docs/architecture.md`, then read each file's opening section (above the first `##`) and every section for the areas you change. Keep new text under the matching heading. Keep the two-crate workspace small. Add abstractions when a concrete feature needs them.

Keep model logic testable without GPUI. Route shortcuts, palette actions and context menus through the same commands. Protect unsaved content across close, conflict and recovery paths. Keep user data local and omit telemetry.

Run `cargo fmt --all -- --check`, `cargo test -p omni-core` and `cargo check -p omni-pane` for Rust changes. Exercise affected UI flows on macOS. For bundle changes run `scripts/package-macos.sh check` and verify a packaged launch. Keep plist versions aligned with the workspace version.

Update the relevant docs when behavior changes. Mark [roadmap](docs/roadmap.md) checks complete only with evidence. Report skipped checks and remaining gaps.

## Changelog

A user-visible change adds its entry to [CHANGELOG.md](CHANGELOG.md) in the same pull request; leave internal-only work (refactors, tests, audits, invisible performance changes) out.

- Add it under `## Unreleased`, in Added, Changed, Fixed, Removed or Security (omit empty ones), in the user's terms, ending with `(#PR)`.
- After merge, whoever next edits the file or merges moves merged entries under a heading of the pull request's `mergedAt` in UTC (ISO 8601, for example `## 2026-12-26T21:21:23Z`), newest first, below `Unreleased`.
- Commits without a pull request go under a date-only UTC heading (`## 2026-12-19`), below that day's timestamped headings.

## Keeping compute low

- Run a cargo command once and keep its output: `cargo test -p omni-pane > target/test.log 2>&1`, then search the log. Do not re-run it to see other lines.
- While iterating, pass a test filter (`cargo test -p omni-pane pdf::compare`). Run the full suite once, before handing back.
- Run one cargo build or test at a time on a machine, parallel agents included. Each already uses every core, and a test build peaks at several gigabytes of RAM.
- When a build runs in the background, wait for its completion notice instead of polling with `sleep`.
