//! Pure directory column-layout model for directory tabs (#225).
//!
//! One shared definition of the four fixed columns — Name, Date Modified,
//! Size, Kind — covering widths, alignment, padding, truncation and
//! responsive width-gating. GPUI-free: header rows and data rows in the
//! directory view both consume this model so they can never drift apart.
//! Layout state is ephemeral and resolved per render; it is never persisted.
//!
//! Draggable borders and double-click reset belong to follow-up #226.

/// Name is the flexible leading column; it never shrinks below this floor.
pub const NAME_MIN_WIDTH: f32 = 120.0;

/// Shared horizontal chrome (left + right padding) accounted for when
/// resolving column widths inside the directory pane.
pub const HORIZONTAL_CHROME: f32 = 16.0;

const DATE_MODIFIED_DEFAULT: f32 = 148.0;
const DATE_MODIFIED_MIN: f32 = 100.0;
const DATE_MODIFIED_MAX: f32 = 260.0;

const SIZE_DEFAULT: f32 = 88.0;
const SIZE_MIN: f32 = 64.0;
const SIZE_MAX: f32 = 180.0;

const KIND_DEFAULT: f32 = 84.0;
const KIND_MIN: f32 = 64.0;
const KIND_MAX: f32 = 200.0;

/// The four fixed directory columns, in display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectoryColumn {
    Name,
    DateModified,
    Size,
    Kind,
}

impl DirectoryColumn {
    /// Header label shared by the header row.
    pub fn label(self) -> &'static str {
        match self {
            DirectoryColumn::Name => "Name",
            DirectoryColumn::DateModified => "Date Modified",
            DirectoryColumn::Size => "Size",
            DirectoryColumn::Kind => "Kind",
        }
    }

    /// Per-column alignment shared by headers and rows.
    pub fn alignment(self) -> ColumnAlignment {
        match self {
            DirectoryColumn::Name => ColumnAlignment::Left,
            DirectoryColumn::DateModified => ColumnAlignment::Center,
            DirectoryColumn::Size => ColumnAlignment::Right,
            DirectoryColumn::Kind => ColumnAlignment::Left,
        }
    }
}

/// Cell content alignment for a column, identical for header and rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColumnAlignment {
    Left,
    Center,
    Right,
}

/// Stored preferred widths for the trailing columns. Hiding columns for
/// responsiveness never mutates these; widening restores cleanly.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DirectoryColumnLayout {
    date_modified: f32,
    size: f32,
    kind: f32,
}

impl Default for DirectoryColumnLayout {
    fn default() -> Self {
        Self {
            date_modified: DATE_MODIFIED_DEFAULT,
            size: SIZE_DEFAULT,
            kind: KIND_DEFAULT,
        }
    }
}

impl DirectoryColumnLayout {
    /// Set the preferred Date Modified width, clamped to 100..=260.
    pub fn set_date_modified(&mut self, width: f32) {
        self.date_modified = clamp(width, DATE_MODIFIED_MIN, DATE_MODIFIED_MAX);
    }

    /// Set the preferred Size width, clamped to 64..=180.
    pub fn set_size(&mut self, width: f32) {
        self.size = clamp(width, SIZE_MIN, SIZE_MAX);
    }

    /// Set the preferred Kind width, clamped to 64..=200.
    pub fn set_kind(&mut self, width: f32) {
        self.kind = clamp(width, KIND_MIN, KIND_MAX);
    }

    /// Stored preferred width for a trailing column (unclamped mutation is
    /// impossible; these are always within bounds).
    pub fn preferred(&self, column: DirectoryColumn) -> f32 {
        match column {
            DirectoryColumn::Name => NAME_MIN_WIDTH,
            DirectoryColumn::DateModified => self.date_modified,
            DirectoryColumn::Size => self.size,
            DirectoryColumn::Kind => self.kind,
        }
    }

    /// Resolve visible columns and widths for an available pane width.
    ///
    /// Name is always visible and takes the remainder after the trailing
    /// columns, floored at [`NAME_MIN_WIDTH`]. Trailing columns appear in
    /// strict priority order (Size, then Date Modified, then Kind): gating
    /// stops at the first trailing column that does not fit, so the hide
    /// order on narrowing is monotonic — Kind first, then Date Modified,
    /// then Size. Zero or ultra-narrow widths produce a Name-only layout
    /// with no negative widths or panics.
    pub fn resolve(&self, available_width: f32, chrome: f32) -> ResolvedColumns {
        let usable = (available_width - chrome).max(0.0);
        let mut visible = Vec::new();
        let mut trailing_width = 0.0;
        // Show priority: Size, then Date Modified, then Kind.
        for column in [
            DirectoryColumn::Size,
            DirectoryColumn::DateModified,
            DirectoryColumn::Kind,
        ] {
            let width = self.preferred(column);
            if usable - NAME_MIN_WIDTH - trailing_width >= width {
                visible.push(ResolvedColumn {
                    column,
                    width,
                    alignment: column.alignment(),
                });
                trailing_width += width;
            } else {
                // Strict priority: once one trailing column does not fit,
                // no later column is shown either — this keeps the hide
                // order monotonic on narrowing.
                break;
            }
        }
        let name_width = (usable - trailing_width).max(NAME_MIN_WIDTH);
        // Display order (Date Modified, Size, Kind) is independent of the
        // gating priority used above.
        visible.sort_by_key(|c| match c.column {
            DirectoryColumn::DateModified => 0,
            DirectoryColumn::Size => 1,
            DirectoryColumn::Kind => 2,
            DirectoryColumn::Name => 3,
        });
        ResolvedColumns {
            visible,
            name_width,
        }
    }
}

impl DirectoryColumnLayout {
    /// Capture a drag-start snapshot of the current resolved layout.
    ///
    /// Every drag event thereafter computes its redistribution from this
    /// snapshot rather than the live layout, so repeated pointer moves
    /// never accumulate rounding drift (#226).
    pub fn start_drag(&self, available_width: f32, chrome: f32) -> DragSnapshot {
        let resolved = self.resolve(available_width, chrome);
        DragSnapshot {
            usable_width: (available_width - chrome).max(0.0),
            name_width: resolved.name_width,
            trailing: resolved
                .visible
                .iter()
                .map(|c| (c.column, c.width))
                .collect(),
        }
    }

    /// Redistribute across the border to the right of `left` for a total
    /// drag of `dx` pixels from the snapshot (positive drags right).
    ///
    /// Interior border between Name and the first visible trailing column:
    /// the trailing column absorbs `-dx` clamped to its bounds, Name taking
    /// the remainder; the Name floor bounds how far the border may move
    /// left. Interior border between two trailing columns: each absorbs its
    /// share clamped to its own bounds.
    pub fn apply_interior_drag(
        &self,
        snap: &DragSnapshot,
        left: DirectoryColumn,
        dx: f32,
    ) -> DirectoryColumnLayout {
        let mut next = *self;
        if left == DirectoryColumn::Name {
            let Some(&(right, right_snap)) = snap.trailing.first() else {
                return next;
            };
            let (min, max) = trailing_bounds(right);
            // Name never drops below its floor: the trailing column cannot
            // grow past what leaves Name at NAME_MIN_WIDTH.
            let others: f32 = snap.trailing[1..].iter().map(|(_, w)| w).sum();
            let floor_cap = snap.usable_width - NAME_MIN_WIDTH - others;
            next.set_trailing(right, clamp(right_snap - dx, min, max.min(floor_cap)));
            return next;
        }
        let Some(index) = snap.trailing.iter().position(|(c, _)| *c == left) else {
            return next;
        };
        let Some(&(right, right_snap)) = snap.trailing.get(index + 1) else {
            return next;
        };
        let (left_col, left_snap) = snap.trailing[index];
        let (left_min, left_max) = trailing_bounds(left_col);
        let (right_min, right_max) = trailing_bounds(right);
        // The right column absorbs first, up to its own bounds; the left
        // column takes exactly what the right one releases, clamped to its
        // own bounds.
        let right_new = clamp(right_snap - dx, right_min, right_max);
        next.set_trailing(right, right_new);
        next.set_trailing(
            left_col,
            clamp(left_snap + (right_snap - right_new), left_min, left_max),
        );
        next
    }

    /// Redistribute across the trailing boundary (the right edge of the
    /// last visible trailing column) for a total drag of `dx` pixels from
    /// the snapshot (positive drags right).
    ///
    /// The last column absorbs `dx` to its min/max and the remainder spills
    /// into Name as the flexible remainder, with Name never dropping below
    /// [`NAME_MIN_WIDTH`].
    pub fn apply_boundary_drag(&self, snap: &DragSnapshot, dx: f32) -> DirectoryColumnLayout {
        let mut next = *self;
        let Some(&(last, last_snap)) = snap.trailing.last() else {
            return next;
        };
        let (min, max) = trailing_bounds(last);
        let others: f32 = snap.trailing[..snap.trailing.len() - 1]
            .iter()
            .map(|(_, w)| w)
            .sum();
        // Name keeps its floor: the last column cannot grow past what
        // leaves Name at NAME_MIN_WIDTH.
        let floor_cap = snap.usable_width - NAME_MIN_WIDTH - others;
        next.set_trailing(last, clamp(last_snap + dx, min, max.min(floor_cap)));
        next
    }

    /// Reset every trailing column to its default width.
    pub fn reset_columns(&mut self) {
        *self = Self::default();
    }

    fn set_trailing(&mut self, column: DirectoryColumn, width: f32) {
        match column {
            DirectoryColumn::Name => {}
            DirectoryColumn::DateModified => self.set_date_modified(width),
            DirectoryColumn::Size => self.set_size(width),
            DirectoryColumn::Kind => self.set_kind(width),
        }
    }
}

fn trailing_bounds(column: DirectoryColumn) -> (f32, f32) {
    match column {
        DirectoryColumn::DateModified => (DATE_MODIFIED_MIN, DATE_MODIFIED_MAX),
        DirectoryColumn::Size => (SIZE_MIN, SIZE_MAX),
        DirectoryColumn::Kind => (KIND_MIN, KIND_MAX),
        DirectoryColumn::Name => (NAME_MIN_WIDTH, f32::MAX),
    }
}

/// Drag-start snapshot of a resolved layout (#226). All drag transitions
/// redistribute from this snapshot so total `dx` maps directly to widths
/// with no cumulative rounding drift. Runtime only — never persisted.
#[derive(Debug, Clone, PartialEq)]
pub struct DragSnapshot {
    /// Usable width (available pane width minus chrome) at drag start.
    pub usable_width: f32,
    /// Resolved Name width at drag start.
    pub name_width: f32,
    /// Visible trailing columns in display order with snapshot widths.
    pub trailing: Vec<(DirectoryColumn, f32)>,
}

/// A trailing column as resolved for one render pass.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedColumn {
    pub column: DirectoryColumn,
    pub width: f32,
    pub alignment: ColumnAlignment,
}

/// The resolved, ephemeral geometry for one directory pane width. Runtime
/// only — never persisted.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedColumns {
    /// Visible trailing columns in display order (Date Modified, Size, Kind).
    pub visible: Vec<ResolvedColumn>,
    /// Width of the flexible Name column (>= [`NAME_MIN_WIDTH`]).
    pub name_width: f32,
}

impl ResolvedColumns {
    /// Whether a trailing column is visible in this resolution.
    pub fn is_visible(&self, column: DirectoryColumn) -> bool {
        self.visible.iter().any(|c| c.column == column)
    }

    /// All columns in display order, including Name, with widths and
    /// alignment — one definition for header and data rows alike.
    pub fn columns(&self) -> Vec<ResolvedColumn> {
        let mut all = vec![ResolvedColumn {
            column: DirectoryColumn::Name,
            width: self.name_width,
            alignment: DirectoryColumn::Name.alignment(),
        }];
        all.extend(self.visible.iter().copied());
        all
    }
}

fn clamp(value: f32, min: f32, max: f32) -> f32 {
    if value < min {
        min
    } else if value > max {
        max
    } else {
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHROME: f32 = HORIZONTAL_CHROME;

    #[test]
    fn defaults_match_spec() {
        let layout = DirectoryColumnLayout::default();
        assert_eq!(layout.preferred(DirectoryColumn::DateModified), 148.0);
        assert_eq!(layout.preferred(DirectoryColumn::Size), 88.0);
        assert_eq!(layout.preferred(DirectoryColumn::Kind), 84.0);
    }

    #[test]
    fn preferred_widths_clamp_to_bounds() {
        let mut layout = DirectoryColumnLayout::default();
        layout.set_date_modified(50.0);
        assert_eq!(layout.preferred(DirectoryColumn::DateModified), 100.0);
        layout.set_date_modified(999.0);
        assert_eq!(layout.preferred(DirectoryColumn::DateModified), 260.0);
        layout.set_size(10.0);
        assert_eq!(layout.preferred(DirectoryColumn::Size), 64.0);
        layout.set_size(500.0);
        assert_eq!(layout.preferred(DirectoryColumn::Size), 180.0);
        layout.set_kind(0.0);
        assert_eq!(layout.preferred(DirectoryColumn::Kind), 64.0);
        layout.set_kind(400.0);
        assert_eq!(layout.preferred(DirectoryColumn::Kind), 200.0);
    }

    #[test]
    fn alignment_metadata_matches_spec() {
        assert_eq!(DirectoryColumn::Name.alignment(), ColumnAlignment::Left);
        assert_eq!(
            DirectoryColumn::DateModified.alignment(),
            ColumnAlignment::Center
        );
        assert_eq!(DirectoryColumn::Size.alignment(), ColumnAlignment::Right);
        assert_eq!(DirectoryColumn::Kind.alignment(), ColumnAlignment::Left);
    }

    #[test]
    fn wide_pane_shows_all_columns_in_display_order() {
        let resolved = DirectoryColumnLayout::default().resolve(700.0, CHROME);
        let columns: Vec<_> = resolved.columns().iter().map(|c| c.column).collect();
        assert_eq!(
            columns,
            vec![
                DirectoryColumn::Name,
                DirectoryColumn::DateModified,
                DirectoryColumn::Size,
                DirectoryColumn::Kind,
            ]
        );
        // Name takes the remainder at or above its floor.
        assert!(resolved.name_width >= NAME_MIN_WIDTH);
        assert_eq!(resolved.name_width, 700.0 - CHROME - 148.0 - 88.0 - 84.0);
    }

    #[test]
    fn gating_stops_at_first_non_fitting_trailing_column() {
        // A Size too wide to fit hides Date Modified and Kind too, even
        // though each would fit alone — the hide order stays monotonic.
        let mut layout = DirectoryColumnLayout::default();
        layout.set_size(180.0);
        // 120 + 180 + 16 = 316 fits nothing beyond Size; Date (needs 316 +
        // 148) and Kind would each fit in a wider pane but are gated.
        let resolved = layout.resolve(330.0, CHROME);
        assert!(resolved.is_visible(DirectoryColumn::Size));
        assert!(!resolved.is_visible(DirectoryColumn::DateModified));
        assert!(!resolved.is_visible(DirectoryColumn::Kind));
    }

    #[test]
    fn medium_pane_drops_kind_first() {
        // Kind (84) needs 120 + 148 + 88 + 84 + 16 = 456; 440 falls short.
        let resolved = DirectoryColumnLayout::default().resolve(440.0, CHROME);
        assert!(resolved.is_visible(DirectoryColumn::DateModified));
        assert!(resolved.is_visible(DirectoryColumn::Size));
        assert!(!resolved.is_visible(DirectoryColumn::Kind));
        // Hiding never mutates stored preferred widths.
        let layout = DirectoryColumnLayout::default();
        assert_eq!(layout.preferred(DirectoryColumn::Kind), 84.0);
    }

    #[test]
    fn narrow_pane_keeps_only_size() {
        // Size needs 120 + 88 + 16 = 224; Date needs a further 148.
        let resolved = DirectoryColumnLayout::default().resolve(300.0, CHROME);
        assert!(resolved.is_visible(DirectoryColumn::Size));
        assert!(!resolved.is_visible(DirectoryColumn::DateModified));
        assert!(!resolved.is_visible(DirectoryColumn::Kind));
    }

    #[test]
    fn ultra_narrow_shows_name_only_without_negatives() {
        for width in [0.0, 1.0, 50.0, 135.9] {
            let resolved = DirectoryColumnLayout::default().resolve(width, CHROME);
            assert!(resolved.visible.is_empty(), "width {width}");
            assert_eq!(resolved.name_width, NAME_MIN_WIDTH);
            assert_eq!(resolved.columns().len(), 1);
        }
    }

    #[test]
    fn widening_restores_columns_cleanly() {
        let mut layout = DirectoryColumnLayout::default();
        layout.set_size(120.0);
        layout.set_kind(150.0);
        let narrow = layout.resolve(240.0, CHROME);
        assert!(!narrow.is_visible(DirectoryColumn::Kind));
        let wide = layout.resolve(600.0, CHROME);
        assert!(wide.is_visible(DirectoryColumn::Kind));
        // Custom widths survived the narrow pass.
        assert_eq!(layout.preferred(DirectoryColumn::Size), 120.0);
        assert_eq!(layout.preferred(DirectoryColumn::Kind), 150.0);
    }

    // #226: drag transitions. All computations come from a drag-start
    // snapshot, so repeated events never accumulate rounding drift.

    #[test]
    fn interior_drag_at_name_border_shrinks_right_column_and_widens_name() {
        let layout = DirectoryColumnLayout::default();
        // 4-column layout: Name 364, Date 148, Size 88, Kind 84.
        let snap = layout.start_drag(700.0, CHROME);
        assert_eq!(snap.name_width, 364.0);
        // Drag the (Name, Date Modified) border right by 20: Date shrinks,
        // Name widens as the remainder.
        let next = layout.apply_interior_drag(&snap, DirectoryColumn::Name, 20.0);
        assert_eq!(next.preferred(DirectoryColumn::DateModified), 128.0);
        let resolved = next.resolve(700.0, CHROME);
        assert_eq!(resolved.name_width, 384.0);
    }

    #[test]
    fn interior_drag_at_name_border_clamps_right_column_to_its_min() {
        let layout = DirectoryColumnLayout::default();
        let snap = layout.start_drag(700.0, CHROME);
        // Drag right far past Date Modified's 100px min: it clamps and the
        // rest of the drag spills into Name.
        let next = layout.apply_interior_drag(&snap, DirectoryColumn::Name, 200.0);
        assert_eq!(next.preferred(DirectoryColumn::DateModified), 100.0);
        let resolved = next.resolve(700.0, CHROME);
        assert_eq!(resolved.name_width, 412.0);
    }

    #[test]
    fn interior_drag_at_name_border_bounded_so_name_never_drops_below_floor() {
        let layout = DirectoryColumnLayout::default();
        let snap = layout.start_drag(700.0, CHROME);
        // Name starts at 364; dragging left past Date Modified's 260 max
        // clamps there, leaving Name above its floor.
        let next = layout.apply_interior_drag(&snap, DirectoryColumn::Name, -300.0);
        assert_eq!(next.preferred(DirectoryColumn::DateModified), 260.0);
        let resolved = next.resolve(700.0, CHROME);
        assert_eq!(resolved.name_width, 252.0);
        // A bounded drag inside both bounds.
        let next = layout.apply_interior_drag(&snap, DirectoryColumn::Name, -100.0);
        assert_eq!(next.preferred(DirectoryColumn::DateModified), 248.0);
        assert_eq!(next.resolve(700.0, CHROME).name_width, 264.0);
    }

    #[test]
    fn interior_drag_between_trailing_columns_clamps_each_to_bounds() {
        let layout = DirectoryColumnLayout::default();
        let snap = layout.start_drag(700.0, CHROME);
        // (Date Modified, Size) border right by 30: Size shrinks but clamps
        // at 64, so only the 24 it releases land on Date.
        let next = layout.apply_interior_drag(&snap, DirectoryColumn::DateModified, 30.0);
        assert_eq!(next.preferred(DirectoryColumn::Size), 64.0);
        assert_eq!(next.preferred(DirectoryColumn::DateModified), 172.0);
        // Still bounded: the same snapshot gives the same result.
        let next = layout.apply_interior_drag(&snap, DirectoryColumn::DateModified, 40.0);
        assert_eq!(next.preferred(DirectoryColumn::Size), 64.0);
        assert_eq!(next.preferred(DirectoryColumn::DateModified), 172.0);
        // An unclamped drag inside both bounds moves both columns fully.
        let next = layout.apply_interior_drag(&snap, DirectoryColumn::DateModified, 10.0);
        assert_eq!(next.preferred(DirectoryColumn::Size), 78.0);
        assert_eq!(next.preferred(DirectoryColumn::DateModified), 158.0);
        // Dragging left grows Size to its 180 max, shrinking Date (clamped
        // to its own 100 min).
        let next = layout.apply_interior_drag(&snap, DirectoryColumn::DateModified, -100.0);
        assert_eq!(next.preferred(DirectoryColumn::Size), 180.0);
        assert_eq!(next.preferred(DirectoryColumn::DateModified), 100.0);
        // (Size, Kind) border works the same way.
        let next = layout.apply_interior_drag(&snap, DirectoryColumn::Size, 20.0);
        assert_eq!(next.preferred(DirectoryColumn::Size), 108.0);
        assert_eq!(next.preferred(DirectoryColumn::Kind), 64.0);
    }

    #[test]
    fn boundary_drag_absorbs_into_last_column_then_spills_to_name() {
        let layout = DirectoryColumnLayout::default();
        let snap = layout.start_drag(700.0, CHROME);
        // Dragging the trailing (right of Kind) border right widens Kind,
        // Name absorbing as the remainder.
        let next = layout.apply_boundary_drag(&snap, 30.0);
        assert_eq!(next.preferred(DirectoryColumn::Kind), 114.0);
        assert_eq!(next.resolve(700.0, CHROME).name_width, 334.0);
        // Past Kind's 200 max the rest cannot land: Name keeps its floor.
        let next = layout.apply_boundary_drag(&snap, 400.0);
        assert_eq!(next.preferred(DirectoryColumn::Kind), 200.0);
        let resolved = next.resolve(700.0, CHROME);
        assert_eq!(resolved.name_width, 684.0 - 148.0 - 88.0 - 200.0);
        // Dragging left shrinks Kind to its 64 min.
        let next = layout.apply_boundary_drag(&snap, -40.0);
        assert_eq!(next.preferred(DirectoryColumn::Kind), 64.0);
        assert_eq!(next.resolve(700.0, CHROME).name_width, 384.0);
    }

    #[test]
    fn reset_columns_returns_all_trailing_columns_to_defaults() {
        let mut layout = DirectoryColumnLayout::default();
        layout.set_date_modified(260.0);
        layout.set_size(64.0);
        layout.set_kind(200.0);
        layout.reset_columns();
        assert_eq!(layout, DirectoryColumnLayout::default());
    }

    #[test]
    fn drift_free_long_drag_matches_one_total_drag() {
        let layout = DirectoryColumnLayout::default();
        let snap = layout.start_drag(700.0, CHROME);
        let stepped = (0..37)
            .fold((layout, 0.0_f32), |(acc, moved), i| {
                // Each pointer move reports the total distance from drag
                // start; fractional deltas never sum to a whole.
                let moved = moved + 0.7 + i as f32 * 0.113;
                (acc.apply_boundary_drag(&snap, moved), moved)
            })
            .0;
        let total: f32 = (0..37).map(|i| 0.7 + i as f32 * 0.113).sum();
        let one_shot = layout.apply_boundary_drag(&snap, total);
        // Both paths compute from the same snapshot, so 37 pointer moves
        // land exactly where one total drag does.
        assert_eq!(stepped, one_shot);
    }

    #[test]
    fn drags_work_for_every_visible_column_subset() {
        let layout = DirectoryColumnLayout::default();
        // 4-column (700), 3-column (440: no Kind), 2-column (300: Size only).
        for available in [700.0, 440.0, 300.0] {
            let snap = layout.start_drag(available, CHROME);
            // Interior borders: every visible trailing column, plus Name.
            for left in [
                DirectoryColumn::Name,
                DirectoryColumn::DateModified,
                DirectoryColumn::Size,
                DirectoryColumn::Kind,
            ] {
                let next = layout.apply_interior_drag(&snap, left, 10.0);
                let resolved = next.resolve(available, CHROME);
                assert!(
                    resolved.name_width >= NAME_MIN_WIDTH,
                    "{available} {left:?}"
                );
                // Every visible trailing column stays within its bounds and
                // the layout still fits: Name keeps its floor and the total
                // never exceeds the usable width. Shrinking a trailing
                // column may legitimately re-reveal a hidden one.
                for col in &resolved.visible {
                    let (min, max) = (64.0, 260.0);
                    assert!(
                        col.width >= min && col.width <= max,
                        "{available} {left:?} {col:?}"
                    );
                }
                let total =
                    resolved.visible.iter().map(|c| c.width).sum::<f32>() + resolved.name_width;
                assert!(
                    total <= (available - CHROME) + 0.001,
                    "{available} {left:?} {total}"
                );
            }
            let next = layout.apply_boundary_drag(&snap, -15.0);
            let resolved = next.resolve(available, CHROME);
            assert!(resolved.name_width >= NAME_MIN_WIDTH);
            // Responsive gating may re-reveal a column freed by the shrink;
            // only the Name floor and fit invariants matter here.
            // A snapshot with no trailing columns drags to a no-op.
            let empty = DirectoryColumnLayout::default().start_drag(100.0, CHROME);
            assert_eq!(empty.trailing.len(), 0);
            assert_eq!(layout.apply_boundary_drag(&empty, 20.0), layout);
            assert_eq!(
                layout.apply_interior_drag(&empty, DirectoryColumn::Name, 20.0),
                layout
            );
        }
    }

    #[test]
    fn every_resolved_column_carries_alignment() {
        let resolved = DirectoryColumnLayout::default().resolve(700.0, CHROME);
        for col in resolved.columns() {
            assert_eq!(col.alignment, col.column.alignment());
        }
    }
}

/// Sort order of one directory surface (#503). Runtime-only, like widths.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColumnSort {
    pub column: DirectoryColumn,
    pub descending: bool,
}

impl Default for ColumnSort {
    fn default() -> Self {
        Self {
            column: DirectoryColumn::Name,
            descending: false,
        }
    }
}

impl ColumnSort {
    /// A header click: the same column reverses, another starts ascending.
    pub fn click(&mut self, column: DirectoryColumn) {
        *self = Self {
            column,
            descending: self.column == column && !self.descending,
        };
    }
}

/// The raw values a directory row sorts by.
#[derive(Debug, Clone, Copy)]
pub struct SortFields<'a> {
    pub folder: bool,
    /// `None` when unknown; sorts below every known size.
    pub size: Option<u64>,
    /// Modification time in seconds since the epoch.
    pub modified: Option<i64>,
    pub kind: &'a str,
}

/// Compare two rows under `sort`. Folders always lead; column ties fall back
/// to the Name order. `natural` is the platform's natural string order and
/// `name` the full ascending Name comparison of the two entries.
pub fn compare_rows(
    sort: ColumnSort,
    a: SortFields<'_>,
    b: SortFields<'_>,
    natural: impl Fn(&str, &str) -> std::cmp::Ordering,
    name: impl Fn() -> std::cmp::Ordering,
) -> std::cmp::Ordering {
    let directed = |order: std::cmp::Ordering| {
        if sort.descending {
            order.reverse()
        } else {
            order
        }
    };
    b.folder.cmp(&a.folder).then_with(|| match sort.column {
        DirectoryColumn::Name => directed(name()),
        DirectoryColumn::DateModified => directed(a.modified.cmp(&b.modified)).then_with(&name),
        DirectoryColumn::Size => directed(a.size.cmp(&b.size)).then_with(&name),
        DirectoryColumn::Kind => directed(natural(a.kind, b.kind)).then_with(&name),
    })
}

#[cfg(test)]
mod sort_tests {
    use super::*;

    type Entry = (&'static str, bool, Option<u64>, Option<i64>, &'static str);

    fn sorted(column: DirectoryColumn, descending: bool) -> Vec<&'static str> {
        let mut rows: Vec<Entry> = vec![
            ("c.txt", false, Some(10), Some(3), "TXT"),
            ("b", true, None, Some(1), "Folder"),
            ("a.md", false, Some(30), Some(2), "MD"),
            ("d.md", false, Some(10), Some(2), "MD"),
            ("z", true, None, Some(9), "Folder"),
        ];
        let sort = ColumnSort { column, descending };
        rows.sort_by(|a, b| {
            let fields = |e: &Entry| SortFields {
                folder: e.1,
                size: e.2,
                modified: e.3,
                kind: e.4,
            };
            compare_rows(sort, fields(a), fields(b), str::cmp, || a.0.cmp(b.0))
        });
        rows.into_iter().map(|e| e.0).collect()
    }

    #[test]
    fn every_column_sorts_both_ways_with_folders_first_and_name_ties() {
        use DirectoryColumn::*;
        for (column, ascending, descending) in [
            (
                Name,
                ["b", "z", "a.md", "c.txt", "d.md"],
                ["z", "b", "d.md", "c.txt", "a.md"],
            ),
            (
                DateModified,
                ["b", "z", "a.md", "d.md", "c.txt"],
                ["z", "b", "c.txt", "a.md", "d.md"],
            ),
            (
                Size,
                ["b", "z", "c.txt", "d.md", "a.md"],
                ["b", "z", "a.md", "c.txt", "d.md"],
            ),
            (
                Kind,
                ["b", "z", "a.md", "d.md", "c.txt"],
                ["b", "z", "c.txt", "a.md", "d.md"],
            ),
        ] {
            assert_eq!(sorted(column, false), ascending, "{column:?} ascending");
            assert_eq!(sorted(column, true), descending, "{column:?} descending");
        }
    }

    #[test]
    fn a_second_click_reverses_and_another_column_starts_ascending() {
        let mut sort = ColumnSort::default();
        assert_eq!(sort.column, DirectoryColumn::Name);
        sort.click(DirectoryColumn::Size);
        assert!(!sort.descending);
        sort.click(DirectoryColumn::Size);
        assert!(sort.descending);
        sort.click(DirectoryColumn::Kind);
        assert_eq!(
            (sort.column, sort.descending),
            (DirectoryColumn::Kind, false)
        );
    }
}
