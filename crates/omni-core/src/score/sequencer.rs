//! The transport of a [`Performance`] (#669), without sound: whoever makes
//! the audio asks [`Sequencer::advance`] what falls in each stretch of it.

use super::Performance;
use std::sync::Arc;

/// The playback speeds offered, as fractions of the written tempo.
pub const TEMPO_STEPS: [f64; 13] = [
    0.25, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9, 1., 1.1, 1.25, 1.5, 1.75, 2.,
];

/// Something to tell the synthesizer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sound {
    On {
        part: usize,
        key: u8,
        velocity: u8,
    },
    Off {
        part: usize,
        key: u8,
    },
    /// A beat of the count-in.
    Click {
        accent: bool,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Mix {
    mute: bool,
    solo: bool,
}

/// A note's start or end.
#[derive(Clone, Copy, Debug)]
struct Cue {
    at: f64,
    note: usize,
    on: bool,
}

#[derive(Clone, Debug)]
struct CountIn {
    /// The clicks left, by when they come.
    clicks: Vec<(f64, bool)>,
    elapsed: f64,
    length: f64,
}

pub struct Sequencer {
    performance: Arc<Performance>,
    cues: Vec<Cue>,
    /// The first cue not reached yet.
    next: usize,
    position: f64,
    playing: bool,
    tempo: f64,
    count_in: bool,
    counting: Option<CountIn>,
    start: Option<f64>,
    end: Option<f64>,
    mix: Vec<Mix>,
    /// Keys held down, and by how many notes.
    sounding: Vec<(usize, u8, u32)>,
    /// Told at the start of the next stretch.
    pending: Vec<Sound>,
}

impl Sequencer {
    pub fn new(performance: Arc<Performance>) -> Self {
        let notes = performance.notes.iter().enumerate();
        let mut cues: Vec<Cue> = notes
            .flat_map(|(note, played)| {
                [(played.at, true), (played.end, false)].map(|(at, on)| Cue { at, note, on })
            })
            .collect();
        // A key is let go before it is struck again.
        cues.sort_by(|a, b| a.at.total_cmp(&b.at).then(a.on.cmp(&b.on)));
        Self {
            mix: vec![Mix::default(); performance.instruments.len()],
            performance,
            cues,
            next: 0,
            position: 0.,
            playing: false,
            tempo: 1.,
            count_in: false,
            counting: None,
            start: None,
            end: None,
            sounding: Vec::new(),
            pending: Vec::new(),
        }
    }

    /// Take over the tempo, count-in, mix and place of the sequencer this
    /// one replaces, but not whether it was playing.
    pub fn adopt(&mut self, old: &Self) {
        self.tempo = old.tempo;
        self.count_in = old.count_in;
        if self.mix.len() == old.mix.len() {
            self.mix.clone_from(&old.mix);
        }
        self.seek(old.position);
    }

    pub fn performance(&self) -> &Arc<Performance> {
        &self.performance
    }

    pub fn is_playing(&self) -> bool {
        self.playing
    }

    pub fn is_counting_in(&self) -> bool {
        self.counting.is_some()
    }

    /// Milliseconds at the written tempo.
    pub fn position(&self) -> f64 {
        self.position
    }

    /// Start, from the passage's start when outside it, or from the top when
    /// at the end.
    pub fn play(&mut self) {
        if self.playing {
            return;
        }
        if let Some((start, end)) = self.passage() {
            if !(start..end).contains(&self.position) {
                self.seek(start);
            }
        } else if self.position >= self.performance.length {
            self.seek(0.);
        }
        self.playing = true;
        if self.count_in {
            let mut length = 0.;
            let mut clicks = Vec::new();
            for (beat, lasts) in self
                .performance
                .count_in(self.position)
                .into_iter()
                .enumerate()
            {
                clicks.push((length, beat == 0));
                length += lasts;
            }
            self.counting = Some(CountIn {
                clicks,
                elapsed: 0.,
                length,
            });
        }
    }

    pub fn pause(&mut self) {
        self.playing = false;
        self.counting = None;
        self.silence(|_| true);
    }

    pub fn seek(&mut self, to: f64) {
        self.position = to.clamp(0., self.performance.length);
        self.next = self.cues.partition_point(|c| c.at < self.position);
        self.silence(|_| true);
    }

    pub fn tempo(&self) -> f64 {
        self.tempo
    }

    pub fn set_tempo(&mut self, tempo: f64) {
        self.tempo = tempo.clamp(TEMPO_STEPS[0], TEMPO_STEPS[TEMPO_STEPS.len() - 1]);
    }

    /// Go to the next faster or slower of [`TEMPO_STEPS`].
    pub fn step_tempo(&mut self, faster: bool) {
        let mut steps = TEMPO_STEPS.into_iter();
        let step = if faster {
            steps.find(|t| *t > self.tempo)
        } else {
            steps.rfind(|t| *t < self.tempo)
        };
        self.tempo = step.unwrap_or(self.tempo);
    }

    pub fn counts_in(&self) -> bool {
        self.count_in
    }

    pub fn set_count_in(&mut self, on: bool) {
        self.count_in = on;
    }

    /// The marked start and end of the passage.
    pub fn marks(&self) -> (Option<f64>, Option<f64>) {
        (self.start, self.end)
    }

    /// The passage that repeats, once both ends are marked.
    pub fn passage(&self) -> Option<(f64, f64)> {
        self.start.zip(self.end)
    }

    /// Start the passage with the measure under way. An end that is not
    /// after it is dropped.
    pub fn mark_start(&mut self) {
        let measure = self.performance.measure_at(self.position);
        self.start = measure.map(|m| m.at);
        self.end = self.end.filter(|end| self.start.is_some_and(|s| *end > s));
    }

    /// End the passage with the measure under way.
    pub fn mark_end(&mut self) {
        let measure = self.performance.measure_at(self.position);
        self.end = measure.map(|m| m.end.min(self.performance.length));
        self.start = self
            .start
            .filter(|start| self.end.is_some_and(|e| *start < e));
    }

    pub fn clear_marks(&mut self) {
        (self.start, self.end) = (None, None);
    }

    pub fn is_muted(&self, part: usize) -> bool {
        self.mix.get(part).is_some_and(|m| m.mute)
    }

    pub fn is_solo(&self, part: usize) -> bool {
        self.mix.get(part).is_some_and(|m| m.solo)
    }

    /// While any part is solo only those are heard, muted or not.
    pub fn is_audible(&self, part: usize) -> bool {
        if self.mix.iter().any(|m| m.solo) {
            self.is_solo(part)
        } else {
            !self.is_muted(part)
        }
    }

    pub fn toggle_mute(&mut self, part: usize) {
        if let Some(mix) = self.mix.get_mut(part) {
            mix.mute = !mix.mute;
            self.apply_mix();
        }
    }

    pub fn toggle_solo(&mut self, part: usize) {
        if let Some(mix) = self.mix.get_mut(part) {
            mix.solo = !mix.solo;
            self.apply_mix();
        }
    }

    fn apply_mix(&mut self) {
        let audible: Vec<bool> = (0..self.mix.len()).map(|p| self.is_audible(p)).collect();
        self.silence(|part| !audible[part]);
    }

    /// Let go of the keys held by the parts chosen.
    fn silence(&mut self, chosen: impl Fn(usize) -> bool) {
        let pending = &mut self.pending;
        self.sounding.retain(|&(part, key, _)| {
            if chosen(part) {
                pending.push(Sound::Off { part, key });
            }
            !chosen(part)
        });
    }

    /// Move on by `ms` of listening time. `out` gets the sounds of that
    /// stretch with how far into it they come.
    pub fn advance(&mut self, ms: f64, out: &mut Vec<(f64, Sound)>) {
        out.extend(self.pending.drain(..).map(|sound| (0., sound)));
        if !self.playing {
            return;
        }
        let mut done = 0.;
        if let Some(count) = &mut self.counting {
            let until = count.elapsed + ms * self.tempo;
            count.clicks.retain(|&(at, accent)| {
                let due = at < until;
                if due {
                    let after = ((at - count.elapsed) / self.tempo).max(0.);
                    out.push((after, Sound::Click { accent }));
                }
                !due
            });
            if until < count.length {
                count.elapsed = until;
                return;
            }
            done = (count.length - count.elapsed) / self.tempo;
            self.counting = None;
        }
        loop {
            let reach = self.position + (ms - done).max(0.) * self.tempo;
            // Past its end the passage has no hold.
            let passage = self.passage().filter(|p| self.position < p.1);
            let stop = passage.map_or(self.performance.length, |p| p.1);
            let until = reach.min(stop);
            while let Some(&cue) = self.cues.get(self.next).filter(|c| c.at < until) {
                self.next += 1;
                let after = done + (cue.at - self.position).max(0.) / self.tempo;
                self.play_cue(cue, after, out);
            }
            if reach < stop {
                self.position = reach;
                return;
            }
            done += (stop - self.position).max(0.) / self.tempo;
            self.seek(passage.map_or(stop, |p| p.0));
            out.extend(self.pending.drain(..).map(|sound| (done, sound)));
            if passage.is_none() {
                self.playing = false;
                return;
            }
        }
    }

    fn play_cue(&mut self, cue: Cue, after: f64, out: &mut Vec<(f64, Sound)>) {
        let note = self.performance.notes[cue.note];
        let (part, key) = (note.part, note.key);
        let held = self.sounding.iter().position(|h| (h.0, h.1) == (part, key));
        if cue.on {
            if !self.is_audible(part) {
                return;
            }
            // Two voices on one key: strike it again, and let go with the
            // last of them.
            match held {
                Some(at) => {
                    self.sounding[at].2 += 1;
                    out.push((after, Sound::Off { part, key }));
                }
                None => self.sounding.push((part, key, 1)),
            }
            let velocity = note.velocity;
            out.push((
                after,
                Sound::On {
                    part,
                    key,
                    velocity,
                },
            ));
        } else if let Some(at) = held {
            self.sounding[at].2 -= 1;
            if self.sounding[at].2 == 0 {
                self.sounding.swap_remove(at);
                out.push((after, Sound::Off { part, key }));
            }
        }
    }
}

#[cfg(test)]
#[path = "sequencer_tests.rs"]
mod tests;
