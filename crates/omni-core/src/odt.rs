//! OpenDocument Text (`.odt`) reader, writer, and save-honesty classifier,
//! all pure and GPUI-free. Maps ODT body content (headings, paragraphs,
//! styled spans, lists, bounded tables) into the shared document-text
//! model; features outside the bounded model surface as structured
//! omission notices and refuse to save, never dropping silently. Saves
//! patch only the changed paragraphs of `content.xml` (see `odt_patch`) and
//! copy every other package member byte-for-byte.

use std::fs::{self, File};
use std::io::Read as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub use crate::document_text::SaveVerdict;
use crate::document_text::{
    Align, Block, Cell, Document, Emphasis, ListKind, ListMark, Paragraph, Run, RunStyle, Source,
    merge_runs, parse_color, preserves, storable_text,
};
use anyhow::{Context, Result, ensure};

/// Zip `mimetype` member value identifying an OpenDocument Text package.
pub const ODT_MIMETYPE: &str = "application/vnd.oasis.opendocument.text";

const CONTENT_XML: &str = "content.xml";
const STYLES_XML: &str = "styles.xml";
const MIMETYPE_XML: &str = "mimetype";

pub(crate) const NS_OFFICE: &str = "urn:oasis:names:tc:opendocument:xmlns:office:1.0";
pub(crate) const NS_TEXT: &str = "urn:oasis:names:tc:opendocument:xmlns:text:1.0";
pub(crate) const NS_STYLE: &str = "urn:oasis:names:tc:opendocument:xmlns:style:1.0";
pub(crate) const NS_FO: &str = "urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0";
pub(crate) const NS_TABLE: &str = "urn:oasis:names:tc:opendocument:xmlns:table:1.0";
pub(crate) const NS_DRAW: &str = "urn:oasis:names:tc:opendocument:xmlns:drawing:1.0";
pub(crate) const NS_SVG: &str = "urn:oasis:names:tc:opendocument:xmlns:svg-compatible:1.0";
pub(crate) const NS_XLINK: &str = "http://www.w3.org/1999/xlink";

/// Deepest list nesting the model preserves; deeper input clamps here.
use crate::document_text::MAX_LIST_DEPTH;

/// An ODT document mapped into the shared model plus the structured
/// omission notices for every feature outside the bounded model, in
/// first-seen order, deduplicated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OdtDocument {
    pub model: Document,
    pub omissions: Vec<String>,
    /// Source indices of the runs and pictures the document hides. They stay
    /// in the model, so a save keeps them; print output leaves them out.
    pub hidden: std::collections::HashSet<usize>,
    /// Emphasis named styles add, by the source index of the runs they reach.
    /// The model leaves it out, so a save never writes it into the text.
    pub styled: std::collections::HashMap<usize, Emphasis>,
}

/// Classifies whether a save would honestly preserve the document. Any
/// omission means content would drop on a save, so the document refuses.
pub fn save_verdict(doc: &OdtDocument) -> SaveVerdict {
    SaveVerdict::from_omissions(&doc.omissions)
}

/// Reads an ODT package's `content.xml` into the shared document-text
/// model. The package must carry the OpenDocument Text `mimetype` member.
pub fn read_odt(bytes: &[u8]) -> Result<OdtDocument> {
    ensure!(!bytes.is_empty(), "File is empty");
    let mut archive =
        zip::ZipArchive::new(std::io::Cursor::new(bytes)).context("Not a readable ODT package")?;
    let mimetype = read_member(&mut archive, MIMETYPE_XML)?;
    let mimetype = String::from_utf8_lossy(&mimetype).trim().to_owned();
    ensure!(
        mimetype == ODT_MIMETYPE,
        "Not an OpenDocument text file (mimetype {mimetype:?})"
    );
    let content = read_member(&mut archive, CONTENT_XML)?;
    let content = String::from_utf8(content)
        .map_err(|_| anyhow::anyhow!("content.xml is not valid UTF-8"))?;
    // Named styles live here; without it only automatic styles can hide text.
    let common = read_member(&mut archive, STYLES_XML)
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok());
    Ok(parse_package(&content, common.as_deref())?.0)
}

/// Inline formatting one automatic style sets; `None` leaves the enclosing
/// formatting alone.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct TextProps {
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    pub underline: Option<bool>,
    pub strikethrough: Option<bool>,
    pub size: Option<u32>,
    pub color: Option<[u8; 3]>,
    /// Paragraph styles only.
    pub align: Option<Align>,
}

impl TextProps {
    /// Layers these properties over the enclosing formatting.
    pub fn apply(&self, style: &mut RunStyle) {
        let set = |flag: &mut bool, value: Option<bool>| *flag = value.unwrap_or(*flag);
        set(&mut style.bold, self.bold);
        set(&mut style.italic, self.italic);
        set(&mut style.underline, self.underline);
        set(&mut style.strikethrough, self.strikethrough);
        style.size = self.size.or(style.size);
        style.color = self.color.or(style.color);
        style.align = self.align.or(style.align);
    }
}

/// One automatic text or paragraph style.
#[derive(Debug, Clone, Default)]
pub(crate) struct AutoStyle {
    pub text: TextProps,
    /// The style sets nothing beyond what [`TextProps`] describes, so a
    /// writer may replace it without losing formatting.
    pub modeled: bool,
}

/// `list style name -> level (1-based) -> kind` for list numbering flavor.
type ListStyles = std::collections::HashMap<String, std::collections::HashMap<u8, ListKind>>;

/// The automatic styles `content.xml` defines, by name.
#[derive(Debug, Default)]
pub(crate) struct Styles {
    pub text: std::collections::HashMap<String, AutoStyle>,
    pub paragraph: std::collections::HashMap<String, AutoStyle>,
    lists: ListStyles,
}

fn read_styles(root: roxmltree::Node) -> Styles {
    let mut out = Styles::default();
    for styles in root.children() {
        if styles.has_tag_name((NS_OFFICE, "automatic-styles")) {
            for style in styles.children().filter(|node| node.is_element()) {
                let Some(name) = style.attribute((NS_STYLE, "name")) else {
                    continue;
                };
                if style.has_tag_name((NS_STYLE, "style")) {
                    let family = match style.attribute((NS_STYLE, "family")) {
                        Some("text") => &mut out.text,
                        Some("paragraph") => &mut out.paragraph,
                        _ => continue,
                    };
                    family.insert(name.to_owned(), auto_style_of(style));
                } else if style.has_tag_name((NS_TEXT, "list-style")) {
                    out.lists.insert(name.to_owned(), list_levels_of(style));
                }
            }
        }
    }
    out
}

/// The styles of an already parsed `content.xml` source.
pub(crate) fn styles_of(xml: &str) -> Result<Styles> {
    Ok(read_styles(roxmltree::Document::parse(xml)?.root_element()))
}

/// What one style of the package says itself, and its parent style.
struct NamedStyle<'a> {
    hidden: Option<bool>,
    text: TextProps,
    parent: Option<&'a str>,
}

/// Every text and paragraph style, by `(is paragraph family, style name)`.
type NamedStyles<'a> = std::collections::HashMap<(bool, &'a str), NamedStyle<'a>>;

fn read_named_styles<'a, 'i>(
    root: roxmltree::Node<'a, 'i>,
    container: &str,
    out: &mut NamedStyles<'a>,
) {
    for styles in root
        .children()
        .filter(|n| n.has_tag_name((NS_OFFICE, container)))
    {
        for style in styles
            .children()
            .filter(|n| n.has_tag_name((NS_STYLE, "style")))
        {
            let (Some(name), Some(family @ ("text" | "paragraph"))) = (
                style.attribute((NS_STYLE, "name")),
                style.attribute((NS_STYLE, "family")),
            ) else {
                continue;
            };
            let hidden = style
                .children()
                .filter(|n| n.has_tag_name((NS_STYLE, "text-properties")))
                .find_map(|n| n.attribute((NS_TEXT, "display")))
                .map(|display| display == "none");
            let parent = style.attribute((NS_STYLE, "parent-style-name"));
            let text = auto_style_of(style).text;
            let named = NamedStyle {
                hidden,
                text,
                parent,
            };
            out.insert((family == "paragraph", name), named);
        }
    }
}

/// The answer of the first style along the parent chain that has one.
fn inherited<'a>(
    styles: &NamedStyles<'a>,
    paragraph: bool,
    name: Option<&'a str>,
    says: impl Fn(&NamedStyle) -> Option<bool>,
) -> Option<bool> {
    if styles.is_empty() {
        return None;
    }
    let mut name = name?;
    // Bounded, so a cyclic chain ends.
    for _ in 0..32 {
        let style = styles.get(&(paragraph, name))?;
        let said = says(style);
        if said.is_some() {
            return said;
        }
        name = style.parent?;
    }
    None
}

fn hides<'a>(styles: &NamedStyles<'a>, paragraph: bool, name: Option<&'a str>) -> Option<bool> {
    inherited(styles, paragraph, name, |style| style.hidden)
}

/// `outer` as the named style and its parents change it.
fn emphasis<'a>(
    styles: &NamedStyles<'a>,
    paragraph: bool,
    name: Option<&'a str>,
    outer: Emphasis,
) -> Emphasis {
    let on = |says: fn(&TextProps) -> Option<bool>, outer| {
        inherited(styles, paragraph, name, |style| says(&style.text)).unwrap_or(outer)
    };
    Emphasis {
        bold: on(|text| text.bold, outer.bold),
        italic: on(|text| text.italic, outer.italic),
        underline: on(|text| text.underline, outer.underline),
        strikethrough: on(|text| text.strikethrough, outer.strikethrough),
    }
}

fn own_emphasis(style: &RunStyle) -> Emphasis {
    Emphasis {
        bold: style.bold,
        italic: style.italic,
        underline: style.underline,
        strikethrough: style.strikethrough,
    }
}

/// Byte offset of every inline frame in its paragraph's text, by the
/// frame's source index. A writer keeps frames in place with these.
pub(crate) type FrameOffsets = std::collections::HashMap<usize, usize>;

pub(crate) fn parse_with_frames(xml: &str) -> Result<(OdtDocument, FrameOffsets)> {
    parse_package(xml, None)
}

/// [`parse_with_frames`] with the package's `styles.xml`.
fn parse_package(xml: &str, common: Option<&str>) -> Result<(OdtDocument, FrameOffsets)> {
    let doc = roxmltree::Document::parse(xml)
        .map_err(|err| anyhow::anyhow!("content.xml is malformed: {err}"))?;
    let common_doc = common.and_then(|xml| roxmltree::Document::parse(xml).ok());
    let root = doc.root_element();
    ensure!(
        root.has_tag_name((NS_OFFICE, "document-content")),
        "content.xml has no OpenDocument content root"
    );
    let styles = read_styles(root);
    let mut named = NamedStyles::new();
    if let Some(common) = common_doc.as_ref() {
        read_named_styles(common.root_element(), "styles", &mut named);
    }
    read_named_styles(root, "automatic-styles", &mut named);
    let body = root
        .children()
        .find(|node| node.is_element() && node.has_tag_name((NS_OFFICE, "body")))
        .context("content.xml has no body")?;
    let text = body
        .children()
        .find(|node| node.is_element() && node.has_tag_name((NS_OFFICE, "text")))
        .context("content.xml has no text body")?;
    let mut parser = BodyParser {
        styles: &styles,
        first_id: root.id().get_usize(),
        omissions: Vec::new(),
        blocks: Vec::with_capacity(64),
        frames: Vec::new(),
        frame_offsets: FrameOffsets::new(),
        truncated: false,
        named,
        hiding: false,
        hidden: Default::default(),
        look: Emphasis::default(),
        styled: Default::default(),
    };
    parser.walk_body(&text);
    Ok((
        OdtDocument {
            model: Document {
                blocks: parser.blocks,
            },
            omissions: parser.omissions,
            hidden: parser.hidden,
            styled: parser.styled,
        },
        parser.frame_offsets,
    ))
}

/// An absolute font size in hundredths of a point.
fn parse_size(value: &str) -> Option<u32> {
    let unit = value.len()
        - value
            .bytes()
            .rev()
            .take_while(u8::is_ascii_alphabetic)
            .count();
    let points = match &value[unit..] {
        "pt" => 1.0,
        "in" => 72.0,
        "cm" => 72.0 / 2.54,
        "mm" => 72.0 / 25.4,
        "pc" => 12.0,
        "px" => 0.75,
        _ => return None,
    };
    let size = value[..unit].parse::<f64>().ok()? * points * 100.0;
    (1.0..=100_000.0)
        .contains(&size)
        .then(|| size.round() as u32)
}

/// Bounded inline formatting of one automatic text or paragraph style.
fn auto_style_of(style: roxmltree::Node) -> AutoStyle {
    let mut out = AutoStyle {
        modeled: style.attributes().all(|attr| {
            attr.namespace() == Some(NS_STYLE) && matches!(attr.name(), "name" | "family")
        }),
        ..Default::default()
    };
    for node in style.children().filter(|node| node.is_element()) {
        if !node.has_tag_name((NS_STYLE, "text-properties")) {
            out.modeled = false;
            if node.has_tag_name((NS_STYLE, "paragraph-properties")) {
                out.text.align = match node.attribute((NS_FO, "text-align")).map(str::trim) {
                    Some("start" | "left") => Some(Align::Left),
                    Some("center") => Some(Align::Center),
                    Some("end" | "right") => Some(Align::Right),
                    Some("justify") => Some(Align::Justify),
                    _ => None,
                };
            }
            continue;
        }
        out.modeled &= !node.has_children();
        for attr in node.attributes() {
            let value = attr.value().trim();
            let on = !value.eq_ignore_ascii_case("none");
            match (attr.namespace().unwrap_or_default(), attr.name()) {
                (NS_FO, "font-weight") => {
                    // Numeric weights from 600 up read as bold.
                    out.text.bold = Some(
                        value.eq_ignore_ascii_case("bold")
                            || value.parse::<u16>().is_ok_and(|weight| weight >= 600),
                    );
                }
                (NS_FO, "font-style") => {
                    out.text.italic = Some(value.eq_ignore_ascii_case("italic"));
                }
                (NS_FO, "font-size") => {
                    out.text.size = parse_size(value);
                    // Relative sizes stay on the authored style.
                    out.modeled &= out.text.size.is_some();
                }
                (NS_FO, "color") => {
                    out.text.color = parse_color(value);
                    out.modeled &= out.text.color.is_some();
                }
                (NS_STYLE, "text-underline-style") => out.text.underline = Some(on),
                (NS_STYLE, "text-line-through-style") => out.text.strikethrough = Some(on),
                // Companions every writer sets beside the four above.
                (
                    NS_STYLE,
                    "font-weight-asian"
                    | "font-weight-complex"
                    | "font-style-asian"
                    | "font-style-complex",
                )
                | (_, "rsid" | "paragraph-rsid") => {}
                (NS_STYLE, "text-underline-width") if value == "auto" => {}
                (NS_STYLE, "text-underline-color") if value == "font-color" => {}
                (NS_STYLE, "text-line-through-type") if value == "single" => {}
                _ => out.modeled = false,
            }
        }
    }
    out
}

/// Numbering flavor per level of one list style; missing levels fall back
/// to the level-1 definition at lookup time.
fn list_levels_of(style: roxmltree::Node) -> std::collections::HashMap<u8, ListKind> {
    let mut levels = std::collections::HashMap::new();
    for level in style.children().filter(|node| node.is_element()) {
        let Some(number) = level
            .attribute((NS_TEXT, "level"))
            .and_then(|value| value.trim().parse().ok())
        else {
            continue;
        };
        if level.has_tag_name((NS_TEXT, "list-level-style-bullet")) {
            levels.insert(number, ListKind::Bullet);
        } else if level.has_tag_name((NS_TEXT, "list-level-style-number")) {
            levels.insert(number, ListKind::Ordered);
        }
    }
    levels
}

/// Prefix label of an element tag, for naming unknown markup honestly.
fn tag_label(node: roxmltree::Node) -> String {
    let tag = node.tag_name();
    let prefix = match tag.namespace() {
        Some(NS_OFFICE) => "office",
        Some(NS_TEXT) => "text",
        Some(NS_STYLE) => "style",
        Some(NS_FO) => "fo",
        Some(NS_TABLE) => "table",
        Some(NS_DRAW) => "draw",
        Some(NS_XLINK) => "xlink",
        Some(NS_SVG) => "svg",
        Some(other) => return format!("unsupported markup (<{other}#{})>", tag.name()),
        None => return format!("unsupported markup (<{}>)", tag.name()),
    };
    format!("unsupported markup (<{prefix}:{}>)", tag.name())
}

/// Deepest number of body blocks materialized; beyond this the document
/// truncates with an explicit omission, like the DOCX reader's cap.
const MAX_BLOCKS: usize = 20_000;
/// Longest run of spaces a `text:s` expansion may produce.
const MAX_SPACES: usize = 10_000;

struct BodyParser<'a> {
    styles: &'a Styles,
    /// Node id of the root element, so sources index an `XmlTree` of the
    /// same text.
    first_id: usize,
    omissions: Vec<String>,
    blocks: Vec<Block>,
    /// Image frames met inside the paragraph being read.
    frames: Vec<Block>,
    frame_offsets: FrameOffsets,
    truncated: bool,
    named: NamedStyles<'a>,
    /// Whether the inline content being read is hidden.
    hiding: bool,
    hidden: std::collections::HashSet<usize>,
    /// The emphasis of the inline content being read, named styles included.
    look: Emphasis,
    styled: std::collections::HashMap<usize, Emphasis>,
}

impl<'a> BodyParser<'a> {
    fn omit(&mut self, label: String) {
        if !self.omissions.contains(&label) {
            self.omissions.push(label);
        }
    }

    fn push_block(&mut self, block: Block) {
        if self.blocks.len() >= MAX_BLOCKS && !self.truncated {
            self.truncated = true;
            self.omits("truncated content");
        }
        if !self.truncated {
            self.blocks.push(block);
        }
    }

    fn omits(&mut self, label: &str) {
        self.omit(label.to_owned());
    }

    fn source(&self, node: &roxmltree::Node) -> Source {
        Source::at(node.id().get_usize() - self.first_id)
    }

    /// Reads a frame as an image. A frame holding anything a picture cannot
    /// show, such as a text box or an embedded object, refuses instead.
    fn frame_of(&mut self, node: &roxmltree::Node) -> Option<Block> {
        let mut image = None;
        let mut title = None;
        for child in node.children().filter(|child| child.is_element()) {
            if child.has_tag_name((NS_DRAW, "image")) {
                let href = child.attribute((NS_XLINK, "href")).map(str::to_owned);
                // Later images are fallbacks for the first.
                image.get_or_insert(href);
            } else if child.has_tag_name((NS_SVG, "title")) {
                title = child.text().map(str::to_owned);
            } else if child.has_tag_name((NS_DRAW, "text-box")) {
                self.omits("frames with text boxes");
                return None;
            } else if child.has_tag_name((NS_DRAW, "object"))
                || child.has_tag_name((NS_DRAW, "object-ole"))
            {
                self.omits("embedded objects");
                return None;
            } else if !child.has_tag_name((NS_SVG, "desc")) {
                let label = tag_label(child);
                self.omit(label);
                return None;
            }
        }
        let Some(image) = image else {
            self.omits("frames without an image");
            return None;
        };
        Some(Block::Frame {
            image,
            title,
            source: self.source(node),
        })
    }

    /// Emits the frames a paragraph anchors, then the paragraph itself.
    fn push_anchored(&mut self, block: Block) {
        for frame in std::mem::take(&mut self.frames) {
            self.push_block(frame);
        }
        self.push_block(block);
    }

    fn heading_of(&mut self, node: &roxmltree::Node<'a, '_>) -> Block {
        let raw = node
            .attribute((NS_TEXT, "outline-level"))
            .and_then(|value| value.trim().parse::<u8>().ok())
            .unwrap_or(1);
        if raw > 6 {
            self.omits("deep heading levels");
        }
        Block::Heading {
            level: raw.clamp(1, 6),
            runs: self.inline_runs(node),
            source: self.source(node),
        }
    }

    fn walk_body(&mut self, parent: &roxmltree::Node<'a, '_>) {
        for node in parent.children() {
            if !node.is_element() || self.truncated {
                continue;
            }
            if node.has_tag_name((NS_TEXT, "h")) {
                let heading = self.heading_of(&node);
                self.push_anchored(heading);
            } else if node.has_tag_name((NS_TEXT, "p")) {
                let paragraph = self.paragraph_of(&node, None);
                self.push_anchored(Block::Paragraph(paragraph));
            } else if node.has_tag_name((NS_TEXT, "list")) {
                self.walk_list(&node, 1, None);
            } else if node.has_tag_name((NS_TABLE, "table")) {
                self.walk_table(&node);
            } else if node.has_tag_name((NS_TEXT, "tracked-changes")) {
                self.omits("tracked changes");
            } else if node.has_tag_name((NS_DRAW, "frame")) {
                if let Some(frame) = self.frame_of(&node) {
                    self.push_block(frame);
                }
            } else if node.has_tag_name((NS_OFFICE, "annotation"))
                || node.has_tag_name((NS_OFFICE, "annotation-end"))
            {
                self.omits("comments");
            } else if node.has_tag_name((NS_TEXT, "soft-page-break"))
                || node.has_tag_name((NS_TEXT, "sequence-decls"))
            {
                // Declarations and page-break hints carry no body content.
            } else {
                let label = tag_label(node);
                self.omit(label);
            }
        }
    }

    fn walk_list(&mut self, list: &roxmltree::Node<'a, '_>, level: u8, inherited: Option<&str>) {
        let style = list
            .attribute((NS_TEXT, "style-name"))
            .map(str::to_owned)
            .or_else(|| inherited.map(str::to_owned));
        for node in list.children().filter(|node| node.is_element()) {
            if node.has_tag_name((NS_TEXT, "list-item"))
                || node.has_tag_name((NS_TEXT, "list-header"))
            {
                for item in node.children().filter(|item| item.is_element()) {
                    if item.has_tag_name((NS_TEXT, "list")) {
                        self.walk_list(&item, level.saturating_add(1), style.as_deref());
                    } else if item.has_tag_name((NS_TEXT, "p")) {
                        let kind = self.list_kind(style.as_deref(), level);
                        let depth = (level - 1).min(MAX_LIST_DEPTH);
                        let paragraph = self.paragraph_of(&item, Some(ListMark { kind, depth }));
                        self.push_anchored(Block::Paragraph(paragraph));
                    } else if item.has_tag_name((NS_TEXT, "h")) {
                        let heading = self.heading_of(&item);
                        self.push_anchored(heading);
                    } else if !item.has_tag_name((NS_TEXT, "number")) {
                        let label = tag_label(item);
                        self.omit(label);
                    }
                }
            } else if !node.has_tag_name((NS_TEXT, "number")) {
                let label = tag_label(node);
                self.omit(label);
            }
        }
    }

    /// Numbering flavor of a list level: the style's own level definition,
    /// falling back to its level-1 definition, then to a bullet.
    fn list_kind(&self, style: Option<&str>, level: u8) -> ListKind {
        style
            .and_then(|name| self.styles.lists.get(name))
            .and_then(|levels| levels.get(&level).or_else(|| levels.get(&1)))
            .copied()
            .unwrap_or(ListKind::Bullet)
    }

    fn walk_table(&mut self, table: &roxmltree::Node<'a, '_>) {
        let mut rows: Vec<Vec<Cell>> = Vec::new();
        for node in table.children().filter(|node| node.is_element()) {
            if node.has_tag_name((NS_TABLE, "table-row")) {
                rows.push(self.table_row(&node));
            } else if node.has_tag_name((NS_TABLE, "table-header-rows")) {
                for row in node.children().filter(|row| row.is_element()) {
                    if row.has_tag_name((NS_TABLE, "table-row")) {
                        rows.push(self.table_row(&row));
                    } else {
                        let label = tag_label(row);
                        self.omit(label);
                    }
                }
            } else if !node.has_tag_name((NS_TABLE, "table-column"))
                && !node.has_tag_name((NS_TABLE, "table-column-group"))
            {
                let label = tag_label(node);
                self.omit(label);
            }
        }
        let source = self.source(table);
        self.push_block(Block::Table { rows, source });
    }

    fn table_row(&mut self, row: &roxmltree::Node<'a, '_>) -> Vec<Cell> {
        if is_repeated(row) {
            self.omits("repeated table cells");
        }
        let mut cells = Vec::new();
        for node in row.children().filter(|node| node.is_element()) {
            if node.has_tag_name((NS_TABLE, "covered-table-cell")) {
                self.omits("merged table cells");
                cells.push(Cell::default());
            } else if node.has_tag_name((NS_TABLE, "table-cell")) {
                let spans = ["number-columns-spanned", "number-rows-spanned"]
                    .iter()
                    .any(|attr| {
                        node.attribute((NS_TABLE, *attr))
                            .and_then(|value| value.trim().parse::<u32>().ok())
                            .is_some_and(|span| span > 1)
                    });
                if spans {
                    self.omits("merged table cells");
                }
                if is_repeated(&node) {
                    self.omits("repeated table cells");
                }
                let mut paragraphs = Vec::new();
                for child in node.children().filter(|child| child.is_element()) {
                    if child.has_tag_name((NS_TEXT, "p")) {
                        paragraphs.push(self.paragraph_of(&child, None));
                        if !self.frames.is_empty() {
                            self.frames.clear();
                            self.omits("images inside table cells");
                        }
                    } else if child.has_tag_name((NS_DRAW, "frame")) {
                        self.omits("images inside table cells");
                    } else if child.has_tag_name((NS_TABLE, "table")) {
                        self.omits("nested tables");
                    } else if child.has_tag_name((NS_OFFICE, "annotation"))
                        || child.has_tag_name((NS_OFFICE, "annotation-end"))
                    {
                        self.omits("comments");
                    } else {
                        let label = tag_label(child);
                        self.omit(label);
                    }
                }
                cells.push(Cell { paragraphs });
            } else {
                let label = tag_label(node);
                self.omit(label);
            }
        }
        cells
    }

    /// One paragraph's runs; the list mark comes from the enclosing list.
    fn paragraph_of(
        &mut self,
        node: &roxmltree::Node<'a, '_>,
        list: Option<ListMark>,
    ) -> Paragraph {
        Paragraph {
            runs: self.inline_runs(node),
            list,
            source: self.source(node),
        }
    }

    /// Collects the bounded inline content of one paragraph or heading: text
    /// nodes, styled spans, web links, tabs, line breaks and multi-space
    /// runs. Everything else omits with a label and skips.
    fn inline_runs(&mut self, node: &roxmltree::Node<'a, '_>) -> Vec<Run> {
        let mut base = RunStyle::default();
        let style_name = node.attribute((NS_TEXT, "style-name"));
        if let Some(style) = style_name.and_then(|name| self.styles.paragraph.get(name)) {
            style.text.apply(&mut base);
        }
        // The field may sit inside a span or link; one belonging to a nested
        // paragraph (a note or text box) hides only that paragraph.
        let forced = node.descendants().any(|field| {
            field.is_element()
                && field.has_tag_name((NS_TEXT, "hidden-paragraph"))
                && field.attribute((NS_TEXT, "is-hidden")) == Some("true")
                && field.ancestors().skip(1).find(|ancestor| {
                    ancestor.has_tag_name((NS_TEXT, "p")) || ancestor.has_tag_name((NS_TEXT, "h"))
                }) == Some(*node)
        });
        self.hiding = forced || hides(&self.named, true, style_name) == Some(true);
        // The reading view has its own look for headings.
        self.look = if node.has_tag_name((NS_TEXT, "h")) {
            own_emphasis(&base)
        } else {
            emphasis(&self.named, true, style_name, own_emphasis(&base))
        };
        let mut runs = Vec::new();
        // Leading white space collapses away like any other run of it.
        let mut space = true;
        self.inline_into(node, &base, &mut runs, &mut space);
        merge_runs(&mut runs);
        runs
    }

    fn inline_into(
        &mut self,
        node: &roxmltree::Node<'a, '_>,
        style: &RunStyle,
        runs: &mut Vec<Run>,
        space: &mut bool,
    ) {
        let style = RunStyle {
            source: self.source(node),
            ..style.clone()
        };
        if self.hiding
            && let Some(index) = style.source.index()
        {
            self.hidden.insert(index);
        }
        if self.look != own_emphasis(&style)
            && let Some(index) = style.source.index()
        {
            self.styled.insert(index, self.look);
        }
        for child in node.children() {
            if child.is_text() {
                push_text(
                    runs,
                    collapse_space(child.text().unwrap_or_default(), space),
                    &style,
                );
                continue;
            } else if !child.is_element() {
                continue;
            }
            if child.has_tag_name((NS_TEXT, "tab")) {
                push_text(runs, "\t".into(), &style);
                *space = false;
            } else if child.has_tag_name((NS_TEXT, "line-break")) {
                push_text(runs, "\n".into(), &style);
                *space = false;
            } else if child.has_tag_name((NS_TEXT, "s")) {
                let count = child
                    .attribute((NS_TEXT, "c"))
                    .and_then(|value| value.trim().parse().ok())
                    .unwrap_or(1);
                if count > MAX_SPACES {
                    self.omit("truncated spacing".to_owned());
                }
                push_text(runs, " ".repeat(count.min(MAX_SPACES)), &style);
                *space = false;
            } else if child.has_tag_name((NS_TEXT, "soft-page-break")) {
                // Presentational hint; no content.
            } else if child.has_tag_name((NS_DRAW, "frame")) {
                if let Some(frame) = self.frame_of(&child) {
                    let offset = runs.iter().map(|run| run.as_text().len()).sum();
                    if let Some(index) = frame.source().index() {
                        if self.hiding {
                            self.hidden.insert(index);
                        }
                        self.frame_offsets.insert(index, offset);
                    }
                    self.frames.push(frame);
                }
            } else if child.has_tag_name((NS_OFFICE, "annotation"))
                || child.has_tag_name((NS_OFFICE, "annotation-end"))
            {
                self.omits("comments");
            } else if child.has_tag_name((NS_TEXT, "span")) {
                let mut inner = style.clone();
                if let Some(auto) = child
                    .attribute((NS_TEXT, "style-name"))
                    .and_then(|name| self.styles.text.get(name))
                {
                    auto.text.apply(&mut inner);
                }
                let outer = self.hiding;
                let name = child.attribute((NS_TEXT, "style-name"));
                self.hiding = hides(&self.named, false, name).unwrap_or(outer);
                let outer_look = self.look;
                self.look = emphasis(&self.named, false, name, outer_look);
                self.inline_into(&child, &inner, runs, space);
                (self.hiding, self.look) = (outer, outer_look);
            } else if child.has_tag_name((NS_TEXT, "a")) {
                let mut inner = style.clone();
                match child.attribute((NS_XLINK, "href")) {
                    Some(href) if href.starts_with("http://") || href.starts_with("https://") => {
                        inner.link = Some(href.to_owned());
                    }
                    Some(_) => {
                        self.omits("non-web links");
                        inner.link = None;
                    }
                    None => {}
                }
                self.inline_into(&child, &inner, runs, space);
            } else {
                let label = tag_label(child);
                self.omit(label);
            }
        }
    }
}

fn push_text(runs: &mut Vec<Run>, text: String, style: &RunStyle) {
    if !text.is_empty() {
        runs.push(Run {
            text,
            style: style.clone(),
        });
    }
}

/// Whether one row or cell element stands for several; the model reads it
/// once, so an edit would reach all of them.
fn is_repeated(node: &roxmltree::Node) -> bool {
    ["number-columns-repeated", "number-rows-repeated"]
        .iter()
        .filter_map(|name| node.attribute((NS_TABLE, *name)))
        .any(|count| count.trim() != "1")
}

/// Collapses XML white space the way OpenDocument consumers do: any run of
/// it, across element boundaries, reads as one space. Authored extra spaces
/// arrive as `text:s`.
fn collapse_space(text: &str, space: &mut bool) -> String {
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut chunk_start = 0;
    let mut i = 0;
    while i < bytes.len() {
        if matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n') {
            if chunk_start < i {
                out.push_str(&text[chunk_start..i]);
            }
            if !std::mem::replace(space, true) {
                out.push(' ');
            }
            i += 1;
            while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n') {
                i += 1;
            }
            chunk_start = i;
        } else {
            *space = false;
            i += 1;
        }
    }
    if chunk_start < bytes.len() {
        out.push_str(&text[chunk_start..]);
    }
    out
}

// ---------------------------------------------------------------------------
// Writer
// ---------------------------------------------------------------------------

/// Unique temp path beside `path` for an atomic save: pid plus an
/// invocation counter, so overlapping saves never share one temp file.
/// A private sibling temp name: `<label>-<pid>-<serial>.omni-tmp`.
pub fn unique_temp_path(path: &Path, label: &str) -> PathBuf {
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    path.with_extension(format!(
        "{label}-{}-{}.omni-tmp",
        std::process::id(),
        SERIAL.fetch_add(1, Ordering::Relaxed)
    ))
}

/// Create a private sibling and remove only the file we created, even
/// on validation failure or a collision with another save.
fn staged<T>(path: &Path, write: impl FnOnce(File, &Path) -> Result<T>) -> Result<T> {
    use std::os::unix::fs::OpenOptionsExt;
    let temp = unique_temp_path(path, "odt");
    let file = File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)?;
    let outcome = write(file, &temp);
    let _ = fs::remove_file(temp);
    outcome
}

/// Refuses models a save cannot honestly store: unsupported control
/// characters, non-web links, and title-level headings.
fn validate_model(model: &Document) -> Result<()> {
    let check_run = |run: &Run| -> Result<()> {
        ensure!(
            storable_text(run.as_text()),
            "Remove unsupported control characters before saving"
        );
        if let Some(href) = &run.style().link {
            ensure!(
                href.starts_with("http://") || href.starts_with("https://"),
                "Only web links can be stored in an ODT document"
            );
        }
        Ok(())
    };
    for block in &model.blocks {
        ensure!(
            !matches!(block, Block::Heading { level: 0, .. }),
            "Title-style headings cannot be stored in ODT"
        );
        match block {
            Block::Table { rows, .. } => {
                for cell in rows.iter().flatten() {
                    for paragraph in &cell.paragraphs {
                        for run in &paragraph.runs {
                            check_run(run)?;
                        }
                    }
                }
            }
            block => {
                for run in block.runs().unwrap_or_default() {
                    check_run(run)?;
                }
            }
        }
    }
    Ok(())
}

/// Saves a shared-model document back into an existing `.odt` package:
/// only the changed paragraphs of `content.xml` are rewritten, everything
/// else in the package is copied byte-for-byte. The staged temp package is verified by re-parsing
/// before the atomic rename, so a failed or dishonest save never damages
/// the original. Refuses when the original document carries features
/// outside the bounded model.
pub fn save_odt(path: &Path, model: &Document) -> Result<OdtDocument> {
    save_odt_guarded(path, &raw_parts(&fs::read(path)?), model, &mut |_| Ok(()))
}

/// [`save_odt`] for a model whose edits started from the `raw` parts, even
/// when earlier saves have replaced the file since, with the caller's
/// conflict check. `guard` runs with `None`
/// before the package is read and with the verified staged file right before
/// the rename; an error from either leaves the original untouched.
pub fn save_odt_guarded(
    path: &Path,
    raw: &std::collections::BTreeMap<String, String>,
    model: &Document,
    guard: &mut dyn FnMut(Option<&Path>) -> Result<()>,
) -> Result<OdtDocument> {
    ensure!(
        path.extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("odt")),
        "Choose a .odt filename"
    );
    ensure!(fs::symlink_metadata(path)?.is_file(), "Not a regular file");
    validate_model(model)?;
    guard(None)?;
    let file = File::open(path).context("Cannot open the ODT file")?;
    let mut src = zip::ZipArchive::new(file).context("Not a readable ODT package")?;
    let mimetype = read_member(&mut src, MIMETYPE_XML)?;
    let mimetype = String::from_utf8_lossy(&mimetype).trim().to_owned();
    ensure!(
        mimetype == ODT_MIMETYPE,
        "Not an OpenDocument text file (mimetype {mimetype:?})"
    );
    // Save honesty: an original carrying features outside the bounded
    // model refuses before anything is written.
    let original_xml = raw
        .get(CONTENT_XML)
        .context("content.xml is not valid UTF-8")?;
    let original = parse_with_frames(original_xml)?.0;
    if let SaveVerdict::CopyOnly { reason } = save_verdict(&original) {
        anyhow::bail!("{reason}");
    }
    let named = raw.get(STYLES_XML).map(|xml| named_styles(xml));
    let new_xml = crate::odt_patch::patch_content(
        original_xml,
        &named.unwrap_or_default(),
        &original.model,
        model,
    )?;
    staged(path, |file, temp| {
        let mut writer = zip::ZipWriter::new(file);
        writer.set_raw_comment(src.comment().into());
        for index in 0..src.len() {
            let entry = src.by_index(index)?;
            if entry.name() == CONTENT_XML {
                writer.start_file(CONTENT_XML, zip::write::SimpleFileOptions::default())?;
                writer.write_all(new_xml.as_bytes())?;
            } else {
                writer.raw_copy_file(entry)?;
            }
        }
        let file = writer.finish()?;
        crate::store::prepare_replacement(path, temp)?;
        file.sync_all()?;
        // Verify by re-parsing the staged package before the rename.
        let verified = read_odt(&fs::read(temp)?)?;
        ensure!(
            preserves(model, &verified.model) && verified.omissions.is_empty(),
            "ODT verification failed; the original file is unchanged"
        );
        guard(Some(temp))?;
        fs::rename(temp, path)?;
        Ok(verified)
    })
}

/// The original text of the parts a save patches, by member name.
pub fn raw_parts(bytes: &[u8]) -> std::collections::BTreeMap<String, String> {
    let Ok(mut archive) = zip::ZipArchive::new(std::io::Cursor::new(bytes)) else {
        return Default::default();
    };
    [CONTENT_XML, STYLES_XML]
        .into_iter()
        .filter_map(|name| {
            let part = String::from_utf8(read_member(&mut archive, name).ok()?).ok()?;
            Some((name.to_owned(), part))
        })
        .collect()
}

/// Names of the paragraph styles `styles.xml` defines. An unreadable part
/// defines none.
fn named_styles(xml: &str) -> std::collections::HashSet<String> {
    let Ok(doc) = roxmltree::Document::parse(xml) else {
        return Default::default();
    };
    doc.descendants()
        .filter(|node| {
            node.has_tag_name((NS_STYLE, "style"))
                && node.attribute((NS_STYLE, "family")) == Some("paragraph")
        })
        .filter_map(|node| node.attribute((NS_STYLE, "name")).map(str::to_owned))
        .collect()
}

fn read_member<R: std::io::Read + std::io::Seek>(
    archive: &mut zip::ZipArchive<R>,
    name: &str,
) -> Result<Vec<u8>> {
    let mut entry = archive
        .by_name(name)
        .with_context(|| format!("Missing package member {name}"))?;
    let mut bytes = Vec::with_capacity((entry.size() as usize).min(64 * 1024 * 1024));
    entry.read_to_end(&mut bytes)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    /// Builds a minimal ODT package with the given `content.xml` body plus
    /// any extra members (used for the byte-preservation test).
    fn fixture(body: &str, extra: &[(&str, &[u8])]) -> Vec<u8> {
        fixture_with_styles(body, "", extra)
    }

    /// Same, with automatic style definitions (character and list styles).
    fn fixture_with_styles(body: &str, styles: &str, extra: &[(&str, &[u8])]) -> Vec<u8> {
        let content = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-content xmlns:office="{NS_OFFICE}" xmlns:text="{NS_TEXT}" xmlns:style="{NS_STYLE}" xmlns:fo="{NS_FO}" xmlns:table="{NS_TABLE}" xmlns:draw="{NS_DRAW}" xmlns:xlink="{NS_XLINK}" office:version="1.2"><office:automatic-styles>{styles}</office:automatic-styles><office:body><office:text>{body}</office:text></office:body></office:document-content>"#
        );
        let cursor = std::io::Cursor::new(Vec::new());
        let mut writer = ZipWriter::new(cursor);
        let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        writer.start_file(MIMETYPE_XML, stored).unwrap();
        writer.write_all(ODT_MIMETYPE.as_bytes()).unwrap();
        writer
            .start_file(CONTENT_XML, SimpleFileOptions::default())
            .unwrap();
        writer.write_all(content.as_bytes()).unwrap();
        for (name, bytes) in extra {
            writer
                .start_file(*name, SimpleFileOptions::default())
                .unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    fn plain(text: &str) -> Run {
        Run::plain(text)
    }

    fn span(text: &str, style: RunStyle) -> Run {
        Run {
            text: text.into(),
            style,
        }
    }

    fn para(runs: Vec<Run>) -> Block {
        Block::Paragraph(Paragraph {
            source: Default::default(),
            runs,
            list: None,
        })
    }

    fn list_para(runs: Vec<Run>, kind: ListKind, depth: u8) -> Block {
        Block::Paragraph(Paragraph {
            source: Default::default(),
            runs,
            list: Some(ListMark { kind, depth }),
        })
    }

    #[test]
    fn reader_maps_headings_paragraphs_styled_spans_and_lists() {
        let styles = r#"
            <style:style style:name="T1" style:family="text">
                <style:text-properties fo:font-weight="bold"/>
            </style:style>
            <text:list-style style:name="L1">
                <text:list-level-style-bullet text:level="1" text:bullet-char="•"/>
            </text:list-style>
            <text:list-style style:name="L2">
                <text:list-level-style-number text:level="1" style:num-format="1"/>
                <text:list-level-style-number text:level="2" style:num-format="1"/>
            </text:list-style>
        "#;
        let body = r#"
            <text:h text:outline-level="1">Intro</text:h>
            <text:p>plain <text:span text:style-name="T1">bold</text:span> and <text:a xlink:href="https://example.net"><text:span text:style-name="T2">linked</text:span></text:a></text:p>
            <text:list text:style-name="L1">
                <text:list-item><text:p>first</text:p></text:list-item>
                <text:list-item>
                    <text:list text:style-name="L2">
                        <text:list-item><text:p>inner</text:p></text:list-item>
                    </text:list>
                </text:list-item>
            </text:list>
        "#;
        let doc = read_odt(&fixture_with_styles(body, styles, &[])).expect("fixture parses");
        assert_eq!(
            doc,
            OdtDocument {
                hidden: Default::default(),
                styled: Default::default(),
                model: Document {
                    blocks: vec![
                        Block::Heading {
                            source: Default::default(),
                            level: 1,
                            runs: vec![plain("Intro")],
                        },
                        para(vec![
                            plain("plain "),
                            span(
                                "bold",
                                RunStyle {
                                    bold: true,
                                    ..Default::default()
                                }
                            ),
                            plain(" and "),
                            span(
                                "linked",
                                RunStyle {
                                    link: Some("https://example.net".into()),
                                    ..Default::default()
                                }
                            ),
                        ]),
                        list_para(vec![plain("first")], ListKind::Bullet, 0),
                        list_para(vec![plain("inner")], ListKind::Ordered, 1),
                    ],
                },
                omissions: Vec::new(),
            }
        );
    }

    #[test]
    fn reader_reports_omissions_for_frames_and_tracked_changes_without_dropping_content() {
        let body = r#"
            <text:tracked-changes/>
            <text:p>kept</text:p>
            <draw:frame><draw:text-box><text:p>framed</text:p></draw:text-box></draw:frame>
        "#;
        let doc = read_odt(&fixture(body, &[])).expect("fixture parses");
        assert_eq!(doc.model.blocks, vec![para(vec![plain("kept")])]);
        assert_eq!(
            doc.omissions,
            vec!["tracked changes", "frames with text boxes"]
        );
    }

    #[test]
    fn reader_rejects_packages_that_are_not_opendocument_text() {
        let err = read_odt(b"").expect_err("empty input fails");
        assert!(!err.to_string().is_empty());
        // A foreign mimetype (spreadsheet) fails recognition.
        let foreign = {
            let cursor = std::io::Cursor::new(Vec::new());
            let mut writer = ZipWriter::new(cursor);
            writer.start_file(MIMETYPE_XML, stored_options()).unwrap();
            writer
                .write_all(b"application/vnd.oasis.opendocument.spreadsheet")
                .unwrap();
            writer
                .start_file(CONTENT_XML, SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"<xml/>").unwrap();
            writer.finish().unwrap().into_inner()
        };
        let err = read_odt(&foreign).expect_err("spreadsheet mimetype fails");
        assert!(err.to_string().contains("OpenDocument"));
        let missing_content = {
            let cursor = std::io::Cursor::new(Vec::new());
            let mut writer = ZipWriter::new(cursor);
            writer.start_file(MIMETYPE_XML, stored_options()).unwrap();
            writer.write_all(ODT_MIMETYPE.as_bytes()).unwrap();
            writer.finish().unwrap().into_inner()
        };
        let err = read_odt(&missing_content).expect_err("missing content.xml fails");
        assert!(err.to_string().contains("content.xml"));
    }

    fn stored_options() -> SimpleFileOptions {
        SimpleFileOptions::default().compression_method(CompressionMethod::Stored)
    }

    #[test]
    fn unknown_body_markup_is_reported_and_names_the_element() {
        let body = r#"
            <text:p>kept</text:p>
            <text:something-unknown>surprise</text:something-unknown>
        "#;
        let doc = read_odt(&fixture(body, &[])).expect("fixture parses");
        assert_eq!(
            doc.omissions,
            vec!["unsupported markup (<text:something-unknown>)"]
        );
    }

    #[test]
    fn classifier_accepts_documents_whose_features_survive() {
        let body = r#"
            <text:h text:outline-level="2">Head</text:h>
            <text:p>text <text:span text:style-name="T1">bold</text:span></text:p>
        "#;
        let styles = r#"
            <style:style style:name="T1" style:family="text">
                <style:text-properties fo:font-weight="bold" fo:font-style="italic"/>
            </style:style>
        "#;
        let doc = read_odt(&fixture_with_styles(body, styles, &[])).unwrap();
        assert_eq!(doc.omissions, Vec::<String>::new());
        assert_eq!(save_verdict(&doc), SaveVerdict::Editable);
    }

    #[test]
    fn classifier_refuses_frames_with_an_honest_reason() {
        let body = r#"
            <text:p>kept</text:p>
            <draw:frame><draw:text-box><text:p>framed</text:p></draw:text-box></draw:frame>
        "#;
        let doc = read_odt(&fixture(body, &[])).unwrap();
        match save_verdict(&doc) {
            SaveVerdict::CopyOnly { reason } => {
                assert!(reason.contains("frames"), "reason: {reason}");
            }
            SaveVerdict::Editable => panic!("frames must refuse to save"),
        }
    }

    #[test]
    fn classifier_refuses_tracked_changes_with_an_honest_reason() {
        let body = r#"
            <text:tracked-changes><text:changed-region/></text:tracked-changes>
            <text:p>kept</text:p>
        "#;
        let doc = read_odt(&fixture(body, &[])).unwrap();
        match save_verdict(&doc) {
            SaveVerdict::CopyOnly { reason } => {
                assert!(reason.contains("tracked changes"), "reason: {reason}");
            }
            SaveVerdict::Editable => panic!("tracked changes must refuse to save"),
        }
    }

    #[test]
    fn classifier_refuses_unknown_markup_with_an_honest_reason() {
        let body = r#"
            <text:p>kept</text:p>
            <text:fieldmark>opaque</text:fieldmark>
        "#;
        let doc = read_odt(&fixture(body, &[])).unwrap();
        match save_verdict(&doc) {
            SaveVerdict::CopyOnly { reason } => {
                assert!(reason.contains("text:fieldmark"), "reason: {reason}");
            }
            SaveVerdict::Editable => panic!("unknown markup must refuse to save"),
        }
    }

    #[test]
    fn classifier_refuses_tables_beyond_the_bounded_model() {
        // A merged cell (span) exceeds the bounded table model.
        let merged = r#"
            <table:table>
                <table:table-column table:number-columns-repeated="2"/>
                <table:table-row>
                    <table:table-cell table:number-columns-spanned="2"><text:p>wide</text:p></table:table-cell>
                    <table:covered-table-cell/>
                </table:table-row>
            </table:table>
        "#;
        let doc = read_odt(&fixture(merged, &[])).unwrap();
        match save_verdict(&doc) {
            SaveVerdict::CopyOnly { reason } => {
                assert!(reason.contains("merged table cells"), "reason: {reason}");
            }
            SaveVerdict::Editable => panic!("merged cells must refuse to save"),
        }
        // A nested table exceeds the bounded table model.
        let nested = r#"
            <table:table>
                <table:table-row>
                    <table:table-cell>
                        <text:p>outer</text:p>
                        <table:table>
                            <table:table-row>
                                <table:table-cell><text:p>inner</text:p></table:table-cell>
                            </table:table-row>
                        </table:table>
                    </table:table-cell>
                </table:table-row>
            </table:table>
        "#;
        let doc = read_odt(&fixture(nested, &[])).unwrap();
        match save_verdict(&doc) {
            SaveVerdict::CopyOnly { reason } => {
                assert!(reason.contains("nested tables"), "reason: {reason}");
            }
            SaveVerdict::Editable => panic!("nested tables must refuse to save"),
        }
    }

    /// A bounded table (plain rows of paragraph cells) survives: it maps
    /// into the model and classifies editable.
    #[test]
    fn bounded_tables_classify_editable() {
        let body = r#"
            <table:table>
                <table:table-row>
                    <table:table-cell><text:p>a</text:p></table:table-cell>
                    <table:table-cell><text:p>b</text:p></table:table-cell>
                </table:table-row>
            </table:table>
        "#;
        let doc = read_odt(&fixture(body, &[])).unwrap();
        assert_eq!(
            doc.model.blocks,
            vec![Block::Table {
                source: Default::default(),
                rows: vec![vec![
                    Cell {
                        paragraphs: vec![Paragraph {
                            source: Default::default(),
                            runs: vec![plain("a")],
                            list: None,
                        }],
                    },
                    Cell {
                        paragraphs: vec![Paragraph {
                            source: Default::default(),
                            runs: vec![plain("b")],
                            list: None,
                        }],
                    },
                ]],
            }]
        );
        assert_eq!(save_verdict(&doc), SaveVerdict::Editable);
    }

    // ------------------------------------------------------------------
    // Writer: `save_odt` round-trips, byte preservation, and refusals.
    // ------------------------------------------------------------------

    use crate::document_text::{plain_text, set_heading, set_list, toggle_bold};
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp_path(label: &str) -> PathBuf {
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        std::env::temp_dir().join(format!(
            "omni-odt-{label}-{}-{}.odt",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ))
    }

    fn member_bytes(package: &[u8], name: &str) -> Vec<u8> {
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(package)).unwrap();
        read_member(&mut archive, name).unwrap()
    }

    #[test]
    fn save_round_trips_a_bold_toggle() {
        let path = temp_path("bold");
        let styles = r#"
            <style:style style:name="T1" style:family="text">
                <style:text-properties fo:font-weight="bold"/>
            </style:style>
        "#;
        let body = r#"<text:p>plain <text:span text:style-name="T1">bold</text:span></text:p>"#;
        fs::write(&path, fixture_with_styles(body, styles, &[])).unwrap();
        let doc = read_odt(&fs::read(&path).unwrap()).unwrap();
        // Toggle the bold run ("bold" spans bytes 6..10 of the flat text)
        // off, then save and re-read.
        assert_eq!(plain_text(&doc.model), "plain bold");
        let mut edited = doc.model.clone();
        toggle_bold(&mut edited, 6..10);
        let saved = save_odt(&path, &edited).expect("save succeeds");
        assert_eq!(save_verdict(&saved), SaveVerdict::Editable);
        let reopened = read_odt(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(reopened, saved);
        assert_eq!(
            reopened.model.blocks,
            vec![para(vec![plain("plain bold")])],
            "the bold flag is gone after the toggle and a save"
        );
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn save_round_trips_a_heading_edit() {
        let path = temp_path("heading");
        let body = r#"<text:h text:outline-level="1">Intro</text:h><text:p>Body</text:p>"#;
        fs::write(&path, fixture(body, &[])).unwrap();
        let doc = read_odt(&fs::read(&path).unwrap()).unwrap();
        let mut edited = doc.model.clone();
        // "Body" spans bytes 7..11 of "Intro\n\nBody".
        set_heading(&mut edited, 7..11, Some(2));
        let saved = save_odt(&path, &edited).expect("save succeeds");
        assert_eq!(saved.omissions, Vec::<String>::new());
        let reopened = read_odt(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(reopened.model, edited);
        assert!(matches!(
            &reopened.model.blocks[1],
            Block::Heading { level: 2, .. }
        ));
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn save_round_trips_a_list_edit() {
        let path = temp_path("list");
        let body = r#"<text:p>one</text:p>"#;
        fs::write(&path, fixture(body, &[])).unwrap();
        let doc = read_odt(&fs::read(&path).unwrap()).unwrap();
        let mut edited = doc.model.clone();
        set_list(&mut edited, 0..3, Some(ListKind::Ordered));
        let saved = save_odt(&path, &edited).expect("save succeeds");
        let reopened = read_odt(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(reopened, saved);
        assert_eq!(reopened.model, edited);
        assert_eq!(
            match &reopened.model.blocks[0] {
                Block::Paragraph(p) => p.list,
                _ => panic!("expected a paragraph"),
            },
            Some(ListMark {
                kind: ListKind::Ordered,
                depth: 0,
            })
        );
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn save_preserves_every_non_content_xml_member_byte_for_byte() {
        let path = temp_path("members");
        let styles_xml = b"<office:styles/>";
        let meta_xml = b"<office:meta/>";
        let manifest = b"<manifest:manifest/>";
        fs::write(
            &path,
            fixture(
                "<text:p>same</text:p>",
                &[
                    ("styles.xml", &styles_xml[..]),
                    ("meta.xml", &meta_xml[..]),
                    ("META-INF/manifest.xml", &manifest[..]),
                ],
            ),
        )
        .unwrap();
        let doc = read_odt(&fs::read(&path).unwrap()).unwrap();
        save_odt(&path, &doc.model).expect("save succeeds");
        let saved = fs::read(&path).unwrap();
        assert_eq!(member_bytes(&saved, "styles.xml"), styles_xml.to_vec());
        assert_eq!(member_bytes(&saved, "meta.xml"), meta_xml.to_vec());
        assert_eq!(
            member_bytes(&saved, "META-INF/manifest.xml"),
            manifest.to_vec()
        );
        assert_eq!(
            member_bytes(&saved, "mimetype"),
            ODT_MIMETYPE.as_bytes().to_vec()
        );
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn save_refuses_unwritable_or_unrepresentable_documents_without_touching_the_original() {
        let path = temp_path("refuse");
        fs::write(&path, fixture("<text:p>original</text:p>", &[])).unwrap();
        let original = fs::read(&path).unwrap();
        let doc = read_odt(&original).unwrap();

        // Wrong extension.
        let mut wrong = path.clone();
        wrong.set_extension("txt");
        fs::write(&wrong, b"not a package").unwrap();
        assert!(save_odt(&wrong, &doc.model).is_err());

        // Missing file.
        let missing = temp_path("missing");
        assert!(save_odt(&missing, &doc.model).is_err());

        // Control characters in the model.
        let mut control = doc.model.clone();
        if let Block::Paragraph(p) = &mut control.blocks[0] {
            p.runs[0] = Run::plain("bad\0text");
        }
        assert!(save_odt(&path, &control).is_err());

        // A title-level heading cannot be stored in ODT.
        let mut titled = doc.model.clone();
        titled.blocks.push(Block::Heading {
            source: Default::default(),
            level: 0,
            runs: vec![plain("Title")],
        });
        assert!(save_odt(&path, &titled).is_err());

        // Only web links can be stored.
        let mut linked = doc.model.clone();
        if let Block::Paragraph(p) = &mut linked.blocks[0] {
            p.runs[0] = Run {
                text: "mail".into(),
                style: RunStyle {
                    link: Some("mailto:a@b.c".into()),
                    ..Default::default()
                },
            };
        }
        assert!(save_odt(&path, &linked).is_err());

        // A document whose original carries omittable features refuses.
        let frame_path = temp_path("frame");
        fs::write(
            &frame_path,
            fixture(
                r#"<text:p>kept</text:p><draw:frame><draw:text-box><text:p>f</text:p></draw:text-box></draw:frame>"#,
                &[],
            ),
        )
        .unwrap();
        let framed_bytes = fs::read(&frame_path).unwrap();
        let framed = read_odt(&framed_bytes).unwrap();
        assert!(save_odt(&frame_path, &framed.model).is_err());
        assert_eq!(fs::read(&frame_path).unwrap(), framed_bytes);
        let _ = fs::remove_file(&frame_path);

        // Every refusal above left the original untouched.
        assert_eq!(fs::read(&path).unwrap(), original);
        fs::remove_file(&path).unwrap();
    }

    /// Applies `edit` to a package with this body and returns the saved
    /// `content.xml` with the re-read model.
    fn edit_and_save(
        label: &str,
        body: &str,
        styles: &str,
        edit: impl FnOnce(&mut Document),
    ) -> (String, String, Document) {
        let path = temp_path(label);
        let package = fixture_with_styles(body, styles, &[]);
        let before = String::from_utf8(member_bytes(&package, CONTENT_XML)).unwrap();
        fs::write(&path, package).unwrap();
        let mut model = read_odt(&fs::read(&path).unwrap()).unwrap().model;
        edit(&mut model);
        let saved = save_odt(&path, &model).expect("save succeeds");
        let xml = String::from_utf8(member_bytes(&fs::read(&path).unwrap(), CONTENT_XML)).unwrap();
        fs::remove_file(&path).unwrap();
        assert!(preserves(&model, &saved.model));
        (before, xml, saved.model)
    }

    #[test]
    fn save_keeps_markup_outside_the_model_byte_for_byte() {
        let styles = r#"<style:style style:name="P1" style:family="paragraph" style:parent-style-name="Quote"><style:paragraph-properties fo:margin-left="2cm"/><style:text-properties fo:font-weight="bold"/></style:style><style:style style:name="T1" style:family="text"><style:text-properties style:font-name="Garamond" fo:letter-spacing="2pt"/></style:style>"#;
        let body = r#"<text:p text:style-name="P1">Quoted</text:p><text:p text:style-name="P1">see <text:a xlink:type="simple" xlink:href="https://example.net" text:style-name="Internet_20_link">the <text:span text:style-name="T1">fancy</text:span> site</text:a> now</text:p><table:table table:style-name="Wide"><table:table-column table:style-name="Col.A"/><table:table-row><table:table-cell table:style-name="Shaded"><text:p text:style-name="P1">cell</text:p></table:table-cell></table:table-row></table:table>"#;
        // Nothing changed: the part is identical.
        let (before, same, _) = edit_and_save("lossless-same", body, styles, |_| {});
        assert_eq!(same, before);

        // Insert "really " before "fancy" (bytes 8.. of paragraph two).
        let (before, xml, model) = edit_and_save("lossless-edit", body, styles, |model| {
            let text = plain_text(model);
            let at = text.find("fancy").unwrap() + 1;
            crate::document_text::replace_range(model, at..at + 4, "ANCY").unwrap();
        });
        assert_eq!(xml, before.replace("fancy", "fANCY"));
        assert!(model.blocks[0].runs().unwrap()[0].style().bold);
    }

    #[test]
    fn formatting_builds_on_the_original_span_and_paragraph_styles() {
        let styles = r#"<style:style style:name="P1" style:family="paragraph"><style:text-properties fo:font-weight="bold"/></style:style><style:style style:name="T1" style:family="text"><style:text-properties style:font-name="Garamond" style:text-line-through-style="solid" style:text-underline-style="solid"/></style:style>"#;
        let body = r#"<text:p text:style-name="P1">all <text:span text:style-name="T1">marked</text:span></text:p>"#;
        let (_, xml, model) = edit_and_save("nested-style", body, styles, |model| {
            let style = model.blocks[0].runs().unwrap()[1].style().clone();
            assert!(style.bold && style.strikethrough && style.underline);
            toggle_bold(model, 0..10);
            crate::document_text::toggle_strikethrough(model, 4..10);
        });
        // The font stays on the authored span; corrections nest inside it.
        assert!(
            xml.contains(r#"<text:span text:style-name="T1"><text:span text:style-name="Omni"#)
        );
        assert!(xml.contains(r#"<text:p text:style-name="P1"><text:span"#));
        let runs = model.blocks[0].runs().unwrap();
        assert!(
            runs.iter()
                .all(|run| !run.style().bold && !run.style().strikethrough)
        );
        assert!(runs[1].style().underline);
    }

    #[test]
    fn list_changes_split_the_original_list_and_keep_its_items() {
        let styles = r#"<text:list-style style:name="L1"><text:list-level-style-number text:level="1" style:num-format="a"/></text:list-style>"#;
        let body = r#"<text:list text:style-name="L1"><text:list-item><text:p>a</text:p></text:list-item><text:list-item><text:p>b</text:p><text:list><text:list-item><text:p>nested</text:p></text:list-item></text:list></text:list-item><text:list-item><text:p>c</text:p></text:list-item></text:list><text:p>x</text:p><text:p>y</text:p>"#;
        let (_, xml, model) = edit_and_save("list-split", body, styles, |model| {
            // Take "nested" out, and make "x" and "y" one new list.
            let at = plain_text(model).find("nested").unwrap();
            set_list(model, at..at, None);
            let at = plain_text(model).find("x").unwrap();
            set_list(model, at..at + 4, Some(ListKind::Bullet));
        });
        assert!(xml.contains(r#"<text:list text:style-name="L1"><text:list-item><text:p>a</text:p></text:list-item><text:list-item><text:p>b</text:p></text:list-item></text:list><text:p>nested</text:p><text:list text:style-name="L1" text:continue-numbering="true"><text:list-item><text:p>c</text:p></text:list-item></text:list>"#), "{xml}");
        assert!(xml.contains(r#"<text:list text:style-name="OmniBulletList"><text:list-item><text:p>x</text:p></text:list-item><text:list-item><text:p>y</text:p></text:list-item></text:list>"#), "{xml}");
        assert_eq!(plain_text(&model), "a\n\nb\n\nnested\n\nc\n\nx\n\ny");
    }

    #[test]
    fn white_space_reads_collapsed_and_writes_explicit() {
        let body = "<text:p>\n   one\n   two <text:span> three</text:span><text:s text:c=\"2\"/>four</text:p>";
        let (_, xml, model) = edit_and_save("spaces", body, "", |model| {
            assert_eq!(plain_text(model), "one two three  four");
            crate::document_text::replace_range(model, 3..4, "   ").unwrap();
        });
        assert_eq!(plain_text(&model), "one   two three  four");
        assert!(xml.contains("one <text:s/><text:s/>two"), "{xml}");
    }

    #[test]
    fn heading_changes_keep_direct_formatting_and_use_defined_heading_styles() {
        let path = temp_path("heading-style");
        let styles = r#"<style:style style:name="P1" style:family="paragraph" style:parent-style-name="Standard"><style:paragraph-properties fo:text-align="center"/></style:style>"#;
        let named = format!(
            r#"<office:document-styles xmlns:office="{NS_OFFICE}" xmlns:style="{NS_STYLE}"><office:styles><style:style style:name="Heading_20_2" style:family="paragraph"/></office:styles></office:document-styles>"#
        );
        fs::write(
            &path,
            fixture_with_styles(
                r#"<text:p text:style-name="P1">one</text:p><text:p text:style-name="Standard">two</text:p>"#,
                styles,
                &[("styles.xml", named.as_bytes())],
            ),
        )
        .unwrap();
        let mut model = read_odt(&fs::read(&path).unwrap()).unwrap().model;
        set_heading(&mut model, 0..8, Some(2));
        save_odt(&path, &model).unwrap();
        let xml = String::from_utf8(member_bytes(&fs::read(&path).unwrap(), CONTENT_XML)).unwrap();
        assert!(xml.contains(r#"style:parent-style-name="Heading_20_2"><style:paragraph-properties fo:text-align="center"/>"#), "{xml}");
        assert!(
            xml.contains(
                r#"<text:h text:style-name="Heading_20_2" text:outline-level="2">two</text:h>"#
            ),
            "{xml}"
        );
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn comments_inside_table_cells_refuse_instead_of_dropping() {
        let body = r#"<table:table><table:table-row><table:table-cell><office:annotation/><text:p>a</text:p></table:table-cell></table:table-row></table:table>"#;
        let doc = read_odt(&fixture(body, &[])).unwrap();
        assert_eq!(doc.omissions, vec!["comments"]);
    }

    #[test]
    fn size_color_and_alignment_read_from_styles_and_survive_edits() {
        let styles = r##"<style:style style:name="P1" style:family="paragraph"><style:paragraph-properties fo:text-align="end"/><style:text-properties fo:font-size="18pt"/></style:style><style:style style:name="T1" style:family="text"><style:text-properties fo:color="#C00000" fo:font-size="0.5in"/></style:style><style:style style:name="T2" style:family="text"><style:text-properties fo:font-size="80%"/></style:style>"##;
        let body = r#"<text:p text:style-name="P1">big <text:span text:style-name="T1">red</text:span> <text:span text:style-name="T2">relative</text:span></text:p><text:p>plain</text:p><text:p text:style-name="P1"/>"#;
        let (before, xml, model) = edit_and_save("fidelity", body, styles, |model| {
            let runs = model.blocks[0].runs().unwrap();
            let look = |run: &Run| (run.style().size, run.style().color, run.style().align);
            assert_eq!(look(&runs[0]), (Some(1800), None, Some(Align::Right)));
            assert_eq!(
                look(&runs[1]),
                (Some(3600), Some([0xc0, 0, 0]), Some(Align::Right))
            );
            assert_eq!(look(&runs[3]).0, Some(1800), "relative sizes keep the base");
            assert_eq!(
                look(&model.blocks[1].runs().unwrap()[0]),
                (None, None, None)
            );
            // Bold replaces the fully described span; its look moves along.
            toggle_bold(model, 4..7);
            // Text typed into an empty paragraph takes the paragraph's look.
            let end = plain_text(model).len();
            crate::document_text::replace_range(model, end..end, "new").unwrap();
        });
        let red = &model.blocks[0].runs().unwrap()[1];
        assert!(red.style().bold);
        assert_eq!(red.style().size, Some(3600));
        assert_eq!(red.style().color, Some([0xc0, 0, 0]));
        assert_eq!(model.blocks[2].runs().unwrap()[0].style().size, Some(1800));
        // Untouched content and styles keep their bytes.
        assert!(xml.contains(r#"<text:p>plain</text:p><text:p text:style-name="P1">new</text:p>"#));
        assert!(xml.contains(styles) && before.contains(styles));
    }

    const PICTURE: &str = r#"<draw:frame draw:style-name="fr1" svg:width="2cm" xmlns:svg="urn:oasis:names:tc:opendocument:xmlns:svg-compatible:1.0"><draw:image xlink:href="Pictures/a.png"/><svg:title>A chart</svg:title></draw:frame>"#;

    #[test]
    fn image_frames_read_as_blocks_and_stay_in_place_through_edits() {
        let body = format!(
            r#"{PICTURE}<text:p>before <text:span>{PICTURE}</text:span>after</text:p><text:p>{PICTURE}</text:p>"#
        );
        let (before, xml, model) = edit_and_save("frames", &body, "", |model| {
            let kinds: Vec<_> = model
                .blocks
                .iter()
                .map(|block| matches!(block, Block::Frame { .. }))
                .collect();
            assert_eq!(kinds, [true, true, false, true, false]);
            let Block::Frame { image, title, .. } = &model.blocks[0] else {
                unreachable!();
            };
            assert_eq!(image.as_deref(), Some("Pictures/a.png"));
            assert_eq!(title.as_deref(), Some("A chart"));
            assert_eq!(plain_text(model), "before after\n\n");
            // Edit on both sides of the inline image, then beside the last.
            crate::document_text::replace_range(model, 0..6, "Before").unwrap();
            crate::document_text::replace_range(model, 7..12, "it").unwrap();
            toggle_bold(model, 0..9);
            crate::document_text::replace_range(model, 11..11, "caption").unwrap();
        });
        assert_eq!(xml.matches(PICTURE).count(), 3, "{xml}");
        assert_eq!(before.matches(PICTURE).count(), 3);
        assert_eq!(plain_text(&model), "Before it\n\ncaption");
        // The inline image sits between the two edited words, inside the bold
        // span both now share.
        assert!(xml.contains(&format!("Before {PICTURE}it")), "{xml}");
    }

    #[test]
    fn only_plain_image_frames_stopped_refusing() {
        let reason = |body: &str| match save_verdict(&read_odt(&fixture(body, &[])).unwrap()) {
            SaveVerdict::Editable => String::new(),
            SaveVerdict::CopyOnly { reason } => reason,
        };
        assert_eq!(reason(&format!("<text:p>{PICTURE}</text:p>")), "");
        for (body, what) in [
            (
                "<text:p><draw:frame><draw:text-box><text:p>t</text:p></draw:text-box></draw:frame></text:p>".to_owned(),
                "frames with text boxes",
            ),
            (
                "<text:p><draw:frame><draw:object/><draw:image/></draw:frame></text:p>".to_owned(),
                "embedded objects",
            ),
            ("<draw:frame/>".to_owned(), "frames without an image"),
            (
                format!("<table:table><table:table-row><table:table-cell><text:p>{PICTURE}</text:p></table:table-cell></table:table-row></table:table>"),
                "images inside table cells",
            ),
            (format!("<text:p>{PICTURE}<office:annotation/></text:p>"), "comments"),
            (format!("<text:tracked-changes/><text:p>{PICTURE}</text:p>"), "tracked changes"),
            (format!(r#"<text:p>{PICTURE}</text:p><text:h text:outline-level="7">h</text:h>"#), "deep heading levels"),
            (format!("<text:p>{PICTURE}<text:unknown/></text:p>"), "unsupported markup (<text:unknown>)"),
        ] {
            assert_eq!(reason(&body), format!("Saving would drop {what}."));
        }
    }

    #[test]
    fn structural_edits_insert_and_remove_elements_in_place() {
        use crate::document_text::{add_paragraph, remove_paragraphs, replace_range};
        let styles = r#"<style:style style:name="P1" style:family="paragraph"><style:paragraph-properties fo:text-align="center"/></style:style>"#;
        let body = r#"<text:sequence-decls/><text:p text:style-name="P1" xml:id="k">onetwo</text:p><text:list text:style-name="L"><text:list-item><text:p>a</text:p><text:list><text:list-item><text:p>nested</text:p></text:list-item></text:list></text:list-item><text:list-item><text:p>b</text:p></text:list-item></text:list><table:table><table:table-row><table:table-cell><text:p>t</text:p></table:table-cell></table:table-row></table:table>"#;
        let (_, xml, model) = edit_and_save("structure", body, styles, |model| {
            let find = |model: &Document, what: &str| plain_text(model).find(what).unwrap();
            replace_range(model, 3..3, "\n\n").unwrap();
            // A new item between "a" and its nested list.
            let at = find(model, "\n\na") + 3;
            replace_range(model, at..at, "\n\nnew").unwrap();
            // The last item goes, and a paragraph follows the table.
            let at = find(model, "\n\nb\n") + 2;
            remove_paragraphs(model, at..at).unwrap();
            let end = plain_text(model).len();
            let caret = add_paragraph(model, end);
            replace_range(model, caret..caret, "after").unwrap();
        });
        assert!(xml.contains(r#"<text:sequence-decls/><text:p text:style-name="P1" xml:id="k">one</text:p><text:p text:style-name="P1">two</text:p><text:list text:style-name="L"><text:list-item><text:p>a</text:p></text:list-item><text:list-item><text:p>new</text:p><text:list><text:list-item><text:p>nested</text:p></text:list-item></text:list></text:list-item></text:list><table:table>"#), "{xml}");
        assert!(
            xml.contains("</table:table><text:p>after</text:p></office:text>"),
            "{xml}"
        );
        assert_eq!(
            plain_text(&model),
            "one\n\ntwo\n\na\n\nnew\n\nnested\n\nt\n\nafter"
        );
    }

    #[test]
    fn paragraphs_grow_from_and_shrink_to_an_empty_document() {
        use crate::document_text::{add_paragraph, remove_paragraphs, replace_range};
        let (_, xml, _) = edit_and_save("grow", "", "", |model| {
            add_paragraph(model, 0);
            replace_range(model, 0..0, "first\n\nsecond").unwrap();
            set_list(model, 0..14, Some(ListKind::Ordered));
        });
        assert_eq!(xml.matches("<text:list ").count(), 1, "one list: {xml}");
        assert_eq!(xml.matches("<text:list-item>").count(), 2);
        let (_, xml, _) =
            edit_and_save("shrink", "<text:p>a</text:p><text:p>b</text:p>", "", |m| {
                remove_paragraphs(m, 0..4).unwrap();
            });
        assert!(
            xml.contains("<office:text><text:p></text:p></office:text>"),
            "{xml}"
        );
    }

    #[test]
    fn merged_paragraphs_keep_every_image_and_their_own_look() {
        use crate::document_text::replace_range;
        let styles = r##"<style:style style:name="Big" style:family="paragraph"><style:paragraph-properties fo:text-align="end"/><style:text-properties fo:font-size="20pt" fo:color="#0000ff"/></style:style>"##;
        let body = format!(
            r#"<text:p>one{PICTURE}</text:p><text:p text:style-name="Big">{PICTURE}two</text:p><text:p>three</text:p>"#
        );
        let (_, xml, model) = edit_and_save("merge", &body, styles, |model| {
            replace_range(model, 3..5, "").unwrap();
        });
        assert_eq!(xml.matches(PICTURE).count(), 2);
        assert_eq!(plain_text(&model), "onetwo\n\nthree");
        let runs = model.blocks[2].runs().unwrap();
        let moved = runs.iter().find(|run| run.as_text() == "two").unwrap();
        // The moved text keeps its size and color but joins the line.
        assert_eq!(moved.style().size, Some(2000));
        assert_eq!(moved.style().color, Some([0, 0, 255]));
        assert_eq!(moved.style().align, None);
    }

    #[test]
    fn cell_edits_rewrite_only_the_changed_cell() {
        let body = r#"<table:table table:style-name="T"><table:table-column table:style-name="C"/><table:table-header-rows><table:table-row><table:table-cell table:style-name="H"><text:p text:style-name="P">head</text:p></table:table-cell><table:table-cell/></table:table-row></table:table-header-rows><table:table-row><table:table-cell><text:p>a</text:p><text:p>b</text:p></table:table-cell><table:table-cell><text:p>c</text:p></table:table-cell></table:table-row></table:table>"#;
        let (before, xml, model) = edit_and_save("cells", body, "", |model| {
            // "head\t\n\na\nb\tc"
            crate::document_text::replace_range(model, 9..10, "B").unwrap();
            crate::document_text::replace_range(model, 5..5, "filled").unwrap();
        });
        assert_eq!(plain_text(&model), "head\tfilled\n\na\nB\tc");
        assert_eq!(
            xml,
            before
                .replace("<text:p>b</text:p>", "<text:p>B</text:p>")
                .replace(
                    "<table:table-cell/>",
                    "<table:table-cell><text:p>filled</text:p></table:table-cell>"
                )
        );
        let repeated = r#"<table:table><table:table-row><table:table-cell table:number-columns-repeated="2"><text:p>x</text:p></table:table-cell></table:table-row></table:table>"#;
        let doc = read_odt(&fixture(repeated, &[])).unwrap();
        assert_eq!(doc.omissions, ["repeated table cells"]);
    }

    #[test]
    fn hidden_text_is_recorded_by_source_and_kept_in_the_model() {
        let common = r#"<?xml version="1.0"?><office:document-styles xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:style="urn:oasis:names:tc:opendocument:xmlns:style:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:styles><style:style style:name="Secret" style:family="text"><style:text-properties text:display="none"/></style:style><style:style style:name="Private" style:family="paragraph"><style:text-properties text:display="none"/></style:style></office:styles></office:document-styles>"#;
        let automatic = r#"
            <style:style style:name="T1" style:family="text"><style:text-properties text:display="none"/></style:style>
            <style:style style:name="T2" style:family="text" style:parent-style-name="Secret"/>
            <style:style style:name="T3" style:family="text"><style:text-properties text:display="true"/></style:style>
            <style:style style:name="P1" style:family="paragraph" style:parent-style-name="Private"/>
        "#;
        let body = r#"
            <text:p>keep <text:span text:style-name="T1">direct</text:span><text:span text:style-name="T2">inherited</text:span><text:span text:style-name="Secret">common</text:span></text:p>
            <text:p text:style-name="P1">whole <text:span text:style-name="T3">shown</text:span></text:p>
            <text:p><text:hidden-paragraph text:is-hidden="true" text:condition="ooow:1"/>field</text:p>
            <text:p text:style-name="P1"><draw:frame><draw:image xlink:href="Pictures/a.png"/></draw:frame></text:p>
        "#;
        let doc = read_odt(&fixture_with_styles(
            body,
            automatic,
            &[("styles.xml", common.as_bytes())],
        ))
        .unwrap();
        let mut hidden = Vec::new();
        let mut shown = Vec::new();
        let mut frames = 0;
        for block in &doc.model.blocks {
            if let Block::Frame { source, .. } = block {
                frames += usize::from(doc.hidden.contains(&source.index().unwrap()));
            }
            for run in block.runs().unwrap_or_default() {
                let secret = run
                    .style()
                    .source
                    .index()
                    .is_some_and(|i| doc.hidden.contains(&i));
                (if secret { &mut hidden } else { &mut shown }).push(run.as_text());
            }
        }
        assert_eq!(shown, ["keep ", "shown"]);
        assert_eq!(hidden, ["direct", "inherited", "common", "whole ", "field"]);
        assert_eq!(frames, 1, "a picture in a hidden paragraph is hidden");
    }

    #[test]
    fn a_hidden_paragraph_field_nested_in_a_span_hides_the_whole_paragraph() {
        let body = r#"
            <text:p>before <text:a xlink:href="https://example.net"><text:span><text:hidden-paragraph text:is-hidden="true" text:condition="ooow:1"/>secret</text:span></text:a></text:p>
            <text:p>visible</text:p>
        "#;
        let doc = read_odt(&fixture(body, &[])).unwrap();
        for block in &doc.model.blocks {
            for run in block.runs().unwrap_or_default() {
                let hidden = run
                    .style()
                    .source
                    .index()
                    .is_some_and(|i| doc.hidden.contains(&i));
                assert_eq!(hidden, run.as_text() != "visible", "{}", run.as_text());
            }
        }
    }

    #[test]
    fn named_styles_show_emphasis_without_entering_the_model() {
        let common = r#"<?xml version="1.0"?><office:document-styles xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:style="urn:oasis:names:tc:opendocument:xmlns:style:1.0" xmlns:fo="urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0"><office:styles><style:style style:name="Strong_20_Emphasis" style:family="text"><style:text-properties fo:font-weight="bold"/></style:style><style:style style:name="Emphasis" style:family="text"><style:text-properties fo:font-style="italic"/></style:style><style:style style:name="Heading" style:family="paragraph"><style:text-properties fo:font-weight="bold"/></style:style></office:styles></office:document-styles>"#;
        let styles = r#"<style:style style:name="T1" style:family="text" style:parent-style-name="Strong_20_Emphasis"><style:text-properties fo:font-style="italic"/></style:style>"#;
        let body = r#"<text:h text:style-name="Heading" text:outline-level="1">H</text:h><text:p>a<text:span text:style-name="Strong_20_Emphasis">b</text:span><text:span text:style-name="Emphasis">c</text:span><text:span text:style-name="T1">d</text:span></text:p>"#;
        let package = fixture_with_styles(body, styles, &[(STYLES_XML, common.as_bytes())]);
        let doc = read_odt(&package).unwrap();
        assert!(
            doc.model.blocks[0].runs().unwrap()[0]
                .style()
                .source
                .index()
                .is_some_and(|i| !doc.styled.contains_key(&i)),
            "headings keep their look"
        );
        let runs = doc.model.blocks[1].runs().unwrap();
        let shown: Vec<_> = (runs.iter())
            .map(|run| {
                let look = run.style().source.index().and_then(|i| doc.styled.get(&i));
                (run.as_text(), look.map(|look| (look.bold, look.italic)))
            })
            .collect();
        assert_eq!(
            shown,
            [
                ("a", None),
                ("b", Some((true, false))),
                ("c", Some((false, true))),
                ("d", Some((true, true))),
            ]
        );
        assert!(!runs[1].style().bold, "a save must not write it as its own");
    }
}
