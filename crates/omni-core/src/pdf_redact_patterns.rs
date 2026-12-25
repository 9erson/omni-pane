//! Pattern search for permanent redaction (#594): find personal data and
//! custom text in a page's text layout, and check afterwards that none of it
//! survives in the written file. Everything here fails closed: a search that
//! cannot be complete and a file that cannot be fully read are errors.
//!
//! Matched text is sensitive. No type here is serializable and nothing logs.

use crate::pdf_redact::RedactionMark;
use crate::pdf_selection::{CharBox, PageTextLayout, Selection, selection_rects};
use lopdf::{Document, Object, ObjectId, content::Content};
use regex::{Regex, RegexBuilder};
use std::collections::HashSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Builtin {
    Email,
    Phone,
    Ssn,
    CreditCard,
    Ipv4,
}

impl Builtin {
    pub const ALL: [Self; 5] = [
        Self::Email,
        Self::Phone,
        Self::Ssn,
        Self::CreditCard,
        Self::Ipv4,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Email => "Email addresses",
            Self::Phone => "Phone numbers",
            Self::Ssn => "US Social Security numbers",
            Self::CreditCard => "Credit card numbers",
            Self::Ipv4 => "IPv4 addresses",
        }
    }

    fn pattern(self) -> &'static str {
        match self {
            Self::Email => r"[\p{L}\p{N}._%+-]+@[\p{L}\p{N}.-]+\.\p{L}{2,}",
            Self::Phone => {
                r"(?:\+\d{1,3}[ .-]?)?(?:\(\d{3}\)[ .-]?|\d{3}[ .-])\d{3}[ .-]\d{4}|\+\d{1,3}(?:[ .-]?\d{2,4}){2,5}|\b\d{10}\b"
            }
            Self::Ssn => r"\d{3}[- ]\d{2}[- ]\d{4}",
            // A whole run of digit groups; `cards` picks the numbers in it.
            Self::CreditCard => r"\d+(?:[ -]\d+)*",
            Self::Ipv4 => r"(?:(?:25[0-5]|2[0-4]\d|1?\d?\d)\.){3}(?:25[0-5]|2[0-4]\d|1?\d?\d)",
        }
    }
}

/// The Luhn checksum over the digits of `text`, ignoring separators.
pub fn luhn(text: &str) -> bool {
    let digits: Vec<u32> = text.chars().filter_map(|c| c.to_digit(10)).collect();
    let sum: u32 = digits
        .iter()
        .rev()
        .enumerate()
        .map(|(i, &d)| match (i % 2, d * 2) {
            (0, _) => d,
            (_, twice) if twice > 9 => twice - 9,
            (_, twice) => twice,
        })
        .sum();
    (13..=19).contains(&digits.len()) && sum.is_multiple_of(10)
}

const MAX_PATTERN: usize = 256;
pub const MAX_HITS: usize = 2000;

/// What one search looks for.
pub struct Matcher {
    patterns: Vec<(Option<Builtin>, Regex)>,
}

impl Matcher {
    /// `custom` is literal text, or a regular expression when `is_regex`.
    /// Both match without regard to case.
    pub fn new(builtins: &[Builtin], custom: &str, is_regex: bool) -> Result<Self, String> {
        let build = |pattern: &str| {
            RegexBuilder::new(pattern)
                .case_insensitive(true)
                .size_limit(1 << 20)
                .dfa_size_limit(1 << 20)
                .build()
                .map_err(|_| "That regular expression is invalid or too large".to_owned())
        };
        let mut patterns = Vec::new();
        for &builtin in builtins {
            patterns.push((Some(builtin), build(builtin.pattern())?));
        }
        if !custom.is_empty() {
            if custom.len() > MAX_PATTERN {
                return Err("The search text is too long".into());
            }
            let pattern = if is_regex {
                custom.to_owned()
            } else {
                // Any run of spaces also matches a line break.
                custom
                    .split_whitespace()
                    .map(regex::escape)
                    .collect::<Vec<_>>()
                    .join(r"\s+")
            };
            if pattern.is_empty() {
                return Err("Enter text to search for".into());
            }
            patterns.push((None, build(&pattern)?));
        }
        if patterns.is_empty() {
            return Err("Choose a pattern or enter text to search for".into());
        }
        Ok(Self { patterns })
    }

    /// Every match on one page, in reading order, without overlaps.
    pub fn find(&self, layout: &PageTextLayout) -> Result<Vec<Hit>, String> {
        let text = &layout.text;
        let mut ranges = Vec::new();
        for (builtin, regex) in &self.patterns {
            if *builtin == Some(Builtin::CreditCard) {
                cards(regex, text, &mut ranges)?;
                continue;
            }
            for found in regex.find_iter(text) {
                if !found.is_empty() && accepts(*builtin, text, found.start(), found.end()) {
                    ranges.push((found.start(), found.end()));
                }
                if ranges.len() > MAX_HITS {
                    return Err(TOO_MANY.into());
                }
            }
        }
        ranges.sort_unstable();
        // Overlapping matches merge, so nothing matched is left uncovered.
        let mut merged: Vec<(usize, usize)> = Vec::new();
        for (start, end) in ranges {
            match merged.last_mut() {
                Some(last) if start < last.1 => last.1 = last.1.max(end),
                _ => merged.push((start, end)),
            }
        }
        // Generated line breaks have no box of their own.
        let visible = PageTextLayout {
            text: text.clone(),
            chars: layout
                .chars
                .iter()
                .filter(|c| !is_break(text, c))
                .copied()
                .collect(),
        };
        merged
            .into_iter()
            .map(|(start, end)| {
                let marks = selection_rects(&visible, Selection { start, end })
                    .into_iter()
                    .map(|line| {
                        let r = line.rect;
                        RedactionMark::from_text_line((
                            r.x.into(),
                            r.y.into(),
                            r.w.into(),
                            r.h.into(),
                        ))
                    })
                    .collect::<Option<Vec<_>>>()
                    .filter(|marks| !marks.is_empty())
                    .ok_or("A match has no position on the page and cannot be redacted")?;
                Ok(Hit {
                    text: text[start..end].to_owned(),
                    context: context(text, start, end),
                    marks,
                })
            })
            .collect()
    }
}

const TOO_MANY: &str = "Too many matches · narrow the search";

fn is_break(text: &str, c: &CharBox) -> bool {
    text[c.index..]
        .chars()
        .next()
        .is_some_and(|ch| ch == '\r' || ch == '\n')
}

/// Card numbers: every span of 13 to 19 digits on group boundaries that
/// passes Luhn. One greedy match would swallow a following expiry or CVV,
/// fail the checksum and lose the card.
fn cards(runs: &Regex, text: &str, ranges: &mut Vec<(usize, usize)>) -> Result<(), String> {
    for run in runs.find_iter(text) {
        let mut groups: Vec<(usize, usize)> = Vec::new();
        for (i, b) in run.as_str().bytes().enumerate() {
            let at = run.start() + i;
            if b.is_ascii_digit() {
                match groups.last_mut() {
                    Some(last) if last.1 == at => last.1 += 1,
                    _ => groups.push((at, at + 1)),
                }
            }
        }
        for (first, &(start, _)) in groups.iter().enumerate() {
            let mut digits = 0;
            for &(from, end) in &groups[first..] {
                digits += end - from;
                if digits > 19 {
                    break;
                }
                if digits >= 13 && luhn(&text[start..end]) {
                    ranges.push((start, end));
                }
            }
            if ranges.len() > MAX_HITS {
                return Err(TOO_MANY.into());
            }
        }
    }
    Ok(())
}

/// The checks a regular expression cannot express.
fn accepts(builtin: Option<Builtin>, text: &str, start: usize, end: usize) -> bool {
    let Some(builtin) = builtin else {
        return true;
    };
    if builtin == Builtin::Email {
        return true;
    }
    let mut before = text[..start].chars().rev();
    let mut after = text[end..].chars();
    let (prev, next) = (before.next(), after.next());
    let digit = |c: Option<char>| c.is_some_and(|c| c.is_ascii_digit());
    if digit(prev) && text[start..].starts_with(|c: char| c.is_ascii_digit()) || digit(next) {
        return false;
    }
    match builtin {
        // Not part of a longer dotted number.
        Builtin::Ipv4 => {
            !(prev == Some('.') && digit(before.next()))
                && !(next == Some('.') && digit(after.next()))
        }
        _ => true,
    }
}

fn context(text: &str, start: usize, end: usize) -> String {
    let from = text[..start]
        .char_indices()
        .rev()
        .nth(23)
        .map_or(0, |(i, _)| i);
    let to = text[end..]
        .char_indices()
        .nth(24)
        .map_or(text.len(), |(i, _)| end + i);
    text[from..to]
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// One match: the words, a snippet around them and the regions covering them.
pub struct Hit {
    pub text: String,
    pub context: String,
    pub marks: Vec<RedactionMark>,
}

/// A string that survived, and where.
#[derive(PartialEq, Eq)]
pub struct Leak {
    pub term: String,
    pub place: &'static str,
    /// Occurrences in page text or page content; elsewhere not counted.
    pub count: usize,
}

const TEXT_LAYER: &str = "the text layer";
const PAGE_CONTENT: &str = "page content";

impl Leak {
    /// Whether this is only what the user chose to leave: in the visible
    /// text, and no more often than they left it. `kept` has one entry per
    /// occurrence left in place.
    pub fn left_in_place(&self, kept: &[String]) -> bool {
        let term = normalize(&self.term);
        matches!(self.place, TEXT_LAYER | PAGE_CONTENT)
            && self.count <= kept.iter().filter(|k| normalize(k) == term).count()
    }
}

/// Case, spacing and soft hyphens do not hide a survivor.
fn normalize(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '\0' | '\u{ad}' | '\u{200b}'))
        .flat_map(char::to_lowercase)
        .collect()
}

struct Terms<'a> {
    /// `(as typed, normalized, raw byte forms)`.
    list: Vec<(&'a str, String, [Vec<u8>; 2])>,
    leaks: Vec<Leak>,
}

impl Terms<'_> {
    fn record(&mut self, index: usize, place: &'static str, count: usize) {
        let term = self.list[index].0;
        match self
            .leaks
            .iter_mut()
            .find(|leak| leak.term == term && leak.place == place)
        {
            Some(leak) => leak.count += count,
            None => self.leaks.push(Leak {
                term: term.to_owned(),
                place,
                count,
            }),
        }
    }

    fn occurrences(&self, index: usize, text: &str) -> usize {
        normalize(text).matches(&self.list[index].1).count()
    }

    fn byte_occurrences(&self, index: usize, data: &[u8]) -> usize {
        // Short terms would turn up in binary data by chance.
        self.list[index]
            .2
            .iter()
            .filter(|needle| needle.len() >= 4)
            .map(|needle| {
                data.windows(needle.len())
                    .filter(|w| w.eq_ignore_ascii_case(needle))
                    .count()
            })
            .sum()
    }

    /// Occurrences in a PDF string, whichever encoding shows more.
    fn string_occurrences(&self, index: usize, bytes: &[u8]) -> usize {
        if let Some(units) = bytes.strip_prefix(&[0xfe, 0xff]) {
            let units: Vec<u16> = units
                .chunks_exact(2)
                .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
                .collect();
            self.occurrences(index, &String::from_utf16_lossy(&units))
        } else {
            let latin1: String = bytes.iter().map(|&b| char::from(b)).collect();
            self.occurrences(index, &String::from_utf8_lossy(bytes))
                .max(self.occurrences(index, &latin1))
        }
    }

    fn text(&mut self, text: &str, place: &'static str) {
        for i in 0..self.list.len() {
            let count = self.occurrences(i, text);
            if count > 0 {
                self.record(i, place, count);
            }
        }
    }

    fn bytes(&mut self, data: &[u8], place: &'static str) {
        for i in 0..self.list.len() {
            let count = self.byte_occurrences(i, data);
            if count > 0 {
                self.record(i, place, count);
            }
        }
    }

    fn string(&mut self, bytes: &[u8], place: &'static str) {
        for i in 0..self.list.len() {
            let count = self.string_occurrences(i, bytes);
            if count > 0 {
                self.record(i, place, count);
            }
        }
    }

    /// One page or form stream: its strings joined, and its raw bytes.
    fn content(&mut self, data: &[u8], shown: &[u8]) {
        for i in 0..self.list.len() {
            let count = self
                .string_occurrences(i, shown)
                .max(self.byte_occurrences(i, data));
            if count > 0 {
                self.record(i, PAGE_CONTENT, count);
            }
        }
    }

    fn object(&mut self, object: &Object, depth: u8) -> Result<(), String> {
        if depth > 32 {
            return Err(UNREADABLE.into());
        }
        match object {
            Object::String(bytes, _) => self.string(bytes, "document data"),
            Object::Name(name) => self.string(name, "document data"),
            Object::Array(items) => {
                for item in items {
                    self.object(item, depth + 1)?;
                }
            }
            Object::Dictionary(dict) => {
                for (_, value) in dict.iter() {
                    self.object(value, depth + 1)?;
                }
            }
            Object::Stream(stream) => {
                for (_, value) in stream.dict.iter() {
                    self.object(value, depth + 1)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

const UNREADABLE: &str = "Part of the PDF can't be read, so the redaction can't be verified";

fn references(doc: &Document, keys: &[&[u8]]) -> HashSet<ObjectId> {
    doc.objects
        .values()
        .filter_map(|object| object.as_dict().ok())
        .flat_map(|dict| keys.iter().filter_map(|key| dict.get(key).ok()))
        .flat_map(|value| match value {
            Object::Array(items) => items.clone(),
            other => vec![other.clone()],
        })
        .filter_map(|value| value.as_reference().ok())
        .collect()
}

/// Audit written bytes for `terms`: the text layer the viewer extracted
/// (`page_texts`), every string object, every decompressed stream, the text
/// operators of page content and the raw file. An empty result is a pass.
pub fn verify_redacted_bytes(
    bytes: &[u8],
    page_texts: &[String],
    terms: &[String],
) -> Result<Vec<Leak>, String> {
    let mut found = Terms {
        list: terms
            .iter()
            .map(|term| {
                let utf16 = term.encode_utf16().flat_map(u16::to_be_bytes).collect();
                (
                    term.as_str(),
                    normalize(term),
                    [term.as_bytes().to_vec(), utf16],
                )
            })
            .filter(|(_, normalized, _)| !normalized.is_empty())
            .collect(),
        leaks: Vec::new(),
    };
    let doc = Document::load_mem(bytes).map_err(|_| UNREADABLE.to_owned())?;
    if doc.is_encrypted() || doc.was_encrypted() {
        return Err(UNREADABLE.into());
    }
    for text in page_texts {
        found.text(text, TEXT_LAYER);
    }
    // Font programs and character maps hold no document text.
    let fonts = references(
        &doc,
        &[b"FontFile", b"FontFile2", b"FontFile3", b"ToUnicode"],
    );
    let pages = doc.get_pages();
    let content: HashSet<ObjectId> = pages
        .values()
        .flat_map(|&page| doc.get_page_contents(page))
        .collect();
    // Uncompressed page content sits in the raw file too; it is counted
    // once, as page content.
    let mut raw = bytes.to_vec();
    for (id, object) in &doc.objects {
        found.object(object, 0)?;
        let Object::Stream(stream) = object else {
            continue;
        };
        let subtype = stream.dict.get(b"Subtype").and_then(Object::as_name).ok();
        if subtype == Some(b"Image") || fonts.contains(id) {
            continue;
        }
        let data = if stream.dict.has(b"Filter") {
            stream
                .decompressed_content()
                .map_err(|_| UNREADABLE.to_owned())?
        } else {
            stream.content.clone()
        };
        if content.contains(id) || subtype == Some(b"Form") {
            let plain = &stream.content;
            if !stream.dict.has(b"Filter")
                && !plain.is_empty()
                && let Some(at) = raw.windows(plain.len()).position(|w| w == plain)
            {
                raw[at..at + plain.len()].fill(0);
            }
            let decoded = Content::decode(&data).map_err(|_| UNREADABLE.to_owned())?;
            // Kerned text is split across strings; read it joined.
            let mut shown = Vec::new();
            for operation in &decoded.operations {
                for operand in &operation.operands {
                    match operand {
                        Object::String(s, _) => shown.extend_from_slice(s),
                        Object::Array(items) => {
                            for s in items.iter().filter_map(|i| i.as_str().ok()) {
                                shown.extend_from_slice(s);
                            }
                        }
                        other => found.object(other, 0)?,
                    }
                }
            }
            found.content(&data, &shown);
        } else {
            found.bytes(&data, "a data stream");
        }
    }
    found.bytes(&raw, "the raw file");
    // One cross-reference section means no earlier revision is kept.
    if bytes.windows(9).filter(|w| w == b"startxref").count() > 1 {
        return Err("The file keeps earlier revisions, so the redaction can't be verified".into());
    }
    Ok(found.leaks)
}

#[cfg(test)]
#[path = "pdf_redact_patterns_tests.rs"]
mod tests;
