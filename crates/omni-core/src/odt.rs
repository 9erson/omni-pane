//! OpenDocument Text (`.odt`) reader, writer, and save-honesty classifier,
//! all pure and GPUI-free. Maps ODT body content (headings, paragraphs,
//! styled spans, lists, bounded tables) into the shared document-text
//! model; features outside the bounded model surface as structured
//! omission notices and refuse to save, never dropping silently. Saves
//! rewrite only `content.xml` inside the original package, preserving
//! every other package member byte-for-byte.

use std::fs::{self, File};
use std::io::Read as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::document_text::{Block, Cell, Document, ListKind, ListMark, Paragraph, Run, RunStyle};
use anyhow::{Context, Result, ensure};

/// Zip `mimetype` member value identifying an OpenDocument Text package.
pub const ODT_MIMETYPE: &str = "application/vnd.oasis.opendocument.text";

const CONTENT_XML: &str = "content.xml";
const MIMETYPE_XML: &str = "mimetype";

const NS_OFFICE: &str = "urn:oasis:names:tc:opendocument:xmlns:office:1.0";
const NS_TEXT: &str = "urn:oasis:names:tc:opendocument:xmlns:text:1.0";
const NS_STYLE: &str = "urn:oasis:names:tc:opendocument:xmlns:style:1.0";
const NS_FO: &str = "urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0";
const NS_TABLE: &str = "urn:oasis:names:tc:opendocument:xmlns:table:1.0";
const NS_DRAW: &str = "urn:oasis:names:tc:opendocument:xmlns:drawing:1.0";
const NS_XLINK: &str = "http://www.w3.org/1999/xlink";

/// Deepest list nesting the model preserves; deeper input clamps here.
use crate::document_text::MAX_LIST_DEPTH;

/// An ODT document mapped into the shared model plus the structured
/// omission notices for every feature outside the bounded model, in
/// first-seen order, deduplicated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OdtDocument {
    pub model: Document,
    pub omissions: Vec<String>,
}

/// Save-honesty verdict for one ODT document: editable when every parsed
/// feature survives a save; otherwise a refusal whose reason names what
/// would be lost.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveVerdict {
    Editable,
    CopyOnly { reason: String },
}

/// Classifies whether a save would honestly preserve the document. Any
/// omission means content would drop on a save, so the document refuses.
pub fn save_verdict(doc: &OdtDocument) -> SaveVerdict {
    if doc.omissions.is_empty() {
        SaveVerdict::Editable
    } else {
        let reason = doc
            .omissions
            .iter()
            .map(|label| format!("Saving would drop {label}"))
            .collect::<Vec<_>>()
            .join("; ");
        SaveVerdict::CopyOnly {
            reason: format!("{reason}."),
        }
    }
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
    let content = std::str::from_utf8(&content)
        .map_err(|_| anyhow::anyhow!("content.xml is not valid UTF-8"))?
        .to_owned();
    parse_content(&content)
}

/// The `style:family="text"` character styles referenced by `text:span`,
/// resolved to the bounded run flags.
type TextStyles = std::collections::HashMap<String, RunStyle>;

/// `list style name -> level (1-based) -> kind` for list numbering flavor.
type ListStyles = std::collections::HashMap<String, std::collections::HashMap<u8, ListKind>>;

fn parse_content(xml: &str) -> Result<OdtDocument> {
    let doc = roxmltree::Document::parse(xml)
        .map_err(|err| anyhow::anyhow!("content.xml is malformed: {err}"))?;
    let root = doc.root_element();
    ensure!(
        root.has_tag_name((NS_OFFICE, "document-content")),
        "content.xml has no OpenDocument content root"
    );
    let mut text_styles = TextStyles::new();
    let mut list_styles = ListStyles::new();
    for styles in root.children() {
        if styles.is_element() && styles.has_tag_name((NS_OFFICE, "automatic-styles")) {
            for style in styles.children().filter(|node| node.is_element()) {
                if style.has_tag_name((NS_STYLE, "style")) {
                    if let (Some(name), Some(def)) =
                        (style.attribute((NS_STYLE, "name")), text_style_of(style))
                    {
                        text_styles.insert(name.to_owned(), def);
                    }
                } else if style.has_tag_name((NS_TEXT, "list-style")) {
                    if let Some(name) = style.attribute((NS_STYLE, "name")) {
                        list_styles.insert(name.to_owned(), list_levels_of(style));
                    }
                }
            }
        }
    }
    let body = root
        .children()
        .find(|node| node.is_element() && node.has_tag_name((NS_OFFICE, "body")))
        .context("content.xml has no body")?;
    let text = body
        .children()
        .find(|node| node.is_element() && node.has_tag_name((NS_OFFICE, "text")))
        .context("content.xml has no text body")?;
    let mut parser = BodyParser {
        text_styles: &text_styles,
        list_styles: &list_styles,
        omissions: Vec::new(),
        blocks: Vec::new(),
        truncated: false,
    };
    parser.walk_body(&text);
    Ok(OdtDocument {
        model: Document {
            blocks: parser.blocks,
        },
        omissions: parser.omissions,
    })
}

/// Bounded inline flags of one automatic text style.
fn text_style_of(style: roxmltree::Node) -> Option<RunStyle> {
    if style.attribute((NS_STYLE, "family")) != Some("text") {
        return None;
    }
    let properties = style
        .children()
        .find(|node| node.is_element() && node.has_tag_name((NS_STYLE, "text-properties")))?;
    let bold = properties
        .attribute((NS_FO, "font-weight"))
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("bold"));
    let italic = properties
        .attribute((NS_FO, "font-style"))
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("italic"));
    let underline = properties
        .attribute((NS_STYLE, "text-underline-style"))
        .is_some_and(|value| !value.trim().eq_ignore_ascii_case("none"));
    if !bold && !italic && !underline {
        return None;
    }
    Some(RunStyle {
        bold,
        italic,
        underline,
        link: None,
    })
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
    text_styles: &'a TextStyles,
    list_styles: &'a ListStyles,
    omissions: Vec<String>,
    blocks: Vec<Block>,
    truncated: bool,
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

    fn walk_body(&mut self, parent: &roxmltree::Node) {
        for node in parent.children() {
            if !node.is_element() || self.truncated {
                continue;
            }
            if node.has_tag_name((NS_TEXT, "h")) {
                let raw = node
                    .attribute((NS_TEXT, "outline-level"))
                    .and_then(|value| value.trim().parse::<u8>().ok())
                    .unwrap_or(1);
                if raw > 6 {
                    self.omits("deep heading levels");
                }
                let level = raw.min(6);
                let runs = self.inline_runs(&node, &RunStyle::default());
                self.push_block(Block::Heading { level, runs });
            } else if node.has_tag_name((NS_TEXT, "p")) {
                let paragraph = self.paragraph_of(&node, None);
                self.push_block(Block::Paragraph(paragraph));
            } else if node.has_tag_name((NS_TEXT, "list")) {
                self.walk_list(&node, 1, None);
            } else if node.has_tag_name((NS_TABLE, "table")) {
                self.walk_table(&node);
            } else if node.has_tag_name((NS_TEXT, "tracked-changes")) {
                self.omits("tracked changes");
            } else if node.has_tag_name((NS_DRAW, "frame")) {
                self.omits("frames");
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

    fn walk_list(&mut self, list: &roxmltree::Node, level: u8, inherited: Option<&str>) {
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
                        self.push_block(Block::Paragraph(paragraph));
                    } else if item.has_tag_name((NS_TEXT, "h")) {
                        let runs = self.inline_runs(&item, &RunStyle::default());
                        self.push_block(Block::Heading { level: 1, runs });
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
            .and_then(|name| self.list_styles.get(name))
            .and_then(|levels| levels.get(&level).or_else(|| levels.get(&1)))
            .copied()
            .unwrap_or(ListKind::Bullet)
    }

    fn walk_table(&mut self, table: &roxmltree::Node) {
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
        self.push_block(Block::Table { rows });
    }

    fn table_row(&mut self, row: &roxmltree::Node) -> Vec<Cell> {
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
                let mut paragraphs = Vec::new();
                for child in node.children().filter(|child| child.is_element()) {
                    if child.has_tag_name((NS_TEXT, "p")) {
                        paragraphs.push(self.paragraph_of(&child, None));
                    } else if child.has_tag_name((NS_DRAW, "frame")) {
                        self.omits("frames");
                    } else if child.has_tag_name((NS_TABLE, "table")) {
                        self.omits("nested tables");
                    } else if !child.has_tag_name((NS_OFFICE, "annotation"))
                        && !child.has_tag_name((NS_OFFICE, "annotation-end"))
                    {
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
    fn paragraph_of(&mut self, node: &roxmltree::Node, list: Option<ListMark>) -> Paragraph {
        let runs = self.inline_runs(&node, &RunStyle::default());
        Paragraph { runs, list }
    }

    /// Collects the bounded inline content of `node` at the given base
    /// style: text nodes, styled spans, web links, tabs, line breaks and
    /// multi-space runs. Everything else omits with a label and skips.
    fn inline_runs(&mut self, node: &roxmltree::Node, base: &RunStyle) -> Vec<Run> {
        let mut runs = Vec::new();
        self.inline_into(node, base, &mut runs);
        runs
    }

    fn inline_into(&mut self, node: &roxmltree::Node, style: &RunStyle, runs: &mut Vec<Run>) {
        for child in node.children() {
            if child.is_text() {
                let text = child.text().unwrap_or_default();
                if !text.is_empty() {
                    runs.push(Run::Span {
                        text: text.to_owned(),
                        style: style.clone(),
                    });
                }
            } else if !child.is_element() {
                continue;
            } else if child.has_tag_name((NS_TEXT, "span")) {
                let mut inner = style.clone();
                if let Some(name) = child.attribute((NS_TEXT, "style-name"))
                    && let Some(def) = self.text_styles.get(name)
                {
                    inner.bold |= def.bold;
                    inner.italic |= def.italic;
                    inner.underline |= def.underline;
                }
                self.inline_into(&child, &inner, runs);
            } else if child.has_tag_name((NS_TEXT, "a")) {
                let href = child.attribute((NS_XLINK, "href")).map(str::to_owned);
                let mut inner = style.clone();
                match href {
                    Some(href) if href.starts_with("http://") || href.starts_with("https://") => {
                        inner.link = Some(href);
                        self.inline_into(&child, &inner, runs);
                    }
                    Some(_) => {
                        self.omits("non-web links");
                        inner.link = None;
                        self.inline_into(&child, &inner, runs);
                    }
                    None => self.inline_into(&child, &inner, runs),
                }
            } else if child.has_tag_name((NS_TEXT, "tab")) {
                runs.push(Run::Span {
                    text: "\t".into(),
                    style: style.clone(),
                });
            } else if child.has_tag_name((NS_TEXT, "line-break")) {
                runs.push(Run::Span {
                    text: "\n".into(),
                    style: style.clone(),
                });
            } else if child.has_tag_name((NS_TEXT, "s")) {
                let count = child
                    .attribute((NS_TEXT, "c"))
                    .and_then(|value| value.trim().parse().ok())
                    .unwrap_or(1)
                    .min(MAX_SPACES);
                if count > 0 {
                    runs.push(Run::Span {
                        text: " ".repeat(count),
                        style: style.clone(),
                    });
                }
            } else if child.has_tag_name((NS_TEXT, "soft-page-break")) {
                // Presentational hint; no content.
            } else if child.has_tag_name((NS_DRAW, "frame")) {
                self.omits("frames");
            } else if child.has_tag_name((NS_OFFICE, "annotation"))
                || child.has_tag_name((NS_OFFICE, "annotation-end"))
            {
                self.omits("comments");
            } else {
                let label = tag_label(child);
                self.omit(label);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Writer
// ---------------------------------------------------------------------------

/// Unique temp path beside `path` for an atomic save: pid plus an
/// invocation counter, so overlapping saves never share one temp file.
fn unique_temp_path(path: &Path) -> PathBuf {
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    path.with_extension(format!(
        "odt-{}-{}.omni-tmp",
        std::process::id(),
        SERIAL.fetch_add(1, Ordering::Relaxed)
    ))
}

/// Create a private sibling and remove only the file we created, even
/// on validation failure or a collision with another save.
fn staged<T>(path: &Path, write: impl FnOnce(File, &Path) -> Result<T>) -> Result<T> {
    use std::os::unix::fs::OpenOptionsExt;
    let temp = unique_temp_path(path);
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
    let mut runs = Vec::new();
    for block in &model.blocks {
        match block {
            Block::Heading { runs: inner, .. } => {
                ensure!(
                    *level_of(block) != 0,
                    "Title-style headings cannot be stored in ODT"
                );
                runs.extend(inner.iter());
            }
            Block::Paragraph(paragraph) => runs.extend(paragraph.runs.iter()),
            Block::Table { rows } => {
                for cell in rows.iter().flatten() {
                    for paragraph in &cell.paragraphs {
                        runs.extend(paragraph.runs.iter());
                    }
                }
            }
        }
    }
    for run in &runs {
        let Run::Span { text, style } = run;
        ensure!(
            text.chars().all(|ch| matches!(ch, '\n' | '\t')
                || (ch >= ' ' && !matches!(ch, '\u{fffe}' | '\u{ffff}'))),
            "Remove unsupported control characters before saving"
        );
        if let Some(href) = &style.link {
            ensure!(
                href.starts_with("http://") || href.starts_with("https://"),
                "Only web links can be stored in an ODT document"
            );
        }
    }
    Ok(())
}

/// Heading level of a block, for the title check in `validate_model`.
fn level_of(block: &Block) -> &u8 {
    match block {
        Block::Heading { level, .. } => level,
        _ => panic!("level_of called on a non-heading"),
    }
}

/// Merges adjacent runs carrying identical styles and drops empty runs.
/// Content-preserving, so a save may normalize before writing.
fn merge_runs(runs: &mut Vec<Run>) {
    let mut merged: Vec<Run> = Vec::with_capacity(runs.len());
    for run in runs.drain(..) {
        if run.as_text().is_empty() {
            continue;
        }
        let same = match (&merged.last(), &run) {
            (Some(Run::Span { style: prev, .. }), Run::Span { style, .. }) => prev == style,
            _ => false,
        };
        if same && let Some(Run::Span { text: prev, .. }) = merged.last_mut() {
            prev.push_str(run.as_text());
        } else {
            merged.push(run);
        }
    }
    *runs = merged;
}

fn merge_paragraph_runs(paragraph: &mut Paragraph) {
    merge_runs(&mut paragraph.runs);
}

/// Normalizes a model for saving: adjacent same-style runs merge and
/// empty runs drop, both content-preserving.
fn normalize(model: &Document) -> Document {
    let mut model = model.clone();
    for block in &mut model.blocks {
        match block {
            Block::Heading { runs, .. } => merge_runs(runs),
            Block::Paragraph(paragraph) => merge_paragraph_runs(paragraph),
            Block::Table { rows } => {
                for cell in rows.iter_mut().flatten() {
                    for paragraph in &mut cell.paragraphs {
                        merge_paragraph_runs(paragraph);
                    }
                }
            }
        }
    }
    model
}

/// Escapes XML special characters for text nodes and attribute values.
fn escape_xml(input: &str) -> String {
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

/// Writes run text: tabs and line breaks become ODT elements, everything
/// else is escaped text content.
fn write_run_text(out: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '\t' => out.push_str("<text:tab/>"),
            '\n' => out.push_str("<text:line-break/>"),
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            other => out.push(other),
        }
    }
}

/// Fixed automatic style names for the two list kinds.
const BULLET_STYLE: &str = "UL";
const ORDERED_STYLE: &str = "OL";

/// Deepest list depth used per kind, for generating list level styles.
fn max_list_depth(model: &Document) -> Vec<(ListKind, u8)> {
    let mut depths: Vec<(ListKind, u8)> = Vec::new();
    for block in &model.blocks {
        if let Block::Paragraph(paragraph) = block
            && let Some(mark) = paragraph.list
        {
            if let Some(entry) = depths.iter_mut().find(|(kind, _)| *kind == mark.kind) {
                entry.1 = entry.1.max(mark.depth);
            } else {
                depths.push((mark.kind, mark.depth));
            }
        }
    }
    depths
}

/// Assigns automatic text style names (`T1`, `T2`, ...) to every distinct
/// flagged run style used in the model.
fn text_style_names(model: &Document) -> Vec<(RunStyle, String)> {
    let mut names: Vec<(RunStyle, String)> = Vec::new();
    let mut name_of = |style: &RunStyle, names: &mut Vec<(RunStyle, String)>| {
        if !style.bold && !style.italic && !style.underline {
            return None;
        }
        if let Some((_, name)) = names.iter().find(|(known, _)| known == style) {
            return Some(name.clone());
        }
        let name = format!("T{}", names.len() + 1);
        names.push((style.clone(), name.clone()));
        Some(name)
    };
    for block in &model.blocks {
        match block {
            Block::Heading { runs, .. } | Block::Paragraph(Paragraph { runs, .. }) => {
                for run in runs {
                    let Run::Span { style, .. } = run;
                    name_of(style, &mut names);
                }
            }
            Block::Table { rows } => {
                for paragraph in rows
                    .iter()
                    .flat_map(|row| row.iter())
                    .flat_map(|cell| &cell.paragraphs)
                {
                    for run in &paragraph.runs {
                        let Run::Span { style, .. } = run;
                        name_of(style, &mut names);
                    }
                }
            }
        }
    }
    names
}

/// The full `content.xml` for a normalized model.
fn content_xml(model: &Document) -> String {
    let styles = text_style_names(model);
    let mut out = String::from(r#"<?xml version="1.0" encoding="UTF-8"?>"#);
    out.push_str(r#"<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:style="urn:oasis:names:tc:opendocument:xmlns:style:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" xmlns:fo="urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:xlink="http://www.w3.org/1999/xlink" office:version="1.2">"#);
    // Automatic styles: flagged character styles plus one list style per
    // used list kind, covering every level in use.
    let depths = max_list_depth(model);
    if !styles.is_empty() || !depths.is_empty() {
        out.push_str("<office:automatic-styles>");
        for (style, name) in &styles {
            out.push_str(&format!(
                r#"<style:style style:name="{name}" style:family="text"><style:text-properties"#,
            ));
            if style.bold {
                out.push_str(r#" fo:font-weight="bold""#);
            }
            if style.italic {
                out.push_str(r#" fo:font-style="italic""#);
            }
            if style.underline {
                out.push_str(r#" style:text-underline-style="solid""#);
            }
            out.push_str("/></style:style>");
        }
        for (kind, depth) in &depths {
            let (tag, extra) = match kind {
                ListKind::Bullet => ("text:list-level-style-bullet", r#" text:bullet-char="•""#),
                ListKind::Ordered => ("text:list-level-style-number", r#" style:num-format="1""#),
            };
            let name = match kind {
                ListKind::Bullet => BULLET_STYLE,
                ListKind::Ordered => ORDERED_STYLE,
            };
            out.push_str(&format!(r#"<text:list-style style:name="{name}">"#));
            for level in 1..=*depth + 1 {
                out.push_str(&format!(r#"<{tag} text:level="{level}"{extra}/>"#));
            }
            out.push_str("</text:list-style>");
        }
        out.push_str("</office:automatic-styles>");
    }
    out.push_str("<office:body><office:text>");
    let mut table_index = 0;
    for block in &model.blocks {
        match block {
            Block::Heading { level, runs } => {
                out.push_str(&format!(r#"<text:h text:outline-level="{level}">"#));
                write_runs(&mut out, runs, &styles);
                out.push_str("</text:h>");
            }
            Block::Paragraph(paragraph) => {
                write_paragraph(&mut out, paragraph, &styles);
            }
            Block::Table { rows } => {
                table_index += 1;
                let columns = rows.iter().map(|row| row.len()).max().unwrap_or(0);
                out.push_str(&format!(
                    r#"<table:table table:name="Table{table_index}"><table:table-column table:number-columns-repeated="{columns}"/>"#
                ));
                for row in rows {
                    out.push_str("<table:table-row>");
                    for cell in row {
                        out.push_str("<table:table-cell>");
                        for paragraph in &cell.paragraphs {
                            write_paragraph(&mut out, paragraph, &styles);
                        }
                        out.push_str("</table:table-cell>");
                    }
                    out.push_str("</table:table-row>");
                }
                out.push_str("</table:table>");
            }
        }
    }
    out.push_str("</office:text></office:body></office:document-content>");
    out
}

/// One paragraph; a list mark nests the paragraph in `depth + 1` list
/// levels of the matching list style.
fn write_paragraph(out: &mut String, paragraph: &Paragraph, styles: &[(RunStyle, String)]) {
    if let Some(mark) = paragraph.list {
        let style = match mark.kind {
            ListKind::Bullet => BULLET_STYLE,
            ListKind::Ordered => ORDERED_STYLE,
        };
        for _ in 0..=mark.depth {
            out.push_str(&format!(
                r#"<text:list text:style-name="{style}"><text:list-item>"#
            ));
        }
        write_paragraph_inner(out, paragraph, styles);
        for _ in 0..=mark.depth {
            out.push_str("</text:list-item></text:list>");
        }
    } else {
        write_paragraph_inner(out, paragraph, styles);
    }
}

fn write_paragraph_inner(out: &mut String, paragraph: &Paragraph, styles: &[(RunStyle, String)]) {
    out.push_str("<text:p>");
    write_runs(out, &paragraph.runs, styles);
    out.push_str("</text:p>");
}

/// One run: a web link wraps the span in `text:a`; flagged styles wrap
/// the text in their automatic `text:span`.
fn write_runs(out: &mut String, runs: &[Run], styles: &[(RunStyle, String)]) {
    for run in runs {
        let Run::Span { text, style } = run;
        if let Some(href) = &style.link {
            out.push_str(&format!(
                r#"<text:a xlink:type="simple" xlink:href="{}">"#,
                escape_xml(href)
            ));
        }
        let name = styles
            .iter()
            .find_map(|(known, name)| (known == style).then_some(name.as_str()));
        if let Some(name) = name {
            out.push_str(&format!(r#"<text:span text:style-name="{name}">"#));
        }
        write_run_text(out, text);
        if name.is_some() {
            out.push_str("</text:span>");
        }
        if style.link.is_some() {
            out.push_str("</text:a>");
        }
    }
}

/// Saves a shared-model document back into an existing `.odt` package:
/// only `content.xml` is rewritten, every other package member is copied
/// byte-for-byte. The staged temp package is verified by re-parsing
/// before the atomic rename, so a failed or dishonest save never damages
/// the original. Refuses when the original document carries features
/// outside the bounded model.
pub fn save_odt(path: &Path, model: &Document) -> Result<OdtDocument> {
    save_odt_guarded(path, model, &mut |_| Ok(()))
}

/// [`save_odt`] with the caller's conflict check. `guard` runs with `None`
/// before the package is read and with the verified staged file right before
/// the rename; an error from either leaves the original untouched.
pub fn save_odt_guarded(
    path: &Path,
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
    let normalized = normalize(model);
    let new_xml = content_xml(&normalized);
    let file = File::open(path).context("Cannot open the ODT file")?;
    let permissions = file.metadata()?.permissions();
    ensure!(!permissions.readonly(), "This ODT document is read-only");
    let mut src = zip::ZipArchive::new(file).context("Not a readable ODT package")?;
    let mimetype = read_member(&mut src, MIMETYPE_XML)?;
    let mimetype = String::from_utf8_lossy(&mimetype).trim().to_owned();
    ensure!(
        mimetype == ODT_MIMETYPE,
        "Not an OpenDocument text file (mimetype {mimetype:?})"
    );
    // Save honesty: an original carrying features outside the bounded
    // model refuses before anything is written.
    let original = read_member(&mut src, CONTENT_XML)?;
    let original = std::str::from_utf8(&original)
        .map_err(|_| anyhow::anyhow!("content.xml is not valid UTF-8"))?;
    let original = parse_content(original)?;
    if let SaveVerdict::CopyOnly { reason } = save_verdict(&original) {
        anyhow::bail!("{reason}");
    }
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
        file.set_permissions(permissions)?;
        file.sync_all()?;
        // Verify by re-parsing the staged package before the rename.
        let verified = read_odt(&fs::read(temp)?)?;
        ensure!(
            verified.model == normalized && verified.omissions.is_empty(),
            "ODT verification failed; the original file is unchanged"
        );
        guard(Some(temp))?;
        fs::rename(temp, path)?;
        Ok(verified)
    })
}

fn read_member<R: std::io::Read + std::io::Seek>(
    archive: &mut zip::ZipArchive<R>,
    name: &str,
) -> Result<Vec<u8>> {
    let mut entry = archive
        .by_name(name)
        .with_context(|| format!("Missing package member {name}"))?;
    let mut bytes = Vec::new();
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
        Run::Span {
            text: text.into(),
            style,
        }
    }

    fn para(runs: Vec<Run>) -> Block {
        Block::Paragraph(Paragraph { runs, list: None })
    }

    fn list_para(runs: Vec<Run>, kind: ListKind, depth: u8) -> Block {
        Block::Paragraph(Paragraph {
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
                model: Document {
                    blocks: vec![
                        Block::Heading {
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
        assert_eq!(doc.omissions, vec!["tracked changes", "frames"]);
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
                rows: vec![vec![
                    Cell {
                        paragraphs: vec![Paragraph {
                            runs: vec![plain("a")],
                            list: None,
                        }],
                    },
                    Cell {
                        paragraphs: vec![Paragraph {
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
            level: 0,
            runs: vec![plain("Title")],
        });
        assert!(save_odt(&path, &titled).is_err());

        // Only web links can be stored.
        let mut linked = doc.model.clone();
        if let Block::Paragraph(p) = &mut linked.blocks[0] {
            p.runs[0] = Run::Span {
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
}
