//! Pure, GPUI-free Markdown model over pulldown-cmark: parse document text
//! into a bounded block list of headings, paragraphs, fenced code blocks,
//! nested/task lists, blockquotes, horizontal rules, pipe tables and styled
//! runs with links and autolinks.
//! Parsing is entirely local; the UI crate consumes this Block model, never
//! the parser. Only explicitly rooted document previews admit local images.
//! Raw HTML is dropped. Only http(s) link targets survive parsing.

use pulldown_cmark::{CodeBlockKind, Options, Parser};

/// Block budget: parsing stops at this many blocks, with `truncated`.
pub const BLOCK_BUDGET: usize = 5_000;

/// Maximum lines inspected when scanning for leading YAML front matter.
const MAX_FRONT_MATTER_LINES: usize = 64;

/// Active inline formatting flags carried on a text run.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RunStyle {
    pub bold: bool,
    pub italic: bool,
    pub strikethrough: bool,
    pub code: bool,
    /// An http(s) link target; other schemes remain `None`.
    pub link: Option<String>,
}

/// Inline content of one block, preserving nested styles (e.g. bold italic
/// or bold links) alongside optional rooted local images.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Run {
    LocalImage(std::path::PathBuf),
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

    /// Extract visible text (empty for local images).
    pub fn as_text(&self) -> &str {
        match self {
            Self::LocalImage(_) => "",
            Self::Span { text, .. } => text,
        }
    }
}

/// Column alignment carried from the pipe-table alignment row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
}

/// One item inside an ordered, unordered, or GFM task list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListItem {
    /// `Some(true)` for `[x]`/`[X]`, `Some(false)` for `[ ]`, `None` otherwise.
    pub task: Option<bool>,
    pub blocks: Vec<Block>,
}

/// One block. Lists and quotes nest blocks recursively; malformed or
/// unterminated input renders best-effort.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    Heading {
        level: u8,
        runs: Vec<Run>,
    },
    Paragraph {
        runs: Vec<Run>,
    },
    /// Fenced or indented code, kept as plain text with an optional fence language.
    CodeBlock {
        lang: Option<String>,
        text: String,
    },
    /// A blockquote's set-off content.
    Quote {
        blocks: Vec<Block>,
    },
    /// Ordered when `start` is `Some(first number)`.
    List {
        start: Option<u64>,
        items: Vec<ListItem>,
    },
    Table {
        header: Vec<Vec<Run>>,
        align: Vec<Align>,
        rows: Vec<Vec<Vec<Run>>>,
    },
    /// Horizontal thematic break (`---`, `***`, `___`).
    Rule,
}

/// The parsed document: bounded blocks plus a truncation flag.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Document {
    pub blocks: Vec<Block>,
    pub truncated: bool,
}

/// Scan leading YAML front matter (`---` ... `---` or `...`).
/// Returns the byte offset immediately after the closing delimiter line and
/// the extracted top-level keys, or `(0, Vec::new())` when absent or unclosed.
/// Shared by both `parse_local` and `source_preview::MarkdownIndex` so
/// rendered block indices and source offsets stay aligned.
pub fn scan_front_matter(text: &str) -> (usize, Vec<String>) {
    let mut lines = text.split_inclusive('\n');
    let Some(first) = lines.next().filter(|l| l.trim_end() == "---") else {
        return (0, Vec::new());
    };
    let mut end = first.len();
    let mut keys = Vec::new();
    for raw in lines.take(MAX_FRONT_MATTER_LINES) {
        end += raw.len();
        let line = raw.trim_end();
        if matches!(line, "---" | "...") {
            return (end, keys);
        }
        if !line.starts_with(char::is_whitespace)
            && let Some((key, _)) = line.split_once(':')
        {
            let trimmed = key.trim();
            if !trimmed.is_empty() {
                keys.push(trimmed.to_string());
            }
        }
    }
    (0, Vec::new())
}

/// Streaming recursive-descent parser over pulldown-cmark events. The
/// parser drives pulldown lazily — events are consumed as produced, never
/// materialized into an intermediate Vec.
struct State<'a> {
    events: pulldown_cmark::Parser<'a>,
    root: Option<std::path::PathBuf>,
    images_left: usize,
    pixels_left: u64,
    /// An event consumed early (by a sub-collector that stopped at a block
    /// boundary) and handed back to the enclosing loop.
    pending: Option<pulldown_cmark::Event<'a>>,
    depth: usize,
    budget: usize,
    truncated: bool,
}

impl<'a> State<'a> {
    /// Next event, preferring one stashed by a sub-collector.
    fn next_event(&mut self) -> Option<pulldown_cmark::Event<'a>> {
        self.pending.take().or_else(|| self.events.next())
    }

    /// Parse top-level blocks until EOF. With `until`, stop right after the
    /// container's matching End event (and include the returned blocks).
    fn parse_blocks(
        &mut self,
        until: Option<pulldown_cmark::TagEnd>,
        mut task_slot: Option<&mut Option<bool>>,
    ) -> Vec<Block> {
        // A long run of quote markers can exhaust the stack before the
        // first block reaches the block counter. Discard the rest of that
        // container iteratively and resume its parent.
        if self.depth >= 48 {
            self.truncated = true;
            let mut nesting = 1;
            while let Some(event) = self.next_event() {
                match event {
                    pulldown_cmark::Event::Start(_) => nesting += 1,
                    pulldown_cmark::Event::End(_) => {
                        nesting -= 1;
                        if nesting == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
            }
            return Vec::new();
        }
        self.depth += 1;
        let result = self.parse_inner(until, task_slot.as_deref_mut());
        self.depth -= 1;
        result
    }

    fn parse_inner(
        &mut self,
        until: Option<pulldown_cmark::TagEnd>,
        mut task_slot: Option<&mut Option<bool>>,
    ) -> Vec<Block> {
        use pulldown_cmark::{Event, Tag, TagEnd};
        let mut blocks = Vec::new();
        while let Some(event) = self.next_event() {
            match event {
                Event::Start(Tag::Heading { level, .. }) => {
                    let runs = self.inline_runs(Some(TagEnd::Heading(level)));
                    self.push(
                        &mut blocks,
                        Block::Heading {
                            level: level as u8,
                            runs,
                        },
                    );
                }
                Event::Start(Tag::Paragraph) => {
                    let runs = self.inline_runs(Some(TagEnd::Paragraph));
                    self.push(&mut blocks, Block::Paragraph { runs });
                }
                Event::Start(Tag::CodeBlock(kind)) => {
                    let lang = match kind {
                        CodeBlockKind::Fenced(info) => {
                            let first = info.split_whitespace().next().unwrap_or("").trim();
                            (!first.is_empty()).then(|| first.to_string())
                        }
                        CodeBlockKind::Indented => None,
                    };
                    let text = self.raw_text(TagEnd::CodeBlock);
                    self.push(&mut blocks, Block::CodeBlock { lang, text });
                }
                Event::Start(Tag::List(start)) => {
                    let items = self.list_items();
                    self.push(&mut blocks, Block::List { start, items });
                }
                Event::Start(Tag::BlockQuote(_)) => {
                    // BlockQuote carries a kind only under ENABLE_GFM, which stays off;
                    // construct the exact terminator the parser can emit here.
                    let inner = self.parse_blocks(Some(TagEnd::BlockQuote(None)), None);
                    self.push(&mut blocks, Block::Quote { blocks: inner });
                }
                Event::Start(Tag::Table(alignments)) => {
                    if let Some(table) = self.table(alignments) {
                        self.push(&mut blocks, table);
                    }
                }
                Event::Start(Tag::HtmlBlock) => {
                    let _ = self.raw_text(TagEnd::HtmlBlock);
                }
                Event::Rule => {
                    self.push(&mut blocks, Block::Rule);
                }
                Event::TaskListMarker(done) => {
                    if let Some(slot) = task_slot.as_deref_mut()
                        && slot.is_none()
                    {
                        *slot = Some(done);
                    }
                }
                // Tight list items emit bare inline events with no
                // Paragraph wrapper; collect them into an implicit paragraph
                // so their text renders. Inline starts join the same
                // collector (the unknown-container skip below would drop
                // them). The boundary event is stashed and handled by the
                // enclosing loop.
                Event::Text(_) | Event::Code(_) | Event::SoftBreak | Event::HardBreak => {
                    self.pending = Some(event);
                    let runs = self.inline_runs(None);
                    if !runs.is_empty() {
                        self.push(&mut blocks, Block::Paragraph { runs });
                    }
                }
                Event::Start(
                    tag @ (Tag::Strong
                    | Tag::Emphasis
                    | Tag::Strikethrough
                    | Tag::Link { .. }
                    | Tag::Image { .. }),
                ) => {
                    self.pending = Some(Event::Start(tag));
                    let runs = self.inline_runs(None);
                    if !runs.is_empty() {
                        self.push(&mut blocks, Block::Paragraph { runs });
                    }
                }
                // Unknown or unsupported container: skip its content
                // wholesale so nothing half-renders.
                Event::Start(_) => {
                    let mut depth = 1usize;
                    while let Some(inner) = self.next_event() {
                        match inner {
                            Event::Start(_) => depth += 1,
                            Event::End(_) => {
                                depth -= 1;
                                if depth == 0 {
                                    break;
                                }
                            }
                            _ => {}
                        }
                    }
                }
                Event::End(tag) => {
                    if Some(&tag) == until.as_ref() {
                        return blocks;
                    }
                }
                _ => {}
            }
        }
        blocks
    }

    /// Push a block, honoring the block budget.
    fn push(&mut self, blocks: &mut Vec<Block>, block: Block) {
        if self.budget < BLOCK_BUDGET {
            self.budget += 1;
            blocks.push(block);
        } else {
            self.truncated = true;
        }
    }

    /// Consume raw text until the container closes (code blocks, HTML).
    fn raw_text(&mut self, until: pulldown_cmark::TagEnd) -> String {
        use pulldown_cmark::Event;
        let mut text = String::new();
        let mut depth = 1usize;
        while let Some(event) = self.next_event() {
            match event {
                Event::Start(_) => depth += 1,
                Event::End(tag) => {
                    depth -= 1;
                    if depth == 0 || tag == until {
                        break;
                    }
                }
                Event::Text(t) => text.push_str(&t),
                Event::SoftBreak | Event::HardBreak => text.push('\n'),
                _ => {}
            }
        }
        text
    }

    /// One list's items: each item's task flag and inner blocks until
    /// End(Item), and the whole list until End(List).
    fn list_items(&mut self) -> Vec<ListItem> {
        use pulldown_cmark::{Event, Tag, TagEnd};
        let mut items = Vec::new();
        while let Some(event) = self.next_event() {
            match event {
                Event::Start(Tag::Item) => {
                    let mut task = None;
                    let inner = self.parse_blocks(Some(TagEnd::Item), Some(&mut task));
                    items.push(ListItem {
                        task,
                        blocks: inner,
                    });
                }
                Event::End(TagEnd::List(_)) => return items,
                Event::Start(_) | Event::End(_) => {}
                _ => {}
            }
        }
        items
    }

    /// A table: header cells, alignment and body rows, preserving inline runs.
    /// Malformed tables degrade to whatever cells arrived.
    fn table(&mut self, alignments: Vec<pulldown_cmark::Alignment>) -> Option<Block> {
        use pulldown_cmark::{Event, Tag, TagEnd};
        let align_of = |a: &pulldown_cmark::Alignment| match a {
            pulldown_cmark::Alignment::Center => Align::Center,
            pulldown_cmark::Alignment::Right => Align::Right,
            _ => Align::Left,
        };
        let align: Vec<Align> = alignments.iter().map(align_of).collect();
        let mut header: Vec<Vec<Run>> = Vec::new();
        let mut rows: Vec<Vec<Vec<Run>>> = Vec::new();
        let mut in_head = false;
        let mut row: Vec<Vec<Run>> = Vec::new();
        while let Some(event) = self.next_event() {
            match event {
                Event::Start(Tag::TableHead) => in_head = true,
                Event::Start(Tag::TableRow) => row = Vec::new(),
                Event::Start(Tag::TableCell) => {
                    let runs = self.inline_runs(Some(TagEnd::TableCell));
                    if in_head {
                        header.push(runs);
                    } else {
                        row.push(runs);
                    }
                }
                Event::End(TagEnd::TableHead) => in_head = false,
                Event::End(TagEnd::TableRow) => {
                    if !row.is_empty() {
                        rows.push(std::mem::take(&mut row));
                    }
                }
                Event::End(TagEnd::Table) => {
                    if header.is_empty() && rows.is_empty() {
                        return None;
                    }
                    return Some(Block::Table {
                        header,
                        align,
                        rows,
                    });
                }
                _ => {}
            }
        }
        if header.is_empty() && rows.is_empty() {
            None
        } else {
            Some(Block::Table {
                header,
                align,
                rows,
            })
        }
    }

    /// Inline runs until `until` (an End event, or None to run to the next
    /// container boundary — used for tight list items, where the boundary
    /// Start/End event is stashed in `pending` for the enclosing loop).
    /// Nested styles stack accurately; HTML strips to nothing; links keep
    /// only http(s) targets; bare http(s) URLs in plain text promote to links.
    fn inline_runs(&mut self, until: Option<pulldown_cmark::TagEnd>) -> Vec<Run> {
        use pulldown_cmark::{Event, Tag, TagEnd};
        let mut runs = Vec::new();
        let mut bold_depth = 0usize;
        let mut italic_depth = 0usize;
        let mut strike_depth = 0usize;
        let mut link_stack: Vec<Option<String>> = Vec::new();
        // Coalesce adjacent plain-text events before autolink scanning because
        // pulldown-cmark splits text at emphasis/punctuation boundaries
        // (e.g. `_` inside `https://example.com/a_(b)`).
        let mut text_buf = String::new();
        let mut text_style: Option<(RunStyle, bool)> = None;

        let flush_text =
            |runs: &mut Vec<Run>, buf: &mut String, slot: &mut Option<(RunStyle, bool)>| {
                if let Some((style, in_link)) = slot.take() {
                    if !in_link {
                        push_autolinked(runs, buf, &style);
                    } else {
                        push_span(runs, buf, style);
                    }
                    buf.clear();
                }
            };

        let push_text = |text: &str,
                         buf: &mut String,
                         slot: &mut Option<(RunStyle, bool)>,
                         runs: &mut Vec<Run>,
                         style: RunStyle,
                         in_link: bool| {
            let key = (style, in_link);
            if slot.as_ref() != Some(&key) {
                flush_text(runs, buf, slot);
                *slot = Some(key);
            }
            buf.push_str(text);
        };

        let current_style = |b: usize, i: usize, s: usize, links: &[Option<String>]| RunStyle {
            bold: b > 0,
            italic: i > 0,
            strikethrough: s > 0,
            code: false,
            link: links.iter().rev().find_map(|l| l.clone()),
        };

        while let Some(event) = self.next_event() {
            match event {
                Event::End(tag) => {
                    if Some(&tag) == until.as_ref() {
                        flush_text(&mut runs, &mut text_buf, &mut text_style);
                        return runs;
                    }
                    match tag {
                        TagEnd::Strong => {
                            flush_text(&mut runs, &mut text_buf, &mut text_style);
                            bold_depth = bold_depth.saturating_sub(1);
                        }
                        TagEnd::Emphasis => {
                            flush_text(&mut runs, &mut text_buf, &mut text_style);
                            italic_depth = italic_depth.saturating_sub(1);
                        }
                        TagEnd::Strikethrough => {
                            flush_text(&mut runs, &mut text_buf, &mut text_style);
                            strike_depth = strike_depth.saturating_sub(1);
                        }
                        TagEnd::Link => {
                            flush_text(&mut runs, &mut text_buf, &mut text_style);
                            link_stack.pop();
                        }
                        _ if until.is_none() => {
                            flush_text(&mut runs, &mut text_buf, &mut text_style);
                            self.pending = Some(Event::End(tag));
                            return runs;
                        }
                        _ => {}
                    }
                }
                Event::Start(tag) => match tag {
                    Tag::Strong => {
                        flush_text(&mut runs, &mut text_buf, &mut text_style);
                        bold_depth += 1;
                    }
                    Tag::Emphasis => {
                        flush_text(&mut runs, &mut text_buf, &mut text_style);
                        italic_depth += 1;
                    }
                    Tag::Strikethrough => {
                        flush_text(&mut runs, &mut text_buf, &mut text_style);
                        strike_depth += 1;
                    }
                    Tag::Link { dest_url, .. } => {
                        flush_text(&mut runs, &mut text_buf, &mut text_style);
                        let target = (dest_url.starts_with("http://")
                            || dest_url.starts_with("https://"))
                        .then(|| dest_url.into_string());
                        link_stack.push(target);
                    }
                    Tag::Image { dest_url, .. } => {
                        flush_text(&mut runs, &mut text_buf, &mut text_style);
                        if let Some(root) = &self.root
                            && self.images_left > 0
                        {
                            self.images_left -= 1;
                            if let Some(path) = local_image(root, &dest_url, &mut self.pixels_left)
                            {
                                runs.push(Run::LocalImage(path));
                            } else {
                                push_span(&mut runs, "[Image unavailable]", RunStyle::default());
                            }
                        }
                        let mut depth = 1usize;
                        while let Some(inner) = self.next_event() {
                            match inner {
                                Event::Start(_) => depth += 1,
                                Event::End(_) => {
                                    depth -= 1;
                                    if depth == 0 {
                                        break;
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => {
                        // A container boundary in tight-item mode: stash it
                        // for the enclosing block loop and stop collecting.
                        if until.is_none() {
                            flush_text(&mut runs, &mut text_buf, &mut text_style);
                            self.pending = Some(Event::Start(tag));
                            return runs;
                        }
                    }
                },
                Event::Text(t) => {
                    let style = current_style(bold_depth, italic_depth, strike_depth, &link_stack);
                    push_text(
                        &t,
                        &mut text_buf,
                        &mut text_style,
                        &mut runs,
                        style,
                        !link_stack.is_empty(),
                    );
                }
                Event::Code(t) => {
                    flush_text(&mut runs, &mut text_buf, &mut text_style);
                    let mut style =
                        current_style(bold_depth, italic_depth, strike_depth, &link_stack);
                    style.code = true;
                    push_span(&mut runs, &t, style);
                }
                Event::SoftBreak | Event::HardBreak => {
                    let style = current_style(bold_depth, italic_depth, strike_depth, &link_stack);
                    push_text(
                        " ",
                        &mut text_buf,
                        &mut text_style,
                        &mut runs,
                        style,
                        !link_stack.is_empty(),
                    );
                }
                Event::Html(_) | Event::InlineHtml(_) => {}
                _ => {}
            }
        }
        flush_text(&mut runs, &mut text_buf, &mut text_style);
        runs
    }
}

/// Append a styled text span, merging consecutive spans with identical style.
fn push_span(runs: &mut Vec<Run>, text: &str, style: RunStyle) {
    if text.is_empty() {
        return;
    }
    if let Some(Run::Span {
        text: prev,
        style: prev_style,
    }) = runs.last_mut()
        && *prev_style == style
    {
        prev.push_str(text);
        return;
    }
    runs.push(Run::Span {
        text: text.to_string(),
        style,
    });
}

/// Single-pass SIMD scan for the next `http://` or `https://` prefix in `rest`.
fn find_http_scheme(rest: &str) -> Option<(usize, usize)> {
    let bytes = rest.as_bytes();
    for pos in memchr::memchr_iter(b'h', bytes) {
        let tail = &bytes[pos..];
        if tail.starts_with(b"https://") {
            return Some((pos, 8));
        }
        if tail.starts_with(b"http://") {
            return Some((pos, 7));
        }
    }
    None
}

/// Scan plain text for bare `http://` or `https://` URLs and promote them
/// into link runs, trimming trailing sentence punctuation while preserving
/// balanced parentheses inside URLs (e.g. Wikipedia links).
fn push_autolinked(runs: &mut Vec<Run>, text: &str, base: &RunStyle) {
    let mut cursor = 0;
    while cursor < text.len() {
        let rest = &text[cursor..];
        let Some((rel, scheme_len)) = find_http_scheme(rest) else {
            push_span(runs, rest, base.clone());
            break;
        };
        let start = cursor + rel;
        let preceded_by_word = text[..start]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric());
        let after_scheme = &text[start..];
        let raw_end = after_scheme
            .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\''))
            .map_or(text.len(), |i| start + i);
        let url = trim_url_trailing(&text[start..raw_end]);
        let has_host = url.len() > scheme_len
            && url[scheme_len..]
                .chars()
                .next()
                .is_some_and(|c| c.is_alphanumeric());
        if preceded_by_word || !has_host {
            // Not a valid standalone URL boundary; emit up through the scheme
            // prefix and keep scanning.
            let skip_to = (start + scheme_len).min(text.len());
            push_span(runs, &text[cursor..skip_to], base.clone());
            cursor = skip_to;
            continue;
        }
        if start > cursor {
            push_span(runs, &text[cursor..start], base.clone());
        }
        let mut link_style = base.clone();
        link_style.link = Some(url.to_string());
        push_span(runs, url, link_style);
        cursor = start + url.len();
    }
}

fn trim_url_trailing(raw: &str) -> &str {
    let mut end = raw.len();
    while end > 0 {
        let slice = &raw[..end];
        let Some(ch) = slice.chars().next_back() else {
            break;
        };
        let trim = match ch {
            '.' | ',' | ';' | ':' | '!' | '?' => true,
            ')' => {
                let opens = slice.bytes().filter(|&b| b == b'(').count();
                let closes = slice.bytes().filter(|&b| b == b')').count();
                closes > opens
            }
            ']' => {
                let opens = slice.bytes().filter(|&b| b == b'[').count();
                let closes = slice.bytes().filter(|&b| b == b']').count();
                closes > opens
            }
            _ => false,
        };
        if trim {
            end -= ch.len_utf8();
        } else {
            break;
        }
    }
    &raw[..end]
}

/// Parse Markdown text into the bounded Block model. Empty input yields an
/// empty document (an empty preview, not an error). CRLF line endings
/// parse like LF; malformed constructs render best-effort.
pub fn parse(text: &str) -> Document {
    parse_local(text, None)
}

fn local_image(
    root: &std::path::Path,
    target: &str,
    remaining: &mut u64,
) -> Option<std::path::PathBuf> {
    let relative = std::path::Path::new(target);
    if relative.is_absolute()
        || target.contains(':')
        || relative
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return None;
    }
    let path = root.join(relative).canonicalize().ok()?;
    if !path.starts_with(root) || !path.is_file() || path.metadata().ok()?.len() > 8 * 1024 * 1024 {
        return None;
    }
    if !matches!(
        path.extension()?.to_str()?.to_ascii_lowercase().as_str(),
        "jpg" | "jpeg" | "png"
    ) {
        return None;
    }
    let reader = image::ImageReader::open(&path)
        .ok()?
        .with_guessed_format()
        .ok()?;
    if !matches!(
        reader.format(),
        Some(image::ImageFormat::Png | image::ImageFormat::Jpeg)
    ) {
        return None;
    }
    let (w, h) = reader.into_dimensions().ok()?;
    *remaining = remaining.checked_sub(u64::from(w) * u64::from(h))?;
    Some(path)
}

/// Run on the background executor. Do not grant access above the source directory.
pub fn parse_local(text: &str, folder: Option<&std::path::Path>) -> Document {
    let (front_end, _) = scan_front_matter(text);
    let body = &text[front_end..];
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut state = State {
        root: folder.and_then(|p| p.canonicalize().ok()),
        images_left: 32,
        pixels_left: 24_000_000,
        events: Parser::new_ext(body, options),
        pending: None,
        depth: 0,
        budget: 0,
        truncated: false,
    };
    let blocks = state.parse_blocks(None, None);
    Document {
        blocks,
        truncated: state.truncated,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_of(runs: &[Run]) -> String {
        runs.iter().map(Run::as_text).collect()
    }

    fn paragraphs_text(doc: &Document) -> String {
        let mut out = String::new();
        for block in &doc.blocks {
            match block {
                Block::Heading { runs, .. } | Block::Paragraph { runs } => {
                    out.push_str(&text_of(runs));
                    out.push('\n');
                }
                Block::CodeBlock { text, .. } => out.push_str(text),
                Block::Quote { blocks } => {
                    for b in blocks {
                        if let Block::Paragraph { runs } = b {
                            out.push_str(&text_of(runs));
                        }
                    }
                    out.push('\n');
                }
                _ => {}
            }
        }
        out
    }

    #[test]
    fn headings_carry_levels_and_paragraphs_carry_runs() {
        let doc = parse("# Title\n\nBody line.\n\n### Deep heading\n");
        assert_eq!(doc.blocks.len(), 3);
        assert_eq!(
            doc.blocks[0],
            Block::Heading {
                level: 1,
                runs: vec![Run::plain("Title")]
            }
        );
        assert_eq!(
            doc.blocks[1],
            Block::Paragraph {
                runs: vec![Run::plain("Body line.")]
            }
        );
        assert_eq!(
            doc.blocks[2],
            Block::Heading {
                level: 3,
                runs: vec![Run::plain("Deep heading")]
            }
        );
        assert!(!doc.truncated);
    }

    #[test]
    fn emphasis_code_and_strikethrough_become_styled_runs() {
        let doc = parse("A **bold** and *italic* and ~~gone~~ and `code()`.\n");
        let Block::Paragraph { runs } = &doc.blocks[0] else {
            panic!("expected a paragraph");
        };
        assert_eq!(
            runs,
            &vec![
                Run::plain("A "),
                Run::Span {
                    text: "bold".into(),
                    style: RunStyle {
                        bold: true,
                        ..Default::default()
                    }
                },
                Run::plain(" and "),
                Run::Span {
                    text: "italic".into(),
                    style: RunStyle {
                        italic: true,
                        ..Default::default()
                    }
                },
                Run::plain(" and "),
                Run::Span {
                    text: "gone".into(),
                    style: RunStyle {
                        strikethrough: true,
                        ..Default::default()
                    }
                },
                Run::plain(" and "),
                Run::Span {
                    text: "code()".into(),
                    style: RunStyle {
                        code: true,
                        ..Default::default()
                    }
                },
                Run::plain("."),
            ]
        );
    }

    #[test]
    fn nested_emphasis_and_bold_links_preserve_all_active_styles() {
        let doc = parse("***both*** and [**bold link**](https://example.com) and **`boldcode`**\n");
        let Block::Paragraph { runs } = &doc.blocks[0] else {
            panic!("expected a paragraph");
        };
        assert!(runs.iter().any(|r| matches!(
            r,
            Run::Span { text, style }
                if text == "both" && style.bold && style.italic
        )));
        assert!(runs.iter().any(|r| matches!(
            r,
            Run::Span { text, style }
                if text == "bold link" && style.bold && style.link.as_deref() == Some("https://example.com")
        )));
        assert!(runs.iter().any(|r| matches!(
            r,
            Run::Span { text, style }
                if text == "boldcode" && style.bold && style.code
        )));
    }

    #[test]
    fn bare_and_angle_bracket_http_autolinks_promote_safely() {
        let doc = parse(
            "See https://example.com/a_(b). Also <https://angle.example>, ftp://nope.example, [https://rejected.example](ftp://nope), `https://in.code`, and foohttps://stuck.example!\n",
        );
        let Block::Paragraph { runs } = &doc.blocks[0] else {
            panic!("expected a paragraph");
        };
        let links: Vec<(&str, &str)> = runs
            .iter()
            .filter_map(|r| match r {
                Run::Span {
                    text,
                    style:
                        RunStyle {
                            link: Some(target), ..
                        },
                } => Some((text.as_str(), target.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(
            links,
            vec![
                ("https://example.com/a_(b)", "https://example.com/a_(b)"),
                ("https://angle.example", "https://angle.example"),
            ]
        );
        assert!(runs.iter().any(|r| matches!(
            r,
            Run::Span { text, style }
                if text == "https://in.code" && style.code && style.link.is_none()
        )));
        assert!(runs.iter().any(|r| matches!(
            r,
            Run::Span { text, style }
                if text.contains("https://rejected.example") && style.link.is_none()
        )));
    }

    #[test]
    fn front_matter_is_stripped_and_aligned_with_source_index() {
        let text = "---\ntitle: Guide\nauthor: Me\n---\n\n# First\n\n---\n\n## Second\n";
        let doc = parse(text);
        let index = crate::source_preview::MarkdownIndex::new(text);
        assert_eq!(index.front_matter, vec!["title", "author"]);
        assert_eq!(doc.blocks.len(), 3);
        assert!(matches!(doc.blocks[0], Block::Heading { level: 1, .. }));
        assert_eq!(doc.blocks[1], Block::Rule);
        assert!(matches!(doc.blocks[2], Block::Heading { level: 2, .. }));
        assert_eq!(index.headings.len(), 2);
        assert_eq!(index.headings[0].block, 0);
        assert_eq!(index.headings[1].block, 2);
    }

    #[test]
    fn horizontal_rules_parse_as_rule_blocks() {
        let doc = parse("Above\n\n---\n\n***\n\n___\n\nBelow\n");
        assert_eq!(
            doc.blocks
                .iter()
                .filter(|b| matches!(b, Block::Rule))
                .count(),
            3
        );
    }

    #[test]
    fn task_list_items_preserve_checked_state_including_nested() {
        let doc = parse("- [ ] open\n- [x] done\n  - [X] nested done\n- plain\n");
        let Block::List { items, .. } = &doc.blocks[0] else {
            panic!("expected a list");
        };
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].task, Some(false));
        assert_eq!(items[1].task, Some(true));
        let nested = items[1]
            .blocks
            .iter()
            .find_map(|b| match b {
                Block::List { items, .. } => Some(items),
                _ => None,
            })
            .expect("nested list");
        assert_eq!(nested[0].task, Some(true));
        assert_eq!(items[2].task, None);
    }

    #[test]
    fn soft_breaks_render_as_spaces() {
        let doc = parse("one line\nstill same paragraph\n");
        let Block::Paragraph { runs } = &doc.blocks[0] else {
            panic!("expected a paragraph");
        };
        assert!(text_of(runs).contains("one line still"));
    }

    #[test]
    fn raw_html_and_images_contribute_nothing() {
        let doc = parse(
            "Before\n\n<div>\nhtml block\n</div>\n\n![alt text](img.png)\n\nInline <b>html</b> is plain text.\n",
        );
        let joined = paragraphs_text(&doc);
        assert!(!joined.contains("<div>"), "raw HTML must be dropped");
        assert!(!joined.contains("html block"), "HTML blocks drop entirely");
        assert!(
            !joined.contains("alt text"),
            "image alt text must be dropped"
        );
        assert!(!joined.contains("img.png"));
        // Inline HTML tags strip away; the text between them stays prose.
        assert!(joined.contains("Inline html is plain text."));
    }

    #[test]
    fn fenced_code_blocks_preserve_language_and_stay_plain_text() {
        let doc = parse("Before\n\n```rust\nfn main() { **not bold** }\n```\n\nAfter.\n");
        assert_eq!(doc.blocks.len(), 3);
        assert_eq!(
            doc.blocks[1],
            Block::CodeBlock {
                lang: Some("rust".to_string()),
                text: "fn main() { **not bold** }\n".to_string()
            }
        );
    }

    #[test]
    fn unterminated_fence_renders_best_effort() {
        let doc = parse("```\nnever closed\nrest of the document\n");
        assert_eq!(doc.blocks.len(), 1);
        let Block::CodeBlock { lang, text } = &doc.blocks[0] else {
            panic!("expected code block");
        };
        assert_eq!(*lang, None);
        assert!(text.contains("rest of the document"));
    }

    #[test]
    fn tight_list_items_keep_their_text() {
        let doc = parse("- bullet one\n- bullet two\n");
        let Block::List { start, items } = &doc.blocks[0] else {
            panic!("expected a list");
        };
        assert_eq!(*start, None);
        assert_eq!(items.len(), 2);
        assert_eq!(
            items[0].blocks,
            vec![Block::Paragraph {
                runs: vec![Run::plain("bullet one")]
            }]
        );
        assert_eq!(
            items[1].blocks,
            vec![Block::Paragraph {
                runs: vec![Run::plain("bullet two")]
            }]
        );
    }

    #[test]
    fn tight_list_items_keep_styled_runs_and_links() {
        let doc = parse("- **bold** and `code`\n- [site](https://example.com)\n");
        let Block::List { items, .. } = &doc.blocks[0] else {
            panic!("expected a list");
        };
        let Block::Paragraph { runs } = &items[0].blocks[0] else {
            panic!("expected a paragraph in the first item");
        };
        assert!(
            runs.iter()
                .any(|r| matches!(r, Run::Span { text, style } if text == "bold" && style.bold))
        );
        assert!(
            runs.iter()
                .any(|r| matches!(r, Run::Span { text, style } if text == "code" && style.code))
        );
        let Block::Paragraph { runs } = &items[1].blocks[0] else {
            panic!("expected a paragraph in the second item");
        };
        assert!(
            runs.iter()
                .any(|r| matches!(r, Run::Span { style, .. } if style.link.is_some()))
        );
    }

    #[test]
    fn tight_nested_lists_keep_their_text() {
        let doc = parse("- outer\n  - inner a\n  - inner b\n");
        let Block::List { items, .. } = &doc.blocks[0] else {
            panic!("expected a list");
        };
        assert!(
            items[0]
                .blocks
                .iter()
                .any(|b| matches!(b, Block::Paragraph { runs } if text_of(runs) == "outer"))
        );
        let nested = items[0]
            .blocks
            .iter()
            .find_map(|b| matches!(b, Block::List { .. }).then_some(b))
            .expect("inner list must nest");
        let Block::List { items: inner, .. } = nested else {
            unreachable!()
        };
        assert_eq!(
            inner[0].blocks,
            vec![Block::Paragraph {
                runs: vec![Run::plain("inner a")]
            }]
        );
    }

    #[test]
    fn loose_list_items_keep_their_text() {
        let doc = parse("- one\n\n- two\n");
        let Block::List { items, .. } = &doc.blocks[0] else {
            panic!("expected a list");
        };
        assert_eq!(items.len(), 2);
        assert!(
            text_of(match &items[0].blocks[0] {
                Block::Paragraph { runs } => runs,
                _ => panic!(),
            })
            .contains("one")
        );
    }

    #[test]
    fn tight_list_item_text_survives_the_block_budget() {
        let text: String = (0..3_000)
            .map(|n| format!("p{N}\n\n- item{N}\n\n", N = n))
            .collect();
        let doc = parse(&text);
        assert!(doc.truncated);
        let retained = doc.blocks.iter().any(|b| {
            matches!(b, Block::List { items, .. } if matches!(
                items[0].blocks[0],
                Block::Paragraph { ref runs } if text_of(runs).starts_with("item")
            ))
        });
        assert!(retained, "retained list items must keep their text");
    }

    #[test]
    fn nested_lists_keep_order_markers_and_depth() {
        let doc =
            parse("1. first\n2. second\n   - inner a\n   - inner b\n     1. deep\n3. third\n");
        let Block::List { start, items } = &doc.blocks[0] else {
            panic!("expected a list");
        };
        assert_eq!(*start, Some(1));
        assert_eq!(items.len(), 3);
        let nested = items[1]
            .blocks
            .iter()
            .find_map(|b| matches!(b, Block::List { start: None, .. }).then_some(b));
        assert!(nested.is_some(), "inner bullet list must nest");
        let Block::List {
            items: inner_items, ..
        } = nested.unwrap()
        else {
            unreachable!()
        };
        assert_eq!(inner_items.len(), 2);
        assert!(
            inner_items[1]
                .blocks
                .iter()
                .any(|b| matches!(b, Block::List { start: Some(1), .. }))
        );
    }

    #[test]
    fn deeply_nested_lists_do_not_crash() {
        let mut text = String::new();
        for depth in 0..20 {
            text.push_str(&format!("{}- level {depth}\n", "  ".repeat(depth)));
        }
        let doc = parse(&text);
        assert!(matches!(doc.blocks[0], Block::List { .. }));
        assert!(!doc.truncated);
    }

    #[test]
    fn excessive_quote_depth_truncates_before_recursive_render() {
        let text = format!("{}deep\n\nAfter", "> ".repeat(512));
        let doc = parse(&text);
        assert!(doc.truncated);
        assert!(matches!(doc.blocks.last(), Some(Block::Paragraph { .. })));
    }

    #[test]
    fn blockquotes_nest_their_blocks() {
        let doc = parse("> quoted **bold** line\n> more\n\nAfter.\n");
        assert_eq!(doc.blocks.len(), 2);
        let Block::Quote { blocks } = &doc.blocks[0] else {
            panic!("expected a quote");
        };
        let Block::Paragraph { runs } = &blocks[0] else {
            panic!("expected a paragraph inside the quote");
        };
        assert!(
            runs.iter()
                .any(|r| matches!(r, Run::Span { text, style } if text == "bold" && style.bold))
        );
        assert!(text_of(runs).contains("more"));
    }

    #[test]
    fn pipe_tables_keep_inline_runs_and_alignment() {
        let doc =
            parse("| **Left** | `Right` |\n|:---|---:|\n| [site](https://example.com) | *val* |\n");
        let Block::Table {
            header,
            align,
            rows,
        } = &doc.blocks[0]
        else {
            panic!("expected a table");
        };
        assert_eq!(align, &vec![Align::Left, Align::Right]);
        assert!(
            header[0]
                .iter()
                .any(|r| matches!(r, Run::Span { text, style } if text == "Left" && style.bold))
        );
        assert!(
            header[1]
                .iter()
                .any(|r| matches!(r, Run::Span { text, style } if text == "Right" && style.code))
        );
        assert!(rows[0][0].iter().any(|r| matches!(
            r,
            Run::Span { text, style }
                if text == "site" && style.link.as_deref() == Some("https://example.com")
        )));
        assert!(
            rows[0][1]
                .iter()
                .any(|r| matches!(r, Run::Span { text, style } if text == "val" && style.italic))
        );
    }

    #[test]
    fn malformed_tables_render_best_effort() {
        let doc = parse("| a | b |\n| no | separator |\n\nAfter.\n");
        assert!(paragraphs_text(&doc).contains("After."));
    }

    #[test]
    fn links_keep_http_targets_and_reject_others() {
        let doc = parse(
            "[site](https://example.com) and [local](ftp://example.com) and [mail](mailto:a@b.c) and [relative](page.html)\n",
        );
        let Block::Paragraph { runs } = &doc.blocks[0] else {
            panic!("expected a paragraph");
        };
        let links: Vec<(&str, &str)> = runs
            .iter()
            .filter_map(|r| match r {
                Run::Span {
                    text,
                    style:
                        RunStyle {
                            link: Some(target), ..
                        },
                } => Some((text.as_str(), target.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(links, vec![("site", "https://example.com")]);
        assert!(text_of(runs).contains("local"));
        assert!(text_of(runs).contains("mail"));
        assert!(text_of(runs).contains("relative"));
    }

    #[test]
    fn empty_input_yields_an_empty_document() {
        let doc = parse("");
        assert!(doc.blocks.is_empty());
        assert!(!doc.truncated);
    }

    #[test]
    fn blank_only_input_yields_an_empty_document() {
        let doc = parse("   \n\n  \n");
        assert!(doc.blocks.is_empty());
    }

    #[test]
    fn no_trailing_newline_parses() {
        let doc = parse("# Head\n\nfinal paragraph");
        assert_eq!(doc.blocks.len(), 2);
        assert!(paragraphs_text(&doc).contains("final paragraph"));
    }

    #[test]
    fn crlf_line_endings_parse_like_lf() {
        let doc = parse("# Head\r\n\r\nPara one.\r\n\r\nPara two.\r\n");
        assert_eq!(doc.blocks.len(), 3);
        assert_eq!(
            doc.blocks[0],
            Block::Heading {
                level: 1,
                runs: vec![Run::plain("Head")]
            }
        );
        assert_eq!(
            text_of(match &doc.blocks[1] {
                Block::Paragraph { runs } => runs,
                _ => panic!(),
            }),
            "Para one."
        );
    }

    #[test]
    fn a_single_very_long_line_parses() {
        let long = format!("# Head\n\n{}\n", "word ".repeat(100_000));
        let doc = parse(&long);
        assert_eq!(doc.blocks.len(), 2);
    }

    #[test]
    fn the_block_budget_truncates_with_a_flag() {
        let small = "x\n\n".repeat(BLOCK_BUDGET);
        let doc = parse(&small);
        assert_eq!(doc.blocks.len(), BLOCK_BUDGET);
        assert!(!doc.truncated, "exactly at the budget is not truncated");

        let big = "x\n\n".repeat(BLOCK_BUDGET + 1);
        let doc = parse(&big);
        assert!(doc.truncated, "past the budget the flag must set");
        assert_eq!(doc.blocks.len(), BLOCK_BUDGET);
    }

    #[test]
    fn local_images_require_a_root_and_stay_inside_it() {
        let folder = tempfile::tempdir().unwrap();
        image::RgbaImage::new(2, 2)
            .save(folder.path().join("image.png"))
            .unwrap();
        let document = parse_local(
            "![test](image.png) ![external](https://example.com/file.png) ![parent](../image.png)",
            Some(folder.path()),
        );
        let Block::Paragraph { runs } = &document.blocks[0] else {
            panic!()
        };
        assert_eq!(
            runs.iter()
                .filter(|r| matches!(r, Run::LocalImage(_)))
                .count(),
            1
        );
    }
}
