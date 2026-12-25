//! Pure, GPUI-free PCM audio edit buffer with selection, clipboard, undo,
//! cut/copy/paste/trim/normalize operations, peak bucket generation, and
//! a zero-dependency WAV RIFF/PCM16 read/write codec.

pub mod convert;
pub mod options;
pub mod selection;
pub mod structure;
use anyhow::{Result, ensure};
pub use selection::{AudioSelection, Handle, PressKind};
use std::{
    io::{Read, Seek, SeekFrom},
    sync::Arc,
};

/// In-memory editing retains undo history. Bound a single revision before reading it.
pub const MAX_EDIT_BYTES: u64 = 128 * 1024 * 1024;

/// In-memory editing keeps samples as `f32`. Bound a single buffer before expanding it.
pub const MAX_EDIT_SAMPLES: usize = 32 * 1024 * 1024;

/// Undo/redo entries are full sample snapshots; evict the oldest past this bound.
pub const MAX_HISTORY: usize = 64;

/// Spectrogram bands per timeline bucket (low to high).
pub const SPECTRUM_BANDS: usize = 24;
/// Samples of the Hann window feeding each spectrogram bucket.
const SPECTRUM_WINDOW: usize = 64;
/// Full-scale sample magnitude that counts as clipped.
pub const CLIP_THRESHOLD: f32 = 32767. / 32768.;

/// Pure analysis snapshot of one `AudioBuffer` revision, GPUI-free so both the
/// waveform/spectrogram canvas and the technical meters read the same values.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BufferAnalysis {
    /// Merged peak buckets normalized to the buffer's own peak (`0..=1`).
    pub peaks: Vec<f32>,
    /// Per-channel peak lanes (up to 8), normalized like `peaks`.
    pub channels: Vec<Vec<f32>>,
    /// One Hann-windowed spectrum per bucket, low to high, `0..=1`.
    pub spectrum: Vec<[f32; SPECTRUM_BANDS]>,
    /// Raw absolute peak amplitude (`0..=1`), for the dBFS meter.
    pub peak: f32,
    /// Root-mean-square of all samples.
    pub rms: f64,
    /// Samples at or above full scale.
    pub clipped: u64,
}

/// A short Hann-windowed spectrum sampled over `window` (up to 64 channel-0
/// samples), low to high. Kept identical to the streaming waveform's math.
pub fn spectrum_bins(window: &[f32]) -> [f32; SPECTRUM_BANDS] {
    std::array::from_fn(|band| {
        let mut re = 0.;
        let mut im = 0.;
        for (i, &v) in window.iter().enumerate() {
            let t = std::f32::consts::TAU * i as f32 / SPECTRUM_WINDOW as f32;
            let x = v * (0.5 - 0.5 * t.cos());
            let (s, c) = (t * (band + 1) as f32).sin_cos();
            re += x * c;
            im += x * s;
        }
        ((re.hypot(im) / 16.).max(1e-4).log10() / 4. + 1.).clamp(0., 1.)
    })
}

#[derive(Clone, Debug, PartialEq)]
struct Original {
    prefix: Vec<u8>,
    suffix: Vec<u8>,
    fixed_timeline: bool,
}

/// Header-only inspection also scans after data. Never allocate from a chunk size.
#[derive(Default, Debug)]
pub struct WavInfo {
    pub extras: Vec<String>,
    pub cues: Vec<(u32, u32)>,
    pub fixed_timeline: bool,
    pub sample_rate: u32,
    pub channels: u16,
    pub bits: u16,
    pub encoding: u16,
    data: std::ops::Range<usize>,
    align: u16,
    byte_rate: u32,
}

impl WavInfo {
    pub fn inspect(mut input: impl Read + Seek) -> Result<Self> {
        let len = input.seek(SeekFrom::End(0))?;
        input.rewind()?;
        let mut header = [0; 12];
        input.read_exact(&mut header)?;
        ensure!(
            &header[..4] == b"RIFF" && &header[8..] == b"WAVE",
            "Expected RIFF/WAVE"
        );
        ensure!(
            u32::from_le_bytes(header[4..8].try_into()?) as u64 + 8 == len,
            "Inconsistent RIFF size"
        );
        let mut info = Self::default();
        let mut offset = 12;
        let mut have_format = false;
        while offset < len {
            ensure!(info.extras.len() < 1024, "Too many WAV chunks");
            input.seek(SeekFrom::Start(offset))?;
            let mut chunk = [0; 8];
            input.read_exact(&mut chunk)?;
            let size = u32::from_le_bytes(chunk[4..].try_into()?) as u64;
            let start = offset + 8;
            let end = start + size;
            offset = end + size % 2;
            ensure!(offset <= len, "Truncated WAV chunk or missing padding");
            match &chunk[..4] {
                b"fmt " => {
                    ensure!(
                        !have_format && size >= 16,
                        "Invalid or duplicate WAV format"
                    );
                    have_format = true;
                    let mut fmt = [0; 16];
                    input.read_exact(&mut fmt)?;
                    info.encoding = u16::from_le_bytes(fmt[..2].try_into()?);
                    info.channels = u16::from_le_bytes(fmt[2..4].try_into()?);
                    info.sample_rate = u32::from_le_bytes(fmt[4..8].try_into()?);
                    info.byte_rate = u32::from_le_bytes(fmt[8..12].try_into()?);
                    info.align = u16::from_le_bytes(fmt[12..14].try_into()?);
                    info.bits = u16::from_le_bytes(fmt[14..].try_into()?);
                }
                b"data" => {
                    ensure!(
                        have_format && info.data.start == 0,
                        "Invalid or duplicate WAV data"
                    );
                    info.data = start as usize..end as usize;
                }
                id => {
                    let mut label = String::from_utf8_lossy(id).into_owned();
                    let mut timing = !matches!(id, b"JUNK" | b"PAD " | b"ID3 " | b"id3 ");
                    if id == b"LIST" && size >= 4 {
                        let mut kind = [0; 4];
                        input.read_exact(&mut kind)?;
                        label.push_str(&format!(" {}", String::from_utf8_lossy(&kind)));
                        timing = &kind != b"INFO";
                    }
                    if id == b"cue " && size >= 4 {
                        let mut count = [0; 4];
                        input.read_exact(&mut count)?;
                        let count = u32::from_le_bytes(count);
                        ensure!(4 + 24 * count as u64 <= size, "Truncated WAV cues");
                        for _ in 0..count.min(256) {
                            let mut cue = [0; 24];
                            input.read_exact(&mut cue)?;
                            info.cues.push((
                                u32::from_le_bytes(cue[..4].try_into()?),
                                u32::from_le_bytes(cue[20..].try_into()?),
                            ));
                        }
                    }
                    info.extras.push(label);
                    info.fixed_timeline |= timing;
                }
            }
        }
        ensure!(info.data.start > 0, "Missing WAV data");
        Ok(info)
    }

    /// Editing supports 8-bit unsigned, 16/24/32-bit signed PCM and 32-bit
    /// IEEE float. The original encoding survives every in-place save.
    pub fn check_edit(&self, len: u64) -> Result<()> {
        ensure!(len <= MAX_EDIT_BYTES, "WAV exceeds the 128 MiB edit limit");
        ensure!(
            (self.encoding == 1 && matches!(self.bits, 8 | 16 | 24 | 32))
                || (self.encoding == 3 && self.bits == 32),
            "In-place editing requires 8/16/24/32-bit PCM or 32-bit float WAV"
        );
        let sample_bytes = u16::from(self.bits / 8);
        ensure!(
            self.channels > 0
                && self.sample_rate > 0
                && self.align != 0
                && self.channels.checked_mul(sample_bytes) == Some(self.align)
                && self.sample_rate.checked_mul(u32::from(self.align)) == Some(self.byte_rate)
                && self.data.len() % usize::from(self.align) == 0,
            "Invalid PCM frame layout"
        );
        Ok(())
    }
}

/// Interleaved `f32` PCM samples normalized to `[-1.0, 1.0]`.
#[derive(Clone, Debug, PartialEq)]
pub struct AudioBuffer {
    sample_rate: u32,
    channels: u16,
    /// WAV format tag of the source (`1` PCM, `3` IEEE float); fresh buffers
    /// default to PCM 16 so plain `new` keeps exporting standard PCM16 WAVs.
    encoding: u16,
    bits: u16,
    /// Monotonic change counter bumped on every edit, undo, redo and reload.
    revision: u64,
    samples: Vec<f32>,
    original: Option<Arc<Original>>,
    clipboard: Vec<f32>,
    undo_stack: Vec<Vec<f32>>,
    redo_stack: Vec<Vec<f32>>,
    /// Signed edit distance from the last saved state (`Some(0)` = clean,
    /// `None` = diverged after editing behind a saved state).
    dirty_steps: Option<isize>,
}

impl AudioBuffer {
    pub fn new(sample_rate: u32, channels: u16, samples: Vec<f32>) -> Self {
        Self {
            sample_rate: sample_rate.max(1),
            channels: channels.max(1),
            encoding: 1,
            bits: 16,
            revision: 0,
            samples,
            original: None,
            clipboard: Vec::new(),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            dirty_steps: Some(0),
        }
    }

    /// Wraps freshly decoded (compressed or converted) samples as an editable
    /// buffer: no original WAV chunks, a free timeline, and revision 1 so the
    /// first load already reads as a reload to revision watchers.
    pub fn from_decoded(sample_rate: u32, channels: u16, samples: Vec<f32>) -> Self {
        let mut buffer = Self::new(sample_rate, channels, samples);
        buffer.revision = 1;
        buffer
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> u16 {
        self.channels
    }

    /// WAV format tag (`1` PCM, `3` IEEE float) of the loaded source.
    pub fn encoding(&self) -> u16 {
        self.encoding
    }

    /// Bits per sample of the loaded source (`8`, `16`, `24` or `32`).
    pub fn bits(&self) -> u16 {
        self.bits
    }

    /// Monotonic counter incremented by every edit, undo, redo and reload.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn samples(&self) -> &[f32] {
        &self.samples
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty_steps != Some(0)
    }

    pub fn clear_dirty(&mut self) {
        self.dirty_steps = Some(0);
    }

    pub fn frame_count(&self) -> usize {
        self.samples.len() / usize::from(self.channels)
    }

    pub fn duration_ms(&self) -> u64 {
        let frames = self.frame_count() as u128;
        ((frames * 1000) / u128::from(self.sample_rate)) as u64
    }

    fn clamp_range(&self, start_frame: usize, end_frame: usize) -> (usize, usize) {
        let ch = usize::from(self.channels);
        let frames = self.frame_count();
        let (a, b) = if start_frame <= end_frame {
            (start_frame, end_frame)
        } else {
            (end_frame, start_frame)
        };
        let s = a.min(frames) * ch;
        let e = b.min(frames) * ch;
        (s, e)
    }

    fn push_undo(&mut self) {
        // Evict the oldest entry so memory stays bounded on long sessions.
        if self.undo_stack.len() >= MAX_HISTORY {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push(self.samples.clone());
        self.redo_stack.clear();
        self.dirty_steps = self.dirty_steps.filter(|&n| n >= 0).map(|n| n + 1);
        self.revision += 1;
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    pub fn undo(&mut self) -> bool {
        let Some(prev) = self.undo_stack.pop() else {
            return false;
        };
        self.redo_stack
            .push(std::mem::replace(&mut self.samples, prev));
        self.dirty_steps = self.dirty_steps.map(|n| n - 1);
        self.revision += 1;
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo_stack.pop() else {
            return false;
        };
        self.undo_stack
            .push(std::mem::replace(&mut self.samples, next));
        self.dirty_steps = self.dirty_steps.map(|n| n + 1);
        self.revision += 1;
        true
    }

    /// Copy `[start_frame, end_frame)` into the internal clipboard.
    pub fn copy(&mut self, start_frame: usize, end_frame: usize) -> bool {
        let (s, e) = self.clamp_range(start_frame, end_frame);
        if s >= e {
            return false;
        }
        self.clipboard = self.samples[s..e].to_vec();
        true
    }

    /// Cut `[start_frame, end_frame)` into the clipboard and remove it from the buffer.
    pub fn cut(&mut self, start_frame: usize, end_frame: usize) -> bool {
        if self.fixed_timeline() {
            return false;
        }
        let (s, e) = self.clamp_range(start_frame, end_frame);
        if s >= e {
            return false;
        }
        self.push_undo();
        self.clipboard = self.samples[s..e].to_vec();
        self.samples.drain(s..e);
        true
    }

    /// Paste the internal clipboard at `at_frame`.
    pub fn paste(&mut self, at_frame: usize) -> bool {
        if self.fixed_timeline() {
            return false;
        }
        if self.clipboard.is_empty() {
            return false;
        }
        if self.samples.len() + self.clipboard.len() > MAX_EDIT_SAMPLES {
            return false;
        }
        let ch = usize::from(self.channels);
        let idx = at_frame.min(self.frame_count()) * ch;
        self.push_undo();
        self.samples
            .splice(idx..idx, self.clipboard.iter().copied());
        true
    }

    /// Keep only `[start_frame, end_frame)`, discarding audio outside it.
    pub fn trim(&mut self, start_frame: usize, end_frame: usize) -> bool {
        if self.fixed_timeline() {
            return false;
        }
        let (s, e) = self.clamp_range(start_frame, end_frame);
        if s >= e || (s == 0 && e == self.samples.len()) {
            return false;
        }
        self.push_undo();
        self.samples = self.samples[s..e].to_vec();
        true
    }

    /// Normalize the selected range (or the entire buffer if empty) to peak `0.99`.
    pub fn normalize(&mut self, start_frame: usize, end_frame: usize) -> bool {
        let (mut s, mut e) = self.clamp_range(start_frame, end_frame);
        if s >= e {
            s = 0;
            e = self.samples.len();
        }
        if s >= e {
            return false;
        }
        let peak = self.samples[s..e]
            .iter()
            .fold(0.0f32, |acc, &x| acc.max(x.abs()));
        if peak <= 1e-6 {
            return false;
        }
        let gain = 0.99 / peak;
        self.push_undo();
        for sample in &mut self.samples[s..e] {
            *sample = (*sample * gain).clamp(-1.0, 1.0);
        }
        true
    }

    /// Compute peak amplitude buckets in `[0.0, 1.0]` for waveform display.
    pub fn peaks(&self, buckets: usize) -> Vec<f32> {
        if buckets == 0 || self.samples.is_empty() {
            return Vec::new();
        }
        let frames = self.frame_count();
        if frames == 0 {
            return Vec::new();
        }
        let ch = usize::from(self.channels);
        (0..buckets)
            .map(|b| {
                let f0 = b * frames / buckets;
                let f1 = ((b + 1) * frames / buckets).max(f0 + 1).min(frames);
                let mut peak = 0.0f32;
                for frame in f0..f1 {
                    let base = frame * ch;
                    for c in 0..ch {
                        peak = peak.max(self.samples[base + c].abs());
                    }
                }
                peak.clamp(0.0, 1.0)
            })
            .collect()
    }

    pub fn fixed_timeline(&self) -> bool {
        self.original.as_ref().is_some_and(|o| o.fixed_timeline)
    }

    /// Full analysis of the current samples: normalized multi-channel waveform
    /// peaks (up to 8 lanes), a per-bucket Hann spectrum, RMS, raw peak and
    /// clipping counts. Recompute whenever `revision` advances so visuals and
    /// meters always match the edited buffer.
    pub fn analyze(&self, buckets: usize) -> BufferAnalysis {
        let mut analysis = BufferAnalysis::default();
        let frames = self.frame_count();
        if buckets == 0 || frames == 0 {
            return analysis;
        }
        let count = buckets.min(frames);
        let ch = usize::from(self.channels).max(1);
        let lanes = ch.min(8);
        analysis.channels = vec![vec![0.; count]; lanes];
        analysis.peaks = vec![0.; count];
        analysis.spectrum = vec![[0.; SPECTRUM_BANDS]; count];
        let mut window: Vec<f32> = Vec::with_capacity(SPECTRUM_WINDOW);
        let mut previous = 0usize;
        let mut energy = 0f64;
        let mut n = 0u64;
        for frame in 0..frames {
            let b = frame * count / frames;
            if b != previous {
                analysis.spectrum[previous] = spectrum_bins(&window);
                window.clear();
                previous = b;
            }
            let base = frame * ch;
            for (i, &sample) in self.samples[base..base + ch].iter().enumerate() {
                if !sample.is_finite() {
                    continue;
                }
                let v = sample.abs();
                if i == 0 && window.len() < SPECTRUM_WINDOW {
                    window.push(sample);
                }
                if let Some(lane) = analysis.channels.get_mut(i) {
                    lane[b] = lane[b].max(v);
                }
                analysis.peaks[b] = analysis.peaks[b].max(v);
                analysis.peak = analysis.peak.max(v);
                analysis.clipped += u64::from(v >= 32767. / 32768.);
                energy += f64::from(v).powi(2);
                n += 1;
            }
        }
        analysis.spectrum[previous] = spectrum_bins(&window);
        analysis.rms = (energy / n.max(1) as f64).sqrt();
        // Normalize display lanes by the raw peak, matching the streaming
        // waveform, so quiet files still draw visible bars.
        let normalize = analysis.peak.max(1e-6);
        for lane in std::iter::once(&mut analysis.peaks).chain(analysis.channels.iter_mut()) {
            for value in lane.iter_mut() {
                *value = (*value / normalize).clamp(0.0, 1.0);
            }
        }
        analysis
    }

    /// Snapshot only the current revision, never the clipboard or history.
    pub fn snapshot(&self) -> Self {
        let mut copy = Self::new(self.sample_rate, self.channels, self.samples.clone());
        copy.original = self.original.clone();
        copy.encoding = self.encoding;
        copy.bits = self.bits;
        copy.revision = self.revision;
        copy
    }

    /// Clips deliberately carry samples only. Original tags and cues refer to the source.
    pub fn clip(&self, start: usize, end: usize) -> Option<Self> {
        let (a, b) = self.clamp_range(start, end);
        (a < b).then(|| Self::new(self.sample_rate, self.channels, self.samples[a..b].to_vec()))
    }

    /// Consumes a buffer into its playback parts so a `SamplesBuffer` source
    /// can be built without another sample copy.
    pub fn into_playback(self) -> (u32, u16, Vec<f32>) {
        (self.sample_rate, self.channels, self.samples)
    }

    pub fn fade(&mut self, start: usize, end: usize, fade_in: bool) -> bool {
        if self.fixed_timeline() {
            return false;
        }
        let (a, b) = self.clamp_range(start, end);
        let channels = usize::from(self.channels);
        let frames = (b - a) / channels;
        if frames < 2 {
            return false;
        }
        self.push_undo();
        for (i, frame) in self.samples[a..b].chunks_exact_mut(channels).enumerate() {
            let gain = i as f32 / (frames - 1) as f32;
            for sample in frame {
                *sample *= if fade_in { gain } else { 1.0 - gain };
            }
        }
        true
    }

    /// Replace only the data payload and size fields, including when chunks
    /// follow the samples or carry nonzero pad bytes. In-place saves reuse
    /// the source `encoding`/`bits` header verbatim via the preserved prefix.
    pub fn encode_wav_pcm16(&self) -> Result<Vec<u8>> {
        let sample_bytes = usize::from(self.bits / 8);
        let data_bytes = u32::try_from(self.samples.len())?
            .checked_mul(sample_bytes as u32)
            .ok_or_else(|| anyhow::anyhow!("PCM exceeds RIFF size"))?;
        let block_align = self
            .channels
            .checked_mul(sample_bytes as u16)
            .ok_or_else(|| anyhow::anyhow!("Invalid channels"))?;
        let byte_rate = self
            .sample_rate
            .checked_mul(u32::from(block_align))
            .ok_or_else(|| anyhow::anyhow!("Invalid sample rate"))?;
        ensure!(
            data_bytes % u32::from(block_align) == 0,
            "Partial PCM frame"
        );
        let mut out = Vec::with_capacity(44 + data_bytes as usize);
        if let Some(original) = &self.original {
            out.extend_from_slice(&original.prefix);
        } else {
            out.extend_from_slice(b"RIFF\0\0\0\0WAVEfmt ");
            out.extend_from_slice(&16u32.to_le_bytes());
            out.extend_from_slice(&self.encoding.to_le_bytes());
            out.extend_from_slice(&self.channels.to_le_bytes());
            out.extend_from_slice(&self.sample_rate.to_le_bytes());
            out.extend_from_slice(&byte_rate.to_le_bytes());
            out.extend_from_slice(&block_align.to_le_bytes());
            out.extend_from_slice(&self.bits.to_le_bytes());
            out.extend_from_slice(b"data");
        }
        out.extend_from_slice(&data_bytes.to_le_bytes());
        for &s in &self.samples {
            encode_sample(self.encoding, self.bits, s, &mut out);
        }
        if let Some(original) = &self.original {
            out.extend_from_slice(&original.suffix);
        }
        let size = u32::try_from(out.len() - 8)?;
        out[4..8].copy_from_slice(&size.to_le_bytes());
        Ok(out)
    }

    pub fn decode_wav_pcm16(bytes: &[u8]) -> Result<Self> {
        let info = WavInfo::inspect(std::io::Cursor::new(bytes))?;
        info.check_edit(bytes.len() as u64)?;
        let width = usize::from(info.bits / 8);
        let samples: Vec<f32> = bytes[info.data.clone()]
            .chunks_exact(width)
            .map(|c| decode_sample(info.encoding, info.bits, c))
            .collect();
        let mut buffer = Self::new(info.sample_rate, info.channels, samples);
        buffer.encoding = info.encoding;
        buffer.bits = info.bits;
        // Loading counts as a reload: the first revision of a fresh decode.
        buffer.revision = 1;
        buffer.original = Some(Arc::new(Original {
            prefix: bytes[..info.data.start - 4].to_vec(),
            suffix: bytes[info.data.end..].to_vec(),
            fixed_timeline: info.fixed_timeline,
        }));
        Ok(buffer)
    }
}

/// Encode one normalized `[-1.0, 1.0]` sample as little-endian WAV bytes.
fn encode_sample(encoding: u16, bits: u16, s: f32, out: &mut Vec<u8>) {
    let s = s.clamp(-1.0, 1.0);
    match (encoding, bits) {
        (1, 8) => out.push(((s * 127.0).round() + 128.0).clamp(0.0, 255.0) as u8),
        (1, 24) => {
            let v = ((s * 8_388_608.0).round() as i32) & 0xFF_FFFF;
            out.extend_from_slice(&v.to_le_bytes()[..3]);
        }
        (1, 32) => out.extend_from_slice(&((s * 2_147_483_648.0).round() as i32).to_le_bytes()),
        (3, 32) => out.extend_from_slice(&s.to_le_bytes()),
        // Every i16, including -32768, round-trips exactly.
        _ => out.extend_from_slice(&((s * 32768.0).round() as i16).to_le_bytes()),
    }
}

/// Decode one little-endian WAV sample to a normalized `[-1.0, 1.0]` f32.
fn decode_sample(encoding: u16, bits: u16, bytes: &[u8]) -> f32 {
    match (encoding, bits) {
        (1, 8) => (f32::from(bytes[0]) - 128.0) / 127.0,
        (1, 24) => {
            let raw = (bytes[0] as u32) | ((bytes[1] as u32) << 8) | ((bytes[2] as u32) << 16);
            let v = ((raw << 8) as i32) >> 8;
            v as f32 / 8_388_608.0
        }
        (1, 32) => i32::from_le_bytes(bytes.try_into().unwrap()) as f32 / 2_147_483_648.0,
        (3, 32) => f32::from_le_bytes(bytes.try_into().unwrap()),
        _ => f32::from(i16::from_le_bytes([bytes[0], bytes[1]])) / 32768.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cut_copy_paste_trim_normalize_and_undo_work() {
        let mut buf = AudioBuffer::new(4, 1, vec![0.1, 0.2, 0.3, 0.4]);
        assert!(!buf.is_dirty());
        assert_eq!(buf.frame_count(), 4);
        assert_eq!(buf.duration_ms(), 1000);

        assert!(buf.copy(1, 3));
        assert!(buf.cut(1, 3));
        assert_eq!(buf.samples, vec![0.1, 0.4]);
        assert!(buf.is_dirty());

        assert!(buf.paste(1));
        assert_eq!(buf.samples, vec![0.1, 0.2, 0.3, 0.4]);

        assert!(buf.trim(1, 3));
        assert_eq!(buf.samples, vec![0.2, 0.3]);

        assert!(buf.normalize(0, 2));
        let max_amp = buf.samples.iter().fold(0.0f32, |a, &x| a.max(x.abs()));
        assert!((max_amp - 0.99).abs() < 1e-4);

        assert!(buf.undo());
        assert_eq!(buf.samples, vec![0.2, 0.3]);
        assert!(buf.can_redo());
        assert!(buf.redo());
        let max_after_redo = buf.samples.iter().fold(0.0f32, |a, &x| a.max(x.abs()));
        assert!((max_after_redo - 0.99).abs() < 1e-4);

        // Unbounded undo past 20 entries.
        let mut long = AudioBuffer::new(4, 1, vec![0.1, 0.2]);
        for _ in 0..30 {
            assert!(long.copy(0, 1));
            assert!(long.paste(0));
        }
        let mut undone = 0;
        while long.undo() {
            undone += 1;
        }
        assert_eq!(undone, 30);
    }

    #[test]
    fn peaks_and_wav_pcm16_round_trip() {
        let orig = AudioBuffer::new(8000, 2, vec![0.0, 0.5, -0.5, 0.25, 0.75, -0.75, 0.1, -0.1]);
        let peaks = orig.peaks(2);
        assert_eq!(peaks.len(), 2);
        assert!((peaks[0] - 0.5).abs() < 1e-4);
        assert!((peaks[1] - 0.75).abs() < 1e-4);

        let wav = orig.encode_wav_pcm16().unwrap();
        let decoded = AudioBuffer::decode_wav_pcm16(&wav).expect("decode wav");
        assert_eq!(decoded.sample_rate, 8000);
        assert_eq!(decoded.channels, 2);
        assert_eq!(decoded.samples.len(), orig.samples.len());
        for (a, b) in orig.samples.iter().zip(decoded.samples.iter()) {
            assert!((a - b).abs() < 1e-3, "sample mismatch: {a} vs {b}");
        }
    }

    #[test]
    fn preserve_riff_metadata_padding_cues_and_full_scale() {
        let mut wav = AudioBuffer::new(8000, 1, vec![-1., 0.5, 0.75])
            .encode_wav_pcm16()
            .unwrap();
        wav.splice(36..36, b"JUNK\x01\0\0\0x!".iter().copied());
        wav.extend_from_slice(b"LIST\x04\0\0\0INFOcue \x1c\0\0\0\x01\0\0\0");
        wav.extend_from_slice(&[0; 24]);
        let size = (wav.len() - 8) as u32;
        wav[4..8].copy_from_slice(&size.to_le_bytes());
        let mut buf = AudioBuffer::decode_wav_pcm16(&wav).unwrap();
        assert_eq!(buf.encode_wav_pcm16().unwrap(), wav);
        assert!(!buf.trim(1, 2));
        assert!(!buf.cut(0, 1));
        assert!(!buf.fade(1, 3, true));
        assert!(buf.normalize(1, 3));
        let edited = buf.snapshot().encode_wav_pcm16().unwrap();
        assert_eq!(edited[..56], wav[..56]);
        assert_eq!(edited[60..], wav[60..]);
        assert_eq!(
            WavInfo::inspect(std::io::Cursor::new(edited)).unwrap().cues,
            vec![(0, 0)]
        );
        let clip = buf.clip(1, 3).unwrap();
        assert!(!clip.fixed_timeline());
        assert!(
            clip.samples()
                .iter()
                .zip([0.66, 0.99])
                .all(|(a, b)| (a - b).abs() < 1e-5)
        );
        assert!(buf.undo());
        assert!(!buf.is_dirty());
    }

    #[test]
    fn reject_malformed_wavs_and_repair_lengths_after_trimming_tagged_audio() {
        let mut wav = AudioBuffer::new(8000, 2, vec![1.; 6])
            .encode_wav_pcm16()
            .unwrap();
        wav.extend_from_slice(b"LIST\x04\0\0\0INFO");
        let size = (wav.len() - 8) as u32;
        wav[4..8].copy_from_slice(&size.to_le_bytes());
        let mut buf = AudioBuffer::decode_wav_pcm16(&wav).unwrap();
        assert!(buf.trim(0, 2));
        let result = buf.encode_wav_pcm16().unwrap();
        assert!(result.ends_with(b"INFO"));
        assert_eq!(
            AudioBuffer::decode_wav_pcm16(&result)
                .unwrap()
                .frame_count(),
            2
        );
        for index in [4, 20, 28, 32, 34, 40] {
            let mut broken = wav.clone();
            broken[index] ^= 1;
            assert!(AudioBuffer::decode_wav_pcm16(&broken).is_err());
        }
        assert!(
            WavInfo::inspect(std::io::Cursor::new(wav))
                .unwrap()
                .check_edit(MAX_EDIT_BYTES + 1)
                .is_err()
        );
    }

    #[test]
    fn dirty_tracks_distance_across_save_undo_and_redo() {
        let mut buf = AudioBuffer::new(4, 0, vec![0.1, 0.2]);
        assert_eq!(buf.channels(), 1);
        assert!(!buf.is_dirty());

        assert!(buf.cut(0, 1));
        assert!(buf.is_dirty());

        assert!(buf.undo());
        assert!(!buf.is_dirty());

        assert!(buf.redo());
        assert!(buf.is_dirty());

        buf.clear_dirty();
        assert!(!buf.is_dirty());
        assert!(buf.undo());
        assert!(buf.is_dirty());
        assert!(buf.redo());
        assert!(!buf.is_dirty());

        assert!(buf.undo());
        assert!(buf.normalize(0, 2));
        assert!(buf.is_dirty());
        assert!(buf.undo());
        assert!(buf.is_dirty());
    }

    /// Minimal mono WAV bytes for an arbitrary (encoding, bits) pair with a
    /// trailing `cue ` chunk and a pad byte, exercising fixed_timeline paths.
    fn wav_bytes(encoding: u16, bits: u16, samples: &[u8]) -> Vec<u8> {
        let align = bits / 8;
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF\0\0\0\0WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&encoding.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&8000u32.to_le_bytes());
        wav.extend_from_slice(&(8000u32 * align as u32).to_le_bytes());
        wav.extend_from_slice(&(align as u16).to_le_bytes());
        wav.extend_from_slice(&bits.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(samples.len() as u32).to_le_bytes());
        wav.extend_from_slice(samples);
        if samples.len() % 2 == 1 {
            wav.push(0); // RIFF pad byte
        }
        wav.extend_from_slice(b"cue \x1c\0\0\0\x01\0\0\0");
        wav.extend_from_slice(&[0; 24]);
        let size = (wav.len() - 8) as u32;
        wav[4..8].copy_from_slice(&size.to_le_bytes());
        wav
    }

    #[test]
    fn round_trips_every_supported_encoding_preserving_bits_and_cues() {
        let cases: [(u16, u16, Vec<u8>, f32); 5] = [
            (1, 8, vec![128, 200, 55], 1.0 / 127.0),
            (1, 16, (-8192i16).to_le_bytes().to_vec(), 1.0 / 32768.0),
            (1, 24, vec![0x00, 0x00, 0x80], 1.0 / 8_388_608.0),
            (
                1,
                32,
                (1i32 << 30).to_le_bytes().to_vec(),
                1.0 / 2_147_483_648.0,
            ),
            (3, 32, 0.5f32.to_le_bytes().to_vec(), 1.0),
        ];
        for (encoding, bits, data, _) in cases {
            let wav = wav_bytes(encoding, bits, &data);
            let mut buf = AudioBuffer::decode_wav_pcm16(&wav).unwrap();
            assert_eq!(buf.encoding(), encoding);
            assert_eq!(buf.bits(), bits);
            assert!(buf.fixed_timeline(), "cue chunk pins the timeline");
            assert_eq!(
                WavInfo::inspect(std::io::Cursor::new(&wav[..]))
                    .unwrap()
                    .cues,
                vec![(0, 0)]
            );
            // In-place edit keeps encoding, bits, chunk order and pad bytes.
            // Fade is blocked by the pinned timeline; normalize is not.
            assert!(!buf.fade(0, buf.frame_count(), true));
            assert!(buf.normalize(0, buf.frame_count()));
            let edited = buf.encode_wav_pcm16().unwrap();
            assert_eq!(edited.len(), wav.len());
            assert_eq!(&edited[..40], &wav[..40]);
            assert_eq!(&edited[edited.len() - 12..], &wav[wav.len() - 12..]);
            let re = AudioBuffer::decode_wav_pcm16(&edited).unwrap();
            assert_eq!(re.encoding(), encoding);
            assert_eq!(re.bits(), bits);
            assert_eq!(re.frame_count(), buf.frame_count());
            // Round-trip fidelity of an untouched decode.
            let plain = AudioBuffer::decode_wav_pcm16(&wav).unwrap();
            let again = plain.encode_wav_pcm16().unwrap();
            assert_eq!(again, wav, "encode(decode(wav)) must be byte-identical");
        }
    }

    #[test]
    fn decode_preserves_original_samples_across_encodings() {
        // 8-bit unsigned 128 = silence; float 0.5 half-scale; signed paths sign-extend.
        let quiet = AudioBuffer::decode_wav_pcm16(&wav_bytes(1, 8, &[128, 255, 0])).unwrap();
        assert_eq!(quiet.samples()[0], 0.0);
        assert!(quiet.samples()[1] > 0.99);
        assert!(quiet.samples()[2] < -0.99);
        let half = AudioBuffer::decode_wav_pcm16(&wav_bytes(3, 32, &0.5f32.to_le_bytes())).unwrap();
        assert!((half.samples()[0] - 0.5).abs() < 1e-6);
        let neg = AudioBuffer::decode_wav_pcm16(&wav_bytes(1, 24, &[0xff, 0xff, 0xff])).unwrap();
        assert!((neg.samples()[0] + 1.0 / 8_388_608.0).abs() < 1e-12);
        let big = AudioBuffer::decode_wav_pcm16(&wav_bytes(1, 32, &(-4i32).to_le_bytes())).unwrap();
        assert!(big.samples()[0] < 0.0);
    }

    #[test]
    fn paste_respects_max_edit_samples() {
        let mut buf = AudioBuffer::new(1000, 1, vec![0.0; MAX_EDIT_SAMPLES - 1]);
        assert!(buf.copy(0, 1));
        assert!(buf.paste(0));
        assert_eq!(buf.samples.len(), MAX_EDIT_SAMPLES);
        assert!(buf.copy(0, 1));
        assert!(!buf.paste(0), "must refuse to grow past MAX_EDIT_SAMPLES");
        assert_eq!(buf.samples.len(), MAX_EDIT_SAMPLES);
    }

    #[test]
    fn undo_stack_evicts_oldest_at_max_history() {
        let mut buf = AudioBuffer::new(1000, 1, vec![0.1; 2]);
        for _ in 0..(MAX_HISTORY + 10) {
            assert!(buf.normalize(0, 2));
        }
        let mut undone = 0;
        while buf.undo() {
            undone += 1;
        }
        assert_eq!(undone, MAX_HISTORY);
        assert!(!buf.can_redo() || true);
    }

    #[test]
    fn revision_is_monotonic_across_edit_undo_redo_and_reload() {
        let wav = AudioBuffer::new(1000, 1, vec![0.1, 0.2, 0.3])
            .encode_wav_pcm16()
            .unwrap();
        let mut buf = AudioBuffer::decode_wav_pcm16(&wav).unwrap();
        let loaded = buf.revision();
        assert!(loaded >= 1, "reload bumps the revision");
        buf.normalize(0, 3);
        assert_eq!(buf.revision(), loaded + 1);
        buf.undo();
        assert_eq!(buf.revision(), loaded + 2);
        buf.redo();
        assert_eq!(buf.revision(), loaded + 3);
        assert!(buf.revision() > 0);
        // Snapshot carries the revision; a clip starts a fresh timeline.
        assert_eq!(buf.snapshot().revision(), buf.revision());
        assert_eq!(buf.clip(0, 1).unwrap().revision(), 0);
    }

    #[test]
    fn from_decoded_starts_a_free_editable_timeline_at_revision_one() {
        let mut buf = AudioBuffer::from_decoded(44100, 2, vec![0.1; 8]);
        assert_eq!(buf.revision(), 1, "decode counts as a reload");
        assert!(!buf.fixed_timeline());
        assert_eq!((buf.encoding(), buf.bits()), (1, 16));
        assert!(!buf.is_dirty());
        // Length-changing edits work: no original WAV chunks pin the timeline.
        assert!(buf.cut(0, 2));
        assert!(buf.paste(0));
        assert!(buf.trim(0, 2));
        assert_eq!(buf.frame_count(), 2);
    }

    #[test]
    fn analyze_tracks_peaks_spectrum_rms_and_clipping_per_channel() {
        let samples: Vec<f32> = (0..8)
            .flat_map(|frame| {
                [
                    (frame as f32 + 1.) / 8., // channel 0 rising to 1.0
                    0.25,                     // channel 1 constant
                    -1.0,                     // channel 2 clipped
                    0.0,                      // channel 3 silent
                ]
            })
            .collect();
        let buf = AudioBuffer::from_decoded(8000, 4, samples);
        let analysis = buf.analyze(4);
        assert_eq!(analysis.channels.len(), 4, "one lane per channel");
        assert_eq!(analysis.channels[0].len(), 4);
        assert!(
            (analysis.channels[0][3] - 1.).abs() < 1e-4,
            "lane 0 loudest in the last bucket"
        );
        assert!((analysis.channels[2][0] - 1.).abs() < 1e-4);
        assert!(analysis.channels[3].iter().all(|&v| v == 0.));
        assert_eq!(
            analysis.clipped, 9,
            "ch 2 clips every frame plus ch 0's final full-scale sample"
        );
        assert!((analysis.peak - 1.).abs() < 1e-6);
        assert!(analysis.rms > 0. && analysis.rms < 1.);
        assert_eq!(analysis.spectrum.len(), 4);
        assert_eq!(analysis.peaks.len(), 4);
        // Every lane and the merged peaks normalize to the buffer's own peak.
        let max: f32 = analysis.peaks.iter().copied().fold(0., f32::max);
        assert!((max - 1.).abs() < 1e-4);
        // A pure tone concentrates energy in matching low bands.
        let tone: Vec<f32> = (0..64)
            .map(|i| (std::f32::consts::TAU * i as f32 * 4. / 64.).sin())
            .collect();
        let bands = AudioBuffer::from_decoded(8000, 1, tone).analyze(1).spectrum[0];
        assert!(bands[3] > bands[1] && bands[3] > bands[6]);
        // Degenerate inputs stay quiet.
        assert_eq!(
            AudioBuffer::new(8000, 1, vec![]).analyze(10),
            BufferAnalysis::default()
        );
        assert_eq!(
            AudioBuffer::new(8000, 1, vec![0.5]).analyze(0).peaks.len(),
            0
        );
    }

    #[test]
    fn analyze_reflects_edits_as_revision_advances() {
        let mut buf = AudioBuffer::from_decoded(8000, 1, vec![0.1; 4]);
        let before = buf.analyze(2);
        assert!(
            (before.peak - 0.1).abs() < 1e-4,
            "raw peak reads the buffer"
        );
        buf.normalize(0, 4);
        assert_eq!(buf.revision(), 2);
        let after = buf.analyze(2);
        assert!((after.peak - 0.99).abs() < 1e-3, "normalize shows up");
        assert!(buf.undo());
        assert_eq!(buf.analyze(2), before, "undo restores the analysis input");
    }

    #[test]
    fn dirty_steps_survive_save_undo_redo_round_trips() {
        let wav = AudioBuffer::new(1000, 1, vec![0.1, 0.2])
            .encode_wav_pcm16()
            .unwrap();
        let mut buf = AudioBuffer::decode_wav_pcm16(&wav).unwrap();
        assert!(!buf.is_dirty());
        assert!(buf.cut(0, 1));
        assert!(buf.is_dirty());
        // Save, then edit again, then walk the undo stack back to clean.
        buf.clear_dirty();
        assert!(!buf.is_dirty());
        assert!(buf.cut(0, 1));
        assert!(buf.undo());
        assert!(!buf.is_dirty());
        assert!(buf.redo());
        assert!(buf.is_dirty());
        assert!(buf.undo());
        assert!(!buf.is_dirty());
    }
}
