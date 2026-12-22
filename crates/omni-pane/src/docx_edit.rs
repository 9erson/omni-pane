//! Pure DOCX paragraph extraction and `word/document.xml` ZIP round-trip
//! writer, preserving all other OOXML package parts (`[Content_Types].xml`,
//! `_rels/`, `styles.xml`, media).

use anyhow::{Context, Result};
use quick_xml::Reader;
use quick_xml::events::Event;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

const DOCUMENT_XML_ENTRY: &str = "word/document.xml";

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

/// Extract plain paragraph strings from `word/document.xml`.
pub fn extract_paragraphs_from_xml(xml: &str) -> Result<Vec<String>> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut buf = Vec::new();
    let mut paragraphs = Vec::new();
    let mut current: Option<String> = None;
    let mut in_text = false;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => match e.name().as_ref() {
                b"w:p" | b"p" => current = Some(String::new()),
                b"w:t" | b"t" => in_text = true,
                _ => {}
            },
            Ok(Event::End(ref e)) => match e.name().as_ref() {
                b"w:p" | b"p" => {
                    if let Some(text) = current.take() {
                        paragraphs.push(text);
                    }
                }
                b"w:t" | b"t" => in_text = false,
                _ => {}
            },
            Ok(Event::Empty(ref e)) => {
                if matches!(e.name().as_ref(), b"w:br" | b"br")
                    && let Some(p) = current.as_mut()
                {
                    p.push('\n');
                }
            }
            Ok(Event::Text(ref e)) => {
                if in_text && let Some(p) = current.as_mut() {
                    let decoded = e.unescape().context("invalid XML text escape")?;
                    p.push_str(&decoded);
                }
            }
            Ok(Event::Eof) => break,
            Err(err) => return Err(err).context("failed to parse word/document.xml"),
            _ => {}
        }
        buf.clear();
    }

    Ok(paragraphs)
}

/// Read editable text from a `.docx` file (paragraphs joined by blank lines).
pub fn extract_docx_text(path: &Path) -> Result<String> {
    let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut archive = ZipArchive::new(file).context("open docx zip archive")?;
    let mut doc_xml = String::new();
    archive
        .by_name(DOCUMENT_XML_ENTRY)
        .context("missing word/document.xml")?
        .read_to_string(&mut doc_xml)
        .context("read word/document.xml")?;
    let paragraphs = extract_paragraphs_from_xml(&doc_xml)?;
    Ok(paragraphs.join("\n\n"))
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
            xml.push_str(&escape_xml(line));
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

/// Rewrite `word/document.xml` inside `path` atomically while preserving every
/// other entry in the `.docx` ZIP package.
pub fn save_docx_atomic(path: &Path, text: &str) -> Result<()> {
    let new_xml = build_document_xml(text);
    let src_file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut src = ZipArchive::new(src_file).context("open source docx zip")?;

    let tmp_path = unique_temp_path(path, "docx");
    let write_res: Result<()> = (|| {
        let out_file = File::options()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
            .with_context(|| format!("create temp file {}", tmp_path.display()))?;
        let mut writer = ZipWriter::new(out_file);
        let mut replaced = false;

        for i in 0..src.len() {
            let mut entry = src.by_index(i).context("read zip entry")?;
            let name = entry.name().to_owned();
            let options = SimpleFileOptions::default().compression_method(entry.compression());
            writer.start_file(&name, options)?;
            if name == DOCUMENT_XML_ENTRY {
                writer.write_all(new_xml.as_bytes())?;
                replaced = true;
            } else {
                let mut bytes = Vec::new();
                entry.read_to_end(&mut bytes)?;
                writer.write_all(&bytes)?;
            }
        }
        if !replaced {
            writer.start_file(DOCUMENT_XML_ENTRY, SimpleFileOptions::default())?;
            writer.write_all(new_xml.as_bytes())?;
        }
        writer.finish().context("finalize docx zip")?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    fs::rename(&tmp_path, path).map_err(|err| {
        let _ = fs::remove_file(&tmp_path);
        anyhow::Error::from(err).context("replace original docx")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn docx_temp_names_are_unique_per_invocation() {
        let dir = std::env::temp_dir().join(format!("omni-docx-tmp-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sample.docx");
        // Per-invocation names never collide, so overlapping saves cannot
        // truncate each other's temp file.
        assert_ne!(
            unique_temp_path(&path, "docx"),
            unique_temp_path(&path, "docx")
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn xml_escaping_and_paragraph_extraction_round_trip() {
        let raw = "Hello & <world>\nLine 2\n\nSecond \"paragraph\"";
        let xml = build_document_xml(raw);
        assert!(xml.contains("&amp; &lt;world&gt;"));
        let paragraphs = extract_paragraphs_from_xml(&xml).expect("parse xml");
        assert_eq!(
            paragraphs,
            vec!["Hello & <world>\nLine 2", "Second \"paragraph\""]
        );
    }

    #[test]
    fn save_docx_atomic_preserves_other_zip_parts_and_updates_text() {
        let dir = std::env::temp_dir().join(format!("omni-docx-edit-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("sample.docx");

        // Create minimal docx archive with extra package part.
        {
            let file = File::create(&path).unwrap();
            let mut zip = ZipWriter::new(file);
            zip.start_file("[Content_Types].xml", SimpleFileOptions::default())
                .unwrap();
            zip.write_all(b"<Types/>").unwrap();
            zip.start_file(DOCUMENT_XML_ENTRY, SimpleFileOptions::default())
                .unwrap();
            zip.write_all(build_document_xml("Initial text").as_bytes())
                .unwrap();
            zip.finish().unwrap();
        }

        assert_eq!(extract_docx_text(&path).unwrap(), "Initial text");
        save_docx_atomic(&path, "Updated <text> & more\n\nPara 2").unwrap();
        assert_eq!(
            extract_docx_text(&path).unwrap(),
            "Updated <text> & more\n\nPara 2"
        );

        let mut check = ZipArchive::new(File::open(&path).unwrap()).unwrap();
        assert!(check.by_name("[Content_Types].xml").is_ok());
        let _ = fs::remove_dir_all(&dir);
    }
}
