//! Pure PDF text-selection model: transitions, hit-testing, line grouping and
//! clipboard serialization over a per-page text layout. GPUI-free and
//! pdfium-free; the layout is produced by the omni-pane pdfium worker.

/// Normalized 0..1 page-relative rectangle (origin top-left).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SelectionRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl SelectionRect {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    fn right(&self) -> f32 {
        self.x + self.w
    }

    fn bottom(&self) -> f32 {
        self.y + self.h
    }

    fn center_x(&self) -> f32 {
        self.x + self.w / 2.0
    }

    fn center_y(&self) -> f32 {
        self.y + self.h / 2.0
    }

    fn union(&self, other: &SelectionRect) -> SelectionRect {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        SelectionRect {
            x,
            y,
            w: self.right().max(other.right()) - x,
            h: self.bottom().max(other.bottom()) - y,
        }
    }
}

/// One Unicode scalar of page text: its scalar index in [`PageTextLayout::text`],
/// its normalized rectangle, and the index of the line it belongs to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CharBox {
    pub index: usize,
    pub rect: SelectionRect,
    pub line: usize,
}

/// Per-page text layout produced by the pdfium worker: page text in reading
/// order plus one `CharBox` per Unicode scalar, in the same order.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct PageTextLayout {
    pub text: String,
    pub chars: Vec<CharBox>,
}

/// A normalized selection over scalar indices (`start <= end`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    pub start: usize,
    pub end: usize,
}

/// Selection state machine over one page's [`PageTextLayout`]. The anchor is
/// fixed when the selection starts (or when shift-extending an existing
/// selection) and only the head moves, so shift-extension is always derived
/// from the original press point.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SelectionModel {
    anchor: Option<usize>,
    head: Option<usize>,
}

/// Selected characters grouped into one rectangle per run of consecutive
/// characters on the same line.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LineRect {
    pub line: usize,
    pub rect: SelectionRect,
}

impl SelectionModel {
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

    /// Start a new selection at the character nearest page-relative point
    /// (`x`, `y`), dropping any previous selection and fixing the anchor.
    pub fn begin(&mut self, layout: &PageTextLayout, x: f32, y: f32) -> Selection {
        let index = hit_test(layout, x, y);
        self.anchor = Some(index);
        self.head = Some(index);
        Selection {
            start: index,
            end: index,
        }
    }

    /// Move the selection head to the character nearest (`x`, `y`), keeping
    /// the anchor fixed at where the selection started. Extending a collapsed
    /// selection past its anchor starts covering characters.
    pub fn extend(&mut self, layout: &PageTextLayout, x: f32, y: f32) -> Selection {
        let index = hit_test(layout, x, y);
        if self.anchor.is_none() {
            self.begin(layout, x, y);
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

fn layout_chars(layout: &PageTextLayout) -> &[CharBox] {
    &layout.chars
}

fn char_at_index(layout: &PageTextLayout, index: usize) -> Option<&CharBox> {
    layout_chars(layout)
        .binary_search_by(|c| c.index.cmp(&index))
        .ok()
        .and_then(|pos| layout_chars(layout).get(pos))
}

/// Hit-test a page-relative point: nearest line vertically (by line bbox
/// distance), then nearest character horizontally (by rect center), clamping
/// past the ends of each line. Empty layouts yield index 0.
pub fn hit_test(layout: &PageTextLayout, x: f32, y: f32) -> usize {
    let chars = layout_chars(layout);
    let Some(first) = chars.first() else {
        return 0;
    };

    // Group char positions per line, keeping reading order.
    let mut lines: Vec<(usize, (f32, f32))> = Vec::new(); // (line, (y_top, y_bottom))
    for c in chars {
        match lines.last_mut() {
            Some((line, span)) if *line == c.line => {
                span.0 = span.0.min(c.rect.y);
                span.1 = span.1.max(c.rect.bottom());
            }
            _ => lines.push((c.line, (c.rect.y, c.rect.bottom()))),
        }
    }

    // Nearest line vertically by distance to its bbox.
    let line_index = lines
        .iter()
        .enumerate()
        .min_by(|a, b| {
            let da = line_distance(a.1.1, y);
            let db = line_distance(b.1.1, y);
            da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|(pos, _)| pos)
        .unwrap_or(0);
    let _ = first;

    // Nearest char horizontally within that line, by rect center distance.
    let mut best: Option<(f32, usize)> = None;
    for c in chars {
        if c.line != lines[line_index].0 {
            continue;
        }
        let d = (c.rect.center_x() - x).abs();
        match best {
            Some((bd, _)) if bd <= d => {}
            _ => best = Some((d, c.index)),
        }
    }
    best.map(|(_, index)| index).unwrap_or_else(|| first.index)
}

fn line_distance(span: (f32, f32), y: f32) -> f32 {
    if y < span.0 {
        span.0 - y
    } else if y > span.1 {
        y - span.1
    } else {
        0.0
    }
}

/// Group the selected characters into per-line rectangles: consecutive
/// selected scalars on the same line merge into one rect; a gap (a skipped
/// index or a line change) starts a new rect. `CharBox.index` is a byte
/// offset, so adjacency is measured with the previous scalar's UTF-8 length
/// (multi-byte scalars stay in one run). Returns rects in reading order.
pub fn selection_rects(layout: &PageTextLayout, selection: Selection) -> Vec<LineRect> {
    let mut rects = Vec::new();
    let mut run: Option<(usize, SelectionRect, usize, usize)> = None; // (line, rect, prev_index, prev_scalar_len)
    for c in layout_chars(layout) {
        if c.index < selection.start || c.index >= selection.end {
            continue;
        }
        match &mut run {
            Some((line, rect, prev, prev_len))
                if *line == c.line && c.index == *prev + *prev_len =>
            {
                *rect = rect.union(&c.rect);
                *prev = c.index;
                *prev_len = layout.text[c.index..]
                    .chars()
                    .next()
                    .map(char::len_utf8)
                    .unwrap_or(1);
            }
            _ => {
                if let Some((line, rect, _, _)) = run.take() {
                    rects.push(LineRect { line, rect });
                }
                let scalar_len = layout.text[c.index..]
                    .chars()
                    .next()
                    .map(char::len_utf8)
                    .unwrap_or(1);
                run = Some((c.line, c.rect, c.index, scalar_len));
            }
        }
    }
    if let Some((line, rect, _, _)) = run {
        rects.push(LineRect { line, rect });
    }
    rects
}

/// Serialize the selection in reading order, one line per row of selected
/// text, with `'\n'` between lines.
pub fn selection_text(layout: &PageTextLayout, selection: Selection) -> String {
    let mut out = String::new();
    let mut current_line: Option<usize> = None;
    for c in layout_chars(layout) {
        if c.index < selection.start || c.index >= selection.end {
            continue;
        }
        if current_line.is_some_and(|l| l != c.line) {
            out.push('\n');
        }
        current_line = Some(c.line);
        let scalar = match layout.text[c.index..].chars().next() {
            Some(ch) => ch,
            None => continue,
        };
        out.push(scalar);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHAR_W: f32 = 0.1;
    const LINE_H: f32 = 0.1;

    /// Build a layout of evenly spaced single-scalar lines: each line's text
    /// starts at the given y, chars run left to right at 0.1 width steps.
    fn layout_of(lines: &[&str]) -> PageTextLayout {
        let mut layout = PageTextLayout::default();
        for (line_no, line) in lines.iter().enumerate() {
            for (i, ch) in line.chars().enumerate() {
                let index = layout.text.len();
                layout.text.push(ch);
                layout.chars.push(CharBox {
                    index,
                    rect: SelectionRect::new(
                        i as f32 * CHAR_W,
                        line_no as f32 * LINE_H,
                        CHAR_W,
                        LINE_H,
                    ),
                    line: line_no,
                });
            }
        }
        layout
    }

    fn sel(model: &SelectionModel) -> Selection {
        model.selection().expect("selection present")
    }

    #[test]
    fn begin_selects_single_char_at_point_and_replaces_previous() {
        let layout = layout_of(&["abc", "def"]);
        let mut model = SelectionModel::new();
        assert!(model.is_empty());

        model.begin(&layout, 0.05, 0.05);
        assert_eq!(sel(&model), Selection { start: 0, end: 0 });

        model.begin(&layout, 0.15, 0.05);
        assert_eq!(sel(&model), Selection { start: 1, end: 1 });
    }

    #[test]
    fn extend_moves_head_keeping_anchor_normalized() {
        let layout = layout_of(&["abc", "def"]);
        let mut model = SelectionModel::new();
        model.begin(&layout, 0.05, 0.05);
        model.extend(&layout, 0.15, 0.05);
        assert_eq!(sel(&model), Selection { start: 0, end: 2 });

        // Extend further forward covers the char under the head.
        model.extend(&layout, 0.25, 0.05);
        assert_eq!(sel(&model), Selection { start: 0, end: 3 });

        model.extend(&layout, 0.05, 0.05);
        assert_eq!(sel(&model), Selection { start: 0, end: 0 });
    }

    #[test]
    fn extend_on_empty_selection_starts_at_head() {
        let layout = layout_of(&["abc"]);
        let mut model = SelectionModel::new();
        model.extend(&layout, 0.15, 0.05);
        assert_eq!(sel(&model), Selection { start: 1, end: 1 });
    }

    #[test]
    fn shift_extend_keeps_the_original_anchor_through_direction_reversals() {
        // begin@e (index 4) -> shift@b -> {1,5}; shifting back past the
        // anchor to @f (index 5) must re-derive from the fixed anchor (4),
        // giving {4,6}, not extend the normalized {1,5} into {1,7}.
        let layout = layout_of(&["abcdefg"]);
        let mut model = SelectionModel::new();
        model.begin(&layout, 0.45, 0.05); // char e (index 4)
        model.extend(&layout, 0.15, 0.05); // char b (index 1)
        assert_eq!(sel(&model), Selection { start: 1, end: 5 });
        model.extend(&layout, 0.55, 0.05); // char f (index 5)
        assert_eq!(sel(&model), Selection { start: 4, end: 6 });
    }

    #[test]
    fn clear_empties_selection() {
        let layout = layout_of(&["abc"]);
        let mut model = SelectionModel::new();
        model.begin(&layout, 0.05, 0.05);
        model.clear();
        assert!(model.is_empty());
        assert_eq!(model.selection(), None);
    }

    #[test]
    fn hit_test_picks_nearest_line_vertically_then_nearest_char_horizontally() {
        let layout = layout_of(&["abc", "def"]);
        // Point on line 0 near char b.
        assert_eq!(hit_test(&layout, 0.16, 0.05), 1);
        // Same x, vertically closer to line 1 (bbox spans 0.1..0.2).
        assert_eq!(hit_test(&layout, 0.16, 0.14), 4);
        // Far below the last line clamps to the nearest line's nearest char.
        assert_eq!(hit_test(&layout, 0.16, 0.9), 4);
    }

    #[test]
    fn hit_test_clamps_past_line_ends() {
        let layout = layout_of(&["abc"]);
        // Past the right edge of the only line clamps to its last char.
        assert_eq!(hit_test(&layout, 0.95, 0.05), 2);
        // Before the left edge clamps to its first char.
        assert_eq!(hit_test(&layout, -0.5, 0.05), 0);
    }

    #[test]
    fn hit_test_on_empty_layout_yields_zero() {
        let layout = PageTextLayout::default();
        assert_eq!(hit_test(&layout, 0.5, 0.5), 0);
    }

    #[test]
    fn selection_rects_group_consecutive_chars_per_line() {
        let layout = layout_of(&["abc", "def"]);
        let rects = selection_rects(&layout, Selection { start: 0, end: 6 });
        assert_eq!(
            rects,
            vec![
                LineRect {
                    line: 0,
                    rect: SelectionRect::new(0.0, 0.0, 0.3, LINE_H),
                },
                LineRect {
                    line: 1,
                    rect: SelectionRect::new(0.0, 0.1, 0.3, LINE_H),
                },
            ]
        );
    }

    #[test]
    fn selection_rects_split_at_gaps_within_a_line() {
        let layout = layout_of(&["abcd"]);
        // Only chars 0 and 2..3 selected; the gap at index 1 splits the run.
        let gapped = merge_rects(&layout, &[0, 2, 3]);
        assert_eq!(gapped.len(), 2);
        assert_eq!(gapped[0].rect, SelectionRect::new(0.0, 0.0, CHAR_W, LINE_H));
        assert_eq!(gapped[1].rect, SelectionRect::new(0.2, 0.0, 0.2, LINE_H));
    }

    fn merge_rects(layout: &PageTextLayout, indices: &[usize]) -> Vec<LineRect> {
        // Build a layout keeping only the given scalar indices (gaps intact)
        // and select the full span so grouping must split at the gap.
        let mut sub = PageTextLayout::default();
        for &i in indices {
            if let Some(c) = char_at_index(layout, i) {
                sub.text.push_str(&layout.text[i..i + 1]);
                sub.chars.push(*c);
            }
        }
        selection_rects(
            &sub,
            Selection {
                start: 0,
                end: layout.text.len(),
            },
        )
    }

    #[test]
    fn selection_text_reads_in_order_with_newline_between_lines() {
        let layout = layout_of(&["abc", "def"]);
        let mut model = SelectionModel::new();
        model.begin(&layout, 0.05, 0.05);
        model.extend(&layout, 0.25, 0.15); // line 0 through line 1 char f
        assert_eq!(selection_text(&layout, sel(&model)), "abc\ndef");
    }

    #[test]
    fn selection_text_of_empty_selection_is_empty() {
        let layout = layout_of(&["abc"]);
        assert_eq!(selection_text(&layout, Selection { start: 1, end: 1 }), "");
    }

    #[test]
    fn selection_rects_merge_multi_byte_scalars_into_one_run() {
        // Byte offsets advance by more than one per scalar (é, 中, emoji are
        // 2/3/4 bytes), but contiguous scalars still form a single rect.
        let layout = layout_of(&["aé中😀b"]);
        assert_eq!(layout.text.len(), 1 + 2 + 3 + 4 + 1);
        let rects = selection_rects(
            &layout,
            Selection {
                start: 0,
                end: layout.text.len(),
            },
        );
        assert_eq!(rects.len(), 1);
        assert_eq!(rects[0].rect, SelectionRect::new(0.0, 0.0, 0.5, LINE_H));
        assert_eq!(
            selection_text(
                &layout,
                Selection {
                    start: 0,
                    end: layout.text.len()
                }
            ),
            "aé中😀b"
        );
    }

    #[test]
    fn hit_test_and_rects_survive_zoom_via_normalized_mapping() {
        // The viewer maps every pointer position to a normalized page point,
        // so the same character must be hit — and the same normalized
        // highlight rect produced — at any zoom scale.
        let layout = layout_of(&["abcdef"]);
        for scale in [1.0f32, 2.0, 4.0] {
            let (dw, dh) = (612.0 * scale, 792.0 * scale);
            // A pixel point over the third char, mapped back to normalized
            // page space the way page_point_in_card does in the viewer.
            let (rx, ry) = ((0.25 * dw) / dw, (0.02 * dh) / dh);
            assert_eq!(hit_test(&layout, rx, ry), 2, "scale {scale}");
            let rects = selection_rects(&layout, Selection { start: 0, end: 3 });
            assert_eq!(rects.len(), 1, "scale {scale}");
            assert_eq!(rects[0].rect, SelectionRect::new(0.0, 0.0, 0.3, LINE_H));
        }
    }
}
