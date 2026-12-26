//! Minimal pure-Rust OpenDocument Spreadsheet writer (#645): values only,
//! one `table:table` per sheet, no styles or formulas.

use anyhow::{Result, ensure};
use std::collections::HashSet;
use std::fmt::Write as _;
use std::io::{Cursor, Write as _};

/// LibreOffice's own grid limits.
const MAX_ROWS: usize = 1_048_576;
const MAX_COLUMNS: usize = 16_384;

#[derive(Clone, Debug, PartialEq)]
pub enum Cell {
    Text(String),
    Number(f64),
    Bool(bool),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sheet {
    pub name: String,
    pub rows: Vec<Vec<Cell>>,
}

/// Names every spreadsheet application accepts: 1–31 characters, none of
/// `[]:*?/\`, unique ignoring case.
pub fn sheet_names<'a>(wanted: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut taken = HashSet::new();
    wanted
        .into_iter()
        .map(|name| {
            let clean: String = name
                .chars()
                .map(|c| {
                    if "[]:*?/\\".contains(c) || c.is_control() {
                        '_'
                    } else {
                        c
                    }
                })
                .collect();
            let clean = clean.trim_matches([' ', '\'']);
            let base = if clean.is_empty() { "Sheet" } else { clean };
            let mut candidate: String = base.chars().take(31).collect();
            let mut n = 1;
            while !taken.insert(candidate.to_lowercase()) {
                n += 1;
                let suffix = format!(" ({n})");
                candidate = base.chars().take(31 - suffix.len()).collect::<String>() + &suffix;
            }
            candidate
        })
        .collect()
}

/// Escape for XML text and attributes, dropping characters XML 1.0 forbids.
fn escape(text: &str, out: &mut String) {
    let bytes = text.as_bytes();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b < 0x80 {
            let replacement = match b {
                b'&' => "&amp;",
                b'<' => "&lt;",
                b'>' => "&gt;",
                b'"' => "&quot;",
                b'\t' | b'\n' | b'\r' => {
                    i += 1;
                    continue;
                }
                0..=0x1f => "",
                _ => {
                    i += 1;
                    continue;
                }
            };
            if start < i {
                out.push_str(&text[start..i]);
            }
            out.push_str(replacement);
            i += 1;
            start = i;
        } else if b == 0xEF
            && i + 2 < bytes.len()
            && bytes[i + 1] == 0xBF
            && (bytes[i + 2] == 0xBE || bytes[i + 2] == 0xBF)
        {
            // Drop U+FFFE and U+FFFF, which XML 1.0 forbids.
            if start < i {
                out.push_str(&text[start..i]);
            }
            i += 3;
            start = i;
        } else {
            i += 1;
        }
    }
    if start < bytes.len() {
        out.push_str(&text[start..]);
    }
}

fn write_paragraph_line(line: &str, out: &mut String) {
    out.push_str("<text:p>");
    let mut rest = line;
    let mut at_start = true;
    while !rest.is_empty() {
        let bytes = rest.as_bytes();
        if bytes[0] == b'\t' {
            out.push_str("<text:tab/>");
            rest = &rest[1..];
        } else if bytes[0] == b' ' {
            let count = bytes.iter().take_while(|&&b| b == b' ').count();
            rest = &rest[count..];
            let literal = usize::from(!at_start && !rest.is_empty());
            if literal == 1 {
                out.push(' ');
            }
            if count > literal {
                let _ = write!(out, "<text:s text:c=\"{}\"/>", count - literal);
            }
        } else {
            let end = memchr::memchr2(b' ', b'\t', bytes).unwrap_or(bytes.len());
            escape(&rest[..end], out);
            rest = &rest[end..];
        }
        at_start = false;
    }
    out.push_str("</text:p>");
}

const fn make_plain_xml_table() -> [bool; 256] {
    let mut table = [false; 256];
    let mut b = 0x21usize;
    while b < 0x7f {
        if b != b'&' as usize && b != b'<' as usize && b != b'>' as usize && b != b'"' as usize {
            table[b] = true;
        }
        b += 1;
    }
    table
}

const PLAIN_XML_TEXT: [bool; 256] = make_plain_xml_table();

/// One `text:p` per line; repeated spaces and tabs use their elements, which
/// readers would otherwise collapse.
fn paragraphs(text: &str, out: &mut String) {
    let bytes = text.as_bytes();
    if bytes.iter().all(|&b| PLAIN_XML_TEXT[b as usize]) {
        out.push_str("<text:p>");
        out.push_str(text);
        out.push_str("</text:p>");
        return;
    }
    let mut start = 0;
    loop {
        match memchr::memchr2(b'\n', b'\r', &bytes[start..]) {
            None => {
                write_paragraph_line(&text[start..], out);
                break;
            }
            Some(rel) => {
                let pos = start + rel;
                write_paragraph_line(&text[start..pos], out);
                if bytes[pos] == b'\r' && bytes.get(pos + 1) == Some(&b'\n') {
                    start = pos + 2;
                } else {
                    start = pos + 1;
                }
            }
        }
    }
}

const CONTENT_CHUNK_FLUSH: usize = 48 * 1024;
const CONTENT_CHUNK_CAP: usize = 64 * 1024;

fn write_content(sheets: &[Sheet], writer: &mut impl std::io::Write) -> std::io::Result<()> {
    let mut out = String::with_capacity(CONTENT_CHUNK_CAP);
    let mut num_buf = String::with_capacity(32);
    out.push_str(concat!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>",
        "<office:document-content",
        " xmlns:office=\"urn:oasis:names:tc:opendocument:xmlns:office:1.0\"",
        " xmlns:table=\"urn:oasis:names:tc:opendocument:xmlns:table:1.0\"",
        " xmlns:text=\"urn:oasis:names:tc:opendocument:xmlns:text:1.0\"",
        " office:version=\"1.2\"><office:body><office:spreadsheet>",
    ));
    let names = sheet_names(sheets.iter().map(|s| s.name.as_str()));
    for (sheet, name) in sheets.iter().zip(names) {
        out.push_str("<table:table table:name=\"");
        escape(&name, &mut out);
        out.push_str("\">");
        let width = sheet.rows.iter().map(Vec::len).max().unwrap_or(0).max(1);
        let _ = write!(
            out,
            "<table:table-column table:number-columns-repeated=\"{width}\"/>"
        );
        for row in &sheet.rows {
            out.push_str("<table:table-row>");
            for cell in row {
                match cell {
                    Cell::Text(text) if text.is_empty() => out.push_str("<table:table-cell/>"),
                    Cell::Text(text) => {
                        out.push_str("<table:table-cell office:value-type=\"string\">");
                        paragraphs(text, &mut out);
                        out.push_str("</table:table-cell>");
                    }
                    Cell::Number(n) => {
                        num_buf.clear();
                        let _ = write!(num_buf, "{n}");
                        out.push_str(
                            "<table:table-cell office:value-type=\"float\" office:value=\"",
                        );
                        out.push_str(&num_buf);
                        out.push_str("\"><text:p>");
                        out.push_str(&num_buf);
                        out.push_str("</text:p></table:table-cell>");
                    }
                    Cell::Bool(true) => {
                        out.push_str(
                            "<table:table-cell office:value-type=\"boolean\" office:boolean-value=\"true\"><text:p>true</text:p></table:table-cell>",
                        );
                    }
                    Cell::Bool(false) => {
                        out.push_str(
                            "<table:table-cell office:value-type=\"boolean\" office:boolean-value=\"false\"><text:p>false</text:p></table:table-cell>",
                        );
                    }
                }
            }
            if row.is_empty() {
                out.push_str("<table:table-cell/>");
            }
            out.push_str("</table:table-row>");
            if out.len() >= CONTENT_CHUNK_FLUSH {
                writer.write_all(out.as_bytes())?;
                out.clear();
            }
        }
        out.push_str("</table:table>");
    }
    out.push_str("</office:spreadsheet></office:body></office:document-content>");
    writer.write_all(out.as_bytes())
}

const MANIFEST: &str = concat!(
    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>",
    "<manifest:manifest xmlns:manifest=\"urn:oasis:names:tc:opendocument:xmlns:manifest:1.0\" manifest:version=\"1.2\">",
    "<manifest:file-entry manifest:full-path=\"/\" manifest:media-type=\"application/vnd.oasis.opendocument.spreadsheet\"/>",
    "<manifest:file-entry manifest:full-path=\"content.xml\" manifest:media-type=\"text/xml\"/>",
    "</manifest:manifest>",
);

pub fn write(sheets: &[Sheet]) -> Result<Vec<u8>> {
    ensure!(!sheets.is_empty(), "A workbook needs at least one sheet");
    ensure!(
        sheets
            .iter()
            .all(|s| s.rows.len() <= MAX_ROWS && s.rows.iter().all(|r| r.len() <= MAX_COLUMNS)),
        "Range exceeds ODS limits"
    );
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let plain =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let packed = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .compression_level(Some(1));
    // The type member comes first and uncompressed so sniffing sees it.
    zip.start_file("mimetype", plain)?;
    zip.write_all(b"application/vnd.oasis.opendocument.spreadsheet")?;
    zip.start_file("META-INF/manifest.xml", packed)?;
    zip.write_all(MANIFEST.as_bytes())?;
    zip.start_file("content.xml", packed)?;
    write_content(sheets, &mut zip)?;
    Ok(zip.finish()?.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use calamine::{Data, Reader as _};

    #[test]
    fn a_written_workbook_reopens_with_the_same_values_and_routes_to_the_sheet_viewer() {
        let text = |s: &str| Cell::Text(s.into());
        let tricky = "  two  spaces and\nlines <&> \"q\" ";
        let bytes = write(&[
            Sheet {
                name: "a/b".into(),
                rows: vec![
                    vec![text("007"), Cell::Number(2.5), Cell::Bool(true)],
                    vec![text(tricky), text(""), text("=1+1")],
                ],
            },
            Sheet {
                name: "A_B".into(),
                rows: vec![vec![text("x")]],
            },
        ])
        .unwrap();
        let mut book = calamine::Ods::new(Cursor::new(bytes.clone())).unwrap();
        assert_eq!(book.sheet_names(), ["a_b", "A_B (2)"]);
        let range = book.worksheet_range("a_b").unwrap();
        let at = |r, c| range.get_value((r, c)).cloned().unwrap_or(Data::Empty);
        assert_eq!(at(0, 0), Data::String("007".into()));
        assert_eq!(at(0, 1), Data::Float(2.5));
        assert_eq!(at(0, 2), Data::Bool(true));
        assert_eq!(at(1, 0), Data::String(tricky.into()));
        assert_eq!(at(1, 1), Data::Empty);
        assert_eq!(at(1, 2), Data::String("=1+1".into()));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.ods");
        std::fs::write(&path, bytes).unwrap();
        assert_eq!(
            crate::viewer::detect_kind(&path),
            Some(crate::viewer::ViewerKind::Sheet)
        );
    }

    #[test]
    fn tabs_are_written_as_the_odf_element() {
        let mut out = String::new();
        paragraphs("a\tb", &mut out);
        assert_eq!(out, "<text:p>a<text:tab/>b</text:p>");
    }

    #[test]
    fn a_binary_workbook_routes_to_the_sheet_viewer_whatever_its_first_member() {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file("docProps/app.xml", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(&[b'x'; 100]).unwrap();
        let bytes = zip.finish().unwrap().into_inner();
        for name in ["book.xlsb", "book.ods"] {
            assert_eq!(
                crate::viewer::detect_kind_from_bytes(std::path::Path::new(name), Some(&bytes)),
                Some(crate::viewer::ViewerKind::Sheet),
                "{name}"
            );
        }
    }
}
