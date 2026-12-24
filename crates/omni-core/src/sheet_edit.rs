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

/// Parse an ISO-8601 timestamp into its `(y, m, d, h, min, s)` components.
/// Accepts `YYYY-MM-DD`, optionally followed by `T` or a single space and
/// `HH:MM` / `HH:MM:SS` (fractional seconds and a trailing `Z` are
/// tolerated), with zero-padding optional on every field.
fn parse_iso_date(value: &str) -> Option<(i32, u32, u32, u32, u32, u32)> {
    let value = value.trim();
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
    if let Ok(n) = trimmed.parse::<f64>()
        && n.is_finite()
    {
        return SortKey::Number(n);
    }
    if let Some((y, m, d, h, min, s)) = parse_iso_date(trimmed) {
        return SortKey::Date((y, m, d, h, min, s));
    }
    SortKey::Text(trimmed.to_lowercase())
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

/// Visual rows refer back to immutable source indices. Sorting is stable
/// and typed (#525) — numbers numerically, ISO-8601 dates chronologically,
/// other text case-insensitively — preserving identifiers and the optional
/// first header row.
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
            let result = typed_compare(value(a, c), value(b, c));
            if desc { result.reverse() } else { result }
        });
    }
    order
}

/// One in-flight inline cell edit (#417). The GPUI host owns the focused
/// input; this session owns the decision: what the keystroke seeded, what
/// commit writes back through `SheetEdits::set_cell` (the only write path),
/// and what a cancel restores.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CellEditSession {
    sheet: usize,
    row: usize,
    col: usize,
    original: String,
    draft: String,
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
    /// Type-to-edit start: the keystroke replaces the cell content.
    pub fn seeded(sheet: usize, row: usize, col: usize, current: &str, seed: char) -> Self {
        Self {
            sheet,
            row,
            col,
            original: current.to_owned(),
            draft: seed.to_string(),
        }
    }

    /// Preserving start — reserved for the later double-click host; the
    /// draft begins as the existing content instead of a keystroke.
    pub fn preserved(sheet: usize, row: usize, col: usize, current: &str) -> Self {
        Self {
            sheet,
            row,
            col,
            original: current.to_owned(),
            draft: current.to_owned(),
        }
    }

    /// The `(sheet, row, col)` the edit is bound to, for the host's
    /// per-target input bookkeeping.
    pub fn target(&self) -> (usize, usize, usize) {
        (self.sheet, self.row, self.col)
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
        let mut session = CellEditSession::preserved(0, 0, 0, "keep");
        assert_eq!(session.draft(), "keep");
        assert_eq!(session.original(), "keep");
        session.set_draft("keep!".into());
        assert_eq!(session.commit(), (0, 0, 0, "keep!".into()));
    }

    #[test]
    fn cancel_restores_the_pre_edit_value() {
        let mut session = CellEditSession::seeded(0, 1, 1, "old", 'n');
        session.set_draft("new text".into());
        assert_eq!(session.cancel(), (0, 1, 1, "old".into()));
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
            visible_order(4, 1, false, "", Some((0, false)), |r, c| cells[r][c]),
            [3, 2, 1, 0],
            "numeric ascending is 1, 2, 10, then the text row"
        );
        // Stability: equal case-insensitive keys keep their relative order.
        let rows = [["k"], ["Apple"], ["apple"], ["APPLE"], ["banana"]];
        let first = visible_order(5, 1, true, "", Some((0, false)), |r, c| rows[r][c]);
        let second = visible_order(5, 1, true, "", Some((0, false)), |r, c| rows[r][c]);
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
