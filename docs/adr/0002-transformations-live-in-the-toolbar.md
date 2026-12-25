# ADR-0002: Transformations live in the toolbar, not the Inspector

## Status

Accepted (2026-12-25)

## Context

Until #713 the tools that change a file were in a different place for every
file type: a floating bar over images, strips in the PDF sidebars, buttons in
the audio and spreadsheet content, a small shared toolbar for a few documents,
and a long ungrouped list in the Inspector's Transforms section. A panel meant
for information was the only place to click many of the edits, and each surface
kept its own idea of what a file could do.

## Decision

- Every tab that can transform its file shows one toolbar, docked under the tab
  strip: `Undo · Redo │ tools │ groups │ Convert ▾ │ » … Save ▾ │ View switch`.
  The Inspector informs. It keeps Keywords and its Show in Finder, Quick Look
  and Trash row.
- A command declares its toolbar place once, in the table for its kind of tab
  in `omni-pane::toolbar`. The tables extend the command registry: labels,
  scopes and export marks stay in `PALETTE_COMMANDS`, and a test checks that every placed command is registered,
  is no export (apart from the four #728 score copy commands: `TransposeScore`,
  `ExtractScorePart`, `ExplodeScore` and `ImplodeScore`, which also remain in
  `File > Export`) and has one place per kind. Viewers cannot add private
  buttons. This follows ADR-0001.
- Tables sit in one file per kind rather than in a field of every registry row,
  because a shared command such as Convert sits in several toolbars, and a
  toolbar's order is not the palette's.
- Whether a command applies is the command gate's answer (#692). A view
  supplies live state only: its mode, history, toggles and state-dependent
  labels.
- The Inspector's Transforms section is removed (#729). It carries no
  file-changing commands apart from Keywords and Trash.
- Exports stay in File > Export and ⌘K.

## Consequences

- A command that changes a file needs a toolbar place, not an Inspector row.
- The toolbar holds a subset of ⌘K. Leaving a command off it is fine; putting an
  unregistered one on it is not.
- `toolbar/testdata/inspector_before.txt` records what the Inspector offered
  before the move. A test fails when one of those commands has no place left.
