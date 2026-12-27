use super::name;
use crate::surface_a11y::OnPress as _;
use crate::text_input::SetText as _;
use gpui::Role;
mod print;
#[cfg(test)]
pub(crate) use print::print_document;

use crate::docx_edit::{self, EditMode};
use crate::docx_patch;
use crate::file_watch::Revision;
use crate::save_flow::{SaveFailure, SavePlan};
use crate::tab_capabilities::{Activity, TabCapabilities, TabEdits, ViewerVerbs, ZoomGesture};
use crate::viewer_commands::DocCommand;
use gpui::{
    App, Context, FocusHandle, Focusable, FontStyle, FontWeight, Hsla, ObjectFit, Render,
    UnderlineStyle, Window, div, hash, img, prelude::*, px, relative,
};
use gpui_component::{
    ActiveTheme, Sizable,
    menu::{ContextMenuExt, PopupMenu},
};
use omni_core::document_draft::DocumentDraft;
use omni_core::document_text::{self, Align, Document as SharedDocument, Emphasis, Source};
use omni_core::tab_footer::{TabFooterInfo, TabSummary};
use omni_core::xml_tree::escape;
use omni_core::{
    MediaState, Resource,
    viewer::{DocPosition, doc_format_from_extension},
};
use quick_xml::{
    Decoder, Reader,
    events::{BytesStart, Event},
    name::LocalName,
};
use std::io::Write as _;
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::Read as _,
    path::{Path, PathBuf},
    sync::Arc,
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
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Run {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strikethrough: bool,
    /// Hundredths of a point; `None` renders at the reading size.
    pub size: Option<u32>,
    pub color: Option<[u8; 3]>,
    pub align: Option<Align>,
    pub link: Option<String>,
    /// Ordinal of the `w:r` element, for in-place saves.
    pub source: Source,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Paragraph {
    pub runs: Vec<Run>,
    pub heading: Option<Heading>,
    /// `(kind, level, number)`; `number` is the per-level ordered counter.
    pub list: Option<(ListKind, u8, u64)>,
    /// Ordinal of the `w:p` element, for in-place saves.
    pub source: Source,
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
        source: Source,
    },
    /// Inline image; `image` indexes `DocxDocument::images`.
    Image {
        image: usize,
    },
}

pub(crate) struct DocxDocument {
    format: DocFormat,
    pub blocks: Vec<Block>,
    pub text: String,
    /// The same content mapped into the shared omni-core document-text
    /// model; Edit mode runs over this model while the reading view keeps
    /// the docx-local types (numbering counters, colspan, images).
    pub model: SharedDocument,
    pub(crate) words: usize,
    pub(crate) mode: EditMode,
    /// The original text of every part a save patches, by name; empty when
    /// the document cannot be saved in place.
    pub(crate) raw: std::collections::BTreeMap<String, String>,
    /// The paragraph style this document uses for each heading level.
    pub(crate) heading_styles: docx_patch::HeadingStyles,
    review: Review,
    /// Run sources the document hides (ordinals of `w:r` elements for Word);
    /// print output omits them.
    pub(crate) vanished: HashSet<usize>,
    /// What named styles add to the blocks; `model` leaves it out.
    styled: StyleLooks,
    /// Hidden pictures, by their order among the image blocks (ODT; Word
    /// hidden pictures never become blocks).
    pub(crate) vanished_pictures: HashSet<usize>,
    /// Index into the images by package path (ODT), kept so a saved
    /// document finds the images decoded when it was opened.
    pictures: Pictures,
    /// Decoded inline images, in document order; moved into the view layer.
    pub images: Vec<image::RgbaImage>,
    pub title: Option<String>,
    pub creator: Option<String>,
    pub paragraphs: u32,
    pub tables: u32,
    pub images_shown: u32,
    pub truncated: bool,
    /// True while secondary DOCX package/review inspection (protection checks,
    /// comments, revisions, embedded media) is still running in the background.
    review_pending: bool,
    /// Why the document cannot be saved in place, naming what would drop.
    pub(crate) save_refusal: Option<String>,
}

/// Formatting that comes from named styles, by source ordinal. The reading
/// view, print and exports show it. Editing and saving work on the model,
/// which holds only what a paragraph or run sets itself.
#[derive(Clone, Debug, Default)]
struct StyleLooks {
    runs: HashMap<usize, Emphasis>,
    lists: HashMap<usize, (ListKind, u8, u64)>,
}

impl StyleLooks {
    fn show(&self, blocks: &mut [Block]) {
        if self.runs.is_empty() && self.lists.is_empty() {
            return;
        }
        let show = |p: &mut Paragraph| {
            if p.list.is_none() && p.heading.is_none() {
                p.list = (p.source.index()).and_then(|i| self.lists.get(&i).copied());
            }
            for run in &mut p.runs {
                if let Some(look) = run.source.index().and_then(|i| self.runs.get(&i)) {
                    run.bold |= look.bold;
                    run.italic |= look.italic;
                    run.underline |= look.underline;
                    run.strikethrough |= look.strikethrough;
                }
            }
        };
        for block in blocks {
            match block {
                Block::Paragraph(p) => show(p),
                Block::Table { rows, .. } => (rows.iter_mut().flatten())
                    .flat_map(|cell| &mut cell.paragraphs)
                    .for_each(show),
                Block::Image { .. } => {}
            }
        }
    }
}

type Pictures = std::collections::BTreeMap<String, usize>;

/// Which word-processor format a doc tab holds (#402). DOCX keeps its
/// review panels and Word exports; ODT and RTF share the reading/edit/save
/// lifecycle with per-format gating for the DOCX-only verbs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DocFormat {
    Docx,
    Odt,
    /// Edits and saves in place through the omni-core RTF writer (#404).
    Rtf,
}

impl DocFormat {
    pub(crate) fn from_path(path: &Path) -> Self {
        match doc_format_from_extension(path) {
            Some("ODT") => Self::Odt,
            Some("RTF") => Self::Rtf,
            _ => Self::Docx,
        }
    }

    /// Label used in viewer status messages ("Word document"/"ODT document").
    fn label(self) -> &'static str {
        match self {
            Self::Docx => "Word document",
            Self::Odt => "ODT document",
            Self::Rtf => "RTF document",
        }
    }
}

/// What the registry admits for a document of `format` (#402): the DOCX-only
/// review panels and Word exports never appear on ODT or RTF tabs, and ODT has
/// no title heading.
#[cfg(test)]
pub(crate) fn doc_menu_row_applies(format: DocFormat, command: &crate::commands::Command) -> bool {
    let name = match format {
        DocFormat::Docx => "a.docx",
        DocFormat::Odt => "a.odt",
        DocFormat::Rtf => "a.rtf",
    };
    let tab = omni_core::Tab {
        resource: Resource::Media {
            path: name.into(),
            state: MediaState::for_kind(omni_core::ViewerKind::Doc),
        },
        pinned: false,
        preview: false,
    };
    matches!(
        command,
        crate::commands::Command::Viewer(crate::viewer_commands::ViewerCommand::Doc(_))
    ) && crate::command_registry::command_applies(
        &crate::command_registry::TabQuery::tab(Some(&tab)),
        command,
    )
}

/// #405: the Edit-mode heading picker's rows — the registry's own labels
/// and commands, with the title hidden where the format cannot store one.
#[cfg(test)]
pub(crate) fn heading_picker_rows(format: DocFormat) -> Vec<(&'static str, DocCommand)> {
    let mut rows: Vec<(&'static str, DocCommand)> = Vec::with_capacity(8);
    if format != DocFormat::Odt {
        rows.push(("Title", DocCommand::SetHeading(0)));
    }
    for level in 1..=6u8 {
        rows.push((level_label(level), DocCommand::SetHeading(level)));
    }
    rows.push(("Body Text", DocCommand::ClearHeading));
    rows
}

/// #405: the Edit-mode list-kind picker's rows — registry labels and
/// commands, with the explicit none last.
#[cfg(test)]
pub(crate) fn list_picker_rows() -> Vec<(&'static str, DocCommand)> {
    use omni_core::document_text::ListKind;
    vec![
        (
            level_list_label(ListKind::Bullet),
            DocCommand::SetListKind(ListKind::Bullet),
        ),
        (
            level_list_label(ListKind::Ordered),
            DocCommand::SetListKind(ListKind::Ordered),
        ),
        ("No List", DocCommand::ClearList),
    ]
}

/// Heading picker labels for levels 1..=6.
#[cfg(test)]
fn level_label(level: u8) -> &'static str {
    match level {
        1 => "Heading 1",
        2 => "Heading 2",
        3 => "Heading 3",
        4 => "Heading 4",
        5 => "Heading 5",
        _ => "Heading 6",
    }
}

/// List picker labels per kind.
#[cfg(test)]
fn level_list_label(kind: omni_core::document_text::ListKind) -> &'static str {
    match kind {
        omni_core::document_text::ListKind::Bullet => "Bulleted List",
        omni_core::document_text::ListKind::Ordered => "Numbered List",
    }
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
    vanish: Option<bool>,
    emphasis: OwnEmphasis,
    /// The list its paragraphs belong to, and their level there.
    num_id: Option<u32>,
    level: Option<u8>,
    based_on: Option<String>,
}

/// The emphasis one run or style sets itself.
#[derive(Clone, Copy, Debug, Default)]
struct OwnEmphasis {
    bold: Option<bool>,
    italic: Option<bool>,
    underline: Option<bool>,
    strikethrough: Option<bool>,
}

/// What `style`, or else the nearest style it is based on, says.
fn style_says<T>(
    style: Option<&str>,
    styles: &HashMap<String, StyleDef>,
    says: impl Fn(&StyleDef) -> Option<T>,
) -> Option<T> {
    let mut style = styles.get(style?)?;
    // Bounded against a cycle.
    for _ in 0..16 {
        let said = says(style);
        if said.is_some() {
            return said;
        }
        style = styles.get(style.based_on.as_deref()?)?;
    }
    None
}

/// The level Word's own "List Bullet 3" and "List Number 3" stand for. Each
/// has a separate list that starts at level 0.
fn list_style_level(name: &str) -> Option<u8> {
    let name = name.to_ascii_lowercase();
    let rest = (name.strip_prefix("list bullet ")).or_else(|| name.strip_prefix("list number "))?;
    let nth = rest.trim().parse::<u8>().ok()?;
    (2..=5).contains(&nth).then(|| nth - 1)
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

/// The defined paragraph style for each heading level, preferring Word's
/// own ids when several styles resolve to one level.
fn heading_styles(styles: &HashMap<String, StyleDef>) -> docx_patch::HeadingStyles {
    let mut ids: Vec<&String> = styles.keys().collect();
    ids.sort_by_key(|id| {
        let lower = id.to_ascii_lowercase();
        (!lower.starts_with("heading") && lower != "title", *id)
    });
    let mut out = docx_patch::HeadingStyles::new();
    for id in ids {
        match resolve_heading(id, styles) {
            Some(Heading::Title) => out.entry(0).or_insert_with(|| id.clone()),
            Some(Heading::H(level)) => out.entry(level).or_insert_with(|| id.clone()),
            None => continue,
        };
    }
    out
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
    let (mut vanish, mut based_on) = (None, None);
    let mut emphasis = OwnEmphasis::default();
    let (mut num_id, mut level) = (None, None);
    while let Ok(event) = reader.read_event() {
        match event {
            Event::Start(ref start) | Event::Empty(ref start) => match local_name(start).as_ref() {
                b"style" => {
                    current = attr(decoder, start, b"styleId");
                    name = None;
                    outline = None;
                    (vanish, based_on) = (None, None);
                    emphasis = OwnEmphasis::default();
                    (num_id, level) = (None, None);
                }
                b"vanish" => vanish = Some(is_on(attr(decoder, start, b"val").as_deref())),
                b"b" => emphasis.bold = Some(is_on(attr(decoder, start, b"val").as_deref())),
                b"i" => emphasis.italic = Some(is_on(attr(decoder, start, b"val").as_deref())),
                b"u" => {
                    let kind = attr(decoder, start, b"val");
                    emphasis.underline =
                        Some(is_on(kind.as_deref()) && kind.as_deref() != Some("none"));
                }
                b"strike" | b"dstrike" => {
                    emphasis.strikethrough = Some(is_on(attr(decoder, start, b"val").as_deref()));
                }
                b"numId" => {
                    num_id = attr(decoder, start, b"val").and_then(|v| v.trim().parse().ok());
                }
                b"ilvl" => {
                    level = attr(decoder, start, b"val").and_then(|v| v.trim().parse().ok());
                }
                b"basedOn" => based_on = attr(decoder, start, b"val"),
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
                            vanish: vanish.take(),
                            emphasis,
                            num_id: num_id.take(),
                            level: level.take(),
                            based_on: based_on.take(),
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

#[derive(Default)]
struct Review {
    properties: Vec<(String, String)>,
    comments: Vec<String>,
    revisions: Vec<String>,
    assets: Vec<(String, u64)>,
    objects: Vec<(String, u64)>,
    omitted: Vec<String>,
    language: Option<String>,
}

impl Review {
    fn omit(&mut self, label: &str) {
        if !self.omitted.iter().any(|v| v == label) {
            self.omitted.push(label.to_owned());
        }
    }

    fn merge(&mut self, other: Review) {
        self.properties.extend(other.properties);
        self.comments.extend(other.comments);
        self.revisions.extend(other.revisions);
        self.assets.extend(other.assets);
        self.objects.extend(other.objects);
        for label in other.omitted {
            self.omit(&label);
        }
        if self.language.is_none() {
            self.language = other.language;
        }
    }

    fn read_notes(&mut self, xml: &[u8], comments: bool) {
        let mut reader = Reader::from_reader(xml);
        reader.config_mut().expand_empty_elements = true;
        let decoder = reader.decoder();
        let mut current: Vec<(Vec<u8>, usize)> = Vec::new();
        let mut text = false;
        let rows = if comments {
            &mut self.comments
        } else {
            &mut self.revisions
        };
        while let Ok(event) = reader.read_event() {
            match event {
                Event::Start(ref tag) => {
                    let local = local_name(tag);
                    let kind = match local.as_ref() {
                        b"comment" if comments => "Comment",
                        b"ins" if !comments => "Inserted",
                        b"del" if !comments => "Deleted",
                        b"moveFrom" if !comments => "Moved from",
                        b"moveTo" if !comments => "Moved to",
                        b"pPrChange" | b"rPrChange" | b"sectPrChange" | b"tblPrChange"
                        | b"trPrChange" | b"tcPrChange"
                            if !comments =>
                        {
                            "Formatting"
                        }
                        b"t" | b"delText" => {
                            text = true;
                            continue;
                        }
                        b"p" => {
                            if let Some((_, index)) = current.last() {
                                let line: &mut String = &mut rows[*index];
                                line.push('\n');
                            }
                            continue;
                        }
                        _ => continue,
                    };
                    if rows.len() >= MAX_BLOCKS {
                        self.omit("Review list truncated");
                        return;
                    }
                    let author = attr(decoder, tag, b"author").unwrap_or_default();
                    let date = attr(decoder, tag, b"date").unwrap_or_default();
                    current.push((local.as_ref().to_vec(), rows.len()));
                    rows.push(format!("{kind} · {author} {date} — "));
                }
                Event::Text(value) if text => {
                    if let Some((_, index)) = current.last()
                        && let Ok(value) = value.unescape()
                    {
                        rows[*index].push_str(&value);
                    }
                }
                Event::End(ref tag) => {
                    let local = end_local_name(tag);
                    if matches!(local.as_ref(), b"t" | b"delText") {
                        text = false;
                    }
                    if current
                        .last()
                        .is_some_and(|(name, _)| name == local.as_ref())
                    {
                        current.pop();
                    }
                }
                Event::Eof => return,
                _ => {}
            }
        }
        self.omit("Unreadable review data");
    }
}

impl Paragraph {
    fn text(&self) -> String {
        self.runs.iter().map(|r| r.text.as_str()).collect()
    }
}

impl Cell {
    fn text(&self) -> String {
        self.paragraphs
            .iter()
            .map(Paragraph::text)
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Maps parsed blocks into the shared omni-core document-text model used
/// for Edit mode. Pure and GPUI-free; the mapping mirrors `collect_text` so
/// `document_text::plain_text` reproduces `DocxDocument::text` exactly.
fn shared_document(blocks: &[Block]) -> SharedDocument {
    let mut out = Vec::new();
    for block in blocks {
        match block {
            Block::Paragraph(p) => out.push(shared_paragraph_block(p)),
            Block::Table { rows, source } => out.push(shared_table(rows, *source)),
            Block::Image { .. } => {}
        }
    }
    SharedDocument { blocks: out }
}

fn shared_table(rows: &[Vec<Cell>], source: Source) -> document_text::Block {
    document_text::Block::Table {
        rows: rows
            .iter()
            .map(|row| row.iter().map(shared_cell).collect())
            .collect(),
        source,
    }
}

fn shared_cell(cell: &Cell) -> document_text::Cell {
    document_text::Cell {
        paragraphs: cell
            .paragraphs
            .iter()
            .map(|p| document_text::Paragraph {
                runs: shared_runs(&p.runs),
                list: None,
                source: p.source,
            })
            .collect(),
    }
}

fn shared_runs(runs: &[Run]) -> Vec<document_text::Run> {
    runs.iter()
        .map(|run| document_text::Run {
            text: run.text.clone(),
            style: document_text::RunStyle {
                bold: run.bold,
                italic: run.italic,
                underline: run.underline,
                strikethrough: run.strikethrough,
                size: run.size,
                color: run.color,
                align: run.align,
                link: run.link.clone(),
                source: run.source,
            },
        })
        .collect()
}

fn shared_paragraph_block(p: &Paragraph) -> document_text::Block {
    let runs = shared_runs(&p.runs);
    match p.heading {
        Some(heading) => document_text::Block::Heading {
            level: match heading {
                Heading::Title => 0,
                Heading::H(level) => level,
            },
            runs,
            source: p.source,
        },
        None => document_text::Block::Paragraph(document_text::Paragraph {
            runs,
            list: p.list.map(|(kind, depth, _)| document_text::ListMark {
                kind: match kind {
                    ListKind::Ordered => document_text::ListKind::Ordered,
                    ListKind::Bullet => document_text::ListKind::Bullet,
                },
                depth,
            }),
            source: p.source,
        }),
    }
}

impl DocxDocument {
    /// Outline rows of any format, indented by level.
    fn outline_lines(&self) -> Vec<String> {
        document_text::outline(&self.model)
            .into_iter()
            .map(|entry| format!("{}{}", "  ".repeat(entry.level.into()), entry.text))
            .collect()
    }

    /// Reading-view index of the nth outline entry's heading.
    fn outline_block(&self, entry: usize) -> Option<usize> {
        self.blocks
            .iter()
            .enumerate()
            .filter(|(_, block)| matches!(block, Block::Paragraph(p) if p.heading.is_some()))
            .nth(entry)
            .map(|(index, _)| index)
    }

    fn collect_text(&mut self) {
        let mut paragraphs = Vec::new();
        for block in &self.blocks {
            match block {
                Block::Paragraph(p) => {
                    let text = p.text();
                    paragraphs.push(text);
                }
                Block::Table { rows, .. } => {
                    for row in rows {
                        paragraphs.push(row.iter().map(Cell::text).collect::<Vec<_>>().join("\t"));
                    }
                }
                Block::Image { .. } => {}
            }
        }
        self.text = paragraphs.join("\n\n");
        self.model = shared_document(&self.blocks);
        self.words = self.text.split_whitespace().count();
    }

    fn notice(&self) -> String {
        let mut notes = Vec::new();
        if self.format == DocFormat::Rtf {
            if self.truncated {
                notes.push("Preview truncated. The rest of this file is not shown.".to_owned());
            }
            // A copy-only verdict names what a save would drop (#404).
            if let Some(refusal) = &self.save_refusal {
                notes.push(refusal.clone());
            }
            if !self.review.omitted.is_empty() {
                notes.push(format!("Not shown: {}.", self.review.omitted.join(", ")));
            }
            return notes.join(" ");
        }
        if self.truncated {
            notes
                .push("Preview truncated. Text editing and body exports are disabled.".to_string());
        }
        // A Word refusal shows where it matters, beside the editor and in the
        // Inspector; the Word preview itself is complete without it.
        if self.format == DocFormat::Odt
            && let Some(refusal) = &self.save_refusal
        {
            notes.push(refusal.clone());
        }
        if !self.review.revisions.is_empty() {
            notes.push("Revision preview includes insertions and move destinations, hides deletions and move sources. Formatting and table changes are approximate.".into());
        }
        if !self.review.omitted.is_empty() {
            notes.push(format!(
                "Omitted from body preview and text exports — {}",
                self.review.omitted.join(", ")
            ));
        }
        notes.join(" ")
    }
}

fn parse_core_properties(doc: &mut DocxDocument, xml: &[u8]) {
    let mut reader = Reader::from_reader(xml);
    let mut current = None;
    while let Ok(event) = reader.read_event() {
        match event {
            Event::Start(ref tag) => {
                current = match local_name(tag).as_ref() {
                    b"title" => Some("Title"),
                    b"creator" => Some("Creator"),
                    b"lastModifiedBy" => Some("Last editor"),
                    b"created" => Some("Created in Word"),
                    b"modified" => Some("Modified in Word"),
                    b"language" => Some("Language"),
                    _ => None,
                }
            }
            Event::Text(value) => {
                if let Some(label) = current
                    && let Ok(value) = value.unescape()
                {
                    let value = value.trim().to_owned();
                    if value.is_empty() {
                        continue;
                    }
                    match label {
                        "Title" => doc.title = Some(value),
                        "Creator" => doc.creator = Some(value),
                        "Language" => doc.review.language = Some(value),
                        _ => doc.review.properties.push((label.into(), value)),
                    }
                }
            }
            Event::End(_) => current = None,
            Event::Eof => break,
            _ => {}
        }
    }
}

/// Reads a zip part into a bounded byte buffer.
pub(crate) fn read_part<R: std::io::Read + std::io::Seek>(
    archive: &mut zip::ZipArchive<R>,
    part: &str,
) -> Option<Vec<u8>> {
    let file = archive.by_name(part).ok()?;
    if file.size() > MAX_MEDIA_ENTRY_BYTES {
        return None;
    }
    let mut bytes = Vec::with_capacity(file.size().min(8 * 1024 * 1024) as usize);
    file.take(MAX_MEDIA_ENTRY_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= MAX_MEDIA_ENTRY_BYTES).then_some(bytes)
}

/// Decodes an inline image, downscaled to the retina box. Smaller images
/// never scale up.
fn decode_inline(bytes: &[u8]) -> Option<image::RgbaImage> {
    let decoded = image::load_from_memory(bytes).ok()?;
    Some(
        if decoded.width() > MAX_INLINE_DIM || decoded.height() > MAX_INLINE_DIM {
            decoded.thumbnail(MAX_INLINE_DIM, MAX_INLINE_DIM).to_rgba8()
        } else {
            decoded.to_rgba8()
        },
    )
}

struct ParaDraft {
    runs: Vec<Run>,
    style: Option<String>,
    num_id: Option<u32>,
    level: u8,
    in_cell: bool,
    align: Option<Align>,
    source: Source,
}

impl ParaDraft {
    fn new(in_cell: bool, source: Source) -> Self {
        Self {
            runs: Vec::new(),
            style: None,
            num_id: None,
            level: 0,
            in_cell,
            align: None,
            source,
        }
    }
}

/// How many elements of each kind opened so far, skipped subtrees included,
/// so a source ordinal finds the same element in the raw markup.
#[derive(Default)]
struct Seen {
    paragraphs: usize,
    runs: usize,
    tables: usize,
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
    run: Option<Run>,
    /// The current run's own `w:vanish`, and its character style.
    run_vanish: (Option<bool>, Option<String>),
    /// The emphasis the current run sets itself.
    run_emphasis: OwnEmphasis,
    seen: Seen,
    table_source: Source,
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
                format: DocFormat::Docx,
                blocks: Vec::new(),
                words: 0,
                text: String::new(),
                model: SharedDocument::default(),
                mode: EditMode::CopyOnly,
                raw: Default::default(),
                heading_styles: Default::default(),
                review: Review::default(),
                vanished: Default::default(),
                styled: Default::default(),
                vanished_pictures: Default::default(),
                pictures: Default::default(),
                images: Vec::new(),
                title: None,
                creator: None,
                paragraphs: 0,
                tables: 0,
                images_shown: 0,
                truncated: false,
                review_pending: false,
                save_refusal: None,
            },
            styles,
            numbering,
            rels,
            skip_until: None,
            frames: vec![Frame::Body],
            para: None,
            run: None,
            run_vanish: (None, None),
            run_emphasis: OwnEmphasis::default(),
            seen: Seen::default(),
            table_source: Source::default(),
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

    fn run_hidden(&self) -> bool {
        if self.run.is_none() {
            return false;
        }
        let (own, style) = &self.run_vanish;
        let paragraph = self.para.as_ref().and_then(|p| p.style.as_deref());
        own.or_else(|| style_says(style.as_deref(), &self.styles, |s| s.vanish))
            .or_else(|| style_says(paragraph, &self.styles, |s| s.vanish))
            .unwrap_or(false)
    }

    /// The current run's emphasis with its character style and its
    /// paragraph's style. The reading view has its own look for headings.
    fn run_look(&self) -> Emphasis {
        let character = self.run_vanish.1.as_deref();
        let paragraph = (self.para.as_ref().and_then(|p| p.style.as_deref()))
            .filter(|style| resolve_heading(style, &self.styles).is_none());
        let on = |says: fn(&OwnEmphasis) -> Option<bool>| {
            says(&self.run_emphasis)
                .or_else(|| style_says(character, &self.styles, |s| says(&s.emphasis)))
                .or_else(|| style_says(paragraph, &self.styles, |s| says(&s.emphasis)))
                .unwrap_or(false)
        };
        Emphasis {
            bold: on(|e| e.bold),
            italic: on(|e| e.italic),
            underline: on(|e| e.underline),
            strikethrough: on(|e| e.strikethrough),
        }
    }

    /// The list and level the paragraph's style puts it in.
    fn style_list(&self, style: &str) -> Option<(u32, u8)> {
        let styles = &self.styles;
        let num_id = style_says(Some(style), styles, |s| s.num_id).filter(|id| *id != 0)?;
        let level = style_says(Some(style), styles, |s| s.level).filter(|level| *level != 0);
        let named = || {
            style_says(Some(style), styles, |s| {
                list_style_level(s.name.as_deref()?)
            })
        };
        Some((num_id, level.or_else(named).unwrap_or(0)))
    }

    fn list_mark(&mut self, num_id: u32, level: u8) -> (ListKind, u8, u64) {
        let level = level.min(MAX_LIST_LEVEL);
        match self.numbering.format(num_id, level) {
            NumFmt::Bullet => (ListKind::Bullet, level, 0),
            NumFmt::Ordered => (
                ListKind::Ordered,
                level,
                self.counters.next_number(num_id, level),
            ),
        }
    }

    fn finish_run(&mut self) {
        let hidden = self.run_hidden();
        let look = self.run_look();
        let Some(run) = self.run.take() else {
            return;
        };
        if run.text.is_empty() {
            return;
        }
        if hidden && let Some(index) = run.source.index() {
            self.doc.vanished.insert(index);
        }
        let own = Emphasis {
            bold: run.bold,
            italic: run.italic,
            underline: run.underline,
            strikethrough: run.strikethrough,
        };
        if look != own
            && let Some(index) = run.source.index()
        {
            self.doc.styled.runs.insert(index, look);
        }
        if let Some(para) = self.para.as_mut() {
            para.runs.push(run);
        }
    }

    fn finish_paragraph(&mut self) {
        let Some(mut draft) = self.para.take() else {
            return;
        };
        for run in &mut draft.runs {
            run.align = draft.align;
        }
        self.doc.paragraphs += 1;
        let heading = draft
            .style
            .as_deref()
            .and_then(|style| resolve_heading(style, &self.styles));
        let list = (draft.num_id.filter(|_| !draft.in_cell))
            .map(|num_id| self.list_mark(num_id, draft.level));
        if draft.num_id.is_none()
            && !draft.in_cell
            && heading.is_none()
            && let Some((num_id, level)) = draft.style.as_deref().and_then(|s| self.style_list(s))
            && let Some(index) = draft.source.index()
        {
            let mark = self.list_mark(num_id, level);
            self.doc.styled.lists.insert(index, mark);
        }
        let paragraph = Paragraph {
            runs: draft.runs,
            heading,
            list,
            source: draft.source,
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
        self.push_block(Block::Table {
            rows,
            source: self.table_source,
        });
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
        let Some(rgba) = decode_inline(&bytes) else {
            return;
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
                self.para = Some(ParaDraft::new(
                    in_cell,
                    Source::at(self.seen.paragraphs - 1),
                ));
            }
            b"vanish" if self.run.is_some() => {
                self.run_vanish.0 = Some(is_on(attr(decoder, start, b"val").as_deref()));
            }
            b"rStyle" if self.run.is_some() => {
                self.run_vanish.1 = attr(decoder, start, b"val");
            }
            b"r" if !empty => {
                self.run_vanish = (None, None);
                self.run_emphasis = OwnEmphasis::default();
                self.run = Some(Run {
                    text: String::new(),
                    bold: false,
                    italic: false,
                    underline: false,
                    strikethrough: false,
                    size: None,
                    color: None,
                    align: None,
                    link: self.pending_hyperlink.clone(),
                    source: Source::at(self.seen.runs - 1),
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
                    self.run_emphasis.bold = Some(on);
                }
            }
            b"i" => {
                let on = is_on(attr(decoder, start, b"val").as_deref());
                if let Some(run) = self.run.as_mut() {
                    run.italic = on;
                    self.run_emphasis.italic = Some(on);
                }
            }
            b"u" => {
                let kind = attr(decoder, start, b"val");
                let on = is_on(kind.as_deref()) && kind.as_deref() != Some("none");
                if let Some(run) = self.run.as_mut() {
                    run.underline = on;
                    self.run_emphasis.underline = Some(on);
                }
            }
            b"strike" | b"dstrike" => {
                let on = is_on(attr(decoder, start, b"val").as_deref());
                if let Some(run) = self.run.as_mut() {
                    run.strikethrough = on;
                    self.run_emphasis.strikethrough = Some(on);
                }
            }
            b"sz" => {
                if let Some(run) = self.run.as_mut() {
                    // Half points.
                    run.size = attr(decoder, start, b"val")
                        .and_then(|value| value.trim().parse::<u32>().ok())
                        .filter(|half| (1..=2000).contains(half))
                        .map(|half| half * 50);
                }
            }
            b"color" => {
                if let Some(run) = self.run.as_mut() {
                    run.color = attr(decoder, start, b"val")
                        .and_then(|value| document_text::parse_color(&value));
                }
            }
            b"jc" => {
                if let Some(para) = self.para.as_mut().filter(|_| self.run.is_none()) {
                    para.align = match attr(decoder, start, b"val").as_deref().map(str::trim) {
                        Some("left" | "start") => Some(Align::Left),
                        Some("center") => Some(Align::Center),
                        Some("right" | "end") => Some(Align::Right),
                        Some("both" | "distribute") => Some(Align::Justify),
                        _ => None,
                    };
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
            b"lang" if self.doc.review.language.is_none() => {
                self.doc.review.language = attr(decoder, start, b"val");
            }
            b"moveFrom" => self.skip_until = Some((b"moveFrom", 1)),
            b"del" => {
                // Tracked deletion: skip the whole subtree.
                self.skip_until = Some((b"del", 1));
            }
            b"tbl" if !self.in_cell() && !self.frames.contains(&Frame::Table) => {
                self.frames.push(Frame::Table);
                self.table_source = Source::at(docx_patch::TABLES + self.seen.tables - 1);
            }
            b"tbl" => {
                self.doc.review.omit("Nested tables");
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
                if self.run_hidden() {
                    // A picture in hidden text is hidden with it.
                } else if self.in_drawing
                    && !self.in_cell()
                    && let Some(embed) = attr(decoder, start, b"embed")
                {
                    let shown = self.doc.images_shown;
                    self.push_image(&embed, archive);
                    if shown == self.doc.images_shown {
                        self.doc.review.omit("Unavailable images");
                    }
                } else {
                    self.doc.review.omit("Linked or table images");
                }
            }
            b"object" => {
                self.doc.review.omit("Embedded objects");
                self.skip_until = Some((b"object", 1));
            }
            b"altChunk" => self.doc.review.omit("Imported content"),
            b"sectPr" | b"pict" => {
                if local_name(start).as_ref() == b"pict" {
                    self.doc.review.omit("VML shapes");
                }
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

/// The DOCX body as the shared text model, for EPUB creation (#635).
pub(crate) fn read_text_model(path: &Path) -> Result<document_text::Document, String> {
    let (doc, _) = load_docx(path)?;
    if doc.truncated {
        return Err("This document is too large to make an EPUB from".into());
    }
    Ok(shared_document(&doc.blocks))
}

struct DocxFollowUp {
    protected: bool,
    review: Review,
    body_mode: EditMode,
    body_refusal: Option<String>,
    raw: std::collections::BTreeMap<String, String>,
}

fn open_docx_archive(
    path: &Path,
) -> Result<(zip::ZipArchive<std::io::BufReader<fs::File>>, Revision), String> {
    let meta = fs::metadata(path).map_err(|err| {
        crate::file_watch::short_error(&err.to_string(), "Unable to open document")
    })?;
    if !meta.is_file() {
        return Err("Not a regular file".into());
    }
    if meta.len() == 0 {
        return Err("File is empty".into());
    }
    let revision = Revision::read(path);
    let file = fs::File::open(path).map_err(|err| {
        crate::file_watch::short_error(&err.to_string(), "Unable to open document")
    })?;
    let archive = zip::ZipArchive::new(std::io::BufReader::new(file)).map_err(|err| match err {
        zip::result::ZipError::InvalidArchive(_) => "Not a valid DOCX archive".to_owned(),
        _ => crate::file_watch::short_error(&err.to_string(), "Unable to open document"),
    })?;
    Ok((archive, revision))
}

fn parse_docx_body(
    archive: &mut zip::ZipArchive<std::io::BufReader<fs::File>>,
    document: &[u8],
) -> Result<DocxDocument, String> {
    let rels = read_part(archive, "word/_rels/document.xml.rels")
        .map(|bytes| parse_relationships(&bytes))
        .unwrap_or_default();
    let styles = read_part(archive, "word/styles.xml")
        .map(|bytes| parse_styles(&bytes))
        .unwrap_or_default();
    let numbering = read_part(archive, "word/numbering.xml")
        .map(|bytes| parse_numbering(&bytes))
        .unwrap_or_default();
    let mut parser = Parser::new(styles, numbering, rels);
    if let Some(bytes) = read_part(archive, "docProps/core.xml") {
        parse_core_properties(&mut parser.doc, &bytes);
    }
    let mut reader = Reader::from_reader(document);
    reader.config_mut().expand_empty_elements = true;
    let mut depth = 0usize;
    let mut root = false;
    let mut body = false;
    loop {
        if parser.halt {
            break;
        }
        let event = match reader.read_event() {
            Ok(event) => event,
            Err(err) => {
                return Err(format!(
                    "Malformed document.xml: {}",
                    crate::file_watch::short_error(&err.to_string(), "Unable to open document")
                ));
            }
        };
        match &event {
            Event::Start(tag) => {
                if depth == 0 {
                    if root || local_name(tag).as_ref() != b"document" {
                        return Err("Malformed document.xml root".into());
                    }
                    root = true;
                } else if depth == 1 && local_name(tag).as_ref() == b"body" {
                    if body {
                        return Err("Malformed document.xml body".into());
                    }
                    body = true;
                }
                depth += 1;
                match local_name(tag).as_ref() {
                    b"p" => parser.seen.paragraphs += 1,
                    b"r" => parser.seen.runs += 1,
                    b"tbl" => parser.seen.tables += 1,
                    _ => {}
                }
            }
            Event::End(_) => depth = depth.saturating_sub(1),
            Event::Eof if !body || depth != 0 => return Err("Malformed document.xml body".into()),
            _ => {}
        }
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
            Event::Start(ref start) => parser.handle_start(start, false, reader.decoder(), archive),
            Event::Empty(ref start) => parser.handle_start(start, true, reader.decoder(), archive),
            Event::Text(ref text) => {
                if parser.in_text
                    && let Some(run) = parser.run.as_mut()
                {
                    let value = text
                        .unescape()
                        .map_err(|e| format!("Malformed document.xml text: {e}"))?;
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

    let mut doc = parser.doc;
    doc.heading_styles = heading_styles(&parser.styles);
    doc.collect_text();
    // After the model is taken, which must not learn this.
    doc.styled.show(&mut doc.blocks);
    Ok(doc)
}

fn inspect_docx_package(
    archive: &mut zip::ZipArchive<std::io::BufReader<fs::File>>,
    document: &[u8],
) -> Result<(bool, Review), String> {
    let protected = docx_edit::protected_package(archive);
    let mut review = Review::default();
    for i in 0..archive.len() {
        let Some(part_name) = archive.name_for_index(i) else {
            continue;
        };
        if !part_name.ends_with('/')
            && (part_name.starts_with("word/media/") || part_name.starts_with("word/embeddings/"))
        {
            let target = if part_name.starts_with("word/media/") {
                &mut review.assets
            } else {
                &mut review.objects
            };
            let part = archive.by_index_raw(i).map_err(|e| e.to_string())?;
            target.push((part.name().to_owned(), part.size()));
            if part.name().starts_with("word/embeddings/") {
                review.omit("Embedded objects");
            }
            continue;
        }
        for (prefix, label) in [
            ("word/header", "Headers"),
            ("word/footer", "Footers"),
            ("word/footnotes", "Footnotes"),
            ("word/endnotes", "Endnotes"),
            ("word/embeddings/", "Embedded objects"),
        ] {
            if part_name.starts_with(prefix) {
                review.omit(label);
            }
        }
    }
    if archive.file_names().any(|key| key == "word/comments.xml") {
        if let Some(bytes) = read_part(archive, "word/comments.xml") {
            review.read_notes(&bytes, true);
        } else {
            review.omit("Unreadable comments");
        }
    }
    review.read_notes(document, false);
    Ok((protected, review))
}

fn apply_docx_follow_up(doc: &mut DocxDocument, follow_up: DocxFollowUp) {
    doc.review.merge(follow_up.review);
    doc.mode = follow_up.body_mode;
    doc.save_refusal = follow_up.body_refusal;
    if doc.save_refusal.is_none() || follow_up.protected || doc.truncated {
        doc.save_refusal = package_refusal(doc, follow_up.protected);
    }
    if doc.save_refusal.is_some() {
        doc.mode = EditMode::CopyOnly;
        doc.raw.clear();
    } else {
        doc.raw = follow_up.raw;
    }
    doc.review_pending = false;
}

/// Fast stage-1 DOCX load for interactive viewing: parses body, styles,
/// numbering and relationships, keeping edit/save gated honestly until
/// `inspect_docx_follow_up` finishes scanning review/protection metadata.
fn load_docx_body(path: &Path) -> Result<(DocxDocument, Revision), String> {
    let (mut archive, revision) = open_docx_archive(path)?;
    let document = read_part(&mut archive, "word/document.xml")
        .ok_or_else(|| "Not a valid DOCX document (missing word/document.xml)".to_owned())?;
    let mut doc = parse_docx_body(&mut archive, &document)?;
    doc.mode = EditMode::CopyOnly;
    doc.save_refusal = Some("Checking document protections and review metadata…".into());
    doc.review_pending = true;
    revision.check(path)?;
    Ok((doc, revision))
}

/// Stage-2 background inspection for an already-displayed DOCX document:
/// checks package protection, comments, revisions, embedded media and raw
/// patchable parts without blocking the initial body render.
fn inspect_docx_follow_up(
    path: &Path,
    expected: Revision,
    doc_text: &str,
    truncated: bool,
    has_parser_omitted: bool,
) -> Result<DocxFollowUp, String> {
    expected.check(path)?;
    let (mut archive, _) = open_docx_archive(path)?;
    let document = read_part(&mut archive, "word/document.xml")
        .ok_or_else(|| "Not a valid DOCX document (missing word/document.xml)".to_owned())?;
    let (protected, review) = inspect_docx_package(&mut archive, &document)?;
    let (body_mode, body_refusal) = docx_edit::edit_mode(&document, doc_text);
    let can_save_in_place = body_mode != EditMode::CopyOnly
        && body_refusal.is_none()
        && !protected
        && !truncated
        && !has_parser_omitted
        && review.revisions.is_empty()
        && review.comments.is_empty()
        && review.omitted.is_empty()
        && review.assets.is_empty();
    let raw = if can_save_in_place {
        docx_edit::raw_parts(&mut archive)
    } else {
        Default::default()
    };
    expected.check(path)?;
    Ok(DocxFollowUp {
        protected,
        review,
        body_mode,
        body_refusal,
        raw,
    })
}

/// Parse the DOCX package at `path` into its document model and the
/// revision stamp in-place saves check against. Runs off the UI thread;
/// contains no GPUI types.
pub(crate) fn load_docx(path: &Path) -> Result<(DocxDocument, Revision), String> {
    let (mut archive, revision) = open_docx_archive(path)?;
    let document = read_part(&mut archive, "word/document.xml")
        .ok_or_else(|| "Not a valid DOCX document (missing word/document.xml)".to_owned())?;
    let mut doc = parse_docx_body(&mut archive, &document)?;
    let (protected, review) = inspect_docx_package(&mut archive, &document)?;
    let (body_mode, body_refusal) = docx_edit::edit_mode(&document, &doc.text);
    doc.review.merge(review);
    // The body names exactly what would drop; the package only adds reasons
    // the body cannot see.
    doc.mode = body_mode;
    doc.save_refusal = body_refusal;
    if doc.save_refusal.is_none() || protected || doc.truncated {
        doc.save_refusal = package_refusal(&doc, protected);
    }
    if doc.save_refusal.is_some() {
        doc.mode = EditMode::CopyOnly;
    }
    if doc.mode != EditMode::CopyOnly {
        doc.raw = docx_edit::raw_parts(&mut archive);
    }
    revision.check(path)?;
    Ok((doc, revision))
}

/// Reasons outside the body that keep a Word document from saving in place.
fn package_refusal(doc: &DocxDocument, protected: bool) -> Option<String> {
    let review = &doc.review;
    if protected {
        return Some("This document is protected, signed, runs macros or records changes.".into());
    }
    if doc.truncated {
        return Some("Only part of this document was loaded.".into());
    }
    let mut drops = Vec::new();
    if !review.revisions.is_empty() {
        drops.push("tracked changes".to_owned());
    }
    if !review.comments.is_empty() {
        drops.push("comments".to_owned());
    }
    if let document_text::SaveVerdict::CopyOnly { reason } =
        document_text::SaveVerdict::from_omissions(&drops)
    {
        return Some(reason);
    }
    // These parts would survive a save, but saving beside them is not
    // supported yet.
    let mut beside: Vec<String> = review
        .omitted
        .iter()
        .map(|label| label.to_lowercase())
        .collect();
    if !review.assets.is_empty() {
        beside.push("embedded media".into());
    }
    (!beside.is_empty()).then(|| {
        format!(
            "In-place saves do not support documents with {} yet.",
            beside.join(", ")
        )
    })
}

// ---------------------------------------------------------------------------
// ODT loading (#402)
// ---------------------------------------------------------------------------

/// Format dispatch for the shared document viewer: `.odt` reads through the
/// omni-core ODT seam, everything else keeps the DOCX parser.
pub(crate) fn load_doc(path: &Path) -> Result<(DocxDocument, Revision), String> {
    match DocFormat::from_path(path) {
        DocFormat::Odt => load_odt(path),
        DocFormat::Rtf => load_rtf(path),
        DocFormat::Docx => load_docx(path),
    }
}

/// Loads the bounded prefix of an `.rtf` file into the viewer's blocks.
fn load_rtf(path: &Path) -> Result<(DocxDocument, Revision), String> {
    let failed = |err: std::io::Error| {
        crate::file_watch::short_error(&err.to_string(), "Unable to open document")
    };
    if !fs::metadata(path).map_err(failed)?.is_file() {
        return Err("Not a regular file".into());
    }
    let revision = Revision::read(path);
    let mut bytes = Vec::new();
    fs::File::open(path)
        .map_err(failed)?
        .take(omni_core::rtf::MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(failed)?;
    let rtf = omni_core::rtf::read_rtf(&bytes).map_err(|err| err.to_string())?;
    let doc = doc_document_from_rtf(rtf);
    revision.check(path)?;
    Ok((doc, revision))
}

/// Maps an RTF document into the viewer, with its save verdict and the
/// omission notices the reader reported (#404).
fn doc_document_from_rtf(rtf: omni_core::rtf::RtfDocument) -> DocxDocument {
    let mut doc = doc_document_from_model(DocFormat::Rtf, &rtf.model, &Pictures::new());
    (doc.mode, doc.save_refusal) = match omni_core::rtf::save_verdict(&rtf) {
        omni_core::document_text::SaveVerdict::Editable => (EditMode::Styled, None),
        omni_core::document_text::SaveVerdict::CopyOnly { reason } => {
            (EditMode::CopyOnly, Some(reason))
        }
    };
    doc.truncated = rtf.truncated;
    doc.review.omitted = rtf.omissions;
    doc
}

/// Loads an `.odt` package through `omni_core::odt` and maps the shared
/// document-text model into the viewer's local blocks.
fn load_odt(path: &Path) -> Result<(DocxDocument, Revision), String> {
    let meta = fs::metadata(path).map_err(|err| {
        crate::file_watch::short_error(&err.to_string(), "Unable to open document")
    })?;
    if !meta.is_file() {
        return Err("Not a regular file".into());
    }
    if meta.len() == 0 {
        return Err("File is empty".into());
    }
    let revision = Revision::read(path);
    let bytes = fs::read(path).map_err(|err| {
        crate::file_watch::short_error(&err.to_string(), "Unable to open document")
    })?;
    let odt = omni_core::odt::read_odt(&bytes).map_err(|err| err.to_string())?;
    let (images, pictures) = odt_pictures(&bytes, &odt.model);
    let mut doc = doc_document_from_odt(odt, &pictures);
    doc.images = images;
    let frames = doc
        .blocks
        .iter()
        .filter(|block| matches!(block, Block::Image { .. }))
        .count();
    if frames > doc.images_shown as usize {
        doc.review
            .omit(if pictures.len() >= MAX_INLINE_IMAGES as usize {
                "Images beyond the first 50"
            } else {
                "Unavailable images"
            });
    }
    if doc.mode != EditMode::CopyOnly {
        doc.raw = omni_core::odt::raw_parts(&bytes);
    }
    revision.check(path)?;
    Ok((doc, revision))
}

/// Decodes the package images a document's frames show, each once and up to
/// the inline-image limit.
fn odt_pictures(bytes: &[u8], model: &SharedDocument) -> (Vec<image::RgbaImage>, Pictures) {
    let mut images = Vec::new();
    let mut pictures = Pictures::new();
    let Ok(mut archive) = zip::ZipArchive::new(std::io::Cursor::new(bytes)) else {
        return (images, pictures);
    };
    for block in &model.blocks {
        let document_text::Block::Frame {
            image: Some(name), ..
        } = block
        else {
            continue;
        };
        if images.len() >= MAX_INLINE_IMAGES as usize {
            break;
        }
        if pictures.contains_key(name) {
            continue;
        }
        // An address outside the package has no member, so nothing loads.
        if let Some(image) = read_part(&mut archive, name.trim_start_matches("./"))
            .and_then(|bytes| decode_inline(&bytes))
        {
            pictures.insert(name.clone(), images.len());
            images.push(image);
        }
    }
    (images, pictures)
}

/// Maps an ODT document into the viewer, with its save verdict.
fn doc_document_from_odt(odt: omni_core::odt::OdtDocument, pictures: &Pictures) -> DocxDocument {
    let mut doc = doc_document_from_model(DocFormat::Odt, &odt.model, pictures);
    doc.vanished_pictures = odt
        .model
        .blocks
        .iter()
        .filter(|block| matches!(block, document_text::Block::Frame { .. }))
        .enumerate()
        .filter(|(_, block)| {
            block
                .source()
                .index()
                .is_some_and(|i| odt.hidden.contains(&i))
        })
        .map(|(order, _)| order)
        .collect();
    doc.vanished = odt.hidden.clone();
    doc.styled.runs = odt.styled.clone();
    doc.styled.show(&mut doc.blocks);
    (doc.mode, doc.save_refusal) = match omni_core::odt::save_verdict(&odt) {
        omni_core::odt::SaveVerdict::Editable => (EditMode::Styled, None),
        omni_core::odt::SaveVerdict::CopyOnly { reason } => (EditMode::CopyOnly, Some(reason)),
    };
    doc
}

/// Maps a shared-model document into the viewer's local block types.
/// Headings, styled runs and list marks carry over directly; ordered-list
/// numbers are assigned here (per depth, reset when nesting drops), and
/// table cells keep one paragraph per cell line at colspan 1.
fn doc_document_from_model(
    format: DocFormat,
    model: &SharedDocument,
    pictures: &Pictures,
) -> DocxDocument {
    let mut counters = ListCounters::default();
    let mut paragraphs = 0u32;
    let mut tables = 0u32;
    let mut images_shown = 0u32;
    let blocks: Vec<Block> = model
        .blocks
        .iter()
        .map(|block| match block {
            omni_core::document_text::Block::Heading {
                level,
                runs,
                source,
            } => {
                paragraphs += 1;
                Block::Paragraph(Paragraph {
                    heading: Some(match level {
                        0 => Heading::Title,
                        n => Heading::H(*n),
                    }),
                    runs: local_runs(runs),
                    list: None,
                    source: *source,
                })
            }
            omni_core::document_text::Block::Paragraph(paragraph) => {
                paragraphs += 1;
                let number = match paragraph.list {
                    Some(omni_core::document_text::ListMark { depth, .. }) => {
                        counters.next_number(1, depth)
                    }
                    None => 0,
                };
                Block::Paragraph(Paragraph {
                    heading: None,
                    runs: local_runs(&paragraph.runs),
                    list: paragraph.list.map(|mark| match mark.kind {
                        omni_core::document_text::ListKind::Ordered => {
                            (ListKind::Ordered, mark.depth, number)
                        }
                        omni_core::document_text::ListKind::Bullet => {
                            (ListKind::Bullet, mark.depth, 0)
                        }
                    }),
                    source: paragraph.source,
                })
            }
            omni_core::document_text::Block::Frame { image, .. } => {
                let shown = image.as_ref().and_then(|name| pictures.get(name));
                images_shown += u32::from(shown.is_some());
                Block::Image {
                    image: shown.copied().unwrap_or(usize::MAX),
                }
            }
            omni_core::document_text::Block::Table { rows, source } => {
                tables += 1;
                Block::Table {
                    rows: rows
                        .iter()
                        .map(|row| {
                            row.iter()
                                .map(|cell| Cell {
                                    paragraphs: cell
                                        .paragraphs
                                        .iter()
                                        .map(|paragraph| Paragraph {
                                            runs: local_runs(&paragraph.runs),
                                            heading: None,
                                            list: None,
                                            source: paragraph.source,
                                        })
                                        .collect(),
                                    colspan: 1,
                                })
                                .collect()
                        })
                        .collect(),
                    source: *source,
                }
            }
        })
        .collect();
    let mut doc = DocxDocument {
        format,
        blocks,
        words: 0,
        text: String::new(),
        model: SharedDocument::default(),
        mode: EditMode::CopyOnly,
        raw: Default::default(),
        heading_styles: Default::default(),
        review: Review::default(),
        vanished: Default::default(),
        styled: Default::default(),
        vanished_pictures: Default::default(),
        pictures: pictures.clone(),
        images: Vec::new(),
        title: None,
        creator: None,
        paragraphs,
        tables,
        images_shown,
        truncated: false,
        review_pending: false,
        save_refusal: None,
    };
    doc.collect_text();
    // The viewer's blocks hold no image provenance; saves need it.
    doc.model = model.clone();
    doc
}

/// Maps shared-model runs into the viewer's local run type.
fn local_runs(runs: &[omni_core::document_text::Run]) -> Vec<Run> {
    runs.iter()
        .map(|run| match run {
            omni_core::document_text::Run { text, style } => Run {
                text: text.clone(),
                bold: style.bold,
                italic: style.italic,
                underline: style.underline,
                strikethrough: style.strikethrough,
                size: style.size,
                color: style.color,
                align: style.align,
                link: style.link.clone(),
                source: style.source,
            },
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Reading view
// ---------------------------------------------------------------------------

/// Wider text column keeps lines readable at 13px.
const CONTENT_MAX_WIDTH: f32 = 760.;
const BODY_SIZE: f32 = 13.;
const BODY_LINE_HEIGHT: f32 = 1.55;
const IMAGE_MAX_HEIGHT: f32 = 480.;
const LIST_LEVEL_INDENT: f32 = 20.;
const LIST_MARKER_WIDTH: f32 = 26.;

/// The authored size the reading size stands for: Word's default body size.
const BODY_POINTS: f32 = 11.;

/// Reading size of a run in px, before zoom.
fn run_size(run: &Run, inherited: f32) -> f32 {
    run.size
        .map_or(inherited, |size| {
            size as f32 / 100. * BODY_SIZE / BODY_POINTS
        })
        .clamp(4., 200.)
}

/// An authored color, unless it would vanish into the theme's background
/// (black text on a dark theme).
fn readable_color([r, g, b]: [u8; 3], background: Hsla) -> Option<Hsla> {
    let luminance = |color: gpui::Rgba| {
        let linear = |c: f32| {
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(color.r) + 0.7152 * linear(color.g) + 0.0722 * linear(color.b)
    };
    let color = gpui::rgb(u32::from_be_bytes([0, r, g, b]));
    let (a, b) = (luminance(color), luminance(background.into()));
    let contrast = (a.max(b) + 0.05) / (a.min(b) + 0.05);
    (contrast >= 2.).then(|| color.into())
}

/// Splits runs after each stretch of spaces; `None` marks a line break.
fn split_words(runs: &[Run]) -> Vec<Option<Run>> {
    let mut out = Vec::new();
    for run in runs {
        for (index, line) in run.text.split('\n').enumerate() {
            if index > 0 {
                out.push(None);
            }
            let mut start = 0;
            let mut space = false;
            for (at, ch) in line.char_indices().chain([(line.len(), 'x')]) {
                if (space && !ch.is_whitespace() || at == line.len()) && at > start {
                    out.push(Some(Run {
                        text: line[start..at].to_owned(),
                        ..run.clone()
                    }));
                    start = at;
                }
                space = ch.is_whitespace();
            }
        }
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
pub(crate) enum DocPanel {
    Outline,
    Comments,
    Revisions,
    Assets,
    Compare,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
pub(crate) enum DocExport {
    Pdf,
    Text,
    Simplified,
    Markdown,
    Html,
    Csv,
    Media,
}

/// Messages set one after another, each ended as a sentence.
fn join_sentences(messages: &[String]) -> String {
    let mut text = String::new();
    for message in messages {
        if !text.is_empty() {
            if !text.ends_with(['.', '!', '?', '…', ':']) {
                text.push('.');
            }
            text.push(' ');
        }
        text.push_str(message);
    }
    text
}

impl EditMode {
    fn label(self) -> &'static str {
        match self {
            Self::Plain => "Plain paragraphs · blank lines start new paragraphs",
            Self::Styled => {
                "Styled text · formatting is kept when you save · blank lines start new paragraphs"
            }
            Self::CopyOnly => "Simplified editing only · export a copy to keep your changes",
        }
    }
}

impl DocExport {
    fn extension(self) -> &'static str {
        match self {
            Self::Pdf => "pdf",
            Self::Text => "txt",
            Self::Simplified => "docx",
            Self::Markdown => "md",
            Self::Html => "html",
            Self::Csv => "csv",
            Self::Media => "zip",
        }
    }

    fn warning(self, doc: &DocxDocument, dirty: bool) -> Result<String, &'static str> {
        if self == Self::Media {
            if doc.review.assets.is_empty() {
                return Err("No embedded media to export.");
            }
            return Ok(format!(
                "Export all {} original media files, including unused or hidden media. The ZIP may contain private metadata.",
                doc.review.assets.len()
            ));
        }
        if doc.truncated {
            return Err("Cannot export text from a truncated preview.");
        }
        if self == Self::Csv && doc.tables == 0 {
            return Err("No tables to export.");
        }
        let source = if dirty {
            "Current text draft"
        } else {
            "Loaded body"
        };
        let scope = match self {
            Self::Csv => {
                "Loaded tables only, separated by blank rows. Draft changes are excluded. Merges are flattened and formula-like cells are prefixed with an apostrophe."
            }
            Self::Markdown | Self::Html if !dirty => {
                "Approximate headings, lists, emphasis, links and simple tables. Page layout and images are excluded."
            }
            _ => {
                "Text only. Formatting, links, images and layout are dropped. Tables become tab-separated text."
            }
        };
        let source = if self == Self::Csv {
            "Saved body"
        } else {
            source
        };
        Ok(format!(
            "{source}. {scope} Comments and revision history are excluded. {} The original and draft stay unchanged.",
            doc.notice()
        ))
    }

    fn write(
        self,
        file: &mut fs::File,
        doc: &DocxDocument,
        draft: Option<&str>,
        source: &Path,
        revision: Revision,
    ) -> anyhow::Result<()> {
        let text = draft.unwrap_or(&doc.text);
        match self {
            Self::Pdf => anyhow::bail!("PDF export renders through WebKit"),
            Self::Text => file.write_all(text.as_bytes())?,
            Self::Simplified => docx_edit::simplified_copy(file, text)?,
            Self::Csv => file.write_all(doc.csv().as_bytes())?,
            Self::Markdown | Self::Html => {
                file.write_all(doc.markup(self == Self::Html, draft).as_bytes())?
            }
            Self::Media => {
                let check = || revision.check(source).map_err(anyhow::Error::msg);
                check()?;
                let mut archive = zip::ZipArchive::new(fs::File::open(source)?)?;
                let mut writer = zip::ZipWriter::new(file);
                let mut budget = 256 * 1024 * 1024u64;
                for (i, (name, size)) in doc.review.assets.iter().enumerate() {
                    anyhow::ensure!(*size <= budget, "Embedded media exceeds 256 MiB");
                    let entry = archive.by_name(name)?;
                    // Never turn an untrusted archive member into a filesystem path.
                    let leaf = name.rsplit('/').next().unwrap_or_default();
                    let safe: String = leaf
                        .chars()
                        .map(|ch| {
                            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
                                ch
                            } else {
                                '_'
                            }
                        })
                        .collect();
                    writer.start_file(
                        format!("{}-{safe}", i + 1),
                        zip::write::SimpleFileOptions::default(),
                    )?;
                    let copied = std::io::copy(&mut entry.take(*size + 1), &mut writer)?;
                    anyhow::ensure!(copied == *size, "Unexpected media size");
                    budget -= copied;
                }
                writer.finish()?;
                check()?;
            }
        }
        Ok(())
    }
}

/// `Convert…` from the saved file (#625), under the export menu's limits.
pub(crate) fn convert_file(
    source: &Path,
    target: omni_core::convert::FormatId,
    staged: &Path,
) -> anyhow::Result<()> {
    use omni_core::convert::FormatId;
    let format = match target {
        FormatId::PlainText => DocExport::Text,
        FormatId::Markdown => DocExport::Markdown,
        FormatId::Html => DocExport::Html,
        FormatId::Csv => DocExport::Csv,
        FormatId::Zip => DocExport::Media,
        _ => anyhow::bail!("Documents cannot export {}", target.label()),
    };
    let (doc, revision) = load_docx(source).map_err(anyhow::Error::msg)?;
    format.warning(&doc, false).map_err(anyhow::Error::msg)?;
    let mut file = fs::File::create(staged)?;
    format.write(&mut file, &doc, None, source, revision)
}

impl DocxDocument {
    fn csv(&self) -> String {
        let mut out = String::new();
        for block in &self.blocks {
            let Block::Table { rows, .. } = block else {
                continue;
            };
            if !out.is_empty() {
                out.push_str("\r\n");
            }
            for row in rows {
                for (i, cell) in row.iter().enumerate() {
                    if i != 0 {
                        out.push(',');
                    }
                    let text = cell.text();
                    out.push('"');
                    if text.trim_start().starts_with(['=', '+', '-', '@'])
                        || text.starts_with(['\t', '\r', '\n'])
                    {
                        out.push('\'');
                    }
                    out.push_str(&text.replace('"', "\"\""));
                    out.push('"');
                }
                out.push_str("\r\n");
            }
        }
        out
    }

    fn markup(&self, html: bool, draft: Option<&str>) -> String {
        use std::fmt::Write as _;
        let mut out = String::new();
        if html {
            out.push_str("<!doctype html><meta charset=\"utf-8\"><title>Document export</title>\n");
        }
        // Escape user text before adding any generated markup. Markdown
        // supports inline HTML and HTML tables, even with uneven rows.
        let inline = |text: &str| {
            let mut escaped = escape(text).replace('\n', "<br>");
            if !html {
                for ch in [
                    '\\', '`', '*', '_', '[', ']', '#', '!', '|', '~', '-', '+', '.',
                ] {
                    escaped = escaped.replace(ch, &format!("\\{ch}"));
                }
            }
            escaped
        };
        if let Some(draft) = draft {
            for paragraph in draft.split("\n\n") {
                let value = inline(paragraph);
                if html {
                    let _ = writeln!(out, "<p>{value}</p>");
                } else {
                    let _ = writeln!(out, "{value}\n");
                }
            }
            return out;
        }
        for block in &self.blocks {
            match block {
                Block::Paragraph(p) => {
                    let level = p.heading.map(|h| match h {
                        Heading::Title => 1,
                        Heading::H(n) => n,
                    });
                    let tag = level.map(|n| format!("h{n}")).unwrap_or_else(|| "p".into());
                    if html {
                        let _ = write!(out, "<{tag}>");
                    } else if let Some(depth) = level {
                        let _ = write!(out, "{} ", "#".repeat(depth as usize));
                    }
                    if let Some((kind, depth, number)) = p.list {
                        let prefix = if kind == ListKind::Ordered {
                            format!("{number}.")
                        } else if html {
                            "•".into()
                        } else {
                            "-".into()
                        };
                        let _ = write!(out, "{}{prefix} ", "  ".repeat(depth as usize));
                    }
                    for run in &p.runs {
                        let mut value = inline(&run.text);
                        for (enabled, style) in [
                            (run.bold, "strong"),
                            (run.italic, "em"),
                            (run.underline, "u"),
                            (run.strikethrough, "s"),
                        ] {
                            if enabled {
                                value = format!("<{style}>{value}</{style}>");
                            }
                        }
                        if let Some(link) = &run.link {
                            value = format!("<a href=\"{}\">{value}</a>", escape(link));
                        }
                        out.push_str(&value);
                    }
                    if html {
                        let _ = write!(out, "</{tag}>");
                    }
                    out.push_str("\n\n");
                }
                Block::Table { rows, .. } => {
                    out.push_str("<table>\n");
                    for row in rows {
                        out.push_str("<tr>");
                        for cell in row {
                            let _ = write!(
                                out,
                                "<td colspan=\"{}\">{}</td>",
                                cell.colspan,
                                escape(&cell.text()).replace('\n', "<br>")
                            );
                        }
                        out.push_str("</tr>\n");
                    }
                    out.push_str("</table>\n\n");
                }
                Block::Image { .. } => {}
            }
        }
        out
    }
}

/// The editor's find and replace bar (#549).
struct FindBar {
    open: bool,
    match_case: bool,
    query: gpui::Entity<gpui_component::input::InputState>,
    replacement: gpui::Entity<gpui_component::input::InputState>,
    /// Matches in the draft's text, refreshed whenever it or the query
    /// changes.
    matches: Vec<std::ops::Range<usize>>,
    _query_sub: gpui::Subscription,
}

impl FindBar {
    fn new(window: &mut Window, cx: &mut Context<DocxView>) -> Self {
        let mut input = |placeholder: &'static str| {
            cx.new(|cx| gpui_component::input::InputState::new(window, cx).placeholder(placeholder))
        };
        let (query, replacement) = (input("Find"), input("Replace with"));
        let _query_sub = cx.subscribe(&query, |this: &mut DocxView, _, event, cx| {
            if matches!(event, gpui_component::input::InputEvent::Change) {
                this.refresh_matches(cx);
                cx.notify();
            }
        });
        Self {
            open: false,
            match_case: false,
            query,
            replacement,
            matches: Vec::new(),
            _query_sub,
        }
    }
}

pub struct DocxView {
    path: PathBuf,
    /// Which word-processor format this tab holds (#402); decides the save
    /// writer and which viewer verbs apply.
    format: DocFormat,
    zoom: omni_core::ZoomState,
    pub(crate) shell: crate::viewer_shell::ViewerShell,
    doc: Option<Arc<DocxDocument>>,
    images: Vec<Arc<gpui::RenderImage>>,
    editing: bool,
    editor: gpui::Entity<gpui_component::input::TextareaState>,
    edit_loaded: bool,
    /// The document edits started from. Saves always patch this original,
    /// so sources and undo history stay valid across saves.
    basis: Option<Arc<DocxDocument>>,
    /// The styled model behind the editor's plain text.
    draft: DocumentDraft,
    /// The draft as last loaded or saved; anything else is unsaved.
    saved: SharedDocument,
    loaded: Option<Revision>,
    panel: Option<DocPanel>,
    /// The outline entry last opened, for the outline to mark.
    opened_heading: Option<usize>,
    _editor_sub: gpui::Subscription,
    save_status: Option<String>,
    find: FindBar,
    /// Scrolls the reading view; its children are the document's blocks.
    scroll: gpui::ScrollHandle,
    /// The position to show once the blocks have been laid out.
    restore: Option<DocPosition>,
    open_url: Arc<dyn Fn(&str, &mut Window, &mut App)>,
}

impl DocxView {
    fn make_editor(
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (
        gpui::Entity<gpui_component::input::TextareaState>,
        gpui::Subscription,
    ) {
        let editor = cx.new(|cx| gpui_component::input::TextareaState::new(window, cx));
        let _editor_sub = cx.subscribe(&editor, |this, editor, event, cx| {
            if matches!(event, gpui_component::input::InputEvent::Change) {
                editor.update(cx, |state, cx| {
                    crate::text_input::fit_tabs(state, crate::text_input::DEFAULT_INDENT, cx)
                });
                if this.save_status.as_deref() == Some("Saved") {
                    this.save_status = None;
                }
                this.sync_draft(cx);
                this.refresh_matches(cx);
                cx.notify();
            }
        });

        (editor, _editor_sub)
    }

    pub fn new(
        path: PathBuf,
        zoom: omni_core::ZoomState,
        position: DocPosition,
        open_url: Arc<dyn Fn(&str, &mut Window, &mut App)>,
        on_command: Arc<dyn Fn(crate::commands::Command, &mut Window, &mut App)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (editor, _editor_sub) = Self::make_editor(window, cx);
        let shell = crate::viewer_shell::ViewerShell::new(&path, on_command, cx);
        let find = FindBar::new(window, cx);
        let mut this = Self {
            format: DocFormat::from_path(&path),
            path,
            zoom,
            shell,
            doc: None,
            images: Vec::new(),
            editing: false,
            editor,
            edit_loaded: false,
            basis: None,
            draft: DocumentDraft::default(),
            saved: SharedDocument::default(),
            loaded: None,
            panel: None,
            opened_heading: None,
            _editor_sub,
            save_status: None,
            find,
            scroll: Default::default(),
            restore: Some(position),
            open_url,
        };
        // Evict decoded inline-image textures from all windows on tab close.
        cx.on_release(|this, cx| {
            for image in this.images.drain(..) {
                cx.drop_image(image, None);
            }
        })
        .detach();
        this.reload(window, cx);
        crate::file_watch::poll_loop(
            window,
            cx,
            |this| &this.shell.watch,
            |this| &mut this.shell.watch,
            |this, w, cx| {
                if this.shell.skip_reload(this.is_dirty(cx)) {
                    this.save_status = Some(
                        "Disk change detected. Your draft is kept. Export it before reloading."
                            .into(),
                    );
                    cx.notify();
                    return;
                }
                this.reload(w, cx);
            },
        );
        this
    }

    pub fn set_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.path != path {
            self.format = DocFormat::from_path(&path);
            self.path = path;
            self.shell.watch.set_path(self.path.clone());
            self.reload(window, cx);
        }
    }

    pub fn resource(&self) -> Resource {
        Resource::Media {
            path: self.path.clone(),
            state: MediaState::Doc {
                zoom: self.zoom,
                position: self.position(),
            },
        }
    }

    /// Where the reading view currently starts.
    fn position(&self) -> DocPosition {
        if let Some(waiting) = self.restore {
            return waiting;
        }
        let block = self.scroll.top_item();
        let Some(bounds) = self.scroll.bounds_for_item(block) else {
            return DocPosition::default();
        };
        let above = self.scroll.bounds().top() - self.scroll.offset().y - bounds.top();
        let within = f32::from(above) / f32::from(bounds.size.height).max(1.) * 1000.;
        DocPosition {
            block: block as u32,
            within: within.clamp(0., 1000.) as u16,
        }
    }

    /// Scrolls to the waiting position after a layout, clamped to the blocks
    /// and height the document has now.
    fn apply_restore(&mut self, cx: &mut Context<Self>) {
        let Some(position) = self.restore else {
            return;
        };
        let blocks = self.doc.as_ref().map_or(0, |doc| doc.blocks.len());
        let last = blocks.saturating_sub(1);
        let block = position.block as usize;
        let Some(bounds) = self.scroll.bounds_for_item(block.min(last)) else {
            return;
        };
        self.restore = None;
        let within = if block > last { 0 } else { position.within };
        let y = if (block, within) == (0, 0) {
            px(0.)
        } else {
            let into = bounds.size.height * (f32::from(within.min(1000)) / 1000.);
            self.scroll.bounds().top() - bounds.top() - into
        };
        let y = y.clamp(-self.scroll.max_offset().y, px(0.));
        self.scroll.set_offset(gpui::point(px(0.), y));
        cx.notify();
    }

    /// Leaves the outline and scrolls to one of its headings.
    pub(crate) fn open_heading(&mut self, entry: usize, cx: &mut Context<Self>) {
        let Some(block) = self.doc.as_ref().and_then(|doc| doc.outline_block(entry)) else {
            return;
        };
        self.panel = None;
        self.opened_heading = Some(entry);
        self.restore = Some(DocPosition {
            block: block as u32,
            within: 0,
        });
        cx.notify();
    }

    /// #522: Structured heading outline for the Inspector Outline section,
    /// sourced from the mapped document model's heading blocks and capped at
    /// `OUTLINE_CAP`.
    pub(crate) fn inspector_outline(&self) -> omni_core::source_info::OutlineData {
        use omni_core::source_info::{OUTLINE_CAP, OutlineData, OutlineEntry};
        let Some(doc) = &self.doc else {
            return OutlineData::default();
        };
        let all = document_text::outline(&doc.model);
        let truncated = all.len() > OUTLINE_CAP;
        let entries = all
            .into_iter()
            .take(OUTLINE_CAP)
            .enumerate()
            .map(|(idx, entry)| OutlineEntry {
                label: entry.text,
                line: idx,
                byte_offset: idx,
                level: entry.level.saturating_add(1),
            })
            .collect();
        OutlineData { entries, truncated }
    }

    #[cfg(test)]
    pub(crate) fn panel_for_test(&self) -> Option<DocPanel> {
        self.panel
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
            DocCommand::Review(panel) => {
                if self.doc.is_some() {
                    self.editing = false;
                    self.panel = (self.panel != Some(panel)).then_some(panel);
                    cx.notify();
                } else {
                    self.status(
                        format!("Load a {} before reviewing it.", self.format.label()),
                        cx,
                    );
                }
            }
            DocCommand::Export(format) => self.export(format, window, cx),
            DocCommand::ToggleEdit => self.toggle_edit(window, cx),
            DocCommand::SaveEdits => self.save_edits(cx).detach(),
            DocCommand::Undo => self.step_history(false, window, cx),
            DocCommand::Redo => self.step_history(true, window, cx),
            DocCommand::Bold => self.toggle_style("Bold", document_text::toggle_bold, window, cx),
            DocCommand::Italic => {
                self.toggle_style("Italic", document_text::toggle_italic, window, cx)
            }
            DocCommand::Underline => {
                self.toggle_style("Underline", document_text::toggle_underline, window, cx)
            }
            DocCommand::Strikethrough => self.toggle_style(
                "Strikethrough",
                document_text::toggle_strikethrough,
                window,
                cx,
            ),
            DocCommand::CycleHeading => self.cycle_heading(window, cx),
            DocCommand::ToggleList => self.toggle_list(window, cx),
            DocCommand::SetHeading(level) => self.set_heading_level(Some(level), window, cx),
            DocCommand::ClearHeading => self.set_heading_level(None, window, cx),
            DocCommand::SetListKind(kind) => self.set_list_kind(Some(kind), window, cx),
            DocCommand::ClearList => self.set_list_kind(None, window, cx),
            DocCommand::AddParagraph => self.add_paragraph(window, cx),
            DocCommand::RemoveParagraph => self.remove_paragraph(window, cx),
            DocCommand::NextCell => self.step_cell(true, window, cx),
            DocCommand::PreviousCell => self.step_cell(false, window, cx),
            DocCommand::ClearCell => self.clear_cell(window, cx),
            DocCommand::OpenFind => self.open_find(window, cx),
            DocCommand::CloseFind => self.close_find(window, cx),
            DocCommand::FindNext => self.step_match(true, window, cx),
            DocCommand::FindPrevious => self.step_match(false, window, cx),
            DocCommand::ToggleMatchCase => {
                self.find.match_case = !self.find.match_case;
                self.refresh_matches(cx);
                self.report_matches(cx);
            }
            DocCommand::ReplaceMatch => self.replace_match(window, cx),
            DocCommand::ReplaceAll => self.replace_every_match(window, cx),
        }
    }

    fn on_scroll_wheel(
        &mut self,
        event: &gpui::ScrollEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if crate::viewer::apply_doc_scroll_zoom(&mut self.zoom, event) {
            cx.stop_propagation();
            cx.notify();
        }
    }

    pub fn is_dirty(&self, cx: &App) -> bool {
        self.shell.flow.is_saving()
            || (self.edit_loaded
                && (self.draft.document() != &self.saved
                    || self.editor.read(cx).value().as_ref() != self.draft.text()))
    }

    /// Folds what was typed into the styled draft. Edits the model refuses
    /// stay in the editor and block saving until they are undone.
    fn sync_draft(&mut self, cx: &App) {
        if self.edit_loaded {
            let editor = self.editor.read(cx);
            let _ = self.draft.sync(editor.value().as_ref(), editor.cursor());
        }
    }

    fn refresh_matches(&mut self, cx: &App) {
        self.find.matches = if self.find.open {
            document_text::find_matches(
                self.draft.text(),
                self.find.query.read(cx).value().as_ref(),
                self.find.match_case,
            )
        } else {
            Vec::new()
        };
    }

    fn report_matches(&mut self, cx: &mut Context<Self>) {
        let count = self.find.matches.len();
        self.status(
            match count {
                0 => "No matches.".to_owned(),
                1 => "1 match.".to_owned(),
                count => format!("{count} matches."),
            },
            cx,
        );
    }

    /// Opens the bar, or returns to it, searching for the selected text.
    fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(range) = self.edit_target(window, cx) else {
            return;
        };
        self.find.open = true;
        let selected = &self.draft.text()[range];
        if !selected.is_empty() && !selected.contains('\n') {
            let selected = selected.to_owned();
            self.find
                .query
                .update(cx, |input, cx| input.set_text(selected, window, cx));
        }
        self.refresh_matches(cx);
        self.save_status = None;
        window.focus(&self.find.query.read(cx).focus_handle(cx), cx);
        cx.notify();
    }

    fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find.open = false;
        self.find.matches.clear();
        self.save_status = None;
        if let Some(focus) = self.edit_focus(cx) {
            window.focus(&focus, cx);
        }
        cx.notify();
    }

    /// Selects a match in the editor while focus stays in the bar.
    fn show_match(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let focused = window.focused(cx);
        let range = self.find.matches[index].clone();
        self.show_draft(range, window, cx);
        if let Some(focused) = focused {
            window.focus(&focused, cx);
        }
        self.status(
            format!("Match {} of {}.", index + 1, self.find.matches.len()),
            cx,
        );
    }

    /// Steps from the selection to the next or previous match, wrapping.
    fn step_match(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(selection) = self.edit_target(window, cx) else {
            return;
        };
        if self.find.query.read(cx).value().is_empty() {
            self.open_find(window, cx);
        }
        // Stepping with the bar closed resumes the last search.
        self.find.open = true;
        self.refresh_matches(cx);
        let matches = &self.find.matches;
        if matches.is_empty() {
            self.report_matches(cx);
            return;
        }
        let on_match = matches.contains(&selection);
        let index = if forward {
            let from = if on_match {
                selection.end
            } else {
                selection.start
            };
            let next = matches.partition_point(|found| found.start < from);
            if next == matches.len() { 0 } else { next }
        } else {
            let before = matches.partition_point(|found| found.start < selection.start);
            before.checked_sub(1).unwrap_or(matches.len() - 1)
        };
        self.show_match(index, window, cx);
    }

    fn replace_match(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(selection) = self.edit_target(window, cx) else {
            return;
        };
        self.refresh_matches(cx);
        if !self.find.matches.contains(&selection) {
            // Nothing is replaced before the reader has seen it selected.
            self.step_match(true, window, cx);
            return;
        }
        let text = self.find.replacement.read(cx).value().to_string();
        let after = selection.start + text.len();
        match self
            .draft
            .replace_all(selection.clone(), &[selection], &text)
        {
            Ok(()) => {
                let focused = window.focused(cx);
                self.show_draft(after..after, window, cx);
                if let Some(focused) = focused {
                    window.focus(&focused, cx);
                }
                self.step_match(true, window, cx);
            }
            Err(reason) => self.status(format!("Nothing was replaced: {reason}"), cx),
        }
    }

    fn replace_every_match(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(selection) = self.edit_target(window, cx) else {
            return;
        };
        self.refresh_matches(cx);
        let matches = std::mem::take(&mut self.find.matches);
        if matches.is_empty() {
            self.report_matches(cx);
            return;
        }
        let text = self.find.replacement.read(cx).value().to_string();
        let result = self.draft.replace_all(selection, &matches, &text);
        self.refresh_matches(cx);
        let message = match result {
            Ok(()) => {
                let caret = matches[0].start + text.len();
                let focused = window.focused(cx);
                self.show_draft(caret..caret, window, cx);
                if let Some(focused) = focused {
                    window.focus(&focused, cx);
                }
                match matches.len() {
                    1 => "Replaced 1 match.".to_owned(),
                    count => format!("Replaced {count} matches. Undo restores all of them."),
                }
            }
            Err(reason) => format!("Nothing was replaced: {reason}"),
        };
        self.status(message, cx);
    }

    fn find_bar(&self, window: &Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        use crate::commands::Command;
        use crate::viewer_commands::ViewerCommand;
        let button = |id: &'static str, label: &'static str, command: DocCommand| {
            let run = self.shell.workspace_run.clone();
            let command = Command::Viewer(ViewerCommand::Doc(command));
            let name = crate::command_registry::palette_label(&command).unwrap_or(label);
            crate::ui::labeled_button(id, gpui_component::Size::Small)
                .label(label)
                .tooltip(crate::commands::tooltip_text(name, command, window))
                .on_click(move |_, window, cx| {
                    if let Some(run) = &run {
                        run(command, window, cx);
                    }
                })
        };
        let field = |input: &gpui::Entity<gpui_component::input::InputState>| {
            div()
                .w(px(180.))
                .child(gpui_component::input::Input::new(input).small())
        };
        div()
            .id("docx-find")
            .key_context(crate::command_registry::KEY_CTX_DOC_FIND)
            .w_full()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .px_2()
            .py_1()
            .border_b_1()
            .map(|bar| crate::ui::chrome_surface(bar, cx))
            .child(field(&self.find.query))
            .child(button(
                "docx-find-previous",
                "Previous",
                DocCommand::FindPrevious,
            ))
            .child(button("docx-find-next", "Next", DocCommand::FindNext))
            .child({
                use gpui_component::Selectable as _;
                button("docx-find-case", "Aa", DocCommand::ToggleMatchCase)
                    .selected(self.find.match_case)
                    .toggled(self.find.match_case)
                    .when(self.find.match_case, |b| {
                        crate::ui::selected_surface(b.border_1(), cx)
                    })
            })
            .child(field(&self.find.replacement))
            .child(button("docx-replace", "Replace", DocCommand::ReplaceMatch))
            .child(button(
                "docx-replace-all",
                "Replace All",
                DocCommand::ReplaceAll,
            ))
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(cx.theme().muted_foreground)
                    .child(format!("{} found", self.find.matches.len())),
            )
            .child(button("docx-find-close", "Done", DocCommand::CloseFind))
            .into_any_element()
    }

    /// The selected byte range of the draft text.
    fn selection(&self, window: &mut Window, cx: &mut Context<Self>) -> std::ops::Range<usize> {
        use gpui::EntityInputHandler as _;
        let range = self
            .editor
            .update(cx, |input, cx| input.selected_text_range(true, window, cx))
            .map_or(0..0, |selection| selection.range);
        let text = self.draft.text();
        let byte = |target: usize| {
            let mut units = 0;
            text.char_indices()
                .find(|(_, ch)| {
                    let reached = units >= target;
                    units += ch.len_utf16();
                    reached
                })
                .map_or(text.len(), |(at, _)| at)
        };
        byte(range.start)..byte(range.end)
    }

    /// Shows the draft's text with `selection` selected and in view.
    fn show_draft(
        &mut self,
        selection: std::ops::Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = self.draft.text().to_owned();
        self.editor.update(cx, |input, cx| {
            if input.value().as_ref() != text {
                input.set_text(text, window, cx);
            }
            input.set_selected_range(selection, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    /// Prepares an editing verb: `None`, with the reason on screen, unless
    /// the draft is open and holds everything the editor shows.
    fn edit_target(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<std::ops::Range<usize>> {
        if !self.editing || !self.edit_loaded {
            self.status("Switch to Edit first.", cx);
            return None;
        }
        self.sync_draft(cx);
        if let Some(refusal) = self.draft.refusal() {
            self.status(format!("Cannot continue: {refusal}"), cx);
            return None;
        }
        Some(self.selection(window, cx))
    }

    fn toggle_style(
        &mut self,
        label: &str,
        toggle: fn(&mut SharedDocument, std::ops::Range<usize>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(range) = self.edit_target(window, cx) else {
            return;
        };
        if range.is_empty() {
            self.status(format!("Select text to change {label}."), cx);
            return;
        }
        let before = self.draft.document().clone();
        let _ = self.draft.edit(range.clone(), |doc| {
            toggle(doc, range.clone());
            Ok(range.clone())
        });
        self.status(
            if self.draft.document() == &before {
                format!("{label} does not apply to this selection.")
            } else {
                format!("{label} changed for the selection.")
            },
            cx,
        );
    }

    fn cycle_heading(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(range) = self.edit_target(window, cx) else {
            return;
        };
        // ODT has no title level to store; DOCX and RTF do.
        let title = self.format != DocFormat::Odt;
        let _ = self.draft.edit(range.clone(), |doc| {
            document_text::cycle_heading(doc, range.clone(), title);
            Ok(range.clone())
        });
        self.report_heading(range.start, cx);
    }

    /// The explicit heading setter behind `SetHeading`/`ClearHeading`
    /// (#405): same model op, same report as the cycle.
    fn set_heading_level(
        &mut self,
        level: Option<u8>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(range) = self.edit_target(window, cx) else {
            return;
        };
        let _ = self.draft.edit(range.clone(), |doc| {
            document_text::set_heading(doc, range.clone(), level);
            Ok(range.clone())
        });
        self.report_heading(range.start, cx);
    }

    /// What landed on the first paragraph the caret touches.
    fn report_heading(&mut self, offset: usize, cx: &mut Context<Self>) {
        self.status(
            match document_text::heading_at(self.draft.document(), offset) {
                None => "Headings do not apply inside tables.".to_owned(),
                Some(None) => "Paragraph is body text.".to_owned(),
                Some(Some(0)) => "Paragraph is the title.".to_owned(),
                Some(Some(level)) => format!("Paragraph is heading {level}."),
            },
            cx,
        );
    }

    fn toggle_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(range) = self.edit_target(window, cx) else {
            return;
        };
        let _ = self.draft.edit(range.clone(), |doc| {
            document_text::toggle_list(doc, range.clone());
            Ok(range.clone())
        });
        self.report_list(range.start, cx);
    }

    /// The explicit list-kind setter behind `SetListKind`/`ClearList`
    /// (#405): same model op, same report as the toggle.
    fn set_list_kind(
        &mut self,
        kind: Option<document_text::ListKind>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(range) = self.edit_target(window, cx) else {
            return;
        };
        let _ = self.draft.edit(range.clone(), |doc| {
            document_text::set_list(doc, range.clone(), kind);
            Ok(range.clone())
        });
        self.report_list(range.start, cx);
    }

    /// What landed on the first paragraph the caret touches.
    fn report_list(&mut self, offset: usize, cx: &mut Context<Self>) {
        self.status(
            match document_text::list_at(self.draft.document(), offset) {
                None => "Lists apply to body paragraphs only.",
                Some(None) => "Paragraph is outside any list.",
                Some(Some(document_text::ListKind::Bullet)) => "Paragraph is in a bulleted list.",
                Some(Some(document_text::ListKind::Ordered)) => "Paragraph is in a numbered list.",
            },
            cx,
        );
    }

    /// Whether the classifier admits an in-place save of this document.
    pub(crate) fn saves_in_place(&self) -> bool {
        self.doc
            .as_ref()
            .is_some_and(|doc| doc.mode != EditMode::CopyOnly)
    }

    pub(crate) fn has_tables(&self) -> bool {
        self.doc.as_ref().is_some_and(|doc| doc.tables > 0)
    }

    /// Selects a neighbouring cell's text, ready to be typed over.
    fn step_cell(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(range) = self.structure_target(window, cx) else {
            return;
        };
        match document_text::step_cell(self.draft.document(), range.start, forward) {
            Some(cell) => {
                self.save_status = None;
                self.show_draft(cell, window, cx);
            }
            None => self.status("This document has no tables.", cx),
        }
    }

    fn clear_cell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(range) = self.structure_target(window, cx) else {
            return;
        };
        let mut caret = None;
        let _ = self.draft.edit(range.clone(), |doc| {
            caret = document_text::clear_cell(doc, range.start);
            let after = caret.unwrap_or(range.start);
            Ok(after..after)
        });
        match caret {
            Some(caret) => {
                self.save_status = None;
                self.show_draft(caret..caret, window, cx);
            }
            None => self.status("Place the caret inside a table cell first.", cx),
        }
    }

    /// The caret for a structural verb, refused with the document's own
    /// reason when it cannot be saved in place.
    fn structure_target(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<std::ops::Range<usize>> {
        let range = self.edit_target(window, cx)?;
        if !self.saves_in_place() {
            let refusal = self.doc.as_ref().and_then(|doc| doc.save_refusal.clone());
            self.status(
                format!(
                    "The structure cannot be edited here. {}",
                    refusal.unwrap_or_default()
                ),
                cx,
            );
            return None;
        }
        Some(range)
    }

    fn add_paragraph(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(range) = self.structure_target(window, cx) else {
            return;
        };
        let mut caret = range.end;
        let _ = self.draft.edit(range.clone(), |doc| {
            caret = document_text::add_paragraph(doc, range.end);
            Ok(caret..caret)
        });
        self.save_status = None;
        self.show_draft(caret..caret, window, cx);
    }

    fn remove_paragraph(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(range) = self.structure_target(window, cx) else {
            return;
        };
        let mut caret = range.start;
        let result = self.draft.edit(range.clone(), |doc| {
            caret = document_text::remove_paragraphs(doc, range.clone())?;
            Ok(caret..caret)
        });
        match result {
            Ok(()) => {
                self.save_status = None;
                self.show_draft(caret..caret, window, cx);
            }
            Err(reason) => self.status(reason, cx),
        }
    }

    fn step_history(&mut self, redo: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editing || !self.edit_loaded {
            return;
        }
        self.sync_draft(cx);
        // Undoing refused text returns to the last state the model holds.
        let selection = if !redo && self.draft.refusal().is_some() {
            let caret = self.selection(window, cx).start;
            Some(caret..caret)
        } else if redo {
            self.draft.redo()
        } else {
            self.draft.undo()
        };
        if let Some(selection) = selection {
            self.save_status = None;
            self.show_draft(selection, window, cx);
            self.sync_draft(cx);
        }
    }

    #[cfg(test)]
    pub(crate) fn select_for_test(
        &mut self,
        range: std::ops::Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_draft(range, window, cx);
    }

    #[cfg(test)]
    pub(crate) fn position_for_test(&self) -> DocPosition {
        self.position()
    }

    #[cfg(test)]
    pub(crate) fn scroll_for_test(&mut self, position: DocPosition, cx: &mut Context<Self>) {
        self.restore = Some(position);
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn selection_for_test(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> std::ops::Range<usize> {
        self.selection(window, cx)
    }

    #[cfg(test)]
    pub(crate) fn set_find_for_test(
        &mut self,
        query: &str,
        replacement: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for (input, text) in [
            (&self.find.query, query),
            (&self.find.replacement, replacement),
        ] {
            let text = text.to_owned();
            input.update(cx, |input, cx| input.set_text(text, window, cx));
        }
    }

    #[cfg(test)]
    pub(crate) fn find_focused_for_test(&self, window: &Window, cx: &App) -> Option<bool> {
        self.find
            .open
            .then(|| self.find.query.read(cx).focus_handle(cx).is_focused(window))
    }

    #[cfg(test)]
    pub(crate) fn draft_for_test(&self) -> &SharedDocument {
        self.draft.document()
    }

    #[cfg(test)]
    pub(crate) fn editor_text_for_test(&self, cx: &App) -> String {
        self.editor.read(cx).value().to_string()
    }

    /// The text Start Speaking reads (#464). Reading mode speaks the
    /// parsed document's plain text; Edit mode prefers the live selection
    /// and falls back to the editor buffer — the same text the tab already
    /// exposes. An empty surface honestly offers nothing.
    pub(crate) fn speech_text(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        use gpui::EntityInputHandler as _;
        if !self.editing {
            let doc = self.doc.as_ref()?;
            let text = doc.text.trim().to_owned();
            return (!text.is_empty()).then_some(text);
        }
        let selection = self
            .editor
            .update(cx, |input, cx| {
                input.selected_text_range(true, window, cx).map(|sel| {
                    let value = input.value().to_string();
                    let start = omni_core::buffers::utf16_offset_to_byte(&value, sel.range.start);
                    let end = omni_core::buffers::utf16_offset_to_byte(&value, sel.range.end);
                    (start < end).then(|| value[start..end].to_owned())
                })
            })
            .flatten();
        let full = self.editor.read(cx).value().to_string();
        let text = omni_core::speech::speech_text(selection.as_deref(), &full)?;
        (!text.is_empty()).then_some(text)
    }

    #[cfg(test)]
    pub(crate) fn status_for_test(&self) -> String {
        self.save_status.clone().unwrap_or_default()
    }

    /// Whether there is a document for the exports to read.
    pub(crate) fn is_loaded(&self) -> bool {
        self.doc.is_some() && self.loaded.is_some()
    }

    /// What the view can run right now: editing rows follow the mode and the
    /// classifier, exports the loaded document.
    fn offers_command(&self, command: &crate::commands::Command) -> bool {
        self.row_is_live(command)
            && (!crate::command_registry::is_export(command) || self.is_loaded())
    }

    /// The context menu: the rows the gate offers for this document, with
    /// the Edit/Preview row's state-dependent label and Review and Export
    /// grouped.
    pub(crate) fn menu_entries(&self) -> Vec<crate::viewer_shell::ViewerMenuEntry> {
        use crate::commands::Command;
        use crate::viewer_commands::{DocCommand, ViewerCommand};
        let doc = |c| Command::Viewer(ViewerCommand::Doc(c));
        let edit_label = if self.editing {
            "Preview Document"
        } else {
            "Edit Document"
        };
        crate::offer::menu(
            &self.path,
            omni_core::ViewerKind::Doc,
            Default::default(),
            &self.shell.facts,
            |c| {
                matches!(
                    c,
                    Command::Convert
                        | Command::EditMetadata
                        | Command::Viewer(ViewerCommand::Doc(_))
                )
            },
            |c| self.offers_command(c),
        )
        .label_for(doc(DocCommand::ToggleEdit), edit_label.to_owned())
        .separator_before(doc(DocCommand::Review(DocPanel::Outline)))
        .separator_before(doc(DocCommand::Export(DocExport::Text)))
        .build()
    }

    /// Whether an editing row has something to act on: only in Edit mode, and
    /// structural, cell and formatting rows (#405) only where the classifier
    /// admits the save.
    pub(crate) fn row_is_live(&self, command: &crate::commands::Command) -> bool {
        let crate::commands::Command::Viewer(crate::viewer_commands::ViewerCommand::Doc(command)) =
            command
        else {
            return true;
        };
        (self.editing || !command.needs_edit_mode())
            && (self.saves_in_place()
                || !(command.is_structural() || command.is_cell() || command.is_formatting()))
            && (self.has_tables() || !command.is_cell())
    }

    /// Whether the shared #405 control row renders its buttons disabled: on
    /// copy-only documents the formatting verbs cannot be kept by a save, so
    /// the row stays visible but inert behind the copy-only explanation.
    #[cfg(test)]
    pub(crate) fn formatting_controls_disabled(&self) -> bool {
        !self.saves_in_place()
    }

    /// The status-area lines shown above the document: the latest status
    /// message, the edit-mode explanation and any document notices.
    pub(crate) fn status_messages(&self, cx: &App) -> Vec<String> {
        let mut messages = Vec::new();
        if let Some(message) = &self.save_status {
            messages.push(message.clone());
        }
        if self.editing
            && let Some(refusal) = self.draft.refusal()
        {
            messages.push(format!("This edit cannot be saved: {refusal}"));
        }
        if let Some(doc) = &self.doc {
            if self.editing {
                // The CopyOnly label's "export a copy" guidance is a DOCX
                // verb; ODT and RTF refusals point at the save-honesty reason.
                match (self.format, doc.mode) {
                    (_, EditMode::CopyOnly) if self.format != DocFormat::Docx => messages
                        .push("Save refused — this document has features that would drop.".into()),
                    _ => messages.push(doc.mode.label().to_string()),
                }
                if self.format == DocFormat::Docx
                    && let Some(refusal) = &doc.save_refusal
                {
                    messages.push(format!("{refusal} {}", docx_edit::COPY_GUIDANCE));
                }
            } else if self.is_dirty(cx) && self.panel != Some(DocPanel::Compare) {
                messages.push("Showing the loaded version. Unsaved edits remain in Edit.".into());
            }
            let notice = doc.notice();
            if !notice.is_empty() {
                messages.push(notice);
            }
        }
        messages
    }

    /// The editor's focus while editing: where ⌘Z and typing belong.
    pub(crate) fn edit_focus(&self, cx: &App) -> Option<FocusHandle> {
        self.editing.then(|| self.editor.read(cx).focus_handle(cx))
    }

    pub fn is_editing(&self) -> bool {
        self.editing
    }

    fn status(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        self.save_status = Some(message.into());
        cx.notify();
    }

    pub fn toggle_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.panel = None;
        if !self.editing && !self.edit_loaded {
            let Some(doc) = self.doc.clone() else {
                self.status(
                    format!(
                        "Cannot edit until the {} loads successfully.",
                        self.format.label()
                    ),
                    cx,
                );
                return;
            };
            if doc.truncated {
                self.status("Cannot edit a truncated preview.", cx);
                return;
            }
            if doc.review_pending {
                self.status("Still checking document protections and review notes.", cx);
                return;
            }
            // Edit mode runs over the shared document-text model; the
            // flattened text is identical to `doc.text` (asserted by tests),
            // which stays the save baseline.
            let value = document_text::plain_text(&doc.model);
            self.editor
                .update(cx, |input, cx| input.set_text(value, window, cx));
            if self.editor.read(cx).value().as_ref() != doc.text.as_str() {
                self.status("Could not load the complete text into the editor.", cx);
                return;
            }
            self.basis = Some(doc.clone());
            self.draft = DocumentDraft::new(doc.model.clone());
            self.saved = doc.model.clone();
            self.edit_loaded = true;
        }
        self.editing = !self.editing;
        match self.edit_focus(cx) {
            Some(focus) => window.focus(&focus, cx),
            None => window.focus(&self.shell.focus, cx),
        }
        self.save_status = None;
        cx.notify();
    }

    pub fn save_edits(&mut self, cx: &mut Context<Self>) -> gpui::Task<Result<(), String>> {
        self.sync_draft(cx);
        let copy_only_message = |doc: &DocxDocument, format: DocFormat| match format {
            DocFormat::Docx => {
                format!(
                    "Cannot save in place. {} {}",
                    doc.save_refusal.as_deref().unwrap_or_default(),
                    docx_edit::COPY_GUIDANCE
                )
            }
            DocFormat::Odt | DocFormat::Rtf => doc
                .save_refusal
                .clone()
                .unwrap_or_else(|| format!("Cannot save this {}.", format.label())),
        };
        let failure = if self.shell.flow.is_saving() {
            Some("A save is already in progress.".to_owned())
        } else if !self.edit_loaded || self.basis.is_none() || self.loaded.is_none() {
            Some("Load the document in Edit before saving.".to_owned())
        } else if !self.is_dirty(cx) {
            self.status("No unsaved changes.", cx);
            return gpui::Task::ready(Ok(()));
        } else if self.basis.as_ref().is_some_and(|doc| doc.review_pending) {
            Some("Still checking document protections and review notes.".to_owned())
        } else if let Some(doc) = self
            .basis
            .as_ref()
            .filter(|doc| doc.mode == EditMode::CopyOnly)
        {
            Some(copy_only_message(doc, self.format))
        } else {
            self.draft
                .refusal()
                .map(|refusal| format!("Cannot save this {}: {refusal}", self.format.label()))
        };
        if let Some(message) = failure {
            self.status(message.clone(), cx);
            return gpui::Task::ready(Err(message));
        }
        let path = self.path.clone();
        let expected = self.loaded.unwrap();
        let basis = self.basis.clone().unwrap();
        let format = self.format;
        let draft = self.draft.document().clone();
        let saving = draft.clone();
        self.status("Saving…", cx);
        // Both document save paths ride the shared save flow's custom-writer
        // entry (spec #473): each writer stages and renames itself (the ODT
        // package's staged temp file, verify-by-reparse and atomic rename,
        // the DOCX raw-copy rewrite), while the flow owns the saving flag,
        // the background dispatch, the completion-time target re-check
        // and the watch-stamp observation. The ODT save-honesty refusal
        // surfaces as a typed failure the shared status path renders.
        let plan = SavePlan::new(
            "A save is already in progress.".into(),
            "Document path changed during save. Check the original and draft.".into(),
            "Document viewer closed during save".into(),
        );
        self.shell.run_save_with(
            cx,
            |this| &mut this.shell,
            plan,
            move || {
                let result: Result<(DocxDocument, Revision), String> = match format {
                    DocFormat::Docx => docx_edit::save_docx_atomic(&path, expected, &basis, &draft)
                        .map_err(|err| err.to_string()),
                    DocFormat::Odt => crate::odt_edit::save_odt_atomic(
                        &path, expected, &basis.raw, &draft,
                    )
                    .map(|(saved, revision)| {
                        (doc_document_from_odt(saved, &basis.pictures), revision)
                    }),
                    // The guarded RTF save rewrites the file, verifies the
                    // staged bytes by reparsing them, and hands back the
                    // saved document (#404).
                    DocFormat::Rtf => crate::rtf_edit::save_rtf_atomic(&path, expected, &draft)
                        .map(|(saved, revision)| (doc_document_from_rtf(saved), revision)),
                };
                result
                    .map(|(mut doc, revision)| {
                        // The view already holds the decoded images.
                        doc.images.clear();
                        ((doc, revision), revision.stamp)
                    })
                    .map_err(|err| SaveFailure::failed(format!("Save failed: {err}")))
            },
            |this, cx, result| {
                let result = result
                    .and_then(|((doc, revision), stamp)| {
                        this.loaded = Some(revision);
                        this.saved = saving;
                        this.shell.load.file_size = stamp.len;
                        this.doc = Some(Arc::new(doc));
                        if this.is_dirty(cx) {
                            Err(SaveFailure::Failed(
                                "Earlier edits saved. Newer changes are still unsaved.".into(),
                            ))
                        } else {
                            Ok(())
                        }
                    })
                    .map_err(|failure| failure.message());
                this.status(
                    result
                        .as_ref()
                        .err()
                        .cloned()
                        .unwrap_or_else(|| "Saved".into()),
                    cx,
                );
                result
            },
        )
    }

    pub(super) fn footer_error(&self) -> Option<&str> {
        self.shell.load.error.as_deref()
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
            format: doc_format_from_extension(&self.path)
                .unwrap_or("Doc")
                .to_owned(),
            file_size: self.shell.load.file_size,
            has_size: (self.doc.is_some()
                || !self.shell.load.probed
                || self.shell.load.error.is_some())
                && (self.shell.load.file_size > 0 || self.shell.load.error.is_none()),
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
            rows.extend(doc.review.properties.iter().cloned());
            if let Some(language) = &doc.review.language {
                rows.push(("Language".into(), language.clone()));
            }
            rows.push(("Words in preview".into(), doc.words.to_string()));
            rows.push((
                "Editing".into(),
                if doc.review_pending {
                    "Checking…".into()
                } else {
                    match (self.format, doc.mode) {
                        (_, EditMode::CopyOnly) if self.format != DocFormat::Docx => {
                            "Save refused".into()
                        }
                        _ => doc.mode.label().into(),
                    }
                },
            ));
            // Review-derived rows are DOCX-only (#402): the other formats have
            // no comment, revision or embedded-media inventory.
            if self.format == DocFormat::Docx {
                rows.push(("Comments".into(), doc.review.comments.len().to_string()));
                rows.push((
                    "Tracked changes".into(),
                    doc.review.revisions.len().to_string(),
                ));
                rows.push(("Embedded media".into(), doc.review.assets.len().to_string()));
            }
            let outline = doc.outline_lines();
            if self.format == DocFormat::Docx || !outline.is_empty() {
                rows.push(("Headings".into(), outline.len().to_string()));
            }
            for heading in outline.iter().take(12) {
                rows.push(("Outline".into(), heading.clone()));
            }
            if outline.len() > 12 {
                rows.push((
                    "Outline".into(),
                    "See Document Outline for all headings".into(),
                ));
            }
            if self.format == DocFormat::Docx
                && let Some(refusal) = &doc.save_refusal
            {
                rows.push(("Save in place".into(), refusal.clone()));
            }
            if !doc.notice().is_empty() {
                rows.push(("Preview limits".into(), doc.notice()));
            }
            rows.push(("Paragraphs".into(), doc.paragraphs.to_string()));
            rows.push(("Tables".into(), doc.tables.to_string()));
            if self.format == DocFormat::Docx || doc.images_shown > 0 {
                rows.push(("Images".into(), doc.images_shown.to_string()));
            }
        } else if self.shell.load.probed && self.shell.load.error.is_none() {
            return rows;
        }
        if self.shell.load.file_size > 0 || self.shell.load.error.is_none() {
            rows.push((
                "Size".into(),
                omni_core::tab_footer::format_bytes_verbose(self.shell.load.file_size),
            ));
        }
        rows
    }

    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_dirty(cx) {
            self.status(
                "Disk change detected. Your draft is kept. Export it before reloading.",
                cx,
            );
            return;
        }
        self.shell.watch.bump();
        // A reload keeps the reader's place.
        self.restore = Some(self.position());
        if self.edit_loaded {
            // A new editor also drops the stale undo history.
            (self.editor, self._editor_sub) = Self::make_editor(window, cx);
        }
        self.edit_loaded = false;
        self.basis = None;
        self.draft = DocumentDraft::default();
        self.saved = SharedDocument::default();
        self.find.open = false;
        self.find.matches.clear();
        self.editing = false;
        self.panel = None;
        self.loaded = None;
        self.save_status = None;
        self.shell.load.file_size = 0;
        let generation = self.shell.watch.generation();
        self.shell.load.probed = false;
        // A reload restarts the loading clock (#776): a stale one would
        // flash "Loading…" on the first frame.

        self.shell.load.error = None;
        self.doc = None;
        // Drop decoded textures from all windows before replacing them.
        for image in std::mem::take(&mut self.images) {
            cx.drop_image(image, Some(window));
        }

        let format = self.format;
        let path = self.path.clone();
        let work = cx.background_executor().spawn(async move {
            let loaded = match format {
                DocFormat::Docx => load_docx_body(&path),
                _ => load_doc(&path),
            };
            loaded.map(|(mut doc, revision)| {
                let images = doc
                    .images
                    .drain(..)
                    .map(crate::viewer::rgba_to_render_image)
                    .collect();
                (doc, images, revision)
            })
        });

        cx.spawn_in(window, async move |weak, cx| {
            let outcome = work.await;
            let _ = weak.update_in(cx, |this, window, cx| {
                if !this.shell.watch.fresh(generation) {
                    if let Ok((_, images, _)) = outcome {
                        for image in images {
                            cx.drop_image(image, Some(window));
                        }
                    }
                    return;
                }
                // The stamp arrives from the background probe; the reading
                // view never stats on the main thread.
                if let Ok((_, _, revision)) = &outcome {
                    this.shell.watch.observe(revision.stamp);
                    this.loaded = Some(*revision);
                    this.shell.load.file_size = revision.stamp.len;
                }
                match outcome {
                    Ok((doc, images, revision)) => {
                        let doc_text = doc.text.clone();
                        let truncated = doc.truncated;
                        let has_parser_omitted = !doc.review.omitted.is_empty();
                        let run_follow_up = this.format == DocFormat::Docx;
                        this.doc = Some(Arc::new(doc));
                        this.images = images;
                        this.shell.load.error = None;
                        this.shell.load.probed = true;
                        cx.notify();

                        if run_follow_up {
                            let path = this.path.clone();
                            let follow_up_work = cx.background_executor().spawn(async move {
                                inspect_docx_follow_up(
                                    &path,
                                    revision,
                                    &doc_text,
                                    truncated,
                                    has_parser_omitted,
                                )
                            });
                            cx.spawn_in(window, async move |weak, cx| {
                                let follow_up = follow_up_work.await;
                                let _ = weak.update_in(cx, |this, _, cx| {
                                    if !this.shell.watch.fresh(generation)
                                        || this.loaded != Some(revision)
                                    {
                                        return;
                                    }
                                    if let Some(doc) = this.doc.as_mut().and_then(Arc::get_mut) {
                                        match follow_up {
                                            Ok(info) => apply_docx_follow_up(doc, info),
                                            Err(_) => {
                                                doc.mode = EditMode::CopyOnly;
                                                doc.raw.clear();
                                                doc.save_refusal = Some(
                                                    "Could not finish checking document protections; reload before editing."
                                                        .into(),
                                                );
                                                doc.review_pending = false;
                                            }
                                        }
                                        cx.notify();
                                    }
                                });
                            })
                            .detach();
                        }
                    }
                    Err(reason) => {
                        this.shell.load.error = Some(reason);
                        this.shell.load.probed = true;
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn export(&mut self, format: DocExport, window: &mut Window, cx: &mut Context<Self>) {
        if format == DocExport::Pdf {
            self.export_pdf(None, window, cx);
            return;
        }
        let (Some(doc), Some(revision)) = (self.doc.clone(), self.loaded) else {
            self.status("Wait for the document to load before exporting.", cx);
            return;
        };
        let dirty = self.is_dirty(cx);
        let warning = match format.warning(&doc, dirty) {
            Ok(warning) => warning,
            Err(reason) => {
                self.status(reason, cx);
                return;
            }
        };
        let draft = dirty.then(|| self.editor.read(cx).value().to_string());
        let source = self.path.clone();
        let extension = format.extension();
        let stem = source.file_stem().unwrap_or_default().to_string_lossy();
        let suggested = format!("{stem}-copy.{extension}");
        let answer = window.prompt(
            gpui::PromptLevel::Warning,
            "Export a new file?",
            Some(&warning),
            &["Choose Location…", "Cancel"],
            cx,
        );
        cx.spawn(async move |weak, cx| {
            if !matches!(answer.await, Ok(0)) {
                return;
            }
            let choice = cx.update(|cx| {
                crate::file_dialog::new_path(
                    cx,
                    source.parent().unwrap_or(Path::new(".")),
                    Some(&suggested),
                )
            });
            let result = match choice.await {
                Ok(Ok(Some(path))) => {
                    let rx = cx.update(|cx| {
                        let dest = path.clone();
                        let title = format!("Export as .{extension}");
                        let managed = omni_core::jobs::Job::new(
                            omni_core::jobs::JobKind::Convert,
                            omni_core::jobs::ConcurrencyClass::CpuBounded,
                            title,
                            vec![source],
                            move |ctx, src| {
                                ctx.check()?;
                                docx_edit::export_new(&dest, extension, |file| {
                                    format.write(file, &doc, draft.as_deref(), src, revision)
                                })
                                .map_err(|e| format!("{e:#}"))?;
                                let bytes = std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
                                ctx.record(omni_core::jobs::JobItemOutcome::Written {
                                    source: src.to_path_buf(),
                                    output: dest.clone(),
                                    bytes,
                                });
                                ctx.completion_message(format!(
                                    "Exported {}. The original and draft are unchanged.",
                                    name(&dest)
                                ));
                                Ok(())
                            },
                        );
                        crate::jobs::JobManager::global(cx)
                            .update(cx, |jobs, cx| jobs.submit_observed(managed, cx).1)
                    });
                    let Ok(outcome) = rx.await else {
                        return;
                    };
                    match outcome.state {
                        omni_core::jobs::JobState::Succeeded => {
                            Ok(outcome.message.unwrap_or_else(|| {
                                format!(
                                    "Exported {}. The original and draft are unchanged.",
                                    name(&path)
                                )
                            }))
                        }
                        omni_core::jobs::JobState::Cancelled => {
                            Err(anyhow::Error::msg("Cancelled"))
                        }
                        _ => Err(anyhow::Error::msg(
                            outcome
                                .first_error
                                .unwrap_or_else(|| "Export failed".into()),
                        )),
                    }
                }
                Ok(Err(error)) => Err(error),
                _ => return,
            };
            let _ = weak.update(cx, |this, cx| {
                this.status(result.unwrap_or_else(|e| format!("Export failed: {e}")), cx)
            });
        })
        .detach();
    }

    fn review_view(
        &self,
        panel: DocPanel,
        doc: &DocxDocument,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let (title, lines) = match panel {
            DocPanel::Outline => ("Outline", doc.outline_lines()),
            DocPanel::Comments => ("Comments", doc.review.comments.clone()),
            DocPanel::Revisions => ("Tracked changes", doc.review.revisions.clone()),
            DocPanel::Assets => (
                "Embedded media and objects",
                doc.review
                    .assets
                    .iter()
                    .chain(doc.review.objects.iter())
                    .map(|(path, bytes)| {
                        format!(
                            "{path} · {}",
                            omni_core::tab_footer::format_bytes_verbose(*bytes)
                        )
                    })
                    .collect(),
            ),
            DocPanel::Compare => {
                let draft = if self.edit_loaded {
                    self.editor.read(cx).value().to_string()
                } else {
                    doc.text.clone()
                };
                let mut loaded = doc.text.split("\n\n");
                let mut edited = draft.split("\n\n");
                let mut differences = Vec::new();
                for i in 1.. {
                    let (before, after) = (loaded.next(), edited.next());
                    if before.is_none() && after.is_none() {
                        break;
                    }
                    if before != after {
                        differences.push(format!(
                            "Paragraph {i}\n− {}\n+ {}",
                            before.unwrap_or("(absent)"),
                            after.unwrap_or("(absent)")
                        ));
                    }
                }
                ("Loaded text (−) and draft (+) by paragraph", differences)
            }
        };
        let mut column = div()
            .id("docx-review")
            .size_full()
            .overflow_y_scroll()
            .p_4()
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(gpui::text!(title)),
            );
        if lines.is_empty() {
            column = column.child(crate::ui::empty_state(cx, "No entries"));
        }
        let total = lines.len();
        for (index, line) in lines.into_iter().enumerate() {
            let hover = cx.theme().muted;
            let row = div()
                .id(("docx-review-row", index))
                .py_2()
                .border_b_1()
                .border_color(cx.theme().border);
            column = column.child(match panel {
                DocPanel::Outline => {
                    let depth = line.len() - line.trim_start().len();
                    row.pl(px(depth as f32 * 8.))
                        .cursor_pointer()
                        .hover(move |row| row.bg(hover))
                        .role(Role::TreeItem)
                        .aria_label(line.trim_start().to_owned())
                        .aria_level(depth / 2 + 1)
                        .aria_position_in_set(index + 1)
                        .aria_size_of_set(total)
                        .aria_selected(self.opened_heading == Some(index))
                        .on_press(cx.listener(move |this, _, _, cx| this.open_heading(index, cx)))
                        .child(line.trim_start().to_owned())
                }
                _ => row.child(gpui::text!(line)),
            });
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                crate::ui::labeled_button("docx-back", gpui_component::Size::Small)
                    .label("Back to Document")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.panel = None;
                        cx.notify();
                    })),
            )
            .child(div().flex_1().min_h_0().child(column))
            .into_any_element()
    }

    /// One paragraph's text. GPUI shapes a text element at a single size, so
    /// paragraphs mixing sizes lay out word by word on a shared baseline.
    fn run_text(
        &self,
        para: &Paragraph,
        id: impl Into<gpui::ElementId>,
        size: f32,
        line_height: f32,
        color: Hsla,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let id = id.into();
        let bold = para.heading.is_some();
        let mut sizes = para.runs.iter().map(|run| run_size(run, size));
        let first = sizes.next().unwrap_or(size);
        let align = para.runs.iter().find_map(|run| run.align);
        if sizes.all(|size| size == first) {
            let text = self.styled_runs(&para.runs, id, first, line_height, bold, color, cx);
            return div()
                .w_full()
                .min_w_0()
                .map(|line| match align {
                    Some(Align::Center) => line.text_center(),
                    Some(Align::Right) => line.text_right(),
                    // GPUI cannot justify; justified text reads left-aligned.
                    _ => line,
                })
                .child(text)
                .into_any_element();
        }
        let mut line = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_wrap()
            .items_baseline()
            .map(|line| match align {
                Some(Align::Center) => line.justify_center(),
                Some(Align::Right) => line.justify_end(),
                _ => line,
            });
        for (index, word) in split_words(&para.runs).into_iter().enumerate() {
            let Some(word) = word else {
                line = line.child(div().w_full().h_0());
                continue;
            };
            let size = run_size(&word, size);
            line = line.child(self.styled_runs(
                &[word],
                gpui::ElementId::NamedChild(
                    std::sync::Arc::new(id.clone()),
                    index.to_string().into(),
                ),
                size,
                line_height,
                bold,
                color,
                cx,
            ));
        }
        line.into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn styled_runs(
        &self,
        runs: &[Run],
        id: gpui::ElementId,
        size: f32,
        line_height: f32,
        bold: bool,
        color: Hsla,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let accent = cx.theme().accent;
        let background = cx.theme().background;
        let mut text = String::new();
        let mut highlights = Vec::new();
        let mut links: Vec<String> = Vec::new();
        let mut ranges = Vec::new();
        for run in runs {
            let start = text.len();
            text.push_str(&run.text);
            let end = text.len();
            if end == start {
                continue;
            }
            let mut style = gpui::HighlightStyle::default();
            let color = run
                .color
                .and_then(|authored| readable_color(authored, background))
                .unwrap_or(color);
            style.color = Some(color);
            // Headings render bold regardless of the run's own properties.
            if run.bold || bold {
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
            if run.strikethrough {
                style.strikethrough = Some(gpui::StrikethroughStyle {
                    thickness: px(1.),
                    color: Some(color),
                });
            }
            highlights.push((start..end, style));
        }

        let text_style = gpui::TextStyle {
            color,
            font_size: px(size * self.zoom_scale() as f32).into(),
            line_height: relative(line_height),
            ..Default::default()
        };
        let styled = gpui::StyledText::new(text).with_default_highlights(&text_style, highlights);
        // The element shapes with the inherited size, so set it here too.
        let sized = div()
            .text_size(text_style.font_size)
            .line_height(text_style.line_height);
        if ranges.is_empty() {
            sized.child(styled).into_any_element()
        } else {
            let open_url = self.open_url.clone();
            sized
                .child(gpui::InteractiveText::new(id, styled).on_click(
                    ranges,
                    move |index, window, cx| {
                        if let Some(url) = links.get(index) {
                            open_url(url, window, cx);
                        }
                    },
                ))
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
        let total: u64 = rows
            .first()
            .map(|row| row.iter().map(|cell| u64::from(cell.colspan.max(1))).sum())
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
}

impl TabCapabilities for gpui::Entity<DocxView> {
    fn edits(&self) -> Option<&dyn TabEdits> {
        Some(self)
    }

    fn offers(&self, command: &crate::commands::Command, cx: &gpui::App) -> bool {
        let view = self.read(cx);
        if !view.offers_command(command) {
            return false;
        }
        if matches!(
            command,
            crate::commands::Command::Viewer(crate::viewer_commands::ViewerCommand::Doc(
                DocCommand::ClearCell
            ))
        ) && view.edit_loaded
            && !document_text::in_table_at(view.draft.document(), view.editor.read(cx).cursor())
        {
            return false;
        }
        true
    }

    fn unavailable(&self, command: &crate::commands::Command, cx: &gpui::App) -> Option<String> {
        let crate::commands::Command::Viewer(crate::viewer_commands::ViewerCommand::Doc(
            DocCommand::ClearCell,
        )) = command
        else {
            return None;
        };
        let view = self.read(cx);
        if !view.editing || !view.edit_loaded || !view.saves_in_place() || !view.has_tables() {
            return None;
        }
        let offset = view.editor.read(cx).cursor();
        (!document_text::in_table_at(view.draft.document(), offset))
            .then(|| "Move the cursor into a table cell".into())
    }

    fn activity(&self, _: &gpui::App) -> Activity {
        Activity::Idle
    }

    fn is_oversized(&self) -> bool {
        false
    }

    fn summary(&self, _: Option<&std::path::Path>, cx: &gpui::App) -> TabSummary {
        self.read(cx).summary()
    }

    fn inspector_metadata(&self, cx: &gpui::App) -> Vec<(String, String)> {
        self.read(cx).metadata()
    }

    fn footer_detail(
        &self,
        _: &TabSummary,
        info: &mut TabFooterInfo,
        cx: &gpui::App,
    ) -> Option<String> {
        let doc = self.read(cx);
        info.prepend(if doc.is_editing() { "Edit" } else { "View" });
        doc.footer_error().map(str::to_owned)
    }

    fn viewer(&self) -> Option<&dyn ViewerVerbs> {
        Some(self)
    }

    fn live_resource(&self, cx: &gpui::App) -> Option<omni_core::Resource> {
        Some(self.read(cx).resource())
    }

    fn live_title(&self, _: &gpui::App) -> Option<String> {
        None
    }

    fn set_path(&self, path: std::path::PathBuf, window: &mut gpui::Window, cx: &mut gpui::App) {
        self.update(cx, |view, cx| view.set_path(path, window, cx));
    }

    fn toolbar(&self, cx: &gpui::App) -> Option<crate::toolbar::ToolbarLive> {
        use crate::commands::Command;
        use crate::viewer_commands::ViewerCommand;
        let doc_cmd = |c| Command::Viewer(ViewerCommand::Doc(c));
        let view = self.read(cx);
        let editing = view.is_editing();
        let mut active = Vec::new();
        if editing && view.edit_loaded {
            let offset = view.editor.read(cx).cursor();
            let doc = view.draft.document();
            if let Some(style) = document_text::style_at(doc, offset) {
                if style.bold {
                    active.push(doc_cmd(DocCommand::Bold));
                }
                if style.italic {
                    active.push(doc_cmd(DocCommand::Italic));
                }
                if style.underline {
                    active.push(doc_cmd(DocCommand::Underline));
                }
                if style.strikethrough {
                    active.push(doc_cmd(DocCommand::Strikethrough));
                }
            }
            match document_text::heading_at(doc, offset) {
                Some(Some(level)) => active.push(doc_cmd(DocCommand::SetHeading(level))),
                Some(None) => active.push(doc_cmd(DocCommand::ClearHeading)),
                None => {}
            }
            match document_text::list_at(doc, offset) {
                Some(Some(kind)) => active.push(doc_cmd(DocCommand::SetListKind(kind))),
                Some(None) => active.push(doc_cmd(DocCommand::ClearList)),
                None => {}
            }
        }
        Some(crate::toolbar::ToolbarLive {
            shown: view.shell.load.error.is_none(),
            editing,
            can_undo: view.edit_loaded && view.draft.can_undo(),
            can_redo: view.edit_loaded && view.draft.can_redo(),
            view: editing.into(),
            active,
            ..crate::toolbar::ToolbarLive::new(&crate::toolbar::doc::DECL)
        })
    }

    fn focus_target(&self, cx: &gpui::App) -> Option<gpui::FocusHandle> {
        let view = self.read(cx);
        Some(view.edit_focus(cx).unwrap_or(view.shell.focus.clone()))
    }

    fn element(&self) -> gpui::AnyElement {
        use gpui::IntoElement as _;
        self.clone().into_any_element()
    }
}

impl ViewerVerbs for gpui::Entity<DocxView> {
    fn file_facts<'a>(&self, cx: &'a gpui::App) -> &'a crate::offer::SharedFacts {
        &self.read(cx).shell.facts
    }

    fn zoom_command(&self, gesture: ZoomGesture) -> Option<crate::viewer_commands::ViewerCommand> {
        use crate::viewer_commands::{DocCommand, ViewerCommand};
        Some(ViewerCommand::Doc(match gesture {
            ZoomGesture::Magnify(factor) => DocCommand::ZoomBy(factor),
            ZoomGesture::SmartMagnify => DocCommand::ZoomActual,
        }))
    }

    fn dispatch(
        &self,
        command: crate::viewer_commands::ViewerCommand,
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) -> bool {
        let crate::viewer_commands::ViewerCommand::Doc(command) = command else {
            return false;
        };
        self.update(cx, |view, cx| view.apply_doc_command(command, window, cx));
        true
    }
}

impl TabEdits for gpui::Entity<DocxView> {
    fn is_dirty(&self, cx: &gpui::App) -> bool {
        self.read(cx).is_dirty(cx)
    }

    fn save_edits(&self, cx: &mut gpui::App) -> gpui::Task<Result<(), String>> {
        self.update(cx, |view, cx| view.save_edits(cx))
    }
}

impl Focusable for DocxView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.shell.focus.clone()
    }
}

impl Render for DocxView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content: gpui::AnyElement = if let (Some(panel), Some(doc)) =
            (self.panel, self.doc.as_ref())
        {
            self.review_view(panel, doc, cx)
        } else if self.editing {
            let editor = div()
                .flex_1()
                .min_h_0()
                .key_context(crate::command_registry::KEY_CTX_DOC_EDIT)
                .child(crate::text_input::frame(
                    &self.editor,
                    crate::text_input::DEFAULT_INDENT,
                    gpui_component::input::Textarea::new(&self.editor)
                        .aria_label("Document text")
                        .h(gpui::relative(1.))
                        .appearance(false)
                        .bordered(false),
                ));
            div()
                .size_full()
                .flex()
                .flex_col()
                .when(self.find.open, |frame| {
                    frame.child(self.find_bar(window, cx))
                })
                .child(editor)
                .into_any_element()
        } else if let Some(reason) = self.shell.load.error.clone() {
            crate::viewer_shell::render_error_card(
                &name(&self.path),
                &[format!(
                    "Format: {}",
                    doc_format_from_extension(&self.path).unwrap_or("Doc")
                )],
                None,
                None,
                &reason,
                |this, w, cx| this.reload(w, cx),
                &self.shell,
                cx,
            )
        } else if !self.shell.load.probed {
            div()
                .size_full()
                .child({
                    let due =
                        crate::surface_a11y::loading_due(true, &mut self.shell.load.loading_since);

                    crate::surface_a11y::loading_element(due, cx)
                })
                .into_any_element()
        } else {
            let doc = self.doc.clone().expect("probed without a parsed document");
            let empty = doc.blocks.is_empty();
            // Blocks are direct children of the scroll container, so the
            // scroll handle can find and reach each one.
            let mut children = Vec::with_capacity(doc.blocks.len() + 2);
            let mut image_index = 0usize;
            for (index, block) in doc.blocks.iter().enumerate() {
                children.push(match block {
                    Block::Paragraph(para) => self.paragraph_element(para, index, cx),
                    Block::Table { rows, .. } => self.table_element(rows, index, cx),
                    Block::Image { image } => match self.images.get(*image) {
                        Some(render) => {
                            image_index += 1;
                            div()
                                .w_full()
                                .flex()
                                .justify_center()
                                .py(px(6.))
                                .child(
                                    img(render.clone())
                                        .id(("docx-image", image_index))
                                        .object_fit(ObjectFit::Contain)
                                        .max_w_full()
                                        .max_h(px(IMAGE_MAX_HEIGHT)),
                                )
                                .into_any_element()
                        }
                        None => div()
                            .w_full()
                            .py(px(6.))
                            .text_center()
                            .text_color(cx.theme().muted_foreground)
                            .child("Image not shown")
                            .into_any_element(),
                    },
                });
            }
            if doc.truncated {
                children.push(
                    div()
                        .mt(px(10.))
                        .text_size(px(12.))
                        .text_color(cx.theme().muted_foreground)
                        .child("Document truncated for preview")
                        .into_any_element(),
                );
            }
            if empty {
                children.push(
                    div()
                        .w_full()
                        .py(px(32.))
                        .flex()
                        .justify_center()
                        .text_color(cx.theme().muted_foreground)
                        .child("Empty document")
                        .into_any_element(),
                );
            }

            // Definite widths down the chain: each row stretches to the
            // scroll container and centers a reading column capped at
            // CONTENT_MAX_WIDTH; percentage widths against a flex-row
            // parent resolve indefinite and collapse text to one
            // character per line.
            let rows = children.into_iter().map(|child| {
                div()
                    .w_full()
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .items_center()
                    .px(px(16.))
                    .child(div().w_full().max_w(px(CONTENT_MAX_WIDTH)).child(child))
            });
            let view = cx.entity();
            div()
                .size_full()
                .relative()
                .child(
                    div()
                        .id(("docx-scroll", self.shell.watch.generation()))
                        .size_full()
                        .overflow_y_scroll()
                        .track_scroll(&self.scroll)
                        .flex()
                        .flex_col()
                        .py(px(24.))
                        .children(rows),
                )
                .when(self.restore.is_some(), |frame| {
                    // Lays out after the blocks, once their bounds exist.
                    frame.child(
                        gpui::canvas(
                            move |_, _, cx| view.update(cx, |this, cx| this.apply_restore(cx)),
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .size_0(),
                    )
                })
                .into_any_element()
        };

        let messages = self.status_messages(cx);
        let mut body = div().size_full().flex().flex_col();
        if !messages.is_empty() {
            body = body.child(
                div()
                    .w_full()
                    .px_2()
                    .py_1()
                    .text_size(px(12.))
                    .border_b_1()
                    .map(|bar| crate::ui::chrome_surface(bar, cx))
                    .child(join_sentences(&messages)),
            );
        }
        body = body.child(div().flex_1().min_h_0().child(content));
        let run_cb = self.shell.workspace_run.clone();
        // The context menu is generated once per open (ViewerShell).
        let rows = self.menu_entries();
        let context_menu = move |menu: PopupMenu, w: &mut Window, _: &mut Context<PopupMenu>| {
            crate::viewer_shell::fill_popup_menu(menu, &rows, &run_cb, w)
        };

        let surface = self
            .shell
            .surface("docx-viewer-surface", crate::command_registry::KEY_CTX_DOC)
            .overflow_hidden()
            .bg(cx.theme().background)
            .on_scroll(cx.listener(Self::on_scroll_wheel))
            .text_size(px(BODY_SIZE * self.zoom_scale() as f32))
            .child(body);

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

    #[test]
    fn banner_messages_are_separate_sentences() {
        let messages = [
            EditMode::CopyOnly.label().to_owned(),
            "It has tracked changes.".to_owned(),
            "Checking…".to_owned(),
            "Last".to_owned(),
        ];
        assert_eq!(
            join_sentences(&messages),
            "Simplified editing only · export a copy to keep your changes. \
             It has tracked changes. Checking… Last"
        );
    }

    #[test]
    fn odt_and_rtf_tables_and_text_export_through_the_shared_model() {
        let dir = tempfile::tempdir().unwrap();
        let rtf = dir.path().join("t.rtf");
        fs::write(
            &rtf,
            br"{\rtf1 {\b Head}\par\trowd\cellx1000\cellx2000 007\cell =x\cell\row\pard tail\par}",
        )
        .unwrap();
        let odt = dir.path().join("t.odt");
        fs::write(
            &odt,
            omni_core_odt_fixture(
                "<text:p>Head</text:p><table:table><table:table-row><table:table-cell><text:p>007</text:p></table:table-cell><table:table-cell><text:p>=x</text:p></table:table-cell></table:table-row></table:table>",
            ),
        )
        .unwrap();
        for path in [rtf, odt] {
            let (doc, revision) = load_doc(&path).unwrap();
            assert_eq!(doc.csv(), "\"007\",\"'=x\"\r\n", "{path:?}");
            for format in [
                DocExport::Text,
                DocExport::Markdown,
                DocExport::Html,
                DocExport::Csv,
            ] {
                assert!(format.warning(&doc, false).is_ok());
                let out = dir.path().join("out");
                let mut file = fs::File::create(&out).unwrap();
                format
                    .write(&mut file, &doc, None, &path, revision)
                    .unwrap();
                assert!(fs::read_to_string(out).unwrap().contains("007"));
            }
        }
    }

    fn omni_core_odt_fixture(body: &str) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        zip.start_file("mimetype", options).unwrap();
        zip.write_all(omni_core::odt::ODT_MIMETYPE.as_bytes())
            .unwrap();
        zip.start_file("content.xml", options).unwrap();
        write!(
            zip,
            "<office:document-content xmlns:office=\"urn:oasis:names:tc:opendocument:xmlns:office:1.0\" xmlns:text=\"urn:oasis:names:tc:opendocument:xmlns:text:1.0\" xmlns:table=\"urn:oasis:names:tc:opendocument:xmlns:table:1.0\"><office:body><office:text>{body}</office:text></office:body></office:document-content>"
        )
        .unwrap();
        zip.finish().unwrap().into_inner()
    }

    #[test]
    fn the_shared_document_text_model_mirrors_the_parsed_document() {
        use omni_core::document_text as dtext;
        let cell_text = |cell: &dtext::Cell| -> String {
            cell.paragraphs
                .iter()
                .map(|p| p.runs.iter().map(dtext::Run::as_text).collect::<String>())
                .collect::<Vec<_>>()
                .join("\n")
        };
        let dir = std::env::temp_dir().join(format!("omni-docx-model-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("model.docx");
        let document: &[u8] = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
<w:body>
  <w:p><w:pPr><w:pStyle w:val="Title"/></w:pPr><w:r><w:t>Report</w:t></w:r></w:p>
  <w:p><w:pPr><w:numPr><w:ilvl w:val="1"/><w:numId w:val="4"/></w:numPr></w:pPr><w:r><w:rPr><w:b/></w:rPr><w:t>bold item</w:t></w:r></w:p>
  <w:tbl><w:tr><w:tc><w:p><w:r><w:t>one</w:t></w:r></w:p><w:p><w:r><w:t>two</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>three</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
  <w:p><w:pPr><w:jc w:val="both"/></w:pPr><w:r><w:t>underlined </w:t></w:r><w:r><w:rPr><w:strike/><w:color w:val="1F4E79"/><w:sz w:val="29"/><w:u/></w:rPr><w:t>link</w:t></w:r></w:p>
</w:body></w:document>"#;
        build_docx(
            &path,
            &[
                ("[Content_Types].xml", content_types()),
                ("_rels/.rels", root_rels()),
                ("word/document.xml", document),
                ("word/numbering.xml", numbering_xml()),
            ],
        );
        let doc = load_ok(&path);
        let model = &doc.model;
        // The model flattens to exactly the Edit-mode text the viewer had.
        assert_eq!(dtext::plain_text(model), doc.text);
        assert_eq!(model.blocks.len(), 4);
        assert_eq!(
            model.blocks[0],
            dtext::Block::Heading {
                source: Default::default(),
                level: 0,
                runs: vec![dtext::Run::plain("Report")]
            }
        );
        let dtext::Block::Paragraph(item) = &model.blocks[1] else {
            panic!("expected a paragraph");
        };
        assert_eq!(
            item.list,
            Some(dtext::ListMark {
                kind: dtext::ListKind::Bullet,
                depth: 1
            })
        );
        assert!(matches!(
            &item.runs[0],
            dtext::Run { text, style }
                if text == "bold item" && style.bold && style.link.is_none()
        ));
        let dtext::Block::Table { rows, .. } = &model.blocks[2] else {
            panic!("expected a table");
        };
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].len(), 2);
        assert_eq!(cell_text(&rows[0][0]), "one\ntwo");
        assert_eq!(cell_text(&rows[0][1]), "three");
        let dtext::Block::Paragraph(last) = &model.blocks[3] else {
            panic!("expected a paragraph");
        };
        assert!(last.list.is_none());
        assert!(matches!(
            &last.runs[1],
            dtext::Run { text, style }
                if text == "link"
                    && style.underline
                    && style.strikethrough
                    && style.link.is_none()
                    && style.size == Some(1450)
                    && style.color == Some([0x1f, 0x4e, 0x79])
                    && style.align == Some(Align::Justify)
        ));
        // Mapping back into the viewer's own runs loses nothing.
        let Block::Paragraph(viewer) = &doc.blocks[3] else {
            panic!("expected a paragraph");
        };
        assert_eq!(local_runs(&last.runs), viewer.runs);
        fs::remove_dir_all(dir).unwrap();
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
        let Block::Table { rows, .. } = &doc.blocks[11] else {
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

    #[test]
    fn style_based_lists_and_emphasis_show_without_entering_the_model() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("styled.docx");
        let para = |style: &str, runs: &str| {
            format!(r#"<w:p><w:pPr><w:pStyle w:val="{style}"/></w:pPr>{runs}</w:p>"#)
        };
        let run =
            |props: &str, text: &str| format!("<w:r><w:rPr>{props}</w:rPr><w:t>{text}</w:t></w:r>");
        let document = format!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>{}{}{}{}{}</w:body></w:document>"#,
            para("ListBullet", &run("", "bullet")),
            para("ListBullet2", &run("", "nested")),
            para("ListNumber", &run("", "one")),
            para("ListNumber", &run("", "two")),
            para(
                "Loud",
                &(run("", "loud")
                    + &run(r#"<w:b w:val="0"/>"#, "calm")
                    + &run(r#"<w:rStyle w:val="Emphasis"/>"#, "both"))
            ),
        );
        let styles = br#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
<w:style w:type="paragraph" w:styleId="ListBullet"><w:name w:val="List Bullet"/><w:pPr><w:numPr><w:numId w:val="7"/></w:numPr></w:pPr></w:style>
<w:style w:type="paragraph" w:styleId="ListBullet2"><w:name w:val="List Bullet 2"/><w:pPr><w:numPr><w:numId w:val="7"/></w:numPr></w:pPr></w:style>
<w:style w:type="paragraph" w:styleId="NumberBase"><w:name w:val="Base"/><w:pPr><w:numPr><w:numId w:val="4"/></w:numPr></w:pPr></w:style>
<w:style w:type="paragraph" w:styleId="ListNumber"><w:name w:val="List Number"/><w:basedOn w:val="NumberBase"/></w:style>
<w:style w:type="paragraph" w:styleId="Loud"><w:name w:val="Loud"/><w:rPr><w:b/></w:rPr></w:style>
<w:style w:type="character" w:styleId="Emphasis"><w:name w:val="Emphasis"/><w:rPr><w:i/></w:rPr></w:style>
</w:styles>"#;
        build_docx(
            &path,
            &[
                ("[Content_Types].xml", content_types()),
                ("_rels/.rels", root_rels()),
                ("word/document.xml", document.as_bytes()),
                ("word/_rels/document.xml.rels", document_rels()),
                ("word/numbering.xml", numbering_xml()),
                ("word/styles.xml", styles),
            ],
        );
        let (doc, revision) = load_docx(&path).unwrap();
        let paras = body_paragraphs(&doc);
        let lists: Vec<_> = paras.iter().map(|p| p.list).collect();
        assert_eq!(
            lists,
            [
                Some((ListKind::Bullet, 0, 0)),
                Some((ListKind::Bullet, 1, 0)),
                Some((ListKind::Ordered, 0, 1)),
                Some((ListKind::Ordered, 0, 2)),
                None,
            ]
        );
        let looks: Vec<_> = paras[4].runs.iter().map(|r| (r.bold, r.italic)).collect();
        assert_eq!(looks, [(true, false), (false, false), (true, true)]);

        // Editing one word saves without writing any of it into the text.
        let mut draft = doc.model.clone();
        document_text::replace_range(&mut draft, 0..6, "marker").unwrap();
        let (saved, _) = crate::docx_edit::save_docx_atomic(&path, revision, &doc, &draft).unwrap();
        let body = &saved.raw["word/document.xml"];
        assert!(body.contains("marker") && !body.contains("numPr"), "{body}");
        assert_eq!(body.matches("<w:b ").count(), 1, "{body}");
        assert!(!body.contains("<w:i/>"), "{body}");
        assert_eq!(body_paragraphs(&saved)[0].list, lists[0]);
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
        assert!(DocExport::Text.warning(&doc, false).is_err());
        assert_eq!(doc.mode, EditMode::CopyOnly);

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

    #[::core::prelude::v1::test]
    fn rich_document_is_copy_only_and_exports_loaded_content() {
        let dir = std::env::temp_dir().join(format!("omni-docx-copy-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rich.docx");
        write_full_fixture(&path);
        let bytes = fs::read(&path).unwrap();
        let (doc, stamp) = load_docx(&path).unwrap();
        assert_eq!(doc.mode, EditMode::CopyOnly);
        assert!(docx_edit::save_docx_atomic(&path, stamp, &doc, &doc.model).is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert!(
            doc.save_refusal
                .as_deref()
                .unwrap()
                .contains("tracked changes")
        );
        assert_eq!(doc.outline_lines(), ["Annual Report", "    Custom styled"]);
        assert_eq!(doc.review.revisions.len(), 2);
        assert!(doc.review.revisions[1].contains("would delete"));
        assert!(doc.text.contains("inserted keeps tail"));
        assert!(!doc.text.contains("would delete"));
        assert!(
            DocExport::Text
                .warning(&doc, false)
                .unwrap()
                .contains("hides deletions")
        );
        assert!(doc.markup(false, None).contains("# Annual Report"));
        assert!(
            doc.markup(true, None)
                .contains("<a href=\"https://example.com/docs\">")
        );
        assert!(!doc.markup(true, Some("<script>")).contains("<script>"));
        assert_eq!(doc.csv(), "\"wide header\"\r\n\"alpha\",\"beta\"\r\n");
        let media = dir.join("media.zip");
        docx_edit::export_new(&media, "zip", |file| {
            DocExport::Media.write(file, &doc, None, &path, stamp)
        })
        .unwrap();
        let mut zip = zip::ZipArchive::new(fs::File::open(media).unwrap()).unwrap();
        assert_eq!(read_part(&mut zip, "1-dot.png").unwrap(), png_bytes());
        let copy = dir.join("copy.docx");
        docx_edit::export_new(&copy, "docx", |file| {
            DocExport::Simplified.write(file, &doc, Some("local draft"), &path, stamp)
        })
        .unwrap();
        assert_eq!(load_ok(&copy).text, "local draft");
        assert_eq!(fs::read(&path).unwrap(), bytes);
        fs::remove_dir_all(dir).unwrap();
    }

    #[::core::prelude::v1::test]
    fn review_separates_comments_and_moves_from_body_and_reports_omissions() {
        let dir = std::env::temp_dir().join(format!("omni-docx-review-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("notes.docx");
        let document = docx_edit::build_document_xml("kept").replace("<w:r>", "<w:moveFrom><w:r><w:t>old</w:t></w:r></w:moveFrom><w:moveTo><w:r><w:t>new</w:t></w:r></w:moveTo><w:r>");
        build_docx(&path, &[
            ("word/document.xml", document.as_bytes()),
            ("word/comments.xml", br#"<w:comments><w:comment w:author="Sam"><w:p><w:r><w:t>please check</w:t></w:r></w:p></w:comment></w:comments>"#),
            ("word/header1.xml", b"<w:hdr/>"),
            ("word/footnotes.xml", b"<w:footnotes/>"),
            ("docProps/core.xml", b"<core><lastModifiedBy>Ada</lastModifiedBy><language>en-GB</language><created>2026</created><modified>2027</modified></core>"),
        ]);
        let doc = load_ok(&path);
        assert_eq!(doc.text, "newkept");
        assert_eq!(doc.review.revisions.len(), 2);
        assert!(doc.review.comments[0].contains("Sam"));
        assert!(doc.review.comments[0].contains("please check"));
        assert!(doc.notice().contains("Headers"));
        assert!(doc.notice().contains("Footnotes"));
        assert_eq!(doc.review.language.as_deref(), Some("en-GB"));
        assert_eq!(doc.review.properties.len(), 3);
        fs::remove_dir_all(dir).unwrap();
    }

    #[::core::prelude::v1::test]
    fn tracking_settings_keep_even_plain_documents_copy_only() {
        let dir = std::env::temp_dir().join(format!("omni-docx-tracking-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("protected.docx");
        build_docx(
            &path,
            &[
                (
                    "word/document.xml",
                    docx_edit::build_document_xml("protected").as_bytes(),
                ),
                (
                    "word/settings.xml",
                    b"<w:settings><w:trackRevisions/></w:settings>",
                ),
            ],
        );
        let (doc, stamp) = load_docx(&path).unwrap();
        assert_eq!(doc.mode, EditMode::CopyOnly);
        let bytes = fs::read(&path).unwrap();
        assert!(docx_edit::save_docx_atomic(&path, stamp, &doc, &doc.model).is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
        fs::remove_dir_all(dir).unwrap();
    }

    #[gpui::test]
    fn docx_save_refuses_uninitialized_rich_and_conflicted_buffers(cx: &mut gpui::TestAppContext) {
        let dir = std::env::temp_dir().join(format!("omni-docx-safety-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("source.docx");
        write_full_fixture(&path);
        let rich = fs::read(&path).unwrap();
        cx.update(gpui_component::init);
        let mut view = None;
        let window = cx.add_window(|window, cx| {
            let entity = cx.new(|cx| {
                DocxView::new(
                    path.clone(),
                    Default::default(),
                    Default::default(),
                    Arc::new(|_, _, _| {}),
                    Arc::new(|_, _, _| {}),
                    window,
                    cx,
                )
            });
            view = Some(entity.clone());
            gpui_component::Root::new(entity, window, cx)
        });
        let view = view.unwrap();
        cx.run_until_parked();
        let update =
            |cx: &mut gpui::TestAppContext,
             action: fn(&mut DocxView, &mut Window, &mut Context<DocxView>)| {
                window
                    .update(cx, |_, w, cx| {
                        view.update(cx, |view, cx| action(view, w, cx))
                    })
                    .unwrap();
                cx.run_until_parked();
            };
        update(cx, |v, w, cx| {
            v.apply_doc_command(DocCommand::SaveEdits, w, cx)
        });
        assert_eq!(fs::read(&path).unwrap(), rich);
        update(cx, |v, w, cx| {
            v.toggle_edit(w, cx);
            assert!(v.edit_loaded);
            v.editor
                .update(cx, |input, cx| input.set_text("rich draft", w, cx));
            v.apply_doc_command(DocCommand::SaveEdits, w, cx);
            assert!(v.is_dirty(cx));
            v.editor.update(cx, |input, cx| {
                input.set_text(v.doc.as_ref().unwrap().text.clone(), w, cx)
            });
        });
        assert_eq!(fs::read(&path).unwrap(), rich);
        fs::write(&path, b"broken").unwrap();
        update(cx, DocxView::reload);
        update(cx, |v, w, cx| {
            v.toggle_edit(w, cx);
            assert!(!v.edit_loaded && !v.editing);
            v.apply_doc_command(DocCommand::SaveEdits, w, cx);
        });
        assert_eq!(fs::read(&path).unwrap(), b"broken");
        build_docx(
            &path,
            &[(
                "word/document.xml",
                docx_edit::build_document_xml("new").as_bytes(),
            )],
        );
        update(cx, DocxView::reload);
        update(cx, |v, w, cx| {
            v.toggle_edit(w, cx);
            assert_eq!(v.editor.read(cx).value().as_ref(), "new");
            v.editor
                .update(cx, |input, cx| input.set_text("draft", w, cx));
            v.apply_doc_command(DocCommand::SaveEdits, w, cx);
            v.editor
                .update(cx, |input, cx| input.set_text("newer draft", w, cx));
        });
        assert_eq!(load_ok(&path).text, "draft");
        cx.update(|cx| {
            let v = view.read(cx);
            assert!(v.is_dirty(cx));
            assert!(TabEdits::is_dirty(&view, cx), "the capability agrees");
            assert_eq!(v.editor.read(cx).value().as_ref(), "newer draft");
            assert!(v.save_status.as_deref().unwrap().contains("still unsaved"));
        });
        build_docx(
            &path,
            &[(
                "word/document.xml",
                docx_edit::build_document_xml("external").as_bytes(),
            )],
        );
        let external = fs::read(&path).unwrap();
        update(cx, |v, w, cx| {
            v.shell.watch.observe(Revision::read(&v.path).stamp);
            // The same change-detected step `poll_loop` runs for the
            // document viewer.
            if v.is_dirty(cx) {
                v.save_status = Some(
                    "Disk change detected. Your draft is kept. Export it before reloading.".into(),
                );
                cx.notify();
            } else {
                v.reload(w, cx);
            }
            v.apply_doc_command(DocCommand::SaveEdits, w, cx);
        });
        assert_eq!(fs::read(&path).unwrap(), external);
        cx.update(|cx| assert!(view.read(cx).is_dirty(cx)));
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

    #[test]
    fn mixed_sizes_lay_out_by_word_and_colors_stay_readable() {
        let run = |text: &str, size: Option<u32>| Run {
            text: text.into(),
            size,
            ..local_runs(&[document_text::Run::plain("")])[0].clone()
        };
        let words = split_words(&[run("two  words\nnext", None), run(" big", Some(2200))]);
        let texts: Vec<_> = words
            .iter()
            .map(|word| word.as_ref().map(|run| run.text.as_str()))
            .collect();
        assert_eq!(
            texts,
            [
                Some("two  "),
                Some("words"),
                None,
                Some("next"),
                Some(" "),
                Some("big")
            ]
        );
        assert_eq!(run_size(&run("", None), 18.), 18.);
        assert_eq!(run_size(&run("", Some(1100)), 18.), BODY_SIZE);
        assert_eq!(run_size(&run("", Some(2200)), 13.), BODY_SIZE * 2.);
        let (white, black) = (gpui::white(), gpui::black());
        assert!(readable_color([0; 3], white).is_some());
        assert!(
            readable_color([0; 3], black).is_none(),
            "falls back to the theme"
        );
        assert!(readable_color([255, 0, 0], black).is_some());
    }

    // -- #402: ODT opens through the same document viewer --------------------

    #[test]
    fn odt_tabs_gate_docx_only_menu_rows() {
        use crate::commands::Command;
        use crate::viewer_commands::{DocCommand, ViewerCommand};
        let cmd = |c: DocCommand| Command::Viewer(ViewerCommand::Doc(c));
        // Shared rows apply on every doc tab.
        for command in [
            cmd(DocCommand::ToggleEdit),
            cmd(DocCommand::SaveEdits),
            cmd(DocCommand::ZoomIn),
            cmd(DocCommand::Review(DocPanel::Outline)),
        ] {
            assert!(doc_menu_row_applies(DocFormat::Odt, &command));
            assert!(doc_menu_row_applies(DocFormat::Docx, &command));
        }
        // DOCX-only rows never appear on ODT tabs, and non-doc commands
        // stay out of the doc context menu entirely.
        for command in [
            cmd(DocCommand::Review(DocPanel::Comments)),
            cmd(DocCommand::Export(DocExport::Media)),
        ] {
            assert!(!doc_menu_row_applies(DocFormat::Odt, &command));
            assert!(doc_menu_row_applies(DocFormat::Docx, &command));
        }
        assert!(!doc_menu_row_applies(
            DocFormat::Odt,
            &Command::Viewer(ViewerCommand::Image(
                crate::viewer_commands::ImageViewCommand::ZoomIn
            ))
        ));
    }

    /// Builds a minimal ODT package with the given `content.xml` body.
    fn build_odt(path: &Path, body: &str, styles: &str) {
        let content = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" xmlns:style="urn:oasis:names:tc:opendocument:xmlns:style:1.0" xmlns:fo="urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:draw="urn:oasis:names:tc:opendocument:xmlns:drawing:1.0" office:version="1.2"><office:automatic-styles>{styles}</office:automatic-styles><office:body><office:text>{body}</office:text></office:body></office:document-content>"#
        );
        let file = fs::File::create(path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let stored = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        zip.start_file("mimetype", stored).unwrap();
        zip.write_all(omni_core::odt::ODT_MIMETYPE.as_bytes())
            .unwrap();
        zip.start_file("content.xml", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(content.as_bytes()).unwrap();
        zip.finish().unwrap();
    }

    const ODT_STYLES: &str = r#"
        <style:style style:name="T1" style:family="text">
            <style:text-properties fo:font-weight="bold"/>
        </style:style>
        <text:list-style style:name="L1">
            <text:list-level-style-number text:level="1" style:num-format="1"/>
        </text:list-style>
    "#;

    #[test]
    fn load_odt_maps_the_shared_model_into_the_reading_view() {
        let dir = std::env::temp_dir().join(format!("omni-doc-odt-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("report.odt");
        build_odt(
            &path,
            r#"<text:h text:outline-level="1">Report</text:h>
               <text:p>plain <text:span text:style-name="T1">bold</text:span> tail</text:p>
               <text:list text:style-name="L1">
                   <text:list-item><text:p>one</text:p></text:list-item>
                   <text:list-item><text:p>two</text:p></text:list-item>
               </text:list>
               <table:table table:name="Grid"><table:table-column/><table:table-column/>
                   <table:table-row>
                       <table:table-cell><text:p>a</text:p></table:table-cell>
                       <table:table-cell><text:p>b</text:p></table:table-cell>
                   </table:table-row>
               </table:table>
               <text:p>after</text:p>"#,
            ODT_STYLES,
        );
        let (doc, stamp) = load_doc(&path).expect("odt loads");
        assert!(stamp.stamp.exists);
        // The reading view flattens to exactly the shared model's text.
        assert_eq!(document_text::plain_text(&doc.model), doc.text);
        assert_eq!(
            doc.text,
            "Report\n\nplain bold tail\n\none\n\ntwo\n\na\tb\n\nafter"
        );
        // Headings, styled runs, ordered numbering and bounded tables map
        // into the viewer's local blocks.
        assert!(
            matches!(&doc.blocks[0], Block::Paragraph(p) if matches!(p.heading, Some(Heading::H(1))))
        );
        assert!(matches!(&doc.blocks[1], Block::Paragraph(p) if p.runs.len() == 3));
        let plain_run = |text: &str| Run {
            align: Default::default(),
            color: Default::default(),
            size: Default::default(),
            source: Default::default(),
            strikethrough: Default::default(),
            text: text.into(),
            bold: false,
            italic: false,
            underline: false,
            link: None,
        };
        match (&doc.blocks[2], &doc.blocks[3]) {
            (Block::Paragraph(one), Block::Paragraph(two)) => {
                assert_eq!(one.runs, &[plain_run("one")]);
                assert_eq!(one.list, Some((ListKind::Ordered, 0, 1)));
                assert_eq!(two.runs, &[plain_run("two")]);
                assert_eq!(two.list, Some((ListKind::Ordered, 0, 2)));
            }
            _ => panic!("expected ordered list paragraphs"),
        }
        match &doc.blocks[4] {
            Block::Table { rows, .. } => {
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0].len(), 2);
                assert_eq!(rows[0][0].colspan, 1);
            }
            _ => panic!("expected a table"),
        }
        // An editable document opens in styled edit mode with no notices.
        assert_eq!(doc.mode, EditMode::Styled);
        assert!(doc.notice().is_empty());
        assert_eq!(doc.paragraphs, 5);
        assert_eq!(doc.tables, 1);
        assert_eq!(doc.images_shown, 0);
        assert!(!doc.truncated);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn load_odt_reports_save_refusals_as_notice_and_copy_only() {
        let dir = std::env::temp_dir().join(format!("omni-doc-odt-ro-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("complex.odt");
        build_odt(
            &path,
            r#"<text:p>kept</text:p><draw:frame><draw:text-box><text:p>framed</text:p></draw:text-box></draw:frame>"#,
            "",
        );
        let (doc, _) = load_doc(&path).expect("odt loads");
        assert_eq!(doc.mode, EditMode::CopyOnly);
        assert!(doc.notice().contains("Saving would drop frames"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn load_odt_surfaces_reader_errors_like_docx() {
        let dir = std::env::temp_dir().join(format!("omni-doc-odt-err-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("broken.odt");
        fs::write(&path, b"plain text, not a package").unwrap();
        let err = load_doc(&path).err().expect("broken odt refuses");
        assert!(!err.is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn load_odt_shows_package_images_and_names_the_ones_it_cannot() {
        let dir = std::env::temp_dir().join(format!("omni-doc-odt-img-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("pictures.odt");
        let frame = |name: &str| {
            format!(
                r#"<draw:frame><draw:image xmlns:xlink="http://www.w3.org/1999/xlink" xlink:href="{name}"/></draw:frame>"#
            )
        };
        build_odt(
            &path,
            &format!(
                "<text:p>{}text</text:p><text:p>{}{}</text:p>",
                frame("Pictures/dot.png"),
                frame("Pictures/dot.png"),
                frame("Pictures/missing.png")
            ),
            "",
        );
        let package = fs::read(&path).unwrap();
        let mut zip = zip::ZipWriter::new_append(std::io::Cursor::new(package)).unwrap();
        zip.start_file("Pictures/dot.png", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(&png_bytes()).unwrap();
        fs::write(&path, zip.finish().unwrap().into_inner()).unwrap();

        let (doc, revision) = load_doc(&path).unwrap();
        assert_eq!(doc.mode, EditMode::Styled, "frames no longer refuse");
        assert_eq!((doc.images.len(), doc.images_shown), (1, 2));
        let shown: Vec<_> = doc
            .blocks
            .iter()
            .filter_map(|block| match block {
                Block::Image { image } => Some(*image),
                _ => None,
            })
            .collect();
        assert_eq!(shown, [0, 0, usize::MAX]);
        assert!(doc.notice().contains("Unavailable images"));

        // Saved with a text edit, the package keeps its picture and frames.
        let mut draft = doc.model.clone();
        document_text::replace_range(&mut draft, 0..4, "words").unwrap();
        let (saved, _) =
            crate::odt_edit::save_odt_atomic(&path, revision, &doc.raw, &draft).unwrap();
        assert_eq!(doc_document_from_odt(saved, &doc.pictures).images_shown, 2);
        let (reopened, _) = load_doc(&path).unwrap();
        assert_eq!((reopened.images.len(), reopened.images_shown), (1, 2));
        assert_eq!(reopened.text, "words\n\n");
        fs::remove_dir_all(dir).unwrap();
    }
}
