//! Pure-Rust EPUB 3 creation (#635). Every source (Markdown, HTML, DOCX/ODT
//! text model, plain text, FB2) becomes a list of XHTML [`Piece`]s, which are
//! split into chapters at headings and packaged.

use std::fmt::Write as _;
use std::io::{Cursor, Write as _};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, ensure};
use base64::Engine as _;
use zip::write::SimpleFileOptions;

use crate::document_text::{self, ListKind, Run};

pub const MAX_SOURCE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_IMAGE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_IMAGES_TOTAL: usize = 96 * 1024 * 1024;
const MAX_CHAPTERS: usize = 500;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Metadata {
    pub title: String,
    pub author: String,
    /// BCP 47 tag; blank means `en`.
    pub language: String,
}

/// An image file carried inside the book.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    /// File name under `OEBPS/images/`.
    pub name: String,
    pub media_type: &'static str,
    pub bytes: Vec<u8>,
}

impl Image {
    /// `None` when the bytes are not an image e-readers show.
    pub fn new(stem: &str, bytes: Vec<u8>) -> Option<Self> {
        let (ext, media_type) = image_type(&bytes)?;
        Some(Self {
            name: format!("{stem}.{ext}"),
            media_type,
            bytes,
        })
    }
}

/// Extension and media type from the image's magic bytes (or SVG markup).
pub fn image_type(bytes: &[u8]) -> Option<(&'static str, &'static str)> {
    Some(match bytes {
        [0x89, b'P', b'N', b'G', ..] => ("png", "image/png"),
        [0xff, 0xd8, 0xff, ..] => ("jpg", "image/jpeg"),
        [b'G', b'I', b'F', b'8', ..] => ("gif", "image/gif"),
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => ("webp", "image/webp"),
        _ => {
            let head = &bytes[..bytes.len().min(256)];
            if !head.windows(4).any(|w| w == b"<svg") {
                return None;
            }
            ("svg", "image/svg+xml")
        }
    })
}

/// One top-level block of the book, already escaped XHTML.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Piece {
    /// Level and title when the block is a heading.
    pub heading: Option<(u8, String)>,
    pub xhtml: String,
}

impl Piece {
    pub fn heading(level: u8, title: &str) -> Self {
        let level = level.clamp(1, 6);
        Self {
            heading: Some((level, title.trim().to_owned())),
            xhtml: format!("<h{level}>{}</h{level}>\n", escape(title.trim())),
        }
    }

    pub fn block(xhtml: impl Into<String>) -> Self {
        Self {
            heading: None,
            xhtml: xhtml.into(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Source {
    pub pieces: Vec<Piece>,
    pub images: Vec<Image>,
    /// What the source itself says; callers' choices override it.
    pub metadata: Metadata,
    pub cover: Option<Image>,
}

/// XML-escape, dropping characters XML cannot carry at all.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\t' | '\n' | '\r' => out.push(c),
            c if c < ' ' || matches!(c, '\u{fffe}' | '\u{ffff}') => {}
            c => out.push(c),
        }
    }
    out
}

/// Plain text: blank lines separate paragraphs, single breaks are kept.
pub fn text_source(text: &str) -> Source {
    let text = text.replace("\r\n", "\n");
    let pieces = text
        .split("\n\n")
        .map(|p| p.trim_matches('\n'))
        .filter(|p| !p.trim().is_empty())
        .map(|p| {
            let body = p.lines().map(escape).collect::<Vec<_>>().join("<br />\n");
            Piece::block(format!("<p>{body}</p>\n"))
        })
        .collect();
    Source {
        pieces,
        ..Source::default()
    }
}

/// A local picture referenced by a document, only from inside its folder.
fn local_image(folder: Option<&Path>, reference: &str) -> Option<Vec<u8>> {
    let folder = folder?.canonicalize().ok()?;
    let relative = url_decode(reference.split(['#', '?']).next()?);
    if relative.contains(':') || Path::new(&relative).is_absolute() {
        return None;
    }
    let path = folder.join(relative).canonicalize().ok()?;
    if !path.starts_with(&folder) || std::fs::metadata(&path).ok()?.len() > MAX_IMAGE_BYTES {
        return None;
    }
    std::fs::read(path).ok()
}

fn url_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes
            .get(i + 1..i + 3)
            .filter(|_| bytes[i] == b'%')
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match hex {
            Some(byte) => {
                out.push(byte);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Markdown, with pictures under `folder` carried into the book. Raw HTML in
/// the source shows as text.
pub fn markdown_source(text: &str, folder: Option<&Path>) -> Source {
    use pulldown_cmark::{CowStr, Event, Options, Parser, Tag, TagEnd};
    let (skip, _) = crate::markdown::scan_front_matter(text);
    let mut source = Source::default();
    let mut block: Vec<Event> = Vec::new();
    let mut depth = 0usize;
    let mut total = 0usize;
    // Set while an image that cannot be carried is reduced to its alt text.
    let mut dropped = 0usize;
    let events = Parser::new_ext(
        &text[skip..],
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS,
    );
    for event in events {
        let event = match event {
            Event::Html(t) | Event::InlineHtml(t) => Event::Text(t),
            Event::Start(Tag::Image {
                link_type,
                dest_url,
                title,
                id,
            }) => {
                let image = local_image(folder, &dest_url)
                    .filter(|bytes| total + bytes.len() <= MAX_IMAGES_TOTAL)
                    .and_then(|bytes| {
                        Image::new(&format!("image-{}", source.images.len() + 1), bytes)
                    });
                let Some(image) = image else {
                    dropped += 1;
                    continue;
                };
                total += image.bytes.len();
                let dest_url = CowStr::from(format!("images/{}", image.name));
                source.images.push(image);
                Event::Start(Tag::Image {
                    link_type,
                    dest_url,
                    title,
                    id,
                })
            }
            Event::End(TagEnd::Image) if dropped > 0 => {
                dropped -= 1;
                continue;
            }
            other => other,
        };
        match &event {
            Event::Start(_) => depth += 1,
            Event::End(_) => depth -= 1,
            _ => {}
        }
        block.push(event);
        if depth == 0 {
            let heading = match block.first() {
                Some(Event::Start(Tag::Heading { level, .. })) => {
                    let title: String = block
                        .iter()
                        .filter_map(|e| match e {
                            Event::Text(t) | Event::Code(t) => Some(t.as_ref()),
                            _ => None,
                        })
                        .collect();
                    Some((*level as u8, title.trim().to_owned()))
                }
                _ => None,
            };
            let mut xhtml = String::new();
            pulldown_cmark::html::push_html(&mut xhtml, block.drain(..));
            xhtml.retain(|c| c >= ' ' || matches!(c, '\t' | '\n' | '\r'));
            source.pieces.push(Piece { heading, xhtml });
        }
    }
    source
}

/// HTML, reduced to its readable structure.
pub fn html_source(html: &str, folder: Option<&Path>) -> Source {
    let mut source = markdown_source(&crate::html::to_markdown(html), folder);
    if let Some(title) = html_title(html) {
        source.metadata.title = title;
    }
    source
}

fn html_title(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let start = lower.find("<title>")? + "<title>".len();
    let end = start + lower[start..].find("</title>")?;
    let title = crate::html::to_plain_text(&html[start..end]);
    Some(title.trim().to_owned()).filter(|t| !t.is_empty())
}

fn runs_xhtml(runs: &[Run]) -> String {
    let mut out = String::new();
    for run in runs {
        let mut value = escape(run.as_text()).replace('\n', "<br />");
        let style = run.style();
        for (on, tag) in [
            (style.bold, "strong"),
            (style.italic, "em"),
            (style.underline, "u"),
            (style.strikethrough, "s"),
        ] {
            if on {
                value = format!("<{tag}>{value}</{tag}>");
            }
        }
        out.push_str(&value);
    }
    out
}

/// The shared DOCX/ODT text model. Embedded pictures are not part of it.
pub fn document_source(document: &document_text::Document) -> Source {
    use document_text::Block;
    let mut source = Source::default();
    // Open list tags, one per depth.
    let mut lists: Vec<&str> = Vec::new();
    let mut list_html = String::new();
    let close = |lists: &mut Vec<&str>, html: &mut String, keep: usize| {
        while lists.len() > keep {
            let tag = lists.pop().unwrap_or("ul");
            let _ = write!(html, "</li></{tag}>");
        }
    };
    for block in &document.blocks {
        if let Block::Paragraph(p) = block
            && let Some(mark) = p.list
        {
            let tag = if matches!(mark.kind, ListKind::Ordered) {
                "ol"
            } else {
                "ul"
            };
            let depth = usize::from(mark.depth) + 1;
            close(&mut lists, &mut list_html, depth);
            if lists.len() == depth && lists.last() != Some(&tag) {
                close(&mut lists, &mut list_html, depth - 1);
            }
            if lists.len() == depth {
                list_html.push_str("</li><li>");
            }
            while lists.len() < depth {
                let _ = write!(list_html, "<{tag}><li>");
                lists.push(tag);
            }
            list_html.push_str(&runs_xhtml(&p.runs));
            continue;
        }
        close(&mut lists, &mut list_html, 0);
        if !list_html.is_empty() {
            source
                .pieces
                .push(Piece::block(std::mem::take(&mut list_html)));
        }
        match block {
            Block::Heading { level, runs, .. } => {
                let level = (*level).clamp(1, 6);
                let title: String = runs.iter().map(Run::as_text).collect();
                source.pieces.push(Piece {
                    heading: Some((level, title.trim().to_owned())),
                    xhtml: format!("<h{level}>{}</h{level}>\n", runs_xhtml(runs)),
                });
            }
            Block::Paragraph(p) if !p.runs.is_empty() => source
                .pieces
                .push(Piece::block(format!("<p>{}</p>\n", runs_xhtml(&p.runs)))),
            Block::Table { rows, .. } => {
                let mut html = String::from("<table>\n");
                for row in rows {
                    html.push_str("<tr>");
                    for cell in row {
                        let text: Vec<_> = cell
                            .paragraphs
                            .iter()
                            .map(|p| runs_xhtml(&p.runs))
                            .collect();
                        let _ = write!(html, "<td>{}</td>", text.join("<br />"));
                    }
                    html.push_str("</tr>\n");
                }
                html.push_str("</table>\n");
                source.pieces.push(Piece::block(html));
            }
            _ => {}
        }
    }
    close(&mut lists, &mut list_html, 0);
    if !list_html.is_empty() {
        source.pieces.push(Piece::block(list_html));
    }
    source
}

/// The DOCX parser lives in the app crate, which registers it here.
pub type DocxReader = fn(&Path) -> Result<document_text::Document, String>;

static DOCX_READER: std::sync::OnceLock<DocxReader> = std::sync::OnceLock::new();

pub fn set_docx_reader(reader: DocxReader) {
    let _ = DOCX_READER.set(reader);
}

/// Read a Markdown, HTML, DOCX, ODT, FictionBook or plain-text file.
pub fn read_source(path: &Path, draft: Option<&str>) -> Result<Source> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let bytes = match draft {
        Some(text) => text.as_bytes().to_vec(),
        None => {
            ensure!(
                std::fs::metadata(path)?.len() <= MAX_SOURCE_BYTES,
                "File is too large to make an EPUB from"
            );
            std::fs::read(path)?
        }
    };
    let text = || String::from_utf8_lossy(&bytes);
    let folder: Option<PathBuf> = path.parent().map(Path::to_path_buf);
    Ok(match ext.as_str() {
        "md" | "markdown" => markdown_source(&text(), folder.as_deref()),
        "html" | "htm" | "xhtml" => html_source(&text(), folder.as_deref()),
        "odt" => document_source(&crate::odt::read_odt(&bytes)?.model),
        "docx" => {
            let read = DOCX_READER
                .get()
                .context("DOCX needs the document reader")?;
            document_source(&read(path).map_err(anyhow::Error::msg)?)
        }
        "fb2" => crate::fb2::parse(&bytes)?,
        _ => text_source(&text()),
    })
}

struct Chapter<'a> {
    title: String,
    pieces: Vec<&'a Piece>,
}

/// Split at level-1 headings, or at levels 1 and 2 when there are fewer than
/// two level-1 headings.
fn chapters<'a>(pieces: &'a [Piece], book_title: &str) -> Vec<Chapter<'a>> {
    let tops = pieces
        .iter()
        .filter(|p| matches!(p.heading, Some((1, _))))
        .count();
    let deepest = if tops >= 2 { 1 } else { 2 };
    let mut chapters: Vec<Chapter> = Vec::new();
    for piece in pieces {
        let start = piece
            .heading
            .as_ref()
            .filter(|(level, _)| *level <= deepest);
        if (start.is_some() && chapters.len() < MAX_CHAPTERS) || chapters.is_empty() {
            let title = start
                .map(|(_, title)| title.clone())
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| book_title.to_owned());
            chapters.push(Chapter {
                title,
                pieces: Vec::new(),
            });
        }
        if let Some(chapter) = chapters.last_mut() {
            chapter.pieces.push(piece);
        }
    }
    chapters
}

fn page(title: &str, language: &str, body: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE html>\n\
<html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\" xml:lang=\"{language}\" lang=\"{language}\">\n\
<head><meta charset=\"UTF-8\" /><title>{}</title></head>\n<body>\n{body}</body>\n</html>\n",
        escape(title)
    )
}

fn identifier() -> Result<String> {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("No randomness: {e}"))?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let hex: String = b.iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!(
        "urn:uuid:{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}

fn modified() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    chrono::DateTime::from_timestamp(secs, 0)
        .unwrap_or_default()
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string()
}

/// Package `source` as EPUB 3 bytes. Non-blank fields of `choices` and a
/// given `cover` override what the source carries.
pub fn write_epub(source: &Source, choices: &Metadata, cover: Option<&Image>) -> Result<Vec<u8>> {
    ensure!(
        !source.pieces.is_empty(),
        "Nothing to make a book from: the source is empty"
    );
    let pick = |a: &str, b: &str, fallback: &str| {
        [a.trim(), b.trim(), fallback]
            .into_iter()
            .find(|v| !v.is_empty())
            .unwrap_or(fallback)
            .to_owned()
    };
    let title = pick(&choices.title, &source.metadata.title, "Untitled");
    let author = pick(&choices.author, &source.metadata.author, "");
    let language = escape(&pick(&choices.language, &source.metadata.language, "en"));
    let cover = cover.or(source.cover.as_ref()).map(|cover| Image {
        name: format!("cover.{}", cover.name.rsplit('.').next().unwrap_or("img")),
        ..cover.clone()
    });
    let chapters = chapters(&source.pieces, &title);

    let mut manifest = String::from(
        "<item id=\"nav\" href=\"nav.xhtml\" media-type=\"application/xhtml+xml\" properties=\"nav\" />\n",
    );
    let mut spine = String::new();
    let mut nav = String::new();
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    if let Some(cover) = &cover {
        let _ = writeln!(
            manifest,
            "<item id=\"cover-image\" href=\"images/{}\" media-type=\"{}\" properties=\"cover-image\" />\n\
<item id=\"cover\" href=\"cover.xhtml\" media-type=\"application/xhtml+xml\" />",
            cover.name, cover.media_type
        );
        spine.push_str("<itemref idref=\"cover\" />\n");
        nav.push_str("<li><a href=\"cover.xhtml\">Cover</a></li>\n");
        let body = format!(
            "<div><img src=\"images/{}\" alt=\"Cover\" style=\"max-width:100%\" /></div>\n",
            cover.name
        );
        files.push((
            "OEBPS/cover.xhtml".into(),
            page("Cover", &language, &body).into_bytes(),
        ));
        files.push((format!("OEBPS/images/{}", cover.name), cover.bytes.clone()));
    }
    for (index, chapter) in chapters.iter().enumerate() {
        let number = index + 1;
        let name = format!("chapter-{number:03}.xhtml");
        let _ = writeln!(
            manifest,
            "<item id=\"ch{number}\" href=\"{name}\" media-type=\"application/xhtml+xml\" />"
        );
        let _ = writeln!(spine, "<itemref idref=\"ch{number}\" />");
        let _ = writeln!(
            nav,
            "<li><a href=\"{name}\">{}</a></li>",
            escape(&chapter.title)
        );
        let body: String = chapter.pieces.iter().map(|p| p.xhtml.as_str()).collect();
        files.push((
            format!("OEBPS/{name}"),
            page(&chapter.title, &language, &body).into_bytes(),
        ));
    }
    for (index, image) in source.images.iter().enumerate() {
        let _ = writeln!(
            manifest,
            "<item id=\"img{index}\" href=\"images/{}\" media-type=\"{}\" />",
            image.name, image.media_type
        );
        files.push((format!("OEBPS/images/{}", image.name), image.bytes.clone()));
    }
    let nav = format!("<nav epub:type=\"toc\"><h1>Contents</h1>\n<ol>\n{nav}</ol>\n</nav>\n");
    files.push((
        "OEBPS/nav.xhtml".into(),
        page("Contents", &language, &nav).into_bytes(),
    ));
    let creator = if author.is_empty() {
        String::new()
    } else {
        format!("<dc:creator>{}</dc:creator>\n", escape(&author))
    };
    let cover_meta = if cover.is_some() {
        "<meta name=\"cover\" content=\"cover-image\" />\n"
    } else {
        ""
    };
    let opf = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<package xmlns=\"http://www.idpf.org/2007/opf\" version=\"3.0\" unique-identifier=\"book-id\">\n\
<metadata xmlns:dc=\"http://purl.org/dc/elements/1.1/\">\n\
<dc:identifier id=\"book-id\">{}</dc:identifier>\n<dc:title>{}</dc:title>\n{creator}<dc:language>{language}</dc:language>\n\
<meta property=\"dcterms:modified\">{}</meta>\n{cover_meta}</metadata>\n\
<manifest>\n{manifest}</manifest>\n<spine>\n{spine}</spine>\n</package>\n",
        identifier()?,
        escape(&title),
        modified()
    );

    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let stored = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let deflated =
        SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    // OCF: `mimetype` is first and uncompressed.
    zip.start_file("mimetype", stored)?;
    zip.write_all(b"application/epub+zip")?;
    zip.start_file("META-INF/container.xml", deflated)?;
    zip.write_all(
        b"<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<container version=\"1.0\" xmlns=\"urn:oasis:names:tc:opendocument:xmlns:container\">\n<rootfiles><rootfile full-path=\"OEBPS/content.opf\" media-type=\"application/oebps-package+xml\" /></rootfiles>\n</container>\n",
    )?;
    zip.start_file("OEBPS/content.opf", deflated)?;
    zip.write_all(opf.as_bytes())?;
    for (name, bytes) in files {
        zip.start_file(name, deflated)?;
        zip.write_all(&bytes)?;
    }
    Ok(zip.finish()?.into_inner())
}

/// The cover picture the user picked.
pub fn read_cover(path: &Path) -> Result<Image> {
    ensure!(
        std::fs::metadata(path)?.len() <= MAX_IMAGE_BYTES,
        "Cover image is over 16 MiB"
    );
    Image::new("cover", std::fs::read(path)?)
        .ok_or_else(|| anyhow::anyhow!("Cover must be a PNG, JPEG, GIF, WebP or SVG image"))
}

/// A `data:` URI for self-contained HTML.
pub(crate) fn data_uri(media_type: &str, bytes: &[u8]) -> String {
    format!(
        "data:{media_type};base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    )
}

#[cfg(test)]
mod tests;
