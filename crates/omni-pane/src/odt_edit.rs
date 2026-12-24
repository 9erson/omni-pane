//! In-place ODT text edits patch the shared document-text model paragraph
//! by paragraph and save through `omni_core::odt::save_odt`, which rewrites
//! only `content.xml` inside the original package. The honesty rules mirror
//! the DOCX styled patch: edits that cannot be mapped back without guessing
//! formatting are refused before anything is written.

use crate::file_watch::Revision;
use omni_core::document_text::{self, Block, Document as SharedDocument, Run};
use std::path::Path;

/// Refusal for edits the model patch cannot represent honestly.
const CANNOT_SAVE: &str = "Cannot save this ODT document.";

/// Maps the edited plain text back onto the baseline model. The entry
/// structure must be unchanged (paragraph boundaries and table rows are
/// not editable text), every changed paragraph-like entry must carry a
/// single run style, and table rows must be untouched. Everything else
/// is refused before a byte is written.
pub fn patch_model(baseline: &SharedDocument, draft: &str) -> Result<SharedDocument, String> {
    let draft = draft.replace("\r\n", "\n");
    let baseline_text = document_text::plain_text(baseline);
    let baseline_entries: Vec<&str> = baseline_text.split("\n\n").collect();
    let draft_entries: Vec<&str> = draft.split("\n\n").collect();
    if baseline_entries.len() != draft_entries.len() {
        return Err(format!(
            "{CANNOT_SAVE} edits must keep the document's paragraph boundaries. Undo added or removed paragraph breaks and retry."
        ));
    }
    let mut patched = baseline.clone();
    let mut entry_index = 0usize;
    for block in &mut patched.blocks {
        match block {
            Block::Table { rows } => {
                // Each row is one flattened text entry; it must be untouched.
                for _row in rows.iter() {
                    let baseline_entry = baseline_entries[entry_index];
                    let draft_entry = draft_entries[entry_index];
                    entry_index += 1;
                    if baseline_entry != draft_entry {
                        return Err(format!(
                            "{CANNOT_SAVE} table text cannot be edited in this version. Revert changes inside tables and retry."
                        ));
                    }
                }
            }
            block => {
                let runs = match block {
                    Block::Heading { runs, .. } => runs,
                    Block::Paragraph(paragraph) => &mut paragraph.runs,
                    Block::Table { .. } => unreachable!("handled above"),
                };
                let baseline_entry = baseline_entries[entry_index];
                let draft_entry = draft_entries[entry_index];
                entry_index += 1;
                if baseline_entry == draft_entry {
                    continue;
                }
                if draft_entry.contains('\n') {
                    return Err(format!(
                        "{CANNOT_SAVE} line breaks inside a paragraph cannot be saved. Remove them and retry."
                    ));
                }
                if draft_entry.contains('\t') {
                    return Err(format!(
                        "{CANNOT_SAVE} tabs cannot be saved. Remove them and retry."
                    ));
                }
                if !draft_entry
                    .chars()
                    .all(|ch| ch >= ' ' && !matches!(ch, '\u{fffe}' | '\u{ffff}'))
                {
                    return Err(format!(
                        "{CANNOT_SAVE} unsupported control characters cannot be saved. Remove them and retry."
                    ));
                }
                // Rebuilding a mixed-style paragraph would silently drop
                // formatting, so a single style is required for edits.
                let mut styles = runs.iter().map(|run| match run {
                    Run::Span { style, .. } => style.clone(),
                });
                let first = styles.next().unwrap_or_default();
                if styles.any(|style| style != first) {
                    return Err(format!(
                        "{CANNOT_SAVE} this paragraph has mixed formatting that cannot be preserved. Keep one style per paragraph or revert the edit."
                    ));
                }
                *runs = if draft_entry.is_empty() {
                    Vec::new()
                } else {
                    vec![Run::Span {
                        text: draft_entry.to_owned(),
                        style: first,
                    }]
                };
            }
        }
    }
    Ok(patched)
}

/// Saves the edited text back to the original `.odt` package atomically:
/// model patch, then `save_odt_guarded` — which stages a temp package,
/// verifies it by re-parsing, and renames only on success, so a refused or
/// failing save never damages the original. The loaded revision is checked
/// before the package is read and again right before the rename. Returns
/// the saved document plus its revision so the viewer can swap its reading view
/// onto the saved state.
pub fn save_odt_atomic(
    path: &Path,
    expected: Revision,
    baseline: &SharedDocument,
    text: &str,
) -> Result<(omni_core::odt::OdtDocument, Revision), String> {
    let patched = patch_model(baseline, text)?;
    let mut saved_revision = expected;
    let saved = omni_core::odt::save_odt_guarded(path, &patched, &mut |staged| {
        expected.check(path).map_err(anyhow::Error::msg)?;
        // The rename keeps the staged file's bytes and mtime.
        if let Some(staged) = staged {
            saved_revision = Revision::read(staged);
        }
        Ok(())
    })
    .map_err(|err| format!("{CANNOT_SAVE} {err}"))?;
    Ok((saved, saved_revision))
}

#[cfg(test)]
mod tests {
    use super::*;
    use omni_core::document_text::{Cell, ListKind, ListMark, Paragraph, RunStyle};
    use std::fs;
    use std::io::Write as _;
    use std::path::PathBuf;

    fn para(runs: Vec<Run>) -> Block {
        Block::Paragraph(Paragraph { runs, list: None })
    }

    fn bold(text: &str) -> Run {
        Run::Span {
            text: text.into(),
            style: RunStyle {
                bold: true,
                ..Default::default()
            },
        }
    }

    fn plain(text: &str) -> Run {
        Run::plain(text)
    }

    fn list_para(runs: Vec<Run>, kind: ListKind, depth: u8) -> Block {
        Block::Paragraph(Paragraph {
            runs,
            list: Some(ListMark { kind, depth }),
        })
    }

    fn cell(lines: &[&str]) -> Cell {
        Cell {
            paragraphs: lines
                .iter()
                .map(|line| Paragraph {
                    runs: vec![plain(line)],
                    list: None,
                })
                .collect(),
        }
    }

    fn assert_refusal(result: Result<SharedDocument, String>, needle: &str) {
        let message = result.err().unwrap_or_else(|| panic!("expected a refusal"));
        assert!(
            message.contains(needle),
            "refusal {message:?} does not mention {needle:?}"
        );
    }

    #[test]
    fn patch_keeps_unchanged_entries_and_single_style_paragraphs() {
        let baseline = SharedDocument {
            blocks: vec![
                Block::Heading {
                    level: 1,
                    runs: vec![plain("Report")],
                },
                para(vec![bold("hello world")]),
                para(vec![plain("tail")]),
            ],
        };
        let draft = "Report\n\nhello brave world\n\ntail";
        let patched = patch_model(&baseline, draft).unwrap();
        // Flattened text is exactly the draft.
        assert_eq!(document_text::plain_text(&patched), draft);
        // Unchanged entries keep their runs and structure untouched.
        assert_eq!(patched.blocks[0], baseline.blocks[0]);
        assert_eq!(patched.blocks[2], baseline.blocks[2]);
        // The edited paragraph keeps its single (bold) style.
        match &patched.blocks[1] {
            Block::Paragraph(p) => {
                assert_eq!(p.runs, &[bold("hello brave world")]);
            }
            _ => panic!("expected a paragraph"),
        }
    }

    #[test]
    fn patch_refuses_paragraph_structure_changes() {
        let baseline = SharedDocument {
            blocks: vec![para(vec![plain("only")])],
        };
        assert_refusal(
            patch_model(&baseline, "only\n\nadded"),
            "paragraph boundaries",
        );
        // Clearing one of two paragraphs drops an entry, so it is refused
        // too; clearing the only entry just empties that paragraph.
        let two = SharedDocument {
            blocks: vec![para(vec![plain("first")]), para(vec![plain("second")])],
        };
        assert_refusal(patch_model(&two, "first"), "paragraph boundaries");
    }

    #[test]
    fn patch_refuses_mixed_style_paragraph_edits() {
        let baseline = SharedDocument {
            blocks: vec![para(vec![plain("a "), bold("b")])],
        };
        assert_refusal(patch_model(&baseline, "a c"), "mixed formatting");
    }

    #[test]
    fn patch_preserves_list_marks_and_heading_levels_on_edits() {
        let baseline = SharedDocument {
            blocks: vec![
                Block::Heading {
                    level: 3,
                    runs: vec![plain("Head")],
                },
                list_para(vec![plain("item")], ListKind::Ordered, 1),
            ],
        };
        let patched = patch_model(&baseline, "Head\n\nrenamed item").unwrap();
        assert_eq!(
            patched.blocks[0],
            Block::Heading {
                level: 3,
                runs: vec![plain("Head")]
            }
        );
        match &patched.blocks[1] {
            Block::Paragraph(p) => {
                assert_eq!(
                    p.list,
                    Some(ListMark {
                        kind: ListKind::Ordered,
                        depth: 1
                    })
                );
                assert_eq!(p.runs, &[plain("renamed item")]);
            }
            _ => panic!("expected a paragraph"),
        }
    }

    #[test]
    fn patch_refuses_table_row_edits_but_passes_untouched_rows() {
        let baseline = SharedDocument {
            blocks: vec![
                para(vec![plain("before")]),
                Block::Table {
                    rows: vec![vec![cell(&["a", "b"]), cell(&["c"])]],
                },
                para(vec![plain("after")]),
            ],
        };
        // Row text entry is "a\nb\tc" (paragraph breaks inside cells are
        // single newlines; cells are tab-joined); untouched is fine.
        let draft = "before\n\na\nb\tc\n\nedited after";
        let patched = patch_model(&baseline, draft).unwrap();
        assert_eq!(document_text::plain_text(&patched), draft);
        assert_eq!(patched.blocks[1], baseline.blocks[1]);
        // Any change inside a row is refused.
        assert_refusal(
            patch_model(&baseline, "before\n\na\nb\tc edited\n\nafter"),
            "table",
        );
    }

    #[test]
    fn patch_refuses_line_breaks_tabs_and_control_characters() {
        let baseline = SharedDocument {
            blocks: vec![para(vec![plain("text")])],
        };
        assert_refusal(patch_model(&baseline, "line1\nline2"), "line breaks");
        assert_refusal(patch_model(&baseline, "a\tb"), "tabs");
        assert_refusal(patch_model(&baseline, "bad\u{7}char"), "control characters");
    }

    #[test]
    fn patch_allows_emptying_a_paragraph() {
        let baseline = SharedDocument {
            blocks: vec![para(vec![plain("gone")]), para(vec![plain("kept")])],
        };
        let patched = patch_model(&baseline, "\n\nkept").unwrap();
        assert_eq!(document_text::plain_text(&patched), "\n\nkept");
        match &patched.blocks[0] {
            Block::Paragraph(p) => assert!(p.runs.iter().all(|r| r.as_text().is_empty())),
            _ => panic!("expected a paragraph"),
        }
    }

    // -- Save ----------------------------------------------------------------

    /// Builds a minimal editable ODT package at `path`.
    fn build_odt(path: &Path, content_body: &str) {
        use zip::write::SimpleFileOptions;
        use zip::{CompressionMethod, ZipWriter};
        let content = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" xmlns:style="urn:oasis:names:tc:opendocument:xmlns:style:1.0" xmlns:fo="urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0" office:version="1.2"><office:body><office:text>{content_body}</office:text></office:body></office:document-content>"#
        );
        let file = fs::File::create(path).unwrap();
        let mut writer = ZipWriter::new(file);
        let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        writer.start_file("mimetype", stored).unwrap();
        writer
            .write_all(omni_core::odt::ODT_MIMETYPE.as_bytes())
            .unwrap();
        writer
            .start_file("content.xml", SimpleFileOptions::default())
            .unwrap();
        writer.write_all(content.as_bytes()).unwrap();
        writer.finish().unwrap();
    }

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("{label}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir.canonicalize().unwrap_or(dir)
    }

    #[test]
    fn save_round_trips_a_text_edit_and_refreshes_the_stamp() {
        let dir = temp_dir("omni-odt-save");
        let path = dir.join("round.odt");
        build_odt(&path, r#"<text:p>before</text:p>"#);
        let stamp = Revision::read(&path);
        let original = fs::read(&path).unwrap();
        let loaded = omni_core::odt::read_odt(&original)
            .map_err(|e| e.to_string())
            .unwrap();
        let draft = "after";
        let (saved, new_stamp) = save_odt_atomic(&path, stamp, &loaded.model, draft).unwrap();
        assert_eq!(document_text::plain_text(&saved.model), draft);
        assert!(saved.omissions.is_empty());
        assert!(new_stamp.stamp.changed_from(&stamp.stamp));
        // The saved file reads back with the new text.
        let reread = omni_core::odt::read_odt(&fs::read(&path).unwrap())
            .map_err(|e| e.to_string())
            .unwrap();
        assert_eq!(document_text::plain_text(&reread.model), draft);
    }

    #[test]
    fn save_refuses_on_conflict_without_touching_the_original() {
        let dir = temp_dir("omni-odt-conflict");
        let path = dir.join("conflict.odt");
        build_odt(&path, r#"<text:p>before</text:p>"#);
        let stale = Revision::read(&dir.join("missing.odt"));
        let original = fs::read(&path).unwrap();
        let loaded = omni_core::odt::read_odt(&original)
            .map_err(|e| e.to_string())
            .unwrap();
        let err = save_odt_atomic(&path, stale, &loaded.model, "after").unwrap_err();
        assert!(err.contains("changed"), "unexpected error: {err}");
        assert_eq!(fs::read(&path).unwrap(), original);
    }

    #[test]
    fn save_refuses_an_edit_that_lands_while_the_package_is_staged() {
        let dir = temp_dir("omni-odt-late-conflict");
        let path = dir.join("late.odt");
        build_odt(&path, r#"<text:p>before</text:p>"#);
        let model = omni_core::odt::read_odt(&fs::read(&path).unwrap())
            .unwrap()
            .model;
        let expected = Revision::read(&path);
        let err = omni_core::odt::save_odt_guarded(&path, &model, &mut |staged| {
            if staged.is_some() {
                fs::write(&path, b"someone else").unwrap();
            }
            expected.check(&path).map_err(anyhow::Error::msg)
        })
        .unwrap_err();
        assert!(err.to_string().contains("changed on disk"), "{err}");
        assert_eq!(fs::read(&path).unwrap(), b"someone else");
        assert_eq!(
            fs::read_dir(&dir).unwrap().count(),
            1,
            "no staged leftovers"
        );
    }

    #[test]
    fn save_refuses_documents_with_features_that_would_drop() {
        let dir = temp_dir("omni-odt-copyonly");
        let path = dir.join("frames.odt");
        build_odt(
            &path,
            r#"<text:p>keep</text:p><draw:frame xmlns:draw="urn:oasis:names:tc:opendocument:xmlns:drawing:1.0" svg:width="1cm" svg:height="1cm" xmlns:svg="urn:oasis:names:tc:opendocument:xmlns:svg-compatible:1.0"><draw:text-box><text:p>framed</text:p></draw:text-box></draw:frame>"#,
        );
        let stamp = Revision::read(&path);
        let original = fs::read(&path).unwrap();
        let loaded = omni_core::odt::read_odt(&original)
            .map_err(|e| e.to_string())
            .unwrap();
        let err = save_odt_atomic(&path, stamp, &loaded.model, "keep edited").unwrap_err();
        assert!(err.contains("drop"), "unexpected error: {err}");
        assert_eq!(fs::read(&path).unwrap(), original);
    }
}
