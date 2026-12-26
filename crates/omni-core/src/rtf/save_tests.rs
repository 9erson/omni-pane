use super::*;
use crate::document_text::*;

#[test]
fn starred_images_objects_and_truncated_input_refuse_a_rewrite() {
    let doc = read_rtf(br"{\rtf1 ok{\*\shppict{\pict abc}}{\object{\objdata def}}}").unwrap();
    assert_eq!(plain_text(&doc.model), "ok");
    assert_eq!(doc.omissions, ["images", "embedded objects"]);
    assert_eq!(
        save_verdict(&doc),
        SaveVerdict::CopyOnly {
            reason: "Saving would drop images; Saving would drop embedded objects.".into()
        }
    );
    let cut = read_rtf(br"{\rtf1 incomplete").unwrap();
    assert_eq!(
        save_verdict(&cut),
        SaveVerdict::CopyOnly {
            reason: "Saving would drop unread content.".into()
        }
    );
    assert_eq!(
        save_verdict(&read_rtf(br"{\rtf1 ok}").unwrap()),
        SaveVerdict::Editable
    );
}

#[test]
fn rewrite_keeps_styled_unicode_links_headings_lists_and_table_cells() {
    let original = read_rtf(
        br#"{\rtf1\ansi{\colortbl;\red1\green2\blue3;}{\stylesheet{\s9 Title;}}
\pard\s9 A\par\pard\qc{\ul\strike\fs27\cf1 \{caf\'e9\\\}\tab\line\u-10179?\u-8704?}
{\field{\*\fldinst HYPERLINK "https://example.org/a"}{\fldrslt site}}\par
\pard\ls1\ilvl2{\listtext 3.\tab}item\par\pard\par
\trowd\intbl a\cell b\par c\cell\row\pard end}"#,
    )
    .unwrap();
    let mut draft = original.model;
    toggle_italic(&mut draft, 0..1);
    let encoded = write_rtf(&draft).unwrap();
    let saved = read_rtf(encoded.as_bytes()).unwrap();
    assert_eq!(saved.model, draft);
    assert_eq!(save_verdict(&saved), SaveVerdict::Editable);
}

#[test]
fn guarded_save_leaves_clean_bytes_and_publishes_verified_edits_only() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("draft.rtf");
    let bytes = br"{\rtf1\ansi Test\par\pard\ls1\ilvl1{\listtext 1.}item}";
    std::fs::write(&path, bytes).unwrap();
    let original = read_rtf(bytes).unwrap();
    let mut draft = original.model.clone();
    *draft.blocks[0].runs_mut().unwrap() = vec![Run::plain("Te"), Run::plain("st")];
    assert!(!is_dirty(&original, &draft));
    save_rtf_guarded(&path, &draft, &mut |_| Ok(())).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    toggle_bold(&mut draft, 0..4);
    toggle_italic(&mut draft, 1..3);
    set_heading(&mut draft, 0..4, Some(2));
    set_list(&mut draft, 6..10, Some(ListKind::Bullet));
    assert!(is_dirty(&original, &draft));
    let mut checks = Vec::new();
    let result = save_rtf_guarded(&path, &draft, &mut |stage| {
        checks.push(stage.is_some());
        if let Some(stage) = stage {
            assert_eq!(read_rtf(&std::fs::read(stage)?)?.model, draft);
            anyhow::bail!("external change");
        }
        Ok(())
    });
    assert_eq!(result.unwrap_err().to_string(), "external change");
    assert_eq!(checks, [false, true]);
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert_eq!(dir.path().read_dir().unwrap().count(), 1);
    let saved = save_rtf_guarded(&path, &draft, &mut |_| Ok(())).unwrap();
    assert_eq!(saved.model, draft);
    assert_eq!(read_rtf(&std::fs::read(&path).unwrap()).unwrap(), saved);
}

#[test]
fn lists_use_level_definitions_without_fallback_and_accept_legacy_bullets() {
    let doc = read_rtf(
        br"{\rtf1{\*\listtable{\list{\listlevel\levelnfc23}{\listlevel\levelnfc0}\listid42}}
{\*\listoverridetable{\listoverride\listid42\ls5}}
\pard\ls5\ilvl1 one\par\pard{\pntext\bullet\tab}two}",
    )
    .unwrap();
    let marks: Vec<_> = doc
        .model
        .blocks
        .iter()
        .map(|block| match block {
            Block::Paragraph(p) => p.list.unwrap(),
            _ => panic!("expected a paragraph"),
        })
        .collect();
    assert_eq!(
        marks,
        [
            ListMark {
                kind: ListKind::Ordered,
                depth: 1
            },
            ListMark {
                kind: ListKind::Bullet,
                depth: 0
            },
        ]
    );
    assert_eq!(plain_text(&doc.model), "one\n\ntwo");
}

#[test]
fn unsupported_fields_revisions_and_formatting_are_copy_only() {
    let doc =
        read_rtf(br"{\rtf1{\field{\*\fldinst DATE}{\fldrslt Today}} {\revised text} {\super 2}}")
            .unwrap();
    assert_eq!(plain_text(&doc.model), "Today text 2");
    assert_eq!(
        doc.omissions,
        [
            "unsupported fields",
            "tracked changes",
            "superscript or subscript"
        ]
    );
    assert!(matches!(save_verdict(&doc), SaveVerdict::CopyOnly { .. }));
}

#[test]
fn rejected_source_or_unverifiable_draft_never_replaces_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("source.rtf");
    let original = br"{\rtf1 a{\object data}}";
    std::fs::write(&path, original).unwrap();
    let mut draft = read_rtf(br"{\rtf1 plain}").unwrap().model;
    assert_eq!(
        save_rtf_guarded(&path, &draft, &mut |_| Ok(()))
            .unwrap_err()
            .to_string(),
        "Saving would drop embedded objects."
    );
    assert_eq!(std::fs::read(&path).unwrap(), original);
    let plain = br"{\rtf1 plain}";
    std::fs::write(&path, plain).unwrap();
    // No RTF paragraph can have two simultaneous alignments.
    let runs = draft.blocks[0].runs_mut().unwrap();
    for (text, align) in [("a", Align::Right), ("b", Align::Center)] {
        runs.push(Run {
            text: text.into(),
            style: RunStyle {
                align: Some(align),
                ..Default::default()
            },
        });
    }
    assert!(
        save_rtf_guarded(&path, &draft, &mut |_| Ok(()))
            .unwrap_err()
            .to_string()
            .contains("verification failed")
    );
    assert_eq!(std::fs::read(&path).unwrap(), plain);
    assert_eq!(dir.path().read_dir().unwrap().count(), 1);
}

#[test]
fn unparsed_tail_and_out_of_range_sizes_cannot_be_silently_discarded() {
    for (bytes, omission) in [
        (
            br"{\rtf1 first}{\rtf1 second}".as_slice(),
            "content after the document",
        ),
        (br"{\rtf1\fs2147483647 oversized}", "invalid font sizes"),
    ] {
        let doc = read_rtf(bytes).unwrap();
        assert_eq!(doc.omissions, [omission]);
        assert!(matches!(save_verdict(&doc), SaveVerdict::CopyOnly { .. }));
    }
    assert_eq!(
        save_verdict(&read_rtf(b"{\\rtf1 ok}\r\n").unwrap()),
        SaveVerdict::Editable
    );
}
