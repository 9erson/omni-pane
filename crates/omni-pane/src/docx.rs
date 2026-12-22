use super::name;
use gpui::{
    App, Context, FocusHandle, Focusable, FontStyle, FontWeight, Hsla, ObjectFit, Render,
    UnderlineStyle, Window, div, hash, img, prelude::*, px, relative,
};
use gpui_component::{
    ActiveTheme, Sizable,
    button::Button,
    menu::{ContextMenuExt, PopupMenu, PopupMenuItem},
};
use omni_core::{MediaState, Resource, viewer::doc_format_from_extension};
use quick_xml::{
    Decoder, Reader,
    events::{BytesStart, Event},
    name::LocalName,
};
use std::{
    collections::HashMap,
    fs,
    io::Read as _,
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

// ---------------------------------------------------------------------------
// Parsing (GPUI-free, unit-tested)
// ---------------------------------------------------------------------------

/// Body blocks materialized before parsing stops cleanly.
pub(crate) const MAX_BLOCKS: usize = 20_000;
/// Inline images extracted, first by document order.
pub(crate) const MAX_INLINE_IMAGES: u32 = 50;
/// Inline images are downscaled to fit this box (content width at 2× retina)
/// so decode memory stays bounded regardless of the embedded resolution.
const MAX_INLINE_DIM: u32 = 1600;
/// Refuse to decode an embedded media entry whose stored bytes exceed this.
const MAX_MEDIA_ENTRY_BYTES: u64 = 64 * 1024 * 1024;
/// Deepest list nesting rendered; deeper levels clamp here.
const MAX_LIST_LEVEL: u8 = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ListKind {
    Ordered,
    Bullet,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Heading {
    Title,
    H(u8), // 1..=6
}

impl Heading {
    /// Display size in px at the 13px body scale.
    pub(crate) fn size(self) -> f32 {
        match self {
            Self::Title => 26.0,
            Self::H(1) => 22.0,
            Self::H(2) => 18.0,
            Self::H(3) => 15.5,
            Self::H(4) => 14.0,
            Self::H(5) => 13.5,
            Self::H(_) => 13.0,
        }
    }

    pub(crate) fn line_height(self) -> f32 {
        match self {
            Self::Title | Self::H(1) | Self::H(2) => 1.25,
            _ => 1.35,
        }
    }
}

/// A styled run of text; `link` carries the external URL for hyperlink runs.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Run {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub link: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Paragraph {
    pub runs: Vec<Run>,
    pub heading: Option<Heading>,
    /// `(kind, level, number)`; `number` is the per-level ordered counter.
    pub list: Option<(ListKind, u8, u64)>,
}

impl Paragraph {
    pub(crate) fn text_len(&self) -> usize {
        self.runs.iter().map(|run| run.text.len()).sum()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Cell {
    pub paragraphs: Vec<Paragraph>,
    pub colspan: u32,
}

#[derive(Clone, Debug)]
pub(crate) enum Block {
    Paragraph(Paragraph),
    Table {
        rows: Vec<Vec<Cell>>,
    },
    /// Inline image; `image` indexes `DocxDocument::images`.
    Image {
        image: usize,
    },
}

pub(crate) struct DocxDocument {
    pub blocks: Vec<Block>,
    /// Decoded inline images, in document order; moved into the view layer.
    pub images: Vec<image::RgbaImage>,
    pub title: Option<String>,
    pub creator: Option<String>,
    pub paragraphs: u32,
    pub tables: u32,
    pub images_shown: u32,
    pub truncated: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NumFmt {
    Bullet,
    Ordered,
}

#[derive(Default)]
struct Numbering {
    /// `numId -> abstractNumId`.
    nums: HashMap<u32, u32>,
    /// `abstractNumId -> level -> format`.
    abstracts: HashMap<u32, HashMap<u8, NumFmt>>,
}

impl Numbering {
    fn format(&self, num_id: u32, level: u8) -> NumFmt {
        // Word reserves numId 0 for "no numbering".
        if num_id == 0 {
            return NumFmt::Bullet;
        }
        self.nums
            .get(&num_id)
            .and_then(|abstract_id| self.abstracts.get(abstract_id))
            .and_then(|levels| levels.get(&level).or_else(|| levels.get(&0)))
            .copied()
            // Numbered paragraphs without numbering.xml default to bullets.
            .unwrap_or(NumFmt::Bullet)
    }
}

#[derive(Clone, Debug)]
struct StyleDef {
    name: Option<String>,
    outline: Option<u8>,
}

fn resolve_heading(style_id: &str, styles: &HashMap<String, StyleDef>) -> Option<Heading> {
    let lower = style_id.to_ascii_lowercase();
    // Direct styleId patterns (Word's default style ids).
    if lower == "title" {
        return Some(Heading::Title);
    }
    for level in 1..=6u8 {
        if lower == format!("heading{level}") || lower == format!("heading {level}") {
            return Some(Heading::H(level));
        }
    }
    // Resolve unknown style ids through styles.xml's name or outline level.
    let def = styles.get(style_id)?;
    if let Some(name) = &def.name {
        let lower = name.to_ascii_lowercase();
        if lower == "title" {
            return Some(Heading::Title);
        }
        for level in 1..=6u8 {
            if lower == format!("heading {level}") {
                return Some(Heading::H(level));
            }
        }
    }
    def.outline
        .filter(|level| *level < 6)
        .map(|level| Heading::H(level + 1))
}

fn is_on(val: Option<&str>) -> bool {
    !matches!(val, Some(v) if matches!(v.trim(), "0" | "false" | "off"))
}

/// Reads an attribute by its namespace-local name.
fn attr(decoder: Decoder, start: &BytesStart, local: &[u8]) -> Option<String> {
    start
        .attributes()
        .flatten()
        .find(|a| a.key.local_name().as_ref() == local)
        .and_then(|a| a.decode_and_unescape_value(decoder).ok())
        .map(|v| v.into_owned())
}

fn local_name<'a>(start: &'a BytesStart<'a>) -> LocalName<'a> {
    start.name().local_name()
}

fn end_local_name<'a>(end: &'a quick_xml::events::BytesEnd<'a>) -> LocalName<'a> {
    end.name().local_name()
}

/// OOXML relationship part entry.
#[derive(Clone, Debug)]
struct Rel {
    target: String,
    external: bool,
}

fn parse_relationships(xml: &[u8]) -> HashMap<String, Rel> {
    let mut rels = HashMap::new();
    let mut reader = Reader::from_reader(xml);
    let decoder = reader.decoder();
    while let Ok(event) = reader.read_event() {
        match event {
            Event::Start(ref start) | Event::Empty(ref start) => {
                if local_name(start).as_ref() == b"Relationship" {
                    let Some(id) = attr(decoder, start, b"Id") else {
                        continue;
                    };
                    let Some(target) = attr(decoder, start, b"Target") else {
                        continue;
                    };
                    let external = attr(decoder, start, b"TargetMode")
                        .is_some_and(|mode| mode.eq_ignore_ascii_case("external"));
                    rels.insert(id, Rel { target, external });
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    rels
}

fn parse_styles(xml: &[u8]) -> HashMap<String, StyleDef> {
    let mut styles = HashMap::new();
    let mut reader = Reader::from_reader(xml);
    let decoder = reader.decoder();
    let mut current: Option<String> = None;
    let mut name: Option<String> = None;
    let mut outline: Option<u8> = None;
    while let Ok(event) = reader.read_event() {
        match event {
            Event::Start(ref start) | Event::Empty(ref start) => match local_name(start).as_ref() {
                b"style" => {
                    current = attr(decoder, start, b"styleId");
                    name = None;
                    outline = None;
                }
                b"name" => {
                    name = attr(decoder, start, b"val");
                }
                b"outlineLvl" => {
                    outline = attr(decoder, start, b"val").and_then(|v| v.trim().parse().ok());
                }
                _ => {}
            },
            Event::End(ref end) => {
                if end_local_name(end).as_ref() == b"style"
                    && let Some(id) = current.take()
                {
                    styles.insert(
                        id,
                        StyleDef {
                            name: name.take(),
                            outline: outline.take(),
                        },
                    );
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    styles
}

fn parse_numbering(xml: &[u8]) -> Numbering {
    let mut numbering = Numbering::default();
    let mut reader = Reader::from_reader(xml);
    let decoder = reader.decoder();
    let mut current_num: Option<u32> = None;
    let mut current_abstract: Option<u32> = None;
    let mut current_level: Option<u8> = None;
    let mut pending_abstract_ref: Option<u32> = None;
    while let Ok(event) = reader.read_event() {
        match event {
            Event::Start(ref start) | Event::Empty(ref start) => match local_name(start).as_ref() {
                b"num" => {
                    current_num =
                        attr(decoder, start, b"numId").and_then(|v| v.trim().parse().ok());
                }
                b"abstractNum" => {
                    current_abstract =
                        attr(decoder, start, b"abstractNumId").and_then(|v| v.trim().parse().ok());
                }
                b"lvl" => {
                    current_level =
                        attr(decoder, start, b"ilvl").and_then(|v| v.trim().parse().ok());
                }
                b"abstractNumId" => {
                    pending_abstract_ref =
                        attr(decoder, start, b"val").and_then(|v| v.trim().parse().ok());
                }
                b"numFmt" => {
                    let Some(fmt) = attr(decoder, start, b"val") else {
                        continue;
                    };
                    let fmt = if fmt.trim().eq_ignore_ascii_case("bullet") {
                        NumFmt::Bullet
                    } else {
                        NumFmt::Ordered
                    };
                    if let Some(abstract_id) = current_abstract {
                        numbering
                            .abstracts
                            .entry(abstract_id)
                            .or_default()
                            .insert(current_level.unwrap_or(0).min(MAX_LIST_LEVEL), fmt);
                    }
                }
                _ => {}
            },
            Event::End(ref end) => match end_local_name(end).as_ref() {
                b"num" => {
                    if let (Some(num_id), Some(abstract_id)) =
                        (current_num.take(), pending_abstract_ref.take())
                    {
                        numbering.nums.insert(num_id, abstract_id);
                    }
                }
                b"abstractNum" => current_abstract = None,
                b"lvl" => current_level = None,
                _ => {}
            },
            Event::Eof => break,
            _ => {}
        }
    }
    numbering
}

/// Extracts `dc:title` and `dc:creator` from `docProps/core.xml`.
fn parse_core_properties(xml: &[u8]) -> (Option<String>, Option<String>) {
    let mut title = None;
    let mut creator = None;
    let mut reader = Reader::from_reader(xml);
    let mut current: Option<bool> = None; // Some(is_title)
    while let Ok(event) = reader.read_event() {
        match event {
            Event::Start(ref start) => match local_name(start).as_ref() {
                b"title" => current = Some(true),
                b"creator" => current = Some(false),
                _ => {}
            },
            Event::Text(text) => {
                let Some(is_title) = current else {
                    continue;
                };
                let Ok(value) = text.unescape() else {
                    continue;
                };
                let trimmed = value.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if is_title {
                    title = Some(trimmed.to_owned());
                } else {
                    creator = Some(trimmed.to_owned());
                }
            }
            Event::End(ref end) => {
                let local = end_local_name(end);
                if local.as_ref() == b"title" || local.as_ref() == b"creator" {
                    current = None;
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    (title, creator)
}

/// Reads a zip part into a bounded byte buffer.
fn read_part<R: std::io::Read + std::io::Seek>(
    archive: &mut zip::ZipArchive<R>,
    part: &str,
) -> Option<Vec<u8>> {
    let mut file = archive.by_name(part).ok()?;
    if file.size() > MAX_MEDIA_ENTRY_BYTES {
        return None;
    }
    let mut bytes = Vec::with_capacity(file.size().min(8 * 1024 * 1024) as usize);
    file.read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

struct ParaDraft {
    runs: Vec<Run>,
    style: Option<String>,
    num_id: Option<u32>,
    level: u8,
    in_cell: bool,
}

impl ParaDraft {
    fn new(in_cell: bool) -> Self {
        Self {
            runs: Vec::new(),
            style: None,
            num_id: None,
            level: 0,
            in_cell,
        }
    }
}

struct RunDraft {
    text: String,
    bold: bool,
    italic: bool,
    underline: bool,
    link: Option<String>,
}

/// Ordered-list counters; dropping to a shallower level resets deeper ones
/// (approximate restart behavior: counters never restart mid-document at the
/// same level).
#[derive(Default)]
struct ListCounters {
    counters: HashMap<(u32, u8), u64>,
}

impl ListCounters {
    fn next_number(&mut self, num_id: u32, level: u8) -> u64 {
        self.counters
            .retain(|(other_num, other_level), _| !(*other_num == num_id && *other_level > level));
        let entry = self.counters.entry((num_id, level)).or_insert(0);
        *entry += 1;
        *entry
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Frame {
    Body,
    Para,
    Table,
    Row,
    Cell,
}

struct Parser {
    doc: DocxDocument,
    styles: HashMap<String, StyleDef>,
    numbering: Numbering,
    rels: HashMap<String, Rel>,
    /// Subtree skip (`w:del`, nested tables, section properties, VML shapes):
    /// skip until this element closes, counting same-name nesting.
    skip_until: Option<(&'static [u8], usize)>,
    frames: Vec<Frame>,
    para: Option<ParaDraft>,
    run: Option<RunDraft>,
    /// External http(s) target for runs inside the current w:hyperlink.
    pending_hyperlink: Option<String>,
    in_text: bool,
    in_drawing: bool,
    table_rows: Vec<Vec<Cell>>,
    row_cells: Vec<Cell>,
    cell_paragraphs: Vec<Paragraph>,
    pending_colspan: u32,
    counters: ListCounters,
    halt: bool,
}

impl Parser {
    fn new(
        styles: HashMap<String, StyleDef>,
        numbering: Numbering,
        rels: HashMap<String, Rel>,
    ) -> Self {
        Self {
            doc: DocxDocument {
                blocks: Vec::new(),
                images: Vec::new(),
                title: None,
                creator: None,
                paragraphs: 0,
                tables: 0,
                images_shown: 0,
                truncated: false,
            },
            styles,
            numbering,
            rels,
            skip_until: None,
            frames: vec![Frame::Body],
            para: None,
            run: None,
            pending_hyperlink: None,
            in_text: false,
            in_drawing: false,
            table_rows: Vec::new(),
            row_cells: Vec::new(),
            cell_paragraphs: Vec::new(),
            pending_colspan: 1,
            counters: ListCounters::default(),
            halt: false,
        }
    }

    fn in_cell(&self) -> bool {
        self.frames.contains(&Frame::Cell)
    }

    fn push_block(&mut self, block: Block) {
        if self.doc.blocks.len() >= MAX_BLOCKS {
            self.doc.truncated = true;
            self.halt = true;
            return;
        }
        self.doc.blocks.push(block);
    }

    fn finish_run(&mut self) {
        let Some(run) = self.run.take() else {
            return;
        };
        if run.text.is_empty() {
            return;
        }
        if let Some(para) = self.para.as_mut() {
            para.runs.push(Run {
                text: run.text,
                bold: run.bold,
                italic: run.italic,
                underline: run.underline,
                link: run.link,
            });
        }
    }

    fn finish_paragraph(&mut self) {
        let Some(draft) = self.para.take() else {
            return;
        };
        self.doc.paragraphs += 1;
        let heading = draft
            .style
            .as_deref()
            .and_then(|style| resolve_heading(style, &self.styles));
        let list = draft.num_id.filter(|_| !draft.in_cell).map(|num_id| {
            let level = draft.level.min(MAX_LIST_LEVEL);
            let kind = match self.numbering.format(num_id, level) {
                NumFmt::Bullet => ListKind::Bullet,
                NumFmt::Ordered => ListKind::Ordered,
            };
            let number = match kind {
                ListKind::Ordered => self.counters.next_number(num_id, level),
                ListKind::Bullet => 0,
            };
            (kind, level, number)
        });
        let paragraph = Paragraph {
            runs: draft.runs,
            heading,
            list,
        };
        if draft.in_cell {
            self.cell_paragraphs.push(paragraph);
        } else {
            self.push_block(Block::Paragraph(paragraph));
        }
    }

    fn finish_cell(&mut self) {
        let paragraphs = std::mem::take(&mut self.cell_paragraphs);
        let colspan = self.pending_colspan.max(1);
        self.pending_colspan = 1;
        self.row_cells.push(Cell {
            paragraphs,
            colspan,
        });
    }

    fn finish_row(&mut self) {
        let cells = std::mem::take(&mut self.row_cells);
        if !cells.is_empty() {
            self.table_rows.push(cells);
        }
    }

    fn finish_table(&mut self) {
        let rows = std::mem::take(&mut self.table_rows);
        if rows.is_empty() {
            return;
        }
        self.doc.tables += 1;
        self.push_block(Block::Table { rows });
    }

    fn push_image(
        &mut self,
        rel_id: &str,
        archive: &mut zip::ZipArchive<std::io::BufReader<fs::File>>,
    ) {
        if self.doc.images_shown >= MAX_INLINE_IMAGES {
            self.doc.truncated = true;
            return;
        }
        // Media paths live under word/ relative to document.xml.
        let Some(rel) = self.rels.get(rel_id) else {
            return;
        };
        if rel.external {
            return;
        }
        let target = rel.target.trim_start_matches('/');
        let part = if target.starts_with("word/") {
            target.to_owned()
        } else {
            format!("word/{target}")
        };
        let Some(bytes) = read_part(archive, &part) else {
            return;
        };
        let Ok(decoded) = image::load_from_memory(&bytes) else {
            return;
        };
        // Downscale oversized images to the retina box; never upscale smaller
        // ones (thumbnail would grow them without a quality gain).
        let rgba = if decoded.width() > MAX_INLINE_DIM || decoded.height() > MAX_INLINE_DIM {
            decoded.thumbnail(MAX_INLINE_DIM, MAX_INLINE_DIM).to_rgba8()
        } else {
            decoded.to_rgba8()
        };
        self.doc.images.push(rgba);
        let image = self.doc.images.len() - 1;
        self.doc.images_shown += 1;
        self.push_block(Block::Image { image });
    }

    fn handle_start(
        &mut self,
        start: &BytesStart,
        empty: bool,
        decoder: Decoder,
        archive: &mut zip::ZipArchive<std::io::BufReader<fs::File>>,
    ) {
        match local_name(start).as_ref() {
            b"p" => {
                let in_cell = self.in_cell();
                self.frames.push(Frame::Para);
                self.para = Some(ParaDraft::new(in_cell));
            }
            b"r" if !empty => {
                self.run = Some(RunDraft {
                    text: String::new(),
                    bold: false,
                    italic: false,
                    underline: false,
                    link: self.pending_hyperlink.clone(),
                });
            }
            b"t" => self.in_text = !empty,
            b"tab" => {
                if let Some(run) = self.run.as_mut() {
                    run.text.push('\t');
                }
            }
            b"br" | b"cr" => {
                if let Some(run) = self.run.as_mut() {
                    run.text.push('\n');
                }
            }
            b"b" => {
                let on = is_on(attr(decoder, start, b"val").as_deref());
                if let Some(run) = self.run.as_mut() {
                    run.bold = on;
                }
            }
            b"i" => {
                let on = is_on(attr(decoder, start, b"val").as_deref());
                if let Some(run) = self.run.as_mut() {
                    run.italic = on;
                }
            }
            b"u" => {
                let on = is_on(attr(decoder, start, b"val").as_deref());
                if let Some(run) = self.run.as_mut() {
                    run.underline = on;
                }
            }
            b"pStyle" => {
                if let Some(para) = self.para.as_mut()
                    && let Some(style) = attr(decoder, start, b"val")
                {
                    para.style = Some(style);
                }
            }
            b"ilvl" => {
                if let Some(para) = self.para.as_mut()
                    && let Some(level) =
                        attr(decoder, start, b"val").and_then(|v| v.trim().parse().ok())
                {
                    para.level = level;
                }
            }
            b"numId" => {
                if let Some(para) = self.para.as_mut()
                    && let Some(id) =
                        attr(decoder, start, b"val").and_then(|v| v.trim().parse().ok())
                {
                    para.num_id = Some(id);
                }
            }
            b"hyperlink" if !empty => {
                self.pending_hyperlink = attr(decoder, start, b"id").and_then(|id| {
                    self.rels.get(&id).and_then(|rel| {
                        let url = rel.target.trim();
                        (rel.external
                            && (url.starts_with("http://") || url.starts_with("https://")))
                        .then(|| url.to_owned())
                    })
                });
            }
            b"del" => {
                // Tracked deletion: skip the whole subtree.
                self.skip_until = Some((b"del", 1));
            }
            b"tbl" if !self.in_cell() && !self.frames.contains(&Frame::Table) => {
                self.frames.push(Frame::Table);
            }
            b"tbl" => {
                // Nested tables are out of scope; skip their content.
                self.skip_until = Some((b"tbl", 1));
            }
            b"tr" => self.frames.push(Frame::Row),
            b"tc" => {
                self.frames.push(Frame::Cell);
                self.pending_colspan = 1;
            }
            b"gridSpan" => {
                if let Some(span) = attr(decoder, start, b"val").and_then(|v| v.trim().parse().ok())
                {
                    self.pending_colspan = span;
                }
            }
            b"drawing" => self.in_drawing = !empty,
            b"blip" => {
                if self.in_drawing
                    && !self.in_cell()
                    && let Some(embed) = attr(decoder, start, b"embed")
                {
                    self.push_image(&embed, archive);
                }
            }
            b"sectPr" | b"pict" => {
                // Section formatting and VML shapes are out of scope.
                self.skip_until = Some((
                    if local_name(start).as_ref() == b"sectPr" {
                        b"sectPr" as &'static [u8]
                    } else {
                        b"pict" as &'static [u8]
                    },
                    1,
                ));
            }
            _ => {}
        }
    }

    fn handle_end(&mut self, local: &[u8]) {
        match local {
            b"t" => self.in_text = false,
            b"r" => self.finish_run(),
            b"hyperlink" => self.pending_hyperlink = None,
            b"p" => {
                self.finish_paragraph();
                if self.frames.last() == Some(&Frame::Para) {
                    self.frames.pop();
                }
            }
            b"tc" => {
                self.finish_cell();
                if self.frames.last() == Some(&Frame::Cell) {
                    self.frames.pop();
                }
            }
            b"tr" => {
                self.finish_row();
                if self.frames.last() == Some(&Frame::Row) {
                    self.frames.pop();
                }
            }
            b"tbl" => {
                self.finish_table();
                if self.frames.last() == Some(&Frame::Table) {
                    self.frames.pop();
                }
            }
            b"drawing" => self.in_drawing = false,
            _ => {}
        }
    }
}

fn short_error(raw: &str) -> String {
    crate::file_watch::short_error(raw, "Unable to open document")
}

/// Parses a docx file into a reading-view document. Runs on the background
/// executor; contains no GPUI types.
pub(crate) fn load_docx(path: &Path) -> Result<(DocxDocument, FileStamp), String> {
    let meta = fs::metadata(path).map_err(|err| short_error(&err.to_string()))?;
    let stamp: FileStamp = meta.modified().ok().map(|modified| (modified, meta.len()));
    if !meta.is_file() {
        return Err("Not a regular file".into());
    }
    if meta.len() == 0 {
        return Err("File is empty".into());
    }
    let file = fs::File::open(path).map_err(|err| short_error(&err.to_string()))?;
    let mut archive =
        zip::ZipArchive::new(std::io::BufReader::new(file)).map_err(|err| match err {
            zip::result::ZipError::InvalidArchive(_) => "Not a valid DOCX archive".to_owned(),
            _ => short_error(&err.to_string()),
        })?;

    let document = read_part(&mut archive, "word/document.xml")
        .ok_or_else(|| "Not a valid DOCX document (missing word/document.xml)".to_owned())?;
    let rels = read_part(&mut archive, "word/_rels/document.xml.rels")
        .map(|bytes| parse_relationships(&bytes))
        .unwrap_or_default();
    let styles = read_part(&mut archive, "word/styles.xml")
        .map(|bytes| parse_styles(&bytes))
        .unwrap_or_default();
    let numbering = read_part(&mut archive, "word/numbering.xml")
        .map(|bytes| parse_numbering(&bytes))
        .unwrap_or_default();
    let (title, creator) = read_part(&mut archive, "docProps/core.xml")
        .map(|bytes| parse_core_properties(&bytes))
        .unwrap_or((None, None));

    let mut parser = Parser::new(styles, numbering, rels);
    parser.doc.title = title;
    parser.doc.creator = creator;

    let mut reader = Reader::from_reader(&document[..]);
    loop {
        if parser.halt {
            break;
        }
        let event = match reader.read_event() {
            Ok(event) => event,
            Err(err) => {
                return Err(format!(
                    "Malformed document.xml: {}",
                    short_error(&err.to_string())
                ));
            }
        };
        // While skipping a subtree, only track same-name nesting.
        if let Some((tag, depth)) = parser.skip_until {
            match event {
                Event::Start(ref start) if local_name(start).as_ref() == tag => {
                    parser.skip_until = Some((tag, depth + 1));
                }
                Event::End(ref end) if end_local_name(end).as_ref() == tag => {
                    parser.skip_until = if depth == 1 {
                        None
                    } else {
                        Some((tag, depth - 1))
                    };
                }
                Event::Eof => break,
                _ => {}
            }
            continue;
        }
        match event {
            Event::Start(ref start) => {
                parser.handle_start(start, false, reader.decoder(), &mut archive)
            }
            Event::Empty(ref start) => {
                parser.handle_start(start, true, reader.decoder(), &mut archive)
            }
            Event::Text(ref text) => {
                if parser.in_text
                    && let Some(run) = parser.run.as_mut()
                {
                    let value = text
                        .unescape()
                        .map(|v| v.into_owned())
                        .unwrap_or_else(|_| String::from_utf8_lossy(text).into_owned());
                    run.text.push_str(&value);
                }
            }
            Event::CData(ref text) => {
                if parser.in_text
                    && let Some(run) = parser.run.as_mut()
                {
                    run.text
                        .push_str(&String::from_utf8_lossy(text).into_owned());
                }
            }
            Event::End(ref end) => parser.handle_end(end_local_name(end).as_ref()),
            Event::Eof => break,
            _ => {}
        }
    }

    let doc = parser.doc;
    Ok((doc, stamp))
}

// ---------------------------------------------------------------------------
// Reading view
// ---------------------------------------------------------------------------

type FileStamp = Option<(SystemTime, u64)>;

fn shared_stamp(stamp: FileStamp) -> crate::file_watch::Stamp {
    crate::file_watch::Stamp::from_tuple(stamp)
}
/// Wider text column keeps lines readable at 13px.
const CONTENT_MAX_WIDTH: f32 = 760.;
const BODY_SIZE: f32 = 13.;
const BODY_LINE_HEIGHT: f32 = 1.55;
const IMAGE_MAX_HEIGHT: f32 = 480.;
const LIST_LEVEL_INDENT: f32 = 20.;
const LIST_MARKER_WIDTH: f32 = 26.;

pub struct DocxView {
    path: PathBuf,
    zoom: omni_core::ZoomState,
    focus: FocusHandle,
    doc: Option<Arc<DocxDocument>>,
    images: Vec<Arc<gpui::RenderImage>>,
    probed: bool,
    error: Option<String>,
    watch: crate::file_watch::FileWatch,
    file_size: u64,
    editing: bool,
    editor: gpui::Entity<gpui_component::input::InputState>,
    edit_loaded: bool,
    edit_baseline: Option<String>,
    _editor_sub: gpui::Subscription,
    save_status: Option<String>,
    open_url: Arc<dyn Fn(&str, &mut Window, &mut App)>,
    /// The owning tab's dispatch path: activation-before-dispatch on this
    /// tab, so surface menus act on their own tab in background panes.
    pub(crate) workspace_run: Option<Arc<dyn Fn(crate::commands::Command, &mut Window, &mut App)>>,
}

impl DocxView {
    pub fn new(
        path: PathBuf,
        zoom: omni_core::ZoomState,
        open_url: Arc<dyn Fn(&str, &mut Window, &mut App)>,
        on_command: Arc<dyn Fn(crate::commands::Command, &mut Window, &mut App)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let watch = crate::file_watch::FileWatch::for_path(path.clone());
        let editor =
            cx.new(|cx| gpui_component::input::InputState::new(window, cx).multi_line(true));
        let _editor_sub = cx.subscribe(&editor, |_, _, event, cx| {
            if matches!(event, gpui_component::input::InputEvent::Change) {
                cx.notify();
            }
        });
        let mut this = Self {
            path,
            zoom,
            focus: cx.focus_handle(),
            doc: None,
            images: Vec::new(),
            probed: false,
            error: None,
            watch,
            file_size: 0,
            editing: false,
            editor,
            edit_loaded: false,
            edit_baseline: None,
            _editor_sub,
            save_status: None,
            open_url,
            workspace_run: Some(on_command),
        };
        // Evict decoded inline-image textures from all windows on tab close.
        cx.on_release(|this, cx| {
            for image in this.images.drain(..) {
                cx.drop_image(image, None);
            }
        })
        .detach();
        this.reload(window, cx);
        crate::file_watch::poll_loop(window, cx);
        this
    }

    pub fn set_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.path != path {
            self.path = path;
            self.watch.set_path(self.path.clone());
            self.reload(window, cx);
        }
    }

    pub fn resource(&self) -> Resource {
        Resource::Media {
            path: self.path.clone(),
            state: MediaState::Doc { zoom: self.zoom },
        }
    }

    fn zoom_scale(&self) -> f64 {
        crate::viewer::doc_zoom_scale(&self.zoom)
    }

    pub(crate) fn apply_doc_command(
        &mut self,
        cmd: crate::viewer_commands::DocCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::viewer_commands::DocCommand;
        match cmd {
            DocCommand::ZoomIn => {
                crate::viewer::step_doc_zoom(&mut self.zoom, true);
                cx.notify();
            }
            DocCommand::ZoomOut => {
                crate::viewer::step_doc_zoom(&mut self.zoom, false);
                cx.notify();
            }
            DocCommand::ZoomBy(factor) => {
                if crate::viewer::apply_doc_pinch_zoom(&mut self.zoom, factor) {
                    cx.notify();
                }
            }
            DocCommand::ZoomActual => {
                self.zoom.set_actual_size();
                cx.notify();
            }
            DocCommand::ToggleEdit => self.toggle_edit(window, cx),
            DocCommand::SaveEdits => self.save_edits(cx).detach(),
        }
    }

    fn on_scroll_wheel(
        &mut self,
        event: &gpui::ScrollWheelEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if crate::viewer::apply_doc_scroll_zoom(&mut self.zoom, event) {
            cx.stop_propagation();
            cx.notify();
        }
    }

    pub fn is_dirty(&self, cx: &App) -> bool {
        self.edit_baseline
            .as_deref()
            .is_some_and(|baseline| self.editor.read(cx).value().as_ref() != baseline)
    }

    /// True while the document shows its plain-text edit surface
    /// (Preview|Edit toolbar segment and Save button reflect this).
    pub fn is_editing(&self) -> bool {
        self.editing
    }

    pub fn toggle_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editing && !self.edit_loaded {
            match crate::docx_edit::extract_docx_text(&self.path) {
                Ok(text) => {
                    self.edit_baseline = Some(text.clone());
                    self.editor.update(cx, |input, cx| {
                        input.set_value(text, window, cx);
                    });
                    self.edit_loaded = true;
                    self.save_status = None;
                }
                Err(err) => {
                    self.save_status = Some(format!("Load failed: {err}"));
                }
            }
        }
        self.editing = !self.editing;
        if !self.editing {
            if self.is_dirty(cx) {
                self.save_status = Some("Unsaved changes kept in edit buffer".into());
            } else {
                self.reload(window, cx);
            }
        }
        cx.notify();
    }

    pub fn save_edits(&mut self, cx: &mut Context<Self>) -> gpui::Task<Result<(), String>> {
        let path = self.path.clone();
        let expected = self.watch.loaded();
        let text = self.editor.read(cx).value().to_string();
        let text_for_write = text.clone();
        let work = cx.background_executor().spawn(async move {
            crate::file_watch::check_save_conflict(&path, expected)?;
            crate::docx_edit::save_docx_atomic(&path, &text_for_write)
                .map_err(|err| format!("{err}"))?;
            Ok::<_, String>(crate::file_watch::Stamp::read(&path))
        });
        cx.spawn(async move |weak, cx| {
            let result = work.await;
            let _ = weak.update(cx, |this, cx| match &result {
                Ok(stamp) => {
                    this.watch.observe(*stamp);
                    this.file_size = stamp.len;
                    this.edit_baseline = Some(text);
                    this.save_status = Some("Saved".into());
                    cx.notify();
                }
                Err(err) => {
                    omni_core::observability::error(
                        "omni_pane::docx",
                        "save_error",
                        format!("Failed to save docx: {err}"),
                        Some(serde_json::json!({ "path": this.path.display().to_string() })),
                    );
                    this.save_status = Some(format!("Save failed: {err}"));
                    cx.notify();
                }
            });
            result.map(|_| ())
        })
    }

    pub(super) fn footer_error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn summary(&self) -> omni_core::tab_footer::TabSummary {
        let (paragraphs, tables, images) = if let Some(doc) = &self.doc {
            (
                Some(doc.paragraphs as usize),
                Some(doc.tables as usize),
                Some(doc.images_shown as usize),
            )
        } else {
            (None, None, None)
        };
        omni_core::tab_footer::TabSummary::Doc {
            paragraphs,
            tables,
            images,
            file_size: self.file_size,
            has_size: (self.doc.is_some() || !self.probed || self.error.is_some())
                && (self.file_size > 0 || self.error.is_none()),
        }
    }

    pub fn metadata(&self) -> Vec<(String, String)> {
        let mut rows = vec![
            ("Name".into(), name(&self.path)),
            (
                "Format".into(),
                doc_format_from_extension(&self.path)
                    .unwrap_or("Doc")
                    .to_owned(),
            ),
        ];
        let scale = crate::viewer::doc_zoom_scale(&self.zoom);
        let pct = (scale * 100.0).round() as i64;
        rows.push((
            "Zoom".into(),
            if (scale - 1.0).abs() < 0.005 {
                "100% (1:1)".into()
            } else {
                format!("{pct}%")
            },
        ));
        if let Some(doc) = &self.doc {
            if let Some(title) = &doc.title {
                rows.push(("Title".into(), title.clone()));
            }
            if let Some(creator) = &doc.creator {
                rows.push(("Creator".into(), creator.clone()));
            }
            rows.push(("Paragraphs".into(), doc.paragraphs.to_string()));
            rows.push(("Tables".into(), doc.tables.to_string()));
            rows.push(("Images".into(), doc.images_shown.to_string()));
        } else if self.probed && self.error.is_none() {
            return rows;
        }
        if self.file_size > 0 || self.error.is_none() {
            rows.push((
                "Size".into(),
                omni_core::tab_footer::format_bytes_verbose(self.file_size),
            ));
        }
        rows
    }

    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.watch.bump();
        let generation = self.watch.generation();
        self.probed = false;
        self.error = None;
        self.doc = None;
        // Drop decoded textures from all windows before replacing them.
        for image in std::mem::take(&mut self.images) {
            cx.drop_image(image, Some(window));
        }

        let path = self.path.clone();
        let work = cx.background_executor().spawn(async move {
            load_docx(&path).map(|(mut doc, stamp)| {
                let images = doc
                    .images
                    .drain(..)
                    .map(crate::viewer::rgba_to_render_image)
                    .collect();
                (doc, images, stamp)
            })
        });

        cx.spawn_in(window, async move |weak, cx| {
            let outcome = work.await;
            let _ = weak.update_in(cx, |this, window, cx| {
                if !this.watch.fresh(generation) {
                    if let Ok((_, images, _)) = outcome {
                        for image in images {
                            cx.drop_image(image, Some(window));
                        }
                    }
                    return;
                }
                // The stamp arrives from the background probe; the reading
                // view never stats on the main thread.
                if let Ok((_, _, stamp)) = &outcome {
                    this.watch.observe(shared_stamp(*stamp));
                    if let Some((_, size)) = stamp {
                        this.file_size = *size;
                    }
                }
                match outcome {
                    Ok((doc, images, _)) => {
                        this.doc = Some(Arc::new(doc));
                        this.images = images;
                        this.error = None;
                    }
                    Err(reason) => {
                        this.error = Some(reason);
                    }
                }
                this.probed = true;
                cx.notify();
            });
        })
        .detach();
    }

    fn run_text(
        &self,
        para: &Paragraph,
        id: impl Into<gpui::ElementId>,
        size: f32,
        line_height: f32,
        color: Hsla,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let accent = cx.theme().accent;
        let mut text = String::new();
        let mut highlights = Vec::new();
        let mut links: Vec<String> = Vec::new();
        let mut ranges = Vec::new();
        for run in &para.runs {
            let start = text.len();
            text.push_str(&run.text);
            let end = text.len();
            if end == start {
                continue;
            }
            let mut style = gpui::HighlightStyle::default();
            // Headings render bold regardless of the run's own properties.
            if run.bold || para.heading.is_some() {
                style.font_weight = Some(FontWeight::BOLD);
            }
            if run.italic {
                style.font_style = Some(FontStyle::Italic);
            }
            if run.link.is_some() {
                style.color = Some(accent);
                style.underline = Some(UnderlineStyle {
                    thickness: px(1.),
                    color: Some(accent),
                    wavy: false,
                });
                links.push(run.link.clone().unwrap_or_default());
                ranges.push(start..end);
            } else if run.underline {
                style.underline = Some(UnderlineStyle {
                    thickness: px(1.),
                    color: Some(color),
                    wavy: false,
                });
            }
            highlights.push((start..end, style));
        }

        let text_style = gpui::TextStyle {
            color,
            font_size: px(size).into(),
            line_height: relative(line_height),
            ..Default::default()
        };
        let styled = gpui::StyledText::new(text).with_default_highlights(&text_style, highlights);
        if ranges.is_empty() {
            styled.into_any_element()
        } else {
            let open_url = self.open_url.clone();
            gpui::InteractiveText::new(id.into(), styled)
                .on_click(ranges, move |index, window, cx| {
                    if let Some(url) = links.get(index) {
                        open_url(url, window, cx);
                    }
                })
                .into_any_element()
        }
    }

    fn paragraph_element(
        &self,
        para: &Paragraph,
        index: usize,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        if para.text_len() == 0 && para.heading.is_none() {
            // Empty paragraph: keep the reading rhythm with a spacer line.
            return div()
                .w_full()
                .h(px(BODY_SIZE * BODY_LINE_HEIGHT))
                .into_any_element();
        }
        let (size, line_height) = match para.heading {
            Some(heading) => (heading.size(), heading.line_height()),
            None => (BODY_SIZE, BODY_LINE_HEIGHT),
        };
        let color = cx.theme().foreground;
        let text = self.run_text(para, ("docx-link", index), size, line_height, color, cx);
        let mut element = div().w_full().min_w_0().child(text);
        if para.heading.is_some() {
            element = if matches!(para.heading, Some(Heading::Title)) {
                element.mb(px(10.))
            } else if matches!(para.heading, Some(Heading::H(1) | Heading::H(2))) {
                element.mt(px(12.)).mb(px(6.))
            } else {
                element.mt(px(8.)).mb(px(4.))
            };
        } else {
            element = element.mb(px(7.));
        }
        if let Some((kind, level, number)) = para.list {
            let marker = match (kind, level) {
                (ListKind::Ordered, _) => format!("{number}."),
                (ListKind::Bullet, 0) => "•".to_owned(),
                (ListKind::Bullet, 1) => "◦".to_owned(),
                (ListKind::Bullet, _) => "▪".to_owned(),
            };
            element = div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_row()
                .ml(px((level.min(MAX_LIST_LEVEL) as f32) * LIST_LEVEL_INDENT))
                .mb(px(4.))
                .child(
                    div()
                        .w(px(LIST_MARKER_WIDTH))
                        .flex_shrink_0()
                        .text_size(px(BODY_SIZE))
                        .text_color(cx.theme().muted_foreground)
                        .child(marker),
                )
                .child(div().flex_1().min_w_0().child(element));
        }
        element.into_any_element()
    }

    fn table_element(
        &self,
        rows: &[Vec<Cell>],
        table_index: usize,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let border = cx.theme().border;
        let total: u32 = rows
            .first()
            .map(|row| row.iter().map(|cell| cell.colspan.max(1)).sum())
            .filter(|total| *total > 0)
            .unwrap_or(1);
        let mut table = div()
            .w_full()
            .flex()
            .flex_col()
            .mb(px(12.))
            .border_t_1()
            .border_l_1()
            .border_color(border);
        for (row_index, row) in rows.iter().enumerate() {
            let mut row_element = div().w_full().flex().flex_row();
            for cell in row {
                let span = cell.colspan.max(1);
                let mut cell_element = div()
                    .flex_shrink_0()
                    .overflow_hidden()
                    .border_r_1()
                    .border_b_1()
                    .border_color(border)
                    .p(px(5.))
                    .w(relative((span as f32 / total as f32).min(1.)))
                    .flex()
                    .flex_col();
                let mut rendered = false;
                for (para_index, para) in cell.paragraphs.iter().enumerate() {
                    if para.text_len() == 0 {
                        continue;
                    }
                    rendered = true;
                    cell_element = cell_element.child(self.run_text(
                        para,
                        (
                            "docx-cell-link",
                            hash(&(table_index, row_index, para_index)),
                        ),
                        BODY_SIZE,
                        BODY_LINE_HEIGHT,
                        cx.theme().foreground,
                        cx,
                    ));
                }
                if !rendered {
                    cell_element = cell_element.child(div().h(px(BODY_SIZE * BODY_LINE_HEIGHT)));
                }
                row_element = row_element.child(cell_element);
            }
            table = table.child(row_element);
        }
        table.into_any_element()
    }

    fn render_error_card(&self, reason: &str, cx: &mut Context<Self>) -> gpui::AnyElement {
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let card_bg = cx.theme().muted;
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .p_6()
            .child(
                div()
                    .max_w(px(420.))
                    .p_4()
                    .rounded_md()
                    .border_1()
                    .border_color(border)
                    .bg(card_bg)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(name(&self.path)),
                    )
                    .child(div().text_size(px(12.)).text_color(muted).child(format!(
                        "Format: {}",
                        doc_format_from_extension(&self.path).unwrap_or("Doc")
                    )))
                    .child(div().text_color(cx.theme().danger).child(reason.to_owned()))
                    .child(
                        div()
                            .mt_1()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("doc-retry")
                                    .small()
                                    .label("Retry")
                                    .on_click(cx.listener(|this, _, w, cx| this.reload(w, cx))),
                            )
                            .child(
                                Button::new("doc-reveal")
                                    .small()
                                    .label("Show in Finder")
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        if let Some(run) = &this.workspace_run {
                                            run(crate::commands::Command::ShowInFinder, w, cx);
                                        }
                                    })),
                            )
                            .child(
                                Button::new("doc-open-with")
                                    .small()
                                    .label("Open With…")
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        if let Some(run) = &this.workspace_run {
                                            run(crate::commands::Command::OpenWith, w, cx);
                                        }
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }
}

impl crate::file_watch::Watched for DocxView {
    fn watch(&self) -> &crate::file_watch::FileWatch {
        &self.watch
    }
    fn watch_mut(&mut self) -> &mut crate::file_watch::FileWatch {
        &mut self.watch
    }
    fn changed_on_disk(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.is_dirty(cx) {
            self.save_status =
                Some("File changed on disk — save or discard edits before reloading".into());
            cx.notify();
            return;
        }
        self.reload(w, cx);
    }
}

impl Focusable for DocxView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for DocxView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content: gpui::AnyElement = if self.editing {
            // Edit mode body only: Save and Preview live in the pane's
            // contextual tab toolbar (issue #254). Save status stays visible
            // as a slim footer so feedback is not lost with the old 34px bar.
            let status = self
                .save_status
                .clone()
                .unwrap_or_else(|| "Edit mode".into());
            div()
                .size_full()
                .flex()
                .flex_col()
                .child(
                    div().flex_1().min_h_0().child(
                        gpui_component::input::Input::new(&self.editor)
                            .h_full()
                            .appearance(false)
                            .bordered(false),
                    ),
                )
                .child(
                    div()
                        .h(px(22.))
                        .flex_shrink_0()
                        .px_2()
                        .flex()
                        .items_center()
                        .text_size(px(11.))
                        .text_color(cx.theme().muted_foreground)
                        .child(status),
                )
                .into_any_element()
        } else if let Some(reason) = self.error.clone() {
            self.render_error_card(&reason, cx)
        } else if !self.probed {
            div().size_full().into_any_element()
        } else {
            let doc = self.doc.clone().expect("probed without a parsed document");
            let empty = doc.blocks.is_empty();
            let mut column = div()
                .w_full()
                .max_w(px(CONTENT_MAX_WIDTH))
                .flex()
                .flex_col();
            let mut image_index = 0usize;
            for (index, block) in doc.blocks.iter().enumerate() {
                match block {
                    Block::Paragraph(para) => {
                        column = column.child(self.paragraph_element(para, index, cx));
                    }
                    Block::Table { rows } => {
                        column = column.child(self.table_element(rows, index, cx));
                    }
                    Block::Image { image, .. } => {
                        let Some(render) = self.images.get(*image) else {
                            continue;
                        };
                        column = column.child(
                            div().w_full().flex().justify_center().py(px(6.)).child(
                                img(render.clone())
                                    .id(("docx-image", image_index))
                                    .object_fit(ObjectFit::Contain)
                                    .max_w_full()
                                    .max_h(px(IMAGE_MAX_HEIGHT)),
                            ),
                        );
                        image_index += 1;
                    }
                }
            }
            if doc.truncated {
                column = column.child(
                    div()
                        .mt(px(10.))
                        .text_size(px(12.))
                        .text_color(cx.theme().muted_foreground)
                        .child("Document truncated for preview"),
                );
            }
            if empty {
                column = column.child(
                    div()
                        .w_full()
                        .py(px(32.))
                        .flex()
                        .justify_center()
                        .text_color(cx.theme().muted_foreground)
                        .child("Empty document"),
                );
            }

            // Definite widths down the chain: the scroll container stretches
            // its column child, which centers the reading column capped at
            // CONTENT_MAX_WIDTH; percentage widths against a flex-row parent
            // resolve indefinite and collapse text to one character per line.
            div()
                .id(("docx-scroll", self.watch.generation()))
                .size_full()
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .items_center()
                        .px(px(16.))
                        .py(px(24.))
                        .child(column),
                )
                .into_any_element()
        };

        let weak_for_menu = cx.weak_entity();
        let run_cb = self.workspace_run.clone();
        let is_editing = self.editing;
        let context_menu =
            move |mut menu: PopupMenu, _w: &mut Window, _: &mut Context<PopupMenu>| {
                let weak_toggle = weak_for_menu.clone();
                let weak_save = weak_for_menu.clone();
                let toggle_label = if is_editing {
                    "Preview Document"
                } else {
                    "Edit Document"
                };
                menu = menu.item(PopupMenuItem::new(toggle_label).on_click(move |_, w, cx| {
                    let _ = weak_toggle.update(cx, |this, cx| this.toggle_edit(w, cx));
                }));
                if is_editing {
                    menu = menu.item(PopupMenuItem::new("Save Document").on_click(
                        move |_, _, cx| {
                            let _ = weak_save.update(cx, |this, cx| {
                                this.save_edits(cx).detach();
                            });
                        },
                    ));
                }
                // #326: standardized unified external-handoff commands; every
                // item rides the owning tab's dispatch path
                // (activation-before-dispatch) so a background pane's menu
                // acts on its own tab.
                let run_reveal = run_cb.clone();
                let run_open_with = run_cb.clone();
                menu = menu
                    .separator()
                    .item(
                        PopupMenuItem::new("Show in Finder").on_click(move |_, w, cx| {
                            if let Some(run) = &run_reveal {
                                run(crate::commands::Command::ShowInFinder, w, cx);
                            }
                        }),
                    );
                menu.item(PopupMenuItem::new("Open With…").on_click(move |_, w, cx| {
                    if let Some(run) = &run_open_with {
                        run(crate::commands::Command::OpenWith, w, cx);
                    }
                }))
            };

        let surface = div()
            .id("docx-viewer-surface")
            .key_context(crate::command_registry::KEY_CTX_DOC)
            .track_focus(&self.focus)
            .size_full()
            .overflow_hidden()
            .bg(cx.theme().background)
            .on_scroll_wheel(cx.listener(Self::on_scroll_wheel))
            .text_size(px(BODY_SIZE * self.zoom_scale() as f32))
            .child(content);

        div()
            .id("docx-viewer-menu")
            .size_full()
            .child(surface.context_menu(context_menu))
            .into_any_element()
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fmt::Write as _, io::Write};

    /// Builds a docx fixture from (name, content) parts in canonical order
    /// ([Content_Types].xml first, a relationship part, then word/ parts),
    /// matching how real documents are laid out.
    fn build_docx(path: &Path, entries: &[(&str, &[u8])]) {
        let file = fs::File::create(path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options: zip::write::SimpleFileOptions = Default::default();
        for (name, bytes) in entries {
            zip.start_file(*name, options).unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap();
    }

    fn content_types() -> &'static [u8] {
        br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Default Extension="png" ContentType="image/png"/>
</Types>"#
    }

    fn root_rels() -> &'static [u8] {
        br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#
    }

    /// Document relationships: hyperlink (rId1), image (rId2), mailto (rId3).
    fn document_rels() -> &'static [u8] {
        br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.com/docs" TargetMode="External"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/dot.png"/>
  <Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="mailto:hi@example.com" TargetMode="External"/>
</Relationships>"#
    }

    fn numbering_xml() -> &'static [u8] {
        br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:abstractNum w:abstractNumId="0">
    <w:lvl w:ilvl="0"><w:numFmt w:val="decimal"/></w:lvl>
    <w:lvl w:ilvl="1"><w:numFmt w:val="bullet"/></w:lvl>
    <w:lvl w:ilvl="2"><w:numFmt w:val="lowerLetter"/></w:lvl>
  </w:abstractNum>
  <w:num w:numId="4"><w:abstractNumId w:val="0"/></w:num>
  <w:abstractNum w:abstractNumId="1">
    <w:lvl w:ilvl="0"><w:numFmt w:val="bullet"/></w:lvl>
  </w:abstractNum>
  <w:num w:numId="7"><w:abstractNumId w:val="1"/></w:num>
</w:numbering>"#
    }

    fn styles_xml() -> &'static [u8] {
        br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:style w:type="paragraph" w:styleId="CustomHeading">
    <w:name w:val="heading 2"/>
    <w:outlineLvl w:val="1"/>
  </w:style>
</w:styles>"#
    }

    fn core_xml() -> &'static [u8] {
        br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/">
  <dc:title>Quarterly Report</dc:title>
  <dc:creator>Jane Doe</dc:creator>
</cp:coreProperties>"#
    }

    /// 2×1 PNG: red left pixel, blue right pixel.
    fn png_bytes() -> Vec<u8> {
        let mut rgba = image::RgbaImage::new(2, 1);
        rgba.put_pixel(0, 0, image::Rgba([255, 0, 0, 255]));
        rgba.put_pixel(1, 0, image::Rgba([0, 0, 255, 255]));
        let mut out = Vec::new();
        image::DynamicImage::ImageRgba8(rgba)
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    fn drawing_xml(rel_id: &str) -> String {
        format!(
            r#"<w:p><w:r><w:drawing xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture"><a:graphic><a:graphicData><pic:pic><pic:blipFill><a:blip r:embed="{rel_id}"/></pic:blipFill></pic:pic></a:graphicData></a:graphic></w:drawing></w:r></w:p>"#
        )
    }

    fn full_document_xml() -> String {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <w:body>
    <w:p><w:pPr><w:pStyle w:val="Title"/></w:pPr><w:r><w:t>Annual Report</w:t></w:r></w:p>
    <w:p><w:r><w:rPr><w:b/></w:rPr><w:t>Bold and </w:t></w:r><w:r><w:rPr><w:i/><w:u/></w:rPr><w:t>italic underline</w:t></w:r><w:r><w:t> plain</w:t></w:r></w:p>
    <w:p><w:r><w:rPr><w:b w:val="false"/></w:rPr><w:t>not bold</w:t></w:r><w:r><w:rPr><w:b w:val="true"/></w:rPr><w:t> bold again</w:t></w:r></w:p>
    <w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="4"/></w:numPr></w:pPr><w:r><w:t>first</w:t></w:r></w:p>
    <w:p><w:pPr><w:numPr><w:ilvl w:val="1"/><w:numId w:val="4"/></w:numPr></w:pPr><w:r><w:t>bullet child</w:t></w:r></w:p>
    <w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="4"/></w:numPr></w:pPr><w:r><w:t>second</w:t></w:r></w:p>
    <w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="7"/></w:numPr></w:pPr><w:r><w:t>plain bullet</w:t></w:r></w:p>
    <w:p><w:hyperlink r:id="rId1"><w:r><w:rPr><w:u/></w:rPr><w:t>example link</w:t></w:r></w:hyperlink><w:r><w:t> and </w:t></w:r><w:hyperlink r:id="rId3"><w:r><w:t>mail me</w:t></w:r></w:hyperlink></w:p>
    {drawing}
    <w:p><w:pPr><w:pStyle w:val="CustomHeading"/></w:pPr><w:r><w:t>Custom styled</w:t></w:r></w:p>
    <w:tbl>
      <w:tr>
        <w:tc><w:tcPr><w:gridSpan w:val="2"/></w:tcPr><w:p><w:r><w:t>wide header</w:t></w:r></w:p></w:tc>
      </w:tr>
      <w:tr>
        <w:tc><w:p><w:r><w:t>alpha</w:t></w:r></w:p></w:tc>
        <w:tc><w:p><w:r><w:t>beta</w:t></w:r></w:p></w:tc>
      </w:tr>
    </w:tbl>
    <w:p><w:ins><w:r><w:t>inserted keeps </w:t></w:r></w:ins><w:del><w:r><w:delText>would delete </w:delText></w:r></w:del><w:r><w:t>tail</w:t></w:r></w:p>
    <w:p><w:r><w:t>line one</w:t><w:br/><w:t>line two</w:t></w:r></w:p>
  </w:body>
</w:document>"#,
            drawing = drawing_xml("rId2")
        )
    }

    fn write_full_fixture(path: &Path) {
        let document = full_document_xml();
        let png = png_bytes();
        build_docx(
            path,
            &[
                ("[Content_Types].xml", content_types()),
                ("_rels/.rels", root_rels()),
                ("word/document.xml", document.as_bytes()),
                ("word/_rels/document.xml.rels", document_rels()),
                ("word/numbering.xml", numbering_xml()),
                ("word/styles.xml", styles_xml()),
                ("docProps/core.xml", core_xml()),
                ("word/media/dot.png", &png),
            ],
        );
    }

    fn load_ok(path: &Path) -> DocxDocument {
        load_docx(path).expect("fixture should parse").0
    }

    fn para_text(para: &Paragraph) -> String {
        para.runs.iter().map(|run| run.text.as_str()).collect()
    }

    fn body_paragraphs(doc: &DocxDocument) -> Vec<&Paragraph> {
        doc.blocks
            .iter()
            .filter_map(|block| match block {
                Block::Paragraph(para) => Some(para),
                _ => None,
            })
            .collect()
    }

    #[::core::prelude::v1::test]
    fn parses_headings_runs_lists_links_tables_images_and_metadata() {
        let dir = std::env::temp_dir().join(format!("omni-docx-full-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("full.docx");
        write_full_fixture(&path);

        let doc = load_ok(&path);
        assert_eq!(doc.title.as_deref(), Some("Quarterly Report"));
        assert_eq!(doc.creator.as_deref(), Some("Jane Doe"));
        assert!(!doc.truncated);
        assert_eq!(doc.tables, 1);
        assert_eq!(doc.images_shown, 1);
        assert_eq!(doc.images.len(), 1);

        let paras = body_paragraphs(&doc);
        assert_eq!(paras.len(), 12);
        // The inspector count includes the table's three cell paragraphs.
        assert_eq!(doc.paragraphs, 15);

        // Title heading.
        assert_eq!(para_text(paras[0]), "Annual Report");
        assert_eq!(paras[0].heading, Some(Heading::Title));

        // Run styles.
        let styled = paras[1];
        assert_eq!(para_text(styled), "Bold and italic underline plain");
        assert!(styled.runs[0].bold);
        assert!(!styled.runs[0].italic);
        assert!(styled.runs[1].italic);
        assert!(styled.runs[1].underline);
        assert!(!styled.runs[2].bold);

        // Toggle-off val handling.
        let toggled = paras[2];
        assert_eq!(para_text(toggled), "not bold bold again");
        assert!(!toggled.runs[0].bold);
        assert!(toggled.runs[1].bold);

        // Ordered list counts per level; nested level is a bullet per numbering.xml.
        assert_eq!(paras[3].list, Some((ListKind::Ordered, 0, 1)));
        assert_eq!(paras[4].list, Some((ListKind::Bullet, 1, 0)));
        assert_eq!(paras[5].list, Some((ListKind::Ordered, 0, 2)));
        assert_eq!(paras[6].list, Some((ListKind::Bullet, 0, 0)));

        // Hyperlinks resolve to external targets; mailto stays plain.
        assert_eq!(para_text(paras[7]), "example link and mail me");
        assert_eq!(
            paras[7].runs[0].link.as_deref(),
            Some("https://example.com/docs")
        );
        assert!(paras[7].runs[0].underline);
        assert_eq!(paras[7].runs[2].link, None);

        // Inline image block references decoded media.
        let images: Vec<_> = doc
            .blocks
            .iter()
            .filter_map(|block| match block {
                Block::Image { image } => Some(*image),
                _ => None,
            })
            .collect();
        assert_eq!(images, vec![0]);
        assert_eq!(doc.images[0].dimensions(), (2, 1));

        // Custom styleId resolves through styles.xml (heading 2 / outline 1).
        // (Body index 8 is the image paragraph; the custom style follows it.)
        assert_eq!(paras[9].heading, Some(Heading::H(2)));

        // Table with colspan header and a two-cell row. The image block sits
        // between the hyperlink paragraph and the (empty) image paragraph.
        let Block::Table { rows } = &doc.blocks[11] else {
            panic!("expected table block");
        };
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0][0].colspan, 2);
        assert_eq!(
            rows[0][0].paragraphs.first().map(para_text).as_deref(),
            Some("wide header")
        );
        assert_eq!(rows[1].len(), 2);
        assert_eq!(
            rows[1][1].paragraphs.first().map(para_text).as_deref(),
            Some("beta")
        );

        // Tracked changes: w:ins text kept, w:del content skipped.
        assert_eq!(para_text(paras[10]), "inserted keeps tail");

        // Line break renders as a newline inside one run.
        assert_eq!(para_text(paras[11]), "line one\nline two");

        fs::remove_dir_all(dir).unwrap();
    }

    #[::core::prelude::v1::test]
    fn ordered_counters_reset_deeper_levels_on_level_drop() {
        let dir = std::env::temp_dir().join(format!("omni-docx-list-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("lists.docx");
        let list_para = |level: u8, text: &str| {
            format!(
                r#"<w:p><w:pPr><w:numPr><w:ilvl w:val="{level}"/><w:numId w:val="4"/></w:numPr></w:pPr><w:r><w:t>{text}</w:t></w:r></w:p>"#
            )
        };
        let document = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>{}{}{}{}{}{}</w:body></w:document>"#,
            list_para(0, "a"),
            list_para(1, "a1"),
            list_para(2, "a1x"),
            list_para(0, "b"),
            list_para(1, "b1"),
            list_para(1, "b2"),
        );
        build_docx(
            &path,
            &[
                ("[Content_Types].xml", content_types()),
                ("_rels/.rels", root_rels()),
                ("word/document.xml", document.as_bytes()),
                ("word/_rels/document.xml.rels", document_rels()),
                ("word/numbering.xml", numbering_xml()),
            ],
        );

        let doc = load_ok(&path);
        let paras = body_paragraphs(&doc);
        assert_eq!(paras[0].list, Some((ListKind::Ordered, 0, 1)));
        // Level 1 under numbering.xml's bullet format for ilvl 1.
        assert_eq!(paras[1].list, Some((ListKind::Bullet, 1, 0)));
        // ilvl 2 is lowerLetter (ordered).
        assert_eq!(paras[2].list, Some((ListKind::Ordered, 2, 1)));
        // Dropping back to level 0 counts 2; deeper levels reset.
        assert_eq!(paras[3].list, Some((ListKind::Ordered, 0, 2)));
        assert_eq!(paras[4].list, Some((ListKind::Bullet, 1, 0)));
        assert_eq!(paras[5].list, Some((ListKind::Bullet, 1, 0)));

        fs::remove_dir_all(dir).unwrap();
    }

    #[::core::prelude::v1::test]
    fn parses_with_alternative_namespace_prefixes() {
        let dir = std::env::temp_dir().join(format!("omni-docx-ns-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("prefixed.docx");
        let document: &[u8] =
            br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<word:document xmlns:word="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <word:body>
    <word:p><word:pPr><word:pStyle word:val="Heading1"/></word:pPr><word:r><word:t>Shuffled prefix</word:t></word:r></word:p>
    <word:p><word:r><word:rPr><word:i word:val="0"/></word:rPr><word:t xml:space="preserve"> keeps  spaces </word:t></word:r></word:p>
  </word:body>
</word:document>"#;
        build_docx(
            &path,
            &[
                ("[Content_Types].xml", content_types()),
                ("_rels/.rels", root_rels()),
                ("word/document.xml", document),
                ("word/_rels/document.xml.rels", document_rels()),
            ],
        );

        let doc = load_ok(&path);
        let paras = body_paragraphs(&doc);
        assert_eq!(paras[0].heading, Some(Heading::H(1)));
        assert_eq!(para_text(paras[0]), "Shuffled prefix");
        // xml:space="preserve" content is kept verbatim; val="0" toggles off.
        assert_eq!(para_text(paras[1]), " keeps  spaces ");
        assert!(!paras[1].runs[0].italic);

        fs::remove_dir_all(dir).unwrap();
    }

    #[::core::prelude::v1::test]
    fn oversized_documents_truncate_cleanly_with_a_note_flag() {
        let dir = std::env::temp_dir().join(format!("omni-docx-cap-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();

        // Blocks: paragraphs past the cap flip the truncated flag and parsing
        // stops cleanly at MAX_BLOCKS.
        let path = dir.join("many.docx");
        let mut document = String::from(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
        );
        for i in 0..(MAX_BLOCKS + 5) {
            let _ = write!(document, "<w:p><w:r><w:t>paragraph {i}</w:t></w:r></w:p>");
        }
        document.push_str("</w:body></w:document>");
        build_docx(
            &path,
            &[
                ("[Content_Types].xml", content_types()),
                ("_rels/.rels", root_rels()),
                ("word/document.xml", document.as_bytes()),
            ],
        );
        let doc = load_ok(&path);
        assert!(doc.truncated);
        assert_eq!(doc.blocks.len(), MAX_BLOCKS);

        // Images: the 51st flips the truncated flag without a block.
        let path = dir.join("many-images.docx");
        let mut document = String::from(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>"#,
        );
        for _ in 0..(MAX_INLINE_IMAGES + 1) {
            document.push_str(&drawing_xml("rId2"));
        }
        document.push_str("</w:body></w:document>");
        build_docx(
            &path,
            &[
                ("[Content_Types].xml", content_types()),
                ("_rels/.rels", root_rels()),
                ("word/document.xml", document.as_bytes()),
                ("word/_rels/document.xml.rels", document_rels()),
                ("word/media/dot.png", &png_bytes()),
            ],
        );
        let doc = load_ok(&path);
        assert!(doc.truncated);
        assert_eq!(doc.images_shown, MAX_INLINE_IMAGES);

        fs::remove_dir_all(dir).unwrap();
    }

    #[::core::prelude::v1::test]
    fn corrupt_and_incomplete_archives_report_short_reasons() {
        let dir = std::env::temp_dir().join(format!("omni-docx-bad-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();

        // Not a zip.
        let corrupt = dir.join("corrupt.docx");
        fs::write(&corrupt, b"definitely not a zip archive").unwrap();
        assert_eq!(
            load_docx(&corrupt).err().as_deref(),
            Some("Not a valid DOCX archive")
        );

        // Empty file.
        let empty = dir.join("empty.docx");
        fs::write(&empty, b"").unwrap();
        assert_eq!(load_docx(&empty).err().as_deref(), Some("File is empty"));

        // Missing part.
        let missing = dir.join("missing.docx");
        build_docx(
            &missing,
            &[
                ("[Content_Types].xml", content_types()),
                ("_rels/.rels", root_rels()),
            ],
        );
        assert_eq!(
            load_docx(&missing).err().as_deref(),
            Some("Not a valid DOCX document (missing word/document.xml)")
        );

        // Malformed XML.
        let malformed = dir.join("malformed.docx");
        build_docx(
            &malformed,
            &[
                ("[Content_Types].xml", content_types()),
                ("_rels/.rels", root_rels()),
                (
                    "word/document.xml",
                    b"<w:document><w:body><w:p></w:document>",
                ),
            ],
        );
        let reason = load_docx(&malformed).err().expect("malformed xml fails");
        assert!(
            reason.starts_with("Malformed document.xml"),
            "got: {reason}"
        );

        // Missing file.
        assert!(load_docx(&dir.join("nope.docx")).is_err());

        // No relationship part: hyperlink and image are skipped, text stays.
        let norels = dir.join("norels.docx");
        let document = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body><w:p><w:hyperlink r:id="missing"><w:r><w:t>text</w:t></w:r></w:hyperlink></w:p>{}</w:body></w:document>"#,
            drawing_xml("missing")
        );
        build_docx(
            &norels,
            &[
                ("[Content_Types].xml", content_types()),
                ("_rels/.rels", root_rels()),
                ("word/document.xml", document.as_bytes()),
            ],
        );
        let doc = load_ok(&norels);
        assert_eq!(doc.images_shown, 0);
        let paras = body_paragraphs(&doc);
        assert_eq!(para_text(paras[0]), "text");
        assert_eq!(paras[0].runs[0].link, None);

        fs::remove_dir_all(dir).unwrap();
    }

    /// Writes launch fixtures for manual UI verification:
    /// `cargo test -p omni-pane write_manual_docx_fixture -- --ignored`
    #[::core::prelude::v1::test]
    #[ignore]
    fn write_manual_docx_fixture() {
        let path = PathBuf::from("/tmp/omni-doc-fixture.docx");
        write_full_fixture(&path);
        println!("fixture written to {}", path.display());

        // A few thousand paragraphs to exercise scrolling without a freeze.
        let big = PathBuf::from("/tmp/omni-doc-big.docx");
        let mut document = String::from(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:pPr><w:pStyle w:val="Title"/></w:pPr><w:r><w:t>Large document</w:t></w:r></w:p>"#,
        );
        for i in 0..3000 {
            let _ = write!(
                document,
                "<w:p><w:r><w:t xml:space=\"preserve\">Paragraph {i} with some reading text to fill a line or two. </w:t></w:r></w:p>"
            );
        }
        document.push_str("</w:body></w:document>");
        build_docx(
            &big,
            &[
                ("[Content_Types].xml", content_types()),
                ("_rels/.rels", root_rels()),
                ("word/document.xml", document.as_bytes()),
            ],
        );
        println!("big fixture written to {}", big.display());

        // A text file misnamed .docx for the error-card check.
        fs::write("/tmp/omni-doc-corrupt.docx", b"plain text, not a document").unwrap();
        println!("corrupt fixture written to /tmp/omni-doc-corrupt.docx");
    }
}
