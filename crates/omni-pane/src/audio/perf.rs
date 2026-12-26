//! `audio_open_peaks_30min` baseline: the symphonia decode + waveform peak
//! build (`super::decode_peaks`) against a synthetic 30-minute WAV.
//!
//! The fixture is a deterministic 44.1 kHz mono 16-bit PCM sine-ish WAV
//! (~158 MiB), written once outside the timed sections. Run with
//! `cargo test -p omni-pane perf_baseline -- --nocapture`.

use std::fs;
use std::io::Write as _;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::Instant;

fn bench(name: &'static str, warmup: usize, samples: usize, mut f: impl FnMut()) {
    for _ in 0..warmup {
        f();
    }
    let mut times = Vec::with_capacity(samples);
    for _ in 0..samples {
        let start = Instant::now();
        f();
        times.push(start.elapsed().as_secs_f64() * 1_000.0);
    }
    times.sort_by(|a, b| a.total_cmp(b));
    let min = times[0];
    let median = if samples % 2 == 0 {
        (times[samples / 2 - 1] + times[samples / 2]) / 2.0
    } else {
        times[samples / 2]
    };
    let p95_index = ((0.95 * samples as f64).ceil() as usize).saturating_sub(1);
    let p95 = times[p95_index.min(samples - 1)];
    println!("perf {name} median_ms={median:.2} p95_ms={p95:.2} min_ms={min:.2} samples={samples}");
}

/// A 30-minute 44.1 kHz mono 16-bit PCM WAV with a deterministic pulse
/// pattern (so peak/rms work is real, not flat).
fn write_wav(path: &std::path::Path, sample_rate: u32, seconds: u32) {
    let frames = sample_rate as u64 * seconds as u64;
    let data_bytes = frames * 2; // mono, 16-bit
    let file = fs::File::create(path).expect("create wav");
    let mut out = std::io::BufWriter::new(file);
    out.write_all(b"RIFF").unwrap();
    out.write_all(&(36 + data_bytes as u32).to_le_bytes())
        .unwrap();
    out.write_all(b"WAVE").unwrap();
    out.write_all(b"fmt ").unwrap();
    out.write_all(&16u32.to_le_bytes()).unwrap();
    out.write_all(&1u16.to_le_bytes()).unwrap(); // PCM
    out.write_all(&1u16.to_le_bytes()).unwrap(); // mono
    out.write_all(&sample_rate.to_le_bytes()).unwrap();
    out.write_all(&(sample_rate * 2).to_le_bytes()).unwrap(); // byte rate
    out.write_all(&2u16.to_le_bytes()).unwrap(); // block align
    out.write_all(&16u16.to_le_bytes()).unwrap(); // bits
    out.write_all(b"data").unwrap();
    out.write_all(&(data_bytes as u32).to_le_bytes()).unwrap();
    // A pulse every 1000 samples keeps the waveform statistics meaningful.
    let mut chunk = Vec::with_capacity(64 * 1024 * 2);
    let mut frame = 0u64;
    while frame < frames {
        let sample: i16 = if frame % 1000 == 0 {
            20_000
        } else {
            ((frame % 100) as i16 - 50) * 100
        };
        chunk.extend_from_slice(&sample.to_le_bytes());
        frame += 1;
        if chunk.len() >= 64 * 1024 {
            out.write_all(&chunk).unwrap();
            chunk.clear();
        }
    }
    out.write_all(&chunk).unwrap();
    out.flush().unwrap();
}

#[test]
fn perf_baseline_audio_open_peaks_30min() {
    let dir = std::env::temp_dir().join(format!("omni-perf-audio-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create fixture dir");
    let path = dir.join("perf-30min.wav");
    write_wav(&path, 44_100, 30 * 60);

    let active = Arc::new(AtomicU64::new(1));
    let preview = super::decode_peaks_preview(&path, 1, &active);
    assert!(preview.is_some(), "fixture decodes preview peaks");
    bench("audio_open_peaks_30min_preview", 1, 5, || {
        let wave = super::decode_peaks_preview(&path, 1, &active);
        assert!(wave.is_some(), "decode preview peaks");
    });

    let first = super::decode_peaks(&path, 1, &active);
    assert!(first.is_some(), "fixture decodes into peaks");

    bench("audio_open_peaks_30min", 1, 5, || {
        let wave = super::decode_peaks(&path, 1, &active);
        assert!(wave.is_some(), "decode peaks");
    });

    drop(active);
    let _ = fs::remove_dir_all(&dir);
}
