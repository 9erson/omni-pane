//! MusicXML scores (#667): recognition, reading and problem reports, without
//! GPUI or the engraving engine.
//!
//! [`source_of`] turns a file into MusicXML text, unpacking `.mxl`. [`read`]
//! turns that text into a [`Score`] and the document to engrave. Reading
//! never fails: whatever is wrong with the text becomes a [`Diagnostic`].
//!
//! [`Performance`] is the score in time, and [`Sequencer`] plays it: it says
//! which sounds fall in each stretch of audio, without making any (#669).
//!
//! [`Transform`] makes a changed copy of the MusicXML itself (#672).

mod export;
mod file;
mod pages;
mod performance;
mod read;
mod sequencer;
#[cfg(test)]
mod tests;
mod transform;

pub use export::{export_job, mxl_package};
pub use file::{
    MAX_SOURCE_BYTES, ScoreFormat, detect, extract_job, has_source_name, is_source, source_of,
};
pub use pages::{
    EngravedPage, MeasureBox, NoteSpot, PageMap, engraved_page, measure_boxes, tag_measures,
};
pub use performance::{Instrument, Performance, PlayedMeasure, PlayedNote};
pub use read::{MAX_DIAGNOSTICS, Reading, read};
pub use sequencer::{Sequencer, Sound, TEMPO_STEPS};
pub use transform::{Transform, transform_job, transposed_key};

/// Everything the app shows about a score besides the engraved pages.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Score {
    pub metadata: Metadata,
    pub parts: Vec<Part>,
    /// The measures in playing order of the page; an index into this list is
    /// how the rest of the model names a measure.
    pub measures: Vec<Measure>,
    pub outline: Vec<OutlineEntry>,
    pub page: PageLayout,
    pub diagnostics: Vec<Diagnostic>,
}

impl Score {
    /// The measure a Go to Measure entry names: a printed number, else a
    /// rehearsal mark. Where movements repeat a number, the movement holding
    /// `near` wins. A number past the end goes to the last measure.
    pub fn find_measure(&self, entry: &str, near: usize) -> Option<usize> {
        let entry = entry.trim();
        if entry.is_empty() {
            return None;
        }
        let starts = || {
            let movements = self.outline.iter();
            movements
                .filter(|e| e.kind == OutlineKind::Movement)
                .map(|e| e.measure)
        };
        let start = starts().filter(|at| *at <= near).max().unwrap_or(0);
        let end = starts().filter(|at| *at > near).min();
        let movement = start..end.unwrap_or(self.measures.len());
        let find = |matches: &dyn Fn(&Measure) -> bool| {
            let mut all = (0..self.measures.len()).filter(|i| matches(&self.measures[*i]));
            let first = all.clone().next();
            all.find(|i| movement.contains(i)).or(first)
        };
        find(&|m| m.number.eq_ignore_ascii_case(entry))
            .or_else(|| {
                let same = |mark: &String| mark.to_lowercase() == entry.to_lowercase();
                find(&|m| m.rehearsal.as_ref().is_some_and(same))
            })
            .or_else(|| {
                let number: u32 = entry.parse().ok()?;
                let numbers = self.measures.iter().filter_map(|m| m.number.parse().ok());
                (number > numbers.max()?).then(|| self.measures.len() - 1)
            })
    }

    /// The rehearsal mark in force at `measure`.
    pub fn rehearsal_at(&self, measure: usize) -> Option<&str> {
        let end = self.measures.len().min(measure + 1);
        let marks = self.measures[..end].iter().rev();
        marks.filter_map(|m| m.rehearsal.as_deref()).next()
    }

    /// "m. 12 · Rehearsal B · E♭ major · 4/4 · Andante ♩ = 72"
    pub fn position_label(&self, measure: usize) -> Option<String> {
        let at = self.measures.get(measure)?;
        let mut label = vec![format!("m. {}", at.number)];
        label.extend(self.rehearsal_at(measure).map(|m| format!("Rehearsal {m}")));
        label.extend(at.key.map(Key::name));
        label.extend(at.time.clone());
        label.extend(at.tempo.as_ref().map(Tempo::label));
        Some(label.join(" · "))
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Metadata {
    /// The work title, else the movement title, else a title credit.
    pub title: Option<String>,
    pub movement: Option<String>,
    /// `(role, name)` as written, such as `("composer", "J. S. Bach")`.
    pub creators: Vec<(String, String)>,
    pub rights: Option<String>,
    pub software: Option<String>,
    pub encoded: Option<String>,
    /// The MusicXML version the file declares.
    pub version: Option<String>,
}

impl Metadata {
    pub fn creator(&self, role: &str) -> Option<&str> {
        self.creators
            .iter()
            .find(|(r, _)| r.eq_ignore_ascii_case(role))
            .map(|(_, name)| name.as_str())
    }

    pub fn composer(&self) -> Option<&str> {
        self.creator("composer")
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    /// The `id` that links the part list to the music.
    pub id: String,
    pub name: String,
    pub abbreviation: Option<String>,
    pub staves: u32,
}

/// One measure with the key, time and tempo in force when it starts or set
/// within it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Measure {
    /// The printed number, which need not be numeric or unique.
    pub number: String,
    /// One-based line of the first part's measure in the source.
    pub line: usize,
    pub key: Option<Key>,
    pub time: Option<String>,
    pub tempo: Option<Tempo>,
    /// The rehearsal mark placed in this measure.
    pub rehearsal: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key {
    /// Sharps when positive, flats when negative.
    pub fifths: i8,
    pub minor: bool,
}

impl Key {
    pub fn name(self) -> String {
        const NAMES: [&str; 18] = [
            "C♭", "G♭", "D♭", "A♭", "E♭", "B♭", "F", "C", "G", "D", "A", "E", "B", "F♯", "C♯",
            "G♯", "D♯", "A♯",
        ];
        // A minor key is named three fifths above its relative major.
        let index = i32::from(self.fifths) + 7 + if self.minor { 3 } else { 0 };
        let mode = if self.minor { "minor" } else { "major" };
        match usize::try_from(index).ok().and_then(|i| NAMES.get(i)) {
            Some(tonic) => format!("{tonic} {mode}"),
            None => format!("{} fifths, {mode}", self.fifths),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tempo {
    /// The words over the staff, such as "Andante".
    pub words: Option<String>,
    /// Quarter notes per minute.
    pub quarters: Option<f64>,
}

impl Tempo {
    pub fn label(&self) -> String {
        let beat = self
            .quarters
            .map(|bpm| format!("♩ = {}", (bpm * 10.).round() / 10.));
        match (&self.words, beat) {
            (Some(words), Some(beat)) => format!("{words} {beat}"),
            (Some(words), None) => words.clone(),
            (None, beat) => beat.unwrap_or_default(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutlineKind {
    /// The start of a movement: the named one, or a restart of the numbering.
    Movement,
    /// A tempo heading, segno or coda.
    Section,
    Rehearsal,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutlineEntry {
    pub kind: OutlineKind,
    pub label: String,
    /// Index into [`Score::measures`].
    pub measure: usize,
}

/// The paper the file was laid out for, where it says.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PageLayout {
    /// Page width and height in millimetres.
    pub size_mm: Option<(f64, f64)>,
    /// Height of a five-line staff in millimetres.
    pub staff_mm: Option<f64>,
}

/// A problem in the source. None of them stops the score from opening.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    /// One-based line in the MusicXML text.
    pub line: usize,
    /// The printed number of the measure, when the problem is inside one.
    pub measure: Option<String>,
    /// That measure's index into [`Score::measures`].
    pub index: Option<usize>,
    pub message: String,
}
