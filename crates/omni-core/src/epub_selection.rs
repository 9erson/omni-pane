//! Pure EPUB chapter text-selection model: a line map over a chapter's plain
//! text, hit-testing from (line, byte-in-line) pairs, an anchor/head state
//! machine whose shift-extension always re-derives from the fixed anchor,
//! per-line highlight spans and a reading-order copy serializer. GPUI-free;
//! the pane maps pointer events into (line, byte) coordinates and drives
//! this model, mirroring the PDF selection module's contract (#394).

/// A normalized selection over byte offsets in the chapter's plain text
/// (`start <= end`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    pub start: usize,
    pub end: usize,
}

/// Byte-offset line map over a chapter's plain text: one span per rendered
/// line, in reading order. Line breaks (`'\n'`) separate the spans and are
/// not themselves part of any line.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChapterLineMap {
    text: String,
    line_starts: Vec<usize>,
    line_ends: Vec<usize>,
}

impl ChapterLineMap {
    /// Build the map by splitting the chapter text on `'\n'`.
    pub fn new(text: &str) -> Self {
        let mut map = Self {
            text: text.to_owned(),
            line_starts: Vec::new(),
            line_ends: Vec::new(),
        };
        let mut start = 0usize;
        for row in text.split('\n') {
            map.line_starts.push(start);
            map.line_ends.push(start + row.len());
            start += row.len() + 1;
        }
        map
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn line_count(&self) -> usize {
        self.line_starts.len()
    }

    /// The line's text (no trailing `'\n'`).
    pub fn line_text(&self, line: usize) -> &str {
        let (start, end) = self.line_span(line);
        &self.text[start..end]
    }

    /// The line's byte span in the chapter text (`[start, end)`).
    pub fn line_span(&self, line: usize) -> (usize, usize) {
        let line = line.min(self.line_starts.len().saturating_sub(1));
        match self.line_starts.get(line) {
            Some(&start) => (start, self.line_ends[line]),
            None => (0, 0),
        }
    }
}

/// Hit-test a `(line, byte-in-line)` pair into a global byte offset,
/// clamping the line into range and the byte into the line's span. Empty
/// maps yield 0.
pub fn hit_test(map: &ChapterLineMap, line: usize, byte_in_line: usize) -> usize {
    let (start, end) = map.line_span(line);
    start + byte_in_line.min(end - start)
}

/// Selection state machine over one chapter's [`ChapterLineMap`]. The anchor
/// is fixed when the selection starts (or when shift-extending an existing
/// selection) and only the head moves, so shift-extension is always derived
/// from the original press point — including through direction reversals.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChapterSelectionModel {
    anchor: Option<usize>,
    head: Option<usize>,
}

impl ChapterSelectionModel {
    pub fn new() -> Self {
        Self {
            anchor: None,
            head: None,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.anchor.is_none()
    }

    /// The normalized selection range, re-derived from the fixed anchor and
    /// the current head on every access. The character under the head is
    /// included (`end` is exclusive one past it).
    pub fn selection(&self) -> Option<Selection> {
        match (self.anchor, self.head) {
            (Some(a), Some(h)) if h > a => Some(Selection {
                start: a,
                end: h + 1,
            }),
            (Some(a), Some(h)) if h < a => Some(Selection {
                start: h,
                end: a + 1,
            }),
            (Some(a), _) => Some(Selection { start: a, end: a }),
            (None, _) => None,
        }
    }

    /// Start a new selection at the offset hit by (`line`, `byte_in_line`),
    /// dropping any previous selection and fixing the anchor.
    pub fn begin(&mut self, map: &ChapterLineMap, line: usize, byte_in_line: usize) -> Selection {
        let index = hit_test(map, line, byte_in_line);
        self.anchor = Some(index);
        self.head = Some(index);
        Selection {
            start: index,
            end: index,
        }
    }

    /// Move the selection head to the offset hit by (`line`,
    /// `byte_in_line`), keeping the anchor fixed at where the selection
    /// started. Extending without a selection starts one at the head.
    pub fn extend(&mut self, map: &ChapterLineMap, line: usize, byte_in_line: usize) -> Selection {
        let index = hit_test(map, line, byte_in_line);
        if self.anchor.is_none() {
            self.begin(map, line, byte_in_line);
        } else {
            self.head = Some(index);
        }
        self.selection().unwrap_or(Selection {
            start: index,
            end: index,
        })
    }

    /// Clear the selection.
    pub fn clear(&mut self) {
        self.anchor = None;
        self.head = None;
    }
}

/// Snap a byte offset down to the nearest scalar boundary (defensive: the
/// pane's hit-tests already yield glyph byte indexes, but a mid-scalar
/// offset must never split a multi-byte scalar in a copied run).
fn floor_scalar_boundary(text: &str, mut offset: usize) -> usize {
    offset = offset.min(text.len());
    while offset > 0 && !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

/// Selected characters grouped per line: one `(line, start, end)` span over
/// the chapter text per intersecting line, in reading order. Byte spans are
/// scalar-boundary aligned: both selection edges snap down to the nearest
/// scalar boundary, so multi-byte scalars never split.
pub fn selection_line_spans(
    map: &ChapterLineMap,
    selection: Selection,
) -> Vec<(usize, usize, usize)> {
    let mut spans = Vec::new();
    let start = floor_scalar_boundary(map.text(), selection.start);
    let end = floor_scalar_boundary(map.text(), selection.end);
    if start >= end {
        return spans;
    }
    for line in 0..map.line_count() {
        let (line_start, line_end) = map.line_span(line);
        if line_end <= selection.start || line_start >= selection.end {
            continue;
        }
        spans.push((line, line_start.max(start), line_end.min(end)));
    }
    spans
}

/// Serialize the selection in reading order, one rendered line per row, with
/// `'\n'` between lines. Multi-byte scalars copy intact (byte slicing over
/// scalar-aligned spans).
pub fn selection_text(map: &ChapterLineMap, selection: Selection) -> String {
    let mut out = String::new();
    for (_, start, end) in selection_line_spans(map, selection) {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&map.text[start..end]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Three-line fixture: "alpha", "béta" (multi-byte é), "" (empty line),
    /// "delta". Byte offsets: alpha 0..5, béta 6..11, empty 12..12, delta
    /// 13..18.
    fn map_of() -> ChapterLineMap {
        ChapterLineMap::new("alpha\nbéta\n\ndelta")
    }

    #[test]
    fn line_map_splits_on_newlines_and_reports_spans() {
        let map = map_of();
        assert_eq!(map.line_count(), 4);
        assert_eq!(map.line_text(0), "alpha");
        assert_eq!(map.line_text(1), "béta");
        assert_eq!(map.line_text(2), "");
        assert_eq!(map.line_text(3), "delta");
        assert_eq!(map.line_span(1), (6, 11));
        assert_eq!(map.line_span(2), (12, 12));
    }

    #[test]
    fn line_map_of_empty_text_has_one_empty_line() {
        let map = ChapterLineMap::new("");
        assert_eq!(map.line_count(), 1);
        assert_eq!(map.line_text(0), "");
        assert_eq!(map.line_span(0), (0, 0));
    }

    #[test]
    fn hit_test_maps_line_and_byte_clamping_both() {
        let map = map_of();
        assert_eq!(hit_test(&map, 0, 0), 0);
        assert_eq!(hit_test(&map, 1, 1), 7); // é start byte
        // Byte past the line end clamps into the line's span.
        assert_eq!(hit_test(&map, 0, 99), 5);
        // Line past the end clamps to the last line's start.
        assert_eq!(hit_test(&map, 99, 0), 13);
        // The empty line clamps to its single offset.
        assert_eq!(hit_test(&map, 2, 5), 12);
        assert_eq!(hit_test(&ChapterLineMap::new(""), 0, 0), 0);
    }

    fn sel(model: &ChapterSelectionModel) -> Selection {
        model.selection().expect("selection present")
    }

    #[test]
    fn begin_selects_single_offset_at_point_and_replaces_previous() {
        let map = map_of();
        let mut model = ChapterSelectionModel::new();
        assert!(model.is_empty());

        model.begin(&map, 0, 0);
        assert_eq!(sel(&model), Selection { start: 0, end: 0 });

        model.begin(&map, 1, 2);
        assert_eq!(sel(&model), Selection { start: 8, end: 8 });
    }

    #[test]
    fn extend_moves_head_keeping_anchor_normalized() {
        let map = map_of();
        let mut model = ChapterSelectionModel::new();
        model.begin(&map, 0, 1);
        model.extend(&map, 1, 1);
        assert_eq!(sel(&model), Selection { start: 1, end: 8 });

        // Extending back to the anchor collapses the selection to it.
        model.extend(&map, 0, 1);
        assert_eq!(sel(&model), Selection { start: 1, end: 1 });
    }

    #[test]
    fn extend_on_empty_selection_starts_at_head() {
        let map = map_of();
        let mut model = ChapterSelectionModel::new();
        model.extend(&map, 3, 2);
        assert_eq!(sel(&model), Selection { start: 15, end: 15 });
    }

    #[test]
    fn shift_extend_keeps_the_original_anchor_through_direction_reversals() {
        // begin at 'l' (offset 2) -> extend back to 'a' (offset 0) gives
        // {0,3}; extending forward past the anchor to 'a' in delta (offset
        // 13) must re-derive from the fixed anchor (2), giving {2,14} — not
        // extend the normalized {0,3} into {0,14}.
        let map = map_of();
        let mut model = ChapterSelectionModel::new();
        model.begin(&map, 0, 2);
        model.extend(&map, 0, 0);
        assert_eq!(sel(&model), Selection { start: 0, end: 3 });
        model.extend(&map, 3, 0);
        assert_eq!(sel(&model), Selection { start: 2, end: 14 });
    }

    #[test]
    fn clear_empties_selection() {
        let map = map_of();
        let mut model = ChapterSelectionModel::new();
        model.begin(&map, 0, 0);
        model.clear();
        assert!(model.is_empty());
        assert_eq!(model.selection(), None);
    }

    #[test]
    fn selection_line_spans_cover_intersecting_lines_in_reading_order() {
        let map = map_of();
        // From 'pha' (offset 2) through 'bé' (offset 9): line 0 keeps 2..5,
        // line 1 keeps 6..9; the empty line between them is skipped (nothing
        // to highlight), and line 3 is untouched.
        assert_eq!(
            selection_line_spans(&map, Selection { start: 2, end: 9 }),
            vec![(0, 2, 5), (1, 6, 9)]
        );
        // A selection touching only the empty line yields its empty span.
        assert_eq!(
            selection_line_spans(&map, Selection { start: 12, end: 12 }),
            Vec::new()
        );
    }

    #[test]
    fn selection_text_reads_in_order_with_newline_between_lines() {
        let map = map_of();
        let mut model = ChapterSelectionModel::new();
        model.begin(&map, 0, 2);
        model.extend(&map, 3, 2); // "pha" .. "del"
        assert_eq!(selection_text(&map, sel(&model)), "pha\nbéta\n\ndel");
    }

    #[test]
    fn selection_text_of_empty_selection_is_empty() {
        let map = map_of();
        assert_eq!(selection_text(&map, Selection { start: 3, end: 3 }), "");
    }

    #[test]
    fn selection_preserves_multi_byte_scalars_intact() {
        // é occupies bytes 7..9 in "béta"; selections at either scalar
        // boundary must slice whole scalars only.
        let map = map_of();
        assert_eq!(selection_text(&map, Selection { start: 7, end: 9 }), "é");
        // A selection edge landing mid-scalar snaps down to the boundary.
        assert_eq!(selection_text(&map, Selection { start: 6, end: 8 }), "b");
        // start 8 lands inside é (bytes 7..9) and snaps down to 7.
        let spans = selection_line_spans(&map, Selection { start: 8, end: 11 });
        assert_eq!(spans, vec![(1, 7, 11)]);
        assert_eq!(selection_text(&map, Selection { start: 8, end: 11 }), "éta");
    }

    #[test]
    fn trailing_newline_of_chapter_text_is_its_own_empty_line() {
        // extract_chapter returns plain text ending in '\n'; the map keeps a
        // final empty line so hit-testing below the last row clamps there.
        let map = ChapterLineMap::new("one\n");
        assert_eq!(map.line_count(), 2);
        assert_eq!(map.line_text(1), "");
        assert_eq!(map.line_span(1), (4, 4));
        // Selecting through the trailing newline copies the break too.
        assert_eq!(
            selection_text(&map, Selection { start: 0, end: 5 }),
            "one\n"
        );
    }
}
