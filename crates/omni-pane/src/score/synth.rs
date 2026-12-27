//! Sound for the Score tab (#669): macOS's built-in General MIDI synthesizer
//! playing what a [`Sequencer`] asks for. The system brings the sounds, so
//! nothing is bundled or fetched.
//!
//! [`ScoreSource`] runs the sequencer on the audio thread, block by block, so
//! a note starts on its own sample whatever the interface is doing.

#[cfg(target_os = "macos")]
use objc2_audio_toolbox::{
    AudioComponentDescription, AudioComponentFindNext, AudioComponentInstanceDispose,
    AudioComponentInstanceNew, AudioUnit, AudioUnitInitialize, AudioUnitRender,
    AudioUnitRenderActionFlags, AudioUnitSetProperty, MusicDeviceMIDIEvent,
    kAudioUnitManufacturer_Apple, kAudioUnitProperty_MaximumFramesPerSlice,
    kAudioUnitProperty_StreamFormat, kAudioUnitScope_Global, kAudioUnitScope_Output,
    kAudioUnitSubType_DLSSynth, kAudioUnitType_MusicDevice,
};
#[cfg(target_os = "macos")]
use objc2_core_audio_types::{
    AudioBuffer, AudioStreamBasicDescription, AudioTimeStamp, AudioTimeStampFlags,
    kAudioFormatFlagIsFloat, kAudioFormatFlagIsNonInterleaved, kAudioFormatFlagIsPacked,
    kAudioFormatLinearPCM,
};
use omni_core::score::{Performance, Sequencer, Sound};
use std::num::NonZero;
#[cfg(target_os = "macos")]
use std::ptr::{NonNull, null_mut};
use std::sync::{
    Arc, Mutex, MutexGuard, PoisonError, TryLockError,
    atomic::{AtomicBool, Ordering},
    mpsc::{SyncSender, sync_channel},
};
use std::time::Duration;

const SYNTH_UNAVAILABLE: &str = "The macOS instrument sounds are not available";
/// Frames made at a time: 5 ms, the most a seek or mute waits.
const BLOCK: usize = 256;
/// How long the last notes ring before an idle synthesizer rests.
const TAIL_SECONDS: usize = 4;
const PERCUSSION: u8 = 9;
/// Pitched channels of one synthesizer.
const PITCHED: usize = 15;
/// Synthesizers for one score, enough for 120 pitched parts.
const MAX_SYNTHS: usize = 8;
/// General MIDI's high and low wood blocks.
const CLICKS: (u8, u8) = (76, 77);
const NOTE_ON: u32 = 0x90;
const NOTE_OFF: u32 = 0x80;
const PROGRAM: u32 = 0xC0;

/// A sequencer shared between the interface and the audio thread. Both hold
/// it only for moments.
pub(crate) struct Deck {
    sequencer: Mutex<Sequencer>,
    closed: AtomicBool,
    /// Told on which thread the deck is freed.
    #[cfg(test)]
    freed: std::sync::OnceLock<std::sync::mpsc::Sender<std::thread::ThreadId>>,
}

#[cfg(test)]
impl Drop for Deck {
    fn drop(&mut self) {
        if let Some(freed) = self.freed.get() {
            let _ = freed.send(std::thread::current().id());
        }
    }
}

impl Deck {
    pub(super) fn new(sequencer: Sequencer) -> Arc<Self> {
        Arc::new(Self {
            sequencer: Mutex::new(sequencer),
            closed: AtomicBool::new(false),
            #[cfg(test)]
            freed: Default::default(),
        })
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, Sequencer> {
        self.sequencer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Stop the sound for good.
    pub(super) fn close(&self) {
        self.closed.store(true, Ordering::Relaxed);
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }
}

/// Play `deck` through the app's audio output. Blocks while the system
/// loads its instruments.
pub(super) fn connect(deck: Arc<Deck>) -> Result<(), String> {
    let output = crate::audio::shared_output()?;
    let source = ScoreSource::new(deck, output.config().sample_rate().get())?;
    output.mixer().add(source);
    Ok(())
}

/// Held while an instance starts or goes, and while one is sent a message.
/// macOS aborts the process when setting one up overlaps the disposal of
/// another (#685) or a `MusicDeviceMIDIEvent`, and a closed score is disposed
/// of on its own thread. The audio thread only tries it, and never waits.
static LIFECYCLE: Mutex<()> = Mutex::new(());

fn lifecycle() -> MutexGuard<'static, ()> {
    LIFECYCLE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The lock if nobody holds it, without waiting.
fn try_lifecycle() -> Option<MutexGuard<'static, ()>> {
    match LIFECYCLE.try_lock() {
        Ok(guard) => Some(guard),
        Err(TryLockError::Poisoned(poisoned)) => Some(poisoned.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

/// One instance of the system synthesizer, which has sixteen channels.
#[cfg(target_os = "macos")]
struct Synth(AudioUnit);

/// There is no such synthesizer elsewhere.
#[cfg(not(target_os = "macos"))]
enum Synth {}

#[cfg(not(target_os = "macos"))]
impl Synth {
    fn new(_: u32) -> Result<Self, String> {
        Err(SYNTH_UNAVAILABLE.into())
    }

    fn send(&mut self, _: &MutexGuard<'static, ()>, _: u32, _: u8, _: (u8, u8), _: usize) {
        match *self {}
    }

    fn render(&mut self, _: u64, _: &mut [[f32; BLOCK]; 2]) -> bool {
        match *self {}
    }
}

// SAFETY: an audio unit is not tied to a thread; `&mut self` keeps its use to
// one at a time.
#[cfg(target_os = "macos")]
unsafe impl Send for Synth {}

#[cfg(target_os = "macos")]
impl Synth {
    fn new(rate: u32) -> Result<Self, String> {
        let description = AudioComponentDescription {
            componentType: kAudioUnitType_MusicDevice,
            componentSubType: kAudioUnitSubType_DLSSynth,
            componentManufacturer: kAudioUnitManufacturer_Apple,
            componentFlags: 0,
            componentFlagsMask: 0,
        };
        let format = AudioStreamBasicDescription {
            mSampleRate: f64::from(rate),
            mFormatID: kAudioFormatLinearPCM,
            // The synthesizer takes no interleaved format.
            mFormatFlags: kAudioFormatFlagIsFloat
                | kAudioFormatFlagIsPacked
                | kAudioFormatFlagIsNonInterleaved,
            mBytesPerPacket: 4,
            mFramesPerPacket: 1,
            mBytesPerFrame: 4,
            mChannelsPerFrame: 2,
            mBitsPerChannel: 32,
            mReserved: 0,
        };
        let check = |status: i32| match status {
            0 => Ok(()),
            code => Err(format!("{SYNTH_UNAVAILABLE} ({code})")),
        };
        // SAFETY: the pointers are to live values of the types each call
        // expects, and `synth` disposes of the instance on every path.
        unsafe {
            let component = AudioComponentFindNext(null_mut(), NonNull::from(&description));
            if component.is_null() {
                return Err(SYNTH_UNAVAILABLE.into());
            }
            let mut unit: AudioUnit = null_mut();
            let made = {
                let _alone = lifecycle();
                AudioComponentInstanceNew(component, NonNull::from(&mut unit))
            };
            check(made)?;
            let synth = Self(unit);
            check(AudioUnitSetProperty(
                unit,
                kAudioUnitProperty_StreamFormat,
                kAudioUnitScope_Output,
                0,
                (&raw const format).cast(),
                size_of_val(&format) as u32,
            ))?;
            let frames = BLOCK as u32;
            check(AudioUnitSetProperty(
                unit,
                kAudioUnitProperty_MaximumFramesPerSlice,
                kAudioUnitScope_Global,
                0,
                (&raw const frames).cast(),
                size_of_val(&frames) as u32,
            ))?;
            let started = {
                let _alone = lifecycle();
                AudioUnitInitialize(unit)
            };
            // Disposing on failure takes the lock itself.
            check(started)?;
            Ok(synth)
        }
    }

    /// Send a MIDI message that takes effect `after` frames into the next
    /// block. Takes the [`LIFECYCLE`] guard the message must be sent under.
    fn send(
        &mut self,
        _alone: &MutexGuard<'static, ()>,
        status: u32,
        channel: u8,
        data: (u8, u8),
        after: usize,
    ) {
        let status = status | u32::from(channel);
        let (first, second) = (u32::from(data.0), u32::from(data.1));
        // SAFETY: the unit is live. A message it refuses is a missing note.
        unsafe { MusicDeviceMIDIEvent(self.0, status, first, second, after as u32) };
    }

    /// The next block, left and right; false when the unit fails.
    fn render(&mut self, frame: u64, out: &mut [[f32; BLOCK]; 2]) -> bool {
        /// An `AudioBufferList` of two.
        #[repr(C)]
        struct Buffers {
            count: u32,
            buffers: [AudioBuffer; 2],
        }
        // SAFETY: all-zero is a valid timestamp.
        let mut time: AudioTimeStamp = unsafe { std::mem::zeroed() };
        time.mSampleTime = frame as f64;
        time.mFlags = AudioTimeStampFlags::SampleTimeValid;
        let mut buffers = Buffers {
            count: 2,
            buffers: out.each_mut().map(|side| AudioBuffer {
                mNumberChannels: 1,
                mDataByteSize: size_of_val(side) as u32,
                mData: side.as_mut_ptr().cast(),
            }),
        };
        let mut flags = AudioUnitRenderActionFlags(0);
        // SAFETY: the buffers hold the block asked for, in the format set.
        let status = unsafe {
            AudioUnitRender(
                self.0,
                &mut flags,
                NonNull::from(&mut time),
                0,
                BLOCK as u32,
                NonNull::from(&mut buffers).cast(),
            )
        };
        status == 0
    }
}

#[cfg(target_os = "macos")]
impl Drop for Synth {
    fn drop(&mut self) {
        let _alone = lifecycle();
        // SAFETY: this is the only owner of the instance.
        unsafe { AudioComponentInstanceDispose(self.0) };
    }
}

/// Which synthesizer, and which of its channels.
type Place = (usize, u8);

/// Where the parts play.
struct Channels {
    /// By part; `None` for one without notes.
    parts: Vec<Option<Place>>,
    /// The instrument of each channel in use.
    programs: Vec<(Place, u8)>,
    synths: usize,
}

/// Give every pitched part with notes a channel of its own. Parts past the
/// last channel share one, with their own instrument where it has one.
fn channels(performance: &Performance) -> Channels {
    let mut heard = vec![false; performance.instruments.len()];
    for note in &performance.notes {
        if let Some(heard) = heard.get_mut(note.part) {
            *heard = true;
        }
    }
    let place = |slot: usize| {
        let channel = (slot % PITCHED) as u8;
        (slot / PITCHED, channel + u8::from(channel >= PERCUSSION))
    };
    let mut pitched: Vec<u8> = Vec::new();
    let mut programs = Vec::new();
    let mut shared = 0;
    let parts = performance.instruments.iter().zip(heard);
    let parts = parts.map(|(instrument, heard)| {
        if !heard {
            return None;
        }
        let program = instrument.program;
        if instrument.percussion {
            programs.push(((0, PERCUSSION), program));
            return Some((0, PERCUSSION));
        }
        if pitched.len() < MAX_SYNTHS * PITCHED {
            let own = place(pitched.len());
            pitched.push(program);
            programs.push((own, program));
            return Some(own);
        }
        let alike = pitched.iter().position(|p| *p == program);
        Some(place(alike.unwrap_or_else(|| {
            shared += 1;
            (shared - 1) % pitched.len()
        })))
    });
    Channels {
        parts: parts.collect(),
        // The count-in needs one even when no part does.
        synths: pitched.len().div_ceil(PITCHED).max(1),
        programs,
    }
}

/// The sound of a [`Deck`], silent while it is paused and over once it is
/// closed.
pub(super) struct ScoreSource {
    /// There until the source is dropped.
    player: Option<Box<Player>>,
    /// Takes the player to a thread that may wait: the mixer drops a source
    /// on the audio thread, and the player can hold the last of the deck.
    bin: SyncSender<Box<Player>>,
    rate: u32,
}

impl ScoreSource {
    pub(super) fn new(deck: Arc<Deck>, rate: u32) -> Result<Self, String> {
        let player = Box::new(Player::new(deck, rate)?);
        // Room for the one player, so sending it never waits.
        let (bin, emptied) = sync_channel(1);
        std::thread::Builder::new()
            .name("score-disposal".into())
            .spawn(move || drop(emptied.recv()))
            .map_err(|e| format!("{SYNTH_UNAVAILABLE} ({e})"))?;
        Ok(Self {
            player: Some(player),
            bin,
            rate,
        })
    }
}

impl Drop for ScoreSource {
    fn drop(&mut self) {
        if let Some(player) = self.player.take() {
            let _ = self.bin.try_send(player);
        }
    }
}

struct Player {
    deck: Arc<Deck>,
    synths: Vec<Synth>,
    channels: Vec<Option<Place>>,
    rate: u32,
    frame: u64,
    /// Frames made since the sequencer last played.
    idle: usize,
    /// Interleaved, as rodio takes it.
    block: [f32; BLOCK * 2],
    /// Samples of `block` handed out.
    used: usize,
    /// Due in this block, or held over while [`LIFECYCLE`] was taken.
    sounds: Vec<(f64, Sound)>,
}

impl Player {
    fn new(deck: Arc<Deck>, rate: u32) -> Result<Self, String> {
        let performance = deck.lock().performance().clone();
        let channels = channels(&performance);
        let mut synths = (0..channels.synths)
            .map(|_| Synth::new(rate))
            .collect::<Result<Vec<_>, _>>()?;
        {
            let alone = lifecycle();
            for ((synth, channel), program) in channels.programs {
                synths[synth].send(&alone, PROGRAM, channel, (program, 0), 0);
            }
        }
        Ok(Self {
            deck,
            synths,
            channels: channels.parts,
            rate,
            frame: 0,
            idle: usize::MAX,
            block: [0.; BLOCK * 2],
            used: BLOCK * 2,
            sounds: Vec::with_capacity(64),
        })
    }

    fn fill(&mut self) {
        self.used = 0;
        self.block = [0.; BLOCK * 2];
        let rate = f64::from(self.rate);
        let playing = {
            let mut sequencer = self.deck.lock();
            sequencer.advance(BLOCK as f64 * 1000. / rate, &mut self.sounds);
            sequencer.is_playing()
        };
        if playing || !self.sounds.is_empty() {
            self.idle = 0;
        } else if self.idle >= TAIL_SECONDS * self.rate as usize {
            return;
        } else {
            self.idle += BLOCK;
        }
        self.send_due(rate);
        let mut one = [[0.; BLOCK]; 2];
        for synth in &mut self.synths {
            if synth.render(self.frame, &mut one) {
                for (frame, sum) in self.block.chunks_exact_mut(2).enumerate() {
                    sum[0] += one[0][frame];
                    sum[1] += one[1][frame];
                }
            }
        }
        self.frame += BLOCK as u64;
    }

    /// Hand the synthesizers what is due. While another thread sets one up or
    /// disposes of one, the messages wait for a later block instead.
    fn send_due(&mut self, rate: f64) {
        if self.sounds.is_empty() {
            return;
        }
        let Some(alone) = try_lifecycle() else {
            // Late ones sound at once.
            self.sounds.iter_mut().for_each(|(after, _)| *after = 0.);
            return;
        };
        for (after, sound) in self.sounds.drain(..) {
            let after = ((after * rate / 1000.) as usize).min(BLOCK - 1);
            let (part, status, data) = match sound {
                Sound::On {
                    part,
                    key,
                    velocity,
                } => (Some(part), NOTE_ON, (key, velocity)),
                Sound::Off { part, key } => (Some(part), NOTE_OFF, (key, 0)),
                Sound::Click { accent: true } => (None, NOTE_ON, (CLICKS.0, 120)),
                Sound::Click { accent: false } => (None, NOTE_ON, (CLICKS.1, 95)),
            };
            let place = match part {
                Some(part) => self.channels.get(part).copied().flatten(),
                None => Some((0, PERCUSSION)),
            };
            if let Some((synth, channel)) = place {
                self.synths[synth].send(&alone, status, channel, data, after);
            }
        }
    }

    fn sample(&mut self) -> Option<f32> {
        if self.used == self.block.len() {
            // Between blocks, so a whole number of frames has been given.
            if self.deck.is_closed() {
                return None;
            }
            self.fill();
        }
        let sample = self.block[self.used];
        self.used += 1;
        Some(sample)
    }
}

impl Iterator for ScoreSource {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        self.player.as_mut()?.sample()
    }
}

impl rodio::Source for ScoreSource {
    fn current_span_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> rodio::ChannelCount {
        const { NonZero::new(2).unwrap() }
    }

    fn sample_rate(&self) -> rodio::SampleRate {
        NonZero::new(self.rate).unwrap_or(const { NonZero::new(44_100).unwrap() })
    }

    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

/// These render into memory; nothing reaches the speakers.
#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;
    use omni_core::score::{Instrument, PlayedNote};

    const RATE: u32 = 44_100;

    /// One test at a time: a synthesizer starting in another test would hold
    /// this one's notes back, and these listen for them on time.
    fn serial() -> MutexGuard<'static, ()> {
        static SERIAL: Mutex<()> = Mutex::new(());
        SERIAL.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A flute's note from 500 ms to 1000 ms, then a drum's at 1500 ms.
    fn deck(instruments: Vec<Instrument>) -> Arc<Deck> {
        let note = |at, part, key| PlayedNote {
            at,
            end: at + 500.,
            part,
            key,
            velocity: 100,
        };
        let last = instruments.len() - 1;
        let mut performance = Performance::default();
        performance.notes = vec![note(500., 0, 69), note(1500., last, 38)];
        performance.instruments = instruments;
        performance.length = 2000.;
        Deck::new(Sequencer::new(Arc::new(performance)))
    }

    fn flute_and_drums() -> Vec<Instrument> {
        let flute = Instrument {
            program: 73,
            percussion: false,
        };
        let drums = Instrument {
            program: 0,
            percussion: true,
        };
        vec![flute, drums]
    }

    /// The left channel of the next `ms`.
    fn listen(source: &mut ScoreSource, ms: usize) -> Vec<f32> {
        let frames = RATE as usize * ms / 1000;
        let samples: Vec<f32> = source.by_ref().take(frames * 2).collect();
        samples.into_iter().step_by(2).collect()
    }

    fn loudness(samples: &[f32]) -> f32 {
        (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt()
    }

    /// How much of one frequency is in `samples`.
    fn strength(samples: &[f32], hertz: f32) -> f32 {
        let turn = std::f32::consts::TAU * hertz / RATE as f32;
        let sum = |wave: fn(f32) -> f32| -> f32 {
            let parts = samples.iter().enumerate();
            parts.map(|(i, s)| s * wave(turn * i as f32)).sum()
        };
        sum(f32::sin).hypot(sum(f32::cos)) / samples.len() as f32
    }

    #[test]
    fn notes_sound_at_their_time_and_pitch_and_only_while_playing() {
        let _serial = serial();
        let deck = deck(flute_and_drums());
        let mut source = ScoreSource::new(deck.clone(), RATE).unwrap();
        assert_eq!(loudness(&listen(&mut source, 200)), 0., "paused");
        deck.lock().play();
        assert!(loudness(&listen(&mut source, 490)) < 1e-4, "nothing yet");
        listen(&mut source, 110);
        let held = listen(&mut source, 350);
        assert!(loudness(&held) > 0.005, "{}", loudness(&held));
        // A4 is 440 Hz: louder there than a semitone or an octave away.
        let a4 = strength(&held, 440.);
        for other in [220., 415.3, 466.2] {
            assert!(a4 > 5. * strength(&held, other), "{other} Hz");
        }
        listen(&mut source, 540);
        let drum = listen(&mut source, 150);
        assert!(loudness(&drum) > 0.005, "{}", loudness(&drum));
        // At rest again once the notes have rung out.
        listen(&mut source, 6000);
        assert!(!deck.lock().is_playing());
        assert_eq!(loudness(&listen(&mut source, 100)), 0.);
    }

    #[test]
    fn a_muted_part_is_silent_and_the_count_in_is_heard() {
        let _serial = serial();
        let deck = deck(flute_and_drums());
        let mut source = ScoreSource::new(deck.clone(), RATE).unwrap();
        {
            let mut sequencer = deck.lock();
            sequencer.toggle_mute(0);
            sequencer.toggle_mute(1);
            sequencer.play();
        }
        assert_eq!(loudness(&listen(&mut source, 2000)), 0.);
        deck.lock().set_count_in(true);
        deck.lock().play();
        assert!(loudness(&listen(&mut source, 200)) > 0.001);
    }

    #[test]
    fn a_closed_deck_ends_its_sound() {
        let _serial = serial();
        let deck = deck(flute_and_drums());
        let mut source = ScoreSource::new(deck.clone(), RATE).unwrap();
        deck.lock().play();
        listen(&mut source, 600);
        deck.close();
        assert!(source.count() < BLOCK * 2);
    }

    /// A note for every part.
    fn all_playing(instruments: Vec<Instrument>) -> Performance {
        let mut performance = Performance::default();
        let notes = (0..instruments.len()).map(|part| PlayedNote {
            at: 0.,
            end: 500.,
            part,
            key: 69,
            velocity: 100,
        });
        performance.notes = notes.collect();
        performance.instruments = instruments;
        performance.length = 500.;
        performance
    }

    #[test]
    fn parts_without_notes_get_no_synthesizer() {
        let _serial = serial();
        // Listed parts, of which the first and last have notes.
        let deck = deck(vec![Instrument::default(); 400]);
        let source = ScoreSource::new(deck, RATE).unwrap();
        let player = source.player.as_ref().unwrap();
        assert_eq!(player.synths.len(), 1);
        assert_eq!(
            (player.channels[0], player.channels[1], player.channels[399]),
            (Some((0, 0)), None, Some((0, 1)))
        );
    }

    #[test]
    fn many_parts_share_a_few_synthesizers() {
        let mut instruments = vec![Instrument::default(); 400];
        instruments[7].program = 73;
        instruments[399].program = 73;
        instruments[398].program = 12;
        let given = channels(&all_playing(instruments));
        assert_eq!(given.synths, MAX_SYNTHS);
        let places = given.parts.iter().flatten();
        assert!(places.clone().all(|(synth, _)| *synth < MAX_SYNTHS));
        assert_eq!(places.count(), 400, "all are heard");
        // One past the last channel joins its instrument, and changes none.
        assert_eq!(given.parts[399], given.parts[7]);
        assert_eq!(given.programs.len(), MAX_SYNTHS * PITCHED);
    }

    /// Starting one, disposing of one and sending to one all take the lock.
    #[test]
    fn notes_due_while_a_synthesizer_starts_are_sent_after_it() {
        let _serial = serial();
        let deck = deck(flute_and_drums());
        let mut source = ScoreSource::new(deck.clone(), RATE).unwrap();
        deck.lock().seek(500.);
        deck.lock().play();
        let starting = lifecycle();
        assert_eq!(loudness(&listen(&mut source, 100)), 0.);
        assert!(!source.player.as_ref().unwrap().sounds.is_empty());
        drop(starting);
        assert!(loudness(&listen(&mut source, 200)) > 0.005);
    }

    /// macOS aborts the process when these overlap (#685).
    #[test]
    fn synthesizers_come_and_go_on_several_threads() {
        let _serial = serial();
        std::thread::scope(|scope| {
            for _ in 0..6 {
                scope.spawn(|| {
                    for _ in 0..25 {
                        // Sends each part its instrument as it starts.
                        let parts = deck(flute_and_drums());
                        drop(ScoreSource::new(parts, RATE).unwrap());
                    }
                });
            }
        });
    }

    /// The mixer drops a source that ended on the audio thread.
    #[test]
    fn the_audio_thread_never_frees_the_deck() {
        let _serial = serial();
        let deck = deck(flute_and_drums());
        let (freed, told) = std::sync::mpsc::channel();
        deck.freed.set(freed).unwrap();
        let mut source = ScoreSource::new(deck.clone(), RATE).unwrap();
        deck.close();
        drop(deck);
        let audio = std::thread::spawn(move || {
            assert_eq!(source.next(), None);
            drop(source);
            std::thread::current().id()
        });
        let audio = audio.join().unwrap();
        let freed = told.recv_timeout(Duration::from_secs(10));
        assert_ne!(freed.expect("the deck leaks"), audio);
    }

    #[test]
    fn every_pitched_part_has_a_channel_of_its_own() {
        let _serial = serial();
        let mut instruments = vec![Instrument::default(); 32];
        instruments[3].percussion = true;
        let places: Vec<_> = channels(&all_playing(instruments.clone()))
            .parts
            .into_iter()
            .map(Option::unwrap)
            .collect();
        assert_eq!(places[3], (0, PERCUSSION));
        assert_eq!(
            (places[0], places[10], places[16]),
            ((0, 0), (0, 10), (1, 0))
        );
        let pitched: Vec<_> = places.iter().filter(|p| p.1 != PERCUSSION).collect();
        let distinct: std::collections::HashSet<_> = pitched.iter().collect();
        assert_eq!((pitched.len(), distinct.len()), (31, 31));
        // The last of them is heard too.
        instruments[31].program = 73;
        let deck = deck(instruments);
        let mut source = ScoreSource::new(deck.clone(), RATE).unwrap();
        deck.lock().seek(1500.);
        deck.lock().play();
        listen(&mut source, 100);
        assert!(loudness(&listen(&mut source, 300)) > 0.005);
    }

    /// Every part is muted, so this plays silence.
    #[test]
    #[ignore = "opens the audio output device"]
    fn the_output_device_drives_the_deck() {
        let _serial = serial();
        let deck = deck(flute_and_drums());
        {
            let mut sequencer = deck.lock();
            sequencer.toggle_mute(0);
            sequencer.toggle_mute(1);
            sequencer.play();
        }
        connect(deck.clone()).unwrap();
        std::thread::sleep(Duration::from_millis(1000));
        let position = deck.lock().position();
        deck.close();
        assert!((600. ..1200.).contains(&position), "{position} ms");
    }
}
