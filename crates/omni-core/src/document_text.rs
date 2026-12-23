//! Shared, GPUI-free document-text model for editable text documents.
//! DOCX, ODT and RTF readers map their formats into these types, and the
//! shared rich-text control operations act on the mapped model. Shaped like
//! `omni_core::markdown` (`Run`/`RunStyle`/`Block`) but flat: one block
//! sequence, list membership carried per paragraph as kind plus nesting
//! depth so viewers keep their numbering and rendering behavior local.

/// Active inline formatting flags carried on a text run.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RunStyle {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    /// An external http(s) link target; other schemes stay `None`.
    pub link: Option<String>,
}

/// Inline content of one paragraph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Run {
    Span { text: String, style: RunStyle },
}

impl Run {
    /// Construct an unstyled text run.
    pub fn plain(text: impl Into<String>) -> Self {
        Self::Span {
            text: text.into(),
            style: RunStyle::default(),
        }
    }

    /// Extract visible text.
    pub fn as_text(&self) -> &str {
        match self {
            Self::Span { text, .. } => text,
        }
    }
}

/// List flavor of a list paragraph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListKind {
    Ordered,
    Bullet,
}

/// List membership carried on a paragraph: kind plus nesting depth
/// (`0` is the outermost level). The viewer owns numbering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListMark {
    pub kind: ListKind,
    pub depth: u8,
}

/// Deepest list nesting the control operations preserve; deeper input
/// clamps here.
pub const MAX_LIST_DEPTH: u8 = 8;

/// One paragraph: styled runs plus optional list membership.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Paragraph {
    pub runs: Vec<Run>,
    pub list: Option<ListMark>,
}

/// One table cell: plain paragraphs (lists never nest inside cells).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Cell {
    pub paragraphs: Vec<Paragraph>,
}

/// One block. Heading levels follow the OOXML convention: `0` is a title,
/// `1..=6` are heading levels 1 to 6.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    Heading { level: u8, runs: Vec<Run> },
    Paragraph(Paragraph),
    Table { rows: Vec<Vec<Cell>> },
}

/// The document: one flat block sequence.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Document {
    pub blocks: Vec<Block>,
}

/// Visible text of one paragraph: run texts concatenated.
fn paragraph_text(paragraph: &Paragraph) -> String {
    paragraph.runs.iter().map(Run::as_text).collect()
}

/// Visible text of one cell: paragraph texts joined by `\n`.
fn cell_text(cell: &Cell) -> String {
    cell.paragraphs
        .iter()
        .map(paragraph_text)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Visible text of one table row: cell texts joined by `\t`.
fn row_text(row: &[Cell]) -> String {
    row.iter().map(cell_text).collect::<Vec<_>>().join("\t")
}

/// Flattened plain-text entries: one per paragraph-like unit. Table rows
/// contribute one entry per row so the flattened text has one entry per
/// editable line group, matching how viewers materialize their text buffer.
fn text_entries(doc: &Document) -> Vec<String> {
    let mut entries = Vec::new();
    for block in &doc.blocks {
        match block {
            Block::Heading { runs, .. } => {
                entries.push(runs.iter().map(Run::as_text).collect());
            }
            Block::Paragraph(paragraph) => entries.push(paragraph_text(paragraph)),
            Block::Table { rows } => {
                for row in rows {
                    entries.push(row_text(row));
                }
            }
        }
    }
    entries
}

/// Flattened plain text: text entries joined by blank-line paragraph
/// breaks (`\n\n`). Editable viewers derive their plain-text buffer from
/// this mapping.
pub fn plain_text(doc: &Document) -> String {
    text_entries(doc).join("\n\n")
}

// ---------------------------------------------------------------------------
// Control operations
// ---------------------------------------------------------------------------

/// Toggles bold over a byte range of the flattened plain text. The range
/// is clamped; an empty range is a no-op. Every non-whitespace character
/// inside the range ends up bold when any lacked the flag, and plain when
/// all had it. Table cells are never touched.
pub fn toggle_bold(doc: &mut Document, range: std::ops::Range<usize>) {
    toggle_flag(doc, range, |style| style.bold, |style, on| style.bold = on);
}

/// Toggles italic over a byte range; see `toggle_bold` for semantics.
pub fn toggle_italic(doc: &mut Document, range: std::ops::Range<usize>) {
    toggle_flag(
        doc,
        range,
        |style| style.italic,
        |style, on| style.italic = on,
    );
}

/// Byte span of each flattened text entry, in order; entries are the
/// `\n\n`-joined units of `plain_text`.
fn entry_spans(doc: &Document) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut start = 0;
    for entry in text_entries(doc) {
        let end = start + entry.len();
        spans.push((start, end));
        start = end + SEPARATOR.len();
    }
    spans
}

const SEPARATOR: &str = "\n\n";

/// Split the run containing byte offset `at` (a boundary of the
/// concatenated run text) into two runs so offsets become run boundaries.
/// Splitting never changes byte offsets.
fn split_runs_at(runs: &mut Vec<Run>, at: usize) {
    let mut offset = 0;
    for index in 0..runs.len() {
        let len = runs[index].as_text().len();
        if at > offset && at < offset + len {
            let Run::Span { text, style } = runs[index].clone();
            let cut = at - offset;
            let right = Run::Span {
                text: text[cut..].to_string(),
                style: style.clone(),
            };
            runs[index] = Run::Span {
                text: text[..cut].to_string(),
                style,
            };
            runs.insert(index + 1, right);
            return;
        }
        offset += len;
        if at == offset {
            return;
        }
    }
}

/// Merge adjacent runs carrying identical styles.
fn merge_runs(runs: &mut Vec<Run>) {
    let mut merged: Vec<Run> = Vec::with_capacity(runs.len());
    for run in runs.drain(..) {
        let same_style = match (&merged.last(), &run) {
            (Some(Run::Span { style: prev, .. }), Run::Span { style, .. }) => prev == style,
            _ => false,
        };
        if same_style && let Some(Run::Span { text: prev, .. }) = merged.last_mut() {
            prev.push_str(run.as_text());
        } else {
            merged.push(run);
        }
    }
    *runs = merged;
}

/// Whether any non-whitespace character in `text` currently carries the
/// flag off — plus whether the text has non-whitespace at all.
fn needs_flag(text: &str, style: &RunStyle, get: impl Fn(&RunStyle) -> bool) -> (bool, bool) {
    let has_text = text.chars().any(|ch| !ch.is_whitespace());
    (has_text && !get(style), has_text)
}

/// Shared toggle: scan first for the target state across every touched
/// entry, then apply to the overlap segments with run splitting.
fn toggle_flag(
    doc: &mut Document,
    range: std::ops::Range<usize>,
    get: impl Fn(&RunStyle) -> bool + Copy,
    set: impl Fn(&mut RunStyle, bool),
) {
    let spans = entry_spans(doc);
    let total = spans.last().map_or(0, |(_, end)| *end);
    let start = range.start.min(total);
    let end = range.end.min(total).max(start);
    if start == end {
        return;
    }
    // Decide the target once for the whole selection. The paragraph-like
    // entries (skipping tables) align in order with `entry_spans`.
    let mut turn_on = false;
    let mut any_text = false;
    let mut span_index = 0usize;
    for block in &doc.blocks {
        let runs: &[Run] = match block {
            Block::Heading { runs, .. } => runs,
            Block::Paragraph(paragraph) => &paragraph.runs,
            Block::Table { rows } => {
                span_index += rows.len();
                continue;
            }
        };
        let (entry_start, entry_end) = spans[span_index];
        span_index += 1;
        if entry_end <= start || entry_start >= end {
            continue;
        }
        let overlap_start = start
            .saturating_sub(entry_start)
            .min(entry_end - entry_start);
        let overlap_end = (end - entry_start).min(entry_end - entry_start);
        let mut offset = 0usize;
        for run in runs {
            let text = run.as_text();
            let run_start = offset;
            let run_end = run_start + text.len();
            offset = run_end;
            let seg_start = run_start.max(overlap_start);
            let seg_end = run_end.min(overlap_end);
            if seg_start >= seg_end {
                continue;
            }
            let style = match run {
                Run::Span { style, .. } => style,
            };
            let (missing, has_text) = needs_flag(
                &text[seg_start - run_start..seg_end - run_start],
                style,
                get,
            );
            turn_on |= missing;
            any_text |= has_text;
        }
    }
    if !any_text {
        return;
    }
    // Apply.
    let mut span_index = 0usize;
    for block in &mut doc.blocks {
        let runs: &mut Vec<Run> = match block {
            Block::Heading { runs, .. } => runs,
            Block::Paragraph(paragraph) => &mut paragraph.runs,
            Block::Table { rows } => {
                span_index += rows.len();
                continue;
            }
        };
        let (entry_start, entry_end) = spans[span_index];
        span_index += 1;
        if entry_end <= start || entry_start >= end {
            continue;
        }
        let local_start = start
            .saturating_sub(entry_start)
            .min(entry_end - entry_start);
        let local_end = (end - entry_start).min(entry_end - entry_start);
        split_runs_at(runs, local_start);
        split_runs_at(runs, local_end);
        let mut offset = 0usize;
        for run in runs.iter_mut() {
            let len = run.as_text().len();
            if offset >= local_start
                && offset + len <= local_end
                && let Run::Span { style, .. } = run
            {
                set(style, turn_on);
            }
            offset += len;
        }
        merge_runs(runs);
    }
}

/// Visits paragraph-like blocks touched by a byte range of the flattened
/// plain text. An empty range targets the block containing the offset (a
/// cursor at a paragraph's end still selects that paragraph); a non-empty
/// range touches every block it overlaps, even partially. Tables are never
/// visited: paragraph-level controls do not restructure cells.
fn for_each_touched_block(
    doc: &mut Document,
    range: std::ops::Range<usize>,
    mut visit: impl FnMut(&mut Block),
) {
    let spans = entry_spans(doc);
    let total = spans.last().map_or(0, |(_, end)| *end);
    let start = range.start.min(total);
    let end = range.end.min(total).max(start);
    let mut span_index = 0usize;
    for block in &mut doc.blocks {
        let Some((entry_start, entry_end)) = spans.get(span_index).copied() else {
            break;
        };
        if let Block::Table { rows } = block {
            span_index += rows.len();
            continue;
        }
        span_index += 1;
        let touched = if start == end {
            start >= entry_start && start <= entry_end
        } else {
            start < entry_end && end > entry_start
        };
        if touched {
            visit(block);
        }
    }
}

/// Sets the heading level of every paragraph touched by the byte range,
/// promoting body paragraphs into headings, re-leveling headings, and
/// reverting headings back to body text with `None` (list marks drop with
/// the promotion). Levels outside `1..=6` and tables are ignored.
pub fn set_heading(doc: &mut Document, range: std::ops::Range<usize>, level: Option<u8>) {
    if level.is_some_and(|level| !(1..=6).contains(&level)) {
        return;
    }
    for_each_touched_block(doc, range, |block| match level {
        Some(level) => {
            if let Block::Paragraph(paragraph) = &mut *block {
                let runs = std::mem::take(&mut paragraph.runs);
                *block = Block::Heading { level, runs };
            } else if let Block::Heading { level: current, .. } = block {
                *current = level;
            }
        }
        None => {
            if let Block::Heading { runs, .. } = &mut *block {
                let runs = std::mem::take(runs);
                *block = Block::Paragraph(Paragraph { runs, list: None });
            }
        }
    });
}

/// Sets the list kind of every paragraph touched by the byte range
/// (`None` clears list membership). Existing nesting depth is preserved
/// and clamped to `MAX_LIST_DEPTH`; headings stay headings and tables stay
/// untouched.
pub fn set_list(doc: &mut Document, range: std::ops::Range<usize>, kind: Option<ListKind>) {
    for_each_touched_block(doc, range, |block| {
        if let Block::Paragraph(paragraph) = block {
            paragraph.list = kind.map(|kind| ListMark {
                kind,
                depth: paragraph
                    .list
                    .map_or(0, |mark| mark.depth.min(MAX_LIST_DEPTH)),
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn para(runs: Vec<Run>) -> Block {
        Block::Paragraph(Paragraph { runs, list: None })
    }

    fn cell(lines: &[&str]) -> Cell {
        Cell {
            paragraphs: lines
                .iter()
                .map(|line| Paragraph {
                    runs: vec![Run::plain(*line)],
                    list: None,
                })
                .collect(),
        }
    }

    #[test]
    fn plain_text_flattens_blocks_with_paragraph_breaks() {
        let doc = Document {
            blocks: vec![
                Block::Heading {
                    level: 1,
                    runs: vec![Run::plain("Title")],
                },
                para(vec![Run::plain("first "), Run::plain("line")]),
                Block::Table {
                    rows: vec![vec![
                        Cell {
                            paragraphs: vec![
                                Paragraph {
                                    runs: vec![Run::plain("a")],
                                    list: None,
                                },
                                cell_paragraph("b"),
                            ],
                        },
                        cell(&["c"]),
                    ]],
                },
            ],
        };
        assert_eq!(plain_text(&doc), "Title\n\nfirst line\n\na\nb\tc");
    }

    fn cell_paragraph(text: &str) -> Paragraph {
        Paragraph {
            runs: vec![Run::plain(text)],
            list: None,
        }
    }

    #[test]
    fn plain_text_of_an_empty_document_is_empty() {
        assert_eq!(plain_text(&Document::default()), "");
    }

    fn bold() -> RunStyle {
        RunStyle {
            bold: true,
            ..Default::default()
        }
    }

    fn bold_span(text: &str) -> Run {
        Run::Span {
            text: text.into(),
            style: bold(),
        }
    }

    fn para_runs(doc: &Document) -> &[Run] {
        match &doc.blocks[0] {
            Block::Paragraph(p) => &p.runs,
            _ => panic!("expected a paragraph"),
        }
    }

    #[test]
    fn toggle_bold_turns_on_across_a_mixed_range_and_splits_boundary_runs() {
        let mut doc = Document {
            blocks: vec![para(vec![
                Run::plain("plain "),
                bold_span("bold"),
                Run::plain(" tail"),
            ])],
        };
        // "in bo" spans the plain run's tail and the bold run.
        toggle_bold(&mut doc, 3..8);
        assert_eq!(
            para_runs(&doc),
            &[
                Run::plain("pla"),
                Run::Span {
                    text: "in bold".into(),
                    style: bold()
                },
                Run::plain(" tail"),
            ]
        );
    }

    #[test]
    fn toggle_bold_turns_off_when_every_non_whitespace_character_in_the_range_is_bold() {
        let mut doc = Document {
            blocks: vec![para(vec![
                Run::plain("a "),
                bold_span("bold"),
                bold_span(" line"),
            ])],
        };
        // "bold" plus the bold run's trailing space: all bold, so toggle off.
        // The bold "line" outside the range stays bold.
        toggle_bold(&mut doc, 2..7);
        assert_eq!(para_runs(&doc), &[Run::plain("a bold "), bold_span("line")]);
    }

    #[test]
    fn toggle_bold_over_an_empty_range_is_a_no_op() {
        let mut doc = Document {
            blocks: vec![para(vec![Run::plain("text")])],
        };
        toggle_bold(&mut doc, 2..2);
        assert_eq!(para_runs(&doc), &[Run::plain("text")]);
    }

    #[test]
    fn toggle_bold_over_table_cells_only_is_a_no_op() {
        let doc = Document {
            blocks: vec![Block::Table {
                rows: vec![vec![cell(&["cell"])]],
            }],
        };
        let before = doc.clone();
        let mut doc = doc;
        toggle_bold(&mut doc, 0..4);
        assert_eq!(doc, before);
    }

    #[test]
    fn toggle_italic_toggles_off_only_within_the_range() {
        let italic = RunStyle {
            italic: true,
            ..Default::default()
        };
        let mut doc = Document {
            blocks: vec![para(vec![
                Run::plain("keep "),
                Run::Span {
                    text: "italic".into(),
                    style: italic.clone(),
                },
            ])],
        };
        toggle_italic(&mut doc, 5..11);
        // Adjacent same-style runs merge after the op.
        assert_eq!(para_runs(&doc), &[Run::plain("keep italic")]);
        // Turning on over plain text flips just the covered span.
        toggle_italic(&mut doc, 0..4);
        assert_eq!(
            para_runs(&doc),
            &[
                Run::Span {
                    text: "keep".into(),
                    style: italic.clone()
                },
                Run::plain(" italic")
            ]
        );
    }

    #[test]
    fn set_heading_promotes_demotes_and_reverts_touched_paragraphs() {
        let mut doc = Document {
            blocks: vec![
                para(vec![Run::plain("first")]),
                para(vec![Run::plain("second")]),
            ],
        };
        // Both paragraphs become level-2 headings.
        set_heading(&mut doc, 0..13, Some(2));
        assert_eq!(
            doc.blocks[0],
            Block::Heading {
                level: 2,
                runs: vec![Run::plain("first")]
            }
        );
        assert_eq!(
            doc.blocks[1],
            Block::Heading {
                level: 2,
                runs: vec![Run::plain("second")]
            }
        );
        // Re-level the first only.
        set_heading(&mut doc, 0..7, Some(1));
        assert!(matches!(&doc.blocks[0], Block::Heading { level: 1, .. }));
        // Back to body text.
        set_heading(&mut doc, 0..7, None);
        assert_eq!(doc.blocks[0], para(vec![Run::plain("first")]));
        // Heading marks never survive a body revert that came from a list
        // paragraph; body paragraphs stay body.
        set_heading(&mut doc, 7..13, None);
        assert_eq!(doc.blocks[1], para(vec![Run::plain("second")]));
    }

    #[test]
    fn set_heading_with_an_empty_range_targets_the_containing_paragraph() {
        let mut doc = Document {
            blocks: vec![
                para(vec![Run::plain("alpha")]),
                para(vec![Run::plain("beta")]),
            ],
        };
        // Cursor at the start of "beta" (offset 7).
        set_heading(&mut doc, 7..7, Some(3));
        assert!(matches!(&doc.blocks[1], Block::Heading { level: 3, .. }));
        assert!(matches!(&doc.blocks[0], Block::Paragraph(_)));
    }

    #[test]
    fn set_heading_ignores_invalid_levels_and_tables() {
        let mut doc = Document {
            blocks: vec![
                para(vec![Run::plain("text")]),
                Block::Table {
                    rows: vec![vec![cell(&["cell"])]],
                },
            ],
        };
        set_heading(&mut doc, 0..20, Some(7));
        assert!(matches!(&doc.blocks[0], Block::Paragraph(_)));
        set_heading(&mut doc, 0..20, Some(0));
        assert!(matches!(&doc.blocks[0], Block::Paragraph(_)));
        // Tables are never touched by paragraph-level ops.
        let before = doc.clone();
        set_heading(&mut doc, 0..20, Some(1));
        assert_eq!(doc.blocks[1], before.blocks[1].clone());
    }

    #[test]
    fn set_list_sets_switches_and_clears_marks_preserving_depth() {
        let mut doc = Document {
            blocks: vec![
                para(vec![Run::plain("item")]),
                Block::Heading {
                    level: 1,
                    runs: vec![Run::plain("Head")],
                },
            ],
        };
        set_list(&mut doc, 0..22, Some(ListKind::Ordered));
        assert_eq!(
            match &doc.blocks[0] {
                Block::Paragraph(p) => p.list,
                _ => panic!(),
            },
            Some(ListMark {
                kind: ListKind::Ordered,
                depth: 0
            })
        );
        // Switch kind keeps depth; set a deeper depth first via nested input.
        if let Block::Paragraph(p) = &mut doc.blocks[0] {
            p.list = Some(ListMark {
                kind: ListKind::Ordered,
                depth: 2,
            });
        }
        set_list(&mut doc, 0..5, Some(ListKind::Bullet));
        assert_eq!(
            match &doc.blocks[0] {
                Block::Paragraph(p) => p.list,
                _ => panic!(),
            },
            Some(ListMark {
                kind: ListKind::Bullet,
                depth: 2
            })
        );
        // Clearing removes the mark.
        set_list(&mut doc, 0..5, None);
        assert_eq!(
            match &doc.blocks[0] {
                Block::Paragraph(p) => p.list,
                _ => panic!(),
            },
            None
        );
        // Headings keep their level; list ops skip them.
        assert!(matches!(&doc.blocks[1], Block::Heading { .. }));
    }

    #[test]
    fn toggle_bold_across_paragraphs_applies_to_every_touched_paragraph() {
        let mut doc = Document {
            blocks: vec![
                para(vec![Run::plain("one")]),
                para(vec![Run::plain("two")]),
                para(vec![Run::plain("three")]),
            ],
        };
        // "e\n\ntwo\n\nth" — touches all three paragraphs; every touched
        // character turns bold.
        toggle_bold(&mut doc, 2..11);
        match (&doc.blocks[0], &doc.blocks[1], &doc.blocks[2]) {
            (Block::Paragraph(a), Block::Paragraph(b), Block::Paragraph(c)) => {
                assert_eq!(a.runs, &[Run::plain("on"), bold_span("e")]);
                assert_eq!(b.runs, &[bold_span("two")]);
                assert_eq!(c.runs, &[bold_span("t"), Run::plain("hree")]);
            }
            _ => panic!("expected paragraphs"),
        }
    }
}
