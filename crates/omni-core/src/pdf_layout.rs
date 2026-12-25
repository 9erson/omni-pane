//! Structure from page geometry (#593): reading order with columns, headings,
//! paragraphs, lists, code, links and tables. Pure; the app supplies what
//! pdfium found on each page. Coordinates are points from the page's top left.

mod docx;
mod markdown;
mod tables;

pub use docx::{Picture, to_docx};
pub use markdown::to_markdown;
pub use tables::{NO_TABLES, as_number, to_csv};

pub const NO_TEXT: &str = "No text layer on these pages · run OCR PDF first";

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl Rect {
    pub fn new(x0: f32, y0: f32, x1: f32, y1: f32) -> Self {
        Self { x0, y0, x1, y1 }
    }
    fn width(&self) -> f32 {
        self.x1 - self.x0
    }
    fn height(&self) -> f32 {
        self.y1 - self.y0
    }
    fn center(&self) -> (f32, f32) {
        ((self.x0 + self.x1) / 2.0, (self.y0 + self.y1) / 2.0)
    }
    fn holds(&self, (x, y): (f32, f32)) -> bool {
        x >= self.x0 && x <= self.x1 && y >= self.y0 && y <= self.y1
    }
    fn union(&self, other: &Self) -> Self {
        Self::new(
            self.x0.min(other.x0),
            self.y0.min(other.y0),
            self.x1.max(other.x1),
            self.y1.max(other.y1),
        )
    }
}

/// A run of same-styled text on one line.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextSpan {
    pub text: String,
    pub rect: Rect,
    pub size: f32,
    pub bold: bool,
    pub italic: bool,
    pub mono: bool,
}

#[derive(Clone, Debug, Default)]
pub struct PageGeometry {
    pub width: f32,
    pub height: f32,
    pub spans: Vec<TextSpan>,
    /// Horizontal and vertical ruling lines, as thin rectangles.
    pub rules: Vec<Rect>,
    pub links: Vec<(Rect, String)>,
    /// Where images sit; `Block::Image` refers back by index.
    pub images: Vec<Rect>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Run {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub mono: bool,
    pub link: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Block {
    Heading {
        level: u8,
        runs: Vec<Run>,
    },
    Paragraph(Vec<Run>),
    Item {
        ordered: bool,
        number: u32,
        depth: u8,
        runs: Vec<Run>,
    },
    Code(String),
    /// Rows of equal length.
    Table(Vec<Vec<String>>),
    Image {
        page: usize,
        index: usize,
    },
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Document {
    pub blocks: Vec<Block>,
}

impl Document {
    pub fn tables(&self) -> impl Iterator<Item = &Vec<Vec<String>>> {
        self.blocks.iter().filter_map(|block| match block {
            Block::Table(rows) => Some(rows),
            _ => None,
        })
    }
}

/// One stretch of a visual line without a wide gap in it.
#[derive(Clone, Debug)]
struct Segment {
    rect: Rect,
    size: f32,
    runs: Vec<Run>,
    spans_mono: bool,
    spans_bold: bool,
}

impl Segment {
    fn text(&self) -> String {
        self.runs.iter().map(|r| r.text.as_str()).collect()
    }
}

/// Reconstruct the document. Fails when no page has any text.
pub fn analyze(pages: &[PageGeometry]) -> Result<Document, String> {
    if pages
        .iter()
        .all(|p| p.spans.iter().all(|s| s.text.trim().is_empty()))
    {
        return Err(NO_TEXT.into());
    }
    let body = body_size(pages);
    let sizes = heading_sizes(pages, body);
    let mut blocks = Vec::new();
    for (number, page) in pages.iter().enumerate() {
        analyze_page(number, page, body, &sizes, &mut blocks);
    }
    Ok(Document { blocks })
}

fn half(size: f32) -> i32 {
    (size * 2.0).round() as i32
}

/// The most common size, by characters.
fn body_size(pages: &[PageGeometry]) -> f32 {
    let mut count = std::collections::BTreeMap::new();
    for span in pages.iter().flat_map(|p| &p.spans) {
        *count.entry(half(span.size)).or_insert(0) += span.text.trim().chars().count();
    }
    count
        .into_iter()
        .max_by_key(|&(_, n)| n)
        .map_or(10.0, |(size, _)| size as f32 / 2.0)
}

/// Sizes clearly above the body, largest first.
fn heading_sizes(pages: &[PageGeometry], body: f32) -> Vec<i32> {
    let mut sizes: Vec<i32> = pages
        .iter()
        .flat_map(|p| &p.spans)
        .filter(|s| s.size > body * 1.15 && !s.text.trim().is_empty())
        .map(|s| half(s.size))
        .collect();
    sizes.sort_unstable_by(|a, b| b.cmp(a));
    sizes.dedup_by(|a, b| (*a - *b).abs() <= 2);
    sizes
}

fn analyze_page(
    number: usize,
    page: &PageGeometry,
    body: f32,
    sizes: &[i32],
    out: &mut Vec<Block>,
) {
    let mut spans: Vec<&TextSpan> = page
        .spans
        .iter()
        .filter(|s| !s.text.trim().is_empty())
        .collect();
    // Ruled grids claim their text first.
    let mut floats: Vec<(Rect, Block)> = Vec::new();
    for grid in grids(&page.rules) {
        let area = Rect::new(
            grid.xs[0],
            grid.ys[0],
            *grid.xs.last().unwrap(),
            *grid.ys.last().unwrap(),
        );
        let (inside, outside): (Vec<_>, Vec<_>) =
            spans.into_iter().partition(|s| area.holds(s.rect.center()));
        spans = outside;
        if inside.is_empty() {
            continue;
        }
        let rows = grid
            .ys
            .windows(2)
            .map(|y| {
                grid.xs
                    .windows(2)
                    .map(|x| {
                        let cell = Rect::new(x[0], y[0], x[1], y[1]);
                        let held: Vec<_> = inside
                            .iter()
                            .copied()
                            .filter(|s| cell.holds(s.rect.center()))
                            .collect();
                        lines(&held, &page.links)
                            .iter()
                            .flatten()
                            .map(Segment::text)
                            .collect::<Vec<_>>()
                            .join(" ")
                            .trim()
                            .to_owned()
                    })
                    .collect()
            })
            .collect();
        floats.push((area, Block::Table(rows)));
    }
    for (index, &rect) in page.images.iter().enumerate() {
        floats.push((
            rect,
            Block::Image {
                page: number,
                index,
            },
        ));
    }
    let all = lines(&spans, &page.links);
    for column in columns(all, page.width) {
        let area = column
            .iter()
            .flatten()
            .map(|s| s.rect)
            .reduce(|a, b| a.union(&b));
        let Some(area) = area else { continue };
        // Floats that start above this column's text and share its width.
        let mut mine = Vec::new();
        floats.retain(|(rect, block)| {
            let x = rect.center().0;
            let here = rect.y0 <= area.y1 && x >= area.x0 - body && x <= area.x1 + body;
            if here {
                mine.push((*rect, block.clone()));
            }
            !here
        });
        mine.sort_by(|a, b| a.0.y0.total_cmp(&b.0.y0));
        column_blocks(column, mine, area, body, sizes, out);
    }
    floats.sort_by(|a, b| a.0.y0.total_cmp(&b.0.y0));
    out.extend(floats.into_iter().map(|(_, block)| block));
}

struct Grid {
    xs: Vec<f32>,
    ys: Vec<f32>,
}

/// Connected sets of ruling lines that enclose at least two cells.
fn grids(rules: &[Rect]) -> Vec<Grid> {
    const SLACK: f32 = 2.5;
    let touches = |a: &Rect, b: &Rect| {
        a.x0 <= b.x1 + SLACK && b.x0 <= a.x1 + SLACK && a.y0 <= b.y1 + SLACK && b.y0 <= a.y1 + SLACK
    };
    let mut groups: Vec<Vec<Rect>> = Vec::new();
    for rule in rules.iter().take(4000) {
        let mut merged = vec![*rule];
        groups.retain_mut(|group| {
            let joins = group.iter().any(|r| touches(r, rule));
            if joins {
                merged.append(group);
            }
            !joins
        });
        groups.push(merged);
    }
    let cluster = |mut values: Vec<f32>| {
        values.sort_by(f32::total_cmp);
        values.dedup_by(|a, b| (*a - *b).abs() <= SLACK);
        values
    };
    let mut out: Vec<Grid> = groups
        .into_iter()
        .filter_map(|group| {
            let across = group.iter().filter(|r| r.width() >= r.height());
            let down = group.iter().filter(|r| r.width() < r.height());
            let ys = cluster(across.map(|r| r.center().1).collect());
            let xs = cluster(down.map(|r| r.center().0).collect());
            (xs.len() >= 2 && ys.len() >= 2 && (xs.len() - 1) * (ys.len() - 1) >= 2)
                .then_some(Grid { xs, ys })
        })
        .collect();
    out.sort_by(|a, b| a.ys[0].total_cmp(&b.ys[0]));
    out
}

fn link_at<'a>(links: &'a [(Rect, String)], point: (f32, f32)) -> Option<&'a String> {
    links
        .iter()
        .find(|(rect, _)| rect.holds(point))
        .map(|(_, uri)| uri)
}

fn push_run(runs: &mut Vec<Run>, run: Run) {
    match runs.last_mut() {
        Some(last)
            if (last.bold, last.italic, last.mono, &last.link)
                == (run.bold, run.italic, run.mono, &run.link) =>
        {
            last.text.push_str(&run.text)
        }
        _ => runs.push(run),
    }
}

/// Visual lines top to bottom, each split into segments at wide gaps.
fn lines(spans: &[&TextSpan], links: &[(Rect, String)]) -> Vec<Vec<Segment>> {
    let mut sorted: Vec<&TextSpan> = spans.to_vec();
    sorted.sort_by(|a, b| a.rect.center().1.total_cmp(&b.rect.center().1));
    let mut rows: Vec<(f32, f32, Vec<&TextSpan>)> = Vec::new();
    for span in sorted {
        let (y, h) = (span.rect.center().1, span.rect.height());
        match rows.last_mut() {
            Some((ry, rh, row)) if (y - *ry).abs() < rh.min(h) * 0.5 => row.push(span),
            _ => rows.push((y, h, vec![span])),
        }
    }
    rows.into_iter()
        .map(|(_, _, mut row)| {
            row.sort_by(|a, b| a.rect.x0.total_cmp(&b.rect.x0));
            let mut segments: Vec<Segment> = Vec::new();
            for span in row {
                let run = Run {
                    text: span.text.clone(),
                    bold: span.bold,
                    italic: span.italic,
                    mono: span.mono,
                    link: link_at(links, span.rect.center()).cloned(),
                };
                match segments.last_mut() {
                    Some(last) if span.rect.x0 - last.rect.x1 <= span.size.max(last.size) * 1.2 => {
                        let gap = span.rect.x0 - last.rect.x1;
                        let spaced = last.text().ends_with(char::is_whitespace)
                            || run.text.starts_with(char::is_whitespace);
                        if gap > span.size * 0.15 && !spaced {
                            // The space joins neither style's markers.
                            last.runs.push(Run {
                                text: " ".into(),
                                ..Run::default()
                            });
                        }
                        push_run(&mut last.runs, run);
                        last.rect = last.rect.union(&span.rect);
                        last.size = last.size.max(span.size);
                        last.spans_mono &= span.mono;
                        last.spans_bold &= span.bold;
                    }
                    _ => segments.push(Segment {
                        rect: span.rect,
                        size: span.size,
                        runs: vec![run],
                        spans_mono: span.mono,
                        spans_bold: span.bold,
                    }),
                }
            }
            segments
        })
        .collect()
}

/// Split two-column prose into reading order: whatever crosses the gutter
/// separates bands, and each band reads left then right.
fn columns(lines: Vec<Vec<Segment>>, width: f32) -> Vec<Vec<Vec<Segment>>> {
    let Some(gutter) = gutter(&lines, width) else {
        return vec![lines];
    };
    let mut out = Vec::new();
    let (mut left, mut right) = (Vec::new(), Vec::new());
    let mut full = Vec::new();
    for line in lines {
        if line
            .iter()
            .any(|s| s.rect.x0 < gutter && s.rect.x1 > gutter)
        {
            out.extend([std::mem::take(&mut left), std::mem::take(&mut right)]);
            full.push(line);
            continue;
        }
        out.push(std::mem::take(&mut full));
        let (l, r): (Vec<_>, Vec<_>) = line.into_iter().partition(|s| s.rect.x1 <= gutter);
        if !l.is_empty() {
            left.push(l);
        }
        if !r.is_empty() {
            right.push(r);
        }
    }
    out.extend([full, left, right]);
    out.retain(|column| !column.is_empty());
    out
}

/// An x near the middle that prose stays clear of on both sides. Narrow cells
/// are a table's, not columns'.
fn gutter(lines: &[Vec<Segment>], width: f32) -> Option<f32> {
    let segments: Vec<&Segment> = lines.iter().flatten().collect();
    let wide = |side: &[&&Segment]| {
        let mut widths: Vec<f32> = side.iter().map(|s| s.rect.width()).collect();
        widths.sort_by(f32::total_cmp);
        widths.len() >= 3 && widths[widths.len() / 2] > width * 0.22
    };
    (35..=65)
        .map(|percent| width * percent as f32 / 100.0)
        .filter_map(|x| {
            let left: Vec<_> = segments.iter().filter(|s| s.rect.x1 <= x).collect();
            let right: Vec<_> = segments.iter().filter(|s| s.rect.x0 >= x).collect();
            let crossing = segments.len() - left.len() - right.len();
            (wide(&left) && wide(&right) && crossing * 3 <= left.len().min(right.len()))
                .then_some((crossing, x))
        })
        .min_by(|a, b| {
            a.0.cmp(&b.0).then(
                (a.1 - width / 2.0)
                    .abs()
                    .total_cmp(&(b.1 - width / 2.0).abs()),
            )
        })
        .map(|(_, x)| x)
}

/// `(ordered, number, bytes to drop)` for a line that opens a list item.
fn marker(text: &str) -> Option<(bool, u32, usize)> {
    let first = text.chars().next()?;
    let spaced = |at: usize| {
        let rest = &text[at..];
        let body = rest.trim_start();
        (body.len() < rest.len() || body.is_empty()).then_some(text.len() - body.len())
    };
    if "•◦▪‣●○■·".contains(first) {
        let rest = text[first.len_utf8()..].trim_start();
        return Some((false, 0, text.len() - rest.len()));
    }
    if "-–*".contains(first) {
        return spaced(first.len_utf8()).map(|at| (false, 0, at));
    }
    let digits = text.chars().take_while(char::is_ascii_digit).count();
    if (1..=3).contains(&digits) && matches!(text[digits..].chars().next(), Some('.' | ')')) {
        return spaced(digits + 1).map(|at| (true, text[..digits].parse().unwrap_or(1), at));
    }
    None
}

fn strip_prefix(runs: &mut Vec<Run>, mut bytes: usize) {
    while bytes > 0 && !runs.is_empty() {
        let len = runs[0].text.len();
        if len <= bytes {
            bytes -= len;
            runs.remove(0);
        } else {
            runs[0].text.drain(..bytes);
            bytes = 0;
        }
    }
    if let Some(first) = runs.first_mut() {
        first.text = first.text.trim_start().to_owned();
    }
}

/// A bullet or number set apart from its text reads as one segment.
fn join_markers(line: &mut Vec<Segment>) {
    if line.len() >= 2 {
        let head = line[0].text();
        let head = head.trim();
        if marker(&format!("{head} ")).is_some_and(|(_, _, at)| at > head.len()) {
            let mut next = line.remove(1);
            let first = &mut line[0];
            push_run(
                &mut first.runs,
                Run {
                    text: " ".into(),
                    ..Run::default()
                },
            );
            for run in next.runs.drain(..) {
                push_run(&mut first.runs, run);
            }
            first.rect = first.rect.union(&next.rect);
            first.spans_mono &= next.spans_mono;
            first.spans_bold &= next.spans_bold;
        }
    }
}

/// Column positions shared by consecutive multi-cell lines, or `None` when the
/// cells do not line up.
fn aligned_columns(rows: &[Vec<Segment>]) -> Option<Vec<(f32, f32)>> {
    let mut spans: Vec<(f32, f32)> = rows
        .iter()
        .flatten()
        .map(|s| (s.rect.x0, s.rect.x1))
        .collect();
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut merged: Vec<(f32, f32)> = Vec::new();
    for (x0, x1) in spans {
        match merged.last_mut() {
            Some(last) if x0 <= last.1 => last.1 = last.1.max(x1),
            _ => merged.push((x0, x1)),
        }
    }
    let widest = rows.iter().map(Vec::len).max()?;
    (merged.len() >= 2 && merged.len() == widest).then_some(merged)
}

/// The whitespace-aligned table starting at `lines[at]`, as (rows, taken).
fn table_at(lines: &[Vec<Segment>], at: usize) -> Option<(Vec<Vec<String>>, usize)> {
    let mut end = at;
    let mut columns = None;
    while end < lines.len() && lines[end].len() >= 2 {
        if end > at {
            let gap = lines[end][0].rect.y0 - lines[end - 1][0].rect.y1;
            if gap > lines[end][0].size * 2.0 {
                break;
            }
        }
        match aligned_columns(&lines[at..=end]) {
            Some(found) => columns = Some(found),
            None => break,
        }
        end += 1;
    }
    let columns = columns?;
    let taken = end - at;
    if taken < 2 || (taken == 2 && columns.len() < 3) {
        return None;
    }
    let rows = lines[at..end]
        .iter()
        .map(|line| {
            let mut row = vec![String::new(); columns.len()];
            for segment in line {
                let x = segment.rect.center().0;
                if let Some(col) = columns.iter().position(|c| x >= c.0 && x <= c.1) {
                    let text = segment.text();
                    row[col] = if row[col].is_empty() {
                        text.trim().to_owned()
                    } else {
                        format!("{} {}", row[col], text.trim())
                    };
                }
            }
            row
        })
        .collect();
    Some((rows, taken))
}

/// Join a wrapped line onto `runs`, undoing end-of-line hyphenation.
fn append(runs: &mut Vec<Run>, next: Vec<Run>) {
    let lower = next
        .first()
        .and_then(|r| r.text.chars().next())
        .is_some_and(char::is_lowercase);
    if let Some(last) = runs.last_mut() {
        let hyphenated = lower
            && last.text.ends_with('-')
            && last
                .text
                .chars()
                .rev()
                .nth(1)
                .is_some_and(char::is_alphabetic);
        if hyphenated {
            last.text.pop();
        } else if !last.text.ends_with(' ') {
            last.text.push(' ');
        }
    }
    for run in next {
        push_run(runs, run);
    }
}

enum Open {
    None,
    Paragraph(Vec<Run>),
    Heading(u8, Vec<Run>),
    Item(Block, f32),
    Code(Vec<(f32, String)>, f32),
}

fn close(open: &mut Open, out: &mut Vec<Block>) {
    match std::mem::replace(open, Open::None) {
        Open::None => {}
        Open::Paragraph(runs) => out.push(Block::Paragraph(runs)),
        Open::Heading(level, runs) => out.push(Block::Heading { level, runs }),
        Open::Item(item, _) => out.push(item),
        Open::Code(rows, size) => {
            let left = rows.iter().map(|r| r.0).fold(f32::MAX, f32::min);
            let code: Vec<String> = rows
                .into_iter()
                .map(|(x, text)| {
                    let indent = ((x - left) / (size * 0.6)).round().max(0.0) as usize;
                    format!("{}{}", " ".repeat(indent), text.trim_end())
                })
                .collect();
            out.push(Block::Code(code.join("\n")));
        }
    }
}

fn column_blocks(
    mut lines: Vec<Vec<Segment>>,
    mut floats: Vec<(Rect, Block)>,
    area: Rect,
    body: f32,
    sizes: &[i32],
    out: &mut Vec<Block>,
) {
    lines.iter_mut().for_each(join_markers);
    let mut open = Open::None;
    let mut bottom: Option<f32> = None;
    let mut right_edge = 0.0f32;
    let mut item_edges: Vec<f32> = Vec::new();
    let mut at = 0;
    while at < lines.len() {
        let top = lines[at][0].rect.y0;
        while floats.first().is_some_and(|(rect, _)| rect.y0 < top) {
            close(&mut open, out);
            out.push(floats.remove(0).1);
        }
        if let Some((rows, taken)) = table_at(&lines, at) {
            close(&mut open, out);
            out.push(Block::Table(rows));
            bottom = Some(lines[at + taken - 1][0].rect.y1);
            at += taken;
            continue;
        }
        let line = &lines[at];
        at += 1;
        let mut segment = line[0].clone();
        for next in &line[1..] {
            push_run(
                &mut segment.runs,
                Run {
                    text: " ".into(),
                    ..Run::default()
                },
            );
            next.runs
                .iter()
                .for_each(|r| push_run(&mut segment.runs, r.clone()));
            segment.rect = segment.rect.union(&next.rect);
            segment.spans_mono &= next.spans_mono;
            segment.spans_bold &= next.spans_bold;
        }
        let text = segment.text();
        let size = segment.size;
        let gap = bottom.map_or(f32::MAX, |b| segment.rect.y0 - b);
        bottom = Some(segment.rect.y1);
        let ended_short = right_edge < area.x1 - size * 3.0;
        let previous_right = right_edge;
        right_edge = segment.rect.x1;

        if segment.spans_mono {
            if let Open::Code(rows, _) = &mut open
                && gap < size * 1.5
            {
                rows.push((segment.rect.x0, text));
                continue;
            }
            close(&mut open, out);
            open = Open::Code(vec![(segment.rect.x0, text)], size);
            continue;
        }
        let level = if size > body * 1.15 {
            sizes
                .iter()
                .position(|&s| (s - half(size)).abs() <= 2)
                .map(|i| (i + 1).min(6) as u8)
        } else {
            // A short bold line on its own titles what follows.
            let alone = segment.spans_bold
                && text.chars().count() < 80
                && !text.trim_end().ends_with(['.', ',', ';'])
                && marker(&text).is_none()
                && gap > size * 0.5;
            alone.then(|| (sizes.len() + 1).min(6) as u8)
        };
        if let Some(level) = level {
            let mut runs = segment.runs;
            // The level carries the weight.
            runs.iter_mut().for_each(|r| r.bold = false);
            let mut joined = Vec::new();
            runs.into_iter().for_each(|r| push_run(&mut joined, r));
            if let Open::Heading(open_level, existing) = &mut open
                && *open_level == level
                && gap < size * 0.8
            {
                append(existing, joined);
                continue;
            }
            close(&mut open, out);
            open = Open::Heading(level, joined);
            continue;
        }
        if let Some((ordered, number, skip)) = marker(&text) {
            close(&mut open, out);
            let x = segment.rect.x0;
            if gap > size * 2.5 {
                item_edges.clear();
            }
            item_edges.retain(|&e| e <= x + size * 0.5);
            if item_edges.last().is_none_or(|&e| x > e + size * 0.8) {
                item_edges.push(x);
            }
            let mut runs = segment.runs;
            strip_prefix(&mut runs, skip);
            open = Open::Item(
                Block::Item {
                    ordered,
                    number,
                    depth: (item_edges.len() - 1).min(5) as u8,
                    runs,
                },
                x,
            );
            continue;
        }
        match &mut open {
            Open::Item(Block::Item { runs, .. }, x)
                if segment.rect.x0 > *x + size * 0.3 && gap < size * 0.8 =>
            {
                append(runs, segment.runs)
            }
            Open::Paragraph(runs)
                if gap < size * 0.8
                    && !(ended_short && text_ends_sentence(runs))
                    && !(segment.rect.x0 > area.x0 + size * 1.2
                        && previous_right > area.x1 - size * 3.0) =>
            {
                append(runs, segment.runs)
            }
            _ => {
                close(&mut open, out);
                open = Open::Paragraph(segment.runs);
            }
        }
    }
    close(&mut open, out);
    out.extend(floats.into_iter().map(|(_, block)| block));
}

fn text_ends_sentence(runs: &[Run]) -> bool {
    runs.last()
        .is_some_and(|r| r.text.trim_end().ends_with(['.', '!', '?', ':']))
}

#[cfg(test)]
pub(crate) mod tests;
