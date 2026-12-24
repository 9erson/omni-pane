//! In-place Word saves patch the original markup (see `docx_patch`) and
//! only run when every element of the body is known to survive. Extraction
//! is a separate, create-only operation and never changes the save baseline.

use crate::docx_patch;
use crate::file_watch::Revision;
use anyhow::{Context, Result, ensure};
use omni_core::document_text::{Document, SaveVerdict, preserves, storable_text};
use omni_core::xml_tree::{XmlTree, escape};
use quick_xml::{Reader, events::Event};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

use docx_patch::DOCUMENT as DOCUMENT_XML_ENTRY;

const COPY_ONLY: &str = "This Word document cannot be saved in place.";
/// The way out every Word refusal ends with.
pub const COPY_GUIDANCE: &str = "Use Save Simplified Copy or Extract Text.";

/// Build a valid `word/document.xml` body from plain paragraph strings.
pub fn build_document_xml(text: &str) -> String {
    let mut xml = String::from(r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#);
    xml.push_str(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
    );
    let normalized = text.replace("\r\n", "\n");
    let blocks: Vec<&str> = if normalized.is_empty() {
        vec![""]
    } else {
        normalized.split("\n\n").collect()
    };
    for block in blocks {
        xml.push_str("<w:p><w:r>");
        let mut lines = block.split('\n').peekable();
        while let Some(line) = lines.next() {
            xml.push_str("<w:t xml:space=\"preserve\">");
            xml.push_str(&escape(line).replace('\t', "</w:t><w:tab/><w:t xml:space=\"preserve\">"));
            xml.push_str("</w:t>");
            if lines.peek().is_some() {
                xml.push_str("<w:br/>");
            }
        }
        xml.push_str("</w:r></w:p>");
    }
    xml.push_str("<w:sectPr/></w:body></w:document>");
    xml
}

/// Unique temp path beside `path` for an atomic save: pid plus an invocation
/// counter, mirroring `omni_core::store::save_text`, so overlapping saves
/// never share (and truncate) one deterministic temp file.
fn unique_temp_path(path: &Path, label: &str) -> PathBuf {
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    path.with_extension(format!(
        "{label}-{}-{}.omni-tmp",
        std::process::id(),
        SERIAL.fetch_add(1, Ordering::Relaxed)
    ))
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum EditMode {
    Plain,
    Styled,
    CopyOnly,
}

fn valid_text(text: &str) -> Result<()> {
    ensure!(
        storable_text(text),
        "Remove unsupported XML control characters before saving"
    );
    Ok(())
}

/// Classifies a document body: how it saves in place, or a refusal naming
/// what a save would drop.
pub fn edit_mode(xml: &[u8], baseline: &str) -> (EditMode, Option<String>) {
    if build_document_xml(baseline).as_bytes() == xml {
        return (EditMode::Plain, None);
    }
    let omissions = std::str::from_utf8(xml)
        .ok()
        .and_then(|xml| XmlTree::parse(xml).ok())
        .map_or_else(
            || vec!["unusual document encoding".to_owned()],
            |tree| docx_patch::body_omissions(&tree),
        );
    match SaveVerdict::from_omissions(&omissions) {
        SaveVerdict::Editable => (EditMode::Styled, None),
        SaveVerdict::CopyOnly { reason } => (EditMode::CopyOnly, Some(reason)),
    }
}

/// The body and companion parts a save patches, as authored.
pub fn raw_parts<R: Read + std::io::Seek>(
    archive: &mut ZipArchive<R>,
) -> std::collections::BTreeMap<String, String> {
    std::iter::once(DOCUMENT_XML_ENTRY)
        .chain(docx_patch::COMPANIONS)
        .filter_map(|name| {
            let part = String::from_utf8(crate::docx::read_part(archive, name)?).ok()?;
            Some((name.to_owned(), part))
        })
        .collect()
}

/// Create a private sibling and remove only the file we created, even
/// on validation failure or a collision with another export.
fn staged<T>(path: &Path, write: impl FnOnce(File, &Path) -> Result<T>) -> Result<T> {
    use std::os::unix::fs::OpenOptionsExt;
    let temp = unique_temp_path(path, "docx");
    let file = File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)?;
    let outcome = write(file, &temp);
    let _ = fs::remove_file(temp);
    outcome
}

/// Replaces the document at `path` with `draft`, given the `basis` its edits
/// started from. Earlier saves may have changed the file since: the body and
/// companion parts always derive from the basis, everything else from the
/// file. The staged package is re-read and must hold the whole draft
/// before it takes the original's place.
pub fn save_docx_atomic(
    path: &Path,
    expected: Revision,
    basis: &crate::docx::DocxDocument,
    draft: &Document,
) -> Result<(crate::docx::DocxDocument, Revision)> {
    ensure!(
        expected.stamp.exists
            && path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("docx")),
        COPY_ONLY
    );
    ensure!(fs::symlink_metadata(path)?.is_file(), COPY_ONLY);
    valid_text(&omni_core::document_text::plain_text(draft))?;
    let guard = || expected.check(path).map_err(anyhow::Error::msg);
    guard()?;
    let file = File::open(path)?;
    let permissions = file.metadata()?.permissions();
    ensure!(!permissions.readonly(), "This Word document is read-only");
    let mut src = ZipArchive::new(file)?;
    ensure!(
        basis.mode != EditMode::CopyOnly && !protected_package(&mut src),
        COPY_ONLY
    );
    let mut parts = docx_patch::patch_document(
        &basis.raw,
        basis.heading_styles.clone(),
        &basis.model,
        draft,
    )?;
    staged(path, |file, temp| {
        let mut writer = ZipWriter::new(file);
        writer.set_raw_comment(src.comment().into());
        for i in 0..src.len() {
            let entry = src.by_index(i)?;
            if let Some(part) = parts.remove(entry.name()) {
                writer.start_file(entry.name(), SimpleFileOptions::default())?;
                writer.write_all(part.as_bytes())?;
            } else if docx_patch::COMPANIONS.contains(&entry.name()) {
                // An earlier save added this part and the draft no longer
                // needs it.
            } else {
                writer.raw_copy_file(entry)?;
            }
        }
        for (name, part) in parts {
            writer.start_file(name, SimpleFileOptions::default())?;
            writer.write_all(part.as_bytes())?;
        }
        let file = writer.finish()?;
        file.set_permissions(permissions)?;
        file.sync_all()?;
        let (doc, revision) = crate::docx::load_docx(temp).map_err(anyhow::Error::msg)?;
        ensure!(
            doc.mode != EditMode::CopyOnly && preserves(draft, &doc.model),
            "Word verification failed"
        );
        guard()?;
        fs::rename(temp, path)?;
        Ok((doc, revision))
    })
}

/// Bypass neither document protection nor Word's change-tracking setting.
/// Unreadable settings and packages containing signatures or macros stay
/// available for extraction only.
pub fn protected_package<R: Read + std::io::Seek>(archive: &mut ZipArchive<R>) -> bool {
    let mut settings = false;
    for name in archive.file_names() {
        let lower = name.to_ascii_lowercase();
        if lower.starts_with("_xmlsignatures/") || lower.ends_with("vbaproject.bin") {
            return true;
        }
        settings |= lower == "word/settings.xml";
    }
    if !settings {
        return false;
    }
    let Some(xml) = crate::docx::read_part(archive, "word/settings.xml") else {
        return true;
    };
    let mut reader = Reader::from_reader(xml.as_slice());
    loop {
        match reader.read_event() {
            Ok(Event::Start(tag) | Event::Empty(tag))
                if matches!(
                    tag.local_name().as_ref(),
                    b"documentProtection" | b"writeProtection" | b"trackRevisions"
                ) =>
            {
                return true;
            }
            Ok(Event::Eof) => return false,
            Err(_) => return true,
            _ => {}
        }
    }
}

pub fn export_new(
    path: &Path,
    extension: &str,
    write: impl FnOnce(&mut File) -> Result<()>,
) -> Result<()> {
    ensure!(
        path.extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case(extension)),
        "Choose a .{extension} filename"
    );
    staged(path, |mut file, temp| {
        write(&mut file)?;
        file.sync_all()?;
        fs::hard_link(temp, path).context("Choose a new filename in a writable folder")?;
        Ok(())
    })
}

pub fn simplified_copy(file: &mut File, text: &str) -> Result<()> {
    valid_text(text)?;
    let mut writer = ZipWriter::new(file);
    for (name, data) in [
        (
            "[Content_Types].xml",
            r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#,
        ),
        (
            "_rels/.rels",
            r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#,
        ),
        (DOCUMENT_XML_ENTRY, build_document_xml(text).as_str()),
    ] {
        writer.start_file(name, SimpleFileOptions::default())?;
        writer.write_all(data.as_bytes())?;
    }
    writer.finish()?;
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::docx::{DocxDocument, load_docx};
    use omni_core::document_text::{
        ListKind, cycle_heading, plain_text, replace_range, set_list, toggle_bold, toggle_italic,
        toggle_strikethrough, toggle_underline,
    };

    pub(crate) fn temp_docx(label: &str) -> PathBuf {
        unique_temp_path(
            &std::env::temp_dir().join(format!("omni-{label}.docx")),
            "test",
        )
        .with_extension("docx")
    }

    /// A package whose body is `paragraphs`, with optional extra parts.
    pub(crate) fn write_body(path: &Path, paragraphs: &str, extra: &[(&str, &str)]) -> String {
        let xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="{}"><w:body>{paragraphs}<w:sectPr w:rsidR="1"><w:pgSz w:w="11906"/><w:headerReference/></w:sectPr></w:body></w:document>"#,
            docx_patch::NS_W
        );
        let mut file = File::create(path).unwrap();
        simplified_copy(&mut file, "").unwrap();
        let mut src = ZipArchive::new(File::open(path).unwrap()).unwrap();
        let mut parts: Vec<(String, Vec<u8>)> = ["[Content_Types].xml", "_rels/.rels"]
            .iter()
            .map(|name| {
                (
                    (*name).to_owned(),
                    crate::docx::read_part(&mut src, name).unwrap(),
                )
            })
            .collect();
        parts.push((DOCUMENT_XML_ENTRY.into(), xml.clone().into_bytes()));
        for (name, part) in extra {
            parts.push(((*name).to_owned(), part.as_bytes().to_vec()));
        }
        let mut writer = ZipWriter::new(File::create(path).unwrap());
        for (name, part) in parts {
            writer
                .start_file(name, SimpleFileOptions::default())
                .unwrap();
            writer.write_all(&part).unwrap();
        }
        writer.finish().unwrap();
        xml
    }

    pub(crate) fn part_text(path: &Path, name: &str) -> String {
        let mut zip = ZipArchive::new(File::open(path).unwrap()).unwrap();
        String::from_utf8(crate::docx::read_part(&mut zip, name).unwrap()).unwrap()
    }

    /// Saves the document's own model with its text replaced throughout.
    fn save_text(
        path: &Path,
        revision: Revision,
        doc: &DocxDocument,
        from: &str,
        to: &str,
    ) -> Result<(DocxDocument, Revision)> {
        let mut draft = doc.model.clone();
        let at = plain_text(&draft).find(from).unwrap();
        replace_range(&mut draft, at..at + from.len(), to).map_err(anyhow::Error::msg)?;
        save_docx_atomic(path, revision, doc, &draft)
    }

    #[test]
    fn plain_copy_round_trips_and_refuses_to_overwrite() {
        let path = temp_docx("plain");
        let original = "Hello\t& <world>\nLine 2\n\nSecond \"paragraph\"";
        export_new(&path, "docx", |file| simplified_copy(file, original)).unwrap();
        let (doc, revision) = load_docx(&path).unwrap();
        assert_eq!(doc.text, original);
        assert_eq!(doc.mode, EditMode::Plain);
        let bytes = fs::read(&path).unwrap();
        assert!(export_new(&path, "docx", |file| simplified_copy(file, "replace")).is_err());
        assert!(export_new(&path, "txt", |_| Ok(())).is_err());
        assert!(save_text(&path, revision, &doc, "Second", "bad\0").is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
        let (saved, _) = save_text(&path, revision, &doc, "Second", "2nd\ttab\nline").unwrap();
        assert_eq!(saved.text, original.replace("Second", "2nd\ttab\nline"));
        let mut zip = ZipArchive::new(File::open(&path).unwrap()).unwrap();
        assert!(zip.by_name("_rels/.rels").is_ok());
        assert!(zip.by_name("[Content_Types].xml").is_ok());
        let newer = fs::read(&path).unwrap();
        assert!(save_text(&path, revision, &doc, "Second", "stale").is_err());
        assert_eq!(fs::read(&path).unwrap(), newer);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn styled_saves_change_only_the_edited_run() {
        let path = temp_docx("styled");
        let before = write_body(
            &path,
            r#"<w:p w:rsidR="7"><w:pPr><w:pStyle w:val="Heading1"/><w:spacing w:after="3"/></w:pPr><w:r w:rsidRPr="9"><w:rPr><w:rFonts w:ascii="Garamond"/><w:b/><w:lang w:val="en-GB"/></w:rPr><w:t>Chapter</w:t></w:r><w:r><w:t xml:space="preserve"> one</w:t></w:r></w:p><w:p/>"#,
            &[],
        );
        let (doc, revision) = load_docx(&path).unwrap();
        assert_eq!(doc.mode, EditMode::Styled);
        let (saved, _) = save_text(&path, revision, &doc, "Chapter", "A & B").unwrap();
        assert_eq!(saved.text, "A & B one\n\n");
        assert_eq!(
            part_text(&path, DOCUMENT_XML_ENTRY),
            before.replace(
                r#"<w:r w:rsidRPr="9"><w:rPr><w:rFonts w:ascii="Garamond"/><w:b/><w:lang w:val="en-GB"/></w:rPr><w:t>Chapter</w:t></w:r>"#,
                r#"<w:r><w:rPr><w:rFonts w:ascii="Garamond"/><w:b/><w:lang w:val="en-GB"/></w:rPr><w:t xml:space="preserve">A &amp; B</w:t></w:r>"#
            )
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn size_color_and_alignment_survive_edits() {
        let path = temp_docx("fidelity");
        write_body(
            &path,
            r#"<w:p><w:pPr><w:jc w:val="center"/></w:pPr><w:r><w:rPr><w:color w:val="C00000"/><w:sz w:val="36"/><w:szCs w:val="20"/></w:rPr><w:t>big red</w:t></w:r></w:p>"#,
            &[],
        );
        let (doc, revision) = load_docx(&path).unwrap();
        let mut draft = doc.model.clone();
        toggle_bold(&mut draft, 0..3);
        let (saved, _) = save_docx_atomic(&path, revision, &doc, &draft).unwrap();
        for run in saved.model.blocks[0].runs().unwrap() {
            let style = run.style();
            assert_eq!(style.size, Some(1800));
            assert_eq!(style.color, Some([0xc0, 0, 0]));
            assert_eq!(style.align, Some(omni_core::document_text::Align::Center));
        }
        let body = part_text(&path, DOCUMENT_XML_ENTRY);
        assert_eq!(
            body.matches(r#"<w:sz w:val="36"/><w:szCs w:val="20"/>"#)
                .count(),
            2
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn structural_edits_insert_and_remove_paragraphs_in_place() {
        use omni_core::document_text::{add_paragraph, remove_paragraphs};
        let path = temp_docx("structure");
        let before = write_body(
            &path,
            r#"<w:p w14:paraId="1" xmlns:w14="u"><w:pPr><w:pStyle w:val="Heading1"/><w:jc w:val="center"/></w:pPr><w:r><w:t>Head</w:t></w:r></w:p><w:p><w:pPr><w:spacing w:after="9"/></w:pPr><w:r><w:rPr><w:b/></w:rPr><w:t>onetwo</w:t></w:r></w:p><w:p><w:r><w:t>gone</w:t></w:r></w:p>"#,
            &[],
        );
        let (doc, revision) = load_docx(&path).unwrap();
        let mut draft = doc.model.clone();
        replace_range(&mut draft, 9..9, "\n\n").unwrap();
        let at = plain_text(&draft).find("gone").unwrap();
        remove_paragraphs(&mut draft, at..at).unwrap();
        let caret = add_paragraph(&mut draft, 0);
        replace_range(&mut draft, caret..caret, "body").unwrap();
        let (saved, revision) = save_docx_atomic(&path, revision, &doc, &draft).unwrap();
        assert_eq!(saved.text, "Head\n\nbody\n\none\n\ntwo");
        let body = part_text(&path, DOCUMENT_XML_ENTRY);
        let head = &before[..before.find("</w:p>").unwrap() + 6];
        assert!(body.starts_with(head), "the heading keeps its bytes");
        assert!(
            body.contains(r#"<w:p><w:pPr><w:jc w:val="center"/></w:pPr>"#),
            "{body}"
        );
        let bold = r#"<w:pPr><w:spacing w:after="9"/></w:pPr><w:r><w:rPr><w:b/></w:rPr>"#;
        assert_eq!(body.matches(bold).count(), 2, "both halves keep their look");

        // Down to nothing: one empty paragraph remains, before the section.
        let mut draft = saved.model.clone();
        let all = plain_text(&draft).len();
        remove_paragraphs(&mut draft, 0..all).unwrap();
        let (empty, revision) = save_docx_atomic(&path, revision, &saved, &draft).unwrap();
        assert_eq!((empty.text.as_str(), empty.model.blocks.len()), ("", 1));
        let mut draft = empty.model.clone();
        replace_range(&mut draft, 0..0, "again\n\nand again").unwrap();
        let (saved, _) = save_docx_atomic(&path, revision, &empty, &draft).unwrap();
        assert_eq!(saved.text, "again\n\nand again");
        assert!(part_text(&path, DOCUMENT_XML_ENTRY).contains("</w:p><w:sectPr"));
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn markup_the_editor_cannot_keep_forces_a_copy() {
        let mode = |body: &str| {
            let path = temp_docx("modes");
            write_body(&path, body, &[]);
            let mode = load_docx(&path).unwrap().0.mode;
            fs::remove_file(path).unwrap();
            mode
        };
        let paragraph = |extra: &str| format!("<w:p><w:r><w:t>Chapter</w:t></w:r>{extra}</w:p>");
        assert_eq!(
            mode(&paragraph("<w:r><w:t>Other</w:t></w:r>")),
            EditMode::Styled
        );
        for extra in [
            "<w:ins/>",
            "<w:hyperlink/>",
            "<w:unknown/>",
            "<w:bookmarkStart/>",
            "<w:r><w:drawing/></w:r>",
            "<w:r><w:br w:type=\"page\"/></w:r>",
            "<w:r><w:rPr><w:highlight/></w:rPr></w:r>",
        ] {
            assert_eq!(mode(&paragraph(extra)), EditMode::CopyOnly, "{extra}");
        }
        assert_eq!(
            mode("<w:p/><w:tbl><w:tr><w:tc><w:p/></w:tc></w:tr></w:tbl>"),
            EditMode::CopyOnly
        );
    }

    /// What each format's classifier says about the same kind of document.
    fn verdicts(docx_body: &str, odt_body: &str) -> (Option<String>, Option<String>) {
        let path = temp_docx("verdict");
        write_body(&path, docx_body, &[]);
        let bytes = fs::read(&path).unwrap();
        let (doc, revision) = load_docx(&path).unwrap();
        assert_eq!(doc.mode == EditMode::CopyOnly, doc.save_refusal.is_some());
        if doc.mode == EditMode::CopyOnly {
            assert!(save_docx_atomic(&path, revision, &doc, &doc.model).is_err());
            assert_eq!(fs::read(&path).unwrap(), bytes, "a refusal writes nothing");
        }
        fs::remove_file(&path).unwrap();
        let path = path.with_extension("odt");
        crate::odt_edit::tests::build_odt(&path, odt_body);
        let odt = crate::docx::load_doc(&path).unwrap().0;
        fs::remove_file(&path).unwrap();
        (doc.save_refusal, odt.save_refusal)
    }

    #[test]
    fn verdicts_match_the_odt_classifier_and_name_what_would_drop() {
        for (docx, odt) in [
            (
                "<w:p><w:r><w:t>plain</w:t></w:r></w:p>",
                "<text:p>plain</text:p>",
            ),
            (
                r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:rPr><w:b/></w:rPr><w:t>a</w:t><w:tab/><w:br/></w:r></w:p>"#,
                r#"<text:h text:outline-level="1"><text:span>a</text:span><text:tab/><text:line-break/></text:h>"#,
            ),
        ] {
            assert_eq!(verdicts(docx, odt), (None, None));
        }
        for (docx, odt, what) in [
            (
                "<w:p><w:ins><w:r><w:t>new</w:t></w:r></w:ins></w:p>",
                "<text:tracked-changes/><text:p>new</text:p>",
                "tracked changes",
            ),
            (
                "<w:p><w:commentRangeStart/><w:r><w:t>a</w:t></w:r></w:p>",
                r#"<text:p>a<office:annotation/></text:p>"#,
                "comments",
            ),
            (
                "<w:p><w:unknown/></w:p>",
                "<text:p><text:unknown/></text:p>",
                "unsupported markup",
            ),
        ] {
            let (docx, odt) = verdicts(docx, odt);
            let expected = format!("Saving would drop {what}");
            assert!(docx.unwrap().contains(&expected));
            assert!(odt.unwrap().contains(&expected));
        }
    }

    #[test]
    fn refusals_list_every_feature_once_in_document_order() {
        let (docx, _) = verdicts(
            r#"<w:p><w:hyperlink><w:r/></w:hyperlink><w:r><w:rPr><w:highlight/></w:rPr><w:drawing/></w:r><w:hyperlink/></w:p><w:tbl/>"#,
            "<text:p/>",
        );
        assert_eq!(
            docx.unwrap(),
            "Saving would drop tables; Saving would drop links; Saving would drop images; Saving would drop styles this editor cannot keep (<w:highlight>)."
        );
    }

    #[test]
    fn package_features_refuse_with_their_own_reason() {
        for (part, content, reason) in [
            ("word/header1.xml", "<w:hdr/>", "headers"),
            (
                "word/comments.xml",
                r#"<c><comment author="Sam"/></c>"#,
                "comments",
            ),
            ("word/media/unused.png", "", "embedded media"),
            (
                "word/settings.xml",
                "<w:settings><w:documentProtection/></w:settings>",
                "protected",
            ),
        ] {
            let path = temp_docx("package");
            write_body(
                &path,
                "<w:p><w:r><w:t>a</w:t></w:r></w:p>",
                &[(part, content)],
            );
            let doc = load_docx(&path).unwrap().0;
            assert_eq!(doc.mode, EditMode::CopyOnly, "{part}");
            let refusal = doc.save_refusal.unwrap();
            assert!(refusal.contains(reason), "{part}: {refusal}");
            fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn formatting_survives_save_and_reopen() {
        let path = temp_docx("format");
        write_body(
            &path,
            r#"<w:p><w:r><w:rPr><w:b/><w:strike/><w:color w:val="FF0000"/></w:rPr><w:t>title here</w:t></w:r></w:p><w:p><w:r><w:t>one</w:t></w:r></w:p><w:p><w:r><w:t>two</w:t></w:r></w:p><w:p><w:r><w:t>three</w:t></w:r></w:p>"#,
            &[],
        );
        let (doc, revision) = load_docx(&path).unwrap();
        assert!(doc.model.blocks[0].runs().unwrap()[0].style().strikethrough);
        let mut draft = doc.model.clone();
        toggle_bold(&mut draft, 0..5);
        toggle_italic(&mut draft, 0..5);
        toggle_underline(&mut draft, 0..5);
        toggle_strikethrough(&mut draft, 0..5);
        cycle_heading(&mut draft, 0..0, true);
        set_list(&mut draft, 12..20, Some(ListKind::Ordered));
        cycle_heading(&mut draft, 22..22, false);
        let (saved, revision) = save_docx_atomic(&path, revision, &doc, &draft).unwrap();
        assert!(preserves(&draft, &saved.model));
        assert_ne!(saved.mode, EditMode::CopyOnly, "the result stays editable");
        let body = part_text(&path, DOCUMENT_XML_ENTRY);
        assert!(body.contains(r#"<w:rPr><w:b w:val="0"/><w:i/><w:strike w:val="0"/><w:color w:val="FF0000"/><w:u w:val="single"/></w:rPr>"#), "{body}");
        // Both list paragraphs share one list, defined once.
        assert_eq!(body.matches(r#"<w:numId w:val="1"/>"#).count(), 2);
        assert_eq!(
            part_text(&path, docx_patch::NUMBERING)
                .matches("<w:num ")
                .count(),
            1
        );
        let styles = part_text(&path, docx_patch::STYLES);
        assert!(
            styles.contains(r#"w:styleId="Title""#) && styles.contains(r#"w:styleId="Heading1""#)
        );
        let types = part_text(&path, docx_patch::CONTENT_TYPES);
        assert!(types.contains("/word/styles.xml") && types.contains("/word/numbering.xml"));
        assert_eq!(
            part_text(&path, docx_patch::DOCUMENT_RELS)
                .matches("<Relationship ")
                .count(),
            2
        );

        // Undoing it all removes the marks again and adds no second style.
        let mut plain = saved.model.clone();
        set_list(&mut plain, 12..20, None);
        toggle_underline(&mut plain, 0..5);
        cycle_heading(&mut plain, 22..22, false);
        let (again, _) = save_docx_atomic(&path, revision, &saved, &plain).unwrap();
        assert!(preserves(&plain, &again.model));
        let body = part_text(&path, DOCUMENT_XML_ENTRY);
        assert!(!body.contains("numPr") && body.contains(r#"<w:u w:val="none"/>"#));
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn existing_heading_styles_and_numbering_are_reused_or_extended() {
        let path = temp_docx("companions");
        let w = docx_patch::NS_W;
        let styles = format!(
            r#"<w:styles xmlns:w="{w}"><w:style w:type="paragraph" w:styleId="berschrift1"><w:name w:val="heading 1"/></w:style></w:styles>"#
        );
        let numbering = format!(
            r#"<w:numbering xmlns:w="{w}"><w:abstractNum w:abstractNumId="4"><w:lvl w:ilvl="0"><w:numFmt w:val="decimal"/></w:lvl></w:abstractNum><w:num w:numId="6"><w:abstractNumId w:val="4"/></w:num></w:numbering>"#
        );
        write_body(
            &path,
            r#"<w:p><w:r><w:t>head</w:t></w:r></w:p><w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="6"/></w:numPr></w:pPr><w:r><w:t>one</w:t></w:r></w:p><w:p><w:r><w:t>two</w:t></w:r></w:p>"#,
            &[
                ("word/styles.xml", &styles),
                ("word/numbering.xml", &numbering),
            ],
        );
        let (doc, revision) = load_docx(&path).unwrap();
        let mut draft = doc.model.clone();
        cycle_heading(&mut draft, 0..0, false);
        // "two" joins the numbered list above it.
        set_list(&mut draft, 11..11, Some(ListKind::Ordered));
        save_docx_atomic(&path, revision, &doc, &draft).unwrap();
        let body = part_text(&path, DOCUMENT_XML_ENTRY);
        assert!(body.contains(r#"<w:pStyle w:val="berschrift1"/>"#));
        assert_eq!(body.matches(r#"<w:numId w:val="6"/>"#).count(), 2);
        assert_eq!(part_text(&path, "word/styles.xml"), styles);
        assert_eq!(part_text(&path, "word/numbering.xml"), numbering);

        let (doc, revision) = load_docx(&path).unwrap();
        let mut draft = doc.model.clone();
        set_list(&mut draft, 6..6, Some(ListKind::Bullet));
        save_docx_atomic(&path, revision, &doc, &draft).unwrap();
        let numbering = part_text(&path, "word/numbering.xml");
        let order: Vec<_> = numbering
            .match_indices("<w:abstractNum ")
            .map(|(at, _)| at)
            .collect();
        assert_eq!(order.len(), 2);
        assert!(
            order[1] < numbering.find("<w:num ").unwrap(),
            "definitions come first"
        );
        assert!(numbering.contains(r#"<w:num w:numId="7">"#));
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn partial_exports_are_never_published() {
        let path = unique_temp_path(&std::env::temp_dir().join("omni-failed.txt"), "test")
            .with_extension("txt");
        assert_ne!(
            unique_temp_path(&path, "stage"),
            unique_temp_path(&path, "stage")
        );
        assert!(
            export_new(&path, "txt", |file| {
                file.write_all(b"partial")?;
                anyhow::bail!("write interrupted")
            })
            .is_err()
        );
        assert!(!path.exists());
    }
}
