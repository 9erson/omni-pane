//! MusicXML text to [`Score`], for both document layouts.

use std::borrow::Cow;
use std::collections::HashSet;
use std::ops::Range;

use roxmltree::{Document, Node};

use super::*;

/// Problems kept per score; a closing entry says when there were more.
pub const MAX_DIAGNOSTICS: usize = 200;
const MAX_NODES: u32 = 4_000_000;
/// A timewise score is rewritten with a `<measure>` in every part for every
/// measure, present or not, so both factors are bounded.
const MAX_TIMEWISE_PARTS: usize = 1_000;
const MAX_TIMEWISE_CELLS: usize = 500_000;
const NO_ENTITIES: &str = "Entity declarations (<!ENTITY) are not supported";
/// Broken measures blanked before the rest of the score is given up.
const MAX_REPAIRS: usize = 16;

/// A score and the document that engraves it.
pub struct Reading<'a> {
    pub score: Score,
    /// Well-formed `score-partwise` text, the only layout Verovio reads: the
    /// source itself when it already is that. `None` when there is no music.
    pub engravable: Option<Cow<'a, str>>,
}

/// Read MusicXML text. Broken measures are left blank, and text that breaks
/// beyond repair is read up to that point; both are reported.
pub fn read(source: &str) -> Reading<'_> {
    let mut problems = Problems::default();
    if declares_entities(source) {
        let at = source.find("<!ENTITY").unwrap_or(0);
        let line = source[..at].matches('\n').count() + 1;
        problems.add(line, None, NO_ENTITIES);
        return Reading {
            score: Score {
                diagnostics: problems.finish(0),
                ..Default::default()
            },
            engravable: None,
        };
    }
    if let Ok(doc) = parse(source) {
        let (score, partwise) = read_parsed(source, doc.root_element(), problems);
        let music = !score.measures.is_empty();
        return Reading {
            engravable: music.then(|| partwise.map_or(Cow::Borrowed(source), Cow::Owned)),
            score,
        };
    }
    let Some(text) = well_formed(source, &mut problems) else {
        return Reading {
            score: Score {
                diagnostics: problems.finish(0),
                ..Default::default()
            },
            engravable: None,
        };
    };
    let Ok(doc) = parse(&text) else {
        return Reading {
            score: Score {
                diagnostics: problems.finish(0),
                ..Default::default()
            },
            engravable: None,
        };
    };
    let (score, partwise) = read_parsed(&text, doc.root_element(), problems);
    let music = !score.measures.is_empty();
    drop(doc);
    Reading {
        engravable: music.then(|| partwise.map_or(text, Cow::Owned)),
        score,
    }
}

fn read_parsed(text: &str, root: Node, mut problems: Problems) -> (Score, Option<String>) {
    let timewise = match root.tag_name().name() {
        "score-partwise" => false,
        "score-timewise" => true,
        other => {
            problems.add(1, None, format!("<{other}> is not a MusicXML score"));
            return (
                Score {
                    diagnostics: problems.finish(0),
                    ..Default::default()
                },
                None,
            );
        }
    };
    let lines = Lines::new(text);
    let converted = parts_of(root, timewise).and_then(|parts| {
        let partwise = match timewise {
            true => Some(to_partwise(text, root, &parts)?),
            false => None,
        };
        Some((parts, partwise))
    });
    let Some((parts, partwise)) = converted else {
        problems.add(1, None, "The timewise score is too large to convert");
        return (
            Score {
                diagnostics: problems.finish(0),
                ..Default::default()
            },
            None,
        );
    };
    let score = Reader {
        lines: &lines,
        problems,
    }
    .score(root, &parts);
    (score, partwise)
}

/// Entities expand without limit, and their nodes point back into the DOCTYPE
/// instead of at their place in the document.
pub(super) fn declares_entities(text: &str) -> bool {
    text.contains("<!ENTITY")
}

pub(super) fn parse(text: &str) -> Result<Document<'_>, roxmltree::Error> {
    let options = roxmltree::ParsingOptions {
        allow_dtd: !declares_entities(text),
        nodes_limit: MAX_NODES,
        ..Default::default()
    };
    Document::parse_with_options(text, options)
}

/// The measure a problem is in: its index and printed number.
type Place<'a> = Option<(usize, &'a str)>;

#[derive(Default)]
struct Problems {
    list: Vec<Diagnostic>,
    dropped: usize,
}

impl Problems {
    fn add(&mut self, line: usize, place: Place, message: impl Into<String>) {
        if self.list.len() >= MAX_DIAGNOSTICS {
            self.dropped += 1;
            return;
        }
        self.list.push(Diagnostic {
            line,
            measure: place.map(|(_, number)| number.to_owned()),
            index: place.map(|(index, _)| index),
            message: message.into(),
        });
    }

    fn finish(mut self, measures: usize) -> Vec<Diagnostic> {
        // A break can be in a measure that was cut off with it.
        for problem in &mut self.list {
            problem.index = problem.index.filter(|index| *index < measures);
        }
        self.list.sort_by_key(|d| d.line);
        if self.dropped > 0 {
            self.list.push(Diagnostic {
                line: self.list.last().map_or(1, |d| d.line),
                measure: None,
                index: None,
                message: format!("{} more problems are not listed", self.dropped),
            });
        }
        self.list
    }
}

/// Byte offsets of line starts: `Document::text_pos_at` rescans the text.
struct Lines(Vec<usize>);

impl Lines {
    fn new(text: &str) -> Self {
        let mut starts = Vec::with_capacity(text.len() / 40 + 1);
        starts.push(0);
        starts.extend(memchr::memchr_iter(b'\n', text.as_bytes()).map(|i| i + 1));
        Self(starts)
    }

    fn of(&self, node: Node) -> usize {
        self.0.partition_point(|start| *start <= node.range().start)
    }
}

// --- Repair ---

/// `source`, or the closest well-formed text with every line in its place.
fn well_formed<'a>(source: &'a str, problems: &mut Problems) -> Option<Cow<'a, str>> {
    if declares_entities(source) {
        let at = source.find("<!ENTITY").unwrap_or(0);
        let line = source[..at].matches('\n').count() + 1;
        problems.add(line, None, NO_ENTITIES);
        return None;
    }
    let mut text = Cow::Borrowed(source);
    for _ in 0..MAX_REPAIRS {
        let error = match parse(&text) {
            Ok(_) => return Some(text),
            Err(error) => error,
        };
        let at = offset_of(&text, &error);
        let broken = measure_tags(&text[..at]).last();
        let place = broken.and_then(|start| {
            // Partwise files count measures from the start of each part.
            let part = text[..start].rfind("<part ").unwrap_or(0);
            let index = measure_tags(&text[part..start]).count();
            Some((index, measure_number(&text[start..])?))
        });
        report(&text, at, &error, place, problems);
        if is_limit(&error) {
            return None;
        }
        match broken.and_then(|start| blank_measure(&text, start, at)) {
            Some(fixed) => text = Cow::Owned(fixed),
            None => return cut_short(&text, at).map(Cow::Owned),
        }
    }
    match parse(&text) {
        Ok(_) => Some(text),
        Err(error) => {
            let at = offset_of(&text, &error);
            report(&text, at, &error, None, problems);
            cut_short(&text, at).map(Cow::Owned)
        }
    }
}

fn is_limit(error: &roxmltree::Error) -> bool {
    use roxmltree::Error::*;
    matches!(
        error,
        NodesLimitReached | AttributesLimitReached | NamespacesLimitReached
    )
}

fn report(text: &str, at: usize, error: &roxmltree::Error, place: Place, problems: &mut Problems) {
    let message = error.to_string();
    let position = format!(" at {}", error.pos());
    let message = message.strip_suffix(&position).unwrap_or(&message);
    let line = text[..at].matches('\n').count() + 1;
    problems.add(line, place, format!("Broken XML: {message}"));
}

/// The byte where `error` was found.
fn offset_of(text: &str, error: &roxmltree::Error) -> usize {
    use roxmltree::Error::*;
    // These have no position of their own; the text ran out.
    if matches!(error, UnclosedRootNode | UnexpectedEndOfStream) {
        return text.len();
    }
    let pos = error.pos();
    let start = match pos.row as usize {
        0 | 1 => 0,
        row => text
            .match_indices('\n')
            .nth(row - 2)
            .map_or(text.len(), |(i, _)| i + 1),
    };
    let column = (pos.col as usize).saturating_sub(1);
    text[start..]
        .char_indices()
        .nth(column)
        .map_or(text.len(), |(i, _)| start + i)
}

/// The length of the start tag `text` begins with, minding quoted `>`.
fn tag_len(text: &str) -> Option<usize> {
    let mut quote = None;
    for (at, byte) in text.bytes().enumerate() {
        match (quote, byte) {
            (Some(open), _) if byte == open => quote = None,
            (Some(_), _) => {}
            (None, b'"' | b'\'') => quote = Some(byte),
            (None, b'>') => return Some(at + 1),
            _ => {}
        }
    }
    None
}

/// Offsets of the `<measure>` start tags in `text`, not `<measure-style>`.
fn measure_tags(text: &str) -> impl Iterator<Item = usize> {
    const TAG: &str = "<measure";
    text.match_indices(TAG)
        .map(|(at, _)| at)
        .filter(|at| !text[at + TAG.len()..].starts_with(|c: char| c == '-' || c.is_alphanumeric()))
}

fn measure_number(tag: &str) -> Option<&str> {
    let tag = &tag[..tag.find('>')?];
    let value = tag.split_once(" number=")?.1;
    let quote = value.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    value[1..].split_once(quote).map(|(number, _)| number)
}

/// `text` without the content of the measure from `start` that breaks at
/// `at`, or `None` when the break is not confined to that measure.
fn blank_measure(text: &str, start: usize, at: usize) -> Option<String> {
    const END: &str = "</measure>";
    // Past this measure already: the break is between or after measures.
    if text[start..at].contains(END) {
        return None;
    }
    let end = at + text[at..].find(END)? + END.len();
    let body = &text[start + 1..end];
    if body.contains("<measure") || body.contains("</part>") && text[..start].contains("<part ") {
        return None;
    }
    let number = measure_number(&text[start..]);
    let tag = match number.filter(|n| !n.contains(['<', '&', '"'])) {
        Some(number) => format!("<measure number=\"{number}\">"),
        None => "<measure>".into(),
    };
    let breaks = "\n".repeat(text[start..end].matches('\n').count());
    let fixed = [&text[..start], &tag, &breaks, END, &text[end..]].concat();
    // Never loop on the same break.
    (fixed != text).then_some(fixed)
}

/// `text` up to the last whole measure before `at`, closed off.
fn cut_short(text: &str, at: usize) -> Option<String> {
    const END: &str = "</measure>";
    let cut = text[..at].rfind(END)? + END.len();
    let head = &text[..cut];
    let close = if head.contains("<score-timewise") {
        "</score-timewise>"
    } else {
        "</part></score-partwise>"
    };
    let whole = format!("{head}{close}");
    parse(&whole).is_ok().then_some(whole)
}

// --- Layouts ---

/// One part's stretch of one measure.
#[derive(Clone, Copy)]
struct Cell<'a, 'i> {
    /// The `<measure>` element, which carries the number.
    measure: Node<'a, 'i>,
    /// The element holding the music: the measure itself, or in timewise
    /// files the `<part>` inside it.
    music: Node<'a, 'i>,
}

struct PartMusic<'a, 'i> {
    id: String,
    node: Node<'a, 'i>,
    /// By measure index; `None` where a timewise measure omits the part.
    cells: Vec<Option<Cell<'a, 'i>>>,
}

pub(super) fn elements<'a, 'i: 'a>(
    node: Node<'a, 'i>,
    name: &'static str,
) -> impl Iterator<Item = Node<'a, 'i>> {
    node.children().filter(move |c| c.has_tag_name(name))
}

pub(super) fn child<'a, 'i>(node: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    node.children().find(|c| c.has_tag_name(name))
}

/// Trimmed text of a simple single-text-node element without allocation.
fn raw_text<'a, 'i>(node: Node<'a, 'i>) -> Option<&'a str> {
    let mut children = node.children();
    let first = children.next()?;
    if children.next().is_some() || !first.is_text() {
        return None;
    }
    let trimmed = first.text()?.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

/// Zero-allocation text view for simple elements, falling back to [`text_of`].
fn text_cow<'a, 'i>(node: Node<'a, 'i>) -> Option<Cow<'a, str>> {
    if let Some(raw) = raw_text(node)
        && raw.bytes().all(|b| b > b' ' && b < 0x7f)
    {
        return Some(Cow::Borrowed(raw));
    }
    text_of(node).map(Cow::Owned)
}

/// The element's text on one line, or `None` when blank.
pub(super) fn text_of(node: Node) -> Option<String> {
    if let Some(raw) = raw_text(node)
        && raw.bytes().all(|b| b > b' ' && b < 0x7f)
    {
        return Some(raw.to_owned());
    }
    let text: String = node
        .descendants()
        .filter(Node::is_text)
        .filter_map(|n| n.text())
        .collect();
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (!line.is_empty()).then_some(line)
}

fn child_text(node: Node, name: &str) -> Option<String> {
    child(node, name).and_then(text_of)
}

/// `None` when a timewise score has too many parts and measures.
fn parts_of<'a, 'i>(root: Node<'a, 'i>, timewise: bool) -> Option<Vec<PartMusic<'a, 'i>>> {
    let id = |node: Node| node.attribute("id").unwrap_or_default().to_owned();
    if !timewise {
        let parts = elements(root, "part")
            .map(|part| PartMusic {
                id: id(part),
                node: part,
                cells: elements(part, "measure")
                    .map(|measure| {
                        Some(Cell {
                            measure,
                            music: measure,
                        })
                    })
                    .collect(),
            })
            .collect();
        return Some(parts);
    }
    let measures: Vec<_> = elements(root, "measure").collect();
    let mut parts: Vec<PartMusic> = Vec::new();
    for (index, &measure) in measures.iter().enumerate() {
        for music in elements(measure, "part") {
            let id = id(music);
            let slot = match parts.iter().position(|p| p.id == id) {
                Some(slot) => slot,
                None => {
                    let cells = (parts.len() + 1).saturating_mul(measures.len());
                    if parts.len() == MAX_TIMEWISE_PARTS || cells > MAX_TIMEWISE_CELLS {
                        return None;
                    }
                    parts.push(PartMusic {
                        id,
                        node: music,
                        cells: vec![None; measures.len()],
                    });
                    parts.len() - 1
                }
            };
            parts[slot].cells[index].get_or_insert(Cell { measure, music });
        }
    }
    Some(parts)
}

/// The length of `<` and the name, prefix included, of the tag `text` begins
/// with.
pub(super) fn name_len(text: &str) -> usize {
    text.find(|c: char| c.is_ascii_whitespace() || matches!(c, '/' | '>'))
        .unwrap_or(text.len())
}

/// Where the element's start tag is.
pub(super) fn tag(text: &str, node: Node) -> Range<usize> {
    let range = node.range();
    let len = tag_len(&text[range.clone()]).unwrap_or(range.len());
    range.start..range.start + len
}

/// What is between the element's tags; empty, at its end, without an end tag.
pub(super) fn content(text: &str, node: Node) -> Range<usize> {
    let (whole, open) = (node.range(), tag(text, node));
    if text[open.clone()].ends_with("/>") {
        return open.end..open.end;
    }
    let close = text[whole.clone()].rfind("</").unwrap_or(whole.len());
    open.end..(whole.start + close).max(open.end)
}

/// `source` as `score-partwise` text, for rewriting it. Unlike [`read`] this
/// repairs nothing: music lost on the way would be missing from the copy.
pub(super) fn partwise(source: &str) -> Result<Cow<'_, str>, String> {
    if declares_entities(source) {
        return Err(NO_ENTITIES.into());
    }
    let doc = parse(source).map_err(|error| {
        let line = source[..offset_of(source, &error)].matches('\n').count() + 1;
        format!("Line {line}: the XML is broken. Fix the score before transforming it")
    })?;
    let root = doc.root_element();
    match root.tag_name().name() {
        "score-partwise" => Ok(Cow::Borrowed(source)),
        "score-timewise" => parts_of(root, true)
            .and_then(|parts| to_partwise(source, root, &parts))
            .map(Cow::Owned)
            .ok_or_else(|| "The timewise score is too large to convert".into()),
        other => Err(format!("<{other}> is not a MusicXML score")),
    }
}

/// The same score as `score-partwise` text, or `None` when that would be
/// larger than a score may be.
fn to_partwise(text: &str, root: Node, parts: &[PartMusic]) -> Option<String> {
    // A start tag's attributes, as written.
    let attributes = |node: Node| {
        let tag = &text[tag(text, node)];
        tag[name_len(tag)..]
            .trim_end_matches('>')
            .trim_end_matches('/')
            .trim_end()
    };
    let measures: Vec<_> = elements(root, "measure").collect();
    let music = measures.first().map_or(text.len(), |m| m.range().start);
    let mut out = String::with_capacity(text.len() + text.len() / 8);
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<score-partwise");
    out.push_str(attributes(root));
    out.push('>');
    out.push_str(&text[tag(text, root).end.min(music)..music]);
    for part in parts {
        out.push_str(&format!(
            "<part id=\"{}\">",
            crate::xml_tree::escape(&part.id)
        ));
        for (measure, cell) in measures.iter().zip(&part.cells) {
            out.push_str("<measure");
            out.push_str(attributes(*measure));
            out.push('>');
            if let Some(cell) = cell {
                out.push_str(&text[content(text, cell.music)]);
            }
            out.push_str("</measure>\n");
            if out.len() as u64 > MAX_SOURCE_BYTES {
                return None;
            }
        }
        out.push_str("</part>\n");
    }
    out.push_str("</score-partwise>\n");
    Some(out)
}

// --- Content ---

/// A point in the score, for ordering what several parts say about it.
type Moment = (usize, f64);

#[derive(Default)]
struct Marks {
    tempos: Vec<(Moment, Tempo)>,
    outline: Vec<(Moment, OutlineKind, String)>,
}

struct Reader<'a> {
    lines: &'a Lines,
    problems: Problems,
}

/// What a part carries from measure to measure.
#[derive(Default)]
struct Running {
    divisions: Option<f64>,
    asked_divisions: bool,
    key: Option<Key>,
    time: Option<Time>,
}

#[derive(Clone)]
struct Time {
    label: String,
    /// Length of a full measure in quarter notes; `None` when unmetered.
    quarters: Option<f64>,
}

impl Reader<'_> {
    fn score(mut self, root: Node, music: &[PartMusic]) -> Score {
        let mut parts = self.part_list(root, music);
        let count = music.iter().map(|p| p.cells.len()).max().unwrap_or(0);
        if count == 0 {
            self.problems.add(1, None, "The score has no measures");
        }
        let mut measures: Vec<Measure> = (0..count)
            .map(|index| {
                let cell = music.iter().find_map(|p| *p.cells.get(index)?);
                Measure {
                    number: cell
                        .and_then(|c| c.measure.attribute("number"))
                        .map_or_else(|| (index + 1).to_string(), str::to_owned),
                    line: cell.map_or(1, |c| self.lines.of(c.measure)),
                    ..Default::default()
                }
            })
            .collect();
        // Transposing instruments are written in another key.
        let concert = music.iter().position(|p| !transposes(p)).unwrap_or(0);
        let mut marks = Marks::default();
        for (index, part) in music.iter().enumerate() {
            let mut running = Running::default();
            for (at, cell) in part.cells.iter().enumerate() {
                if let Some(cell) = cell {
                    let staves = self.measure(at, *cell, &measures[at], &mut running, &mut marks);
                    if let Some(known) = parts.iter_mut().find(|p| p.id == part.id) {
                        known.staves = known.staves.max(staves);
                    }
                }
                if index == concert {
                    measures[at].key = running.key;
                    measures[at].time = running.time.as_ref().map(|t| t.label.clone());
                }
            }
        }
        let metadata = metadata(root);
        let outline = place_marks(marks, &mut measures, metadata.movement.as_deref());
        Score {
            metadata,
            parts,
            measures,
            outline,
            page: page_layout(root),
            diagnostics: self.problems.finish(count),
        }
    }

    fn part_list(&mut self, root: Node, music: &[PartMusic]) -> Vec<Part> {
        let mut parts: Vec<Part> = Vec::new();
        match child(root, "part-list") {
            None => self.problems.add(1, None, "The part list is missing"),
            Some(list) => {
                for entry in elements(list, "score-part") {
                    let id = entry.attribute("id").unwrap_or_default().to_owned();
                    if !music.iter().any(|p| p.id == id) {
                        let message = format!("Part “{id}” is listed but has no music");
                        self.problems.add(self.lines.of(entry), None, message);
                    }
                    let instrument = child(entry, "score-instrument");
                    parts.push(Part {
                        name: child_text(entry, "part-name")
                            .or_else(|| child_text(entry, "part-name-display"))
                            .or_else(|| child_text(instrument?, "instrument-name"))
                            .unwrap_or_else(|| format!("Part {}", parts.len() + 1)),
                        abbreviation: child_text(entry, "part-abbreviation"),
                        staves: 1,
                        id,
                    });
                }
            }
        }
        let expected = music.first().map_or(0, |p| p.cells.len());
        let mut seen = HashSet::new();
        for part in music {
            let line = self.lines.of(part.node);
            if !seen.insert(&part.id) {
                let message = format!("Part “{}” appears twice", part.id);
                self.problems.add(line, None, message);
            }
            if !parts.iter().any(|p| p.id == part.id) {
                let message = format!("Part “{}” is not in the part list", part.id);
                self.problems.add(line, None, message);
                parts.push(Part {
                    id: part.id.clone(),
                    name: format!("Part {}", parts.len() + 1),
                    abbreviation: None,
                    staves: 1,
                });
            }
            if part.cells.len() != expected {
                let message = format!(
                    "Part “{}” has {} measures, but the first part has {expected}",
                    part.id,
                    part.cells.len()
                );
                self.problems.add(line, None, message);
            }
        }
        parts
    }

    /// Walk one part's measure; returns the staves it declares.
    fn measure(
        &mut self,
        at: usize,
        cell: Cell,
        measure: &Measure,
        running: &mut Running,
        marks: &mut Marks,
    ) -> u32 {
        let number = Some((at, measure.number.as_str()));
        // In quarter notes from the start of the measure.
        let (mut position, mut furthest) = (0f64, 0f64);
        let mut staves = 1;
        for node in cell.music.children().filter(Node::is_element) {
            match node.tag_name().name() {
                "attributes" => {
                    self.attributes(node, number, running);
                    let declared = child(node, "staves")
                        .and_then(text_cow)
                        .and_then(|t| t.parse().ok());
                    staves = staves.max(declared.unwrap_or(1));
                }
                "note" => {
                    self.pitch(node, number);
                    if child(node, "grace").is_none() {
                        let length = self.duration(node, number, running);
                        // Chord notes sound with the note before them.
                        if child(node, "chord").is_none() {
                            position += length;
                        }
                    }
                }
                "forward" => position += self.duration(node, number, running),
                "backup" => {
                    position -= self.duration(node, number, running);
                    if position < -0.01 {
                        let line = self.lines.of(node);
                        let message = "The music backs up past the start of the measure";
                        self.problems.add(line, number, message);
                        position = 0.;
                    }
                }
                "direction" => direction(node, (at, position.max(0.)), marks),
                "sound" => {
                    if let Some(quarters) = sound_tempo(node) {
                        let words = None;
                        let quarters = Some(quarters);
                        marks
                            .tempos
                            .push(((at, position.max(0.)), Tempo { words, quarters }));
                    }
                }
                _ => {}
            }
            furthest = furthest.max(position);
        }
        if let Some(Time {
            label,
            quarters: Some(full),
        }) = &running.time
            && furthest > full + 0.01
            && cell.measure.attribute("implicit") != Some("yes")
        {
            let long = (furthest * 100.).round() / 100.;
            let message = format!("{long} quarter notes of music in a {label} measure");
            self.problems
                .add(self.lines.of(cell.music), number, message);
        }
        staves
    }

    fn attributes(&mut self, node: Node, number: Place, running: &mut Running) {
        if let Some(divisions) = child(node, "divisions") {
            match positive(divisions) {
                Some(value) => running.divisions = Some(value),
                None => self.invalid(divisions, number),
            }
        }
        if let Some(fifths) = child(node, "key").and_then(|key| child(key, "fifths")) {
            let minor = fifths
                .parent()
                .and_then(|key| child(key, "mode"))
                .and_then(text_cow)
                .is_some_and(|mode| matches!(mode.as_ref(), "minor" | "aeolian"));
            match text_cow(fifths).and_then(|t| t.parse().ok()) {
                Some(fifths) => running.key = Some(Key { fifths, minor }),
                None => self.invalid(fifths, number),
            }
        }
        if let Some(node) = child(node, "time") {
            match time(node) {
                Some(time) => running.time = Some(time),
                None => self.invalid(node, number),
            }
        }
    }

    fn invalid(&mut self, node: Node, number: Place) {
        let name = node.tag_name().name();
        let message = match text_of(node) {
            Some(value) => format!("<{name}> has an unusable value: {value}"),
            None => format!("<{name}> is empty"),
        };
        self.problems.add(self.lines.of(node), number, message);
    }

    fn pitch(&mut self, note: Node, number: Place) {
        let Some(pitch) = child(note, "pitch") else {
            return;
        };
        let step = child(pitch, "step").and_then(text_cow);
        let octave = child(pitch, "octave").and_then(text_cow);
        let known = matches!(
            step.as_deref(),
            Some("A" | "B" | "C" | "D" | "E" | "F" | "G")
        ) && matches!(
            octave.as_deref().and_then(|o| o.parse::<u8>().ok()),
            Some(0..=9)
        );
        if !known {
            let step = step.as_deref().unwrap_or_default();
            let octave = octave.as_deref().unwrap_or_default();
            let message = format!("“{step}{octave}” is not a pitch");
            self.problems.add(self.lines.of(pitch), number, message);
        }
    }

    /// The element's `<duration>` in quarter notes.
    fn duration(&mut self, node: Node, number: Place, running: &mut Running) -> f64 {
        let Some(duration) = child(node, "duration") else {
            let message = format!("<{}> has no duration", node.tag_name().name());
            self.problems.add(self.lines.of(node), number, message);
            return 0.;
        };
        let Some(value) = positive(duration) else {
            // Zero is allowed in practice, for hidden or cue material.
            if text_cow(duration).and_then(|t| t.parse().ok()) != Some(0f64) {
                self.invalid(duration, number);
            }
            return 0.;
        };
        if running.divisions.is_none() && !running.asked_divisions {
            running.asked_divisions = true;
            let message = "Note lengths are used before <divisions> defines them";
            self.problems.add(self.lines.of(duration), number, message);
        }
        value / running.divisions.unwrap_or(1.)
    }
}

fn positive(node: Node) -> Option<f64> {
    let value: f64 = text_cow(node)?.parse().ok()?;
    (value.is_finite() && value > 0.).then_some(value)
}

fn transposes(part: &PartMusic) -> bool {
    part.cells.iter().flatten().next().is_some_and(|cell| {
        elements(cell.music, "attributes").any(|a| child(a, "transpose").is_some())
    })
}

fn time(node: Node) -> Option<Time> {
    if child(node, "senza-misura").is_some() {
        return Some(Time {
            label: "Free".into(),
            quarters: None,
        });
    }
    let (mut labels, mut quarters) = (Vec::new(), 0f64);
    for (beats, unit) in elements(node, "beats").zip(elements(node, "beat-type")) {
        let (beats, unit) = (text_cow(beats)?, text_cow(unit)?);
        let mut count = 0f64;
        for beat in beats.split('+') {
            count += beat.trim().parse::<f64>().ok()?;
        }
        let whole: f64 = unit.parse().ok()?;
        if !(count > 0. && whole > 0.) {
            return None;
        }
        quarters += count * 4. / whole;
        labels.push(format!("{beats}/{unit}"));
    }
    (!labels.is_empty()).then(|| Time {
        label: labels.join(" + "),
        quarters: Some(quarters),
    })
}

fn sound_tempo(sound: Node) -> Option<f64> {
    let tempo: f64 = sound.attribute("tempo")?.trim().parse().ok()?;
    (tempo.is_finite() && tempo > 0.).then_some(tempo)
}

/// A printed metronome mark in quarter notes per minute.
fn metronome(node: Node) -> Option<f64> {
    let mut beat = match child_text(node, "beat-unit")?.as_str() {
        "breve" => 8.,
        "whole" => 4.,
        "half" => 2.,
        "quarter" => 1.,
        "eighth" => 0.5,
        "16th" => 0.25,
        _ => return None,
    };
    let mut dot = beat / 2.;
    for _ in elements(node, "beat-unit-dot").take(4) {
        beat += dot;
        dot /= 2.;
    }
    // "72", or as printed: "ca. 72", "72-76".
    let text = child_text(node, "per-minute")?;
    let digits = text.trim_start_matches(|c: char| !c.is_ascii_digit());
    let end = digits
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(digits.len());
    let rate: f64 = digits[..end].parse().ok()?;
    (rate > 0.).then_some(rate * beat)
}

fn direction(node: Node, moment: Moment, marks: &mut Marks) {
    let (mut words, mut printed) = (Vec::new(), None);
    for item in elements(node, "direction-type").flat_map(|t| t.children()) {
        let mut mark = |kind, label: String| marks.outline.push((moment, kind, label));
        match item.tag_name().name() {
            "words" => words.extend(text_of(item)),
            "metronome" => printed = metronome(item),
            "rehearsal" => {
                if let Some(label) = text_of(item) {
                    mark(OutlineKind::Rehearsal, label);
                }
            }
            "segno" => mark(OutlineKind::Section, "Segno".into()),
            "coda" => mark(OutlineKind::Section, "Coda".into()),
            _ => {}
        }
    }
    let quarters = child(node, "sound").and_then(sound_tempo).or(printed);
    if quarters.is_none() {
        return;
    }
    // Tempo headings are capitalized; "rit." and "accel." are not.
    let heading = words.join(" ");
    let heading = heading.starts_with(char::is_uppercase).then_some(heading);
    if let Some(words) = &heading {
        marks
            .outline
            .push((moment, OutlineKind::Section, words.clone()));
    }
    marks.tempos.push((
        moment,
        Tempo {
            words: heading,
            quarters,
        },
    ));
}

/// Fill in tempos and rehearsal marks, and list the outline in score order.
fn place_marks(
    mut marks: Marks,
    measures: &mut [Measure],
    movement: Option<&str>,
) -> Vec<OutlineEntry> {
    let order = |a: &Moment, b: &Moment| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1));
    marks.tempos.sort_by(|a, b| order(&a.0, &b.0));
    marks.outline.sort_by(|a, b| order(&a.0, &b.0));
    let mut tempos = marks.tempos.into_iter().peekable();
    let mut current: Option<Tempo> = None;
    for (index, measure) in measures.iter_mut().enumerate() {
        let mut shown = None;
        while let Some((_, tempo)) = tempos.next_if(|((at, _), _)| *at == index) {
            shown.get_or_insert_with(|| tempo.clone());
            current = Some(tempo);
        }
        measure.tempo = shown.or_else(|| current.clone());
    }
    // Numbering that starts over begins a new movement. A pickup is measure
    // 0, so 0 followed by 1 is one movement.
    let mut previous = 0u32;
    let mut restarts = Vec::new();
    for (index, measure) in measures.iter().enumerate() {
        let Ok(number) = measure.number.parse::<u32>() else {
            continue;
        };
        if number <= 1 && number < previous {
            restarts.push(index);
        }
        previous = number;
    }
    let mut outline = Vec::new();
    if movement.is_some() || !restarts.is_empty() {
        let label = movement.map_or_else(|| "Movement 1".into(), str::to_owned);
        outline.push(OutlineEntry {
            kind: OutlineKind::Movement,
            label,
            measure: 0,
        });
    }
    outline.extend(
        restarts
            .iter()
            .enumerate()
            .map(|(i, &measure)| OutlineEntry {
                kind: OutlineKind::Movement,
                label: format!("Movement {}", i + 2),
                measure,
            }),
    );
    // Every part of a full score may repeat the same mark.
    let mut seen = HashSet::new();
    for ((measure, _), kind, label) in marks.outline {
        if !seen.insert((measure, label.clone())) {
            continue;
        }
        if kind == OutlineKind::Rehearsal {
            measures[measure]
                .rehearsal
                .get_or_insert_with(|| label.clone());
        }
        outline.push(OutlineEntry {
            kind,
            label,
            measure,
        });
    }
    outline.sort_by_key(|entry| entry.measure);
    outline
}

fn metadata(root: Node) -> Metadata {
    let identification = child(root, "identification");
    let mut creators: Vec<(String, String)> = identification
        .iter()
        .flat_map(|node| elements(*node, "creator"))
        .filter_map(|node| {
            let role = node.attribute("type").unwrap_or("creator");
            Some((role.to_owned(), text_of(node)?))
        })
        .collect();
    // Scores typeset by hand often carry these only as printed credits.
    let credit = |kind: &str| {
        elements(root, "credit").find_map(|credit| {
            elements(credit, "credit-type")
                .any(|t| text_of(t).as_deref() == Some(kind))
                .then(|| child_text(credit, "credit-words"))?
        })
    };
    for role in ["composer", "lyricist", "arranger"] {
        if !creators.iter().any(|(r, _)| r == role)
            && let Some(name) = credit(role)
        {
            creators.push((role.into(), name));
        }
    }
    let encoding = identification.and_then(|node| child(node, "encoding"));
    let movement = child_text(root, "movement-title");
    Metadata {
        title: child(root, "work")
            .and_then(|work| child_text(work, "work-title"))
            .or_else(|| movement.clone())
            .or_else(|| credit("title")),
        movement,
        creators,
        rights: identification.and_then(|node| child_text(node, "rights")),
        software: encoding.and_then(|node| child_text(node, "software")),
        encoded: encoding.and_then(|node| child_text(node, "encoding-date")),
        version: root.attribute("version").map(str::to_owned),
    }
}

fn page_layout(root: Node) -> PageLayout {
    let layout = || {
        let defaults = child(root, "defaults")?;
        let scaling = child(defaults, "scaling")?;
        let number = |node, name| child(node, name).and_then(positive);
        // MusicXML measures in tenths of a staff space.
        let tenth = number(scaling, "millimeters")? / number(scaling, "tenths")?;
        let size = child(defaults, "page-layout").and_then(|page| {
            let width = number(page, "page-width")? * tenth;
            let height = number(page, "page-height")? * tenth;
            let sane = |mm: &f64| (30. ..=3000.).contains(mm);
            (sane(&width) && sane(&height)).then_some((width, height))
        });
        Some(PageLayout {
            size_mm: size,
            staff_mm: Some(40. * tenth).filter(|mm| (1. ..=50.).contains(mm)),
        })
    };
    layout().unwrap_or_default()
}
