//! A score in time (#669): what sounds when, with repeats written out.
//!
//! The engraver works out the timing; [`Performance::new`] joins its two
//! reports. Times are milliseconds at the written tempo.

use super::{MeasureBox, NoteSpot, Score};
use serde::Deserialize;
use std::collections::{BTreeSet, HashMap};

/// Two times closer than this are the same moment.
const SAME_MS: f64 = 1.;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlayedNote {
    pub at: f64,
    pub end: f64,
    /// Index into [`Score::parts`].
    pub part: usize,
    /// MIDI key and velocity, 1 to 127.
    pub key: u8,
    pub velocity: u8,
}

/// One pass through an engraved measure.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlayedMeasure {
    /// Index into [`Score::measures`].
    pub measure: usize,
    /// How many measures it stands for: more than one in a multi-measure
    /// rest.
    pub count: usize,
    pub at: f64,
    pub end: f64,
}

/// The General MIDI sound of a part.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Instrument {
    /// From 0.
    pub program: u8,
    pub percussion: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Performance {
    /// By starting time.
    pub notes: Vec<PlayedNote>,
    /// In playing order, without gaps.
    pub measures: Vec<PlayedMeasure>,
    /// By part.
    pub instruments: Vec<Instrument>,
    pub length: f64,
    /// Every time an engraved note sounds, by its id on the page.
    onsets: HashMap<String, Vec<f64>>,
    /// Quarter notes passed at a time, both rising.
    clock: Vec<(f64, f64)>,
    /// The beats of a bar in quarter notes, by measure.
    beats: Vec<Vec<f64>>,
}

#[derive(Deserialize)]
struct Moment {
    #[serde(default)]
    on: Vec<String>,
    #[serde(rename = "measureOn")]
    measure: Option<String>,
    qstamp: f64,
    tstamp: f64,
}

#[derive(Deserialize)]
struct Midi {
    tracks: Vec<Track>,
}

#[derive(Deserialize)]
struct Track {
    #[serde(default)]
    name: String,
    #[serde(default)]
    channel: u8,
    instrument: Option<TrackInstrument>,
    #[serde(default)]
    notes: Vec<TrackNote>,
}

#[derive(Deserialize)]
struct TrackInstrument {
    number: u8,
}

#[derive(Deserialize)]
struct TrackNote {
    #[serde(default)]
    id: String,
    midi: i32,
    time: f64,
    duration: f64,
    velocity: f64,
}

/// An id without the suffix of a repeat's later pass.
fn notated(id: &str) -> &str {
    match id.rsplit_once("-rend") {
        Some((id, pass)) if pass.parse::<u32>().is_ok() => id,
        _ => id,
    }
}

impl Performance {
    /// Join the engraver's time map and MIDI report, both JSON, for `score`
    /// as tagged by [`super::tag_measures`].
    pub fn new(score: &Score, timemap: &str, midi: &str) -> Result<Self, String> {
        let unreadable = |e: serde_json::Error| format!("The playback data is unreadable: {e}");
        let moments: Vec<Moment> = serde_json::from_str(timemap).map_err(unreadable)?;
        let midi: Midi = serde_json::from_str(midi).map_err(unreadable)?;

        let mut this = Self {
            instruments: vec![Instrument::default(); score.parts.len().max(1)],
            beats: score
                .measures
                .iter()
                .map(|m| bar_beats(m.time.as_deref().unwrap_or("4/4")))
                .collect(),
            ..Default::default()
        };
        // Each sounding of a note by its full id, which differs per pass.
        let mut exact = HashMap::new();
        for moment in &moments {
            let at = moment.tstamp;
            this.length = this.length.max(at);
            if this
                .clock
                .last()
                .is_none_or(|(t, q)| at > *t && moment.qstamp > *q)
            {
                this.clock.push((at, moment.qstamp));
            }
            for id in &moment.on {
                exact.insert(id.as_str(), at);
                let times = this.onsets.entry(notated(id).to_owned()).or_default();
                times.push(at);
            }
        }
        this.time_measures(&moments);

        let owners = track_parts(score, &midi.tracks);
        for (track, part) in midi.tracks.iter().zip(owners) {
            // The staves of a part share its instrument; the first with
            // notes decides.
            let known = this.notes.iter().any(|n| n.part == part);
            if !known {
                this.instruments[part] = Instrument {
                    program: track.instrument.as_ref().map_or(0, |i| i.number.min(127)),
                    percussion: track.channel == 9,
                };
            }
            for note in &track.notes {
                let Ok(key @ 0..=127) = u8::try_from(note.midi) else {
                    continue;
                };
                // The time map rounds; its times are the ones a click seeks
                // to, so the note must not start before them.
                let time = exact.get(note.id.as_str()).copied();
                let at = time.unwrap_or(note.time * 1000.);
                let end = at + (note.duration * 1000.).max(SAME_MS);
                if !(at.is_finite() && end.is_finite() && at >= 0.) {
                    continue;
                }
                this.length = this.length.max(end);
                this.notes.push(PlayedNote {
                    at,
                    end,
                    part,
                    key,
                    velocity: (note.velocity * 127.).round().clamp(1., 127.) as u8,
                });
            }
        }
        this.notes.sort_by(|a, b| a.at.total_cmp(&b.at));
        if this.notes.is_empty() {
            return Err("There are no notes to play in this score".into());
        }
        if let Some(last) = this.measures.last_mut() {
            last.end = this.length;
        }
        Ok(this)
    }

    fn time_measures(&mut self, moments: &[Moment]) {
        let mut starts = Vec::new();
        for moment in moments {
            let index = moment.measure.as_deref().map(notated);
            let index = index.and_then(super::pages::measure_index);
            if let Some(measure) = index.filter(|m| *m < self.beats.len()) {
                starts.push((measure, moment.tstamp, moment.qstamp));
            }
        }
        let last = moments.last().map_or(0., |m| m.qstamp);
        let named: BTreeSet<usize> = starts.iter().map(|s| s.0).collect();
        for (i, &(measure, at, quarters)) in starts.iter().enumerate() {
            let next = starts.get(i + 1);
            let (end, until) = next.map_or((self.length, last), |n| (n.1, n.2));
            if end <= at {
                continue;
            }
            // The measures a multi-measure rest hides are never named. A
            // measure can also be missing because it is not played.
            let following = named.range(measure + 1..).next();
            let hidden = following.unwrap_or(&self.beats.len()) - measure;
            let bar: f64 = self.beats[measure].iter().sum();
            let count = ((until - quarters) / bar).round() as usize;
            self.measures.push(PlayedMeasure {
                measure,
                count: count.clamp(1, hidden),
                at,
                end,
            });
        }
    }

    /// The pass through an engraved measure under way at `at`.
    fn pass_at(&self, at: f64) -> Option<&PlayedMeasure> {
        let after = self.measures.partition_point(|m| m.at <= at);
        self.measures.get(after.saturating_sub(1))
    }

    /// The measure playing at `at` with its start and end.
    pub fn measure_at(&self, at: f64) -> Option<PlayedMeasure> {
        let pass = self.pass_at(at)?;
        let each = (pass.end - pass.at) / pass.count as f64;
        let within = (((at - pass.at) / each).max(0.) as usize).min(pass.count - 1);
        let start = pass.at + each * within as f64;
        Some(PlayedMeasure {
            measure: pass.measure + within,
            count: 1,
            at: start,
            end: start + each,
        })
    }

    /// When the note with this id on the page sounds. Where a repeat plays it
    /// again, the time closest to `near`.
    pub fn onset(&self, id: &str, near: f64) -> Option<f64> {
        let times = self.onsets.get(id)?.iter().copied();
        times.min_by(|a, b| (a - near).abs().total_cmp(&(b - near).abs()))
    }

    /// How long a quarter note lasts at `at`.
    fn quarter(&self, at: f64) -> f64 {
        let after = self.clock.partition_point(|(t, _)| *t <= at);
        let end = after.clamp(1, self.clock.len().saturating_sub(1).max(1));
        match (self.clock.get(end - 1), self.clock.get(end)) {
            (Some((t0, q0)), Some((t1, q1))) => (t1 - t0) / (q1 - q0),
            _ => 500.,
        }
    }

    /// The beats of one bar counted before starting at `at`, as their
    /// lengths.
    pub fn count_in(&self, at: f64) -> Vec<f64> {
        let quarter = self.quarter(at);
        let measure = self.measure_at(at).map_or(0, |m| m.measure);
        let beats = self.beats.get(measure).cloned();
        let beats = beats.unwrap_or_else(|| bar_beats("4/4"));
        beats.iter().map(|beat| beat * quarter).collect()
    }

    /// Where the playhead stands at `at`: how far across the page, given the
    /// box of the engraved measure under way and the notes on its page. It
    /// meets each note as it sounds and moves evenly between them.
    pub fn playhead_x(&self, at: f64, place: &MeasureBox, notes: &[NoteSpot]) -> f64 {
        let right = place.x + place.width;
        let Some(pass) = self.pass_at(at).filter(|p| p.measure == place.measure) else {
            return place.x;
        };
        let mut stops: Vec<(f64, f64)> = Vec::new();
        for spot in notes.iter().filter(|n| n.measure == pass.measure) {
            let times = self.onsets.get(&spot.id).into_iter().flatten();
            for &time in times.filter(|t| (pass.at..pass.end).contains(*t)) {
                match stops.iter_mut().find(|(t, _)| (t - time).abs() < SAME_MS) {
                    Some((_, x)) => *x = x.min(spot.x),
                    None => stops.push((time, spot.x)),
                }
            }
        }
        stops.sort_by(|a, b| a.0.total_cmp(&b.0));
        stops.push((pass.end, right));
        let mut from = (pass.at, place.x);
        for to in stops {
            if at < to.0 {
                let share = ((at - from.0) / (to.0 - from.0)).clamp(0., 1.);
                return from.1 + (to.1 - from.1).max(0.) * share;
            }
            // Never backwards, whatever the engraver did.
            from = (to.0, to.1.max(from.1));
        }
        right
    }
}

/// The part each track belongs to. The engraver writes one per staff, in
/// order.
fn track_parts(score: &Score, tracks: &[Track]) -> Vec<usize> {
    let staves = || score.parts.iter().map(|p| p.staves.max(1) as usize);
    // Counted before they are listed: a damaged file can declare billions.
    let total = staves().fold(0, usize::saturating_add);
    if total == tracks.len() {
        return staves()
            .enumerate()
            .flat_map(|(part, count)| std::iter::repeat_n(part, count))
            .collect();
    }
    // Otherwise a new name starts a later part.
    let mut part = 0;
    let named = |part: usize, track: &Track| {
        let found = score.parts.get(part);
        found.is_some_and(|p| p.name == track.name)
    };
    let parts = tracks.iter().map(|track| {
        if !named(part, track) {
            part = (part..score.parts.len())
                .find(|p| named(*p, track))
                .unwrap_or(part);
        }
        part
    });
    parts.collect()
}

/// The beats of a bar in quarter notes, from a time signature's label. Bars
/// of six, nine or twelve quick beats are counted in threes.
fn bar_beats(label: &str) -> Vec<f64> {
    let mut beats = Vec::new();
    for signature in label.split(" + ") {
        let Some((counts, unit)) = signature.split_once('/') else {
            continue;
        };
        let Ok(unit @ 1..=128) = unit.trim().parse::<u32>() else {
            continue;
        };
        let beat = 4. / f64::from(unit);
        for count in counts.split('+') {
            match count.trim().parse::<usize>() {
                Ok(n @ 1..=64) if unit >= 8 && n > 3 && n % 3 == 0 => {
                    beats.extend(std::iter::repeat_n(beat * 3., n / 3));
                }
                Ok(n @ 1..=64) => beats.extend(std::iter::repeat_n(beat, n)),
                _ => {}
            }
        }
    }
    if beats.is_empty() {
        beats = vec![1.; 4];
    }
    beats
}

#[cfg(test)]
#[path = "performance_tests.rs"]
pub(super) mod tests;
