//! Pure, GPUI-free PCM audio edit buffer with selection, clipboard, undo,
//! cut/copy/paste/trim/normalize operations, peak bucket generation, and
//! a zero-dependency WAV RIFF/PCM16 read/write codec.

pub mod convert;
pub mod selection;
use anyhow::{Result, ensure};
pub use selection::{AudioSelection, Handle, PressKind};
use std::{
    io::{Read, Seek, SeekFrom},
    sync::Arc,
};

/// In-memory editing retains undo history. Bound a single revision before reading it.
pub const MAX_EDIT_BYTES: u64 = 128 * 1024 * 1024;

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

    pub fn check_edit(&self, len: u64) -> Result<()> {
        ensure!(len <= MAX_EDIT_BYTES, "WAV exceeds the 128 MiB edit limit");
        ensure!(
            self.encoding == 1 && self.bits == 16,
            "In-place editing requires 16-bit PCM WAV"
        );
        ensure!(
            self.channels > 0
                && self.sample_rate > 0
                && self.align != 0
                && self.channels.checked_mul(2) == Some(self.align)
                && self.sample_rate.checked_mul(self.align as u32) == Some(self.byte_rate)
                && self.data.len() % self.align as usize == 0,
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
            samples,
            original: None,
            clipboard: Vec::new(),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            dirty_steps: Some(0),
        }
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> u16 {
        self.channels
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
        self.undo_stack.push(self.samples.clone());
        self.redo_stack.clear();
        self.dirty_steps = self.dirty_steps.filter(|&n| n >= 0).map(|n| n + 1);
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
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo_stack.pop() else {
            return false;
        };
        self.undo_stack
            .push(std::mem::replace(&mut self.samples, next));
        self.dirty_steps = self.dirty_steps.map(|n| n + 1);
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

    /// Snapshot only the current revision, never the clipboard or history.
    pub fn snapshot(&self) -> Self {
        let mut copy = Self::new(self.sample_rate, self.channels, self.samples.clone());
        copy.original = self.original.clone();
        copy
    }

    /// Clips deliberately carry samples only. Original tags and cues refer to the source.
    pub fn clip(&self, start: usize, end: usize) -> Option<Self> {
        let (a, b) = self.clamp_range(start, end);
        (a < b).then(|| Self::new(self.sample_rate, self.channels, self.samples[a..b].to_vec()))
    }

    pub fn fade(&mut self, start: usize, end: usize, fade_in: bool) -> bool {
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
    /// follow the samples or carry nonzero pad bytes.
    pub fn encode_wav_pcm16(&self) -> Result<Vec<u8>> {
        let data_bytes = u32::try_from(self.samples.len())?
            .checked_mul(2)
            .ok_or_else(|| anyhow::anyhow!("PCM exceeds RIFF size"))?;
        let block_align = self
            .channels
            .checked_mul(2)
            .ok_or_else(|| anyhow::anyhow!("Invalid channels"))?;
        let byte_rate = self
            .sample_rate
            .checked_mul(block_align as u32)
            .ok_or_else(|| anyhow::anyhow!("Invalid sample rate"))?;
        ensure!(data_bytes % block_align as u32 == 0, "Partial PCM frame");
        let mut out = Vec::with_capacity(44 + data_bytes as usize);
        if let Some(original) = &self.original {
            out.extend_from_slice(&original.prefix);
        } else {
            out.extend_from_slice(b"RIFF\0\0\0\0WAVEfmt ");
            out.extend_from_slice(&16u32.to_le_bytes());
            out.extend_from_slice(&1u16.to_le_bytes());
            out.extend_from_slice(&self.channels.to_le_bytes());
            out.extend_from_slice(&self.sample_rate.to_le_bytes());
            out.extend_from_slice(&byte_rate.to_le_bytes());
            out.extend_from_slice(&block_align.to_le_bytes());
            out.extend_from_slice(&16u16.to_le_bytes());
            out.extend_from_slice(b"data");
        }
        out.extend_from_slice(&data_bytes.to_le_bytes());
        for &s in &self.samples {
            // Every i16, including -32768, round-trips exactly.
            out.extend_from_slice(&((s * 32768.0).round() as i16).to_le_bytes());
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
        let samples = bytes[info.data.clone()]
            .chunks_exact(2)
            .map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0)
            .collect();
        let mut buffer = Self::new(info.sample_rate, info.channels, samples);
        buffer.original = Some(Arc::new(Original {
            prefix: bytes[..info.data.start - 4].to_vec(),
            suffix: bytes[info.data.end..].to_vec(),
            fixed_timeline: info.fixed_timeline,
        }));
        Ok(buffer)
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
        assert!(buf.fade(1, 3, true));
        let edited = buf.snapshot().encode_wav_pcm16().unwrap();
        assert_eq!(edited[..56], wav[..56]);
        assert_eq!(edited[60..], wav[60..]);
        assert_eq!(
            WavInfo::inspect(std::io::Cursor::new(edited)).unwrap().cues,
            vec![(0, 0)]
        );
        let clip = buf.clip(1, 3).unwrap();
        assert!(!clip.fixed_timeline());
        assert_eq!(clip.samples(), &[0., 0.75]);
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
}
