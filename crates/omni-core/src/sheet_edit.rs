//! Pure, GPUI-free editable spreadsheet model with dirty tracking, undo,
//! and RFC 4180 CSV/TSV serialization.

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
}

/// Editable overlays stored on top of an immutable baseline sheet snapshot.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SheetEdits {
    overrides: BTreeMap<(usize, CellCoord), String>,
    undo: Vec<UndoEntry>,
    redo: Vec<UndoEntry>,
    dirty: bool,
}

impl SheetEdits {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn clear_dirty(&mut self) {
        self.dirty = false;
    }

    pub fn reset(&mut self) {
        self.overrides.clear();
        self.undo.clear();
        self.redo.clear();
        self.dirty = false;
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
        let current = self.cell_value(sheet, row, col, baseline).to_owned();
        if current == new_value {
            return false;
        }
        self.undo.push(UndoEntry {
            sheet,
            coord,
            previous: current,
        });
        self.redo.clear();
        if new_value == baseline {
            self.overrides.remove(&(sheet, coord));
        } else {
            self.overrides.insert((sheet, coord), new_value);
        }
        self.dirty = true;
        true
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// Undo the most recent cell edit. Returns the reverted coordinate if any.
    pub fn undo(&mut self) -> Option<(usize, CellCoord, String)> {
        let entry = self.undo.pop()?;
        let key = (entry.sheet, entry.coord);
        let current = self.overrides.get(&key).cloned().unwrap_or_default();
        self.redo.push(UndoEntry {
            sheet: entry.sheet,
            coord: entry.coord,
            previous: current,
        });
        self.overrides.insert(key, entry.previous.clone());
        self.dirty = true;
        Some((entry.sheet, entry.coord, entry.previous))
    }

    /// Redo the most recently undone cell edit. Returns the re-applied coordinate if any.
    pub fn redo(&mut self) -> Option<(usize, CellCoord, String)> {
        let entry = self.redo.pop()?;
        let key = (entry.sheet, entry.coord);
        let current = self.overrides.get(&key).cloned().unwrap_or_default();
        self.undo.push(UndoEntry {
            sheet: entry.sheet,
            coord: entry.coord,
            previous: current,
        });
        self.overrides.insert(key, entry.previous.clone());
        self.dirty = true;
        Some((entry.sheet, entry.coord, entry.previous))
    }

    pub fn override_count(&self) -> usize {
        self.overrides.len()
    }
}

/// Serialize a 2D sheet of strings as RFC 4180 delimited text (comma, semicolon, or tab).
pub fn serialize_delimited(rows: &[Vec<String>], delimiter: char) -> String {
    let mut out = String::new();
    for (r_idx, row) in rows.iter().enumerate() {
        if r_idx > 0 {
            out.push('\n');
        }
        for (c_idx, cell) in row.iter().enumerate() {
            if c_idx > 0 {
                out.push(delimiter);
            }
            let needs_quotes = cell.contains(delimiter)
                || cell.contains('"')
                || cell.contains('\n')
                || cell.contains('\r');
            if needs_quotes {
                out.push('"');
                for ch in cell.chars() {
                    if ch == '"' {
                        out.push('"');
                    }
                    out.push(ch);
                }
                out.push('"');
            } else {
                out.push_str(cell);
            }
        }
    }
    if !rows.is_empty() {
        out.push('\n');
    }
    out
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
    fn serialize_delimited_handles_rfc4180_quoting() {
        let rows = vec![
            vec!["Name".into(), "Notes".into()],
            vec!["Widget".into(), "a, \"b\"\nc".into()],
        ];
        let csv = serialize_delimited(&rows, ',');
        assert_eq!(csv, "Name,Notes\nWidget,\"a, \"\"b\"\"\nc\"\n");

        let tsv = serialize_delimited(&rows, '\t');
        assert_eq!(tsv, "Name\tNotes\nWidget\t\"a, \"\"b\"\"\nc\"\n");
    }
}
