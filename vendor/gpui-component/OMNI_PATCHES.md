# Local patches to gpui-component 0.5.1

This is the crate published on crates.io, minus `tests/`, `Cargo.lock` and
`Cargo.toml.orig`, plus public accessors the component does not offer. Only
`src/input/state.rs` and `src/input/element.rs` differ from upstream, and each
change is marked `Omni patch`. The upstream license is kept in
`LICENSE-APACHE`. To review the patches, diff this folder against
`~/.cargo/registry/src/*/gpui-component-0.5.1`.

- `set_match_highlights` / `match_highlights`: paint the app find bar's matches.
- `reveal_offset`: scroll to a match without moving the cursor or focus.
- `scroll_offset` / `restore_scroll_offset` / `restore_cursor`: persist and
  restore the editor position. A restored scroll is applied again after the
  first layout, which measures wrapped text as if it were unwrapped.
- `restore_selection`: place the selection after an auto-inserted pair.

0.5.1 is the last release on gpui 0.2. The 1.x line has equivalents (scroll
offset, selected range and text decorations in `gpui-base`) but needs gpui 0.3
and replaces the assets crate this app uses (the app hosts its own web views,
in `omni-pane::webview`). Drop the
copy and the `[patch.crates-io]` entry as part of that upgrade.
