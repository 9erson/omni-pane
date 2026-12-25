//! A whole EPUB (or FictionBook) as one self-contained HTML page for the
//! WebKit print seam (#595): chapters in reading order, the book's own styles
//! and its pictures inlined, nothing scripted or remote.

use std::collections::HashMap;
use std::io::{Read, Seek};
use std::path::Path;
use std::sync::atomic::AtomicBool;

use anyhow::{Result, ensure};
use roxmltree::Node;

use crate::epub_write::{data_uri, escape, image_type};
use crate::pager::epub::resolve_epub_path;
use crate::pager::epub_book;

const MAX_MEMBER: u64 = 8 * 1024 * 1024;
const MAX_IMAGE: u64 = 16 * 1024 * 1024;
const MAX_HTML: usize = 160 * 1024 * 1024;
const MAX_CSS: usize = 512 * 1024;
const MAX_DEPTH: usize = 200;

const CSS: &str = ".omni-chapter+.omni-chapter{break-before:page}svg{max-width:100%}";

/// Elements that are dropped with everything inside them.
const DROPPED: &[&str] = &[
    "script", "noscript", "iframe", "object", "embed", "form", "base", "meta", "link", "style",
    "template", "audio", "video",
];
const VOID: &[&str] = &[
    "area", "br", "col", "hr", "img", "input", "source", "track", "wbr",
];

struct Book {
    zip: zip::ZipArchive<std::fs::File>,
    images: HashMap<String, Option<String>>,
}

impl Book {
    fn bytes(&mut self, name: &str, cap: u64) -> Option<Vec<u8>> {
        let entry = self.zip.by_name(name).ok()?;
        if entry.encrypted() || entry.size() > cap {
            return None;
        }
        let mut bytes = Vec::new();
        entry.take(cap + 1).read_to_end(&mut bytes).ok()?;
        (bytes.len() as u64 <= cap).then_some(bytes)
    }

    fn image(&mut self, dir: &str, href: &str) -> Option<String> {
        let name = resolve_epub_path(dir, href)?;
        if let Some(uri) = self.images.get(&name) {
            return uri.clone();
        }
        let uri = self
            .bytes(&name, MAX_IMAGE)
            .and_then(|bytes| image_type(&bytes).map(|(_, media)| data_uri(media, &bytes)));
        self.images.insert(name, uri.clone());
        uri
    }

    fn element(&mut self, node: Node, dir: &str, depth: usize, out: &mut String) {
        if node.is_text() {
            out.push_str(&escape(node.text().unwrap_or_default()));
            return;
        }
        if !node.is_element() || depth > MAX_DEPTH || out.len() > MAX_HTML {
            return;
        }
        let tag = node.tag_name().name().to_ascii_lowercase();
        if DROPPED.contains(&tag.as_str()) {
            return;
        }
        out.push('<');
        out.push_str(&tag);
        for attribute in node.attributes() {
            let name = attribute.name();
            let value = attribute.value();
            if name.starts_with("on") || name == "srcset" {
                continue;
            }
            let value = match (tag.as_str(), name) {
                ("img", "src") | ("image", "href") => match self.image(dir, value) {
                    Some(uri) => uri,
                    None => continue,
                },
                // Only in-page and web links survive; the print view follows
                // neither.
                (_, "href") if !value.starts_with('#') && !value.starts_with("http") => continue,
                _ => value.to_owned(),
            };
            out.push_str(&format!(" {name}=\"{}\"", escape(&value)));
        }
        out.push('>');
        if VOID.contains(&tag.as_str()) {
            return;
        }
        for child in node.children() {
            self.element(child, dir, depth + 1, out);
        }
        out.push_str(&format!("</{tag}>"));
    }
}

fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

/// The book's own style sheets, minus anything that could close the element.
fn styles(book: &mut Book) -> String {
    let names: Vec<String> = book
        .zip
        .file_names()
        .filter(|n| n.ends_with(".css"))
        .map(str::to_owned)
        .collect();
    let mut css = String::new();
    for name in names {
        let Some(bytes) = book.bytes(&name, MAX_CSS as u64) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        if css.len() + text.len() > MAX_CSS {
            break;
        }
        css.push_str(&text.replace('<', ""));
        css.push('\n');
    }
    css
}

/// The print document and the book's title.
pub fn document(path: &Path) -> Result<String> {
    let cancelled = AtomicBool::new(false);
    let parsed = epub_book(path, &cancelled)?.ok_or_else(|| anyhow::anyhow!("Not an EPUB book"))?;
    let mut file = crate::pager::archive::book_file(path)?;
    file.rewind()?;
    let mut book = Book {
        zip: zip::ZipArchive::new(file)?,
        images: HashMap::new(),
    };
    let css = styles(&mut book);
    let mut body = String::new();
    let mut readable = 0;
    for chapter in &parsed.chapters {
        let Some(bytes) = book.bytes(&chapter.path, MAX_MEMBER) else {
            continue;
        };
        let Ok(source) = crate::pager::epub::prepare_xhtml_source(&bytes) else {
            continue;
        };
        let Ok(xml) = roxmltree::Document::parse(&source) else {
            continue;
        };
        let Some(content) = xml.descendants().find(|n| n.tag_name().name() == "body") else {
            continue;
        };
        body.push_str("<section class=\"omni-chapter\">");
        for child in content.children() {
            book.element(child, parent(&chapter.path), 0, &mut body);
        }
        body.push_str("</section>");
        readable += 1;
        ensure!(
            body.len() <= MAX_HTML,
            "Book is too large for a formatted PDF; use the text-only export"
        );
    }
    ensure!(readable > 0, "No readable chapters in this book");
    let title = parsed.title.unwrap_or_default();
    Ok(crate::web_pdf::printable_document(
        &title,
        &body,
        &format!("{css}{CSS}"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::epub_write::{Metadata, markdown_source, write_epub};

    #[test]
    fn formatted_page_keeps_unicode_headings_and_pictures_and_drops_scripts() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("p.png"), [0x89, b'P', b'N', b'G', 1]).unwrap();
        let source = markdown_source(
            "# Ünï 漢字 🎉\n\n![pic](p.png)\n\n<script>alert(1)</script>\n\n# Two\n\nx\n",
            Some(dir.path()),
        );
        let path = dir.path().join("b.epub");
        std::fs::write(
            &path,
            write_epub(&source, &Metadata::default(), None).unwrap(),
        )
        .unwrap();
        let html = document(&path).unwrap();
        assert!(html.contains("<h1>Ünï 漢字 🎉</h1>"), "{html}");
        assert!(html.contains("src=\"data:image/png;base64,"));
        assert!(!html.contains("<script>"));
        assert_eq!(html.matches("class=\"omni-chapter\"").count(), 2);
    }
}
