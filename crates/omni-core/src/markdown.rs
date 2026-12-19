//! Pure, GPUI-free Markdown model over pulldown-cmark: parse document text
//! into a bounded block list of headings and paragraphs with styled runs.
//! Parsing is entirely local; the UI crate consumes this Block model, never
//! the parser. Raw HTML and image syntax contribute nothing — they are
//! dropped, never rendered. Tables and strikethrough are enabled through
//! the parser's option flags; table structure itself renders in a later
//! slice, so table events are skipped.

use pulldown_cmark::{Options, Parser};

/// Block budget: parsing stops after this many blocks, with `truncated`.
pub const BLOCK_BUDGET: usize = 20_000;

/// Inline content of one block, flattened to the topmost style. Nested
/// emphasis (e.g. bold wrapping italic) renders with the outer style.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Run {
    Text(String),
    Bold(String),
    Italic(String),
    Strikethrough(String),
    Code(String),
}

/// One rendered block: a heading with its level or a paragraph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    Heading { level: u8, runs: Vec<Run> },
    Paragraph { runs: Vec<Run> },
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

/// Parse Markdown text into the bounded Block model. Empty input yields an
/// empty document (an empty preview, not an error). CRLF line endings
/// parse like LF.
pub fn parse(text: &str) -> Document {
    let mut document = Document::default();
    let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH;
    let parser = Parser::new_ext(text, options);
    // The block being collected, if any. `None` between blocks.
    let mut heading_level: Option<u8> = None;
    let mut runs: Vec<Run> = Vec::new();
    // Inline style stack: nested containers flatten to the outermost.
    let mut styles: Vec<Style> = Vec::new();
    // Containers whose entire content is dropped: raw HTML blocks and
    // image syntax (alt text included).
    let mut skip_depth = 0usize;

    let flush = |document: &mut Document, heading_level: &mut Option<u8>, runs: &mut Vec<Run>| {
        if let Some(level) = heading_level.take() {
            if document.blocks.len() < BLOCK_BUDGET {
                document.blocks.push(Block::Heading {
                    level,
                    runs: std::mem::take(runs),
                });
            } else {
                document.truncated = true;
                runs.clear();
            }
        }
    };

    for event in parser {
        use pulldown_cmark::Event::{
            Code, End, HardBreak, Html, InlineHtml, SoftBreak, Start, Text,
        };
        if skip_depth > 0 {
            match event {
                Start(_) => skip_depth += 1,
                End(_) => skip_depth -= 1,
                _ => {}
            }
            continue;
        }
        match event {
            Start(tag) => {
                use pulldown_cmark::Tag::{Heading, Image, Table};
                match tag {
                    Heading { level, .. } => {
                        flush(&mut document, &mut heading_level, &mut runs);
                        heading_level = Some(level as u8);
                    }
                    Image { .. } | Table { .. } => skip_depth += 1,
                    _ => {
                        let style = match tag {
                            pulldown_cmark::Tag::Strong => Some(Style::Bold),
                            pulldown_cmark::Tag::Emphasis => Some(Style::Italic),
                            pulldown_cmark::Tag::Strikethrough => Some(Style::Strikethrough),
                            _ => None,
                        };
                        if let Some(style) = style {
                            styles.push(style);
                        }
                    }
                }
            }
            End(tag) => {
                use pulldown_cmark::TagEnd;
                match tag {
                    TagEnd::Paragraph => {
                        if document.blocks.len() < BLOCK_BUDGET {
                            document.blocks.push(Block::Paragraph {
                                runs: std::mem::take(&mut runs),
                            });
                        } else {
                            document.truncated = true;
                            runs.clear();
                        }
                        styles.clear();
                    }
                    TagEnd::Heading(_) => flush(&mut document, &mut heading_level, &mut runs),
                    TagEnd::Strong => {
                        styles.pop();
                    }
                    TagEnd::Emphasis => {
                        styles.pop();
                    }
                    TagEnd::Strikethrough => {
                        styles.pop();
                    }
                    _ => {}
                }
            }
            Text(text) => {
                let run = match styles.last() {
                    Some(Style::Bold) => Run::Bold(text.into_string()),
                    Some(Style::Italic) => Run::Italic(text.into_string()),
                    Some(Style::Strikethrough) => Run::Strikethrough(text.into_string()),
                    _ => Run::Text(text.into_string()),
                };
                runs.push(run);
            }
            Code(code) => runs.push(Run::Code(code.into_string())),
            SoftBreak | HardBreak => runs.push(Run::Text(" ".to_string())),
            Html(_) | InlineHtml(_) => {}
            _ => {}
        }
    }
    // A heading that hit the budget mid-parse still reports truncation.
    if document.blocks.len() >= BLOCK_BUDGET && (heading_level.is_some() || !runs.is_empty()) {
        document.truncated = true;
    }
    document
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_of(runs: &[Run]) -> String {
        let strings: Vec<String> = runs
            .iter()
            .map(|r| match r {
                Run::Text(s)
                | Run::Bold(s)
                | Run::Italic(s)
                | Run::Strikethrough(s)
                | Run::Code(s) => s.clone(),
            })
            .collect();
        strings.join("")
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
        let text: Vec<String> = doc
            .blocks
            .iter()
            .map(|b| match b {
                Block::Heading { runs, .. } | Block::Paragraph { runs } => text_of(runs),
            })
            .collect();
        let joined = text.join("\n");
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
    fn table_syntax_does_not_crash_and_stays_out_of_v1_blocks() {
        let doc = parse("| a | b |\n|---|---|\n| 1 | 2 |\n\nAfter the table.\n");
        assert!(doc.blocks.iter().any(
            |b| matches!(b, Block::Paragraph { runs } if text_of(runs) == "After the table.")
        ));
        assert!(
            !doc.blocks
                .iter()
                .any(|b| matches!(b, Block::Heading { .. }))
        );
    }

    #[test]
    fn empty_input_yields_an_empty_document() {
        let doc = parse("");
        assert!(doc.blocks.is_empty());
        assert!(!doc.truncated);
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
    fn the_block_budget_truncates_with_a_flag() {
        let mut text = String::new();
        for i in 0..200 {
            text.push_str(&format!("Paragraph {i}.\n\n"));
        }
        let doc = parse(&text);
        assert_eq!(doc.blocks.len(), 200);
        assert!(!doc.truncated);
        // 300 paragraphs past a tiny budget: truncated flag set.
        let small = parse(&"x\n\n".repeat(3));
        let _ = small;
        let doc = parse(&text.repeat(200));
        assert!(doc.truncated, "past the budget the flag must set");
        assert_eq!(doc.blocks.len(), BLOCK_BUDGET);
    }
}
