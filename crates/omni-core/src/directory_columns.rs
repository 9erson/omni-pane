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
    /// priority order (Size, then Date Modified, then Kind) as space allows.
    /// Zero or ultra-narrow widths produce a Name-only layout with no
    /// negative widths or panics.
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

    #[test]
    fn every_resolved_column_carries_alignment() {
        let resolved = DirectoryColumnLayout::default().resolve(700.0, CHROME);
        for col in resolved.columns() {
            assert_eq!(col.alignment, col.column.alignment());
        }
    }
}
