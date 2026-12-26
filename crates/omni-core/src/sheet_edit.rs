//! Pure, GPUI-free editable spreadsheet model with dirty tracking, undo,
//! and redo.

use std::collections::BTreeMap;

/// A single cell coordinate (0-indexed row, column).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct CellCoord {
    pub row: usize,
    pub col: usize,
}

/// One structural change (#529): real row/column insertion or deletion
/// over the sheet's used range, in used-range coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StructureOp {
    InsertRows { at: usize, count: usize },
    DeleteRows { at: usize, count: usize },
    InsertCols { at: usize, count: usize },
    DeleteCols { at: usize, count: usize },
}

impl StructureOp {
    /// Whether executing this op (forward) destroys content, so the host
    /// keeps a grid snapshot for the inverse.
    pub fn is_deletion(self) -> bool {
        matches!(
            self,
            StructureOp::DeleteRows { .. } | StructureOp::DeleteCols { .. }
        )
    }

    /// The op that puts every surviving cell back where it was.
    pub fn inverse(self) -> Self {
        match self {
            StructureOp::InsertRows { at, count } => StructureOp::DeleteRows { at, count },
            StructureOp::DeleteRows { at, count } => StructureOp::InsertRows { at, count },
            StructureOp::InsertCols { at, count } => StructureOp::DeleteCols { at, count },
            StructureOp::DeleteCols { at, count } => StructureOp::InsertCols { at, count },
        }
    }

    /// Where a cell lands after this op, or `None` when it is deleted.
    pub fn map(self, coord: CellCoord) -> Option<CellCoord> {
        let insert = |i: usize, at: usize, count: usize| if i >= at { i + count } else { i };
        let delete = |i: usize, at: usize, count: usize| {
            if i < at {
                Some(i)
            } else {
                (i >= at + count).then(|| i - count)
            }
        };
        let CellCoord { row, col } = coord;
        Some(match self {
            StructureOp::InsertRows { at, count } => CellCoord {
                row: insert(row, at, count),
                col,
            },
            StructureOp::DeleteRows { at, count } => CellCoord {
                row: delete(row, at, count)?,
                col,
            },
            StructureOp::InsertCols { at, count } => CellCoord {
                row,
                col: insert(col, at, count),
            },
            StructureOp::DeleteCols { at, count } => CellCoord {
                row,
                col: delete(col, at, count)?,
            },
        })
    }
}

type CellMap = BTreeMap<(usize, CellCoord), String>;

/// Move one sheet's keys through `op`, returning the entries it deleted.
fn shift_cells(map: &mut CellMap, sheet: usize, op: StructureOp) -> Vec<(CellCoord, String)> {
    let mut removed = Vec::new();
    for ((sh, coord), value) in std::mem::take(map) {
        if sh != sheet {
            map.insert((sh, coord), value);
        } else if let Some(moved) = op.map(coord) {
            map.insert((sh, moved), value);
        } else {
            removed.push((coord, value));
        }
    }
    removed
}

/// What one undo or redo step did (#527/#529): a single cell edit, or a
/// structural change the host must mirror onto its grid (applying the
/// inverse for an undo, the op forward for a redo).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditOutcome {
    Cell {
        sheet: usize,
        coord: CellCoord,
        previous: String,
    },
    Structure {
        sheet: usize,
        op: StructureOp,
    },
}

/// Undo entry recording the previous string value of a single cell.
#[derive(Clone, Debug, Eq, PartialEq)]
struct UndoEntry {
    sheet: usize,
    coord: CellCoord,
    previous: String,
    revision: u64,
}

/// A structural history step (#529): the op plus the overrides and
/// baselines a delete destroyed, restored on undo.
#[derive(Clone, Debug, Eq, PartialEq)]
struct StructEntry {
    sheet: usize,
    op: StructureOp,
    removed: Vec<(CellCoord, String)>,
    removed_baselines: Vec<(CellCoord, String)>,
    revision: u64,
}

/// One history step: a single-cell edit, a folded batch of edits (#527),
/// or a structural change (#529).
#[derive(Clone, Debug, Eq, PartialEq)]
enum UndoStep {
    Single(UndoEntry),
    Batch(Vec<UndoEntry>),
    Struct(StructEntry),
}

impl UndoStep {
    fn revision(&self) -> u64 {
        match self {
            UndoStep::Single(entry) => entry.revision,
            UndoStep::Batch(entries) => entries.first().map(|e| e.revision).unwrap_or_default(),
            UndoStep::Struct(entry) => entry.revision,
        }
    }
}

/// Editable overlays stored on top of an immutable baseline sheet snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct SheetEdits {
    baselines: CellMap,
    overrides: CellMap,
    undo: Vec<UndoStep>,
    redo: Vec<UndoStep>,
    /// The in-flight batch staging (#527): `set_cell` entries between
    /// `begin_batch` and `commit_batch` fold into one history step.
    batch: Option<Vec<UndoEntry>>,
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
        self.batch = None;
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
        let entry = UndoEntry {
            sheet,
            coord,
            previous: current,
            revision: self.revision,
        };
        if let Some(batch) = &mut self.batch {
            batch.push(entry);
        } else {
            self.undo.push(UndoStep::Single(entry));
            self.redo.clear();
        }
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

    /// Begin a batch (#527): every `set_cell` until
    /// [`SheetEdits::commit_batch`] folds into one undo and redo entry, so
    /// pasting a large block undoes as a single step. An already-open
    /// batch is extended, not restarted.
    pub fn begin_batch(&mut self) {
        if self.batch.is_none() {
            self.batch = Some(Vec::new());
        }
    }

    /// Close the batch: a non-empty batch becomes exactly one history
    /// step; an empty batch pushes nothing. Everyday single-cell edits
    /// outside a batch keep undoing one step each.
    pub fn commit_batch(&mut self) {
        if let Some(entries) = self.batch.take()
            && !entries.is_empty()
        {
            self.undo.push(UndoStep::Batch(entries));
            self.redo.clear();
        }
    }

    /// How many history steps exist (a folded batch counts once, #527).
    pub fn undo_step_count(&self) -> usize {
        self.undo.len()
    }

    /// Undo the most recent history step — one cell edit or one whole
    /// batch (#527). Returns the coordinate of the final entry reverted,
    /// if any.
    pub fn undo(&mut self) -> Option<EditOutcome> {
        let step = self.undo.pop()?;
        let restored = match &step {
            UndoStep::Single(entry) => {
                let key = (entry.sheet, entry.coord);
                let current = self.apply_value(key, entry.previous.clone());
                self.redo.push(UndoStep::Single(UndoEntry {
                    sheet: entry.sheet,
                    coord: entry.coord,
                    previous: current,
                    revision: self.revision,
                }));
                Some(EditOutcome::Cell {
                    sheet: entry.sheet,
                    coord: entry.coord,
                    previous: entry.previous.clone(),
                })
            }
            UndoStep::Batch(entries) => {
                let mut redo_entries = Vec::with_capacity(entries.len());
                let mut last = None;
                for entry in entries.iter().rev() {
                    let key = (entry.sheet, entry.coord);
                    let current = self.apply_value(key, entry.previous.clone());
                    redo_entries.push(UndoEntry {
                        sheet: entry.sheet,
                        coord: entry.coord,
                        previous: current,
                        revision: self.revision,
                    });
                    last = Some(EditOutcome::Cell {
                        sheet: entry.sheet,
                        coord: entry.coord,
                        previous: entry.previous.clone(),
                    });
                }
                redo_entries.reverse();
                self.redo.push(UndoStep::Batch(redo_entries));
                last
            }
            UndoStep::Struct(entry) => {
                self.unapply_structure(entry);
                // The redo recaptures the removed cells when it re-applies.
                self.redo.push(UndoStep::Struct(StructEntry {
                    sheet: entry.sheet,
                    op: entry.op,
                    removed: Vec::new(),
                    removed_baselines: Vec::new(),
                    revision: self.revision,
                }));
                Some(EditOutcome::Structure {
                    sheet: entry.sheet,
                    op: entry.op,
                })
            }
        };
        self.revision = step.revision();
        restored
    }

    /// Redo the most recently undone history step with matching
    /// granularity (#527). Returns the coordinate of the final entry
    /// re-applied, if any.
    pub fn redo(&mut self) -> Option<EditOutcome> {
        let step = self.redo.pop()?;
        let reapplied = match &step {
            UndoStep::Single(entry) => {
                let key = (entry.sheet, entry.coord);
                let current = self.apply_value(key, entry.previous.clone());
                self.undo.push(UndoStep::Single(UndoEntry {
                    sheet: entry.sheet,
                    coord: entry.coord,
                    previous: current,
                    revision: self.revision,
                }));
                Some(EditOutcome::Cell {
                    sheet: entry.sheet,
                    coord: entry.coord,
                    previous: entry.previous.clone(),
                })
            }
            UndoStep::Batch(entries) => {
                let mut undo_entries = Vec::with_capacity(entries.len());
                let mut last = None;
                for entry in entries {
                    let key = (entry.sheet, entry.coord);
                    let current = self.apply_value(key, entry.previous.clone());
                    undo_entries.push(UndoEntry {
                        sheet: entry.sheet,
                        coord: entry.coord,
                        previous: current,
                        revision: self.revision,
                    });
                    last = Some(EditOutcome::Cell {
                        sheet: entry.sheet,
                        coord: entry.coord,
                        previous: entry.previous.clone(),
                    });
                }
                self.undo.push(UndoStep::Batch(undo_entries));
                last
            }
            UndoStep::Struct(entry) => {
                // Re-apply forward without touching the rest of the redo
                // stack; the removed cells are recaptured live.
                self.shift_structure(entry.sheet, entry.op);
                Some(EditOutcome::Structure {
                    sheet: entry.sheet,
                    op: entry.op,
                })
            }
        };
        self.revision = step.revision();
        reapplied
    }

    /// Apply a structural op (#529): overlays in deleted bands are
    /// captured, keys past the boundary shift, and one history entry is
    /// recorded.
    pub fn apply_structure(&mut self, sheet: usize, op: StructureOp) {
        self.shift_structure(sheet, op);
        self.redo.clear();
        self.advance_revision();
    }

    fn shift_structure(&mut self, sheet: usize, op: StructureOp) {
        let removed = shift_cells(&mut self.overrides, sheet, op);
        let removed_baselines = shift_cells(&mut self.baselines, sheet, op);
        self.undo.push(UndoStep::Struct(StructEntry {
            sheet,
            op,
            removed,
            removed_baselines,
            revision: self.revision,
        }));
    }

    /// The inverse shift of a structural step (undo, #529): inserts shrink
    /// back, deletes regrow and restore their captured cells.
    fn unapply_structure(&mut self, entry: &StructEntry) {
        for (map, removed) in [
            (&mut self.overrides, &entry.removed),
            (&mut self.baselines, &entry.removed_baselines),
        ] {
            shift_cells(map, entry.sheet, entry.op.inverse());
            for (coord, value) in removed {
                map.insert((entry.sheet, *coord), value.clone());
            }
        }
    }

    pub fn override_count(&self) -> usize {
        self.overrides.len()
    }
}

/// Per-column viewer widths (#528). Logical (zoom-independent) units;
/// bounds keep a dragged or autofit column sane. Runtime state: widths
/// reset to the default when a sheet reopens and never persist.
#[derive(Clone, Debug, PartialEq)]
pub struct ColumnWidths {
    widths: Vec<f64>,
    /// `starts[c]` is the sum of the widths before `c`, one entry longer
    /// than `widths`: scrolling math stays constant-time on wide sheets.
    starts: Vec<f64>,
    default_width: f64,
}

pub const SHEET_COL_MIN_WIDTH: f64 = 40.0;
pub const SHEET_COL_MAX_WIDTH: f64 = 400.0;

impl ColumnWidths {
    pub fn new(count: usize, default_width: f64) -> Self {
        let mut this = Self {
            widths: vec![default_width; count],
            starts: Vec::new(),
            default_width,
        };
        this.index();
        this
    }

    fn index(&mut self) {
        self.starts.clear();
        self.starts.push(0.0);
        let mut x = 0.0;
        for w in &self.widths {
            x += w;
            self.starts.push(x);
        }
    }

    pub fn default_width(&self) -> f64 {
        self.default_width
    }

    /// The width of `col`; columns past the materialized list use the
    /// default.
    pub fn width(&self, col: usize) -> f64 {
        self.widths.get(col).copied().unwrap_or(self.default_width)
    }

    /// Drag-resize a column, clamped to the sane bounds. Columns past the
    /// list extend it.
    pub fn resize(&mut self, col: usize, width: f64) {
        let width = width.clamp(SHEET_COL_MIN_WIDTH, SHEET_COL_MAX_WIDTH);
        if col >= self.widths.len() {
            self.widths.resize(col + 1, self.default_width);
        }
        self.widths[col] = width;
        self.index();
    }

    /// Autofit a column to its content width, clamped to the same bounds.
    pub fn autofit(&mut self, col: usize, content_width: f64) {
        self.resize(col, content_width);
    }

    /// Every column back to the default (a sheet reopen, #528).
    pub fn reset(&mut self) {
        for w in &mut self.widths {
            *w = self.default_width;
        }
        self.index();
    }

    /// Insert default-width columns at `at` (structure changes, #529).
    pub fn insert_columns(&mut self, at: usize, count: usize) {
        let at = at.min(self.widths.len());
        self.widths
            .splice(at..at, std::iter::repeat_n(self.default_width, count));
        self.index();
    }

    /// Drop the widths of deleted columns (structure changes, #529).
    pub fn remove_columns(&mut self, at: usize, count: usize) {
        let len = self.widths.len();
        self.widths.drain(at.min(len)..(at + count).min(len));
        self.index();
    }

    /// Content width of columns `range`, for layout and scrolling math.
    pub fn span(&self, range: impl Iterator<Item = usize>) -> f64 {
        range.map(|c| self.width(c)).sum()
    }

    pub fn total(&self, cols: usize) -> f64 {
        let known = cols.min(self.widths.len());
        self.starts[known] + (cols - known) as f64 * self.default_width
    }

    /// The content-space x where column `col` starts.
    pub fn x_before(&self, col: usize) -> f64 {
        self.total(col)
    }

    /// The column at content-space `x`, or `None` before the first column
    /// and past the last one.
    pub fn col_at(&self, x: f64, cols: usize) -> Option<usize> {
        if x < 0.0 || x >= self.total(cols) {
            return None;
        }
        let known = cols.min(self.widths.len());
        let past = self.starts[..=known].partition_point(|&start| start <= x);
        Some(if past <= known {
            past - 1
        } else {
            (known + ((x - self.starts[known]) / self.default_width) as usize).min(cols - 1)
        })
    }
}

#[cfg(test)]
mod column_width_tests {
    use super::*;

    #[test]
    fn widths_resize_clamped_and_default_past_the_list() {
        let mut widths = ColumnWidths::new(3, 72.0);
        assert_eq!(widths.width(0), 72.0);
        widths.resize(1, 300.0);
        assert_eq!(widths.width(1), 300.0);
        widths.resize(2, 1.0);
        assert_eq!(
            widths.width(2),
            SHEET_COL_MIN_WIDTH,
            "drag clamps at the minimum"
        );
        widths.resize(0, 10_000.0);
        assert_eq!(
            widths.width(0),
            SHEET_COL_MAX_WIDTH,
            "drag clamps at the maximum"
        );
        // A column never touched (or beyond the sheet) stays at the default.
        assert_eq!(widths.width(5), 72.0);
        widths.resize(5, 120.0);
        assert_eq!(widths.width(5), 120.0, "resizing extends the list");
    }

    #[test]
    fn autofit_respects_bounds_and_reset_restores_defaults() {
        let mut widths = ColumnWidths::new(2, 72.0);
        widths.autofit(0, 250.0);
        assert_eq!(widths.width(0), 250.0);
        widths.autofit(0, 2.0);
        assert_eq!(widths.width(0), SHEET_COL_MIN_WIDTH);
        widths.autofit(0, 100.0);
        widths.resize(1, 400.0);
        widths.reset();
        assert_eq!(widths.width(0), 72.0);
        assert_eq!(widths.width(1), 72.0);
    }

    #[test]
    fn offsets_columns_at_and_totals_track_widths() {
        let mut widths = ColumnWidths::new(3, 72.0);
        widths.resize(0, 100.0);
        assert_eq!(widths.x_before(1), 100.0);
        assert_eq!(widths.x_before(2), 172.0);
        assert_eq!(widths.total(3), 244.0);
        assert_eq!(widths.col_at(50.0, 3), Some(0));
        assert_eq!(widths.col_at(150.0, 3), Some(1));
        assert_eq!(widths.col_at(200.0, 3), Some(2));
        assert_eq!(widths.col_at(244.0, 3), None, "past the last column");
        assert_eq!(widths.col_at(-1.0, 3), None);
        assert_eq!(widths.col_at(250.0, 4), Some(3), "past the list");
        // Structural changes carry each width with its column.
        widths.insert_columns(0, 1);
        assert_eq!((widths.width(0), widths.width(1)), (72.0, 100.0));
        widths.remove_columns(0, 1);
        assert_eq!(widths.width(0), 100.0);
        assert_eq!(widths.total(3), 244.0);
    }
}

/// The typed sort key a cell value classifies into (#525). Numbers order
/// numerically, ISO-8601 dates chronologically, everything else as
/// case-insensitive text; mixed-type columns order numbers before dates
/// before strings.
#[derive(Clone, Debug, PartialEq)]
enum SortKey {
    Number(f64),
    /// `(year, month, day, hour, minute, second)` — tuple order is
    /// chronological order.
    Date((i32, u32, u32, u32, u32, u32)),
    /// Lowercased text so `apple` and `Apple` compare equal.
    Text(String),
}

fn kind_rank(key: &SortKey) -> u8 {
    match key {
        SortKey::Number(_) => 0,
        SortKey::Date(..) => 1,
        SortKey::Text(_) => 2,
    }
}

fn compare_keys(a: &SortKey, b: &SortKey) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (a, b) {
        (SortKey::Number(x), SortKey::Number(y)) => x.partial_cmp(y).unwrap_or(Ordering::Equal),
        (SortKey::Date(x), SortKey::Date(y)) => x.cmp(y),
        (SortKey::Text(x), SortKey::Text(y)) => x.cmp(y),
        _ => kind_rank(a).cmp(&kind_rank(b)),
    }
}

/// Byte-level ASCII case-insensitive substring check for a short haystack
/// (`haystack.len() < 32`) where `needle_lower` is already lowercased ASCII
/// bytes and `1 <= needle_lower.len() <= haystack.len()`.
#[inline]
fn contains_ignore_ascii_case_short(
    haystack: &[u8],
    needle_lower: &[u8],
    first_lower: u8,
    same_case: bool,
) -> bool {
    let n = needle_lower.len();
    let limit = haystack.len() - n;
    if same_case {
        for i in 0..=limit {
            if haystack[i] == first_lower
                && (n == 1
                    || haystack[i + 1..i + n]
                        .iter()
                        .zip(&needle_lower[1..])
                        .all(|(&h, &nl)| h.to_ascii_lowercase() == nl))
            {
                return true;
            }
        }
    } else {
        for i in 0..=limit {
            if (haystack[i] | 0x20) == first_lower
                && (n == 1
                    || haystack[i + 1..i + n]
                        .iter()
                        .zip(&needle_lower[1..])
                        .all(|(&h, &nl)| h.to_ascii_lowercase() == nl))
            {
                return true;
            }
        }
    }
    false
}

/// Zero-allocation ASCII case-insensitive substring check where `needle_lower`
/// is already lowercased ASCII bytes, using `memchr` for longer haystacks.
#[inline]
fn contains_ignore_ascii_case_long(
    haystack: &[u8],
    needle_lower: &[u8],
    first_lower: u8,
    first_upper: u8,
    same_case: bool,
) -> bool {
    let n = needle_lower.len();
    if n == 1 {
        return if same_case {
            memchr::memchr(first_lower, haystack).is_some()
        } else {
            memchr::memchr2(first_lower, first_upper, haystack).is_some()
        };
    }
    let limit = haystack.len() - n;
    let mut pos = 0;
    while pos <= limit {
        let slice = &haystack[pos..=limit];
        let found = if same_case {
            memchr::memchr(first_lower, slice)
        } else {
            memchr::memchr2(first_lower, first_upper, slice)
        };
        let Some(rel) = found else {
            return false;
        };
        let at = pos + rel;
        if haystack[at + 1..at + n]
            .iter()
            .zip(&needle_lower[1..])
            .all(|(&h, &nl)| h.to_ascii_lowercase() == nl)
        {
            return true;
        }
        pos = at + 1;
    }
    false
}

/// Zero-allocation ASCII case-insensitive substring check where `needle_lower`
/// is already lowercased ASCII bytes.
fn contains_ignore_ascii_case(haystack: &[u8], needle_lower: &[u8]) -> bool {
    let n = needle_lower.len();
    if n == 0 {
        return true;
    }
    if haystack.len() < n {
        return false;
    }
    let first_lower = needle_lower[0];
    let first_upper = first_lower.to_ascii_uppercase();
    let same_case = first_lower == first_upper;
    if haystack.len() < 32 {
        contains_ignore_ascii_case_short(haystack, needle_lower, first_lower, same_case)
    } else {
        contains_ignore_ascii_case_long(haystack, needle_lower, first_lower, first_upper, same_case)
    }
}

/// Parse a finite `f64`, rejecting strings that cannot start one before
/// invoking `str::parse`.
fn parse_finite_f64(trimmed: &str) -> Option<f64> {
    let first = *trimmed.as_bytes().first()?;
    if !(first.is_ascii_digit() || matches!(first, b'-' | b'+' | b'.')) {
        return None;
    }
    trimmed.parse::<f64>().ok().filter(|n| n.is_finite())
}

/// Whether `value` is an ISO-8601 date or timestamp, the form dates show in.
pub fn is_iso_date(value: &str) -> bool {
    parse_iso_date(value).is_some()
}

/// Parse an ISO-8601 timestamp into its `(y, m, d, h, min, s)` components.
/// Accepts `YYYY-MM-DD`, optionally followed by `T` or a single space and
/// `HH:MM` / `HH:MM:SS` (fractional seconds and a trailing `Z` are
/// tolerated), with zero-padding optional on every field.
fn parse_iso_date(value: &str) -> Option<(i32, u32, u32, u32, u32, u32)> {
    let value = value.trim();
    if !value.as_bytes().contains(&b'-') {
        return None;
    }
    let (date_part, time_part) = match value.split_once(['T', ' ']) {
        Some((d, t)) => (d, Some(t)),
        None => (value, None),
    };
    let mut date_bits = date_part.split('-');
    let year: i32 = date_bits.next()?.parse().ok()?;
    let month: u32 = date_bits.next()?.parse().ok()?;
    let day: u32 = date_bits.next()?.parse().ok()?;
    if date_bits.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let (hour, minute, second) = match time_part {
        None => (0, 0, 0),
        Some(t) => {
            let t = t.strip_suffix('Z').unwrap_or(t);
            let t = t.split('.').next().unwrap_or(t);
            let mut bits = t.split(':');
            let hour: u32 = bits.next()?.parse().ok()?;
            let minute: u32 = bits.next()?.parse().ok()?;
            let second: u32 = bits.next().and_then(|s| s.parse().ok()).unwrap_or(0);
            if bits.next().is_some() || hour > 23 || minute > 59 || second > 60 {
                return None;
            }
            (hour, minute, second)
        }
    };
    Some((year, month, day, hour, minute, second))
}

/// Classify a cell value for sorting: a finite number when it parses as
/// one, an ISO-8601 timestamp when it parses as one, else text.
fn sort_key(value: &str) -> SortKey {
    let trimmed = value.trim();
    if let Some(n) = parse_finite_f64(trimmed) {
        return SortKey::Number(n);
    }
    if let Some((y, m, d, h, min, s)) = parse_iso_date(trimmed) {
        return SortKey::Date((y, m, d, h, min, s));
    }
    SortKey::Text(trimmed.to_lowercase())
}

/// Borrowed sort key for `visible_order`, avoiding heap allocation for ASCII
/// text cells.
enum SortKeyRef<'a> {
    Number(f64),
    Date((i32, u32, u32, u32, u32, u32)),
    AsciiText(&'a str),
    Text(String),
}

impl SortKeyRef<'_> {
    fn kind_rank(&self) -> u8 {
        match self {
            SortKeyRef::Number(_) => 0,
            SortKeyRef::Date(..) => 1,
            SortKeyRef::AsciiText(_) | SortKeyRef::Text(_) => 2,
        }
    }
}

fn sort_key_ref(value: &str) -> SortKeyRef<'_> {
    let trimmed = value.trim();
    if let Some(n) = parse_finite_f64(trimmed) {
        return SortKeyRef::Number(n);
    }
    if let Some(date) = parse_iso_date(trimmed) {
        return SortKeyRef::Date(date);
    }
    if trimmed.is_ascii() {
        SortKeyRef::AsciiText(trimmed)
    } else {
        SortKeyRef::Text(trimmed.to_lowercase())
    }
}

fn compare_key_refs(a: &SortKeyRef<'_>, b: &SortKeyRef<'_>) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (a, b) {
        (SortKeyRef::Number(x), SortKeyRef::Number(y)) => {
            x.partial_cmp(y).unwrap_or(Ordering::Equal)
        }
        (SortKeyRef::Date(x), SortKeyRef::Date(y)) => x.cmp(y),
        (SortKeyRef::AsciiText(x), SortKeyRef::AsciiText(y)) => x
            .bytes()
            .map(|b| b.to_ascii_lowercase())
            .cmp(y.bytes().map(|b| b.to_ascii_lowercase())),
        (SortKeyRef::AsciiText(x), SortKeyRef::Text(y)) => x
            .bytes()
            .map(|b| char::from(b.to_ascii_lowercase()))
            .cmp(y.chars()),
        (SortKeyRef::Text(x), SortKeyRef::AsciiText(y)) => x
            .chars()
            .cmp(y.bytes().map(|b| char::from(b.to_ascii_lowercase()))),
        (SortKeyRef::Text(x), SortKeyRef::Text(y)) => x.cmp(y),
        _ => a.kind_rank().cmp(&b.kind_rank()),
    }
}

/// The typed comparison feeding the sort selection (#525): numbers order
/// numerically, ISO-8601 dates chronologically, other text
/// case-insensitively, and a mixed column orders numbers before dates
/// before strings. Equal keys (case-insensitive text ties) return
/// `Equal` so the caller's stable sort preserves row order.
pub fn typed_compare(a: &str, b: &str) -> std::cmp::Ordering {
    compare_keys(&sort_key(a), &sort_key(b))
}

/// One header click's sort decision (#525): a click on a new column sorts
/// ascending by it, a click on the already-sorted column reverses the
/// direction, so flipping a sort is one click.
pub fn header_sort_toggle(current: Option<(usize, bool)>, col: usize) -> Option<(usize, bool)> {
    match current {
        Some((c, desc)) if c == col => Some((col, !desc)),
        _ => Some((col, false)),
    }
}

/// A per-column filter comparison operator (#526).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilterOp {
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
}

impl FilterOp {
    /// The operator's display glyph (the palette the Tools panel cycles).
    pub fn glyph(self) -> &'static str {
        match self {
            FilterOp::Lt => "<",
            FilterOp::Le => "≤",
            FilterOp::Gt => ">",
            FilterOp::Ge => "≥",
            FilterOp::Eq => "=",
        }
    }

    fn verdict(self, cell: &FilterValue, operand: &FilterValue) -> bool {
        match (cell, operand) {
            (FilterValue::Number(x), FilterValue::Number(y)) => match self {
                FilterOp::Lt => x < y,
                FilterOp::Le => x <= y,
                FilterOp::Gt => x > y,
                FilterOp::Ge => x >= y,
                FilterOp::Eq => x == y,
            },
            (FilterValue::Date(x), FilterValue::Date(y)) => match self {
                FilterOp::Lt => x < y,
                FilterOp::Le => x <= y,
                FilterOp::Gt => x > y,
                FilterOp::Ge => x >= y,
                FilterOp::Eq => x == y,
            },
            // Type mismatch (e.g. `> 100` against a text cell): the row is
            // not a match, like a spreadsheet's typed filter.
            _ => false,
        }
    }
}

/// The parsed type of a filter operand or cell value (#526): a finite
/// number, an ISO-8601 timestamp, or text (the case-insensitive substring
/// fallback).
#[derive(Clone, Debug, PartialEq)]
enum FilterValue {
    Number(f64),
    Date((i32, u32, u32, u32, u32, u32)),
    Text(String),
}

fn filter_value(value: &str) -> FilterValue {
    let trimmed = value.trim();
    if let Some(n) = parse_finite_f64(trimmed) {
        return FilterValue::Number(n);
    }
    if let Some(date) = parse_iso_date(trimmed) {
        return FilterValue::Date(date);
    }
    FilterValue::Text(trimmed.to_owned())
}

enum PreparedFilter {
    Text {
        col: usize,
        needle_lower: String,
        is_ascii: bool,
    },
    Typed {
        col: usize,
        op: FilterOp,
        operand: FilterValue,
    },
}

impl PreparedFilter {
    fn from_filter(filter: &SheetFilter) -> Self {
        match filter_value(&filter.operand) {
            FilterValue::Text(operand) => {
                let needle_lower = operand.to_lowercase();
                let is_ascii = needle_lower.is_ascii();
                Self::Text {
                    col: filter.col,
                    needle_lower,
                    is_ascii,
                }
            }
            operand => Self::Typed {
                col: filter.col,
                op: filter.op,
                operand,
            },
        }
    }

    fn matches(&self, value: &str) -> bool {
        match self {
            PreparedFilter::Text {
                needle_lower,
                is_ascii,
                ..
            } => {
                if *is_ascii && value.is_ascii() {
                    contains_ignore_ascii_case(value.as_bytes(), needle_lower.as_bytes())
                } else {
                    value.to_lowercase().contains(needle_lower.as_str())
                }
            }
            PreparedFilter::Typed { op, operand, .. } => op.verdict(&filter_value(value), operand),
        }
    }

    fn col(&self) -> usize {
        match self {
            PreparedFilter::Text { col, .. } | PreparedFilter::Typed { col, .. } => *col,
        }
    }
}

/// One per-column predicate (#526).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SheetFilter {
    pub col: usize,
    pub op: FilterOp,
    pub operand: String,
}

impl SheetFilter {
    /// The chip label shown above the grid, e.g. `Qty > 100`.
    pub fn chip_label(&self, column_label: impl Fn(usize) -> String) -> String {
        format!(
            "{} {} {}",
            column_label(self.col),
            self.op.glyph(),
            self.operand.trim()
        )
    }

    /// The type-aware verdict for one cell value.
    pub fn matches_value(&self, value: &str) -> bool {
        match filter_value(&self.operand) {
            // Substring fallback: only "contains" is meaningful, whatever
            // the operator glyph says and whatever type the cell has.
            FilterValue::Text(operand) => {
                let needle = operand.to_lowercase();
                if needle.is_ascii() && value.is_ascii() {
                    contains_ignore_ascii_case(value.as_bytes(), needle.as_bytes())
                } else {
                    value.to_lowercase().contains(&needle)
                }
            }
            operand => self.op.verdict(&filter_value(value), &operand),
        }
    }
}

/// The ordered per-column predicate list for one sheet (#526). All active
/// predicates apply together; filters are viewer runtime state and never
/// persist.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SheetFilters {
    predicates: Vec<SheetFilter>,
}

impl SheetFilters {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.predicates.is_empty()
    }

    pub fn len(&self) -> usize {
        self.predicates.len()
    }

    pub fn predicates(&self) -> &[SheetFilter] {
        &self.predicates
    }

    /// Append a predicate. An identical predicate is not duplicated.
    pub fn add(&mut self, filter: SheetFilter) {
        if !self.predicates.contains(&filter) {
            self.predicates.push(filter);
        }
    }

    /// Edit the predicate at `index` in place, keeping its position.
    pub fn replace(&mut self, index: usize, filter: SheetFilter) {
        if let Some(slot) = self.predicates.get_mut(index) {
            *slot = filter;
        }
    }

    /// Remove the predicate at `index`; out-of-range is a no-op.
    pub fn remove(&mut self, index: usize) {
        if index < self.predicates.len() {
            self.predicates.remove(index);
        }
    }

    /// Drop predicates bound to the removed columns and shift columns after
    /// them left (structure changes, #529).
    pub fn remove_columns(&mut self, col: usize, count: usize) {
        self.predicates
            .retain(|f| f.col < col || f.col >= col + count);
        for f in &mut self.predicates {
            if f.col >= col {
                f.col = f.col.saturating_sub(count);
            }
        }
    }

    /// Shift columns at or after `at` right (structure changes, #529).
    pub fn insert_columns(&mut self, at: usize, count: usize) {
        for f in &mut self.predicates {
            if f.col >= at {
                f.col += count;
            }
        }
    }

    /// Whether a row satisfies every predicate, compared over effective
    /// cell values (unsaved edits included) via the `value` accessor.
    pub fn matches<'a>(&self, value: impl Fn(usize) -> &'a str) -> bool {
        self.predicates
            .iter()
            .all(|f| f.matches_value(value(f.col)))
    }
}

/// Visual rows refer back to immutable source indices. Filtering consumes
/// the per-column typed predicates (#526) over effective values; sorting
/// is stable and typed (#525) — numbers numerically, ISO-8601 dates
/// chronologically, other text case-insensitively — preserving identifiers
/// and the optional first header row.
pub fn visible_order<'a>(
    rows: usize,
    cols: usize,
    header: bool,
    filters: &SheetFilters,
    sort: Option<(usize, bool)>,
    value: impl Fn(usize, usize) -> &'a str,
) -> Vec<usize> {
    let mut order = if filters.is_empty() {
        (0..rows).collect()
    } else {
        let prepared: Vec<PreparedFilter> = filters
            .predicates()
            .iter()
            .map(PreparedFilter::from_filter)
            .collect();
        let mut order = Vec::with_capacity(rows);
        for r in 0..rows {
            if (header && r == 0) || prepared.iter().all(|f| f.matches(value(r, f.col()))) {
                order.push(r);
            }
        }
        order
    };
    if let Some((c, desc)) = sort.filter(|(c, _)| *c < cols) {
        let first = usize::from(header && rows != 0);
        // Classify each cell once, avoiding heap allocations for ASCII text.
        let mut keyed = Vec::with_capacity(order.len() - first);
        for &r in &order[first..] {
            keyed.push((sort_key_ref(value(r, c)), r));
        }
        keyed.sort_unstable_by(|(a, ra), (b, rb)| {
            let result = compare_key_refs(a, b);
            let result = if desc { result.reverse() } else { result };
            result.then_with(|| ra.cmp(rb))
        });
        for (slot, (_, r)) in order[first..].iter_mut().zip(keyed) {
            *slot = r;
        }
    }
    order
}

/// The flat visual indices of every visible cell matching `query`
/// (case-insensitive substring over the closure's effective values,
/// #530). Order is reading order so stepping moves naturally.
pub fn find_matches<'a>(
    order: &[usize],
    cols: usize,
    query: &str,
    value: impl Fn(usize, usize) -> &'a str,
) -> Vec<usize> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let needle = trimmed.to_lowercase();
    let needle_bytes = needle.as_bytes();
    let needle_is_ascii = needle.is_ascii();
    let mut out = Vec::new();
    if needle_is_ascii {
        let n = needle_bytes.len();
        let first_lower = needle_bytes[0];
        let first_upper = first_lower.to_ascii_uppercase();
        let same_case = first_lower == first_upper;
        // Only U+0130 ('İ') and U+212A ('K') lowercase to ASCII bytes ('i', 'k').
        let needs_ascii_check = memchr::memchr2(b'i', b'k', needle_bytes).is_some();
        for (visual, &row) in order.iter().enumerate() {
            let row_base = visual * cols;
            for col in 0..cols {
                let cell = value(row, col);
                let bytes = cell.as_bytes();
                let matched = if needs_ascii_check && !bytes.is_ascii() {
                    cell.to_lowercase().contains(&needle)
                } else if bytes.len() < n {
                    false
                } else if bytes.len() < 32 {
                    contains_ignore_ascii_case_short(bytes, needle_bytes, first_lower, same_case)
                } else {
                    contains_ignore_ascii_case_long(
                        bytes,
                        needle_bytes,
                        first_lower,
                        first_upper,
                        same_case,
                    )
                };
                if matched {
                    out.push(row_base + col);
                }
            }
        }
    } else {
        for (visual, &row) in order.iter().enumerate() {
            let row_base = visual * cols;
            for col in 0..cols {
                if value(row, col).to_lowercase().contains(&needle) {
                    out.push(row_base + col);
                }
            }
        }
    }
    out
}

/// Step the current match flat index forward or backward, wrapping at
/// both ends so the search never dead-ends (#530). `current` is the
/// selection's flat index; a non-match selection lands on the nearest
/// match after (or before) it.
pub fn step_match(matches: &[usize], current: Option<usize>, forward: bool) -> Option<usize> {
    if matches.is_empty() {
        return None;
    }
    let Some(current) = current else {
        return Some(matches[0]);
    };
    let idx = match matches.binary_search(&current) {
        Ok(i) => i,
        Err(i) => i,
    };
    Some(if forward {
        // First match strictly after `current`, wrapping to the first hit.
        if idx < matches.len() && matches[idx] == current {
            if idx + 1 < matches.len() {
                matches[idx + 1]
            } else {
                matches[0]
            }
        } else if idx < matches.len() {
            matches[idx]
        } else {
            matches[0]
        }
    } else {
        // Last match strictly before `current`, wrapping to the last hit.
        if idx > 0 && matches[idx.saturating_sub(1)] < current {
            matches[idx - 1]
        } else {
            matches[matches.len() - 1]
        }
    })
}

/// Parse a `B412`-style address into absolute zero-based `(row, col)`
/// (#531). Case-insensitive; `None` for anything else.
pub fn parse_cell_address(text: &str) -> Option<(u32, u32)> {
    let text = text.trim();
    let split = text.find(|c: char| !c.is_ascii_alphabetic())?;
    let (letters, digits) = text.split_at(split);
    if letters.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let col = letters.bytes().try_fold(0u32, |acc, b| {
        acc.checked_mul(26)?
            .checked_add(u32::from(b.to_ascii_uppercase() - b'A') + 1)
    })?;
    let row: u32 = digits.parse().ok()?;
    Some((row.checked_sub(1)?, col - 1))
}

/// Where a go-to lands (#531): the absolute `address` clamped into the used
/// range starting at `start`, as `(visual_row, col)` in used-range terms.
/// Rows are addressed by their source number, matching the gutter; a row
/// hidden by filters resolves to the nearest visible source row.
pub fn go_to_target(
    order: &[usize],
    start: (u32, u32),
    rows: usize,
    cols: usize,
    address: (u32, u32),
) -> Option<(usize, usize)> {
    if rows == 0 || cols == 0 {
        return None;
    }
    let row = (address.0.saturating_sub(start.0) as usize).min(rows - 1);
    let col = (address.1.saturating_sub(start.1) as usize).min(cols - 1);
    let (visual, _) = order
        .iter()
        .enumerate()
        .min_by_key(|(_, source)| source.abs_diff(row))?;
    Some((visual, col))
}

/// Which surface hosts the shared edit session (#419). Host is session
/// state, not a separate edit: swapping re-hosts the same draft, so the
/// per-target input entity — and with it the per-cell text undo — never
/// restarts mid-edit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditHost {
    /// The in-cell overlay input.
    Cell,
    /// The formula-bar slot in the edit bar.
    FormulaBar,
}

/// One in-flight inline cell edit (#417). The GPUI host owns the focused
/// input; this session owns the decision: what the keystroke seeded, what
/// commit writes back through `SheetEdits::set_cell` (the only write path),
/// and what a cancel restores. The formula bar and the cell overlay are two
/// hosts of one session (#419): [`CellEditSession::rehost`] swaps between
/// them, and a commit from either host is indistinguishable in `SheetEdits`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CellEditSession {
    sheet: usize,
    row: usize,
    col: usize,
    original: String,
    draft: String,
    host: EditHost,
    /// The seed is the raw cell source (formula text, #419) rather than the
    /// displayed value. An untouched commit of such a seed would overwrite
    /// the cached result with the literal formula text, so
    /// [`CellEditSession::unchanged_raw_commit`] flags it as a no-op
    /// instead. Rehosting keeps the flag: both hosts share one semantics.
    raw_seed: bool,
}

/// Where the selection goes after a commit lands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommitMove {
    /// Enter: the next visual row, same column.
    Down,
    /// Tab: the next column, wrapping to the next visual row's first cell.
    Right,
}

impl CellEditSession {
    /// Type-to-edit start: the keystroke replaces the cell content. The
    /// session opens in the cell overlay; [`CellEditSession::rehost`]
    /// moves it to the formula bar.
    pub fn seeded(sheet: usize, row: usize, col: usize, current: &str, seed: char) -> Self {
        Self {
            sheet,
            row,
            col,
            original: current.to_owned(),
            draft: seed.to_string(),
            host: EditHost::Cell,
            raw_seed: false,
        }
    }

    /// Double-click starts with the current effective value, including unsaved edits.
    pub fn preserved(sheet: usize, row: usize, col: usize, current: &str) -> Self {
        Self {
            sheet,
            row,
            col,
            original: current.to_owned(),
            draft: current.to_owned(),
            host: EditHost::Cell,
            raw_seed: false,
        }
    }

    /// The formula bar's fresh session (#419): like
    /// [`CellEditSession::preserved`], but seeded with the raw cell source
    /// — formula text when the cell has one, else the effective value. An
    /// untouched commit stays a no-op; see
    /// [`CellEditSession::unchanged_raw_commit`].
    pub fn preserved_raw(sheet: usize, row: usize, col: usize, current: &str) -> Self {
        Self {
            sheet,
            row,
            col,
            original: current.to_owned(),
            draft: current.to_owned(),
            host: EditHost::Cell,
            raw_seed: true,
        }
    }

    /// Whether committing now would change the cell.
    pub fn is_changed(&self) -> bool {
        self.draft != self.original
    }

    /// The `(sheet, row, col)` the edit is bound to, for the host's
    /// per-target input bookkeeping.
    pub fn target(&self) -> (usize, usize, usize) {
        (self.sheet, self.row, self.col)
    }

    /// Which surface currently hosts the edit (#419).
    pub fn host(&self) -> EditHost {
        self.host
    }

    /// Swap the hosting surface (#419): the draft, the original and the
    /// target all stay exactly as they are — the single per-target input
    /// entity simply re-hosts, which is what keeps text undo from
    /// restarting (fresh inputs are reserved for new cells only).
    pub fn rehost(&mut self, host: EditHost) {
        self.host = host;
    }

    /// Whether committing the current state would only echo the raw seed
    /// back over the cell (#419): the session was seeded from the raw cell
    /// source, the draft is untouched, and that source differs from the
    /// baseline display text — i.e. a formula cell whose cached result the
    /// literal formula text would overwrite. The host treats this as a
    /// cancel-equivalent (no write, no dirty, no undo entry); any actual
    /// typing keeps the literal text as the commit. Host-independent:
    /// rehosting keeps the verdict, so both hosts commit identically.
    pub fn unchanged_raw_commit(&self, baseline: &str) -> bool {
        self.raw_seed && self.draft == self.original && self.original != baseline
    }

    pub fn draft(&self) -> &str {
        &self.draft
    }

    /// The pre-edit value a cancel restores.
    pub fn original(&self) -> &str {
        &self.original
    }

    /// The host syncs the focused input's live text into the session.
    pub fn set_draft(&mut self, draft: String) {
        self.draft = draft;
    }

    /// Commit decision: the target plus the value the host writes through
    /// `SheetEdits::set_cell`.
    pub fn commit(self) -> (usize, usize, usize, String) {
        let Self {
            sheet,
            row,
            col,
            draft,
            ..
        } = self;
        (sheet, row, col, draft)
    }

    /// Cancel decision: the target plus the pre-edit value. The host never
    /// wrote the draft, so restoring is the absence of a write.
    pub fn cancel(self) -> (usize, usize, usize, String) {
        let Self {
            sheet,
            row,
            col,
            original,
            ..
        } = self;
        (sheet, row, col, original)
    }
}

/// Resolve the post-commit movement through the sorted/filtered visual
/// order so Enter/Tab land on the correct source cell. Returns
/// `(visual_row, source_row, col)` of the next target, or `None` at the
/// grid edge (last row, or last cell of the last row).
pub fn commit_move(
    order: &[usize],
    source_row: usize,
    col: usize,
    cols: usize,
    direction: CommitMove,
) -> Option<(usize, usize, usize)> {
    let visual = order.iter().position(|&r| r == source_row)?;
    match direction {
        CommitMove::Down => {
            let next = *order.get(visual + 1)?;
            Some((visual + 1, next, col))
        }
        CommitMove::Right => {
            if col + 1 < cols {
                Some((visual, source_row, col + 1))
            } else {
                let next = *order.get(visual + 1)?;
                Some((visual + 1, next, 0))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seeded_session_replaces_content_and_preserves_the_original() {
        let session = CellEditSession::seeded(1, 2, 3, "42", 'x');
        assert_eq!(session.target(), (1, 2, 3));
        assert_eq!(session.draft(), "x", "the keystroke replaces the content");
        assert_eq!(session.original(), "42");
        assert_eq!(session.commit(), (1, 2, 3, "x".into()));
    }

    #[test]
    fn preserved_session_starts_from_existing_content() {
        let mut edits = SheetEdits::new();
        edits.set_cell(0, 2, 1, "old", "keep".into());
        let current = edits.cell_value(0, 2, 1, "old");
        let mut session = CellEditSession::preserved(0, 2, 1, current);
        assert_eq!(session.draft(), "keep");
        session.set_draft("keep!".into());
        assert_eq!(session.clone().cancel(), (0, 2, 1, "keep".into()));
        let (sheet, row, col, value) = session.commit();
        assert_eq!(edits.undo_step_count(), 1);
        assert!(edits.set_cell(sheet, row, col, "old", value));
        assert_eq!(edits.cell_value(0, 2, 1, "old"), "keep!");
        edits.undo();
        assert_eq!(edits.cell_value(0, 2, 1, "old"), "keep");
    }

    #[test]
    fn host_swap_preserves_the_draft_target_and_original() {
        let mut session = CellEditSession::seeded(1, 2, 3, "42", 'x');
        assert_eq!(session.host(), EditHost::Cell);
        session.set_draft("xy".into());
        session.rehost(EditHost::FormulaBar);
        assert_eq!(session.host(), EditHost::FormulaBar);
        assert_eq!(
            session.draft(),
            "xy",
            "the swap re-hosts the draft, it does not restart it"
        );
        assert_eq!(
            session.original(),
            "42",
            "cancel still restores the pre-edit value after a swap"
        );
        assert_eq!(
            session.target(),
            (1, 2, 3),
            "the swap never moves the target"
        );
        session.rehost(EditHost::Cell);
        assert_eq!(session.host(), EditHost::Cell);
        assert_eq!(session.draft(), "xy");
    }

    #[test]
    fn commit_from_either_host_is_indistinguishable_in_sheet_edits() {
        let run = |host: EditHost| {
            let mut edits = SheetEdits::new();
            let mut session = CellEditSession::seeded(0, 1, 1, "old", 'n');
            session.set_draft("new".into());
            session.rehost(host);
            let (sheet, row, col, value) = session.commit();
            let changed = edits.set_cell(sheet, row, col, "old", value);
            let undone = matches!(
                edits.undo(),
                Some(EditOutcome::Cell {
                    coord: CellCoord { row: 1, col: 1 },
                    previous,
                    ..
                }) if previous == "old"
            );
            (
                changed,
                edits.cell_value(0, 1, 1, "old").to_owned(),
                edits.revision(),
                edits.undo_step_count(),
                undone,
            )
        };
        assert_eq!(
            run(EditHost::Cell),
            run(EditHost::FormulaBar),
            "value, revision, undo entry and redo state must not depend on the host"
        );
    }

    #[test]
    fn cancel_restores_the_pre_edit_value() {
        let mut session = CellEditSession::seeded(0, 1, 1, "old", 'n');
        session.set_draft("new text".into());
        assert_eq!(session.cancel(), (0, 1, 1, "old".into()));
    }

    #[test]
    fn an_untouched_raw_seed_over_a_different_baseline_is_a_noop_commit() {
        // The formula-bar seed on a formula cell: raw formula text over a
        // cached result — committing it would replace the value.
        let session = CellEditSession::preserved_raw(0, 1, 0, "=2+3");
        assert!(session.unchanged_raw_commit("2"));
        assert!(
            !CellEditSession::preserved_raw(0, 1, 0, "42").unchanged_raw_commit("42"),
            "a raw seed equal to the baseline text is an ordinary no-write commit"
        );
    }

    #[test]
    fn typing_turns_a_raw_seed_into_a_real_commit() {
        let mut session = CellEditSession::preserved_raw(0, 1, 0, "=2+3");
        session.set_draft("=2+3 ".into());
        assert!(
            !session.unchanged_raw_commit("2"),
            "the user's literal text is what commits"
        );
    }

    #[test]
    fn the_preserved_host_never_flags_a_raw_noop() {
        // Double-click preserves the displayed value, so its unchanged
        // commit was already a no-op; the raw flag must not change that.
        let preserved = CellEditSession::preserved(0, 1, 0, "=2+3");
        assert!(!preserved.unchanged_raw_commit("2"));
    }

    #[test]
    fn rehosting_keeps_the_raw_noop_verdict_identical_across_hosts() {
        let session = CellEditSession::preserved_raw(0, 1, 0, "=2+3");
        let run = |mut session: CellEditSession, host: EditHost| {
            session.rehost(host);
            session.unchanged_raw_commit("2")
        };
        assert_eq!(
            run(session.clone(), EditHost::Cell),
            run(session, EditHost::FormulaBar),
            "both hosts of one shared session commit the unchanged seed identically"
        );
    }

    #[test]
    fn commit_move_down_follows_visual_order_and_stops_at_the_end() {
        // Sorted view: visual rows are [2, 0, 1]; filtered-out source row 3
        // is never a movement target.
        let order = [2, 0, 1];
        assert_eq!(
            commit_move(&order, 2, 1, 4, CommitMove::Down),
            Some((1, 0, 1)),
            "Enter steps to the next visual row's same column"
        );
        assert_eq!(
            commit_move(&order, 1, 1, 4, CommitMove::Down),
            None,
            "Enter on the last visual row stays put"
        );
        assert_eq!(
            commit_move(&order, 3, 0, 4, CommitMove::Down),
            None,
            "a filtered-out source row has no movement"
        );
    }

    #[test]
    fn commit_move_right_advances_and_wraps_to_the_next_visual_row() {
        let order = [2, 0, 1];
        assert_eq!(
            commit_move(&order, 2, 0, 3, CommitMove::Right),
            Some((0, 2, 1)),
            "Tab advances within the row"
        );
        assert_eq!(
            commit_move(&order, 2, 2, 3, CommitMove::Right),
            Some((1, 0, 0)),
            "Tab past the last column wraps to the next visual row"
        );
        assert_eq!(
            commit_move(&order, 1, 2, 3, CommitMove::Right),
            None,
            "Tab on the last cell of the last row stays put"
        );
    }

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
        assert_eq!(
            reverted,
            EditOutcome::Cell {
                sheet: 0,
                coord: CellCoord { row: 1, col: 2 },
                previous: "old".into()
            }
        );
        assert_eq!(edits.cell_value(0, 1, 2, "old"), "old");

        // Redo re-applies the undone value.
        assert!(edits.can_redo());
        let reapplied = edits.redo().expect("redo entry");
        assert_eq!(
            reapplied,
            EditOutcome::Cell {
                sheet: 0,
                coord: CellCoord { row: 1, col: 2 },
                previous: "new".into()
            }
        );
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
            Some(EditOutcome::Cell {
                sheet: 0,
                coord: CellCoord { row: 0, col: 0 },
                previous: "changed".into()
            })
        );
        assert_eq!(edits.cell_value(0, 0, 0, "orig"), "changed");
        assert_eq!(edits.override_count(), 1);
        assert!(edits.is_dirty());

        // Second undo restores baseline cleanly and clears dirty + overrides.
        assert_eq!(
            edits.undo(),
            Some(EditOutcome::Cell {
                sheet: 0,
                coord: CellCoord { row: 0, col: 0 },
                previous: "orig".into()
            })
        );
        assert_eq!(edits.override_count(), 0);
        assert!(!edits.is_dirty());

        // Redo reapplies "changed", second redo restores baseline without override.
        assert_eq!(
            edits.redo(),
            Some(EditOutcome::Cell {
                sheet: 0,
                coord: CellCoord { row: 0, col: 0 },
                previous: "changed".into()
            })
        );
        assert_eq!(edits.override_count(), 1);
        assert_eq!(
            edits.redo(),
            Some(EditOutcome::Cell {
                sheet: 0,
                coord: CellCoord { row: 0, col: 0 },
                previous: "orig".into()
            })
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
    fn typed_compare_orders_numbers_numerically() {
        let mut values = ["2", "10", "100", "1", "-5", "2.5"];
        values.sort_by(|a, b| typed_compare(a, b));
        assert_eq!(values, ["-5", "1", "2", "2.5", "10", "100"]);
    }

    #[test]
    fn typed_compare_orders_iso_dates_chronologically_regardless_of_layout() {
        let mut values = [
            "2024-03-01",
            "2024-1-2",
            "2023-12-31",
            "2024-01-02 09:30",
            "2024-01-02T09:30:15",
            "2024-01-02",
        ];
        values.sort_by(|a, b| typed_compare(a, b));
        assert_eq!(
            values,
            [
                "2023-12-31",
                "2024-1-2",
                "2024-01-02",
                "2024-01-02 09:30",
                "2024-01-02T09:30:15",
                "2024-03-01"
            ]
        );
    }

    #[test]
    fn typed_compare_groups_text_case_insensitively() {
        assert_eq!(typed_compare("apple", "Apple"), std::cmp::Ordering::Equal);
        assert_eq!(typed_compare("Apple", "banana"), std::cmp::Ordering::Less);
        assert_eq!(typed_compare("Zebra", "apple"), std::cmp::Ordering::Greater);
    }

    #[test]
    fn typed_compare_orders_mixed_columns_numbers_before_dates_before_strings() {
        let mut values = ["apple", "2024-01-01", "10", "2", "2023-06-15", "Banana"];
        values.sort_by(|a, b| typed_compare(a, b));
        assert_eq!(
            values,
            ["2", "10", "2023-06-15", "2024-01-01", "apple", "Banana"]
        );
    }

    #[test]
    fn visible_order_sort_is_typed_and_stable_across_re_sorts() {
        // Numeric column: "10" sorts after "2", never lexically between "1" and "2".
        let cells = [["n"], ["10"], ["2"], ["1"]];
        assert_eq!(
            visible_order(
                4,
                1,
                false,
                &SheetFilters::new(),
                Some((0, false)),
                |r, c| cells[r][c]
            ),
            [3, 2, 1, 0],
            "numeric ascending is 1, 2, 10, then the text row"
        );
        // Stability: equal case-insensitive keys keep their relative order.
        let rows = [["k"], ["Apple"], ["apple"], ["APPLE"], ["banana"]];
        let first = visible_order(
            5,
            1,
            true,
            &SheetFilters::new(),
            Some((0, false)),
            |r, c| rows[r][c],
        );
        let second = visible_order(
            5,
            1,
            true,
            &SheetFilters::new(),
            Some((0, false)),
            |r, c| rows[r][c],
        );
        assert_eq!(first, second, "re-sorting is stable");
        assert_eq!(&first[1..], &[1, 2, 3, 4], "equal keys keep row order");
    }

    #[test]
    fn header_sort_toggle_flips_direction_and_resets_on_new_column() {
        assert_eq!(header_sort_toggle(None, 2), Some((2, false)));
        assert_eq!(
            header_sort_toggle(Some((2, false)), 2),
            Some((2, true)),
            "second click reverses the direction"
        );
        assert_eq!(
            header_sort_toggle(Some((2, true)), 2),
            Some((2, false)),
            "third click returns to ascending"
        );
        assert_eq!(
            header_sort_toggle(Some((1, true)), 3),
            Some((3, false)),
            "a new column starts ascending"
        );
    }

    #[test]
    fn iso_date_parser_rejects_non_dates() {
        assert!(parse_iso_date("hello").is_none());
        assert!(parse_iso_date("2024-13-01").is_none());
        assert!(parse_iso_date("2024-00-10").is_none());
        assert!(parse_iso_date("12/31/2024").is_none());
        assert!(parse_iso_date("2024-01-02T25:00").is_none());
        assert!(parse_iso_date("2024-01-02T09:60").is_none());
        assert_eq!(
            parse_iso_date("2024-02-29T23:59:59Z"),
            Some((2024, 2, 29, 23, 59, 59))
        );
    }

    #[test]
    fn filter_operators_verdict_by_type() {
        let f = |op, operand: &str| SheetFilter {
            col: 0,
            op,
            operand: operand.into(),
        };
        // Numeric operands.
        assert!(f(FilterOp::Gt, "100").matches_value("150"));
        assert!(!f(FilterOp::Gt, "100").matches_value("100"));
        assert!(f(FilterOp::Ge, "100").matches_value("100"));
        assert!(f(FilterOp::Lt, "100").matches_value("99.5"));
        assert!(f(FilterOp::Le, "100").matches_value("100"));
        assert!(f(FilterOp::Eq, "2").matches_value("2.0"));
        assert!(!f(FilterOp::Eq, "2").matches_value("2.1"));
        // ISO-8601 date operands compare chronologically.
        assert!(f(FilterOp::Gt, "2024-01-01").matches_value("2024-06-15"));
        assert!(!f(FilterOp::Gt, "2024-01-01").matches_value("2023-12-31"));
        assert!(f(FilterOp::Le, "2024-01-02 09:00").matches_value("2024-1-2"));
        assert!(f(FilterOp::Eq, "2024-02-29").matches_value("2024-02-29"));
        // A numeric operand against a text cell is a type mismatch: no match.
        assert!(!f(FilterOp::Gt, "100").matches_value("lots"));
    }

    #[test]
    fn filter_operand_parses_numbers_dates_then_falls_back_to_substring() {
        // Neither number nor date: case-insensitive substring, for every op.
        for op in [
            FilterOp::Gt,
            FilterOp::Ge,
            FilterOp::Lt,
            FilterOp::Le,
            FilterOp::Eq,
        ] {
            let f = SheetFilter {
                col: 0,
                op,
                operand: "Wid".into(),
            };
            assert!(f.matches_value("widget"), "{op:?}");
            assert!(!f.matches_value("gadget"), "{op:?}");
        }
        assert!(
            SheetFilter {
                col: 0,
                op: FilterOp::Eq,
                operand: "WID".into()
            }
            .matches_value("widget")
        );
    }

    #[test]
    fn filters_compose_in_order_over_effective_values() {
        let grid = [
            ["item", "qty", "day"],
            ["widget", "150", "2024-06-01"],
            ["gadget", "50", "2024-07-01"],
            ["widget", "200", "2024-02-02"],
            ["gadget", "80", "2024-08-15"],
        ];
        let mut filters = SheetFilters::new();
        filters.add(SheetFilter {
            col: 0,
            op: FilterOp::Eq,
            operand: "widget".into(),
        });
        filters.add(SheetFilter {
            col: 1,
            op: FilterOp::Gt,
            operand: "100".into(),
        });
        filters.add(SheetFilter {
            col: 2,
            op: FilterOp::Ge,
            operand: "2024-01-01".into(),
        });
        assert_eq!(
            visible_order(5, 3, false, &filters, None, |r, c| grid[r][c]),
            [1, 3],
            "both predicates apply: widget rows with qty > 100 in or after 2024"
        );
        // Editing an effective value flips the verdict (unsaved edits count).
        let edited = |r: usize, c: usize| if (r, c) == (3, 1) { "20" } else { grid[r][c] };
        assert_eq!(
            visible_order(5, 3, false, &filters, None, edited),
            [1],
            "the unsaved edit moves row 3 out of the qty predicate"
        );
        // Removing the chip un-narrows.
        filters.remove(1);
        assert_eq!(
            visible_order(5, 3, false, &filters, None, edited),
            [1, 3],
            "dropping the qty predicate restores the second widget row"
        );
        // Duplicate predicates are not stacked twice.
        let mut dedup = SheetFilters::new();
        dedup.add(SheetFilter {
            col: 0,
            op: FilterOp::Eq,
            operand: "widget".into(),
        });
        dedup.add(SheetFilter {
            col: 0,
            op: FilterOp::Eq,
            operand: "widget".into(),
        });
        assert_eq!(dedup.len(), 1);
        // Chip labels carry column, glyph and operand.
        assert_eq!(
            dedup.predicates()[0].chip_label(|c| grid[0][c].to_owned()),
            "item = widget"
        );
    }

    #[test]
    fn multi_cell_batch_undoes_and_redoes_as_one_entry() {
        let mut edits = SheetEdits::new();
        edits.begin_batch();
        for r in 0..5 {
            for c in 0..5 {
                assert!(edits.set_cell(0, r, c, "old", format!("v{r}{c}")));
            }
        }
        assert_eq!(edits.undo_step_count(), 0, "a batch commits as one step");
        edits.commit_batch();
        assert_eq!(
            edits.undo_step_count(),
            1,
            "a 25-cell batch is exactly one undo entry"
        );
        assert!(edits.is_dirty());

        // One ⌘Z restores the entire pre-paste state.
        edits.undo();
        assert_eq!(edits.cell_value(0, 4, 4, "old"), "old");
        assert_eq!(edits.cell_value(0, 0, 0, "old"), "old");
        assert!(edits.can_redo(), "redo holds the whole batch");

        // Redo re-applies the whole batch.
        edits.redo();
        assert_eq!(edits.cell_value(0, 4, 4, "old"), "v44");
        assert_eq!(edits.cell_value(0, 2, 3, "old"), "v23");

        // A second batch after a single edit stays independently undoable.
        assert!(edits.set_cell(0, 0, 0, "old", "solo".into()));
        edits.begin_batch();
        assert!(edits.set_cell(0, 1, 0, "old", "b10".into()));
        assert!(edits.set_cell(0, 2, 0, "old", "b20".into()));
        edits.commit_batch();
        assert_eq!(
            edits.undo_step_count(),
            3,
            "single edits and batches each count as one step"
        );
        edits.undo();
        assert_eq!(
            edits.cell_value(0, 1, 0, "old"),
            "v10",
            "the batch undo restores its own pre-batch values"
        );
        assert_eq!(edits.cell_value(0, 2, 0, "old"), "v20");
        assert_eq!(
            edits.cell_value(0, 0, 0, "old"),
            "solo",
            "the solo edit survives"
        );
        edits.undo();
        assert_eq!(
            edits.cell_value(0, 0, 0, "old"),
            "v00",
            "the solo edit reverts"
        );
        edits.undo();
        assert_eq!(edits.cell_value(0, 0, 0, "old"), "old", "fully reverted");
        assert!(!edits.is_dirty());
    }

    #[test]
    fn empty_batch_pushes_nothing_and_keeps_redo() {
        let mut edits = SheetEdits::new();
        edits.begin_batch();
        edits.commit_batch();
        assert_eq!(edits.undo_step_count(), 0, "an empty batch pushes nothing");
        assert!(!edits.can_undo());

        // An empty batch leaves the redo history alone too.
        assert!(edits.set_cell(0, 0, 0, "a", "b".into()));
        edits.undo();
        edits.begin_batch();
        assert!(!edits.set_cell(0, 0, 0, "a", "a".into()));
        edits.commit_batch();
        assert!(edits.can_redo());
    }

    #[test]
    fn single_cell_edits_keep_one_entry_per_edit() {
        let mut edits = SheetEdits::new();
        assert!(edits.set_cell(0, 0, 0, "a", "b".into()));
        assert!(edits.set_cell(0, 1, 1, "x", "y".into()));
        assert_eq!(
            edits.undo_step_count(),
            2,
            "everyday edits stay one entry each"
        );
        edits.undo();
        assert_eq!(edits.cell_value(0, 1, 1, "x"), "x");
        edits.undo();
        assert_eq!(edits.cell_value(0, 0, 0, "a"), "a");
    }

    #[test]
    fn insert_and_delete_shift_overlays_and_undo_restores_them() {
        let mut edits = SheetEdits::new();
        // Overlays on row 1 and row 3.
        assert!(edits.set_cell(0, 1, 2, "a", "A1".into()));
        assert!(edits.set_cell(0, 3, 0, "b", "B3".into()));

        // Inserting two rows at 0 pushes everything down.
        edits.apply_structure(0, StructureOp::InsertRows { at: 0, count: 2 });
        assert_eq!(
            edits.cell_value(0, 3, 2, "a"),
            "A1",
            "row 1 shifted to row 3"
        );
        assert_eq!(
            edits.cell_value(0, 5, 0, "b"),
            "B3",
            "row 3 shifted to row 5"
        );
        assert!(edits.is_dirty(), "structural changes dirty the sheet");

        // Undo restores the prior structure exactly.
        match edits.undo() {
            Some(EditOutcome::Structure { sheet: 0, op }) => {
                assert_eq!(op, StructureOp::InsertRows { at: 0, count: 2 })
            }
            other => panic!("expected a structure outcome, got {other:?}"),
        }
        assert_eq!(edits.cell_value(0, 1, 2, "a"), "A1");
        assert_eq!(edits.cell_value(0, 3, 0, "b"), "B3");

        // Deleting the row carrying an overlay captures it for undo.
        edits.apply_structure(0, StructureOp::DeleteRows { at: 1, count: 1 });
        assert_eq!(
            edits.cell_value(0, 2, 0, "b"),
            "B3",
            "row 3 shifted up to row 2"
        );
        assert_eq!(
            edits.cell_value(0, 1, 2, "a"),
            "a",
            "the deleted row's overlay is gone"
        );
        edits.undo();
        assert_eq!(
            edits.cell_value(0, 1, 2, "a"),
            "A1",
            "undo of delete restores the destroyed overlay"
        );
        edits.redo();
        assert_eq!(edits.cell_value(0, 3, 2, "a"), "a", "redo deletes it again");
        assert_eq!(
            edits.cell_value(0, 2, 0, "b"),
            "B3",
            "redo re-shifts the surviving overlay"
        );
    }

    #[test]
    fn column_structure_shifts_and_restores_overlays() {
        let mut edits = SheetEdits::new();
        assert!(edits.set_cell(0, 0, 1, "x", "colB".into()));
        assert!(edits.set_cell(0, 0, 3, "y", "colD".into()));
        edits.apply_structure(0, StructureOp::InsertCols { at: 0, count: 1 });
        assert_eq!(edits.cell_value(0, 0, 2, "x"), "colB");
        edits.undo();
        assert_eq!(edits.cell_value(0, 0, 1, "x"), "colB");
        edits.apply_structure(0, StructureOp::DeleteCols { at: 1, count: 1 });
        assert_eq!(
            edits.cell_value(0, 0, 1, "x"),
            "x",
            "the deleted column is gone"
        );
        assert_eq!(
            edits.cell_value(0, 0, 2, "y"),
            "colD",
            "column D shifted to C"
        );
        edits.undo();
        assert_eq!(
            edits.cell_value(0, 0, 1, "x"),
            "colB",
            "undo restores the deleted column's overlay"
        );
        assert_eq!(edits.cell_value(0, 0, 3, "y"), "colD");
    }

    #[test]
    fn structural_redo_shifts_once_and_keeps_the_rest_of_the_redo_stack() {
        let mut edits = SheetEdits::new();
        assert!(edits.set_cell(0, 0, 0, "a", "x".into()));
        edits.apply_structure(0, StructureOp::InsertRows { at: 0, count: 1 });
        edits.apply_structure(0, StructureOp::InsertRows { at: 0, count: 1 });
        assert!(edits.set_cell(0, 0, 0, "", "top".into()));
        let done = edits.clone();
        while edits.undo().is_some() {}
        assert!(!edits.is_dirty());
        assert_eq!(edits.cell_value(0, 0, 0, "a"), "a");
        for _ in 0..4 {
            assert!(edits.redo().is_some());
        }
        assert!(!edits.can_redo());
        assert_eq!(edits.undo_step_count(), 4);
        assert_eq!(edits.overrides, done.overrides);
        assert_eq!(edits.revision(), done.revision());
    }

    #[test]
    fn structure_moves_baselines_with_their_cells_and_spares_other_sheets() {
        let mut edits = SheetEdits::new();
        assert!(edits.set_cell(1, 0, 0, "s", "other sheet".into()));
        assert!(edits.set_cell(0, 0, 0, "a", "x".into()));
        edits.apply_structure(0, StructureOp::InsertRows { at: 0, count: 1 });
        assert_eq!(edits.cell_value(1, 0, 0, "s"), "other sheet");
        // The new row's cell is blank; typing the old cell's original value
        // into it is still an edit that undo must bring back.
        assert!(edits.set_cell(0, 0, 0, "", "a".into()));
        assert!(edits.set_cell(0, 0, 0, "", "b".into()));
        edits.undo();
        assert_eq!(edits.cell_value(0, 0, 0, ""), "a");
        edits.undo();
        edits.undo();
        edits.undo();
        assert_eq!(edits.cell_value(0, 0, 0, "a"), "a");
        edits.redo();
        // A deleted cell's baseline comes back with it.
        edits.apply_structure(0, StructureOp::DeleteRows { at: 0, count: 1 });
        edits.undo();
        edits.undo();
        assert_eq!(edits.cell_value(0, 0, 0, "a"), "a");
        assert_eq!(edits.override_count(), 1, "only the other sheet's edit");
    }

    #[test]
    fn text_operands_match_numeric_and_date_cells_by_substring() {
        let filter = |operand: &str| SheetFilter {
            col: 0,
            op: FilterOp::Gt,
            operand: operand.into(),
        };
        assert!(filter("2024-").matches_value("2024-01-05"));
        assert!(!filter("2025-").matches_value("2024-01-05"));
        assert!(filter("E").matches_value("1e5"));
    }

    #[test]
    fn structure_participates_in_dirty_and_revision_tracking() {
        let mut edits = SheetEdits::new();
        edits.apply_structure(0, StructureOp::InsertRows { at: 0, count: 1 });
        assert!(edits.is_dirty());
        edits.clear_dirty();
        assert!(!edits.is_dirty());
        edits.undo();
        assert!(edits.is_dirty(), "undoing away from the saved node dirties");
        edits.redo();
        assert!(!edits.is_dirty(), "redoing back to the saved node cleans");
    }

    #[test]
    fn find_matches_counts_over_effective_values_in_reading_order() {
        let grid = [["alpha", "beta"], ["gamma", "alpha"], ["nothing", "here"]];
        let order = [0, 1, 2];
        assert_eq!(
            find_matches(&order, 2, "alpha", |r, c| grid[r][c]),
            [0, 3],
            "reading order: row 0 col 0 then row 1 col 1"
        );
        assert!(find_matches(&order, 2, "", |r, c| grid[r][c]).is_empty());
        // Effective values: an edit changes the match set.
        let edited = |r: usize, c: usize| {
            if (r, c) == (2, 0) {
                "alpha"
            } else {
                grid[r][c]
            }
        };
        assert_eq!(find_matches(&order, 2, "alpha", edited), [0, 3, 4]);
    }

    #[test]
    fn cell_addresses_parse_case_insensitively() {
        assert_eq!(parse_cell_address("B412"), Some((411, 1)));
        assert_eq!(parse_cell_address(" aa1 "), Some((0, 26)));
        for bad in ["", "B", "412", "B0", "B4C", "4B", "B-1", "ZZZZZZZZZZ1"] {
            assert_eq!(parse_cell_address(bad), None, "{bad}");
        }
    }

    #[test]
    fn go_to_clamps_to_used_range_and_follows_visual_order() {
        let order = [2, 0, 1];
        // Used range B5:D7.
        let target = |address| go_to_target(&order, (4, 1), 3, 3, address);
        assert_eq!(target((4, 1)), Some((1, 0)), "source row 0 is visual row 1");
        assert_eq!(target((999, 99)), Some((0, 2)), "clamps to the last cell");
        assert_eq!(target((0, 0)), Some((1, 0)), "clamps to the first cell");
        // A filtered-out row lands on the nearest visible one.
        assert_eq!(go_to_target(&[0, 3], (0, 0), 4, 1, (2, 0)), Some((1, 0)));
        assert_eq!(go_to_target(&[], (0, 0), 4, 1, (2, 0)), None);
    }

    #[test]
    fn step_match_wraps_in_both_directions() {
        let matches = [2usize, 7, 11];
        // Forward steps wrap at the end.
        assert_eq!(
            step_match(&matches, None, true),
            Some(2),
            "no selection starts at the first"
        );
        assert_eq!(step_match(&matches, Some(2), true), Some(7));
        assert_eq!(step_match(&matches, Some(7), true), Some(11));
        assert_eq!(
            step_match(&matches, Some(11), true),
            Some(2),
            "forward wraps"
        );
        // Backward steps wrap at the start.
        assert_eq!(step_match(&matches, Some(11), false), Some(7));
        assert_eq!(
            step_match(&matches, Some(2), false),
            Some(11),
            "backward wraps"
        );
        // A selection that is not itself a match lands on the nearest.
        assert_eq!(step_match(&matches, Some(5), true), Some(7));
        assert_eq!(step_match(&matches, Some(9), false), Some(7));
        assert!(step_match(&[], Some(3), true).is_none());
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
        let mut bank = SheetFilters::new();
        bank.add(SheetFilter {
            col: 1,
            op: FilterOp::Eq,
            operand: "BANK".into(),
        });
        assert_eq!(
            visible_order(5, 2, true, &bank, Some((0, false)), |r, c| cells[r][c]),
            [0, 2, 4, 1]
        );
        let mut missing = SheetFilters::new();
        missing.add(SheetFilter {
            col: 1,
            op: FilterOp::Eq,
            operand: "missing".into(),
        });
        assert_eq!(
            visible_order(5, 2, false, &missing, None, |r, c| cells[r][c]),
            Vec::<usize>::new(),
            "the substring fallback still excludes non-matching rows"
        );
    }
}
