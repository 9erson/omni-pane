//! Bounded Rich Text Format reader, pure and GPUI-free. Maps body text,
//! inline formatting, headings, lists, links and simple tables into the
//! shared document-text model. A full rewrite is allowed only for complete
//! documents and verified against the draft before publication.

use crate::document_text::{
    Align, Block, Cell, Document, ListKind, ListMark, MAX_LIST_DEPTH, Paragraph, Run, RunStyle,
    merge_runs,
};
use anyhow::{Result, ensure};
use encoding_rs::Encoding;
use std::collections::HashMap;

pub use crate::document_text::SaveVerdict;

/// An RTF rewrite keeps the shared model only. Refuse when the reader
/// couldn't represent the entire body.
pub fn save_verdict(doc: &RtfDocument) -> SaveVerdict {
    let mut omissions = doc.omissions.clone();
    if doc.truncated {
        omissions.push("unread content".into());
    }
    SaveVerdict::from_omissions(&omissions)
}

mod writer;
pub use writer::write_rtf;
mod save;
pub use save::{is_dirty, save_rtf, save_rtf_guarded};
#[cfg(test)]
mod save_tests;

/// Bytes parsed; callers may stop reading a file here.
pub const MAX_BYTES: usize = 32 * 1024 * 1024;
const MAX_BLOCKS: usize = 20_000;
/// Group nesting tracked before the rest of the file is given up on.
const MAX_DEPTH: usize = 512;
/// Text materialized across the document.
const MAX_TEXT: usize = 16 * 1024 * 1024;

/// An RTF document mapped into the shared model, with a label for every
/// feature left out, in first-seen order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RtfDocument {
    pub model: Document,
    pub omissions: Vec<String>,
    /// A limit stopped the reader before the end of the file.
    pub truncated: bool,
}

/// Where a group's text goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    Body,
    Skip,
    Fonts,
    Colors,
    Styles,
    /// The literal marker a list paragraph carries for older readers.
    ListText,
    ListDefinition,
    ListOverride,
    FieldInstruction,
}

#[derive(Debug, Clone)]
struct State {
    target: Target,
    style: RunStyle,
    hidden: bool,
    /// Fallback characters that follow each `\u` escape.
    fallback: usize,
    font: i32,
    /// Style definition number inside the stylesheet.
    definition: i32,
}

/// Paragraph properties, reset by `\pard`.
#[derive(Debug, Clone, Default)]
struct Properties {
    align: Option<Align>,
    heading: Option<u8>,
    list_depth: Option<u8>,
    list_id: Option<i32>,
    in_table: bool,
}

struct Parser<'a> {
    bytes: &'a [u8],
    at: usize,
    state: State,
    stack: Vec<State>,
    properties: Properties,
    /// Undecoded bytes of the current code page.
    pending: Vec<u8>,
    high_surrogate: Option<u16>,
    skip: usize,
    code_page: &'static Encoding,
    fonts: HashMap<i32, &'static Encoding>,
    colors: Vec<Option<[u8; 3]>>,
    color: [Option<u8>; 3],
    headings: HashMap<i32, u8>,
    definition_name: String,
    list_text: String,
    levels: Vec<ListKind>,
    lists: HashMap<i32, Vec<ListKind>>,
    overrides: HashMap<i32, i32>,
    instruction: String,
    link: Vec<(usize, Option<String>)>,
    runs: Vec<Run>,
    cell: Vec<Paragraph>,
    row: Vec<Cell>,
    rows: Vec<Vec<Cell>>,
    text_len: usize,
    out: RtfDocument,
}

/// Windows code pages `encoding_rs` can decode.
fn code_page(number: i32) -> Option<&'static Encoding> {
    use encoding_rs::*;
    Some(match number {
        874 => WINDOWS_874,
        932 => SHIFT_JIS,
        936 => GBK,
        949 => EUC_KR,
        950 => BIG5,
        1250 => WINDOWS_1250,
        1251 => WINDOWS_1251,
        1252 => WINDOWS_1252,
        1253 => WINDOWS_1253,
        1254 => WINDOWS_1254,
        1255 => WINDOWS_1255,
        1256 => WINDOWS_1256,
        1257 => WINDOWS_1257,
        1258 => WINDOWS_1258,
        10000 => MACINTOSH,
        65001 => UTF_8,
        _ => return None,
    })
}

/// The code page behind a font's `\fcharset`.
fn charset(number: i32) -> Option<&'static Encoding> {
    code_page(match number {
        77 => 10000,
        128 => 932,
        129 => 949,
        134 => 936,
        136 => 950,
        161 => 1253,
        162 => 1254,
        163 => 1258,
        177 => 1255,
        178 => 1256,
        186 => 1257,
        204 => 1251,
        222 => 874,
        238 => 1250,
        _ => return None,
    })
}

/// Reads an RTF file's bytes. Input past [`MAX_BYTES`] is ignored and
/// reported as truncation.
pub fn read_rtf(bytes: &[u8]) -> Result<RtfDocument> {
    ensure!(!bytes.is_empty(), "File is empty");
    ensure!(bytes.starts_with(b"{\\rtf"), "Not an RTF document");
    let mut parser = Parser {
        bytes: &bytes[..bytes.len().min(MAX_BYTES)],
        at: 0,
        state: State {
            target: Target::Body,
            style: RunStyle::default(),
            hidden: false,
            fallback: 1,
            font: 0,
            definition: 0,
        },
        stack: Vec::with_capacity(32),
        properties: Properties::default(),
        pending: Vec::with_capacity(256),
        high_surrogate: None,
        skip: 0,
        code_page: encoding_rs::WINDOWS_1252,
        fonts: HashMap::new(),
        colors: Vec::new(),
        color: [None; 3],
        headings: HashMap::new(),
        definition_name: String::new(),
        list_text: String::new(),
        levels: Vec::new(),
        lists: HashMap::new(),
        overrides: HashMap::new(),
        instruction: String::new(),
        link: Vec::new(),
        runs: Vec::with_capacity(16),
        cell: Vec::new(),
        row: Vec::new(),
        rows: Vec::new(),
        text_len: 0,
        out: RtfDocument {
            model: Document {
                blocks: Vec::with_capacity((bytes.len() / 512).min(MAX_BLOCKS)),
            },
            omissions: Vec::new(),
            truncated: bytes.len() > MAX_BYTES,
        },
    };
    parser.run();
    Ok(parser.out)
}

impl Parser<'_> {
    fn omit(&mut self, label: &str) {
        if !self.out.omissions.iter().any(|known| known == label) {
            self.out.omissions.push(label.to_owned());
        }
    }

    fn run(&mut self) {
        let mut stopped = false;
        while let Some(&byte) = self.bytes.get(self.at) {
            match byte {
                b'{' => {
                    self.at += 1;
                    self.flush();
                    self.skip = 0;
                    if self.stack.len() >= MAX_DEPTH {
                        stopped = true;
                        break;
                    }
                    self.stack.push(self.state.clone());
                }
                b'}' => {
                    self.at += 1;
                    self.flush();
                    self.skip = 0;
                    self.close_group();
                    if self.stack.is_empty() {
                        if !self.bytes[self.at..].iter().all(u8::is_ascii_whitespace) {
                            self.omit("content after the document");
                        }
                        break;
                    }
                }
                b'\\' => {
                    self.at += 1;
                    self.control();
                }
                b'\r' | b'\n' => {
                    self.at += 1;
                }
                _ => {
                    let start = self.at;
                    let mut end = start + 1;
                    while let Some(&b) = self.bytes.get(end) {
                        if matches!(b, b'{' | b'}' | b'\\' | b'\r' | b'\n') {
                            break;
                        }
                        end += 1;
                    }
                    self.at = end;
                    let len = end - start;
                    if self.skip >= len {
                        self.skip -= len;
                    } else {
                        let body_start = start + self.skip;
                        self.skip = 0;
                        self.high_surrogate = None;
                        self.pending.extend_from_slice(&self.bytes[body_start..end]);
                    }
                }
            }
            if self.out.model.blocks.len() >= MAX_BLOCKS || self.text_len > MAX_TEXT {
                stopped = self.at < self.bytes.len();
                break;
            }
        }
        self.flush();
        // A file cut short still shows its last paragraph and table.
        self.out.truncated |= stopped || !self.stack.is_empty();
        if !self.runs.is_empty() {
            self.end_paragraph();
        }
        if !self.cell.is_empty() {
            self.end_cell();
        }
        if !self.row.is_empty() {
            self.end_row();
        }
        self.end_table();
    }

    fn close_group(&mut self) {
        let closed = self.state.target;
        let definition = self.state.definition;
        if let Some(state) = self.stack.pop() {
            self.state = state;
        }
        if closed == Target::ListDefinition && self.state.target != closed {
            self.lists
                .insert(definition, std::mem::take(&mut self.levels));
        }
        if closed == Target::FieldInstruction && self.state.target != Target::FieldInstruction {
            let target = link_target(&self.instruction);
            if target.is_none() {
                self.omit("unsupported fields");
            }
            self.instruction.clear();
            // The result group sits beside the instruction in the field.
            if let Some((_, link)) = self.link.last_mut() {
                *link = target;
            }
        }
        if self
            .link
            .last()
            .is_some_and(|(depth, _)| *depth > self.stack.len())
        {
            self.link.pop();
        }
    }

    // -- Text ----------------------------------------------------------------

    fn encoding(&self) -> &'static Encoding {
        self.fonts
            .get(&self.state.font)
            .copied()
            .unwrap_or(self.code_page)
    }

    fn byte(&mut self, byte: u8) {
        if self.skip > 0 {
            self.skip -= 1;
        } else {
            self.high_surrogate = None;
            self.pending.push(byte);
        }
    }

    /// Decodes and emits the buffered bytes under the font they were in.
    fn flush(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        let pending = std::mem::take(&mut self.pending);
        if pending.is_ascii() {
            if let Ok(text) = std::str::from_utf8(&pending) {
                self.text(text);
            }
        } else {
            let (text, errors) = self.encoding().decode_without_bom_handling(&pending);
            if errors && self.state.target == Target::Body {
                self.omit("undecodable text");
            }
            self.text(text.as_ref());
        }
        self.pending = pending;
        self.pending.clear();
    }

    fn text(&mut self, text: &str) {
        match self.state.target {
            Target::Skip | Target::ListDefinition | Target::ListOverride => {}
            Target::Fonts => {}
            Target::Colors => {
                for _ in text.matches(';') {
                    let color = match std::mem::take(&mut self.color) {
                        [Some(r), Some(g), Some(b)] => Some([r, g, b]),
                        _ => None,
                    };
                    self.colors.push(color);
                }
            }
            Target::Styles => {
                self.definition_name.push_str(text);
                if self.definition_name.ends_with(';') {
                    let name = std::mem::take(&mut self.definition_name);
                    let name = name.trim_end_matches(';').trim().to_ascii_lowercase();
                    let level = match name.strip_prefix("heading ") {
                        Some(level) => level.parse().ok().filter(|level| (1..=6).contains(level)),
                        None => (name == "title").then_some(0),
                    };
                    if let Some(level) = level {
                        self.headings.insert(self.state.definition, level);
                    }
                }
            }
            Target::ListText => self.list_text.push_str(text),
            Target::FieldInstruction => self.instruction.push_str(text),
            Target::Body if self.state.hidden => {
                if !text.trim().is_empty() {
                    self.omit("hidden text");
                }
            }
            Target::Body => {
                self.text_len += text.len();
                // Control characters have no place in the shared model.
                let has_control = if text.is_ascii() {
                    text.bytes()
                        .any(|b| (b < 0x20 && !matches!(b, b'\t' | b'\n')) || b == 0x7f)
                } else {
                    text.chars()
                        .any(|ch| !matches!(ch, '\t' | '\n') && ch.is_control())
                };
                let filtered;
                let clean = if has_control {
                    filtered = text
                        .chars()
                        .filter(|ch| matches!(ch, '\t' | '\n') || !ch.is_control())
                        .collect::<String>();
                    filtered.as_str()
                } else {
                    text
                };
                if clean.is_empty() {
                    return;
                }
                let link = if self.link.is_empty() {
                    None
                } else {
                    self.link.iter().rev().find_map(|(_, link)| link.as_deref())
                };
                if let Some(Run::Span {
                    text: prev_text,
                    style: prev_style,
                }) = self.runs.last_mut()
                    && prev_style.bold == self.state.style.bold
                    && prev_style.italic == self.state.style.italic
                    && prev_style.underline == self.state.style.underline
                    && prev_style.strikethrough == self.state.style.strikethrough
                    && prev_style.size == self.state.style.size
                    && prev_style.color == self.state.style.color
                    && prev_style.align == self.state.style.align
                    && prev_style.source == self.state.style.source
                    && prev_style.link.as_deref() == link
                {
                    prev_text.push_str(clean);
                } else {
                    let mut style = self.state.style.clone();
                    style.link = link.map(str::to_owned);
                    self.runs.push(Run::Span {
                        text: clean.to_owned(),
                        style,
                    });
                }
            }
        }
    }

    fn unicode(&mut self, value: i32) {
        self.flush();
        // Values are signed 16-bit; some writers emit them unsigned.
        let unit = value as u16;
        match (self.high_surrogate.take(), unit) {
            (_, 0xd800..=0xdbff) => self.high_surrogate = Some(unit),
            (high, unit) => {
                let units: Vec<u16> = high.into_iter().chain([unit]).collect();
                self.text(&String::from_utf16_lossy(&units));
            }
        }
        let high = self.high_surrogate;
        self.skip = self.state.fallback;
        self.high_surrogate = high;
    }

    // -- Controls ------------------------------------------------------------

    fn control(&mut self) {
        let Some(&first) = self.bytes.get(self.at) else {
            return;
        };
        if !first.is_ascii_alphabetic() {
            self.at += 1;
            self.symbol(first);
            return;
        }
        let start = self.at;
        while self.bytes.get(self.at).is_some_and(u8::is_ascii_alphabetic) {
            self.at += 1;
        }
        let word = std::str::from_utf8(&self.bytes[start..self.at]).unwrap_or_default();
        let number = self.at;
        if self.bytes.get(self.at) == Some(&b'-') {
            self.at += 1;
        }
        while self.bytes.get(self.at).is_some_and(u8::is_ascii_digit) {
            self.at += 1;
        }
        let digits = std::str::from_utf8(&self.bytes[number..self.at]).unwrap_or_default();
        let value = if digits.is_empty() {
            None
        } else {
            Some(
                digits
                    .parse::<i64>()
                    .unwrap_or(0)
                    .clamp(i32::MIN.into(), i32::MAX.into()) as i32,
            )
        };
        if self.bytes.get(self.at) == Some(&b' ') {
            self.at += 1;
        }
        if word == "bin" {
            self.at = self
                .at
                .saturating_add(value.unwrap_or(0).max(0) as usize)
                .min(self.bytes.len());
            return;
        }
        if self.skip > 0 && word != "u" {
            self.skip -= 1;
            return;
        }
        self.word(word, value);
    }

    fn symbol(&mut self, symbol: u8) {
        if symbol == b'\'' {
            let hex = self
                .bytes
                .get(self.at..self.at + 2)
                .and_then(|hex| std::str::from_utf8(hex).ok())
                .and_then(|hex| u8::from_str_radix(hex, 16).ok());
            if let Some(byte) = hex {
                self.at += 2;
                self.byte(byte);
            }
            return;
        }
        if self.skip > 0 {
            self.skip -= 1;
            return;
        }
        match symbol {
            b'\\' | b'{' | b'}' => self.byte(symbol),
            b'~' => self.literal("\u{a0}"),
            b'_' => self.literal("\u{2011}"),
            b'\r' | b'\n' => self.word("par", None),
            // An ignorable destination; known ones reclaim their group.
            b'*' => {
                self.flush();
                let known: &[&[u8]] = &[
                    b"\\fldinst",
                    b"\\pntext",
                    b"\\pict",
                    b"\\shppict",
                    b"\\shp",
                    b"\\nonshppict",
                    b"\\object",
                    b"\\annotation",
                ];
                let rest = &self.bytes[self.at..];
                let rest = &rest[rest.iter().take_while(|b| b.is_ascii_whitespace()).count()..];
                if !known.iter().any(|word| {
                    rest.starts_with(word)
                        && !rest.get(word.len()).is_some_and(u8::is_ascii_alphabetic)
                }) {
                    self.state.target = Target::Skip;
                }
            }
            _ => {}
        }
    }

    fn literal(&mut self, text: &str) {
        self.flush();
        self.high_surrogate = None;
        self.text(text);
    }

    fn word(&mut self, word: &str, value: Option<i32>) {
        if word == "u" {
            self.unicode(value.unwrap_or(0));
            return;
        }
        self.flush();
        let on = value != Some(0);
        let number = value.unwrap_or(0);
        // Destinations and document-wide settings.
        match word {
            "fonttbl" => self.state.target = Target::Fonts,
            "colortbl" => self.state.target = Target::Colors,
            "stylesheet" => self.state.target = Target::Styles,
            "listtext" | "pntext" => {
                self.list_text.clear();
                self.state.target = Target::ListText;
            }
            "list" => self.state.target = Target::ListDefinition,
            "listoverride" => self.state.target = Target::ListOverride,
            "listid" => self.state.definition = number,
            "levelnfc"
                if self.state.target == Target::ListDefinition
                    && self.levels.len() <= MAX_LIST_DEPTH as usize =>
            {
                self.levels.push(if number == 23 {
                    ListKind::Bullet
                } else {
                    ListKind::Ordered
                });
            }
            "ls" if self.state.target == Target::ListOverride => {
                self.overrides.insert(number, self.state.definition);
            }
            "bullet" if self.state.target == Target::ListText => self.list_text.push('•'),
            "field" => self.link.push((self.stack.len(), None)),
            "fldinst" => self.state.target = Target::FieldInstruction,
            "pict" | "shp" | "shppict" | "nonshppict" => self.leave_out("images"),
            "object" => self.leave_out("embedded objects"),
            "footnote" => self.leave_out("footnotes"),
            "annotation" => self.leave_out("comments"),
            "header" | "headerl" | "headerr" | "headerf" => self.leave_out("headers"),
            "footer" | "footerl" | "footerr" | "footerf" => self.leave_out("footers"),
            "info" | "listtable" | "listoverridetable" | "revtbl" | "rsidtbl" | "themedata"
            | "datastore" | "generator" | "atnid" | "atnauthor" | "xe" | "tc" | "bkmkstart"
            | "bkmkend" | "pn" => self.state.target = Target::Skip,
            "ansicpg" => match code_page(number) {
                Some(page) => self.code_page = page,
                None => self.omit("characters in an unsupported code page"),
            },
            "mac" => self.code_page = encoding_rs::MACINTOSH,
            "pc" | "pca" => self.omit("characters in an unsupported code page"),
            "uc" => self.state.fallback = number.clamp(0, 32) as usize,
            "f" => self.state.font = number,
            "fcharset" if self.state.target == Target::Fonts => {
                if let Some(page) = charset(number) {
                    self.fonts.insert(self.state.font, page);
                }
            }
            "red" => self.color[0] = Some(number.clamp(0, 255) as u8),
            "green" => self.color[1] = Some(number.clamp(0, 255) as u8),
            "blue" => self.color[2] = Some(number.clamp(0, 255) as u8),
            "s" if self.state.target == Target::Styles => self.state.definition = number,
            _ => {}
        }
        if self.state.target != Target::Body {
            return;
        }
        let style = &mut self.state.style;
        match word {
            "b" => style.bold = on,
            "i" => style.italic = on,
            "strike" | "striked" => style.strikethrough = on,
            "ulnone" => style.underline = false,
            "ul" | "uld" | "uldb" | "ulw" | "uldash" | "uldashd" | "uldashdd" | "ulth"
            | "ulwave" => style.underline = on,
            "fs" => {
                style.size = u32::try_from(number)
                    .ok()
                    .filter(|n| *n > 0)
                    .and_then(|n| n.checked_mul(50));
                if style.size.is_none() {
                    self.omit("invalid font sizes");
                }
            }
            "cf" => {
                style.color = usize::try_from(number)
                    .ok()
                    .and_then(|index| self.colors.get(index).copied())
                    .flatten();
            }
            "v" => self.state.hidden = on,
            "revised" if on => self.omit("tracked changes"),
            "super" | "sub" if on => self.omit("superscript or subscript"),
            "highlight" if on => self.omit("highlighting"),
            "deleted" if on => self.leave_out("deleted text"),
            "plain" => {
                self.state.style = RunStyle::default();
                self.state.hidden = false;
            }
            "pard" => self.properties = Properties::default(),
            "ql" => self.properties.align = Some(Align::Left),
            "qc" => self.properties.align = Some(Align::Center),
            "qr" => self.properties.align = Some(Align::Right),
            "qj" => self.properties.align = Some(Align::Justify),
            "s" => self.properties.heading = self.headings.get(&number).copied(),
            "outlinelevel" if (0..6).contains(&number) => {
                self.properties.heading.get_or_insert(number as u8 + 1);
            }
            "ls" => {
                self.properties.list_id = Some(number);
                self.properties.list_depth.get_or_insert(0);
            }
            "ilvl" => {
                self.properties.list_depth = Some(number.clamp(0, MAX_LIST_DEPTH.into()) as u8);
            }
            "intbl" => self.properties.in_table = true,
            "itap" if number > 1 => self.omit("nested tables"),
            "par" | "sect" | "page" => self.end_paragraph(),
            "cell" | "nestcell" => self.end_cell(),
            "row" | "nestrow" => self.end_row(),
            "line" => self.literal("\n"),
            "tab" => self.literal("\t"),
            "emdash" => self.literal("—"),
            "endash" => self.literal("–"),
            "bullet" => self.literal("•"),
            "lquote" => self.literal("‘"),
            "rquote" => self.literal("’"),
            "ldblquote" => self.literal("“"),
            "rdblquote" => self.literal("”"),
            "emspace" => self.literal("\u{2003}"),
            "enspace" => self.literal("\u{2002}"),
            _ => {}
        }
    }

    fn leave_out(&mut self, label: &str) {
        if self.state.target == Target::Body {
            self.omit(label);
        }
        self.state.target = Target::Skip;
    }

    // -- Structure -----------------------------------------------------------

    fn push_block(&mut self, block: Block) {
        if self.out.model.blocks.len() < MAX_BLOCKS {
            self.out.model.blocks.push(block);
        } else {
            self.out.truncated = true;
        }
    }

    fn take_paragraph(&mut self) -> Paragraph {
        let mut runs = std::mem::take(&mut self.runs);
        for run in &mut runs {
            let Run::Span { style, .. } = run;
            style.align = self.properties.align;
        }
        merge_runs(&mut runs);
        let marker = std::mem::take(&mut self.list_text);
        let list = (self.properties.list_depth.is_some() || !marker.trim().is_empty()).then(|| {
            // "3." and "b)" number a list; a lone symbol is a bullet.
            let marker = marker.trim();
            let ordered = marker.ends_with(['.', ')']) && marker.len() > 1;
            let depth = self.properties.list_depth.unwrap_or(0);
            let defined = self
                .properties
                .list_id
                .and_then(|id| self.overrides.get(&id))
                .and_then(|id| self.lists.get(id))
                .and_then(|levels| levels.get(depth as usize));
            let kind = defined.copied().unwrap_or(if ordered {
                ListKind::Ordered
            } else {
                ListKind::Bullet
            });
            ListMark { kind, depth }
        });
        Paragraph {
            runs,
            list,
            ..Default::default()
        }
    }

    fn end_paragraph(&mut self) {
        let paragraph = self.take_paragraph();
        if paragraph.list.is_some()
            && (self.properties.in_table || self.properties.heading.is_some())
        {
            self.omit("list formatting in headings or tables");
        }
        if self.properties.in_table {
            self.cell.push(Paragraph {
                list: None,
                ..paragraph
            });
            return;
        }
        self.end_table();
        let block = match self.properties.heading {
            Some(level) => Block::Heading {
                level,
                runs: paragraph.runs,
                source: Default::default(),
            },
            None => Block::Paragraph(paragraph),
        };
        self.push_block(block);
    }

    fn end_cell(&mut self) {
        let last = self.take_paragraph();
        if last.list.is_some() {
            self.omit("list formatting in tables");
        }
        if !last.runs.is_empty() || self.cell.is_empty() {
            self.cell.push(Paragraph { list: None, ..last });
        }
        self.row.push(Cell {
            paragraphs: std::mem::take(&mut self.cell),
        });
    }

    fn end_row(&mut self) {
        let row = std::mem::take(&mut self.row);
        if row.is_empty() {
            return;
        }
        if self.rows.len() >= MAX_BLOCKS {
            self.out.truncated = true;
            return;
        }
        self.rows.push(row);
    }

    fn end_table(&mut self) {
        let rows = std::mem::take(&mut self.rows);
        if !rows.is_empty() {
            self.push_block(Block::Table {
                rows,
                source: Default::default(),
            });
        }
    }
}

/// The web address of a `HYPERLINK "…"` field.
fn link_target(instruction: &str) -> Option<String> {
    let rest = instruction.trim().strip_prefix("HYPERLINK")?.trim();
    let target = match rest.strip_prefix('"') {
        Some(quoted) => quoted.split('"').next()?,
        None => rest.split_whitespace().next()?,
    };
    (target.starts_with("http://") || target.starts_with("https://")).then(|| target.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document_text::plain_text;

    fn read(body: &str) -> RtfDocument {
        read_rtf(format!("{{\\rtf1\\ansi {body}}}").as_bytes()).unwrap()
    }

    fn text(body: &str) -> String {
        plain_text(&read(body).model)
    }

    #[test]
    fn control_words_map_formatting_and_structure() {
        let doc = read(
            r"{\fonttbl{\f0 Arial;}}{\colortbl;\red192\green0\blue0;}{\stylesheet{\s0 Normal;}{\s1\b heading 1;}}\pard\s1 Title\par\pard\qc plain {\b bold \i both}\ul\strike\fs48\cf1  marked\plain\par{\listtext 1.\tab}\pard\ls1\ilvl1 item\par{\listtext \bullet\tab}\ls1 dot\par",
        );
        assert_eq!(doc.omissions, Vec::<String>::new());
        assert!(!doc.truncated);
        let blocks = &doc.model.blocks;
        assert!(matches!(&blocks[0], Block::Heading { level: 1, .. }));
        let runs = blocks[1].runs().unwrap();
        let texts: Vec<_> = runs.iter().map(Run::as_text).collect();
        assert_eq!(texts, ["plain ", "bold ", "both", " marked"]);
        assert!(runs[1].style().bold && !runs[1].style().italic);
        assert!(runs[2].style().bold && runs[2].style().italic);
        let marked = runs[3].style();
        assert!(marked.underline && marked.strikethrough && !marked.bold);
        assert_eq!(marked.size, Some(2400));
        assert_eq!(marked.color, Some([192, 0, 0]));
        assert_eq!(marked.align, Some(Align::Center));
        let list = |index: usize| match &blocks[index] {
            Block::Paragraph(paragraph) => paragraph.list.map(|mark| (mark.kind, mark.depth)),
            _ => None,
        };
        assert_eq!(list(2), Some((ListKind::Ordered, 1)));
        assert_eq!(list(3).unwrap().0, ListKind::Bullet);
    }

    #[test]
    fn escapes_and_code_pages_decode() {
        assert_eq!(
            text(r"\{a\\b\}\~x\_y\emdash\line z\tab t"),
            "{a\\b}\u{a0}x\u{2011}y—\nz\tt"
        );
        // Windows-1252 by default, a document code page, a font's charset.
        assert_eq!(text(r"caf\'e9"), "café");
        assert_eq!(text(r"\ansicpg1251 \'cf\'f0\'e8"), "При");
        assert_eq!(
            text(r"{\fonttbl{\f0 A;}{\f1\fcharset128 B;}}a\f1 \'93\'fa\f0 \'e9"),
            "a日é"
        );
        // Unicode with fallbacks of every size, and a surrogate pair.
        assert_eq!(text(r"\u233?\u26085 ?!"), "é日!");
        assert_eq!(text(r"\uc0\u26085 x\uc2\u233 \'c3\'a9y"), "日xéy");
        assert_eq!(text(r"\u-10179?\u-8704?"), "😀");
        assert_eq!(text(r"{\uc0 {\u233}}\u233?z"), "ééz");
    }

    #[test]
    fn links_tables_and_skipped_destinations() {
        let doc = read(
            r#"{\info{\title Secret}}{\*\generator X;}{\field{\*\fldinst{HYPERLINK "https://example.net/a"}}{\fldrslt site}} after\par\trowd\intbl a\cell b\par c\cell\row\pard end{\pict\wmetafile8 0102}{\v hidden}\par"#,
        );
        assert_eq!(plain_text(&doc.model), "site after\n\na\tb\nc\n\nend");
        let runs = doc.model.blocks[0].runs().unwrap();
        assert_eq!(
            runs[0].style().link.as_deref(),
            Some("https://example.net/a")
        );
        assert_eq!(runs[1].style().link, None);
        assert!(matches!(&doc.model.blocks[1], Block::Table { rows, .. } if rows[0].len() == 2));
        assert_eq!(doc.omissions, ["images", "hidden text"]);
    }

    #[test]
    fn hostile_input_is_bounded_and_says_so() {
        assert!(read_rtf(b"").is_err());
        assert!(read_rtf(b"plain text").is_err());
        let deep = format!("{{\\rtf1 before\\par{}", "{".repeat(100_000));
        let doc = read_rtf(deep.as_bytes()).unwrap();
        assert!(doc.truncated);
        assert_eq!(plain_text(&doc.model), "before");
        let doc = read(&"x\\par ".repeat(MAX_BLOCKS + 5));
        assert!(doc.truncated);
        assert_eq!(doc.model.blocks.len(), MAX_BLOCKS);
        assert!(!read(&"x\\par ".repeat(10)).truncated);
        // Cut mid-file, a lying \bin length, and stray closers all end calmly.
        let cut = read_rtf(b"{\\rtf1 kept {\\b tail").unwrap();
        assert!(cut.truncated);
        assert_eq!(plain_text(&cut.model), "kept tail");
        assert_eq!(text(r"a\bin99999999999 gone"), "a");
        assert_eq!(text(r"\'zz\u\-ok"), "zzok");
        let mut large = b"{\\rtf1 ".to_vec();
        large.resize(MAX_BYTES + 10, b'x');
        assert!(read_rtf(&large).unwrap().truncated);
    }
}
