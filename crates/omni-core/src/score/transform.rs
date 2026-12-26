//! Changed copies of a score's MusicXML (#672): transposed, one part alone,
//! or SATB between two staves and four. The source is only read.
//!
//! The new text is the old one with ranges replaced, so whatever a transform
//! is not about stays as written.

mod transpose;
mod voicing;

use std::collections::HashSet;
use std::ops::Range;
use std::path::PathBuf;

use roxmltree::Node;

use super::MAX_SOURCE_BYTES;
use super::export::sibling_job;
use super::read::{child, content, elements, name_len, parse, partwise, tag, text_of};
use crate::jobs::Job;
use crate::xml_tree::escape;

pub use transpose::transposed_key;

const TOO_LARGE: &str = "The new score would be over 64 MB";
/// Finest common division of a quarter note.
const MAX_UNIT: i64 = 10_000_000;
/// Longest part name used in a file name.
const MAX_SLUG: usize = 40;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Transform {
    /// By this many semitones, up when positive.
    Transpose(i32),
    /// The part with this [`super::Part::id`] alone.
    ExtractPart(String),
    /// SATB on two staves to a staff per voice.
    Explode,
    /// Four one-staff parts to two staves.
    Implode,
}

impl Transform {
    fn title(&self) -> &'static str {
        match self {
            Self::Transpose(_) => "Transpose Score",
            Self::ExtractPart(_) => "Extract Part",
            Self::Explode => "Explode SATB to Four Staves",
            Self::Implode => "Implode SATB to Two Staves",
        }
    }
}

/// Write the changed score as `<name>-<suffix>.musicxml` beside `source`,
/// numbered when that name is taken. The text is `draft`, for a document
/// being edited, else what the file holds.
pub fn transform_job(source: PathBuf, transform: Transform, draft: Option<String>) -> Job {
    sibling_job(
        crate::jobs::JobKind::Convert,
        source,
        transform.title(),
        draft,
        move |_, source: &std::path::Path, text| {
            let (suffix, text) = apply(text, &transform)?;
            let stem = source.file_stem().unwrap_or_default().to_string_lossy();
            let name = format!("{stem}-{suffix}.musicxml");
            Ok((source.with_file_name(name), text.into_bytes()))
        },
    )
}

/// The file name suffix and the text of the changed score.
fn apply(musicxml: &str, transform: &Transform) -> Result<(String, String), String> {
    let text = partwise(musicxml)?;
    let tree = parse(&text).map_err(|e| e.to_string())?;
    let root = tree.root_element();
    let name = &text[root.range().start + 1..][..name_len(&text[root.range().start..]) - 1];
    let doc = Doc {
        text: &text,
        root,
        prefix: name.split_once(':').map_or("", |(prefix, _)| prefix),
    };
    if !elements(root, "part").any(|p| child(p, "measure").is_some()) {
        return Err("There is no music in this score".into());
    }
    let (suffix, new) = match transform {
        Transform::Transpose(semitones) => transpose::transpose(&doc, *semitones)?,
        Transform::ExtractPart(id) => extract(&doc, id)?,
        Transform::Explode => ("open".into(), voicing::explode(&doc)?),
        Transform::Implode => ("closed".into(), voicing::implode(&doc)?),
    };
    if new.len() as u64 > MAX_SOURCE_BYTES {
        return Err(TOO_LARGE.into());
    }
    parse(&new).map_err(|e| format!("The new score is not valid XML: {e}"))?;
    Ok((suffix, new))
}

// --- Rewriting ---

struct Doc<'a, 'i> {
    text: &'i str,
    root: Node<'a, 'i>,
    /// The namespace prefix of the score's elements, usually none.
    prefix: &'i str,
}

impl Doc<'_, '_> {
    fn name(&self, name: &str) -> String {
        match self.prefix {
            "" => name.to_owned(),
            prefix => format!("{prefix}:{name}"),
        }
    }

    /// An element with `attributes` as ` name="value"` markup.
    fn tag(&self, name: &str, attributes: &str, body: &str) -> String {
        let name = self.name(name);
        match body {
            "" => format!("<{name}{attributes}/>"),
            _ => format!("<{name}{attributes}>{body}</{name}>"),
        }
    }

    fn element(&self, name: &str, body: impl ToString) -> String {
        self.tag(name, "", &body.to_string())
    }

    fn edits(&self) -> Edits<'_> {
        Edits {
            text: self.text,
            list: Vec::new(),
        }
    }

    /// The element's attributes as written, but for `without`.
    fn attributes(&self, node: Node, without: &[&str]) -> String {
        node.attributes()
            .filter(|a| !without.contains(&a.name()))
            .map(|a| format!(" {}", &self.text[a.range()]))
            .collect()
    }

    /// The part list entry of the part with this id.
    fn entry(&self, id: &str) -> Option<Node<'_, '_>> {
        elements(child(self.root, "part-list")?, "score-part")
            .find(|entry| entry.attribute("id") == Some(id))
    }

    fn part_name(&self, id: &str) -> Option<String> {
        child(self.entry(id)?, "part-name").and_then(text_of)
    }
}

/// Replacements in the text. Those inside a range already replaced are void.
struct Edits<'t> {
    text: &'t str,
    list: Vec<(Range<usize>, String)>,
}

impl Edits<'_> {
    fn replace(&mut self, range: Range<usize>, with: impl Into<String>) {
        self.list.push((range, with.into()));
    }

    fn insert(&mut self, at: usize, text: impl Into<String>) {
        self.replace(at..at, text);
    }

    /// Remove the element and the blank space before it.
    fn remove(&mut self, node: Node) {
        let range = node.range();
        let start = self.text[..range.start].trim_end().len();
        self.replace(start..range.end, "");
    }

    fn set_content(&mut self, node: Node, body: &str) {
        let open = tag(self.text, node);
        match self.text[open.clone()].strip_suffix("/>") {
            Some(start) => {
                let name = &start[1..name_len(start)];
                self.replace(open, format!("{}>{body}</{name}>", start.trim_end()));
            }
            None => self.replace(content(self.text, node), body),
        }
    }

    fn set_attribute(&mut self, node: Node, name: &str, value: &str) {
        let new = format!("{name}=\"{}\"", escape(value));
        match node.attribute_node(name) {
            Some(old) => self.replace(old.range(), new),
            None => {
                let start = node.range().start;
                let at = start + name_len(&self.text[start..]);
                self.insert(at, format!(" {new}"));
            }
        }
    }

    fn apply(mut self, within: Range<usize>) -> String {
        // Insertions come before what is replaced at the same place.
        self.list.sort_by_key(|(range, _)| (range.start, range.end));
        let mut out = String::with_capacity(within.len());
        let mut at = within.start;
        for (range, with) in &self.list {
            if range.start < at {
                continue;
            }
            out.push_str(&self.text[at..range.start]);
            out.push_str(with);
            at = range.end;
        }
        out.push_str(&self.text[at..within.end]);
        out
    }
}

/// What is in a file name for a part called `name`.
fn slug(name: &str) -> Option<String> {
    let words: Vec<String> = name
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect();
    let slug: String = words.join("-").chars().take(MAX_SLUG).collect();
    (!slug.is_empty()).then(|| slug.trim_end_matches('-').to_owned())
}

// --- Time ---

/// The smallest unit every length in `parts` is a whole number of, per
/// quarter note.
fn common_unit<'a, 'i: 'a>(parts: impl IntoIterator<Item = Node<'a, 'i>>) -> Result<i64, String> {
    let mut unit = 1i64;
    let divisions = parts
        .into_iter()
        .flat_map(|p| elements(p, "measure"))
        .flat_map(|m| elements(m, "attributes"))
        .filter_map(|a| child(a, "divisions"));
    for node in divisions {
        let value = text_of(node)
            .and_then(|t| t.parse::<f64>().ok())
            .filter(|v| *v >= 1. && v.fract() == 0. && *v <= MAX_UNIT as f64)
            .ok_or("The score has an unusable <divisions>")? as i64;
        let (mut a, mut b) = (unit, value);
        while b != 0 {
            (a, b) = (b, a % b);
        }
        unit = unit / a * value;
        if unit > MAX_UNIT {
            return Err("The parts divide the beat too finely to line up".into());
        }
    }
    Ok(unit)
}

/// An element of a measure and when it is, in units.
#[derive(Clone, Copy)]
struct Placed<'a, 'i> {
    node: Node<'a, 'i>,
    at: i64,
    len: i64,
    /// Its own `<offset>`.
    offset: i64,
}

struct Clock {
    unit: i64,
    divisions: f64,
}

impl Clock {
    fn new(unit: i64) -> Self {
        Self {
            unit,
            divisions: 1.,
        }
    }

    fn units(&self, node: Node, name: &str) -> i64 {
        let value: f64 = child(node, name)
            .and_then(text_of)
            .and_then(|t| t.parse().ok())
            .unwrap_or(0.);
        // Far beyond any music, and still safe to add up.
        (value * self.unit as f64 / self.divisions)
            .round()
            .clamp(-1e11, 1e11) as i64
    }

    /// The elements of the next measure, and its length.
    fn measure<'a, 'i>(&mut self, measure: Node<'a, 'i>) -> (Vec<Placed<'a, 'i>>, i64) {
        let (mut at, mut last, mut end) = (0i64, 0i64, 0i64);
        let mut all = Vec::new();
        for node in measure.children().filter(Node::is_element) {
            let name = node.tag_name().name();
            if let Some(value) = child(node, "divisions").and_then(text_of)
                && name == "attributes"
                && let Ok(value) = value.parse::<f64>()
                && value >= 1.
            {
                self.divisions = value;
            }
            let len = match name {
                "note" if child(node, "grace").is_some() => 0,
                "note" | "backup" | "forward" => self.units(node, "duration").max(0),
                _ => 0,
            };
            let chord = name == "note" && child(node, "chord").is_some();
            let start = if chord { last } else { at };
            all.push(Placed {
                node,
                at: start,
                len,
                offset: self.units(node, "offset"),
            });
            match name {
                "backup" => at = (at - len).max(0),
                "note" if chord => {}
                "note" | "forward" => {
                    last = at;
                    at += len;
                }
                _ => {}
            }
            end = end.max(at);
        }
        (all, end)
    }
}

// --- Marks ---

/// Whether a direction or sound is about the whole score, which is written
/// over its first part only: tempo, rehearsal marks and jumps.
fn is_system_mark(node: Node) -> bool {
    if !matches!(node.tag_name().name(), "direction" | "sound") {
        return false;
    }
    node.descendants().any(|n| match n.tag_name().name() {
        "metronome" | "rehearsal" | "segno" | "coda" => true,
        "sound" => [
            "tempo", "dacapo", "dalsegno", "segno", "coda", "tocoda", "fine",
        ]
        .iter()
        .any(|name| n.attribute(*name).is_some()),
        "direction" => n.attribute("system").is_some_and(|s| s != "none"),
        _ => false,
    })
}

/// What an element says, without where it is drawn or whose it is.
fn meaning(node: Node) -> String {
    const PLACE: [&str; 14] = [
        "placement",
        // "only-top" on the first part's copy, "also-top" on the others.
        "system",
        "default-x",
        "default-y",
        "relative-x",
        "relative-y",
        "id",
        "number",
        "color",
        "halign",
        "valign",
        "justify",
        "print-object",
        "space",
    ];
    let mut out = String::new();
    for n in node.descendants() {
        if n.is_element() {
            let name = n.tag_name().name();
            if n != node && matches!(name, "voice" | "staff") {
                continue;
            }
            out.push('<');
            out.push_str(name);
            for a in n.attributes().filter(|a| !PLACE.contains(&a.name())) {
                out.push_str(&format!(" {}={:?}", a.name(), a.value()));
            }
        } else if let Some(text) = n.text().filter(|t| !t.trim().is_empty()) {
            let owner = n.parent().map_or("", |p| p.tag_name().name());
            if !matches!(owner, "voice" | "staff") {
                out.push('>');
                out.push_str(text.trim());
            }
        }
    }
    out
}

/// How to copy a mark to another part.
#[derive(Clone, Copy, Default)]
struct MarkStyle {
    /// Its distance from where it is written.
    offset: i64,
    voice: Option<&'static str>,
    /// Added to the numbers that pair the ends of slurs, wedges and the like.
    spanners: u32,
    /// A second copy, which must not repeat ids.
    again: bool,
}

/// Elements whose `number` pairs a start with a stop.
const SPANNERS: [&str; 7] = [
    "slur",
    "wedge",
    "glissando",
    "slide",
    "dashes",
    "bracket",
    "octave-shift",
];

impl Doc<'_, '_> {
    /// Edits that make a copy safe beside another voice or the original.
    fn separate(&self, edits: &mut Edits, node: Node, spanners: u32, again: bool) {
        if spanners == 0 && !again {
            return;
        }
        for n in node.descendants().filter(Node::is_element) {
            if again && let Some(id) = n.attribute_node("id") {
                edits.replace(id.range(), "");
            }
            if spanners > 0 && SPANNERS.contains(&n.tag_name().name()) {
                let number = n.attribute("number").and_then(|v| v.parse().ok());
                let number = number.unwrap_or(1u32).saturating_add(spanners);
                edits.set_attribute(n, "number", &number.to_string());
            }
        }
    }

    /// A direction, chord symbol or other mark for a one-staff part.
    fn mark(&self, node: Node, style: MarkStyle) -> String {
        let mut edits = self.edits();
        self.separate(&mut edits, node, style.spanners, style.again);
        let end = content(self.text, node).end;
        let before = |names: &[&str]| {
            node.children()
                .find(|c| names.contains(&c.tag_name().name()))
                .map_or(end, |c| c.range().start)
        };
        let (offset, voice) = match node.tag_name().name() {
            "direction" => (
                Some(before(&[
                    "offset",
                    "footnote",
                    "level",
                    "voice",
                    "staff",
                    "sound",
                    "listening",
                ])),
                Some(before(&["voice", "staff", "sound", "listening"])),
            ),
            "harmony" => (
                Some(before(&["offset", "footnote", "level", "staff"])),
                None,
            ),
            _ => (None, None),
        };
        if let Some(at) = offset {
            for name in ["offset", "voice", "staff"] {
                for old in elements_named(node, name) {
                    edits.replace(old.range(), "");
                }
            }
            if style.offset != 0 {
                edits.insert(at, self.element("offset", style.offset));
            }
        }
        if let (Some(at), Some(voice)) = (voice, style.voice) {
            edits.insert(at, self.element("voice", voice));
        }
        edits.apply(node.range())
    }
}

fn elements_named<'a, 'i: 'a>(
    node: Node<'a, 'i>,
    name: &str,
) -> impl Iterator<Item = Node<'a, 'i>> {
    node.children().filter(move |c| c.has_tag_name(name))
}

// --- One part ---

fn extract(doc: &Doc, id: &str) -> Result<(String, String), String> {
    let parts: Vec<_> = elements(doc.root, "part").collect();
    let of = |p: &Node| p.attribute("id").unwrap_or_default() == id;
    let place = parts
        .iter()
        .position(of)
        .ok_or("The score no longer has this part")?;
    let mut edits = doc.edits();
    // A damaged file may give a part in two pieces; both are its music.
    for other in parts.iter().filter(|p| !of(p)) {
        edits.remove(*other);
    }
    for entry in child(doc.root, "part-list")
        .iter()
        .flat_map(|l| l.children())
    {
        let other = entry.has_tag_name("score-part") && entry.attribute("id") != Some(id);
        if other || entry.has_tag_name("part-group") {
            edits.remove(entry);
        }
    }
    // Page and system breaks are for the full score.
    for print in elements(parts[place], "measure").flat_map(|m| elements(m, "print")) {
        edits.remove(print);
    }
    if place > 0 {
        carry_marks(doc, parts[0], parts[place], &mut edits)?;
    }
    let name = doc.part_name(id).as_deref().and_then(slug);
    let suffix = name.unwrap_or_else(|| format!("part-{}", place + 1));
    Ok((suffix, edits.apply(0..doc.text.len())))
}

/// Give `part` the tempo and rehearsal marks written over the `top` part.
fn carry_marks(doc: &Doc, top: Node, part: Node, edits: &mut Edits) -> Result<(), String> {
    let unit = common_unit([top, part])?;
    let (mut above, mut own) = (Clock::new(unit), Clock::new(unit));
    for (from, to) in elements(top, "measure").zip(elements(part, "measure")) {
        let (source, _) = above.measure(from);
        let (target, _) = own.measure(to);
        let known: HashSet<_> = target
            .iter()
            .filter(|p| is_system_mark(p.node))
            .map(|p| (p.at, meaning(p.node)))
            .collect();
        // Where a mark can go: before a note of the first voice.
        let line = target
            .iter()
            .take_while(|p| !p.node.has_tag_name("backup"))
            .filter(|p| p.node.has_tag_name("note") && child(p.node, "chord").is_none());
        let line: Vec<_> = line.map(|p| (p.at, p.node.range().start)).collect();
        let mut loose = String::new();
        for mark in source.iter().filter(|p| is_system_mark(p.node)) {
            if known.contains(&(mark.at, meaning(mark.node))) {
                continue;
            }
            let spot = line
                .partition_point(|(at, _)| *at <= mark.at)
                .checked_sub(1);
            // With grace notes several share a time; go before them all.
            let spot = spot.map(|i| line[line.partition_point(|(at, _)| *at < line[i].0)]);
            let distance = mark.at - spot.map_or(0, |(at, _)| at) + mark.offset;
            let offset = distance as f64 * own.divisions / unit as f64;
            let style = MarkStyle {
                offset: offset.round() as i64,
                ..Default::default()
            };
            let copy = doc.mark(mark.node, style);
            match spot {
                Some((_, at)) => edits.insert(at, copy),
                None => loose.push_str(&copy),
            }
        }
        if !loose.is_empty() {
            let inside = content(doc.text, to);
            match tag(doc.text, to).end == to.range().end {
                true => edits.set_content(to, &loose),
                false => edits.insert(inside.end, loose),
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
