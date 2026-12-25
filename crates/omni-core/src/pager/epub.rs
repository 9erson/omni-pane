//! Bounded, local, zip-slip safe EPUB metadata, chapter outline, and text extraction.
use anyhow::{Result, ensure};
use std::{
    collections::{HashMap, HashSet},
    fmt::Write as _,
    fs::File,
    io::Read,
    sync::atomic::{AtomicBool, Ordering},
};
use zip::ZipArchive;

const MAX_XML_PART_BYTES: u64 = 1024 * 1024;
const MAX_XML_NODES: u32 = 100_000;
const MAX_SPINE_ITEMS: usize = 500;
const MAX_TOC_ENTRIES: usize = 500;
const MAX_TOC_DEPTH: usize = 16;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EpubChapter {
    pub number: usize,
    pub path: String,
    pub title: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TocEntry {
    pub depth: usize,
    pub title: String,
    pub path: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct EpubBook {
    pub title: Option<String>,
    pub authors: Vec<String>,
    pub language: Option<String>,
    pub publisher: Option<String>,
    pub identifier: Option<String>,
    pub description: Option<String>,
    pub opf_path: Option<String>,
    pub chapters: Vec<EpubChapter>,
    pub toc: Vec<TocEntry>,
    pub unsafe_links: usize,
}

impl EpubBook {
    pub fn chapter_for_path(&self, path: &str) -> Option<&EpubChapter> {
        self.chapters.iter().find(|c| c.path == path)
    }

    pub fn summary_line(&self, total_entries: usize) -> String {
        let mut parts = vec!["EPUB".to_owned()];
        if let Some(title) = &self.title {
            parts.push(truncate_chars(title, 48));
        }
        let ch_word = if self.chapters.len() == 1 {
            "chapter"
        } else {
            "chapters"
        };
        parts.push(format!("{} {ch_word}", self.chapters.len()));
        parts.push(format!("{total_entries} entries"));
        parts.join(" · ")
    }

    pub fn metadata_rows(&self) -> Vec<(String, String)> {
        let mut rows = vec![("Format".into(), "EPUB".into())];
        if let Some(title) = &self.title {
            rows.push(("Title".into(), title.clone()));
        }
        if !self.authors.is_empty() {
            rows.push(("Author".into(), self.authors.join(", ")));
        }
        if let Some(lang) = &self.language {
            rows.push(("Language".into(), lang.clone()));
        }
        if let Some(pub_name) = &self.publisher {
            rows.push(("Publisher".into(), pub_name.clone()));
        }
        rows.push(("Chapters".into(), self.chapters.len().to_string()));
        if !self.toc.is_empty() {
            rows.push(("TOC entries".into(), self.toc.len().to_string()));
        }
        if self.unsafe_links > 0 {
            rows.push(("Skipped unsafe paths".into(), self.unsafe_links.to_string()));
        }
        rows
    }

    pub fn outline_text(&self) -> String {
        let mut out = String::new();
        if let Some(title) = &self.title {
            let _ = writeln!(out, "{title}");
        } else {
            out.push_str("Untitled EPUB\n");
        }
        if !self.authors.is_empty() {
            let _ = writeln!(out, "By {}", self.authors.join(", "));
        }
        let mut meta_bits = Vec::new();
        if let Some(lang) = &self.language {
            meta_bits.push(format!("Language: {lang}"));
        }
        if let Some(publisher) = &self.publisher {
            meta_bits.push(format!("Publisher: {publisher}"));
        }
        if !meta_bits.is_empty() {
            let _ = writeln!(out, "{}", meta_bits.join(" · "));
        }
        if let Some(desc) = &self.description {
            let _ = writeln!(out, "\n{desc}");
        }

        if !self.toc.is_empty() {
            out.push_str("\nTable of Contents\n");
            for entry in &self.toc {
                let indent = "  ".repeat(entry.depth.min(MAX_TOC_DEPTH));
                if let Some(path) = &entry.path {
                    let _ = writeln!(out, "{indent}- {} ({path})", entry.title);
                } else {
                    let _ = writeln!(out, "{indent}- {}", entry.title);
                }
            }
        } else if !self.chapters.is_empty() {
            out.push_str("\nChapters (reading order)\n");
            for ch in &self.chapters {
                let _ = writeln!(out, "{}. {} ({})", ch.number, ch.title, ch.path);
            }
        } else {
            out.push_str("\nNo readable chapters found in package spine.\n");
        }

        if self.unsafe_links > 0 {
            let _ = writeln!(
                out,
                "\nNote: {} unsafe or out-of-archive path reference(s) were ignored.",
                self.unsafe_links
            );
        }
        out
    }

    pub fn outline_markdown(&self) -> String {
        let mut out = String::new();
        let heading = self.title.as_deref().unwrap_or("Untitled EPUB");
        let _ = writeln!(out, "# {heading}\n");
        if !self.authors.is_empty() {
            let _ = writeln!(out, "- **Author:** {}", self.authors.join(", "));
        }
        if let Some(lang) = &self.language {
            let _ = writeln!(out, "- **Language:** {lang}");
        }
        if let Some(publisher) = &self.publisher {
            let _ = writeln!(out, "- **Publisher:** {publisher}");
        }
        let _ = writeln!(out, "- **Chapters:** {}", self.chapters.len());
        if let Some(desc) = &self.description {
            let _ = writeln!(out, "\n{desc}");
        }
        out.push_str("\n## Contents\n\n");
        if !self.toc.is_empty() {
            for entry in &self.toc {
                let indent = "  ".repeat(entry.depth.min(MAX_TOC_DEPTH));
                let _ = writeln!(out, "{indent}- {}", entry.title);
            }
        } else {
            for ch in &self.chapters {
                let _ = writeln!(out, "{}. {}", ch.number, ch.title);
            }
        }
        out
    }
}

/// One entry of the resolved chapter list: a display title and the index of the
/// spine chapter it renders.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedChapter {
    pub title: String,
    pub spine_index: usize,
}

/// Text content for the current chapter. `Unavailable` marks a chapter whose
/// bytes are missing or unextractable; navigation continues around it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChapterContent {
    Available { plain: String, markdown: String },
    Unavailable,
}

impl EpubBook {
    /// Resolve the ordered chapter list the reading surface presents: the book's
    /// own navigation (EPUB 3 nav / EPUB 2 NCX) entries whose paths resolve to
    /// spine chapters, deduplicated and ordered by spine position, falling back
    /// to spine chapters in reading order when navigation is missing or yields
    /// no resolvable entries.
    pub fn resolved_chapters(&self) -> Vec<ResolvedChapter> {
        let by_path: HashMap<&str, usize> = self
            .chapters
            .iter()
            .enumerate()
            .map(|(i, ch)| (ch.path.as_str(), i))
            .collect();
        let mut seen = HashSet::new();
        let mut resolved: Vec<ResolvedChapter> = Vec::new();
        for entry in &self.toc {
            if let Some(path) = entry.path.as_deref()
                && let Some(&spine_index) = by_path.get(path)
                && seen.insert(spine_index)
            {
                resolved.push(ResolvedChapter {
                    title: entry.title.clone(),
                    spine_index,
                });
            }
            if resolved.len() >= MAX_SPINE_ITEMS {
                break;
            }
        }
        resolved.sort_by_key(|ch| ch.spine_index);
        if resolved.is_empty() {
            resolved = self
                .chapters
                .iter()
                .enumerate()
                .map(|(spine_index, ch)| ResolvedChapter {
                    title: ch.title.clone(),
                    spine_index,
                })
                .collect();
        }
        resolved
    }
}

/// Previous chapter index within the resolved list, clamped at the start.
pub fn previous_chapter(current: usize, resolved: &[ResolvedChapter]) -> usize {
    current
        .saturating_sub(1)
        .min(resolved.len().saturating_sub(1))
}

/// Next chapter index within the resolved list, clamped at the end.
pub fn next_chapter(current: usize, resolved: &[ResolvedChapter]) -> usize {
    match resolved.len() {
        0 => 0,
        len => (current + 1).min(len - 1),
    }
}

/// Resolve the content for a chapter from its extracted bytes, tolerating a
/// missing or unextractable chapter file as an explicit unavailable state.
pub fn chapter_content(bytes: Option<&[u8]>) -> ChapterContent {
    let Some(bytes) = bytes else {
        return ChapterContent::Unavailable;
    };
    match extract_chapter(bytes) {
        Ok((plain, markdown)) => ChapterContent::Available { plain, markdown },
        Err(_) => ChapterContent::Unavailable,
    }
}

/// Normalize and validate an archive-relative EPUB path against zip-slip attacks.
/// Rejects absolute paths, backslashes, drive colons, control chars, NUL bytes,
/// percent-encoded traversal escapes, and paths escaping above archive root.
pub fn resolve_epub_path(base_dir: &str, raw_href: &str) -> Option<String> {
    let without_frag = raw_href.split(['#', '?']).next()?.trim();
    if without_frag.is_empty() {
        return None;
    }
    let decoded = percent_decode_utf8(without_frag)?;
    if decoded.is_empty()
        || decoded.len() > 1024
        || decoded.starts_with('/')
        || decoded.contains(['\\', ':', '\0'])
        || decoded.chars().any(char::is_control)
    {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    for seg in base_dir.split('/').filter(|s| !s.is_empty()) {
        if seg == ".." || seg == "." || seg.contains(['\\', ':', '\0']) {
            return None;
        }
        parts.push(seg);
    }
    for seg in decoded.split('/') {
        match seg {
            "" | "." => continue,
            ".." => {
                parts.pop()?;
            }
            other => {
                if other.chars().any(char::is_control) {
                    return None;
                }
                parts.push(other);
            }
        }
        if parts.len() > 32 {
            return None;
        }
    }
    if parts.is_empty() {
        return None;
    }
    let joined = parts.join("/");
    if joined.len() > 1024 {
        return None;
    }
    Some(joined)
}

fn percent_decode_utf8(input: &str) -> Option<String> {
    if !input.contains('%') {
        return Some(input.to_owned());
    }
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = hex_nibble(bytes[i + 1])?;
            let lo = hex_nibble(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn parent_dir(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

fn read_zip_part(
    zip: &mut ZipArchive<File>,
    enabled: &HashSet<&str>,
    name: &str,
) -> Option<Vec<u8>> {
    if !enabled.contains(name) {
        return None;
    }
    let entry = zip.by_name(name).ok()?;
    if entry.encrypted() || entry.size() > MAX_XML_PART_BYTES {
        return None;
    }
    let mut buf = Vec::new();
    entry
        .take(MAX_XML_PART_BYTES + 1)
        .read_to_end(&mut buf)
        .ok()?;
    (buf.len() as u64 <= MAX_XML_PART_BYTES).then_some(buf)
}

pub(super) fn is_epub_archive(
    extension: &str,
    zip: &mut ZipArchive<File>,
    enabled: &HashSet<&str>,
) -> bool {
    if extension.eq_ignore_ascii_case("epub") {
        return true;
    }
    if let Some(bytes) = read_zip_part(zip, enabled, "mimetype")
        && let Ok(text) = std::str::from_utf8(&bytes)
        && text.trim() == "application/epub+zip"
    {
        return true;
    }
    false
}

/// Parse EPUB container, OPF metadata/manifest/spine, and EPUB 3 Nav or EPUB 2 NCX TOC
/// using only entries already validated as safe & enabled by the archive index.
pub(super) fn parse_package(
    zip: &mut ZipArchive<File>,
    enabled: &HashSet<&str>,
    ordered_names: &[&str],
    cancelled: &AtomicBool,
) -> Result<EpubBook> {
    ensure!(!cancelled.load(Ordering::Relaxed), "Cancelled");
    let mut book = EpubBook::default();

    // 1. Locate OPF package document from META-INF/container.xml (or fallback to *.opf).
    let mut opf_path = None;
    if let Some(container_bytes) = read_zip_part(zip, enabled, "META-INF/container.xml")
        && let Ok(source) = prepare_xhtml_source(&container_bytes)
        && let Ok(xml) = parse_xml_str(&source)
    {
        for node in xml.descendants().filter(|n| n.is_element()) {
            if node.tag_name().name() == "rootfile"
                && let Some(raw_path) = node.attribute("full-path")
            {
                match resolve_epub_path("", raw_path) {
                    Some(safe_path) if enabled.contains(safe_path.as_str()) => {
                        opf_path = Some(safe_path);
                        break;
                    }
                    _ => book.unsafe_links += 1,
                }
            }
        }
    }
    if opf_path.is_none() {
        opf_path = ordered_names
            .iter()
            .copied()
            .find(|name| name.ends_with(".opf") && enabled.contains(*name))
            .map(str::to_owned);
    }

    let Some(opf_path) = opf_path else {
        populate_fallback_chapters(&mut book, ordered_names, enabled);
        return Ok(book);
    };
    book.opf_path = Some(opf_path.clone());
    let opf_dir = parent_dir(&opf_path).to_owned();

    // 2. Parse OPF metadata, manifest, and spine.
    let Some(opf_bytes) = read_zip_part(zip, enabled, &opf_path) else {
        populate_fallback_chapters(&mut book, ordered_names, enabled);
        return Ok(book);
    };
    let Ok(opf_source) = prepare_xhtml_source(&opf_bytes) else {
        populate_fallback_chapters(&mut book, ordered_names, enabled);
        return Ok(book);
    };
    let Ok(opf) = parse_xml_str(&opf_source) else {
        populate_fallback_chapters(&mut book, ordered_names, enabled);
        return Ok(book);
    };

    #[derive(Clone)]
    struct ManifestItem {
        path: String,
        media_type: String,
        is_nav: bool,
    }
    let mut manifest: HashMap<String, ManifestItem> = HashMap::new();
    let mut spine_idrefs: Vec<String> = Vec::new();
    let mut spine_toc_id: Option<String> = None;

    for node in opf.descendants().filter(|n| n.is_element()) {
        if cancelled.load(Ordering::Relaxed) {
            anyhow::bail!("Cancelled");
        }
        let name = node.tag_name().name();
        match name {
            "title" if book.title.is_none() => {
                if let Some(t) = clean_text_node(&node, 256) {
                    book.title = Some(t);
                }
            }
            "creator" if book.authors.len() < 16 => {
                if let Some(a) = clean_text_node(&node, 160)
                    && !book.authors.contains(&a)
                {
                    book.authors.push(a);
                }
            }
            "language" if book.language.is_none() => {
                book.language = clean_text_node(&node, 32);
            }
            "publisher" if book.publisher.is_none() => {
                book.publisher = clean_text_node(&node, 160);
            }
            "identifier" if book.identifier.is_none() => {
                book.identifier = clean_text_node(&node, 160);
            }
            "description" if book.description.is_none() => {
                book.description = clean_text_node(&node, 512);
            }
            "item" => {
                if let (Some(id), Some(href)) = (node.attribute("id"), node.attribute("href")) {
                    match resolve_epub_path(&opf_dir, href) {
                        Some(resolved) if enabled.contains(resolved.as_str()) => {
                            let media_type =
                                node.attribute("media-type").unwrap_or_default().to_owned();
                            let is_nav = node
                                .attribute("properties")
                                .is_some_and(|p| p.split_whitespace().any(|tok| tok == "nav"));
                            manifest.insert(
                                id.to_owned(),
                                ManifestItem {
                                    path: resolved,
                                    media_type,
                                    is_nav,
                                },
                            );
                        }
                        _ => book.unsafe_links += 1,
                    }
                }
            }
            "spine" => {
                if let Some(toc_id) = node.attribute("toc") {
                    spine_toc_id = Some(toc_id.to_owned());
                }
            }
            "itemref" if spine_idrefs.len() < MAX_SPINE_ITEMS => {
                if let Some(idref) = node.attribute("idref") {
                    spine_idrefs.push(idref.to_owned());
                }
            }
            _ => {}
        }
    }

    // 3. Parse Table of Contents: prefer EPUB 3 Nav document, fallback to EPUB 2 NCX.
    let nav_path = manifest
        .values()
        .find(|item| item.is_nav)
        .map(|item| item.path.clone());
    if let Some(nav_path) = nav_path
        && let Some(nav_bytes) = read_zip_part(zip, enabled, &nav_path)
    {
        parse_epub3_nav(&nav_bytes, parent_dir(&nav_path), enabled, &mut book);
    }
    if book.toc.is_empty() {
        let ncx_path = spine_toc_id
            .as_deref()
            .and_then(|id| manifest.get(id))
            .or_else(|| {
                manifest
                    .values()
                    .find(|item| item.media_type == "application/x-dtbncx+xml")
            })
            .map(|item| item.path.clone());
        if let Some(ncx_path) = ncx_path
            && let Some(ncx_bytes) = read_zip_part(zip, enabled, &ncx_path)
        {
            parse_epub2_ncx(&ncx_bytes, parent_dir(&ncx_path), enabled, &mut book);
        }
    }

    // 4. Build ordered spine chapters with titles from TOC (or filename fallback).
    let mut toc_titles: HashMap<&str, &str> = HashMap::new();
    for entry in &book.toc {
        if let Some(path) = entry.path.as_deref() {
            toc_titles.entry(path).or_insert(entry.title.as_str());
        }
    }
    let mut seen_chapters = HashSet::new();
    for idref in &spine_idrefs {
        if book.chapters.len() >= MAX_SPINE_ITEMS {
            break;
        }
        let Some(item) = manifest.get(idref) else {
            continue;
        };
        if !seen_chapters.insert(item.path.clone()) {
            continue;
        }
        let title = toc_titles
            .get(item.path.as_str())
            .map(|s| (*s).to_owned())
            .unwrap_or_else(|| fallback_chapter_title(&item.path));
        let number = book.chapters.len() + 1;
        book.chapters.push(EpubChapter {
            number,
            path: item.path.clone(),
            title,
        });
    }
    if book.chapters.is_empty() {
        populate_fallback_chapters(&mut book, ordered_names, enabled);
    }

    Ok(book)
}

fn populate_fallback_chapters(
    book: &mut EpubBook,
    ordered_names: &[&str],
    enabled: &HashSet<&str>,
) {
    for &name in ordered_names {
        if book.chapters.len() >= MAX_SPINE_ITEMS {
            break;
        }
        if enabled.contains(name)
            && (name.ends_with(".xhtml") || name.ends_with(".html") || name.ends_with(".htm"))
        {
            let number = book.chapters.len() + 1;
            book.chapters.push(EpubChapter {
                number,
                path: name.to_owned(),
                title: fallback_chapter_title(name),
            });
        }
    }
}

fn parse_epub3_nav(bytes: &[u8], nav_dir: &str, enabled: &HashSet<&str>, book: &mut EpubBook) {
    let Ok(source) = prepare_xhtml_source(bytes) else {
        return;
    };
    let Ok(doc) = parse_xml_str(&source) else {
        return;
    };
    let nav = doc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "nav")
        .find(|n| {
            n.attributes().any(|a| {
                a.name() == "type"
                    && a.value()
                        .split_whitespace()
                        .any(|tok| tok.eq_ignore_ascii_case("toc"))
            })
        })
        .or_else(|| {
            doc.descendants()
                .find(|n| n.is_element() && n.tag_name().name() == "nav")
        });
    let Some(nav) = nav else {
        return;
    };
    if let Some(ol) = nav
        .children()
        .find(|c| c.is_element() && matches!(c.tag_name().name(), "ol" | "ul"))
    {
        walk_nav_list(ol, 0, nav_dir, enabled, book);
    }
}

fn walk_nav_list(
    list: roxmltree::Node<'_, '_>,
    depth: usize,
    nav_dir: &str,
    enabled: &HashSet<&str>,
    book: &mut EpubBook,
) {
    if depth >= MAX_TOC_DEPTH || book.toc.len() >= MAX_TOC_ENTRIES {
        return;
    }
    for li in list
        .children()
        .filter(|c| c.is_element() && c.tag_name().name() == "li")
    {
        if book.toc.len() >= MAX_TOC_ENTRIES {
            break;
        }
        let link = li
            .children()
            .find(|c| c.is_element() && matches!(c.tag_name().name(), "a" | "span"));
        if let Some(node) = link {
            let title = collect_text(&node, 160);
            let path = if let Some(href) = node.attribute("href") {
                match resolve_epub_path(nav_dir, href) {
                    Some(resolved) if enabled.contains(resolved.as_str()) => Some(resolved),
                    _ => {
                        book.unsafe_links += 1;
                        None
                    }
                }
            } else {
                None
            };
            if !title.is_empty() {
                book.toc.push(TocEntry { depth, title, path });
            }
        }
        for nested in li
            .children()
            .filter(|c| c.is_element() && matches!(c.tag_name().name(), "ol" | "ul"))
        {
            walk_nav_list(nested, depth + 1, nav_dir, enabled, book);
        }
    }
}

fn parse_epub2_ncx(bytes: &[u8], ncx_dir: &str, enabled: &HashSet<&str>, book: &mut EpubBook) {
    let Ok(source) = prepare_xhtml_source(bytes) else {
        return;
    };
    let Ok(doc) = parse_xml_str(&source) else {
        return;
    };
    let Some(nav_map) = doc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "navMap")
    else {
        return;
    };
    walk_ncx_points(nav_map, 0, ncx_dir, enabled, book);
}

fn walk_ncx_points(
    parent: roxmltree::Node<'_, '_>,
    depth: usize,
    ncx_dir: &str,
    enabled: &HashSet<&str>,
    book: &mut EpubBook,
) {
    if depth >= MAX_TOC_DEPTH || book.toc.len() >= MAX_TOC_ENTRIES {
        return;
    }
    for point in parent
        .children()
        .filter(|c| c.is_element() && c.tag_name().name() == "navPoint")
    {
        if book.toc.len() >= MAX_TOC_ENTRIES {
            break;
        }
        let title = point
            .children()
            .find(|c| c.is_element() && c.tag_name().name() == "navLabel")
            .map(|label| collect_text(&label, 160))
            .unwrap_or_default();
        let path = point
            .children()
            .find(|c| c.is_element() && c.tag_name().name() == "content")
            .and_then(|c| c.attribute("src"))
            .and_then(|src| match resolve_epub_path(ncx_dir, src) {
                Some(resolved) if enabled.contains(resolved.as_str()) => Some(resolved),
                _ => {
                    book.unsafe_links += 1;
                    None
                }
            });
        if !title.is_empty() {
            book.toc.push(TocEntry { depth, title, path });
        }
        walk_ncx_points(point, depth + 1, ncx_dir, enabled, book);
    }
}

/// Extract clean reading text and a lightweight Markdown projection from an XHTML chapter.
pub fn extract_chapter(bytes: &[u8]) -> Result<(String, String)> {
    let source = prepare_xhtml_source(bytes)?;
    let doc = parse_xml_str(&source)?;
    let mut plain = String::new();
    let mut md = String::new();
    let root = doc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name().eq_ignore_ascii_case("body"))
        .unwrap_or_else(|| doc.root());

    for node in root.descendants().filter(|n| n.is_text()) {
        if node.ancestors().any(|p| {
            matches!(
                p.tag_name().name(),
                "head" | "script" | "style" | "svg" | "noscript"
            )
        }) {
            continue;
        }
        let Some(raw) = node.text() else {
            continue;
        };
        let t = raw.split_whitespace().collect::<Vec<_>>().join(" ");
        if t.is_empty() {
            continue;
        }
        let parent_tag = node.parent().map(|p| p.tag_name().name()).unwrap_or("");
        let heading_level = match parent_tag {
            "h1" => Some(1),
            "h2" => Some(2),
            "h3" => Some(3),
            "h4" => Some(4),
            "h5" => Some(5),
            "h6" => Some(6),
            _ => None,
        };
        if let Some(level) = heading_level {
            if !plain.is_empty() && !plain.ends_with("\n\n") {
                plain.push('\n');
            }
            plain.push_str(&t);
            plain.push_str("\n\n");

            if !md.is_empty() && !md.ends_with("\n\n") {
                md.push('\n');
            }
            let _ = writeln!(md, "{} {t}\n", "#".repeat(level));
        } else if parent_tag == "li" {
            plain.push_str("• ");
            plain.push_str(&t);
            plain.push('\n');

            md.push_str("- ");
            md.push_str(&t);
            md.push('\n');
        } else if matches!(parent_tag, "p" | "blockquote" | "div" | "pre" | "dt" | "dd") {
            plain.push_str(&t);
            plain.push_str("\n\n");

            if parent_tag == "blockquote" {
                md.push_str("> ");
            }
            md.push_str(&t);
            md.push_str("\n\n");
        } else {
            plain.push_str(&t);
            plain.push(' ');

            md.push_str(&t);
            md.push(' ');
        }
    }
    let plain = plain.trim().to_owned();
    let md = md.trim().to_owned();
    ensure!(!plain.is_empty(), "No readable text");
    Ok((format!("{plain}\n"), format!("{md}\n")))
}

pub(crate) fn prepare_xhtml_source(bytes: &[u8]) -> Result<String> {
    let raw = std::str::from_utf8(bytes)?;
    let stripped = strip_doctype(raw.strip_prefix('\u{feff}').unwrap_or(raw));
    if !stripped.contains('&') {
        return Ok(stripped);
    }
    Ok(stripped
        .replace("&nbsp;", "&#160;")
        .replace("&mdash;", "&#8212;")
        .replace("&ndash;", "&#8211;")
        .replace("&hellip;", "&#8230;")
        .replace("&rsquo;", "&#8217;")
        .replace("&lsquo;", "&#8216;")
        .replace("&rdquo;", "&#8221;")
        .replace("&ldquo;", "&#8220;")
        .replace("&copy;", "&#169;"))
}

fn strip_doctype(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<'
            && bytes
                .get(i..i + 9)
                .is_some_and(|w| w.eq_ignore_ascii_case(b"<!doctype"))
        {
            let mut j = i + 9;
            let mut bracket_depth = 0usize;
            while j < bytes.len() {
                match bytes[j] {
                    b'[' => bracket_depth += 1,
                    b']' => bracket_depth = bracket_depth.saturating_sub(1),
                    b'>' if bracket_depth == 0 => {
                        j += 1;
                        break;
                    }
                    _ => {}
                }
                j += 1;
            }
            i = j;
            continue;
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn parse_xml_str(source: &str) -> Result<roxmltree::Document<'_>> {
    Ok(roxmltree::Document::parse_with_options(
        source,
        roxmltree::ParsingOptions {
            nodes_limit: MAX_XML_NODES,
            ..Default::default()
        },
    )?)
}

fn clean_text_node(node: &roxmltree::Node<'_, '_>, max_chars: usize) -> Option<String> {
    let text = collect_text(node, max_chars);
    (!text.is_empty()).then_some(text)
}

fn collect_text(node: &roxmltree::Node<'_, '_>, max_chars: usize) -> String {
    let mut joined = String::new();
    for text in node
        .descendants()
        .filter(|n| n.is_text())
        .filter_map(|n| n.text())
    {
        for word in text.split_whitespace() {
            if !joined.is_empty() {
                joined.push(' ');
            }
            joined.push_str(word);
            if joined.chars().count() >= max_chars {
                return truncate_chars(&joined, max_chars);
            }
        }
    }
    truncate_chars(&joined, max_chars)
}

fn fallback_chapter_title(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rsplit_once('.')
        .map_or(name, |(stem, _)| stem)
        .replace(['_', '-'], " ")
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut out: String = s.chars().take(max_chars).collect();
    if out.len() < s.len() {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_epub_path_blocks_zip_slip_and_normalizes_valid_paths() {
        assert_eq!(
            resolve_epub_path("OEBPS", "Text/ch01.xhtml#sec1"),
            Some("OEBPS/Text/ch01.xhtml".into())
        );
        assert_eq!(
            resolve_epub_path("OEBPS/nav", "../Text/ch01.xhtml?x=1"),
            Some("OEBPS/Text/ch01.xhtml".into())
        );
        assert_eq!(
            resolve_epub_path("OEBPS", "My%20Chapter.xhtml"),
            Some("OEBPS/My Chapter.xhtml".into())
        );
        // Zip-slip escapes, encoded escapes, absolute paths, Windows drives, control chars.
        assert_eq!(resolve_epub_path("OEBPS", "../../etc/passwd"), None);
        assert_eq!(resolve_epub_path("OEBPS", "%2e%2e/%2e%2e/secret"), None);
        assert_eq!(resolve_epub_path("OEBPS", "/etc/passwd"), None);
        assert_eq!(resolve_epub_path("OEBPS", "C:\\Windows\\win.ini"), None);
        assert_eq!(resolve_epub_path("", "bad\\path.xhtml"), None);
        assert_eq!(resolve_epub_path("", "bad\x00name.xhtml"), None);
        assert_eq!(resolve_epub_path("", "#only-fragment"), None);
    }

    fn book_with_spine(paths: &[(&str, &str)]) -> EpubBook {
        let mut book = EpubBook::default();
        for (i, (title, path)) in paths.iter().enumerate() {
            book.chapters.push(EpubChapter {
                number: i + 1,
                path: (*path).to_owned(),
                title: (*title).to_owned(),
            });
        }
        book
    }

    #[test]
    fn resolve_chapter_list_prefers_navigation_entries_resolved_to_spine() {
        let mut book = book_with_spine(&[
            ("Intro", "OEBPS/text/intro.xhtml"),
            ("Cover", "OEBPS/text/cover.xhtml"),
            ("Finale", "OEBPS/text/finale.xhtml"),
        ]);
        book.toc = vec![
            TocEntry {
                depth: 0,
                title: "Cover".into(),
                path: Some("OEBPS/text/cover.xhtml".into()),
            },
            // Not in spine: must be dropped.
            TocEntry {
                depth: 1,
                title: "Ghost".into(),
                path: Some("OEBPS/text/ghost.xhtml".into()),
            },
            // No path: must be dropped.
            TocEntry {
                depth: 1,
                title: "Section".into(),
                path: None,
            },
            TocEntry {
                depth: 0,
                title: "Finale".into(),
                path: Some("OEBPS/text/finale.xhtml".into()),
            },
            // Duplicate of the first entry: must be deduplicated.
            TocEntry {
                depth: 1,
                title: "Cover again".into(),
                path: Some("OEBPS/text/cover.xhtml".into()),
            },
        ];
        let resolved = book.resolved_chapters();
        assert_eq!(
            resolved,
            vec![
                ResolvedChapter {
                    title: "Cover".into(),
                    spine_index: 1
                },
                ResolvedChapter {
                    title: "Finale".into(),
                    spine_index: 2
                },
            ]
        );
    }

    #[test]
    fn resolve_chapter_list_orders_navigation_entries_by_spine_position() {
        let mut book = book_with_spine(&[
            ("First", "c1.xhtml"),
            ("Second", "c2.xhtml"),
            ("Third", "c3.xhtml"),
        ]);
        book.toc = vec![
            TocEntry {
                depth: 0,
                title: "Third".into(),
                path: Some("c3.xhtml".into()),
            },
            TocEntry {
                depth: 0,
                title: "First".into(),
                path: Some("c1.xhtml".into()),
            },
        ];
        let resolved = book.resolved_chapters();
        assert_eq!(
            resolved,
            vec![
                ResolvedChapter {
                    title: "First".into(),
                    spine_index: 0
                },
                ResolvedChapter {
                    title: "Third".into(),
                    spine_index: 2
                },
            ]
        );
    }

    #[test]
    fn resolve_chapter_list_falls_back_to_spine_order_without_navigation() {
        let book = book_with_spine(&[("One", "c1.xhtml"), ("Two", "c2.xhtml")]);
        assert_eq!(
            book.resolved_chapters(),
            vec![
                ResolvedChapter {
                    title: "One".into(),
                    spine_index: 0
                },
                ResolvedChapter {
                    title: "Two".into(),
                    spine_index: 1
                },
            ]
        );
    }

    #[test]
    fn resolve_chapter_list_falls_back_when_navigation_yields_nothing_resolvable() {
        let mut book = book_with_spine(&[("One", "c1.xhtml"), ("Two", "c2.xhtml")]);
        book.toc = vec![
            TocEntry {
                depth: 0,
                title: "Ghost".into(),
                path: Some("elsewhere.xhtml".into()),
            },
            TocEntry {
                depth: 0,
                title: "Untethered".into(),
                path: None,
            },
        ];
        assert_eq!(
            book.resolved_chapters(),
            vec![
                ResolvedChapter {
                    title: "One".into(),
                    spine_index: 0
                },
                ResolvedChapter {
                    title: "Two".into(),
                    spine_index: 1
                },
            ]
        );
    }

    #[test]
    fn resolve_chapter_list_of_empty_book_is_empty() {
        assert!(EpubBook::default().resolved_chapters().is_empty());
    }

    #[test]
    fn chapter_navigation_clamps_at_both_ends() {
        let list = book_with_spine(&[
            ("One", "c1.xhtml"),
            ("Two", "c2.xhtml"),
            ("Three", "c3.xhtml"),
        ])
        .resolved_chapters();
        assert_eq!(previous_chapter(0, &list), 0);
        assert_eq!(next_chapter(2, &list), 2);
        assert_eq!(previous_chapter(2, &list), 1);
        assert_eq!(next_chapter(0, &list), 1);
    }

    #[test]
    fn chapter_navigation_never_panics_on_empty_or_single_chapter_books() {
        let empty: Vec<ResolvedChapter> = Vec::new();
        assert_eq!(next_chapter(0, &empty), 0);
        assert_eq!(previous_chapter(0, &empty), 0);
        let single = book_with_spine(&[("Only", "c1.xhtml")]).resolved_chapters();
        assert_eq!(next_chapter(0, &single), 0);
        assert_eq!(previous_chapter(0, &single), 0);
    }

    #[test]
    fn chapter_content_reports_unavailable_for_missing_or_unextractable_bytes() {
        assert_eq!(chapter_content(None), ChapterContent::Unavailable);
        assert_eq!(
            chapter_content(Some(b"not xhtml at all <<<".as_slice())),
            ChapterContent::Unavailable
        );
        let ok = extract_chapter(b"<html><body><p>Hi</p></body></html>").unwrap();
        assert_eq!(
            chapter_content(Some(b"<html><body><p>Hi</p></body></html>")),
            ChapterContent::Available {
                plain: ok.0,
                markdown: ok.1
            }
        );
    }

    #[test]
    fn extract_chapter_strips_scripts_and_decodes_xhtml_entities() {
        let html = br#"<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.1//EN" "http://www.w3.org/TR/xhtml11/DTD/xhtml11.dtd">
<html xmlns="http://www.w3.org/1999/xhtml">
<head><title>Ignored</title><style>p{color:red}</style></head>
<body>
  <h1>Chapter One</h1>
  <p>Hello&nbsp;world&mdash;welcome!</p>
  <script>alert("xss")</script>
  <ul><li>Point A</li><li>Point B</li></ul>
</body>
</html>"#;
        let (plain, md) = extract_chapter(html).unwrap();
        assert!(plain.contains("Chapter One"));
        assert!(plain.contains("Hello world\u{2014}welcome!"));
        assert!(plain.contains("• Point A"));
        assert!(!plain.contains("Ignored"));
        assert!(!plain.contains("alert"));
        assert!(md.contains("# Chapter One"));
        assert!(md.contains("- Point A"));
    }
}
