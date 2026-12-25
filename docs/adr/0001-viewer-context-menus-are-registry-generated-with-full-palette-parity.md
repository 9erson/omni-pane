# ADR-0001: Viewer context menus are registry-generated with full palette parity

## Status

Accepted (2026-12-22). [ADR-0002](0002-transformations-live-in-the-toolbar.md)
moves the Inspector's Transforms section, mentioned below, to the toolbar.

## Context

Through #326, every media viewer (image, PDF, spreadsheet, audio, Word) carried a
hand-written context-menu verb table duplicating its `PALETTE_COMMANDS` rows —
labels, commands and shortcut resolution — plus the shared `Show in Finder` /
`Open With…` external-handoff tail. The duplication drifted: the palette offered
"Export Audio to Opus" while the audio right-click menu did not, and several
viewers omitted rows the palette showed (spreadsheet zoom, PDF find/export/rail
rows, Word zoom). Each new viewer verb risked a silent palette/menu split, and
each menu's grouping and labels were a second, private truth per viewer.

Before the consolidation (ViewerShell, 2026-12), the menus were deliberately
curated subsets: e.g. the image menu showed four zoom rows and omitted the
eleven transform presets because the Inspector's Transforms section already
surfaces them; the audio menu showed 13 of 27 registry rows.

## Decision

Viewer context menus are generated from the command registry, and the rule is
**full palette parity**: a viewer's right-click menu shows exactly the palette's
rows for that viewer kind, in registry order — the same labels, the same order,
dispatching through the same owning-tab callback. There is one ordering and
labeling truth; when a menu's grouping or contents feel wrong, the fix is to
edit the registry rows (or add viewer-supplied rows/labels via the
`ViewerMenuBuilder`), never to hand-write a menu.

Specifically, in `omni-pane::viewer_shell`:

- `ViewerMenuBuilder::registry(filter)` emits the `PALETTE_COMMANDS` rows the
  viewer's sub-enum filter admits, in registry order, followed once by the #326
  external-handoff tail.
- Viewers may add rows for verbs that exist only in `CONTEXT_BINDINGS` (the
  PDF zoom verbs lead the PDF menu), group with `separator_before`, and override
  labels for state-dependent toggles with `label_for` (spreadsheet and Word
  Edit/View).
- Where applicability is known, the filter applies the same predicates
  `command_applies` uses — never a re-derivation: image transform presets only
  for sources `convert_preset_applies` admits, the SVG source-split row only on
  SVG tabs, the PDF's Copy Selection only while a drag-text selection exists.
- Descriptors are computed at menu-open time so gating tracks live state, and
  are GPUI-free (`ViewerMenuEntry` row/separator data) with one presenter
  (`fill_popup_menu`).

Accepted consequences: the menus grew. Audio's menu went from 13 curated rows
to all 27 registry rows; image transform presets now appear in the context menu
alongside the Inspector's Transforms section; PDF menu labels read as palette
labels ("Toggle PDF Thumbnails", not "Thumbnails"). One exception stands: the
PDF menu keeps its zoom group ahead of the registry rows, where the old menu
had it.

## Consequences

- A verb added to the registry appears in palette, shortcuts sheet and context
  menus at once; the Opus-class drift cannot recur while menus are generated.
- Right-click menus are longer than the old curated sets. If a menu feels
  noisy, the remedy is registry-level curation (split scopes, reorder, or
  applicability gating) — not a private menu table.
- The Inspector's Transforms section and the context menu legitimately
  duplicate preset rows; that redundancy is accepted as the cost of one
  command truth.

Future architecture reviews should not re-suggest per-viewer hand-written menus
or "curated" menu subsets; this ADR records why parity was chosen over
curation (drift cost outweighed menu length).
