//! Pure, GPUI-free PCM audio edit buffer with selection, clipboard, undo,
//! cut/copy/paste/trim/normalize operations, peak bucket generation, and
//! a zero-dependency WAV RIFF/PCM16 read/write codec.

use anyhow::{Result, bail};

/// Interleaved `f32` PCM samples normalized to `[-1.0, 1.0]`.
#[derive(Clone, Debug, PartialEq)]
pub struct AudioBuffer {
    sample_rate: u32,
    channels: u16,
    samples: Vec<f32>,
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

    /// Encode the buffer as a 16-bit PCM RIFF/WAVE byte stream.
    pub fn encode_wav_pcm16(&self) -> Vec<u8> {
        let data_bytes = (self.samples.len() * 2) as u32;
        let byte_rate = self.sample_rate * u32::from(self.channels) * 2;
        let block_align = self.channels * 2;
        let riff_size = 36 + data_bytes;

        let mut out = Vec::with_capacity(44 + data_bytes as usize);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&riff_size.to_le_bytes());
        out.extend_from_slice(b"WAVE");
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes()); // PCM
        out.extend_from_slice(&self.channels.to_le_bytes());
        out.extend_from_slice(&self.sample_rate.to_le_bytes());
        out.extend_from_slice(&byte_rate.to_le_bytes());
        out.extend_from_slice(&block_align.to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_bytes.to_le_bytes());
        for &s in &self.samples {
            let clamped = s.clamp(-1.0, 1.0);
            let q = (clamped * i16::MAX as f32).round() as i16;
            out.extend_from_slice(&q.to_le_bytes());
        }
        out
    }

    /// Decode a standard 16-bit PCM RIFF/WAVE byte stream.
    pub fn decode_wav_pcm16(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
            bail!("Not a valid RIFF/WAVE file");
        }
        let mut offset = 12usize;
        let mut channels = 0u16;
        let mut sample_rate = 0u32;
        let mut bits_per_sample = 0u16;
        let mut audio_format = 0u16;
        let mut data_slice: Option<&[u8]> = None;

        while offset + 8 <= bytes.len() {
            let chunk_id = &bytes[offset..offset + 4];
            let chunk_size = u32::from_le_bytes([
                bytes[offset + 4],
                bytes[offset + 5],
                bytes[offset + 6],
                bytes[offset + 7],
            ]) as usize;
            let body_start = offset + 8;
            let body_end = body_start.saturating_add(chunk_size).min(bytes.len());
            if chunk_id == b"fmt " && body_end - body_start >= 16 {
                audio_format = u16::from_le_bytes([bytes[body_start], bytes[body_start + 1]]);
                channels = u16::from_le_bytes([bytes[body_start + 2], bytes[body_start + 3]]);
                sample_rate = u32::from_le_bytes([
                    bytes[body_start + 4],
                    bytes[body_start + 5],
                    bytes[body_start + 6],
                    bytes[body_start + 7],
                ]);
                bits_per_sample =
                    u16::from_le_bytes([bytes[body_start + 14], bytes[body_start + 15]]);
            } else if chunk_id == b"data" {
                data_slice = Some(&bytes[body_start..body_end]);
                break;
            }
            offset = body_end + (chunk_size % 2);
        }

        if audio_format != 1 || bits_per_sample != 16 || channels == 0 || sample_rate == 0 {
            bail!("Only 16-bit uncompressed PCM WAV files are supported for direct WAV editing");
        }
        let data = data_slice.ok_or_else(|| anyhow::anyhow!("Missing WAV data chunk"))?;
        let samples: Vec<f32> = data
            .chunks_exact(2)
            .map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / i16::MAX as f32)
            .collect();
        Ok(Self::new(sample_rate, channels, samples))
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

        let wav = orig.encode_wav_pcm16();
        let decoded = AudioBuffer::decode_wav_pcm16(&wav).expect("decode wav");
        assert_eq!(decoded.sample_rate, 8000);
        assert_eq!(decoded.channels, 2);
        assert_eq!(decoded.samples.len(), orig.samples.len());
        for (a, b) in orig.samples.iter().zip(decoded.samples.iter()) {
            assert!((a - b).abs() < 1e-3, "sample mismatch: {a} vs {b}");
        }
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
