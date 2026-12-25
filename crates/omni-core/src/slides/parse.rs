use super::*;
use roxmltree::{Document, Node, ParsingOptions};
use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use zip::ZipArchive;

const MAX_XML_NODES: u32 = 500_000;
const MAX_TEXT_BYTES: usize = 8 * 1024 * 1024;
const MAX_REPEATED_SPACES: usize = 1_000;
const MAX_THUMBNAIL_BYTES: u64 = 8 * 1024 * 1024;

pub(super) fn open(path: &Path) -> Result<ZipArchive<File>, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    let length = file.metadata().map_err(|e| e.to_string())?.len();
    if length > MAX_FILE_BYTES {
        return Err("Presentations over 512 MB are not supported".into());
    }
    let mut head = [0; 8];
    (&file).read(&mut head).map_err(|e| e.to_string())?;
    if head.starts_with(&[0xD0, 0xCF, 0x11, 0xE0]) {
        return Err("Password-protected or legacy binary presentation".into());
    }
    let zip = ZipArchive::new(file).map_err(|e| format!("Not a presentation package: {e}"))?;
    if zip.len() > MAX_ENTRIES {
        return Err("The package has too many entries".into());
    }
    Ok(zip)
}

/// Inflates parts under the per-part and whole-package caps.
struct Package {
    zip: ZipArchive<File>,
    budget: u64,
    text: usize,
}

impl Package {
    fn part(&mut self, name: &str) -> Result<Option<String>, String> {
        let Ok(entry) = self.zip.by_name(name) else {
            return Ok(None);
        };
        let cap = MAX_XML_BYTES.min(self.budget);
        let mut text = String::new();
        entry
            .take(cap + 1)
            .read_to_string(&mut text)
            .map_err(|e| format!("Unreadable {name}: {e}"))?;
        if text.len() as u64 > cap {
            return Err(format!("{name} is larger than the safety limit"));
        }
        self.budget -= text.len() as u64;
        Ok(Some(text))
    }

    /// A paragraph, counted against the deck-wide text cap.
    fn keep(&mut self, into: &mut Vec<String>, paragraph: String) -> Result<(), String> {
        let paragraph = paragraph.trim();
        if paragraph.is_empty() {
            return Ok(());
        }
        self.text += paragraph.len();
        if self.text > MAX_TEXT_BYTES {
            return Err("The presentation holds more text than the safety limit".into());
        }
        into.push(paragraph.to_owned());
        Ok(())
    }
}

fn xml(text: &str) -> Result<Document<'_>, String> {
    let options = ParsingOptions {
        nodes_limit: MAX_XML_NODES,
        ..Default::default()
    };
    Document::parse_with_options(text, options).map_err(|e| format!("Invalid XML: {e}"))
}

/// Attribute by local name, whatever its namespace prefix.
fn attr<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    node.attributes()
        .find(|a| a.name() == name)
        .map(|a| a.value())
}

fn is(node: Node<'_, '_>, name: &str) -> bool {
    node.is_element() && node.tag_name().name() == name
}

pub fn read_deck(path: &Path) -> Result<Deck, String> {
    let zip = open(path)?;
    let mut package = Package {
        zip,
        budget: MAX_TOTAL_XML_BYTES,
        text: 0,
    };
    if package.zip.index_for_name("ppt/presentation.xml").is_some() {
        read_pptx(&mut package)
    } else if package.zip.index_for_name("content.xml").is_some() {
        read_odp(&mut package)
    } else {
        Err("The package holds no presentation".into())
    }
}

fn media_entries(package: &mut Package, folders: &[&str]) -> Result<Vec<MediaEntry>, String> {
    let mut media = Vec::new();
    for index in 0..package.zip.len() {
        let entry = package.zip.by_index_raw(index).map_err(|e| e.to_string())?;
        let name = entry.name();
        if !entry.is_dir() && folders.iter().any(|folder| name.starts_with(folder)) {
            media.push(MediaEntry {
                name: name.to_owned(),
                size: entry.size(),
            });
        }
    }
    Ok(media)
}

/// `Id -> (type, resolved member name)` of the part's internal relationships.
fn relationships(
    package: &mut Package,
    part: &str,
) -> Result<HashMap<String, (String, String)>, String> {
    let (folder, file) = part.rsplit_once('/').unwrap_or(("", part));
    let Some(text) = package.part(&format!("{folder}/_rels/{file}.rels"))? else {
        return Ok(HashMap::new());
    };
    let doc = xml(&text)?;
    Ok(doc
        .descendants()
        .filter(|n| is(*n, "Relationship") && attr(*n, "TargetMode") != Some("External"))
        .filter_map(|n| {
            let target = resolve(folder, attr(n, "Target")?);
            Some((
                attr(n, "Id")?.to_owned(),
                (attr(n, "Type").unwrap_or_default().to_owned(), target),
            ))
        })
        .collect())
}

/// A relationship target relative to `folder`, as a member name.
fn resolve(folder: &str, target: &str) -> String {
    let mut parts: Vec<&str> = if target.starts_with('/') {
        Vec::new()
    } else {
        folder.split('/').collect()
    };
    for part in target.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    parts.join("/")
}

fn read_pptx(package: &mut Package) -> Result<Deck, String> {
    const MAIN: &str = "ppt/presentation.xml";
    let text = package.part(MAIN)?.ok_or("Missing presentation part")?;
    let rels = relationships(package, MAIN)?;
    let doc = xml(&text)?;
    let order: Vec<String> = doc
        .descendants()
        .filter(|n| is(*n, "sldId"))
        .filter_map(|n| {
            // `r:id`, not the numeric `id` beside it.
            let id = n
                .attributes()
                .find(|a| a.name() == "id" && a.namespace().is_some())?;
            rels.get(id.value()).map(|(_, part)| part.clone())
        })
        .collect();
    let truncated = order.len() > MAX_SLIDES;
    let mut slides = Vec::new();
    for part in order.into_iter().take(MAX_SLIDES) {
        slides.push(read_pptx_slide(package, &part)?);
    }
    Ok(Deck {
        format: DeckFormat::Pptx,
        slides,
        media: media_entries(package, &["ppt/media/"])?,
        truncated,
    })
}

/// Elements matching `wanted`, skipping any nested inside an earlier match, so
/// crafted nesting is neither read twice nor walked quadratically.
fn outermost<'a, 'i>(
    node: Node<'a, 'i>,
    wanted: impl Fn(Node<'a, 'i>) -> bool,
) -> impl Iterator<Item = Node<'a, 'i>> {
    let mut end = 0;
    node.descendants().filter(move |&n| {
        let found = n.range().start >= end && wanted(n);
        if found {
            end = n.range().end;
        }
        found
    })
}

/// The placeholder type of the shape holding `node`, if it is a placeholder.
fn placeholder<'a>(shape: Node<'a, '_>) -> Option<&'a str> {
    shape
        .descendants()
        .find(|n| is(*n, "ph"))
        .map(|n| attr(n, "type").unwrap_or("body"))
}

fn drawing_paragraph(paragraph: Node<'_, '_>) -> String {
    let mut out = String::new();
    for node in paragraph.descendants() {
        if is(node, "t") {
            out.push_str(node.text().unwrap_or_default());
        } else if is(node, "br") {
            out.push('\n');
        } else if is(node, "tab") && node.parent().is_some_and(|p| !is(p, "tabLst")) {
            out.push('\t');
        }
    }
    out
}

fn read_pptx_slide(package: &mut Package, part: &str) -> Result<Slide, String> {
    let text = package
        .part(part)?
        .ok_or_else(|| format!("Missing slide part {part}"))?;
    let rels = relationships(package, part)?;
    let doc = xml(&text)?;
    let mut slide = Slide {
        hidden: matches!(attr(doc.root_element(), "show"), Some("0" | "false")),
        ..Default::default()
    };
    let mut media: Vec<&str> = rels
        .values()
        .filter(|(kind, _)| {
            ["/image", "/video", "/audio", "/media"]
                .iter()
                .any(|end| kind.ends_with(end))
        })
        .map(|(_, target)| target.as_str())
        .collect();
    // A video is listed once as `video` and once as `media`.
    media.sort_unstable();
    media.dedup();
    slide.media = media.len();
    // Shapes and table frames; groups are walked through.
    let mut title = Vec::new();
    for shape in outermost(doc.root(), |n| is(n, "sp") || is(n, "graphicFrame")) {
        let kind = placeholder(shape);
        if matches!(kind, Some("sldNum" | "dt" | "ftr" | "hdr")) {
            continue;
        }
        let into = if matches!(kind, Some("title" | "ctrTitle")) {
            &mut title
        } else {
            &mut slide.body
        };
        for paragraph in outermost(shape, |n| is(n, "p")) {
            package.keep(into, drawing_paragraph(paragraph))?;
        }
    }
    slide.title = title.join(" ");
    let notes = rels
        .values()
        .find(|(kind, _)| kind.ends_with("/notesSlide"))
        .map(|(_, target)| target.clone());
    if let Some(notes) = notes
        && let Some(text) = package.part(&notes)?
    {
        let doc = xml(&text)?;
        for shape in outermost(doc.root(), |n| is(n, "sp")) {
            if placeholder(shape) != Some("body") {
                continue;
            }
            for paragraph in outermost(shape, |n| is(n, "p")) {
                package.keep(&mut slide.notes, drawing_paragraph(paragraph))?;
            }
        }
    }
    Ok(slide)
}

fn is_odf_paragraph(node: Node<'_, '_>) -> bool {
    is(node, "p") || is(node, "h")
}

fn odf_paragraph(paragraph: Node<'_, '_>) -> String {
    let mut out = String::new();
    for node in paragraph.descendants() {
        if node.is_text() {
            out.push_str(node.text().unwrap_or_default());
        } else if is(node, "s") {
            let count = attr(node, "c").and_then(|c| c.parse().ok()).unwrap_or(1);
            out.extend(std::iter::repeat_n(' ', count.min(MAX_REPEATED_SPACES)));
        } else if is(node, "tab") {
            out.push('\t');
        } else if is(node, "line-break") {
            out.push('\n');
        }
    }
    out
}

/// Outermost paragraphs under `node`.
fn odf_paragraphs<'a, 'i>(node: Node<'a, 'i>) -> impl Iterator<Item = Node<'a, 'i>> {
    node.descendants().filter(move |n| {
        is_odf_paragraph(*n)
            && !n
                .ancestors()
                .skip(1)
                .take_while(|a| *a != node)
                .any(is_odf_paragraph)
    })
}

fn read_odp(package: &mut Package) -> Result<Deck, String> {
    let text = package.part("content.xml")?.ok_or("Missing content.xml")?;
    let doc = xml(&text)?;
    let body = doc
        .descendants()
        .find(|n| is(*n, "presentation"))
        .ok_or("The document is not a presentation")?;
    let mut slides = Vec::new();
    let mut truncated = false;
    for page in body.children().filter(|n| is(*n, "page")) {
        if slides.len() == MAX_SLIDES {
            truncated = true;
            break;
        }
        let mut slide = Slide::default();
        for shape in page.children().filter(|n| n.is_element()) {
            if is(shape, "notes") {
                // The notes page also holds a thumbnail and page furniture.
                for frame in shape.children().filter(|n| is(*n, "frame")) {
                    if matches!(attr(frame, "class"), None | Some("notes")) {
                        for paragraph in odf_paragraphs(frame) {
                            package.keep(&mut slide.notes, odf_paragraph(paragraph))?;
                        }
                    }
                }
                continue;
            }
            slide.media += shape
                .descendants()
                .filter(|n| is(*n, "image") || is(*n, "plugin"))
                .filter(|n| attr(*n, "href").is_some())
                .count();
            match attr(shape, "class") {
                Some("page-number" | "date-time" | "footer" | "header") => {}
                Some("title") => {
                    let mut lines = Vec::new();
                    for paragraph in odf_paragraphs(shape) {
                        package.keep(&mut lines, odf_paragraph(paragraph))?;
                    }
                    slide.title = lines.join(" ");
                }
                _ => {
                    for paragraph in odf_paragraphs(shape) {
                        package.keep(&mut slide.body, odf_paragraph(paragraph))?;
                    }
                }
            }
        }
        slides.push(slide);
    }
    Ok(Deck {
        format: DeckFormat::Odp,
        slides,
        media: media_entries(package, &["Pictures/", "Media/", "media/"])?,
        truncated,
    })
}

/// The preview picture the authoring app stored in the package, if any.
pub fn embedded_thumbnail(path: &Path) -> Option<Vec<u8>> {
    let mut zip = open(path).ok()?;
    [
        "docProps/thumbnail.jpeg",
        "Thumbnails/thumbnail.png",
        "preview.jpg",
        "QuickLook/Thumbnail.jpg",
    ]
    .iter()
    .find_map(|name| {
        let mut bytes = Vec::new();
        zip.by_name(name)
            .ok()?
            .take(MAX_THUMBNAIL_BYTES)
            .read_to_end(&mut bytes)
            .ok()?;
        Some(bytes)
    })
}
