//! Pure, GPUI-free Markdown model over pulldown-cmark: parse document text
//! into a bounded block list of headings, paragraphs, fenced code blocks,
//! nested lists, blockquotes, pipe tables and styled runs with links.
//! Parsing is entirely local; the UI crate consumes this Block model, never
//! the parser. Only explicitly rooted document previews admit local images.
//! Raw HTML is dropped. Only http(s) link targets survive parsing.

use pulldown_cmark::{Options, Parser};

/// Block budget: parsing stops at this many blocks, with `truncated`.
pub const BLOCK_BUDGET: usize = 5_000;

/// Inline content of one block, flattened to the topmost style. Nested
/// emphasis (e.g. bold wrapping italic) renders with the outer style.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Run {
    LocalImage(std::path::PathBuf),
    Text(String),
    Bold(String),
    Italic(String),
    Strikethrough(String),
    Code(String),
    /// A link whose http(s) target survived parsing; other targets render
    /// as their text only.
    Link {
        target: String,
        text: String,
    },
}

/// Column alignment carried from the pipe-table alignment row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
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
    /// Fenced or indented code, kept as plain text.
    CodeBlock {
        text: String,
    },
    /// A blockquote's set-off content.
    Quote {
        blocks: Vec<Block>,
    },
    /// Ordered when `start` is `Some(first number)`.
    List {
        start: Option<u64>,
        items: Vec<Vec<Block>>,
    },
    Table {
        header: Vec<String>,
        align: Vec<Align>,
        rows: Vec<Vec<String>>,
    },
}

/// The parsed document: bounded blocks plus a truncation flag.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Document {
    pub blocks: Vec<Block>,
    pub truncated: bool,
}

/// The inline style currently being collected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Style {
    Bold,
    Italic,
    Strikethrough,
}

/// Streaming recursive-descent parser over pulldown-cmark events. The
/// parser drives pulldown lazily — events are consumed as produced, never
/// materialized into an intermediate Vec.
struct State<'a> {
    events: pulldown_cmark::Parser<'a>,
    /// An event consumed early (by a sub-collector that stopped at a block
    /// boundary) and handed back to the enclosing loop.
    root: Option<std::path::PathBuf>,
    images_left: usize,
    pixels_left: u64,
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
    fn parse_blocks(&mut self, until: Option<pulldown_cmark::TagEnd>) -> Vec<Block> {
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
        let result = self.parse_inner(until);
        self.depth -= 1;
        result
    }

    fn parse_inner(&mut self, until: Option<pulldown_cmark::TagEnd>) -> Vec<Block> {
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
                Event::Start(Tag::CodeBlock(_)) => {
                    let text = self.raw_text(TagEnd::CodeBlock);
                    self.push(&mut blocks, Block::CodeBlock { text });
                }
                Event::Start(Tag::List(start)) => {
                    let items = self.list_items();
                    self.push(&mut blocks, Block::List { start, items });
                }
                Event::Start(Tag::BlockQuote(_)) => {
                    // BlockQuote carries a kind only under ENABLE_GFM, which stays off;
                    // construct the exact terminator the parser can emit here.
                    let inner = self.parse_blocks(Some(TagEnd::BlockQuote(None)));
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
                    tag @ (Tag::Strong | Tag::Emphasis | Tag::Strikethrough | Tag::Link { .. }),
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

    /// Consume raw text until the container closes (code blocks, HTML,
    /// table cells).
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

    /// One list's items: each item's inner blocks until End(ListItem), and
    /// the whole list until End(List).
    fn list_items(&mut self) -> Vec<Vec<Block>> {
        use pulldown_cmark::{Event, Tag, TagEnd};
        let mut items = Vec::new();
        while let Some(event) = self.next_event() {
            match event {
                Event::Start(Tag::Item) => {
                    let inner = self.parse_blocks(Some(TagEnd::Item));
                    items.push(inner);
                }
                Event::End(TagEnd::List(_)) => return items,
                Event::Start(_) | Event::End(_) => {}
                _ => {}
            }
        }
        items
    }

    /// A table: header cells, alignment and body rows, text-only cells.
    /// Malformed tables degrade to whatever cells arrived.
    fn table(&mut self, alignments: Vec<pulldown_cmark::Alignment>) -> Option<Block> {
        use pulldown_cmark::{Event, Tag, TagEnd};
        let align_of = |a: &pulldown_cmark::Alignment| match a {
            pulldown_cmark::Alignment::Center => Align::Center,
            pulldown_cmark::Alignment::Right => Align::Right,
            _ => Align::Left,
        };
        let align: Vec<Align> = alignments.iter().map(align_of).collect();
        let mut header = Vec::new();
        let mut rows: Vec<Vec<String>> = Vec::new();
        let mut in_head = false;
        let mut row: Vec<String> = Vec::new();
        while let Some(event) = self.next_event() {
            match event {
                Event::Start(Tag::TableHead) => in_head = true,
                Event::Start(Tag::TableRow) => row = Vec::new(),
                Event::Start(Tag::TableCell) => {
                    let text = self.raw_text(TagEnd::TableCell);
                    if in_head {
                        header.push(text);
                    } else {
                        row.push(text);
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

    /// Inline runs until `until` (an End event or None for EOF). Image
    /// syntax drops entirely; HTML strips to nothing; links keep only
    /// http(s) targets.
    /// Inline runs until `until` (an End event, or None to run to the next
    /// container boundary — used for tight list items, where the boundary
    /// Start/End event is stashed in `pending` for the enclosing loop).
    /// Image syntax drops entirely; HTML strips to nothing; links keep only
    /// http(s) targets.
    fn inline_runs(&mut self, until: Option<pulldown_cmark::TagEnd>) -> Vec<Run> {
        use pulldown_cmark::{Event, Tag, TagEnd};
        let mut runs = Vec::new();
        let mut styles: Vec<Style> = Vec::new();
        while let Some(event) = self.next_event() {
            match event {
                Event::End(tag) => {
                    if Some(&tag) == until.as_ref() {
                        return runs;
                    }
                    match tag {
                        TagEnd::Strong | TagEnd::Emphasis | TagEnd::Strikethrough => {
                            styles.pop();
                        }
                        _ if until.is_none() => {
                            self.pending = Some(Event::End(tag));
                            return runs;
                        }
                        _ => {}
                    }
                }
                Event::Start(tag) => match tag {
                    Tag::Strong => styles.push(Style::Bold),
                    Tag::Emphasis => styles.push(Style::Italic),
                    Tag::Strikethrough => styles.push(Style::Strikethrough),
                    Tag::Link { dest_url, .. } => {
                        // Collect the link's inner text; only http(s) keeps
                        // its target. Nested markup flattens to text.
                        let text = self.link_text();
                        let http =
                            dest_url.starts_with("http://") || dest_url.starts_with("https://");
                        if http {
                            runs.push(Run::Link {
                                target: dest_url.into_string(),
                                text,
                            });
                        } else if !text.is_empty() {
                            let style = styles.last().copied();
                            runs.push(match style {
                                Some(Style::Bold) => Run::Bold(text),
                                Some(Style::Italic) => Run::Italic(text),
                                Some(Style::Strikethrough) => Run::Strikethrough(text),
                                None => Run::Text(text),
                            });
                        }
                    }
                    Tag::Image { dest_url, .. } => {
                        if let Some(root) = &self.root
                            && self.images_left > 0
                        {
                            self.images_left -= 1;
                            if let Some(path) = local_image(root, &dest_url, &mut self.pixels_left)
                            {
                                runs.push(Run::LocalImage(path));
                            } else {
                                runs.push(Run::Text("[Image unavailable]".into()));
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
                            self.pending = Some(Event::Start(tag));
                            return runs;
                        }
                    }
                },
                Event::Text(t) => {
                    let style = styles.last().copied();
                    let run = match style {
                        Some(Style::Bold) => Run::Bold(t.into_string()),
                        Some(Style::Italic) => Run::Italic(t.into_string()),
                        Some(Style::Strikethrough) => Run::Strikethrough(t.into_string()),
                        None => Run::Text(t.into_string()),
                    };
                    runs.push(run);
                }
                Event::Code(t) => runs.push(Run::Code(t.into_string())),
                Event::SoftBreak | Event::HardBreak => runs.push(Run::Text(" ".to_string())),
                Event::Html(_) | Event::InlineHtml(_) => {}
                _ => {}
            }
        }
        runs
    }

    /// A link's inner text through nested markup, flattened.
    fn link_text(&mut self) -> String {
        use pulldown_cmark::Event;
        let mut text = String::new();
        let mut depth = 1usize;
        while let Some(event) = self.next_event() {
            match event {
                Event::Start(_) => depth += 1,
                Event::End(_) => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                Event::Text(t) => text.push_str(&t),
                Event::Code(t) => text.push_str(&t),
                Event::SoftBreak | Event::HardBreak => text.push(' '),
                _ => {}
            }
        }
        text
    }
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
    let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH;
    let mut state = State {
        root: folder.and_then(|p| p.canonicalize().ok()),
        images_left: 32,
        pixels_left: 24_000_000,
        events: Parser::new_ext(text, options),
        pending: None,
        depth: 0,
        budget: 0,
        truncated: false,
    };
    let blocks = state.parse_blocks(None);
    Document {
        blocks,
        truncated: state.truncated,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_of(runs: &[Run]) -> String {
        let strings: Vec<String> = runs
            .iter()
            .map(|r| match r {
                Run::LocalImage(_) => String::new(),
                Run::Text(s)
                | Run::Bold(s)
                | Run::Italic(s)
                | Run::Strikethrough(s)
                | Run::Code(s)
                | Run::Link { text: s, .. } => s.clone(),
            })
            .collect();
        strings.join("")
    }

    fn paragraphs_text(doc: &Document) -> String {
        let mut out = String::new();
        for block in &doc.blocks {
            match block {
                Block::Heading { runs, .. } | Block::Paragraph { runs } => {
                    out.push_str(&text_of(runs));
                    out.push('\n');
                }
                Block::CodeBlock { text } => out.push_str(text),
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
                runs: vec![Run::Text("Title".to_string())]
            }
        );
        assert_eq!(
            doc.blocks[1],
            Block::Paragraph {
                runs: vec![Run::Text("Body line.".to_string())]
            }
        );
        assert_eq!(
            doc.blocks[2],
            Block::Heading {
                level: 3,
                runs: vec![Run::Text("Deep heading".to_string())]
            }
        );
        assert!(!doc.truncated);
    }

    #[test]
    fn emphasis_code_and_strikethrough_become_runs() {
        let doc = parse("A **bold** and *italic* and ~~gone~~ and `code()`.\n");
        let Block::Paragraph { runs } = &doc.blocks[0] else {
            panic!("expected a paragraph");
        };
        assert_eq!(
            runs,
            &vec![
                Run::Text("A ".to_string()),
                Run::Bold("bold".to_string()),
                Run::Text(" and ".to_string()),
                Run::Italic("italic".to_string()),
                Run::Text(" and ".to_string()),
                Run::Strikethrough("gone".to_string()),
                Run::Text(" and ".to_string()),
                Run::Code("code()".to_string()),
                Run::Text(".".to_string()),
            ]
        );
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
    fn fenced_code_blocks_stay_plain_text() {
        let doc = parse("Before\n\n```rust\nfn main() { **not bold** }\n```\n\nAfter.\n");
        assert_eq!(doc.blocks.len(), 3);
        assert_eq!(
            doc.blocks[1],
            Block::CodeBlock {
                text: "fn main() { **not bold** }\n".to_string()
            }
        );
    }

    #[test]
    fn unterminated_fence_renders_best_effort() {
        let doc = parse("```\nnever closed\nrest of the document\n");
        assert_eq!(doc.blocks.len(), 1);
        assert!(matches!(doc.blocks[0], Block::CodeBlock { .. }));
        let text = match &doc.blocks[0] {
            Block::CodeBlock { text } => text.clone(),
            _ => String::new(),
        };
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
        // Tight items (no blank lines) arrive as bare inline events without
        // a Paragraph wrapper; their text must still render.
        assert_eq!(
            items[0],
            vec![Block::Paragraph {
                runs: vec![Run::Text("bullet one".to_string())]
            }]
        );
        assert_eq!(
            items[1],
            vec![Block::Paragraph {
                runs: vec![Run::Text("bullet two".to_string())]
            }]
        );
    }

    #[test]
    fn tight_list_items_keep_styled_runs_and_links() {
        let doc = parse("- **bold** and `code`\n- [site](https://example.com)\n");
        let Block::List { items, .. } = &doc.blocks[0] else {
            panic!("expected a list");
        };
        let Block::Paragraph { runs } = &items[0][0] else {
            panic!("expected a paragraph in the first item");
        };
        assert!(
            runs.iter()
                .any(|r| matches!(r, Run::Bold(s) if s == "bold"))
        );
        assert!(
            runs.iter()
                .any(|r| matches!(r, Run::Code(s) if s == "code"))
        );
        let Block::Paragraph { runs } = &items[1][0] else {
            panic!("expected a paragraph in the second item");
        };
        assert!(matches!(runs[0], Run::Link { target: _, text: _ }));
    }

    #[test]
    fn tight_nested_lists_keep_their_text() {
        let doc = parse("- outer\n  - inner a\n  - inner b\n");
        let Block::List { items, .. } = &doc.blocks[0] else {
            panic!("expected a list");
        };
        assert!(
            items[0]
                .iter()
                .any(|b| matches!(b, Block::Paragraph { runs } if text_of(runs) == "outer"))
        );
        let nested = items[0]
            .iter()
            .find_map(|b| matches!(b, Block::List { .. }).then_some(b))
            .expect("inner list must nest");
        let Block::List { items: inner, .. } = nested else {
            unreachable!()
        };
        assert_eq!(
            inner[0],
            vec![Block::Paragraph {
                runs: vec![Run::Text("inner a".to_string())]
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
            text_of(match &items[0][0] {
                Block::Paragraph { runs } => runs,
                _ => panic!(),
            })
            .contains("one")
        );
    }

    #[test]
    fn tight_list_item_text_survives_the_block_budget() {
        // Paragraph + one-item list per cycle: the budget cuts mid-document.
        let text: String = (0..3_000)
            .map(|n| format!("p{N}\n\n- item{N}\n\n", N = n))
            .collect();
        let doc = parse(&text);
        // The budget counts nested blocks too, so truncation lands before
        // the top-level count reaches it; the flag is the contract.
        assert!(doc.truncated);
        // A retained list item keeps its text; nothing half-renders.
        let retained = doc.blocks.iter().any(|b| {
            matches!(b, Block::List { items, .. } if matches!(
                items[0][0],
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
        // The second item carries a nested unordered list whose second item
        // nests an ordered list.
        let nested = items[1]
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
                .any(|r| matches!(r, Run::Bold(s) if s == "bold"))
        );
        assert!(text_of(runs).contains("more"));
    }

    #[test]
    fn pipe_tables_keep_header_rows_and_alignment() {
        let doc = parse("| Left | Right |\n|:---|---:|\n| 1 | 2 |\n| 3 | 4 |\n");
        let Block::Table {
            header,
            align,
            rows,
        } = &doc.blocks[0]
        else {
            panic!("expected a table");
        };
        assert_eq!(header, &["Left".to_string(), "Right".to_string()]);
        assert_eq!(align, &vec![Align::Left, Align::Right]);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0], &["1".to_string(), "2".to_string()]);
    }

    #[test]
    fn malformed_tables_render_best_effort() {
        // Missing separator row: CommonMark treats this as paragraphs, not
        // a crash; the rest of the document still shows.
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
        let links: Vec<&Run> = runs
            .iter()
            .filter(|r| matches!(r, Run::Link { .. }))
            .collect();
        assert_eq!(links.len(), 1, "only http(s) keeps a target");
        match links[0] {
            Run::Link { target, text } => {
                assert_eq!(target, "https://example.com");
                assert_eq!(text, "site");
            }
            _ => unreachable!(),
        }
        assert!(
            text_of(runs).contains("local"),
            "rejected links keep their text"
        );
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
                runs: vec![Run::Text("Head".to_string())]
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
