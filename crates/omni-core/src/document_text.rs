//! Shared, GPUI-free document-text model for editable text documents.
//! DOCX, ODT and RTF readers map their formats into these types, and the
//! shared rich-text control operations act on the mapped model. Shaped like
//! `omni_core::markdown` (`Run`/`RunStyle`/`Block`) but flat: one block
//! sequence, list membership carried per paragraph as kind plus nesting
//! depth so viewers keep their numbering and rendering behavior local.

/// Opaque pointer to the markup a run or block was read from. It travels
/// with content through edits so a writer can keep authored properties the
/// model does not describe. Provenance is not content: two values always
/// compare equal, and [`Source::same`] tells them apart where it matters.
#[derive(Debug, Clone, Copy, Default)]
pub struct Source(Option<u32>);

/// Parses a six-digit RGB color with or without its leading `#`.
pub fn parse_color(value: &str) -> Option<[u8; 3]> {
    let hex = value.trim();
    let hex = hex.strip_prefix('#').unwrap_or(hex);
    if hex.len() != 6 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let [_, r, g, b] = u32::from_str_radix(hex, 16).ok()?.to_be_bytes();
    Some([r, g, b])
}

/// Six lowercase hex digits for an RGB color.
pub fn color_hex([r, g, b]: [u8; 3]) -> String {
    format!("{r:02x}{g:02x}{b:02x}")
}

impl Source {
    pub fn at(index: usize) -> Self {
        Self(u32::try_from(index).ok())
    }

    pub fn index(self) -> Option<usize> {
        self.0.map(|index| index as usize)
    }

    pub fn same(self, other: Self) -> bool {
        self.0 == other.0
    }
}

impl PartialEq for Source {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for Source {}

/// Paragraph alignment, carried on each of its runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
    Justify,
}

/// Active inline formatting carried on a text run.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RunStyle {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strikethrough: bool,
    /// Authored font size in hundredths of a point; `None` inherits.
    pub size: Option<u32>,
    /// Authored RGB text color; `None` inherits.
    pub color: Option<[u8; 3]>,
    pub align: Option<Align>,
    /// An external http(s) link target; other schemes stay `None`.
    pub link: Option<String>,
    pub source: Source,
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

    pub fn style(&self) -> &RunStyle {
        match self {
            Self::Span { style, .. } => style,
        }
    }
}

/// List flavor of a list paragraph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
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
    pub source: Source,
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
    Heading {
        level: u8,
        runs: Vec<Run>,
        source: Source,
    },
    Paragraph(Paragraph),
    Table {
        rows: Vec<Vec<Cell>>,
        source: Source,
    },
    /// An inline image, placed before the paragraph that anchors it. It
    /// contributes no text, so text edits can neither move nor delete it.
    Frame {
        /// Package path or address of the image; `None` when the image is
        /// embedded in the markup itself.
        image: Option<String>,
        title: Option<String>,
        source: Source,
    },
}

impl Block {
    pub fn source(&self) -> Source {
        match self {
            Self::Heading { source, .. }
            | Self::Table { source, .. }
            | Self::Frame { source, .. } => *source,
            Self::Paragraph(paragraph) => paragraph.source,
        }
    }

    /// How many flattened text entries the block contributes.
    fn entry_count(&self) -> usize {
        match self {
            Self::Table { rows, .. } => rows.len(),
            Self::Frame { .. } => 0,
            _ => 1,
        }
    }

    /// Runs of a paragraph-like block; `None` for tables and frames.
    pub fn runs(&self) -> Option<&[Run]> {
        match self {
            Self::Heading { runs, .. } => Some(runs),
            Self::Paragraph(paragraph) => Some(&paragraph.runs),
            Self::Table { .. } | Self::Frame { .. } => None,
        }
    }

    pub fn runs_mut(&mut self) -> Option<&mut Vec<Run>> {
        match self {
            Self::Heading { runs, .. } => Some(runs),
            Self::Paragraph(paragraph) => Some(&mut paragraph.runs),
            Self::Table { .. } | Self::Frame { .. } => None,
        }
    }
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
            Block::Table { rows, .. } => {
                for row in rows {
                    entries.push(row_text(row));
                }
            }
            Block::Frame { .. } => {}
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

/// One heading of a document's outline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutlineEntry {
    /// `0` for a title, `1..=6` for heading levels.
    pub level: u8,
    pub text: String,
}

/// The document's headings in order, whatever format they came from.
pub fn outline(doc: &Document) -> Vec<OutlineEntry> {
    doc.blocks
        .iter()
        .filter_map(|block| match block {
            Block::Heading { level, runs, .. } => Some(OutlineEntry {
                level: *level,
                text: runs.iter().map(Run::as_text).collect(),
            }),
            _ => None,
        })
        .collect()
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

/// Toggles underline over a byte range; see `toggle_bold` for semantics.
pub fn toggle_underline(doc: &mut Document, range: std::ops::Range<usize>) {
    toggle_flag(
        doc,
        range,
        |style| style.underline,
        |style, on| style.underline = on,
    );
}

/// Toggles strikethrough over a byte range; see `toggle_bold` for semantics.
pub fn toggle_strikethrough(doc: &mut Document, range: std::ops::Range<usize>) {
    toggle_flag(
        doc,
        range,
        |style| style.strikethrough,
        |style, on| style.strikethrough = on,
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

/// Merge adjacent runs carrying identical styles from the same source.
pub(crate) fn merge_runs(runs: &mut Vec<Run>) {
    let mut merged: Vec<Run> = Vec::with_capacity(runs.len());
    for run in runs.drain(..) {
        let same_style = match (&merged.last(), &run) {
            (Some(Run::Span { style: prev, .. }), Run::Span { style, .. }) => {
                prev == style && prev.source.same(style.source)
            }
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
        let Some(runs) = block.runs() else {
            span_index += block.entry_count();
            continue;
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
        let entries = block.entry_count();
        let Some(runs) = block.runs_mut() else {
            span_index += entries;
            continue;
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
        if block.runs().is_none() {
            span_index += block.entry_count();
            continue;
        }
        let Some((entry_start, entry_end)) = spans.get(span_index).copied() else {
            break;
        };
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
/// the promotion). `Some(0)` is the title level; formats that cannot store
/// one refuse the save honestly. Levels outside `0..=6` and tables are
/// ignored.
pub fn set_heading(doc: &mut Document, range: std::ops::Range<usize>, level: Option<u8>) {
    if level.is_some_and(|level| level > 6) {
        return;
    }
    apply_heading(doc, range, level);
}

fn apply_heading(doc: &mut Document, range: std::ops::Range<usize>, level: Option<u8>) {
    for_each_touched_block(doc, range, |block| match level {
        Some(level) => {
            if let Block::Paragraph(paragraph) = &mut *block {
                *block = Block::Heading {
                    level,
                    runs: std::mem::take(&mut paragraph.runs),
                    source: paragraph.source,
                };
            } else if let Block::Heading { level: current, .. } = block {
                *current = level;
            }
        }
        None => {
            if let Block::Heading { runs, source, .. } = &mut *block {
                *block = Block::Paragraph(Paragraph {
                    runs: std::mem::take(runs),
                    list: None,
                    source: *source,
                });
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

/// First paragraph-like block a range touches.
fn first_touched(doc: &Document, range: std::ops::Range<usize>) -> Option<Block> {
    let mut first = None;
    for_each_touched_block(&mut doc.clone(), range, |block| {
        first.get_or_insert_with(|| block.clone());
    });
    first
}

/// Moves every touched paragraph one step through body text, title (where
/// the format can store one), heading levels 1 to 6 and back to body text.
/// The first touched paragraph decides the step, so a mixed selection ends
/// up uniform. Returns the new level, or `None` when nothing was touched.
pub fn cycle_heading(
    doc: &mut Document,
    range: std::ops::Range<usize>,
    title: bool,
) -> Option<Option<u8>> {
    let next = match first_touched(doc, range.clone())? {
        Block::Heading { level, .. } => (level < 6).then_some(level + 1),
        _ => Some(if title { 0 } else { 1 }),
    };
    apply_heading(doc, range, next);
    Some(next)
}

/// Moves every touched body paragraph through bulleted list, numbered list
/// and plain text, decided by the first one. Returns the new kind, or
/// `None` when the range holds no paragraph a list can apply to.
pub fn toggle_list(doc: &mut Document, range: std::ops::Range<usize>) -> Option<Option<ListKind>> {
    let mut first = None;
    for_each_touched_block(doc, range.clone(), |block| {
        if let Block::Paragraph(paragraph) = block {
            first.get_or_insert(paragraph.list);
        }
    });
    let next = match first?.map(|mark| mark.kind) {
        None => Some(ListKind::Bullet),
        Some(ListKind::Bullet) => Some(ListKind::Ordered),
        Some(ListKind::Ordered) => None,
    };
    set_list(doc, range, next);
    Some(next)
}

/// The heading level (`Some(0)` is the title) of the first paragraph-like
/// block at `offset`, or `None` when the offset is inside a table. The
/// explicit heading controls report the state they landed on through this.
pub fn heading_at(doc: &Document, offset: usize) -> Option<Option<u8>> {
    let mut found = None;
    for_each_touched_block(&mut doc.clone(), offset..offset, |block| {
        found.get_or_insert_with(|| match block {
            Block::Heading { level, .. } => Some(*level),
            _ => None,
        });
    });
    found
}

/// The list kind of the first paragraph at `offset` (`None` when it is not
/// in a list), or `None` when the offset is inside a table or a heading.
pub fn list_at(doc: &Document, offset: usize) -> Option<Option<ListKind>> {
    let mut found = None;
    for_each_touched_block(&mut doc.clone(), offset..offset, |block| {
        found.get_or_insert_with(|| match block {
            Block::Paragraph(paragraph) => paragraph.list.map(|mark| mark.kind),
            _ => None,
        });
    });
    found
}

/// The inline style at byte offset `offset`, or `None` outside styled
/// paragraphs and headings (such as inside a table or an empty paragraph).
pub fn style_at(doc: &Document, offset: usize) -> Option<RunStyle> {
    let spans = entry_spans(doc);
    let total = spans.last().map_or(0, |(_, end)| *end);
    let offset = offset.min(total);
    let mut span_index = 0usize;
    for block in &doc.blocks {
        let Some(runs) = block.runs() else {
            span_index += block.entry_count();
            continue;
        };
        let Some((entry_start, entry_end)) = spans.get(span_index).copied() else {
            break;
        };
        span_index += 1;
        if offset < entry_start || offset > entry_end {
            continue;
        }
        let local = offset - entry_start;
        let mut at = 0usize;
        for run in runs {
            let end = at + run.as_text().len();
            if local < end || (local == end && end == entry_end - entry_start) {
                return Some(run.style().clone());
            }
            at = end;
        }
        return runs.last().map(|run| run.style().clone());
    }
    None
}

/// Whether byte offset `offset` falls inside a table cell.
pub fn in_table_at(doc: &Document, offset: usize) -> bool {
    cell_ranges(doc)
        .iter()
        .any(|cell| (cell.start..=cell.end).contains(&offset))
}

/// Whether text holds only characters XML documents can store.
pub fn storable_text(text: &str) -> bool {
    text.chars().all(|ch| {
        matches!(ch, '\n' | '\t') || (ch >= ' ' && !matches!(ch, '\u{fffe}' | '\u{ffff}'))
    })
}

/// Style for text typed over `range` of a paragraph's concatenated runs:
/// the first replaced character's, else the character before the caret,
/// else the one after it. A link only extends when typing inside it.
fn insertion_style(runs: &[Run], range: &std::ops::Range<usize>) -> RunStyle {
    let style_at = |offset: usize| {
        let mut start = 0;
        runs.iter().find_map(|run| {
            let end = start + run.as_text().len();
            let hit = (start..end).contains(&offset);
            start = end;
            hit.then(|| run.style().clone())
        })
    };
    if !range.is_empty()
        && let Some(style) = style_at(range.start)
    {
        return style;
    }
    let before = range.start.checked_sub(1).and_then(style_at);
    let after = style_at(range.start);
    match (before, after) {
        (Some(before), after) => {
            let next_link = after.as_ref().and_then(|style| style.link.clone());
            if before.link.is_none() || before.link == next_link {
                before
            } else {
                after
                    .filter(|style| style.link.is_none())
                    .unwrap_or(RunStyle {
                        link: None,
                        source: Source::default(),
                        ..before
                    })
            }
        }
        (None, Some(after)) if after.link.is_none() => after,
        (None, Some(after)) => RunStyle {
            link: None,
            source: Source::default(),
            ..after
        },
        (None, None) => RunStyle::default(),
    }
}

/// Replaces a byte range inside one paragraph's runs, keeping every other
/// character's style.
fn splice_runs(runs: &mut Vec<Run>, range: std::ops::Range<usize>, text: &str) {
    let style = insertion_style(runs, &range);
    split_runs_at(runs, range.start);
    split_runs_at(runs, range.end);
    let mut offset = 0;
    let mut at = 0;
    runs.retain(|run| {
        let start = offset;
        offset += run.as_text().len();
        let keep = run.as_text().is_empty() || offset <= range.start || start >= range.end;
        if keep && offset <= range.start {
            at += 1;
        }
        keep
    });
    if !text.is_empty() {
        runs.insert(
            at,
            Run::Span {
                text: text.to_owned(),
                style,
            },
        );
    }
    merge_runs(runs);
}

/// Every occurrence of `query` in the flattened plain text, in order and
/// without overlaps.
pub fn find_matches(text: &str, query: &str, match_case: bool) -> Vec<std::ops::Range<usize>> {
    if query.is_empty() {
        return Vec::new();
    }
    if match_case {
        return text
            .match_indices(query)
            .map(|(at, found)| at..at + found.len())
            .collect();
    }
    if text.is_ascii() && query.is_ascii() {
        let hay = text.as_bytes();
        let needle_len = query.len();
        if hay.len() < needle_len {
            return Vec::new();
        }
        let needle = query.as_bytes().to_ascii_lowercase();
        let first_lower = needle[0];
        let first_upper = first_lower.to_ascii_uppercase();
        let same_case = first_lower == first_upper;
        let limit = hay.len() - needle_len;
        let mut out = Vec::new();
        let mut pos = 0;
        while pos <= limit {
            let slice = &hay[pos..=limit];
            let found = if same_case {
                memchr::memchr(first_lower, slice)
            } else {
                memchr::memchr2(first_lower, first_upper, slice)
            };
            let Some(rel) = found else {
                break;
            };
            let at = pos + rel;
            if needle_len == 1 || hay[at + 1..at + needle_len].eq_ignore_ascii_case(&needle[1..]) {
                out.push(at..at + needle_len);
                pos = at + needle_len;
            } else {
                pos = at + 1;
            }
        }
        return out;
    }
    // Non-ASCII fallback: fold the haystack once, recording original char
    // boundaries so multi-char case folds only match whole characters.
    let mut needle = String::with_capacity(query.len());
    for ch in query.chars() {
        for lc in ch.to_lowercase() {
            needle.push(lc);
        }
    }
    let mut lower = String::with_capacity(text.len());
    let mut boundaries: Vec<(usize, usize)> = Vec::with_capacity(text.len() + 1);
    for (orig_start, ch) in text.char_indices() {
        boundaries.push((lower.len(), orig_start));
        for lc in ch.to_lowercase() {
            lower.push(lc);
        }
    }
    boundaries.push((lower.len(), text.len()));

    let finder = memchr::memmem::Finder::new(needle.as_bytes());
    let lower_bytes = lower.as_bytes();
    let needle_len = needle.len();
    let mut out = Vec::new();
    let mut l_pos = 0;
    let mut ci = 0;
    while l_pos + needle_len <= lower_bytes.len() {
        let Some(rel) = finder.find(&lower_bytes[l_pos..]) else {
            break;
        };
        let l_at = l_pos + rel;
        let l_end = l_at + needle_len;
        while ci < boundaries.len() && boundaries[ci].0 < l_at {
            ci += 1;
        }
        if ci < boundaries.len() && boundaries[ci].0 == l_at {
            let mut cj = ci;
            while cj < boundaries.len() && boundaries[cj].0 < l_end {
                cj += 1;
            }
            if cj < boundaries.len() && boundaries[cj].0 == l_end {
                out.push(boundaries[ci].1..boundaries[cj].1);
                l_pos = l_end;
                ci = cj;
                continue;
            }
        }
        l_pos = l_at + 1;
    }
    out
}

/// Replaces a byte range of the flattened plain text. An edit the model
/// cannot hold is refused with a reason and changes nothing.
pub fn replace_range(
    doc: &mut Document,
    range: std::ops::Range<usize>,
    text: &str,
) -> Result<(), String> {
    replace_all(doc, &[range], text)
}

/// Replaces every given range (in order, without overlaps) with `text`. One
/// refused range refuses them all; the document is then only partly edited,
/// so callers work on a copy the way `DocumentDraft::edit` does.
pub fn replace_all(
    doc: &mut Document,
    ranges: &[std::ops::Range<usize>],
    text: &str,
) -> Result<(), String> {
    if !storable_text(text) {
        return Err(
            "unsupported control characters cannot be saved. Remove them and retry.".into(),
        );
    }
    let spans = entry_spans(doc);
    let owners: Vec<usize> = doc
        .blocks
        .iter()
        .enumerate()
        .flat_map(|(index, block)| std::iter::repeat_n(index, block.entry_count()))
        .collect();
    // Back to front, so earlier positions stay valid.
    for range in ranges.iter().rev() {
        replace_entry_range(doc, &spans, &owners, range.clone(), text)?;
    }
    Ok(())
}

fn replace_entry_range(
    doc: &mut Document,
    spans: &[(usize, usize)],
    owners: &[usize],
    range: std::ops::Range<usize>,
    text: &str,
) -> Result<(), String> {
    // The entry an offset falls in. An offset between the two newlines of a
    // paragraph break belongs to the entry before it, one past its end.
    let locate = |offset: usize| {
        let entry = spans
            .partition_point(|(start, _)| *start <= offset)
            .checked_sub(1)?;
        let (start, end) = spans[entry];
        (offset <= end + 1).then_some((entry, offset - start, end - start))
    };
    let (Some((first, from, first_len)), Some((mut last, mut to, last_len))) =
        (locate(range.start), locate(range.end))
    else {
        return Err("this edit is outside the document. Undo it and retry.".into());
    };
    let split_break = to > last_len;
    if split_break {
        if last + 1 >= spans.len() {
            return Err("this edit is outside the document. Undo it and retry.".into());
        }
        (last, to) = (last + 1, 0);
    }
    let (first_block, last_block) = (owners[first], owners[last]);
    if first == last
        && from <= first_len
        && let Block::Table { rows, .. } = &mut doc.blocks[first_block]
    {
        let row = first - owners.partition_point(|owner| *owner < first_block);
        return replace_cell_range(&mut rows[row], from..to, text);
    }
    let paragraphs = |doc: &Document| {
        doc.blocks[first_block..=last_block]
            .iter()
            .all(|block| !matches!(block, Block::Table { .. }))
    };
    if !paragraphs(doc) {
        return Err(TABLE_REFUSAL.into());
    }

    // Everything the edit touches as one stretch of runs.
    let first_runs = doc.blocks[first_block].runs().unwrap_or_default().to_vec();
    let last_runs = doc.blocks[last_block].runs().unwrap_or_default();
    let mut tail = last_runs.to_vec();
    split_runs_at(&mut tail, to);
    let mut skipped = 0;
    tail.retain(|run| {
        skipped += run.as_text().len();
        skipped > to
    });
    let at_end = tail.is_empty();
    let kept = from.min(first_len);
    let selected = if first == last { to } else { first_len };
    let style = if first_runs.is_empty() {
        insertion_style(&tail, &(0..0))
    } else {
        insertion_style(&first_runs, &(kept..selected.max(kept)))
    };
    let middle = format!(
        "{}{text}{}",
        if from > first_len { "\n" } else { "" },
        if split_break { "\n" } else { "" }
    );
    let mut runs = first_runs;
    split_runs_at(&mut runs, kept);
    let mut length = 0;
    runs.retain(|run| {
        length += run.as_text().len();
        length <= kept
    });
    if !middle.is_empty() {
        runs.push(Run::Span {
            text: middle.clone(),
            style,
        });
    }
    runs.extend(tail);

    // Blank lines this edit formed become paragraph breaks. Older ones stay
    // the line breaks they were read as.
    let whole: String = runs.iter().map(Run::as_text).collect();
    let mut pieces = Vec::new();
    let mut done = 0;
    let mut search = if kept > 0 && whole.as_bytes()[kept - 1] == b'\n' {
        kept - 1
    } else {
        kept
    };
    while let Some(at) = whole[search..].find(SEPARATOR).map(|at| at + search) {
        if at >= kept + middle.len() {
            break;
        }
        pieces.push(done..at);
        done = at + SEPARATOR.len();
        search = done;
    }
    pieces.push(done..whole.len());
    let mut pieces: Vec<Vec<Run>> = pieces
        .into_iter()
        .map(|piece| {
            let mut part = runs.clone();
            split_runs_at(&mut part, piece.start);
            split_runs_at(&mut part, piece.end);
            let mut offset = 0;
            part.retain(|run| {
                let start = offset;
                offset += run.as_text().len();
                start >= piece.start && offset <= piece.end && start < offset
            });
            merge_runs(&mut part);
            part
        })
        .collect();

    // Give each piece a paragraph to be: the ends keep the paragraphs they
    // came from, and anything between continues the first.
    let head = &doc.blocks[first_block];
    let foot = &doc.blocks[last_block];
    let mut blocks = Vec::new();
    let final_runs = pieces.pop().unwrap_or_default();
    if pieces.is_empty() {
        // A paragraph emptied from its start gives way to the one after it.
        let shell = if from == 0 && first != last {
            foot
        } else {
            head
        };
        blocks.push(with_runs(shell, final_runs));
    } else {
        for (index, runs) in pieces.into_iter().enumerate() {
            // A break typed before a heading opens body text above it.
            let keeps = index == 0 && !(runs.is_empty() && first == last);
            blocks.push(if keeps {
                with_runs(head, runs)
            } else {
                continuation(head, runs)
            });
        }
        // Nothing followed the caret, so the new paragraph is all new text.
        blocks.push(if first == last && at_end {
            continuation(head, final_runs)
        } else {
            with_runs(foot, final_runs)
        });
    }
    // Images anchored along the way move to the last paragraph.
    let frames: Vec<Block> = doc.blocks[first_block..=last_block]
        .iter()
        .filter(|block| matches!(block, Block::Frame { .. }))
        .cloned()
        .collect();
    let at = blocks.len() - 1;
    blocks.splice(at..at, frames);
    doc.blocks.splice(first_block..=last_block, blocks);
    Ok(())
}

/// `shell` holding other runs, which take on its alignment.
fn with_runs(shell: &Block, mut runs: Vec<Run>) -> Block {
    let own = shell.runs().unwrap_or_default();
    let align = own.iter().find_map(|run| run.style().align);
    for Run::Span { style, .. } in &mut runs {
        style.align = align;
    }
    let mut block = shell.clone();
    if let Some(slot) = block.runs_mut() {
        *slot = runs;
    }
    block
}

/// The paragraph that follows when `shell` is continued: the same, except
/// that a heading continues as body text.
fn continuation(shell: &Block, runs: Vec<Run>) -> Block {
    match with_runs(shell, runs) {
        Block::Heading { runs, source, .. } => Block::Paragraph(Paragraph {
            runs,
            list: None,
            source,
        }),
        block => block,
    }
}

const TABLE_REFUSAL: &str =
    "tables keep their rows and columns. Undo the change across cells and retry.";

/// Replaces a byte range of one flattened table row. The range must stay
/// inside one paragraph of one cell, and the text cannot open new cells.
fn replace_cell_range(
    row: &mut [Cell],
    range: std::ops::Range<usize>,
    text: &str,
) -> Result<(), String> {
    if text.contains('\t') {
        return Err("a tab cannot be typed inside a table cell. Undo it and retry.".into());
    }
    let mut start = 0;
    for cell in row {
        if cell.paragraphs.is_empty() && start == range.start && range.is_empty() {
            cell.paragraphs.push(Paragraph::default());
        }
        let mut end = start;
        for (index, paragraph) in cell.paragraphs.iter_mut().enumerate() {
            let from = if index == 0 { start } else { end + 1 };
            end = from + paragraph_text(paragraph).len();
            if from <= range.start && range.end <= end {
                splice_runs(
                    &mut paragraph.runs,
                    range.start - from..range.end - from,
                    text,
                );
                return Ok(());
            }
        }
        start = end + 1;
    }
    Err(TABLE_REFUSAL.into())
}

/// Byte range of every table cell's text, in reading order.
pub fn cell_ranges(doc: &Document) -> Vec<std::ops::Range<usize>> {
    let mut starts = entry_spans(doc).into_iter().map(|(start, _)| start);
    let mut out = Vec::new();
    for block in &doc.blocks {
        let Block::Table { rows, .. } = block else {
            starts.by_ref().take(block.entry_count()).for_each(drop);
            continue;
        };
        for (row, mut start) in rows.iter().zip(starts.by_ref()) {
            for cell in row {
                let end = start + cell_text(cell).len();
                out.push(start..end);
                start = end + 1;
            }
        }
    }
    out
}

/// The cell after or before `offset`, wrapping around the document.
pub fn step_cell(doc: &Document, offset: usize, forward: bool) -> Option<std::ops::Range<usize>> {
    let cells = cell_ranges(doc);
    let next = if forward {
        // An offset inside a cell steps past it.
        let after = cells.partition_point(|cell| cell.start <= offset);
        cells.get(after).or(cells.first())
    } else {
        let before = cells.partition_point(|cell| cell.end < offset);
        before.checked_sub(1).map(|at| &cells[at]).or(cells.last())
    };
    next.cloned()
}

/// Empties the cell at `offset`, keeping its paragraphs and the table's
/// structure. Returns the caret offset, or `None` outside any table.
pub fn clear_cell(doc: &mut Document, offset: usize) -> Option<usize> {
    let index = cell_ranges(doc)
        .iter()
        .position(|cell| (cell.start..=cell.end).contains(&offset))?;
    let cell = doc
        .blocks
        .iter_mut()
        .filter_map(|block| match block {
            Block::Table { rows, .. } => Some(rows),
            _ => None,
        })
        .flatten()
        .flatten()
        .nth(index)?;
    for paragraph in &mut cell.paragraphs {
        paragraph.runs.clear();
    }
    cell_ranges(doc).get(index).map(|cell| cell.start)
}

/// Adds an empty paragraph after the block at `offset`, continuing a list
/// it stands in. Returns the caret offset inside the new paragraph.
pub fn add_paragraph(doc: &mut Document, offset: usize) -> usize {
    let spans = entry_spans(doc);
    let mut entry = 0;
    let mut at = doc.blocks.len();
    let mut new = Block::Paragraph(Paragraph::default());
    for (index, block) in doc.blocks.iter().enumerate() {
        entry += block.entry_count();
        if entry > 0 && spans[entry - 1].1 >= offset {
            at = index + 1;
            if block.runs().is_some() {
                new = continuation(block, Vec::new());
            }
            break;
        }
    }
    doc.blocks.insert(at, new);
    let entries: usize = doc.blocks[..at].iter().map(Block::entry_count).sum();
    entry_spans(doc)[entries].0
}

/// Removes every paragraph the range touches; tables stay. The last
/// paragraph of a document only empties. Returns the caret offset after it,
/// or a refusal when that would drop an image or nothing can be removed.
pub fn remove_paragraphs(
    doc: &mut Document,
    range: std::ops::Range<usize>,
) -> Result<usize, String> {
    let spans = entry_spans(doc);
    let mut entry = 0;
    let mut remove = Vec::new();
    for (index, block) in doc.blocks.iter().enumerate() {
        let Some(&(start, end)) = spans.get(entry) else {
            break;
        };
        entry += block.entry_count();
        let touched = if range.is_empty() {
            (start..=end).contains(&range.start)
        } else {
            range.start < end.max(start + 1) && range.end > start
        };
        if touched && block.runs().is_some() {
            if index > 0 && matches!(doc.blocks[index - 1], Block::Frame { .. }) {
                return Err("This paragraph holds an image that would be dropped.".into());
            }
            remove.push(index);
        }
    }
    let Some(&first) = remove.first() else {
        return Err("There is no paragraph to remove here.".into());
    };
    let entries: usize = doc.blocks[..first].iter().map(Block::entry_count).sum();
    if remove.len() == entry.max(spans.len()) {
        // Every entry is a paragraph on its way out: keep an empty one.
        let kept = continuation(&doc.blocks[first], Vec::new());
        doc.blocks[first] = kept;
        remove.remove(0);
    }
    for index in remove.into_iter().rev() {
        doc.blocks.remove(index);
    }
    let spans = entry_spans(doc);
    Ok(spans
        .get(entries)
        .map(|(start, _)| *start)
        .or_else(|| spans.last().map(|(_, end)| *end))
        .unwrap_or(0))
}

/// The single replacement that turns `old` into `new`: the old byte range
/// and the text that takes its place. `caret` is the byte offset after the
/// edit; it settles which of several equal characters was typed.
pub fn text_change<'a>(
    old: &str,
    new: &'a str,
    caret: usize,
) -> Option<(std::ops::Range<usize>, &'a str)> {
    if old == new {
        return None;
    }
    let common = |a: &str, b: &str| {
        a.chars()
            .zip(b.chars())
            .take_while(|(a, b)| a == b)
            .map(|(ch, _)| ch.len_utf8())
            .sum::<usize>()
    };
    let tail = new.get(caret..).filter(|tail| old.ends_with(tail));
    let suffix = tail.map_or_else(
        || {
            old.chars()
                .rev()
                .zip(new.chars().rev())
                .take_while(|(a, b)| a == b)
                .map(|(ch, _)| ch.len_utf8())
                .sum()
        },
        str::len,
    );
    let prefix = common(&old[..old.len() - suffix], &new[..new.len() - suffix]);
    Some((prefix..old.len() - suffix, &new[prefix..new.len() - suffix]))
}

/// Save-honesty verdict for one document: editable when a save keeps every
/// feature, otherwise a refusal naming what would be lost.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveVerdict {
    Editable,
    CopyOnly { reason: String },
}

impl SaveVerdict {
    /// Any feature a save cannot keep refuses the document.
    pub fn from_omissions(omissions: &[String]) -> Self {
        if omissions.is_empty() {
            return Self::Editable;
        }
        let reason = omissions
            .iter()
            .map(|label| format!("Saving would drop {label}"))
            .collect::<Vec<_>>()
            .join("; ");
        Self::CopyOnly {
            reason: format!("{reason}."),
        }
    }
}

/// Whether a saved document still holds everything the draft did: the same
/// blocks, and for every character the same text and formatting. Run
/// boundaries may differ, because formats split and join runs freely, and
/// text the draft left at inherited size, color or alignment may read back
/// with what its paragraph sets.
pub fn preserves(draft: &Document, saved: &Document) -> bool {
    draft.blocks.len() == saved.blocks.len()
        && draft
            .blocks
            .iter()
            .zip(&saved.blocks)
            .all(|(draft, saved)| preserves_block(draft, saved))
}

fn preserves_block(draft: &Block, saved: &Block) -> bool {
    match (draft, saved) {
        (
            Block::Heading { level, runs, .. },
            Block::Heading {
                level: saved_level,
                runs: saved_runs,
                ..
            },
        ) => level == saved_level && preserves_runs(runs, saved_runs),
        (Block::Paragraph(draft), Block::Paragraph(saved)) => preserves_paragraph(draft, saved),
        (Block::Table { rows, .. }, Block::Table { rows: saved, .. }) => {
            rows.len() == saved.len()
                && rows.iter().zip(saved).all(|(row, saved)| {
                    row.len() == saved.len()
                        && row.iter().zip(saved).all(|(cell, saved)| {
                            cell.paragraphs.len() == saved.paragraphs.len()
                                && cell
                                    .paragraphs
                                    .iter()
                                    .zip(&saved.paragraphs)
                                    .all(|(draft, saved)| preserves_paragraph(draft, saved))
                        })
                })
        }
        (Block::Frame { .. }, Block::Frame { .. }) => draft == saved,
        _ => false,
    }
}

fn preserves_paragraph(draft: &Paragraph, saved: &Paragraph) -> bool {
    draft.list == saved.list && preserves_runs(&draft.runs, &saved.runs)
}

fn preserves_style(draft: &RunStyle, saved: &RunStyle) -> bool {
    let inherits = RunStyle {
        size: draft.size.or(saved.size),
        color: draft.color.or(saved.color),
        align: draft.align.or(saved.align),
        ..draft.clone()
    };
    inherits == *saved
}

fn preserves_runs(draft: &[Run], saved: &[Run]) -> bool {
    fn chars(runs: &[Run]) -> impl Iterator<Item = (char, &RunStyle)> {
        runs.iter()
            .flat_map(|run| run.as_text().chars().map(|ch| (ch, run.style())))
    }
    let mut saved = chars(saved);
    chars(draft).all(|(ch, style)| {
        saved
            .next()
            .is_some_and(|(saved_ch, saved)| ch == saved_ch && preserves_style(style, saved))
    }) && saved.next().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn para(runs: Vec<Run>) -> Block {
        Block::Paragraph(Paragraph {
            source: Default::default(),
            runs,
            list: None,
        })
    }

    fn cell(lines: &[&str]) -> Cell {
        Cell {
            paragraphs: lines
                .iter()
                .map(|line| Paragraph {
                    source: Default::default(),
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
                    source: Default::default(),
                    level: 1,
                    runs: vec![Run::plain("Title")],
                },
                para(vec![Run::plain("first "), Run::plain("line")]),
                Block::Table {
                    source: Default::default(),
                    rows: vec![vec![
                        Cell {
                            paragraphs: vec![
                                Paragraph {
                                    source: Default::default(),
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
            source: Default::default(),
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
                source: Default::default(),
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
                source: Default::default(),
                level: 2,
                runs: vec![Run::plain("first")]
            }
        );
        assert_eq!(
            doc.blocks[1],
            Block::Heading {
                source: Default::default(),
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
                    source: Default::default(),
                    rows: vec![vec![cell(&["cell"])]],
                },
            ],
        };
        set_heading(&mut doc, 0..20, Some(7));
        assert!(matches!(&doc.blocks[0], Block::Paragraph(_)));
        // Tables are never touched by paragraph-level ops.
        let before = doc.clone();
        set_heading(&mut doc, 0..20, Some(1));
        assert_eq!(doc.blocks[1], before.blocks[1].clone());
    }

    /// #405: the explicit setter reaches the title level exactly like the
    /// heading cycle does on formats that store one.
    #[test]
    fn set_heading_sets_the_title_level() {
        let mut doc = Document {
            blocks: vec![para(vec![Run::plain("text")])],
        };
        set_heading(&mut doc, 0..4, Some(0));
        assert!(matches!(&doc.blocks[0], Block::Heading { level: 0, .. }));
        set_heading(&mut doc, 0..4, Some(2));
        assert!(matches!(&doc.blocks[0], Block::Heading { level: 2, .. }));
    }

    #[test]
    fn set_list_sets_switches_and_clears_marks_preserving_depth() {
        let mut doc = Document {
            blocks: vec![
                para(vec![Run::plain("item")]),
                Block::Heading {
                    source: Default::default(),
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

    #[test]
    fn underline_and_strikethrough_split_and_merge_like_bold() {
        for (toggle, on) in [
            (
                toggle_underline as fn(&mut Document, std::ops::Range<usize>),
                RunStyle {
                    underline: true,
                    ..Default::default()
                },
            ),
            (
                toggle_strikethrough,
                RunStyle {
                    strikethrough: true,
                    ..Default::default()
                },
            ),
        ] {
            let original = Document {
                blocks: vec![
                    para(vec![Run::plain("naïve text")]),
                    Block::Table {
                        rows: vec![vec![cell(&["cell"])]],
                        source: Source::default(),
                    },
                ],
            };
            let mut doc = original.clone();
            toggle(&mut doc, 3..3);
            assert_eq!(doc, original, "an empty selection is a no-op");
            // Runs past the paragraph into the table, which stays untouched.
            toggle(&mut doc, 7..40);
            assert_eq!(
                para_runs(&doc),
                &[
                    Run::plain("naïve "),
                    Run::Span {
                        text: "text".into(),
                        style: on
                    }
                ]
            );
            assert_eq!(doc.blocks[1], original.blocks[1]);
            toggle(&mut doc, 7..11);
            assert_eq!(doc, original, "toggling back merges the runs again");
        }
    }

    #[test]
    fn heading_and_list_cycles_are_uniform_over_mixed_selections() {
        let mut doc = Document {
            blocks: vec![
                para(vec![Run::plain("one")]),
                Block::Heading {
                    level: 4,
                    runs: vec![Run::plain("two")],
                    source: Source::default(),
                },
            ],
        };
        let level = |doc: &Document, index: usize| match &doc.blocks[index] {
            Block::Heading { level, .. } => Some(*level),
            _ => None,
        };
        assert_eq!(cycle_heading(&mut doc, 0..8, true), Some(Some(0)));
        assert_eq!((level(&doc, 0), level(&doc, 1)), (Some(0), Some(0)));
        for expected in [1, 2, 3, 4, 5, 6] {
            assert_eq!(cycle_heading(&mut doc, 1..1, true), Some(Some(expected)));
        }
        assert_eq!(cycle_heading(&mut doc, 1..1, true), Some(None));
        assert_eq!(cycle_heading(&mut doc, 1..1, false), Some(Some(1)));
        assert_eq!(toggle_list(&mut doc, 1..1), None, "headings hold no list");
        set_heading(&mut doc, 0..8, None);
        assert_eq!(toggle_list(&mut doc, 0..8), Some(Some(ListKind::Bullet)));
        assert_eq!(toggle_list(&mut doc, 0..8), Some(Some(ListKind::Ordered)));
        assert_eq!(toggle_list(&mut doc, 0..8), Some(None));
    }

    #[test]
    fn text_changes_follow_the_caret_between_equal_characters() {
        assert_eq!(text_change("aab", "aab", 0), None);
        // An "a" typed first, not last.
        assert_eq!(text_change("aab", "aaab", 1), Some((0..0, "a")));
        assert_eq!(text_change("aab", "aaab", 3), Some((2..2, "a")));
        assert_eq!(text_change("héllo", "hllo", 1), Some((1..3, "")));
        assert_eq!(text_change("abc", "xyz", 0), Some((0..3, "xyz")));
    }

    #[test]
    fn replacing_text_keeps_the_surrounding_styles() {
        let link = RunStyle {
            link: Some("https://example.net".into()),
            ..Default::default()
        };
        let mut doc = Document {
            blocks: vec![para(vec![
                Run::plain("a "),
                bold_span("bold"),
                Run::Span {
                    text: "link".into(),
                    style: link.clone(),
                },
            ])],
        };
        replace_range(&mut doc, 6..6, "er").unwrap();
        replace_range(&mut doc, 12..12, "!").unwrap();
        replace_range(&mut doc, 0..1, "the").unwrap();
        assert_eq!(
            para_runs(&doc),
            &[
                Run::plain("the "),
                bold_span("bolder"),
                Run::Span {
                    text: "link".into(),
                    style: link
                },
                Run::plain("!"),
            ]
        );
        let before = doc.clone();
        assert!(replace_range(&mut doc, 0..0, "bad\u{7}").is_err());
        assert_eq!(doc, before);
    }

    #[test]
    fn preservation_ignores_run_boundaries_but_no_content() {
        let one = Document {
            blocks: vec![para(vec![bold_span("bold"), Run::plain(" tail")])],
        };
        let split = Document {
            blocks: vec![para(vec![
                bold_span("bo"),
                bold_span("ld"),
                Run::plain(" tail"),
            ])],
        };
        assert!(preserves(&one, &split));
        for other in [
            vec![para(vec![Run::plain("bold tail")])],
            vec![para(vec![bold_span("bold"), Run::plain(" tai")])],
            vec![para(vec![bold_span("bold"), Run::plain(" tail!")])],
            vec![],
        ] {
            assert!(!preserves(&one, &Document { blocks: other }));
        }
    }

    #[test]
    fn outline_lists_headings_with_their_levels() {
        let heading = |level, text: &str| Block::Heading {
            level,
            runs: vec![Run::plain(text), bold_span("!")],
            source: Source::default(),
        };
        let doc = Document {
            blocks: vec![
                heading(0, "Report"),
                para(vec![Run::plain("body")]),
                heading(2, "Part"),
            ],
        };
        let entries: Vec<_> = outline(&doc)
            .into_iter()
            .map(|entry| (entry.level, entry.text))
            .collect();
        assert_eq!(
            entries,
            [(0, "Report!".to_owned()), (2, "Part!".to_owned())]
        );
    }

    #[test]
    fn matches_cover_the_whole_document_and_fold_case() {
        let doc = Document {
            blocks: vec![
                para(vec![Run::plain("The "), bold_span("the"), Run::plain("me")]),
                Block::Table {
                    rows: vec![vec![cell(&["other"])]],
                    source: Source::default(),
                },
                para(vec![Run::plain("ÉTÉ été")]),
            ],
        };
        let text = plain_text(&doc);
        let found = |query: &str, case: bool| -> Vec<&str> {
            find_matches(&text, query, case)
                .into_iter()
                .map(|range| &text[range])
                .collect()
        };
        assert_eq!(found("the", false), ["The", "the", "the"]);
        assert_eq!(found("the", true), ["the", "the"]);
        assert_eq!(found("été", false), ["ÉTÉ", "été"]);
        // Matches cross run boundaries but never overlap.
        assert_eq!(found("e theme", false), ["e theme"]);
        assert_eq!(find_matches("aaaa", "aa", false), [0..2, 2..4]);
        assert!(find_matches("İstanbul", "i", false).is_empty());
        assert!(found("", false).is_empty());
    }

    #[test]
    fn replacing_every_match_keeps_each_matchs_formatting() {
        let mut doc = Document {
            blocks: vec![
                para(vec![Run::plain("cat "), bold_span("cat")]),
                para(vec![Run::plain("concat")]),
            ],
        };
        let matches = find_matches(&plain_text(&doc), "cat", false);
        replace_all(&mut doc, &matches, "mouse").unwrap();
        assert_eq!(
            doc.blocks,
            [
                para(vec![Run::plain("mouse "), bold_span("mouse")]),
                para(vec![Run::plain("conmouse")]),
            ]
        );
    }

    fn heading(text: &str) -> Block {
        Block::Heading {
            level: 2,
            runs: vec![Run::plain(text)],
            source: Source::at(9),
        }
    }

    fn item(text: &str) -> Block {
        Block::Paragraph(Paragraph {
            runs: vec![Run::plain(text)],
            list: Some(ListMark {
                kind: ListKind::Bullet,
                depth: 0,
            }),
            source: Source::at(3),
        })
    }

    fn picture() -> Block {
        Block::Frame {
            image: Some("a.png".into()),
            title: None,
            source: Source::at(5),
        }
    }

    /// Applies one text edit and checks the flattened text agrees with it.
    fn edited(blocks: Vec<Block>, range: std::ops::Range<usize>, text: &str) -> Vec<Block> {
        let mut doc = Document { blocks };
        let mut expected = plain_text(&doc);
        expected.replace_range(range.clone(), text);
        replace_range(&mut doc, range, text).unwrap();
        assert_eq!(plain_text(&doc), expected);
        doc.blocks
    }

    #[test]
    fn blank_lines_split_and_merge_paragraphs() {
        let text = |blocks: &[Block]| -> Vec<String> {
            blocks
                .iter()
                .map(|block| {
                    let runs = block.runs().unwrap_or_default();
                    runs.iter().map(Run::as_text).collect()
                })
                .collect()
        };
        // Split in the middle: both halves keep list and provenance.
        let split = edited(vec![item("onetwo")], 3..3, "\n\n");
        assert_eq!(split, [item("one"), item("two")]);
        assert!(split[1].source().same(Source::at(3)));
        // A second Enter after a line break completes the paragraph break.
        assert_eq!(edited(vec![item("one\n")], 4..4, "\n").len(), 2);
        // After a heading comes body text; a break inside keeps two headings.
        let after = edited(vec![heading("Head")], 4..4, "\n\nbody");
        assert!(matches!(&after[1], Block::Paragraph(p) if p.list.is_none()));
        assert_eq!(text(&after), ["Head", "body"]);
        let inside = edited(vec![heading("Head")], 2..2, "\n\n");
        assert!(
            inside
                .iter()
                .all(|block| matches!(block, Block::Heading { .. }))
        );
        let ended = edited(vec![heading("Head")], 4..4, "\n\n");
        assert!(matches!(ended[1], Block::Paragraph(_)));
        let above = edited(vec![heading("Head")], 0..0, "\n\n");
        assert!(matches!(above[0], Block::Paragraph(_)));
        assert!(matches!(above[1], Block::Heading { .. }));
        // Pasting several paragraphs between two.
        let pasted = edited(vec![item("a"), heading("b")], 1..1, "1\n\n2\n\n3");
        assert_eq!(text(&pasted), ["a1", "2", "3", "b"]);

        // Deleting the break merges; deleting half of it leaves a line break.
        assert_eq!(
            edited(vec![item("a"), heading("b")], 1..3, ""),
            [item("ab")]
        );
        assert_eq!(edited(vec![item("a"), item("b")], 1..2, ""), [item("a\nb")]);
        assert_eq!(edited(vec![item("a"), item("b")], 2..3, ""), [item("a\nb")]);
        // A paragraph deleted from its start leaves the next one's kind.
        assert_eq!(
            edited(vec![item("a"), heading("b")], 0..3, ""),
            [heading("b")]
        );
        // Blank lines the document came with are not reinterpreted.
        assert_eq!(edited(vec![item("a\n\nb")], 4..4, "c"), [item("a\n\nbc")]);
    }

    #[test]
    fn merging_carries_images_and_never_crosses_tables() {
        let merged = edited(vec![item("a"), picture(), item("b")], 1..3, "");
        assert_eq!(merged, [picture(), item("ab")]);
        let mut doc = Document {
            blocks: vec![
                item("a"),
                Block::Table {
                    rows: vec![vec![cell(&["t"])]],
                    source: Source::default(),
                },
                item("b"),
            ],
        };
        let before = doc.clone();
        assert!(replace_range(&mut doc, 0..5, "").is_err());
        assert!(replace_range(&mut doc, 4..6, "").is_err());
        assert!(replace_range(&mut doc, 4..6, "x").is_err());
        assert_eq!(doc, before);
    }

    #[test]
    fn paragraphs_are_added_and_removed_around_tables_and_in_empty_documents() {
        let table = || Block::Table {
            rows: vec![vec![cell(&["t"])], vec![cell(&["u"])]],
            source: Source::default(),
        };
        let empty = |blocks: &[Block], index: usize| blocks[index].runs().unwrap().is_empty();
        let mut doc = Document {
            blocks: vec![item("a"), table()],
        };
        // Beside the list item, then after the table from either row.
        assert_eq!(add_paragraph(&mut doc, 0), 3);
        assert!(matches!(&doc.blocks[1], Block::Paragraph(p) if p.list.is_some()));
        assert!(empty(&doc.blocks, 1));
        let caret = add_paragraph(&mut doc, 6);
        assert_eq!(doc.blocks.len(), 4);
        assert!(empty(&doc.blocks, 3));
        assert_eq!(caret, plain_text(&doc).len());
        // The table itself is never removed.
        assert!(remove_paragraphs(&mut doc, 6..6).is_err());
        let end = plain_text(&doc).len();
        remove_paragraphs(&mut doc, 0..end + 1).unwrap();
        assert_eq!(doc.blocks, [table()]);

        let mut doc = Document::default();
        assert_eq!(add_paragraph(&mut doc, 0), 0);
        assert_eq!(doc.blocks.len(), 1);
        // The only paragraph empties instead of leaving no paragraph at all.
        let mut doc = Document {
            blocks: vec![heading("only")],
        };
        assert_eq!(remove_paragraphs(&mut doc, 1..1), Ok(0));
        assert_eq!(doc.blocks, [para(vec![])]);

        let mut doc = Document {
            blocks: vec![item("a"), item("b"), picture(), item("c")],
        };
        assert_eq!(remove_paragraphs(&mut doc, 3..3), Ok(3));
        assert_eq!(doc.blocks, [item("a"), picture(), item("c")]);
        assert!(
            remove_paragraphs(&mut doc, 3..3)
                .unwrap_err()
                .contains("image")
        );
    }

    #[test]
    fn cell_text_edits_leave_the_table_structure_alone() {
        let table = |rows: Vec<Vec<Cell>>| Block::Table {
            rows,
            source: Source::default(),
        };
        let original = || {
            vec![
                item("before"),
                table(vec![
                    vec![cell(&["a", "b"]), Cell::default(), cell(&["c"])],
                    vec![cell(&["d"])],
                ]),
                item("after"),
            ]
        };
        // Row one flattens to "a\nb\t\tc" from offset 8.
        assert_eq!(
            plain_text(&Document { blocks: original() }),
            "before\n\na\nb\t\tc\n\nd\n\nafter"
        );
        let edit = |range, text: &str| edited(original(), range, text)[1].clone();
        assert_eq!(
            edit(10..11, "B!"),
            table(vec![
                vec![cell(&["a", "B!"]), Cell::default(), cell(&["c"])],
                vec![cell(&["d"])],
            ])
        );
        // An empty cell takes text, and the last cell of a row its end.
        assert_eq!(
            edit(12..12, "new"),
            table(vec![
                vec![cell(&["a", "b"]), cell(&["new"]), cell(&["c"])],
                vec![cell(&["d"])],
            ])
        );
        assert_eq!(
            edit(16..17, "D"),
            table(vec![
                vec![cell(&["a", "b"]), Cell::default(), cell(&["c"])],
                vec![cell(&["D"])],
            ])
        );
        for (range, text) in [
            (9..10, ""),    // between a cell's paragraphs
            (11..12, ""),   // between cells
            (10..14, "x"),  // across cells
            (14..16, ""),   // between rows
            (8..8, "a\tb"), // a new column
        ] {
            let mut doc = Document { blocks: original() };
            assert!(
                replace_range(&mut doc, range.clone(), text).is_err(),
                "{range:?}"
            );
            assert_eq!(doc.blocks, original());
        }
    }

    #[test]
    fn cells_step_in_reading_order_and_clear() {
        let mut doc = Document {
            blocks: vec![
                item("x"),
                Block::Table {
                    rows: vec![vec![cell(&["a", "b"]), cell(&["c"])], vec![cell(&[""])]],
                    source: Source::default(),
                },
            ],
        };
        assert_eq!(cell_ranges(&doc), [3..6, 7..8, 10..10]);
        assert_eq!(step_cell(&doc, 0, true), Some(3..6));
        assert_eq!(step_cell(&doc, 4, true), Some(7..8));
        assert_eq!(step_cell(&doc, 10, true), Some(3..6), "wraps");
        assert_eq!(step_cell(&doc, 7, false), Some(3..6));
        assert_eq!(step_cell(&doc, 3, false), Some(10..10), "wraps");
        assert_eq!(clear_cell(&mut doc, 0), None);
        assert_eq!(clear_cell(&mut doc, 5), Some(3));
        assert_eq!(plain_text(&doc), "x\n\n\n\tc\n\n");
        assert_eq!(step_cell(&Document::default(), 0, true), None);
    }
}
