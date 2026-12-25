//! SATB between two staves and four.
//!
//! Closed scores come as two parts of one staff or one part of two; either
//! way the voices of a staff are taken apart here. Where only one voice is
//! written, its chords are split and its single notes sung by both. Imploding
//! always makes two parts, with the upper voice first on each staff.
//!
//! What both voices share, such as words and rests, is written once in a
//! closed score. Imploding hides or drops the second copy and exploding
//! brings it back.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use roxmltree::{Node, NodeId};

use super::transpose::{accidental, key_alter};
use super::{
    Clock, Doc, MarkStyle, Placed, TOO_LARGE, child, common_unit, elements, is_system_mark,
    meaning, text_of,
};
use crate::score::MAX_SOURCE_BYTES;

const NAMES: [&str; 4] = ["Soprano", "Alto", "Tenor", "Bass"];
/// Voice numbers by staff side: upper voices are odd, lower ones even.
const UPPER: [&str; 4] = ["1", "3", "5", "7"];
const LOWER: [&str; 4] = ["2", "4", "6", "8"];
/// Moves the lower voice's slurs clear of the upper's.
const LOWER_SPANNERS: u32 = 3;

// --- Reading ---

/// Notes that start together, or a rest.
#[derive(Clone)]
struct Event<'a, 'i> {
    at: i64,
    len: i64,
    /// A chord, its first note first; empty for grace notes alone.
    notes: Vec<Node<'a, 'i>>,
    /// Chords of grace notes before it.
    grace: Vec<Vec<Node<'a, 'i>>>,
}

type Layers<'a, 'i> = BTreeMap<(u32, String), Vec<Event<'a, 'i>>>;

struct Bar<'a, 'i> {
    measure: Node<'a, 'i>,
    /// By staff and voice.
    layers: Layers<'a, 'i>,
    marks: Vec<Placed<'a, 'i>>,
    attributes: Vec<Placed<'a, 'i>>,
    barlines: Vec<Placed<'a, 'i>>,
    len: i64,
}

fn staff_of(node: Node) -> u32 {
    let staff = child(node, "staff").and_then(text_of);
    staff.and_then(|t| t.parse().ok()).unwrap_or(1)
}

fn number_of<'a>(measure: Node<'a, '_>) -> &'a str {
    measure.attribute("number").unwrap_or("?")
}

fn is_rest(note: Node) -> bool {
    child(note, "rest").is_some()
}

fn is_hidden_rest(event: &Event) -> bool {
    let first = event.notes.first();
    first.is_some_and(|n| is_rest(*n) && n.attribute("print-object") == Some("no"))
}

fn bars<'a, 'i>(part: Node<'a, 'i>, unit: i64) -> Result<Vec<Bar<'a, 'i>>, String> {
    let mut clock = Clock::new(unit);
    elements(part, "measure")
        .map(|measure| bar(measure, &mut clock))
        .collect()
}

fn bar<'a, 'i>(measure: Node<'a, 'i>, clock: &mut Clock) -> Result<Bar<'a, 'i>, String> {
    let (placed, len) = clock.measure(measure);
    let mut bar = Bar {
        measure,
        layers: BTreeMap::new(),
        marks: Vec::new(),
        attributes: Vec::new(),
        barlines: Vec::new(),
        len,
    };
    let mut grace: BTreeMap<(u32, String), Vec<Vec<Node>>> = BTreeMap::new();
    let mut last: Option<((u32, String), bool)> = None;
    let mut end = 0;
    for item in placed {
        let node = item.node;
        match node.tag_name().name() {
            "note" => {
                let is_grace = child(node, "grace").is_some();
                if child(node, "chord").is_some()
                    && let Some((key, was_grace)) = &last
                {
                    if child(node, "staff").is_some() && staff_of(node) != key.0 {
                        let number = number_of(measure);
                        return Err(format!("Measure {number}: a chord spans both staves"));
                    }
                    let chord = match was_grace {
                        true => grace.get_mut(key).and_then(|g| g.last_mut()),
                        false => bar
                            .layers
                            .get_mut(key)
                            .and_then(|e| e.last_mut())
                            .map(|e| &mut e.notes),
                    };
                    if let Some(chord) = chord {
                        chord.push(node);
                    }
                    continue;
                }
                let voice = child(node, "voice").and_then(text_of);
                let key = (staff_of(node), voice.unwrap_or_else(|| "1".into()));
                last = Some((key.clone(), is_grace));
                if is_grace {
                    grace.entry(key).or_default().push(vec![node]);
                    continue;
                }
                let grace = grace.remove(&key).unwrap_or_default();
                end = item.at + item.len;
                bar.layers.entry(key).or_default().push(Event {
                    at: item.at,
                    len: item.len,
                    notes: vec![node],
                    grace,
                });
            }
            "attributes" => bar.attributes.push(item),
            "barline" => bar.barlines.push(item),
            // Breaks are for the layout this no longer has.
            "backup" | "forward" | "print" => {}
            _ => bar.marks.push(item),
        }
    }
    for (key, grace) in grace {
        let layer = bar.layers.entry(key).or_default();
        let at = layer.last().map_or(end, |e| e.at + e.len);
        layer.push(Event {
            at,
            len: 0,
            notes: Vec::new(),
            grace,
        });
    }
    for layer in bar.layers.values_mut() {
        layer.sort_by_key(|e| e.at);
    }
    Ok(bar)
}

/// The numeric sense of a voice name, for order and side.
fn voice_number(voice: &str) -> u32 {
    voice.parse().unwrap_or(u32::MAX)
}

fn semitones(note: Node) -> i32 {
    let get = |name| child(child(note, "pitch")?, name).and_then(text_of);
    let step = match get("step").as_deref() {
        Some("C") => 0,
        Some("D") => 2,
        Some("E") => 4,
        Some("F") => 5,
        Some("G") => 7,
        Some("A") => 9,
        Some("B") => 11,
        _ => return 0,
    };
    let alter: f64 = get("alter").and_then(|a| a.parse().ok()).unwrap_or(0.);
    let octave: i32 = get("octave").and_then(|o| o.parse().ok()).unwrap_or(4);
    octave.clamp(-9, 99) * 12 + step + alter.clamp(-99., 99.) as i32
}

/// The voices of one staff, upper and lower, each side's main voice first.
fn sides(bars: &[Bar], staff: u32) -> [Vec<String>; 2] {
    let found: BTreeSet<(u32, String)> = bars
        .iter()
        .flat_map(|b| b.layers.keys())
        .filter(|(s, _)| *s == staff)
        .map(|(_, voice)| (voice_number(voice), voice.clone()))
        .collect();
    let voices: Vec<_> = found.into_iter().collect();
    let odd = |number: u32| number % 2 == 1;
    let mut sides = [Vec::new(), Vec::new()];
    // Most programs number upper voices 1, 3 and lower ones 2, 4.
    let usual = voices.len() < 2
        || voices.iter().any(|(n, _)| odd(*n)) && voices.iter().any(|(n, _)| !odd(*n));
    if voices.len() == 2 && !(odd(voices[0].0) && usual) {
        let swap = is_higher(bars, staff, &voices[1].1, &voices[0].1);
        sides[usize::from(swap)].push(voices[0].1.clone());
        sides[usize::from(!swap)].push(voices[1].1.clone());
        return sides;
    }
    for (rank, (number, voice)) in voices.iter().enumerate() {
        let lower = match voices.len() {
            1 => false,
            _ if usual => !odd(*number),
            _ => rank % 2 == 1,
        };
        sides[usize::from(lower)].push(voice.clone());
    }
    sides
}

/// Whether voice `a` lies above `b` where both sing.
fn is_higher(bars: &[Bar], staff: u32, a: &str, b: &str) -> bool {
    let mean = |bar: &Bar, voice: &str| {
        let layer = bar.layers.get(&(staff, voice.to_owned()))?;
        let notes = layer.iter().flat_map(|e| &e.notes);
        let pitches: Vec<_> = notes
            .filter(|n| !is_rest(**n))
            .map(|n| semitones(*n))
            .collect();
        (!pitches.is_empty())
            .then(|| pitches.iter().map(|p| f64::from(*p)).sum::<f64>() / pitches.len() as f64)
    };
    let gap = |bar| Some(mean(bar, a)? - mean(bar, b)?);
    bars.iter().filter_map(gap).sum::<f64>() > 0.
}

// --- Accidentals ---

/// Whether an attribute says a key or clef is for another staff.
fn is_for(node: Node, staff: u32) -> bool {
    let number = node.attribute("number");
    number.is_none_or(|n| n.trim().parse() == Ok(staff))
}

/// The key changes of a measure on one of its staves.
fn keys<'a, 'i>(bar: &Bar<'a, 'i>, staff: u32) -> Vec<(i64, Node<'a, 'i>)> {
    let mut all = Vec::new();
    for item in &bar.attributes {
        let keys = item.node.children().filter(|n| n.has_tag_name("key"));
        all.extend(keys.filter(|k| is_for(*k, staff)).map(|k| (item.at, k)));
    }
    all
}

/// The notes of an event with their order in time: grace notes come one
/// after the other before it.
fn timed<'a, 'i>(
    at: i64,
    notes: &[Node<'a, 'i>],
    grace: &[Vec<Node<'a, 'i>>],
) -> Vec<((i64, usize), Node<'a, 'i>)> {
    let before = grace.iter().enumerate();
    let mut all: Vec<_> = before
        .flat_map(|(i, chord)| chord.iter().map(move |n| ((at, i), *n)))
        .collect();
    all.extend(notes.iter().map(|n| ((at, usize::MAX), *n)));
    all
}

/// Reads a staff measure by measure for which notes need an accidental.
#[derive(Default)]
struct Signs {
    /// Alterations the key gives, by step.
    key: HashMap<String, f64>,
}

impl Signs {
    fn set_key(&mut self, key: Node) {
        self.key.clear();
        if let Some(fifths) = child(key, "fifths").and_then(text_of) {
            let fifths = fifths.parse().unwrap_or(0);
            for step in ["C", "D", "E", "F", "G", "A", "B"] {
                let alter = key_alter(fifths, step);
                self.key.insert(step.into(), f64::from(alter));
            }
            return;
        }
        let mut step = None;
        for node in key.children() {
            match node.tag_name().name() {
                "key-step" => step = text_of(node),
                "key-alter" => {
                    let alter = text_of(node).and_then(|a| a.parse().ok());
                    if let Some((step, alter)) = step.take().zip(alter) {
                        self.key.insert(step, alter);
                    }
                }
                _ => {}
            }
        }
    }

    /// The notes of a measure that would be misread without an accidental.
    /// One is enough for a pitch that several voices start together.
    fn measure(
        &mut self,
        keys: &[(i64, Node)],
        mut notes: Vec<((i64, usize), Node)>,
    ) -> HashSet<NodeId> {
        notes.sort_by_key(|(at, _)| *at);
        let mut keys = keys.iter().peekable();
        // What was last printed on each line, and `None` where two voices
        // disagreed. The key counts for the others.
        let mut lines: HashMap<(String, String), Option<f64>> = HashMap::new();
        let mut needed = HashSet::new();
        for together in notes.chunk_by(|a, b| a.0 == b.0) {
            while let Some((_, key)) = keys.next_if(|(at, _)| *at <= together[0].0.0) {
                self.set_key(*key);
                lines.clear();
            }
            let mut sung: Vec<((String, String), f64, bool)> = Vec::new();
            let mut after = Vec::new();
            for (_, note) in together {
                if let Some((line, alter)) = printed_pitch(*note) {
                    sung.push((line, alter, is_held(*note)));
                    after.push(*note);
                }
            }
            for (index, (line, alter, held)) in sung.iter().enumerate() {
                if *held {
                    continue;
                }
                let differs = sung.iter().any(|(l, a, _)| l == line && a != alter);
                let said = sung[..index]
                    .iter()
                    .any(|(l, a, held)| !held && l == line && a == alter);
                let known = match lines.get(line) {
                    Some(last) => *last,
                    None => Some(self.key.get(&line.0).copied().unwrap_or(0.)),
                };
                if !said && (differs || known != Some(*alter)) {
                    needed.insert(after[index].id());
                }
            }
            for (line, alter, _) in sung.iter().filter(|(_, _, held)| !held) {
                let differs = sung.iter().any(|(l, a, _)| l == line && a != alter);
                lines.insert(line.clone(), (!differs).then_some(*alter));
            }
        }
        for (_, key) in keys {
            self.set_key(*key);
        }
        needed
    }
}

/// A note's step and octave, and its alteration, unless it is not shown.
fn printed_pitch(note: Node) -> Option<((String, String), f64)> {
    if note.attribute("print-object") == Some("no") {
        return None;
    }
    let pitch = child(note, "pitch")?;
    let get = |name| child(pitch, name).and_then(text_of);
    let alter = get("alter").and_then(|a| a.parse::<f64>().ok());
    let alter = alter.filter(|a| a.is_finite()).unwrap_or(0.);
    Some(((get("step")?, get("octave")?), alter))
}

/// Whether a tie leads to the note, which then needs no accidental.
fn is_held(note: Node) -> bool {
    let stops = |n: Node| n.attribute("type") == Some("stop");
    let tied = elements(note, "notations").flat_map(|n| elements(n, "tied"));
    elements(note, "tie").chain(tied).any(stops)
}

/// The notes that need an accidental where they are now: on one staff, or
/// in a whole part of one staff.
fn signed(bars: &[Bar], staff: Option<u32>) -> HashSet<NodeId> {
    let mut signs = Signs::default();
    let mut all = HashSet::new();
    for bar in bars {
        let layers = bar.layers.iter();
        let events = layers
            .filter(|((s, _), _)| staff.is_none_or(|staff| *s == staff))
            .flat_map(|(_, events)| events);
        let notes = events.flat_map(|e| timed(e.at, &e.notes, &e.grace));
        all.extend(signs.measure(&keys(bar, staff.unwrap_or(1)), notes.collect()));
    }
    all
}

/// Whether an accidental is there as a reminder or by the editor's choice.
fn is_courtesy(accidental: Node) -> bool {
    ["cautionary", "editorial", "parentheses", "bracket"]
        .iter()
        .any(|name| accidental.attribute(*name) == Some("yes"))
}

// --- Writing ---

/// An event as one of the new voices has it.
struct Sung<'a, 'i> {
    at: i64,
    len: i64,
    notes: Vec<Node<'a, 'i>>,
    /// The note that carried the beams and words of the chord it is from.
    head: Option<Node<'a, 'i>>,
    grace: Vec<Vec<Node<'a, 'i>>>,
    /// Added to the verse numbers of its own words.
    verses: i64,
    /// A note to take the words from, and what to add to their verses.
    words: Option<(Node<'a, 'i>, i64)>,
    /// Leave its words out.
    mute: bool,
    /// Do not print the rest.
    hide: bool,
    /// Also written elsewhere.
    again: bool,
}

impl<'a, 'i> Sung<'a, 'i> {
    fn whole(event: &Event<'a, 'i>, verses: i64) -> Self {
        Self {
            at: event.at,
            len: event.len,
            head: event.notes.first().copied(),
            notes: event.notes.clone(),
            grace: event.grace.clone(),
            verses,
            words: None,
            mute: false,
            hide: false,
            again: false,
        }
    }

    /// One voice's share of an event written for both.
    fn half(event: &Event<'a, 'i>, lower: bool, verses: i64) -> Self {
        Self {
            notes: half(&event.notes, lower),
            grace: event.grace.iter().map(|g| half(g, lower)).collect(),
            // The upper voice keeps the ids of what both sing.
            again: lower,
            ..Self::whole(event, verses)
        }
    }

    /// The note its own words are on.
    fn lyric_note(&self) -> Option<Node<'a, 'i>> {
        let mut own = self.notes.iter().copied().chain(self.head);
        own.find(|n| child(*n, "lyric").is_some())
            .filter(|_| !self.mute)
    }
}

/// The highest note for the upper voice and the others for the lower; a
/// single note for both.
fn half<'a, 'i>(notes: &[Node<'a, 'i>], lower: bool) -> Vec<Node<'a, 'i>> {
    if notes.len() < 2 {
        return notes.to_vec();
    }
    let top = (0..notes.len())
        .max_by_key(|i| semitones(notes[*i]))
        .unwrap_or(0);
    let keep = |i: &usize| (*i == top) != lower;
    (0..notes.len()).filter(keep).map(|i| notes[i]).collect()
}

/// How a voice is written on its new staff.
#[derive(Clone, Copy)]
struct VoiceStyle {
    voice: &'static str,
    stem: Option<&'static str>,
    spanners: u32,
}

struct Layer<'a, 'i> {
    style: VoiceStyle,
    events: Vec<Sung<'a, 'i>>,
}

/// A mark with the way to copy it.
type Mark<'a, 'i> = (Placed<'a, 'i>, MarkStyle);

/// Everything in one measure of a new part.
struct NewBar<'a, 'i> {
    measure: Node<'a, 'i>,
    layers: Vec<Layer<'a, 'i>>,
    marks: Vec<Mark<'a, 'i>>,
    /// Rendered attributes and when they apply.
    attributes: Vec<(i64, String)>,
    keys: Vec<(i64, Node<'a, 'i>)>,
    barlines: Vec<Placed<'a, 'i>>,
    len: i64,
    again: bool,
}

/// What a part's `<attributes>` become.
#[derive(Clone, Copy)]
struct Setup {
    staff: u32,
    unit: i64,
    /// In place of the clefs of the source: sign, line and octave change.
    clef: Option<(&'static str, u32, i32)>,
    again: bool,
}

/// The place of a child in its parent, by the schema's sequence.
fn rank(order: &[&[&str]], name: &str) -> usize {
    let at = order.iter().position(|names| names.contains(&name));
    at.unwrap_or(order.len())
}

const NOTE_ORDER: [&[&str]; 21] = [
    &["grace"],
    &["cue"],
    &["chord"],
    &["pitch", "unpitched", "rest"],
    &["duration"],
    &["tie"],
    &["footnote"],
    &["level"],
    &["voice"],
    &["type"],
    &["dot"],
    &["accidental"],
    &["time-modification"],
    &["stem"],
    &["notehead"],
    &["notehead-text"],
    &["beam"],
    &["notations"],
    &["lyric"],
    &["play"],
    &["listen"],
];

const ATTRIBUTE_ORDER: [&[&str]; 10] = [
    &["footnote"],
    &["level"],
    &["divisions"],
    &["key"],
    &["time"],
    &["clef"],
    &["staff-details"],
    &["transpose", "for-part"],
    &["directive"],
    &["measure-style"],
];

fn in_order(order: &[&[&str]], mut items: Vec<(&str, String)>) -> String {
    items.sort_by_key(|(name, _)| rank(order, name));
    items.into_iter().map(|(_, markup)| markup).collect()
}

struct Writer<'d, 'a, 'i> {
    doc: &'d Doc<'a, 'i>,
    out: String,
    at: i64,
    signs: Signs,
    /// Notes that needed an accidental where they come from.
    before: &'d HashSet<NodeId>,
    /// Notes that need one here.
    needed: HashSet<NodeId>,
}

impl Writer<'_, '_, '_> {
    fn move_to(&mut self, at: i64) {
        let distance = at - self.at;
        if distance != 0 {
            let name = if distance > 0 { "forward" } else { "backup" };
            let length = self.doc.element("duration", distance.abs());
            self.out.push_str(&self.doc.element(name, length));
            self.at = at;
        }
    }

    fn sign(&self, note: Node) -> Sign {
        match (
            self.needed.contains(&note.id()),
            self.before.contains(&note.id()),
        ) {
            (true, _) => Sign::Needed,
            (false, true) => Sign::Obsolete,
            (false, false) => Sign::AsWritten,
        }
    }

    fn event(&mut self, event: &Sung, style: VoiceStyle) {
        self.move_to(event.at);
        for chord in &event.grace {
            for (index, note) in chord.iter().enumerate() {
                let written = Written {
                    chord: index > 0,
                    sign: self.sign(*note),
                    ..Written::plain(event)
                };
                let markup = self.doc.note(*note, &written, style);
                self.out.push_str(&markup);
            }
        }
        for (index, note) in event.notes.iter().enumerate() {
            let first = index == 0;
            let written = Written {
                chord: !first,
                sign: self.sign(*note),
                len: Some(event.len),
                borrow: event.head.filter(|h| first && h != note),
                words: event.words.filter(|_| first),
                ..Written::plain(event)
            };
            let markup = self.doc.note(*note, &written, style);
            self.out.push_str(&markup);
        }
        self.at = event.at + event.len;
    }

    fn bar(&mut self, bar: &NewBar) -> Result<(), String> {
        let doc = self.doc;
        self.at = 0;
        let events = bar.layers.iter().flat_map(|l| &l.events);
        let notes = events.flat_map(|e| timed(e.at, &e.notes, &e.grace));
        self.needed = self.signs.measure(&bar.keys, notes.collect());
        let without: &[&str] = if bar.again {
            &["width", "id"]
        } else {
            &["width"]
        };
        self.out.push_str(&format!(
            "<{}{}>",
            doc.name("measure"),
            doc.attributes(bar.measure, without)
        ));
        let barline = |place: &Placed| {
            let style = MarkStyle {
                again: bar.again,
                ..Default::default()
            };
            doc.mark(place.node, style)
        };
        let at_end = |p: &Placed| match p.node.attribute("location") {
            Some("left") => false,
            Some("middle") => p.at >= bar.len,
            _ => true,
        };
        let is_left = |p: &Placed| p.node.attribute("location") == Some("left");
        for left in bar.barlines.iter().filter(|p| is_left(p)) {
            self.out.push_str(&barline(left));
        }
        // Marks go between the notes of the first voice, at a distance where
        // it holds one. It may back up, so the times are sorted.
        let first = bar.layers.first();
        let events = || first.iter().flat_map(|l| &l.events);
        let mut stops: Vec<i64> = events()
            .flat_map(|e| [e.at, e.at + e.len])
            .chain([0])
            .collect();
        stops.sort_unstable();
        let mut between: Vec<(i64, String)> = bar.attributes.clone();
        for (mark, style) in &bar.marks {
            let movable = matches!(mark.node.tag_name().name(), "direction" | "harmony");
            let stop = stops[stops.partition_point(|s| *s <= mark.at).saturating_sub(1)];
            let at = if movable { stop } else { mark.at };
            let style = MarkStyle {
                offset: mark.at - at + mark.offset,
                ..*style
            };
            between.push((at, doc.mark(mark.node, style)));
        }
        for middle in bar.barlines.iter().filter(|p| !is_left(p) && !at_end(p)) {
            between.push((middle.at, barline(middle)));
        }
        between.sort_by_key(|(at, _)| *at);
        let mut between = between.into_iter().peekable();
        for layer in &bar.layers[..bar.layers.len().min(1)] {
            for event in &layer.events {
                while let Some((at, markup)) = between.next_if(|(at, _)| *at <= event.at) {
                    self.move_to(at);
                    self.out.push_str(&markup);
                }
                self.event(event, layer.style);
            }
        }
        for (at, markup) in between {
            self.move_to(at);
            self.out.push_str(&markup);
        }
        if bar.layers.iter().all(|l| l.events.is_empty()) {
            if bar.len > 0 {
                self.move_to(0);
                let rest = doc.tag("rest", " measure=\"yes\"", "");
                let length = doc.element("duration", bar.len);
                let voice = doc.element("voice", "1");
                self.out
                    .push_str(&doc.element("note", rest + &length + &voice));
                self.at = bar.len;
            }
        } else {
            for layer in bar.layers.iter().skip(1).filter(|l| !l.events.is_empty()) {
                self.move_to(0);
                for event in &layer.events {
                    self.event(event, layer.style);
                }
            }
            self.move_to(self.at.max(bar.len));
        }
        for right in bar.barlines.iter().filter(|p| at_end(p)) {
            self.out.push_str(&barline(right));
        }
        self.out.push_str(&format!("</{}>\n", doc.name("measure")));
        if self.out.len() as u64 > MAX_SOURCE_BYTES {
            return Err(TOO_LARGE.into());
        }
        Ok(())
    }
}

/// What becomes of a note's accidental on its new staff.
#[derive(Clone, Copy)]
enum Sign {
    Needed,
    /// Only the notes it shared a staff with called for it.
    Obsolete,
    AsWritten,
}

/// What is particular about one written note.
struct Written<'a, 'i> {
    chord: bool,
    /// `None` for a grace note.
    len: Option<i64>,
    borrow: Option<Node<'a, 'i>>,
    /// Added to the verse numbers of its own and borrowed words.
    verses: i64,
    /// Another voice's words, with their own shift.
    words: Option<(Node<'a, 'i>, i64)>,
    sign: Sign,
    mute: bool,
    hide: bool,
    again: bool,
}

impl Written<'_, '_> {
    fn plain(event: &Sung) -> Self {
        Self {
            chord: false,
            len: None,
            borrow: None,
            verses: event.verses,
            words: None,
            sign: Sign::AsWritten,
            mute: event.mute,
            hide: event.hide,
            again: event.again,
        }
    }
}

impl Doc<'_, '_> {
    /// `node` as it is, but safe beside another voice or the original.
    fn copy(&self, node: Node, spanners: u32, again: bool) -> String {
        let mut edits = self.edits();
        self.separate(&mut edits, node, spanners, again);
        edits.apply(node.range())
    }

    fn note(&self, note: Node, written: &Written, style: VoiceStyle) -> String {
        let mut items: Vec<(&str, String)> = Vec::new();
        for node in note.children().filter(Node::is_element) {
            match node.tag_name().name() {
                "chord" | "duration" | "voice" | "staff" | "instrument" => {}
                "stem" if text_of(node).as_deref() != Some("none") => {}
                "lyric" if written.mute => {}
                "lyric" => items.push(("lyric", self.lyric(node, written.verses, written.again))),
                "accidental" if matches!(written.sign, Sign::Obsolete) && !is_courtesy(node) => {}
                name => items.push((name, self.copy(node, style.spanners, written.again))),
            }
        }
        let has = |items: &[(&str, String)], name| items.iter().any(|(n, _)| *n == name);
        if matches!(written.sign, Sign::Needed)
            && !has(&items, "accidental")
            && let Some((_, alter)) = printed_pitch(note)
            && let Some(name) = accidental(alter)
        {
            items.push(("accidental", self.element("accidental", name)));
        }
        if let Some(head) = written.borrow {
            if !has(&items, "beam") {
                let beams = elements(head, "beam");
                items.extend(beams.map(|b| ("beam", self.copy(b, 0, true))));
            }
            items.extend(self.borrowed_notations(note, head, style));
        }
        let own = written.borrow.map(|head| (head, written.verses));
        for (from, verses) in own.into_iter().chain(written.words) {
            if !written.mute && !has(&items, "lyric") {
                let lyrics = elements(from, "lyric");
                items.extend(lyrics.map(|l| ("lyric", self.lyric(l, verses, true))));
            }
        }
        if written.chord {
            items.push(("chord", self.tag("chord", "", "")));
        }
        if let Some(len) = written.len {
            items.push(("duration", self.element("duration", len)));
        }
        items.push(("voice", self.element("voice", style.voice)));
        if let Some(stem) = style.stem
            && !is_rest(note)
            && !has(&items, "stem")
        {
            items.push(("stem", self.element("stem", stem)));
        }
        // Positions were for the other staff.
        let mut without = vec!["default-x", "default-y", "relative-x", "relative-y"];
        if written.again {
            without.push("id");
        }
        if written.hide {
            without.push("print-object");
        }
        let mut attributes = self.attributes(note, &without);
        if written.hide {
            attributes.push_str(" print-object=\"no\"");
        }
        self.tag("note", &attributes, &in_order(&NOTE_ORDER, items)) + "\n"
    }

    /// The chord's slurs, tuplets and articulations, which are on its first
    /// note only. Ties are each note's own.
    fn borrowed_notations(
        &self,
        note: Node,
        head: Node,
        style: VoiceStyle,
    ) -> Option<(&'static str, String)> {
        fn marks<'a, 'i: 'a>(note: Node<'a, 'i>) -> impl Iterator<Item = Node<'a, 'i>> {
            elements(note, "notations").flat_map(|n| n.children().filter(Node::is_element))
        }
        let own: HashSet<String> = marks(note).map(meaning).collect();
        let borrowed: String = marks(head)
            .filter(|m| !m.has_tag_name("tied") && !own.contains(&meaning(*m)))
            .map(|m| self.copy(m, style.spanners, true))
            .collect();
        (!borrowed.is_empty()).then(|| ("notations", self.element("notations", borrowed)))
    }

    fn lyric(&self, lyric: Node, shift: i64, again: bool) -> String {
        let mut edits = self.edits();
        self.separate(&mut edits, lyric, 0, again);
        let number = lyric
            .attribute("number")
            .map_or(Some(1), |n| n.parse::<i64>().ok());
        if shift != 0
            && let Some(number) = number
        {
            let number = number.saturating_add(shift).max(1);
            edits.set_attribute(lyric, "number", &number.to_string());
        }
        edits.apply(lyric.range())
    }

    /// The `<attributes>` for a one-staff part. The first gets the divisions
    /// and the clef; the others are dropped when nothing is left.
    fn part_attributes(&self, node: Option<Node>, first: bool, setup: Setup) -> Option<String> {
        let mut items: Vec<(&str, String)> = Vec::new();
        for item in node
            .iter()
            .flat_map(|n| n.children())
            .filter(Node::is_element)
        {
            let name = item.tag_name().name();
            if matches!(name, "divisions" | "staves" | "part-symbol" | "instruments")
                || name == "clef" && setup.clef.is_some()
            {
                continue;
            }
            if !is_for(item, setup.staff) {
                continue;
            }
            let staff = item.attribute_node("number");
            let mut edits = self.edits();
            self.separate(&mut edits, item, 0, setup.again);
            if let Some(staff) = staff {
                edits.replace(staff.range(), "");
            }
            items.push((name, edits.apply(item.range())));
        }
        if first {
            items.push(("divisions", self.element("divisions", setup.unit)));
            if let Some((sign, line, octave)) = setup.clef {
                let mut clef = self.element("sign", sign) + &self.element("line", line);
                if octave != 0 {
                    clef += &self.element("clef-octave-change", octave);
                }
                items.push(("clef", self.element("clef", clef)));
            }
        }
        let body = in_order(&ATTRIBUTE_ORDER, items);
        (!body.is_empty()).then(|| self.element("attributes", body) + "\n")
    }

    fn all_attributes(&self, bar: &Bar, first: bool, setup: Setup) -> Vec<(i64, String)> {
        let mut out = Vec::new();
        let mut rest = bar.attributes.as_slice();
        if first {
            let head = rest.first().filter(|p| p.at == 0).map(|p| p.node);
            rest = &rest[usize::from(head.is_some())..];
            out.extend(self.part_attributes(head, true, setup).map(|a| (0, a)));
        }
        for item in rest {
            let markup = self.part_attributes(Some(item.node), false, setup);
            out.extend(markup.map(|a| (item.at, a)));
        }
        out
    }

    fn write_part<'a, 'i: 'a>(
        &self,
        id: &str,
        before: &HashSet<NodeId>,
        bars: impl Iterator<Item = NewBar<'a, 'i>>,
    ) -> Result<String, String> {
        let mut writer = Writer {
            doc: self,
            out: format!(
                "<{} id=\"{}\">\n",
                self.name("part"),
                crate::xml_tree::escape(id)
            ),
            at: 0,
            signs: Signs::default(),
            before,
            needed: HashSet::new(),
        };
        for bar in bars {
            writer.bar(&bar)?;
        }
        writer.out.push_str(&format!("</{}>\n", self.name("part")));
        Ok(writer.out)
    }

    /// A part list entry that sounds like `source`'s part.
    fn new_entry(&self, id: &str, name: &str, short: &str, source: &str) -> String {
        let program = self
            .entry(source)
            .and_then(|e| elements(e, "midi-instrument").find_map(|m| child(m, "midi-program")))
            .and_then(text_of);
        let mut body = self.element("part-name", crate::xml_tree::escape(name))
            + &self.element("part-abbreviation", crate::xml_tree::escape(short));
        let id = crate::xml_tree::escape(id);
        if let Some(program) = program {
            let instrument = format!(" id=\"{id}-I1\"");
            let label = self.element("instrument-name", crate::xml_tree::escape(name));
            let program = self.element("midi-program", crate::xml_tree::escape(&program));
            body += &self.tag("score-instrument", &instrument, &label);
            body += &self.tag("midi-instrument", &instrument, &program);
        }
        self.tag("score-part", &format!(" id=\"{id}\""), &body) + "\n"
    }

    /// The score with new parts in the place of old ones. An old part given
    /// no new ones is dropped.
    fn with_parts(&self, changes: &[(Node, Vec<NewPart>)]) -> Result<String, String> {
        let mut edits = self.edits();
        let list = child(self.root, "part-list").ok_or("The part list is missing")?;
        let grouped = child(list, "part-group").is_some();
        let made: Vec<_> = changes.iter().flat_map(|(_, new)| new).collect();
        for (old, new) in changes {
            let id = old.attribute("id").unwrap_or_default();
            let entry = self
                .entry(id)
                .ok_or("A voice is missing from the part list")?;
            if new.is_empty() {
                edits.remove(entry);
                edits.remove(*old);
                continue;
            }
            let mut entries: String = new.iter().map(|p| p.entry.as_str()).collect();
            if !grouped && made.len() == 4 {
                let group = |kind: &str, body: &str| {
                    let attributes = format!(" type=\"{kind}\" number=\"1\"");
                    self.tag("part-group", &attributes, body)
                };
                if std::ptr::eq(&new[0], made[0]) {
                    let bracket = self.element("group-symbol", "bracket")
                        + &self.element("group-barline", "no");
                    entries = group("start", &bracket) + &entries;
                }
                if new.last().is_some_and(|p| std::ptr::eq(p, made[3])) {
                    entries += &group("stop", "");
                }
            }
            edits.replace(entry.range(), entries);
            edits.replace(
                old.range(),
                new.iter().map(|p| p.music.as_str()).collect::<String>(),
            );
        }
        // The other parts must not ask for the old breaks either.
        for part in elements(self.root, "part") {
            for print in elements(part, "measure").flat_map(|m| elements(m, "print")) {
                edits.remove(print);
            }
        }
        Ok(edits.apply(0..self.text.len()))
    }
}

struct NewPart {
    entry: String,
    music: String,
}

/// Ids for new parts, unlike any in the score.
struct Ids(HashSet<String>);

impl Ids {
    fn new(doc: &Doc) -> Self {
        let nodes = doc.root.descendants();
        Self(
            nodes
                .filter_map(|n| n.attribute("id"))
                .map(str::to_owned)
                .collect(),
        )
    }

    fn take(&mut self, base: &str, suffix: &str) -> String {
        let mut id = format!("{base}-{suffix}");
        while !self.0.insert(id.clone()) {
            id.push('x');
        }
        id
    }
}

/// The verse numbers in use, lowest and highest.
fn verses<'a, 'i: 'a>(layers: impl Iterator<Item = &'a Event<'a, 'i>>) -> Option<(i64, i64)> {
    let numbers = layers
        .flat_map(|e| &e.notes)
        .flat_map(|n| elements(*n, "lyric"))
        .filter_map(|l| l.attribute("number").map_or(Some(1), |n| n.parse().ok()));
    numbers.fold(None, |range, n: i64| match range {
        None => Some((n, n)),
        Some((low, high)) => Some((low.min(n), high.max(n))),
    })
}

// --- Choosing parts ---

fn staves(part: Node) -> u32 {
    let declared = elements(part, "measure")
        .flat_map(|m| elements(m, "attributes"))
        .filter_map(|a| child(a, "staves").and_then(text_of)?.parse().ok());
    declared.max().unwrap_or(1)
}

fn has_pitches(part: Node) -> bool {
    let mut notes = elements(part, "measure").flat_map(|m| elements(m, "note"));
    notes.any(|n| child(n, "pitch").is_some())
}

/// Whether a one-staff part is written for more than one singer.
fn is_shared(part: Node) -> bool {
    elements(part, "measure").any(|measure| {
        let mut voices = HashSet::new();
        elements(measure, "note").any(|note| {
            voices.insert(
                child(note, "voice")
                    .and_then(text_of)
                    .unwrap_or_else(|| "1".into()),
            );
            voices.len() > 1 || child(note, "chord").is_some()
        })
    })
}

fn lyric_count(part: Node) -> usize {
    let notes = elements(part, "measure").flat_map(|m| elements(m, "note"));
    notes.filter(|n| child(*n, "lyric").is_some()).count()
}

/// Four one-staff parts named for the voices, in order.
fn named_voices<'a, 'i>(doc: &Doc<'a, 'i>, parts: &[Node<'a, 'i>]) -> Option<[Node<'a, 'i>; 4]> {
    const STARTS: [(&str, &str); 4] = [("s", "sopran"), ("a", "alt"), ("t", "ten"), ("b", "bas")];
    let mut rest = parts.iter().filter(|p| staves(**p) == 1);
    let mut found = Vec::new();
    for (letter, start) in STARTS {
        found.push(*rest.find(|part| {
            let id = part.attribute("id").unwrap_or_default();
            let name = doc.part_name(id).unwrap_or_default().to_lowercase();
            let name = name.trim_end_matches(['.', ' ']);
            name == letter
                || name.starts_with(start) && !name.contains(['/', '&', '+', ',']) && {
                    // "Soprano Alto" is a closed score's staff, "Soprano 1"
                    // and "Bass Voice" are not.
                    let others = STARTS.iter().filter(|(_, s)| *s != start);
                    let mut words = name.split_whitespace().skip(1);
                    !words.any(|w| others.clone().any(|(_, s)| w.starts_with(s)))
                }
        })?);
    }
    found.try_into().ok()
}

// --- Explode ---

pub(super) fn explode(doc: &Doc) -> Result<String, String> {
    let parts: Vec<_> = elements(doc.root, "part").collect();
    if named_voices(doc, &parts).is_some() {
        return Err("This score already has a staff for each voice".into());
    }
    // Where the women's and the men's staff are: part and staff number.
    let mut options: Vec<[(Node, u32); 2]> = Vec::new();
    for pair in parts.windows(2) {
        if pair
            .iter()
            .all(|p| staves(*p) == 1 && has_pitches(*p) && is_shared(*p))
        {
            options.push([(pair[0], 1), (pair[1], 1)]);
        }
    }
    let double = parts
        .iter()
        .filter(|p| staves(**p) == 2 && has_pitches(**p));
    options.extend(double.map(|p| [(*p, 1), (*p, 2)]));
    // With an accompaniment, the choir is what has words.
    let words = |option: &[(Node, u32); 2]| lyric_count(option[0].0) + lyric_count(option[1].0);
    let mut best: Option<(usize, [(Node, u32); 2])> = None;
    for option in options {
        let count = words(&option);
        if best.as_ref().is_none_or(|(most, _)| count > *most) {
            best = Some((count, option));
        }
    }
    let (_, [women, men]) = best.ok_or(
        "Exploding needs SATB on two staves: two parts with two voices each, or one part with two staves",
    )?;
    let unit = common_unit([women.0, men.0])?;
    let mut ids = Ids::new(doc);
    let mut made = Vec::new();
    for (index, (part, staff)) in [women, men].into_iter().enumerate() {
        let bars = bars(part, unit)?;
        made.push(explode_staff(
            doc,
            part,
            staff,
            &bars,
            index * 2,
            unit,
            &mut ids,
        )?);
    }
    let (low, high) = (
        made.pop().unwrap_or_default(),
        made.pop().unwrap_or_default(),
    );
    if women.0 == men.0 {
        return doc.with_parts(&[(women.0, high.into_iter().chain(low).collect())]);
    }
    doc.with_parts(&[(women.0, high), (men.0, low)])
}

fn explode_staff(
    doc: &Doc,
    part: Node,
    staff: u32,
    bars: &[Bar],
    first_name: usize,
    unit: i64,
    ids: &mut Ids,
) -> Result<Vec<NewPart>, String> {
    let sides = sides(bars, staff);
    if sides.iter().any(|voices| voices.len() > UPPER.len()) {
        return Err("A staff has too many voices to take apart".into());
    }
    let source = part.attribute("id").unwrap_or_default();
    let own = |side: usize| {
        let voices = &sides[side];
        verses(bars.iter().flat_map(|b| of_side(b, staff, voices)))
    };
    // Imploding numbers the lower voice's verses after the upper's.
    let last = own(0).map_or(0, |(_, high)| high.max(0));
    let shift = match own(1) {
        Some((low, _)) if low > last => -last,
        _ => 0,
    };
    let before = signed(bars, Some(staff));
    let mut made = Vec::new();
    for (side, name) in NAMES[first_name..first_name + 2].iter().enumerate() {
        let lower = side == 1;
        let setup = Setup {
            staff,
            unit,
            clef: (*name == "Tenor").then_some(("G", 2, -1)),
            again: lower,
        };
        let new = bars.iter().enumerate().map(|(index, bar)| NewBar {
            measure: bar.measure,
            layers: explode_layers(bar, staff, &sides, side, [0, shift]),
            marks: explode_marks(bar, staff, &sides, lower),
            attributes: doc.all_attributes(bar, index == 0, setup),
            keys: keys(bar, staff),
            barlines: bar.barlines.clone(),
            len: bar.len,
            again: lower || staff > 1,
        });
        let id = ids.take(source, &name[..1]);
        made.push(NewPart {
            music: doc.write_part(&id, &before, new)?,
            entry: doc.new_entry(&id, name, &format!("{}.", &name[..1]), source),
        });
    }
    Ok(made)
}

/// What the voices of one side of a staff have in a measure.
fn of_side<'b, 'a, 'i>(
    bar: &'b Bar<'a, 'i>,
    staff: u32,
    voices: &'b [String],
) -> impl Iterator<Item = &'b Event<'a, 'i>> {
    let layers = voices
        .iter()
        .filter_map(move |v| bar.layers.get(&(staff, v.clone())));
    layers.flatten()
}

/// Tells whether `other` has nothing written while an event lasts.
fn alone<'a, 'i>(other: &[Event<'a, 'i>]) -> impl Fn(&Event<'a, 'i>) -> bool + use<'a, 'i> {
    // The latest end among the events that started by then.
    let mut busy: Vec<(i64, i64)> = Vec::new();
    for event in other.iter().filter(|e| e.len > 0) {
        let latest = busy.last().map_or(i64::MIN, |(_, end)| *end);
        busy.push((event.at, latest.max(event.at + event.len)));
    }
    move |event| {
        let started = busy.partition_point(|(at, _)| *at < event.at + event.len);
        event.len > 0 && (started == 0 || busy[started - 1].1 <= event.at)
    }
}

fn explode_layers<'a, 'i>(
    bar: &Bar<'a, 'i>,
    staff: u32,
    sides: &[Vec<String>; 2],
    side: usize,
    // Added to the verse numbers of each side's words, whoever sings them.
    verses: [i64; 2],
) -> Vec<Layer<'a, 'i>> {
    // A hidden rest says that the other voice speaks for both.
    let events = |voice: Option<&String>| -> Vec<Event<'a, 'i>> {
        let layer = voice.and_then(|v| bar.layers.get(&(staff, v.clone())));
        let mut events = layer.cloned().unwrap_or_default();
        for event in &mut events {
            if is_hidden_rest(event) {
                event.notes.clear();
                event.len = 0;
            }
        }
        events.retain(|e| !e.notes.is_empty() || !e.grace.is_empty());
        events
    };
    let mains = [events(sides[0].first()), events(sides[1].first())];
    let share = |side: usize| -> Vec<Sung<'a, 'i>> {
        let (own, other) = (&mains[side], &mains[1 - side]);
        let mine = alone(other);
        let theirs = alone(own);
        let mut sung: Vec<_> = own
            .iter()
            .map(|e| match mine(e) {
                true => Sung::half(e, side == 1, verses[side]),
                false => Sung::whole(e, verses[side]),
            })
            .collect();
        let given = other.iter().filter(|e| theirs(e));
        sung.extend(given.map(|e| Sung::half(e, side == 1, verses[1 - side])));
        sung.sort_by_key(|s| s.at);
        sung
    };
    let mut own = share(side);
    if own.iter().all(|s| s.lyric_note().is_none()) {
        let words: HashMap<i64, Node> = share(1 - side)
            .iter()
            .filter_map(|s| Some((s.at, s.lyric_note()?)))
            .collect();
        for event in &mut own {
            if event.notes.first().is_some_and(|n| !is_rest(*n)) {
                let words = words.get(&event.at);
                event.words = words.map(|n| (*n, verses[1 - side]));
            }
        }
    }
    let others = sides[side].iter().skip(1).map(|voice| {
        let events = events(Some(voice));
        let whole = |e| Sung::whole(e, verses[side]);
        events.iter().map(whole).collect::<Vec<_>>()
    });
    std::iter::once(own)
        .chain(others)
        .zip(["1", "2", "3", "4"])
        .map(|(events, voice)| Layer {
            style: VoiceStyle {
                voice,
                stem: None,
                spanners: 0,
            },
            events,
        })
        .collect()
}

fn explode_marks<'a, 'i>(
    bar: &Bar<'a, 'i>,
    staff: u32,
    sides: &[Vec<String>; 2],
    lower: bool,
) -> Vec<Mark<'a, 'i>> {
    let style = MarkStyle {
        again: lower,
        ..Default::default()
    };
    bar.marks
        .iter()
        .filter(|mark| staff_of(mark.node) == staff)
        .filter(|mark| match mark.node.tag_name().name() {
            "figured-bass" => lower,
            "direction" if !is_system_mark(mark.node) => {
                let voice = child(mark.node, "voice").and_then(text_of);
                lower || !voice.is_some_and(|v| sides[1].contains(&v))
            }
            _ => !lower,
        })
        .map(|mark| (*mark, style))
        .collect()
}

// --- Implode ---

pub(super) fn implode(doc: &Doc) -> Result<String, String> {
    let parts: Vec<_> = elements(doc.root, "part").collect();
    let singles = parts
        .iter()
        .copied()
        .filter(|p| staves(*p) == 1 && has_pitches(*p));
    let singles: Vec<_> = singles.collect();
    let [soprano, alto, tenor, bass] = named_voices(doc, &parts)
        .or_else(|| singles.try_into().ok())
        .ok_or("Imploding needs four parts with one staff each: soprano, alto, tenor and bass")?;
    let unit = common_unit([soprano, alto, tenor, bass])?;
    let mut ids = Ids::new(doc);
    let women = implode_pair(doc, [soprano, alto], ("G", 2, 0), unit, &mut ids)?;
    let men = implode_pair(doc, [tenor, bass], ("F", 4, 0), unit, &mut ids)?;
    doc.with_parts(&[
        (soprano, vec![women]),
        (alto, vec![]),
        (tenor, vec![men]),
        (bass, vec![]),
    ])
}

fn implode_pair(
    doc: &Doc,
    pair: [Node; 2],
    clef: (&'static str, u32, i32),
    unit: i64,
    ids: &mut Ids,
) -> Result<NewPart, String> {
    let source = pair.map(|p| p.attribute("id").unwrap_or_default());
    let names = source.map(|id| doc.part_name(id).unwrap_or_else(|| id.to_owned()));
    let [upper, lower] = [bars(pair[0], unit)?, bars(pair[1], unit)?];
    if upper.len() != lower.len() {
        return Err(format!(
            "{} and {} do not have the same number of measures",
            names[0], names[1]
        ));
    }
    for (a, b) in upper.iter().zip(&lower) {
        if signatures(a) != signatures(b) {
            return Err(format!(
                "{} and {} have different key or time signatures in measure {}",
                names[0],
                names[1],
                number_of(a.measure)
            ));
        }
    }
    let voices = [&upper, &lower].map(|bars| {
        let all: BTreeSet<_> = bars
            .iter()
            .flat_map(|b| b.layers.keys())
            .map(|key| (key.0, voice_number(&key.1), key.1.clone()))
            .collect();
        all.into_iter()
            .map(|(staff, _, v)| (staff, v))
            .collect::<Vec<_>>()
    });
    for (voices, name) in voices.iter().zip(&names) {
        if voices.len() > UPPER.len() {
            return Err(format!("{name} has too many voices to share a staff"));
        }
    }
    let verse = verses(upper.iter().flat_map(|b| b.layers.values().flatten()));
    let shift = verse.map_or(0, |(_, high)| high.max(0));
    let setup = Setup {
        staff: 1,
        unit,
        clef: Some(clef),
        again: false,
    };
    let mut before = signed(&upper, None);
    before.extend(signed(&lower, None));
    let bars = upper.iter().zip(&lower).enumerate().map(|(index, (a, b))| {
        let mut barlines = a.barlines.clone();
        let at = |p: &Placed| p.node.attribute("location").unwrap_or("right").to_owned();
        barlines.extend(
            b.barlines
                .iter()
                .filter(|p| !a.barlines.iter().any(|q| at(q) == at(p))),
        );
        NewBar {
            measure: a.measure,
            layers: implode_layers([a, b], &voices, shift),
            marks: implode_marks(a, b),
            attributes: doc.all_attributes(a, index == 0, setup),
            keys: keys(a, setup.staff),
            barlines,
            len: a.len.max(b.len),
            again: false,
        }
    });
    let id = ids.take(source[0], &source[1].replace(char::is_whitespace, ""));
    let short = |name: &str| name.chars().take(1).collect::<String>();
    Ok(NewPart {
        music: doc.write_part(&id, &before, bars)?,
        entry: doc.new_entry(
            &id,
            &names.join(" / "),
            &format!("{} {}", short(&names[0]), short(&names[1])),
            source[0],
        ),
    })
}

/// The keys, times and transpositions of a measure.
fn signatures(bar: &Bar) -> Vec<(i64, String)> {
    let mut all = Vec::new();
    for item in &bar.attributes {
        for node in item.node.children() {
            if matches!(node.tag_name().name(), "key" | "time" | "transpose") {
                all.push((item.at, meaning(node)));
            }
        }
    }
    all
}

fn implode_layers<'a, 'i>(
    bars: [&Bar<'a, 'i>; 2],
    voices: &[Vec<(u32, String)>; 2],
    shift: i64,
) -> Vec<Layer<'a, 'i>> {
    let main = |side: usize| {
        let voice = voices[side].first();
        voice
            .and_then(|v| bars[side].layers.get(v))
            .map_or(&[][..], Vec::as_slice)
    };
    let words = |side: usize| -> BTreeSet<(i64, String)> {
        let layers = bars[side].layers.values().flatten();
        layers
            .flat_map(|e| e.notes.iter().map(|n| (e.at, *n)))
            .flat_map(|(at, n)| elements(n, "lyric").map(move |l| (at, lyric_meaning(l))))
            .collect()
    };
    // Exploding gives a voice without words those of the other, note by note.
    // Only what that restores may go.
    let shared = words(0);
    let mute = !shared.is_empty() && shared == words(1);
    let rests: HashSet<(i64, i64)> = main(0)
        .iter()
        .filter(|e| e.notes.first().is_some_and(|n| is_rest(*n)) && !is_hidden_rest(e))
        .map(|e| (e.at, e.len))
        .collect();
    let mut layers = Vec::new();
    for side in 0..2 {
        let lower = side == 1;
        for (index, voice) in voices[side].iter().enumerate() {
            let events = bars[side].layers.get(voice);
            let events = events.into_iter().flatten().map(|event| {
                let rest = event.notes.first().is_some_and(|n| is_rest(*n));
                Sung {
                    mute: lower && mute,
                    hide: lower && index == 0 && rest && rests.contains(&(event.at, event.len)),
                    ..Sung::whole(event, if lower { shift } else { 0 })
                }
            });
            layers.push(Layer {
                style: VoiceStyle {
                    voice: if lower { LOWER } else { UPPER }[index],
                    stem: Some(if lower { "down" } else { "up" }),
                    spanners: if lower { LOWER_SPANNERS } else { 0 },
                },
                events: events.collect(),
            });
        }
    }
    layers
}

/// The words with their verse, which [`meaning`] leaves out.
fn lyric_meaning(lyric: Node) -> String {
    format!(
        "{} {}",
        lyric.attribute("number").unwrap_or("1"),
        meaning(lyric)
    )
}

fn implode_marks<'a, 'i>(upper: &Bar<'a, 'i>, lower: &Bar<'a, 'i>) -> Vec<Mark<'a, 'i>> {
    let known = |bar: &Bar| -> HashSet<(i64, String)> {
        let marks = bar.marks.iter();
        marks.map(|m| (m.at, meaning(m.node))).collect()
    };
    let (above, below) = (known(upper), known(lower));
    let mut all = Vec::new();
    for mark in &upper.marks {
        let both = below.contains(&(mark.at, meaning(mark.node)));
        let style = MarkStyle {
            voice: (!both && !is_system_mark(mark.node)).then_some(UPPER[0]),
            ..Default::default()
        };
        all.push((*mark, style));
    }
    for mark in &lower.marks {
        if !above.contains(&(mark.at, meaning(mark.node))) {
            let style = MarkStyle {
                voice: (!is_system_mark(mark.node)).then_some(LOWER[0]),
                spanners: LOWER_SPANNERS,
                ..Default::default()
            };
            all.push((*mark, style));
        }
    }
    all
}
