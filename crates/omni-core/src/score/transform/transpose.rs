//! Transposition along the line of fifths.
//!
//! Every name and key moves by the same number of fifths, so a note keeps its
//! relation to its key, and an accidental that had to be printed still does.
//! Only a key past six sharps or flats, and a note past a double accidental,
//! is respelled.

use std::collections::HashMap;

use roxmltree::Node;

use super::super::Key;
use super::{Doc, Edits, child, elements, text_of};

/// Step names in fifths order; F is one fifth below C.
const STEPS: [&str; 7] = ["F", "C", "G", "D", "A", "E", "B"];
/// Their semitones above C.
const SEMITONES: [i32; 7] = [5, 0, 7, 2, 9, 4, 11];

/// `key` moved by `semitones`, in the spelling with fewest accidentals.
pub fn transposed_key(key: Key, semitones: i32) -> Key {
    let fifths = i32::from(key.fifths);
    let to = fifths + shift(fifths, semitones);
    Key {
        fifths: i8::try_from(to).unwrap_or(key.fifths),
        ..key
    }
}

/// The fifths that `semitones` are for music in a key of `fifths`.
fn shift(fifths: i32, semitones: i32) -> i32 {
    if semitones % 12 == 0 {
        return 0;
    }
    let mut to = (fifths + 7 * semitones).rem_euclid(12);
    if to > 6 || to == 6 && fifths < 0 {
        to -= 12;
    }
    to - fifths
}

/// `shift` or its enharmonic twin, for a key where the first goes too far.
fn in_range(fifths: i32, shift: i32) -> i32 {
    match fifths + shift {
        _ if shift == 0 => 0,
        to if to > 6 => shift - 12,
        to if to < -6 => shift + 12,
        _ => shift,
    }
}

#[derive(Clone, Copy)]
struct Name {
    /// Index into [`STEPS`].
    step: usize,
    alter: i32,
    /// Quarter tones and the like, on top of `alter`.
    micro: f64,
}

impl Name {
    fn new(step: &str, alter: Option<&str>) -> Option<Self> {
        let step = STEPS.iter().position(|s| *s == step)?;
        let alter: f64 = alter.map_or(Some(0.), |a| a.parse().ok())?;
        (alter.abs() <= 4.).then(|| Self {
            step,
            alter: alter.trunc() as i32,
            micro: alter.fract(),
        })
    }

    fn fifths(self) -> i32 {
        self.step as i32 - 1 + 7 * self.alter
    }

    fn semitones(self) -> i32 {
        SEMITONES[self.step] + self.alter
    }

    /// Moved by `shift`, and whether that took a respelling.
    fn moved(self, shift: i32) -> (Self, bool) {
        let place = self.fifths() + shift + 1;
        let mut at = place;
        // The original may have been past a double accidental itself.
        while at.div_euclid(7) > 2 {
            at -= 12;
        }
        while at.div_euclid(7) < -2 {
            at += 12;
        }
        let name = Self {
            step: at.rem_euclid(7) as usize,
            alter: at.div_euclid(7),
            micro: self.micro,
        };
        (name, at != place)
    }

    fn alter_text(self) -> Option<String> {
        let alter = f64::from(self.alter) + self.micro;
        (alter != 0.).then(|| alter.to_string())
    }

    fn accidental(self) -> Option<&'static str> {
        accidental(f64::from(self.alter) + self.micro)
    }
}

/// The printed sign for an alteration in semitones.
pub(super) fn accidental(alter: f64) -> Option<&'static str> {
    Some(match (alter * 2.).round() as i32 {
        -4 => "flat-flat",
        -3 => "three-quarters-flat",
        -2 => "flat",
        -1 => "quarter-flat",
        0 => "natural",
        1 => "quarter-sharp",
        2 => "sharp",
        3 => "three-quarters-sharp",
        4 => "double-sharp",
        _ => return None,
    })
}

/// The alteration a key of `fifths` gives `step`.
pub(super) fn key_alter(fifths: i32, step: &str) -> i32 {
    let place = STEPS.iter().position(|s| *s == step).unwrap_or(0) as i32;
    (fifths.clamp(-12, 12) + 6 - place).div_euclid(7)
}

pub(super) fn transpose(doc: &Doc, semitones: i32) -> Result<(String, String), String> {
    let parts: Vec<_> = elements(doc.root, "part").collect();
    let concert = parts.iter().find(|p| !is_transposing(**p));
    let key = concert.or(parts.first()).and_then(|p| first_key(*p));
    let fifths = key.map_or(0, |k| i32::from(k.fifths));
    let base = shift(fifths, semitones);
    let mut edits = doc.edits();
    for part in parts {
        Mover {
            doc,
            semitones,
            base,
            shifts: HashMap::new(),
            number: String::new(),
        }
        .part(part, &mut edits)?;
    }
    let suffix = match key.filter(|_| semitones % 12 != 0) {
        Some(key) => {
            let name = transposed_key(key, semitones).name();
            let (tonic, mode) = name.split_once(' ').unwrap_or((&name, ""));
            let minor = if mode == "minor" { "m" } else { "" };
            tonic.replace('♭', "b").replace('♯', "#") + minor
        }
        None if semitones < 0 => format!("down{semitones}"),
        None => format!("up-{semitones}"),
    };
    Ok((suffix, edits.apply(0..doc.text.len())))
}

fn first_attributes<'a, 'i: 'a>(part: Node<'a, 'i>) -> impl Iterator<Item = Node<'a, 'i>> {
    child(part, "measure")
        .into_iter()
        .flat_map(|m| elements(m, "attributes"))
}

fn is_transposing(part: Node) -> bool {
    first_attributes(part).any(|a| child(a, "transpose").is_some())
}

fn first_key(part: Node) -> Option<Key> {
    let key = first_attributes(part).find_map(|a| child(a, "key"))?;
    let fifths = child(key, "fifths").and_then(text_of)?.parse().ok()?;
    let mode = child(key, "mode").and_then(text_of);
    let minor = matches!(mode.as_deref(), Some("minor" | "aeolian"));
    Some(Key { fifths, minor })
}

/// Moves one part.
struct Mover<'d, 'a, 'i> {
    doc: &'d Doc<'a, 'i>,
    semitones: i32,
    /// Fifths, before a key asks for the enharmonic twin.
    base: i32,
    /// By staff, once a key there was read.
    shifts: HashMap<u32, i32>,
    /// The measure's, for messages.
    number: String,
}

impl Mover<'_, '_, '_> {
    fn part(mut self, part: Node, edits: &mut Edits) -> Result<(), String> {
        let notes = || elements(part, "measure").flat_map(|m| elements(m, "note"));
        let drums = notes().any(|n| child(n, "unpitched").is_some())
            && !notes().any(|n| child(n, "pitch").is_some());
        // A drum's key signature is about nothing.
        if drums {
            return Ok(());
        }
        // Without a key the part is written in C, whose place the new key
        // takes; the notes' accidentals are right only with it.
        if self.base != 0 && !first_attributes(part).any(|a| child(a, "key").is_some()) {
            let shift = in_range(0, self.base);
            self.shifts.insert(0, shift);
            self.add_key(part, shift, edits);
        }
        for measure in elements(part, "measure") {
            self.number = measure.attribute("number").unwrap_or("?").to_owned();
            self.measure(measure, edits)?;
        }
        Ok(())
    }

    fn add_key(&self, part: Node, fifths: i32, edits: &mut Edits) {
        let key = self.doc.element("key", self.doc.element("fifths", fifths));
        let Some(measure) = child(part, "measure") else {
            return;
        };
        let Some(first) = child(measure, "attributes") else {
            let attributes = self.doc.element("attributes", key);
            let music = measure
                .children()
                .find(|n| n.is_element() && !matches!(n.tag_name().name(), "print" | "barline"));
            if let Some(music) = music {
                edits.insert(music.range().start, attributes);
            }
            return;
        };
        let before = ["footnote", "level", "divisions"];
        let last = first
            .children()
            .filter(|c| before.contains(&c.tag_name().name()))
            .last();
        match last {
            Some(node) => edits.insert(node.range().end, key),
            None if first.has_children() => {
                edits.insert(super::content(self.doc.text, first).start, key);
            }
            None => edits.set_content(first, &key),
        }
    }

    fn shift_at(&self, node: Node) -> i32 {
        let staff = child(node, "staff").and_then(text_of);
        let staff = staff.and_then(|t| t.parse().ok()).unwrap_or(1);
        let any = || self.shifts.get(&0);
        *self.shifts.get(&staff).or_else(any).unwrap_or(&self.base)
    }

    fn measure(&mut self, measure: Node, edits: &mut Edits) -> Result<(), String> {
        let mut respelled = false;
        let mut plain = Vec::new();
        for node in measure.children().filter(Node::is_element) {
            match node.tag_name().name() {
                "attributes" => {
                    for key in elements(node, "key") {
                        self.key(key, edits)?;
                    }
                }
                "note" => {
                    if let Some((name, odd)) = self.note(node, edits)? {
                        respelled |= odd;
                        if child(node, "accidental").is_none() {
                            plain.push((node, name));
                        }
                    }
                }
                "harmony" => self.harmony(node, edits)?,
                _ => {}
            }
        }
        // A respelled note shares its line with other names; say them all.
        for (note, name) in plain.into_iter().filter(|_| respelled) {
            let Some(accidental) = name.accidental() else {
                continue;
            };
            let held = |t: Node| t.attribute("type") == Some("stop");
            if elements(note, "tie").any(held) {
                continue;
            }
            const AFTER: [&str; 11] = [
                "time-modification",
                "stem",
                "notehead",
                "notehead-text",
                "staff",
                "beam",
                "notations",
                "lyric",
                "play",
                "listen",
                "accidental",
            ];
            let next = note
                .children()
                .find(|c| AFTER.contains(&c.tag_name().name()));
            let end = super::content(self.doc.text, note).end;
            let at = next.map_or(end, |c| c.range().start);
            edits.insert(at, self.doc.element("accidental", accidental));
        }
        Ok(())
    }

    fn key(&mut self, key: Node, edits: &mut Edits) -> Result<(), String> {
        let staff = key.attribute("number").and_then(|n| n.parse().ok());
        let staff = staff.unwrap_or(0);
        if staff == 0 {
            self.shifts.clear();
        }
        let number = |node: Node| {
            let value: Option<i32> = text_of(node).and_then(|t| t.parse().ok());
            value
                .filter(|v| v.abs() <= 12)
                .ok_or_else(|| format!("Measure {}: the key signature is not usable", self.number))
        };
        if let Some(fifths) = child(key, "fifths") {
            let from = number(fifths)?;
            let shift = in_range(from, self.base);
            edits.set_content(fifths, &(from + shift).to_string());
            if let Some(cancel) = child(key, "cancel") {
                let from = number(cancel)?;
                // The key it takes back was itself moved this way.
                let shift = in_range(from, self.base);
                edits.set_content(cancel, &(from + shift).to_string());
            }
            self.shifts.insert(staff, shift);
        } else {
            // A signature given as its accidentals.
            let mut step = None;
            for node in key.children().filter(Node::is_element) {
                match node.tag_name().name() {
                    "key-step" => step = Some(node),
                    "key-alter" => {
                        if let Some(step) = step.take() {
                            self.respell(step, Some(node), self.base, edits)?;
                        }
                    }
                    "key-accidental" => edits.replace(node.range(), ""),
                    _ => {}
                }
            }
            self.shifts.insert(staff, self.base);
        }
        Ok(())
    }

    /// Rename a step and its alteration, which may be absent.
    fn respell(
        &self,
        step: Node,
        alter: Option<Node>,
        shift: i32,
        edits: &mut Edits,
    ) -> Result<(Name, Name, bool), String> {
        let written = text_of(step).unwrap_or_default();
        let old = Name::new(&written, alter.and_then(text_of).as_deref())
            .ok_or_else(|| format!("Measure {}: “{written}” is not a note name", self.number))?;
        let (new, odd) = old.moved(shift);
        // Some files print another text than the step they mean. An empty one
        // hides the step, as in "N.C.", and must go on hiding it.
        let text = step.attribute("text");
        let hidden = text.is_some_and(|t| t.trim().is_empty());
        match text {
            Some(_) if !hidden => {
                let name = step.tag_name().name();
                edits.replace(step.range(), self.doc.element(name, STEPS[new.step]));
            }
            _ => edits.set_content(step, STEPS[new.step]),
        }
        let name = step.tag_name().name().replace("step", "alter");
        match (alter, new.alter_text()) {
            (Some(node), text) if name == "key-alter" || text.is_some() => {
                edits.set_content(node, &text.unwrap_or_else(|| "0".into()));
            }
            (Some(node), _) => edits.replace(node.range(), ""),
            (None, Some(text)) => {
                let print = if hidden { " print-object=\"no\"" } else { "" };
                edits.insert(step.range().end, self.doc.tag(&name, print, &text));
            }
            (None, None) => {}
        }
        Ok((old, new, odd))
    }

    fn note(&self, note: Node, edits: &mut Edits) -> Result<Option<(Name, bool)>, String> {
        let Some(pitch) = child(note, "pitch") else {
            return Ok(None);
        };
        let shift = self.shift_at(note);
        let octave = child(pitch, "octave");
        let height = octave.and_then(text_of).unwrap_or_default();
        let step = child(pitch, "step");
        let known = step.and_then(text_of).unwrap_or_default();
        let bad = || format!("Measure {}: “{known}{height}” is not a pitch", self.number);
        let (step, octave) = step.zip(octave).ok_or_else(bad)?;
        let from: i32 = height.parse().map_err(|_| bad())?;
        let (old, new, odd) = self
            .respell(step, child(pitch, "alter"), shift, edits)
            .map_err(|_| bad())?;
        let sounding = from.clamp(-9, 99) * 12 + old.semitones() + self.semitones;
        let to = (sounding - new.semitones()).div_euclid(12);
        if !(0..=9).contains(&to) {
            return Err(format!(
                "Measure {}: a note would leave the range MusicXML can write",
                self.number
            ));
        }
        edits.set_content(octave, &to.to_string());
        if let Some(printed) = child(note, "accidental")
            && let Some(name) = new.accidental()
        {
            edits.set_content(printed, name);
        }
        for mark in note
            .descendants()
            .filter(|n| n.has_tag_name("accidental-mark"))
        {
            self.neighbour(mark, old, shift, edits);
        }
        for technical in elements(note, "notations").flat_map(|n| elements(n, "technical")) {
            self.fret(technical, edits);
        }
        Ok(Some((new, odd)))
    }

    /// The accidental over a trill or turn is about the next step up, or
    /// down when it is below.
    fn neighbour(&self, mark: Node, note: Name, shift: i32, edits: &mut Edits) {
        // A step up is two fifths, down is five, among seven names.
        let below = mark.attribute("placement") == Some("below");
        let step = (note.step + if below { 5 } else { 2 }) % 7;
        let alter = match text_of(mark).as_deref() {
            Some("flat-flat") => -2,
            Some("flat") => -1,
            Some("natural") => 0,
            Some("sharp") => 1,
            Some("double-sharp" | "sharp-sharp") => 2,
            _ => return,
        };
        let micro = 0.;
        let (new, _) = Name { step, alter, micro }.moved(shift);
        if let Some(name) = new.accidental() {
            edits.set_content(mark, name);
        }
    }

    /// The same string further up, or no fingering when it ends.
    fn fret(&self, technical: Node, edits: &mut Edits) {
        let Some(fret) = child(technical, "fret") else {
            return;
        };
        let old: Option<i32> = text_of(fret).and_then(|t| t.parse().ok());
        match old.map(|f| f.saturating_add(self.semitones)) {
            Some(new) if (0..=24).contains(&new) => edits.set_content(fret, &new.to_string()),
            _ => {
                for node in technical.children() {
                    if matches!(node.tag_name().name(), "fret" | "string") {
                        edits.replace(node.range(), "");
                    }
                }
            }
        }
    }

    fn harmony(&self, harmony: Node, edits: &mut Edits) -> Result<(), String> {
        let shift = self.shift_at(harmony);
        for (group, step, alter) in [
            ("root", "root-step", "root-alter"),
            ("bass", "bass-step", "bass-alter"),
        ] {
            for node in harmony.children().filter(|n| n.has_tag_name(group)) {
                if let Some(step) = child(node, step) {
                    self.respell(step, child(node, alter), shift, edits)?;
                }
            }
        }
        // A chord diagram shows how to play the old chord.
        for frame in elements(harmony, "frame") {
            edits.replace(frame.range(), "");
        }
        Ok(())
    }
}
