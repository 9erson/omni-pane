//! GPUI-free speech planning model (#464).
//!
//! Everything the local Text-to-Speech commands need to decide and source
//! lives here so gating, text selection and the voice/rate controls stay
//! testable without GPUI or the macOS speech engine: which tab kinds may
//! speak, what text is spoken (selection preferred over the full surface,
//! bounded), the spoken-text extraction from the rendered Markdown block
//! model, and the session-only rate clamping. The actual synthesis engine
//! and its native bridge live in `omni-pane::speech`; nothing here talks to
//! AppKit or AVFAudio, and no spoken text is ever logged or persisted.

use crate::viewer::ViewerKind;

/// The tab surfaces that may start speaking, judged from the same answers
/// `command_applies` already holds: an editor buffer (any language —
/// Markdown, JSON, HTML and source files are editor resources) or a
/// text-bearing rich viewer (Word/ODT/RTF documents, rendered Markdown,
/// PDF pages, EPUB chapters). Media viewers without readable text
/// (Image, Sheet, Audio, Video, Model3d, JSON tree, rendered HTML),
/// terminals, directories, browsers and legacy paged-file tabs are
/// honestly absent — the palette, menus and context menus hide the rows
/// rather than failing at dispatch.
pub fn speech_applies(is_editor: bool, viewer: Option<ViewerKind>) -> bool {
    is_editor
        || matches!(
            viewer,
            Some(ViewerKind::Doc | ViewerKind::Markdown | ViewerKind::Pdf | ViewerKind::Epub)
        )
}

/// Spoken-utterance bound. A text-bearing tab can hold far more than one
/// sitting; speech stops at this many Unicode scalars on the next
/// character boundary rather than pushing an absurd utterance at the
/// synthesizer. Editors already cap at the 16 MiB buffer limit, so the
/// bound only bites on large files.
pub const MAX_SPEECH_CHARS: usize = 200_000;

/// What the Start Speaking command reads: the active selection when it
/// carries text, otherwise the whole surface (editor buffer, document
/// text, active PDF page, current EPUB chapter). Empty input speaks
/// nothing (`None`); the result is clamped to [`MAX_SPEECH_CHARS`] on a
/// scalar boundary.
pub fn speech_text(selection: Option<&str>, full: &str) -> Option<String> {
    let chosen = match selection {
        Some(sel) if !sel.trim().is_empty() => sel,
        _ => full,
    };
    let chosen = chosen.trim();
    if chosen.is_empty() {
        return None;
    }
    if chosen.chars().count() <= MAX_SPEECH_CHARS {
        return Some(chosen.to_owned());
    }
    // Counting scalars keeps the cut on a character boundary by
    // construction — `chars` yields whole scalars only.
    Some(chosen.chars().take(MAX_SPEECH_CHARS).collect())
}

/// AVSpeechSynthesizer's default speaking rate
/// (`AVSpeechUtteranceDefaultSpeechRate`).
pub const DEFAULT_SPEECH_RATE: f32 = 0.5;
/// `AVSpeechUtteranceMinimumSpeechRate`.
pub const MIN_SPEECH_RATE: f32 = 0.0;
/// `AVSpeechUtteranceMaximumSpeechRate`.
pub const MAX_SPEECH_RATE: f32 = 1.0;
/// One rate-control step (the Speak Faster / Speak Slower commands).
pub const RATE_STEP: f32 = 0.1;

/// Session-only speaking rate, clamped to the AVSpeechUtterance bounds.
/// Non-finite input collapses to the default; nothing is persisted.
pub fn clamp_speech_rate(rate: f32) -> f32 {
    if !rate.is_finite() {
        return DEFAULT_SPEECH_RATE;
    }
    rate.clamp(MIN_SPEECH_RATE, MAX_SPEECH_RATE)
}

/// Step the rate by `step` (positive faster, negative slower), clamped.
pub fn step_speech_rate(rate: f32, step: f32) -> f32 {
    clamp_speech_rate(clamp_speech_rate(rate) + step)
}

/// The spoken text of a rendered Markdown document, walked from the
/// viewer's parsed block model — prose runs in reading order, list items
/// joined per row, table cells joined with spaces, code blocks kept
/// verbatim, images and rules skipped. This is the same text the Markdown
/// viewer already parsed; nothing re-reads the file.
pub fn markdown_speech_text(doc: &crate::markdown::Document) -> String {
    fn runs_text(runs: &[crate::markdown::Run]) -> String {
        let mut out = String::new();
        for run in runs {
            out.push_str(run.as_text());
        }
        out
    }
    fn blocks_text(blocks: &[crate::markdown::Block], out: &mut String) {
        use crate::markdown::Block;
        for block in blocks {
            match block {
                Block::Heading { runs, .. } => {
                    out.push_str(&runs_text(runs));
                    out.push('\n');
                }
                Block::Paragraph { runs } => {
                    out.push_str(&runs_text(runs));
                    out.push('\n');
                }
                Block::CodeBlock { text, .. } => {
                    out.push_str(text);
                    out.push('\n');
                }
                Block::Quote { blocks } => blocks_text(blocks, out),
                Block::List { items, .. } => {
                    for item in items {
                        blocks_text(&item.blocks, out);
                    }
                }
                Block::Table { header, rows, .. } => {
                    for cell in header {
                        out.push_str(&runs_text(cell));
                        out.push(' ');
                    }
                    out.push('\n');
                    for row in rows {
                        for cell in row {
                            out.push_str(&runs_text(cell));
                            out.push(' ');
                        }
                        out.push('\n');
                    }
                }
                Block::Rule => {}
            }
        }
    }
    let mut out = String::new();
    blocks_text(&doc.blocks, &mut out);
    out.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markdown::{Align, Block, ListItem, Run};

    #[test]
    fn speakable_kinds_gate_honestly_per_tab_kind() {
        // Editor buffers of any language.
        assert!(speech_applies(true, None));
        // Text-bearing viewers.
        for kind in [
            ViewerKind::Doc,
            ViewerKind::Markdown,
            ViewerKind::Pdf,
            ViewerKind::Epub,
        ] {
            assert!(
                speech_applies(false, Some(kind)),
                "{kind:?} is a speakable surface"
            );
        }
        // Everything else is honestly absent.
        for kind in [
            ViewerKind::Image,
            ViewerKind::Sheet,
            ViewerKind::Audio,
            ViewerKind::Video,
            ViewerKind::Model3d,
            ViewerKind::Json,
            ViewerKind::Html,
        ] {
            assert!(
                !speech_applies(false, Some(kind)),
                "{kind:?} is not speakable"
            );
        }
        // Nothing without a tab speaks.
        assert!(!speech_applies(false, None));
    }

    #[test]
    fn selection_is_preferred_over_the_full_surface() {
        assert_eq!(
            speech_text(Some("selected words"), "full document text").as_deref(),
            Some("selected words")
        );
    }

    #[test]
    fn an_empty_selection_falls_back_to_the_full_surface() {
        assert_eq!(
            speech_text(Some("   "), "full document text").as_deref(),
            Some("full document text")
        );
        assert_eq!(
            speech_text(None, "full document text").as_deref(),
            Some("full document text")
        );
    }

    #[test]
    fn empty_surfaces_speak_nothing() {
        assert_eq!(speech_text(None, ""), None);
        assert_eq!(speech_text(None, "   \n\t"), None);
        assert_eq!(speech_text(Some(""), ""), None);
    }

    #[test]
    fn the_utterance_is_clamped_on_a_scalar_boundary() {
        let full = "é".repeat(MAX_SPEECH_CHARS + 5);
        let spoken = speech_text(None, &full).expect("long text still speaks");
        assert_eq!(spoken.chars().count(), MAX_SPEECH_CHARS);
        // The cut never splits a scalar.
        assert!(spoken.ends_with('é'));
    }

    #[test]
    fn short_text_passes_through_unclamped() {
        let full = "a".repeat(MAX_SPEECH_CHARS);
        assert_eq!(speech_text(None, &full).as_deref(), Some(full.as_str()));
    }

    #[test]
    fn rate_controls_clamp_to_the_utterance_bounds() {
        assert_eq!(clamp_speech_rate(DEFAULT_SPEECH_RATE), 0.5);
        assert_eq!(clamp_speech_rate(4.0), MAX_SPEECH_RATE);
        assert_eq!(clamp_speech_rate(-1.0), MIN_SPEECH_RATE);
        assert_eq!(clamp_speech_rate(f32::NAN), DEFAULT_SPEECH_RATE);
        assert_eq!(step_speech_rate(0.5, RATE_STEP), 0.6);
        assert_eq!(step_speech_rate(0.5, -RATE_STEP), 0.4);
        assert_eq!(
            step_speech_rate(MAX_SPEECH_RATE, RATE_STEP),
            MAX_SPEECH_RATE
        );
        assert_eq!(
            step_speech_rate(MIN_SPEECH_RATE, -RATE_STEP),
            MIN_SPEECH_RATE
        );
    }

    fn paragraph(text: &str) -> Block {
        Block::Paragraph {
            runs: vec![Run::plain(text)],
        }
    }

    #[test]
    fn markdown_prose_is_spoken_in_reading_order() {
        let doc = crate::markdown::Document {
            blocks: vec![
                Block::Heading {
                    level: 2,
                    runs: vec![Run::plain("Title")],
                },
                paragraph("First paragraph."),
                Block::List {
                    start: None,
                    items: vec![
                        ListItem {
                            task: None,
                            blocks: vec![paragraph("item one")],
                        },
                        ListItem {
                            task: Some(true),
                            blocks: vec![paragraph("item two")],
                        },
                    ],
                },
                Block::Rule,
                Block::CodeBlock {
                    lang: None,
                    text: "kept verbatim".into(),
                },
            ],
            truncated: false,
        };
        assert_eq!(
            markdown_speech_text(&doc),
            "Title\nFirst paragraph.\nitem one\nitem two\nkept verbatim"
        );
    }

    #[test]
    fn markdown_tables_join_cells_and_quotes_nest() {
        let doc = crate::markdown::Document {
            blocks: vec![
                Block::Table {
                    header: vec![vec![Run::plain("A")], vec![Run::plain("B")]],
                    align: vec![Align::Left, Align::Left],
                    rows: vec![vec![vec![Run::plain("one")], vec![Run::plain("two")]]],
                },
                Block::Quote {
                    blocks: vec![paragraph("quoted")],
                },
            ],
            truncated: false,
        };
        assert_eq!(markdown_speech_text(&doc), "A B \none two \nquoted");
    }

    #[test]
    fn an_empty_markdown_document_speaks_nothing() {
        assert_eq!(
            markdown_speech_text(&crate::markdown::Document::default()),
            ""
        );
    }
}
