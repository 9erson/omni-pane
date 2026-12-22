//! In-place Word edits are either exact round trips of our own plain XML
//! or surgical replacements in simple styled paragraphs. Extraction is a
//! separate, create-only operation and never changes the save baseline.

use crate::file_watch::{Stamp, check_save_conflict};
use anyhow::{Context, Result, bail, ensure};
use quick_xml::{Reader, events::Event};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

const DOCUMENT_XML_ENTRY: &str = "word/document.xml";
const COPY_ONLY: &str =
    "This edit cannot preserve the Word structure. Use Save Simplified Copy or Extract Text.";

/// Escape XML special characters for text nodes inside `<w:t>`.
pub fn escape_xml(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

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
            xml.push_str(
                &escape_xml(line).replace('\t', "</w:t><w:tab/><w:t xml:space=\"preserve\">"),
            );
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
        text.chars()
            .all(|ch| matches!(ch, '\n' | '\t')
                || (ch >= ' ' && !matches!(ch, '\u{fffe}' | '\u{ffff}'))),
        "Remove unsupported XML control characters before saving"
    );
    Ok(())
}

/// Only one text node per paragraph. Keep every byte outside those
/// nodes, including style definitions, namespace bindings and section layout.
/// A paragraph break, a new line, ambiguous whitespace or an unknown element
/// forces a copy. Never guess which formatting should apply to a new run.
fn patch_styled(xml: &str, baseline: &str, draft: &str) -> Result<String> {
    let mut original = baseline.split("\n\n");
    let mut replacements = draft.split("\n\n");
    let mut reader = Reader::from_str(xml);
    let mut stack: Vec<Vec<u8>> = Vec::new();
    let mut out = String::with_capacity(xml.len());
    let mut copied = 0;
    let mut found = false;
    let mut preserve = false;
    let mut root = false;
    let mut body = false;
    loop {
        let offset = reader.buffer_position() as usize;
        let event = reader.read_event()?;
        match &event {
            Event::Start(tag) | Event::Empty(tag) => {
                let name = tag.name().into_inner();
                let parent = stack.last().map(Vec::as_slice).unwrap_or(&b""[..]);
                match (parent, name) {
                    (b"", b"w:document") if !root => {
                        ensure!(tag.try_get_attribute("xmlns:w")?.is_some_and(|a| a.value.as_ref() == b"http://schemas.openxmlformats.org/wordprocessingml/2006/main"), COPY_ONLY);
                        root = true;
                    }
                    (b"w:document", b"w:body") if !body => body = true,
                    (b"w:body", b"w:p") => found = false,
                    (b"w:p", b"w:pPr" | b"w:r")
                    | (b"w:pPr", b"w:pStyle" | b"w:jc" | b"w:spacing" | b"w:ind")
                    | (b"w:r", b"w:rPr")
                    | (
                        b"w:rPr",
                        b"w:b" | b"w:i" | b"w:u" | b"w:sz" | b"w:rFonts" | b"w:color" | b"w:lang"
                        | b"w:rStyle",
                    )
                    | (b"w:body", b"w:sectPr")
                    | (b"w:sectPr", b"w:pgSz" | b"w:pgMar" | b"w:cols" | b"w:docGrid") => {}
                    (b"w:r", b"w:t") if !found => {
                        preserve = tag
                            .try_get_attribute("xml:space")?
                            .is_some_and(|a| a.value.as_ref() == b"preserve");
                    }
                    _ => bail!(COPY_ONLY),
                }
                if matches!(event, Event::Start(_)) {
                    stack.push(name.to_vec());
                } else {
                    ensure!(!matches!(name, b"w:t" | b"w:p"), COPY_ONLY);
                }
            }
            Event::Text(t) if stack.last().is_some_and(|s| s.as_slice() == b"w:t") => {
                let old = t.unescape()?;
                let next = replacements.next().context(COPY_ONLY)?;
                ensure!(
                    !found
                        && original.next() == Some(old.as_ref())
                        && !next.is_empty()
                        && !next.contains(['\n', '\t'])
                        && (preserve || next.trim() == next),
                    COPY_ONLY
                );
                if old != next {
                    out.push_str(&xml[copied..offset]);
                    out.push_str(&escape_xml(next));
                    copied = reader.buffer_position() as usize;
                }
                found = true;
            }
            Event::End(tag) => {
                ensure!(
                    stack.pop().as_deref() == Some(tag.name().as_ref()),
                    COPY_ONLY
                );
                ensure!(tag.name().as_ref() != b"w:p" || found, COPY_ONLY);
            }
            Event::Text(t) if t.iter().all(u8::is_ascii_whitespace) => {}
            Event::Decl(_) => {}
            Event::Eof => break,
            _ => bail!(COPY_ONLY),
        }
    }
    ensure!(
        body && stack.is_empty() && original.next().is_none() && replacements.next().is_none(),
        COPY_ONLY
    );
    out.push_str(&xml[copied..]);
    Ok(out)
}

pub fn edit_mode(xml: &[u8], baseline: &str) -> EditMode {
    if build_document_xml(baseline).as_bytes() == xml {
        EditMode::Plain
    } else if std::str::from_utf8(xml)
        .is_ok_and(|xml| patch_styled(xml, baseline, baseline).is_ok())
    {
        EditMode::Styled
    } else {
        EditMode::CopyOnly
    }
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

pub fn save_docx_atomic(
    path: &Path,
    expected: Stamp,
    baseline: &str,
    text: &str,
) -> Result<(crate::docx::DocxDocument, Stamp)> {
    ensure!(
        expected.exists
            && path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("docx")),
        COPY_ONLY
    );
    ensure!(fs::symlink_metadata(path)?.is_file(), COPY_ONLY);
    valid_text(text)?;
    let guard = || check_save_conflict(path, Some(expected)).map_err(anyhow::Error::msg);
    guard()?;
    let file = File::open(path)?;
    let permissions = file.metadata()?.permissions();
    ensure!(!permissions.readonly(), "This Word document is read-only");
    let mut src = ZipArchive::new(file)?;
    ensure!(!protected_package(&mut src), COPY_ONLY);
    let xml =
        crate::docx::read_part(&mut src, DOCUMENT_XML_ENTRY).context("Cannot read Word body")?;
    let new_xml = match edit_mode(&xml, baseline) {
        EditMode::Plain => build_document_xml(text),
        EditMode::Styled => patch_styled(std::str::from_utf8(&xml)?, baseline, text)?,
        EditMode::CopyOnly => bail!(COPY_ONLY),
    };
    staged(path, |file, temp| {
        let mut writer = ZipWriter::new(file);
        writer.set_raw_comment(src.comment().into());
        for i in 0..src.len() {
            let entry = src.by_index(i)?;
            if entry.name() == DOCUMENT_XML_ENTRY {
                writer.start_file(DOCUMENT_XML_ENTRY, SimpleFileOptions::default())?;
                writer.write_all(new_xml.as_bytes())?;
            } else {
                writer.raw_copy_file(entry)?;
            }
        }
        let file = writer.finish()?;
        file.set_permissions(permissions)?;
        file.sync_all()?;
        let (doc, stamp) = crate::docx::load_docx(temp).map_err(anyhow::Error::msg)?;
        ensure!(
            !doc.truncated && doc.text == text && doc.images.is_empty(),
            "Word verification failed"
        );
        guard()?;
        fs::rename(temp, path)?;
        Ok((doc, stamp))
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
mod tests {
    use super::*;
    use crate::docx::load_docx;

    #[test]
    fn plain_copy_round_trips_and_refuses_to_overwrite() {
        let path = unique_temp_path(&std::env::temp_dir().join("omni-plain.docx"), "test")
            .with_extension("docx");
        let original = "Hello\t& <world>\nLine 2\n\nSecond \"paragraph\"";
        export_new(&path, "docx", |file| simplified_copy(file, original)).unwrap();
        let (doc, stamp) = load_docx(&path).unwrap();
        assert_eq!(doc.text, original);
        let bytes = fs::read(&path).unwrap();
        assert!(export_new(&path, "docx", |file| simplified_copy(file, "replace")).is_err());
        assert!(export_new(&path, "txt", |_| Ok(())).is_err());
        assert!(save_docx_atomic(&path, stamp, original, "invalid\0text").is_err());
        assert!(save_docx_atomic(&path, stamp, "stale editor", "").is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
        let (saved, _) = save_docx_atomic(&path, stamp, original, "Updated\n\nText").unwrap();
        assert_eq!(saved.text, "Updated\n\nText");
        let mut zip = ZipArchive::new(File::open(&path).unwrap()).unwrap();
        assert!(zip.by_name("_rels/.rels").is_ok());
        assert!(zip.by_name("[Content_Types].xml").is_ok());
        let newer = fs::read(&path).unwrap();
        assert!(save_docx_atomic(&path, stamp, original, "stale").is_err());
        assert_eq!(fs::read(&path).unwrap(), newer);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn styled_replacement_keeps_word_markup_and_refuses_ambiguous_changes() {
        let styled = build_document_xml("Chapter").replace(
            "<w:r>",
            "<w:pPr><w:pStyle w:val=\"Heading1\"/></w:pPr><w:r><w:rPr><w:b/></w:rPr>",
        );
        assert_eq!(edit_mode(styled.as_bytes(), "Chapter"), EditMode::Styled);
        let changed = patch_styled(&styled, "Chapter", "A & B").unwrap();
        assert_eq!(changed, styled.replace("Chapter", "A &amp; B"));
        for value in ["", "A\nB", "A\n\nB", "A\tB"] {
            assert!(patch_styled(&styled, "Chapter", value).is_err());
        }
        for extra in [
            "<w:tbl/>",
            "<w:ins/>",
            "<w:hyperlink/>",
            "<w:drawing/>",
            "<w:unknown/>",
            "<w:r><w:t>Other</w:t></w:r>",
        ] {
            let xml = styled.replace("</w:p>", &format!("{extra}</w:p>"));
            assert_eq!(edit_mode(xml.as_bytes(), "Chapter"), EditMode::CopyOnly);
        }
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
                bail!("write interrupted")
            })
            .is_err()
        );
        assert!(!path.exists());
    }
}
