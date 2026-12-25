//! FictionBook 2 (`.fb2`) reading (#635). The book is turned into the same
//! [`Source`] every EPUB export uses, so the EPUB reader can show it.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Result, ensure};
use base64::Engine as _;
use roxmltree::Node;

use crate::epub_write::{Image, Metadata, Piece, Source, escape};

pub const MAX_FB2_BYTES: u64 = 32 * 1024 * 1024;
const MAX_NODES: u32 = 500_000;
const MAX_DEPTH: usize = 32;

pub fn is_fb2(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("fb2"))
}

/// FB2 files are often windows-1251, named in the XML declaration.
fn decode(bytes: &[u8]) -> String {
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(200)]).into_owned();
    let label = head
        .split_once("encoding=")
        .and_then(|(_, rest)| rest.get(1..)?.split(['"', '\'']).next());
    let encoding = label
        .and_then(|l| encoding_rs::Encoding::for_label(l.as_bytes()))
        .unwrap_or(encoding_rs::UTF_8);
    encoding.decode(bytes).0.into_owned()
}

fn child<'a>(node: Node<'a, 'a>, name: &str) -> Option<Node<'a, 'a>> {
    node.children()
        .find(|c| c.is_element() && c.tag_name().name() == name)
}

fn text_of(node: Node) -> String {
    let text: String = node
        .descendants()
        .filter_map(|n| n.is_text().then(|| n.text()).flatten())
        .collect();
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn href<'a>(node: Node<'a, '_>) -> Option<&'a str> {
    node.attributes()
        .find(|a| a.name() == "href")
        .map(|a| a.value().trim_start_matches('#'))
}

struct Reader {
    images: HashMap<String, Image>,
    used: Vec<Image>,
    pieces: Vec<Piece>,
}

impl Reader {
    fn image(&mut self, node: Node) -> Option<String> {
        let image = self.images.get(href(node)?)?;
        if !self.used.iter().any(|u| u.name == image.name) {
            self.used.push(image.clone());
        }
        Some(format!("<img src=\"images/{}\" alt=\"\" />", image.name))
    }

    fn inline(&mut self, node: Node, depth: usize) -> String {
        let mut out = String::new();
        for part in node.children() {
            if part.is_text() {
                out.push_str(&escape(part.text().unwrap_or_default()));
                continue;
            }
            if !part.is_element() || depth >= MAX_DEPTH {
                continue;
            }
            let tag = match part.tag_name().name() {
                "emphasis" => "em",
                "strong" => "strong",
                "strikethrough" => "s",
                "sub" => "sub",
                "sup" => "sup",
                "code" => "code",
                "image" => {
                    out.push_str(&self.image(part).unwrap_or_default());
                    continue;
                }
                // Links and styles keep their text.
                _ => "",
            };
            let inner = self.inline(part, depth + 1);
            if tag.is_empty() {
                out.push_str(&inner);
            } else {
                out.push_str(&format!("<{tag}>{inner}</{tag}>"));
            }
        }
        out
    }

    fn push(&mut self, xhtml: String) {
        self.pieces.push(Piece::block(xhtml + "\n"));
    }

    fn blocks(&mut self, node: Node, level: u8, depth: usize) {
        if depth >= MAX_DEPTH {
            return;
        }
        for part in node.children().filter(Node::is_element) {
            match part.tag_name().name() {
                "section" => self.blocks(part, level + 1, depth + 1),
                "title" => {
                    let title: Vec<_> = part
                        .children()
                        .filter(Node::is_element)
                        .map(text_of)
                        .filter(|t| !t.is_empty())
                        .collect();
                    self.pieces
                        .push(Piece::heading(level.max(1), &title.join(". ")));
                }
                "p" | "v" | "text-author" | "date" => {
                    let inner = self.inline(part, depth);
                    self.push(format!("<p>{inner}</p>"));
                }
                "subtitle" => {
                    let inner = self.inline(part, depth);
                    self.push(format!("<p><strong>{inner}</strong></p>"));
                }
                "empty-line" => self.push("<p>\u{a0}</p>".into()),
                "image" => {
                    if let Some(image) = self.image(part) {
                        self.push(format!("<p>{image}</p>"));
                    }
                }
                "table" => {
                    let mut html = String::from("<table>");
                    for row in part.children().filter(Node::is_element) {
                        html.push_str("<tr>");
                        for cell in row.children().filter(Node::is_element) {
                            let inner = self.inline(cell, depth);
                            html.push_str(&format!("<td>{inner}</td>"));
                        }
                        html.push_str("</tr>");
                    }
                    self.push(html + "</table>");
                }
                // poem, stanza, cite, epigraph, annotation
                _ => self.blocks(part, level, depth + 1),
            }
        }
    }
}

pub fn parse(bytes: &[u8]) -> Result<Source> {
    let text = decode(bytes);
    let options = roxmltree::ParsingOptions {
        nodes_limit: MAX_NODES,
        ..Default::default()
    };
    let doc = roxmltree::Document::parse_with_options(&text, options)
        .map_err(|e| anyhow::anyhow!("Not a readable FictionBook: {e}"))?;
    let root = doc.root_element();
    ensure!(
        root.tag_name().name() == "FictionBook",
        "Not a FictionBook file"
    );
    let mut reader = Reader {
        images: HashMap::new(),
        used: Vec::new(),
        pieces: Vec::new(),
    };
    for binary in root.children().filter(|c| c.tag_name().name() == "binary") {
        let Some(id) = binary.attribute("id") else {
            continue;
        };
        let data: String = binary
            .text()
            .unwrap_or_default()
            .split_whitespace()
            .collect();
        if let Ok(data) = base64::engine::general_purpose::STANDARD.decode(data)
            && let Some(image) = Image::new(&format!("image-{}", reader.images.len() + 1), data)
        {
            reader.images.insert(id.to_owned(), image);
        }
    }

    let mut metadata = Metadata::default();
    let mut cover = None;
    if let Some(info) = child(root, "description").and_then(|d| child(d, "title-info")) {
        metadata.title = child(info, "book-title").map(text_of).unwrap_or_default();
        metadata.language = child(info, "lang").map(text_of).unwrap_or_default();
        if let Some(author) = child(info, "author") {
            let parts: Vec<_> = ["first-name", "middle-name", "last-name"]
                .iter()
                .filter_map(|n| child(author, n).map(text_of))
                .filter(|t| !t.is_empty())
                .collect();
            metadata.author = if parts.is_empty() {
                child(author, "nickname").map(text_of).unwrap_or_default()
            } else {
                parts.join(" ")
            };
        }
        cover = child(info, "coverpage")
            .and_then(|c| child(c, "image"))
            .and_then(href)
            .and_then(|id| reader.images.get(id).cloned());
    }
    for body in root.children().filter(|c| c.tag_name().name() == "body") {
        reader.blocks(body, 0, 0);
    }
    ensure!(!reader.pieces.is_empty(), "This FictionBook has no text");
    Ok(Source {
        pieces: reader.pieces,
        images: reader.used,
        metadata,
        cover,
    })
}

pub fn read(path: &Path) -> Result<Source> {
    ensure!(
        std::fs::metadata(path)?.len() <= MAX_FB2_BYTES,
        "FictionBook is over 32 MiB"
    );
    parse(&std::fs::read(path)?)
}
