//! Pure, GPUI-free editable spreadsheet model with dirty tracking, undo,
//! and redo.

use std::collections::BTreeMap;

/// A single cell coordinate (0-indexed row, column).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct CellCoord {
    pub row: usize,
    pub col: usize,
}

/// Undo entry recording the previous string value of a single cell.
#[derive(Clone, Debug, Eq, PartialEq)]
struct UndoEntry {
    sheet: usize,
    coord: CellCoord,
    previous: String,
    revision: u64,
}

/// Editable overlays stored on top of an immutable baseline sheet snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct SheetEdits {
    baselines: BTreeMap<(usize, CellCoord), String>,
    overrides: BTreeMap<(usize, CellCoord), String>,
    undo: Vec<UndoEntry>,
    redo: Vec<UndoEntry>,
    revision: u64,
    saved: u64,
    next_revision: u64,
}

impl SheetEdits {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_dirty(&self) -> bool {
        self.revision != self.saved
    }

    pub fn clear_dirty(&mut self) {
        self.saved = self.revision;
    }

    fn advance_revision(&mut self) {
        self.next_revision += 1;
        self.revision = self.next_revision;
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// A background write saves exactly one node in the undo history.
    /// Undoing back to that node is clean even if typing continued during I/O.
    pub fn mark_saved(&mut self, revision: u64) -> bool {
        self.saved = revision;
        !self.is_dirty()
    }

    /// Background jobs need the current values, not a copy of the undo history.
    pub fn snapshot(&self) -> Self {
        Self {
            overrides: self.overrides.clone(),
            revision: self.revision,
            saved: self.saved,
            next_revision: self.next_revision,
            ..Self::default()
        }
    }

    pub fn reset(&mut self) {
        self.baselines.clear();
        self.overrides.clear();
        self.undo.clear();
        self.redo.clear();
        self.advance_revision();
        self.clear_dirty();
    }

    /// Look up the effective cell value: edited override if present, otherwise `baseline`.
    pub fn cell_value<'a>(
        &'a self,
        sheet: usize,
        row: usize,
        col: usize,
        baseline: &'a str,
    ) -> &'a str {
        self.overrides
            .get(&(sheet, CellCoord { row, col }))
            .map(String::as_str)
            .unwrap_or(baseline)
    }

    /// Record an edit to `(sheet, row, col)`. Returns `true` if the value changed.
    pub fn set_cell(
        &mut self,
        sheet: usize,
        row: usize,
        col: usize,
        baseline: &str,
        new_value: String,
    ) -> bool {
        let coord = CellCoord { row, col };
        let key = (sheet, coord);
        let current = self.cell_value(sheet, row, col, baseline).to_owned();
        if current == new_value {
            return false;
        }
        self.baselines
            .entry(key)
            .or_insert_with(|| baseline.to_owned());
        self.undo.push(UndoEntry {
            sheet,
            coord,
            previous: current,
            revision: self.revision,
        });
        self.redo.clear();
        if new_value == baseline {
            self.overrides.remove(&key);
        } else {
            self.overrides.insert(key, new_value);
        }
        self.advance_revision();
        true
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    fn apply_value(&mut self, key: (usize, CellCoord), value: String) -> String {
        let baseline = self
            .baselines
            .get(&key)
            .map(String::as_str)
            .unwrap_or_default();
        let current = self
            .overrides
            .get(&key)
            .cloned()
            .unwrap_or_else(|| baseline.to_owned());
        if value == baseline {
            self.overrides.remove(&key);
        } else {
            self.overrides.insert(key, value);
        }
        current
    }

    /// Undo the most recent cell edit. Returns the reverted coordinate if any.
    pub fn undo(&mut self) -> Option<(usize, CellCoord, String)> {
        let entry = self.undo.pop()?;
        let key = (entry.sheet, entry.coord);
        let current = self.apply_value(key, entry.previous.clone());
        self.redo.push(UndoEntry {
            sheet: entry.sheet,
            coord: entry.coord,
            previous: current,
            revision: self.revision,
        });
        self.revision = entry.revision;
        Some((entry.sheet, entry.coord, entry.previous))
    }

    /// Redo the most recently undone cell edit. Returns the re-applied coordinate if any.
    pub fn redo(&mut self) -> Option<(usize, CellCoord, String)> {
        let entry = self.redo.pop()?;
        let key = (entry.sheet, entry.coord);
        let current = self.apply_value(key, entry.previous.clone());
        self.undo.push(UndoEntry {
            sheet: entry.sheet,
            coord: entry.coord,
            previous: current,
            revision: self.revision,
        });
        self.revision = entry.revision;
        Some((entry.sheet, entry.coord, entry.previous))
    }

    pub fn override_count(&self) -> usize {
        self.overrides.len()
    }
}

/// Visual rows refer back to immutable source indices. Sorting is stable
/// and lexical, preserving identifiers and the optional first header row.
pub fn visible_order<'a>(
    rows: usize,
    cols: usize,
    header: bool,
    filter: &str,
    sort: Option<(usize, bool)>,
    value: impl Fn(usize, usize) -> &'a str,
) -> Vec<usize> {
    let needle = filter.to_lowercase();
    let mut order: Vec<_> = (0..rows)
        .filter(|&r| {
            (header && r == 0)
                || needle.is_empty()
                || (0..cols).any(|c| value(r, c).to_lowercase().contains(&needle))
        })
        .collect();
    if let Some((c, desc)) = sort.filter(|(c, _)| *c < cols) {
        let first = usize::from(header && rows != 0);
        order[first..].sort_by(|&a, &b| {
            let result = value(a, c).cmp(value(b, c));
            if desc { result.reverse() } else { result }
        });
    }
    order
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cell_edits_overlay_baseline_and_track_dirty_and_undo() {
        let mut edits = SheetEdits::new();
        assert!(!edits.is_dirty());
        assert_eq!(edits.cell_value(0, 1, 2, "old"), "old");

        // No-op edit does not dirty or push undo.
        assert!(!edits.set_cell(0, 1, 2, "old", "old".into()));
        assert!(!edits.is_dirty());

        // Real edit updates override and marks dirty.
        assert!(edits.set_cell(0, 1, 2, "old", "new".into()));
        assert!(edits.is_dirty());
        assert_eq!(edits.cell_value(0, 1, 2, "old"), "new");
        assert_eq!(edits.override_count(), 1);

        // Undo restores previous value.
        let reverted = edits.undo().expect("undo entry");
        assert_eq!(reverted, (0, CellCoord { row: 1, col: 2 }, "old".into()));
        assert_eq!(edits.cell_value(0, 1, 2, "old"), "old");

        // Redo re-applies the undone value.
        assert!(edits.can_redo());
        let reapplied = edits.redo().expect("redo entry");
        assert_eq!(reapplied, (0, CellCoord { row: 1, col: 2 }, "new".into()));
        assert_eq!(edits.cell_value(0, 1, 2, "old"), "new");
        assert!(!edits.can_redo());

        edits.clear_dirty();
        assert!(!edits.is_dirty());
    }

    #[test]
    fn undo_and_redo_preserve_baseline_after_manual_revert() {
        let mut edits = SheetEdits::new();
        assert!(edits.set_cell(0, 0, 0, "orig", "changed".into()));
        assert_eq!(edits.override_count(), 1);
        assert!(edits.is_dirty());

        // Manually revert to baseline removes override.
        assert!(edits.set_cell(0, 0, 0, "orig", "orig".into()));
        assert_eq!(edits.override_count(), 0);

        // Undo brings back "changed" and remembers "orig" (not "") for redo.
        assert_eq!(
            edits.undo(),
            Some((0, CellCoord { row: 0, col: 0 }, "changed".into()))
        );
        assert_eq!(edits.cell_value(0, 0, 0, "orig"), "changed");
        assert_eq!(edits.override_count(), 1);
        assert!(edits.is_dirty());

        // Second undo restores baseline cleanly and clears dirty + overrides.
        assert_eq!(
            edits.undo(),
            Some((0, CellCoord { row: 0, col: 0 }, "orig".into()))
        );
        assert_eq!(edits.override_count(), 0);
        assert!(!edits.is_dirty());

        // Redo reapplies "changed", second redo restores baseline without override.
        assert_eq!(
            edits.redo(),
            Some((0, CellCoord { row: 0, col: 0 }, "changed".into()))
        );
        assert_eq!(edits.override_count(), 1);
        assert_eq!(
            edits.redo(),
            Some((0, CellCoord { row: 0, col: 0 }, "orig".into()))
        );
        assert_eq!(edits.override_count(), 0);
        assert_eq!(edits.cell_value(0, 0, 0, "orig"), "orig");
    }

    #[test]
    fn dirty_tracks_distance_across_save_and_undo() {
        let mut edits = SheetEdits::new();
        assert!(edits.set_cell(0, 0, 0, "a", "b".into()));
        edits.clear_dirty();
        assert!(!edits.is_dirty());

        assert!(edits.undo().is_some());
        assert!(edits.is_dirty());

        assert!(edits.redo().is_some());
        assert!(!edits.is_dirty());

        assert!(edits.undo().is_some());
        assert!(edits.set_cell(0, 0, 0, "a", "c".into()));
        assert!(edits.is_dirty());
        assert!(edits.undo().is_some());
        assert!(edits.is_dirty());
    }

    #[test]
    fn save_completion_during_edit_never_cleans_a_different_revision() {
        let mut edits = SheetEdits::new();
        edits.set_cell(0, 0, 0, "a", "b".into());
        let saved = edits.snapshot();
        edits.set_cell(0, 0, 0, "a", "c".into());
        assert!(!edits.mark_saved(saved.revision()));
        assert_eq!(saved.cell_value(0, 0, 0, "a"), "b");
        edits.undo();
        assert!(!edits.is_dirty());
        edits.undo();
        edits.set_cell(0, 0, 0, "a", "other".into());
        assert!(edits.is_dirty());
    }

    #[test]
    fn order_is_view_only_stable_and_header_aware() {
        let cells = [
            ["ID", "Name"],
            ["02", "bank"],
            ["01", "Bank"],
            ["00", "else"],
            ["01", "bank"],
        ];
        assert_eq!(
            visible_order(5, 2, true, "BANK", Some((0, false)), |r, c| cells[r][c]),
            [0, 2, 4, 1]
        );
        assert_eq!(
            visible_order(5, 2, false, "missing", None, |r, c| cells[r][c]),
            Vec::<usize>::new()
        );
    }
}
