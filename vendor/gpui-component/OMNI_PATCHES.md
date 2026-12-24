# Local patches to gpui-component 0.5.1

This is the published crate (without its tests) plus public accessors the
component does not offer. Each change is marked `Omni patch`.

- `set_match_highlights` / `match_highlights`: paint the app find bar's matches.
- `reveal_offset`: scroll to a match without moving the cursor or focus.
- `scroll_offset` / `restore_scroll_offset` / `restore_cursor`: persist and
  restore the editor position.
- `restore_selection`: place the selection after an auto-inserted pair.

Drop the copy and the `[patch.crates-io]` entry once upstream exposes these.
