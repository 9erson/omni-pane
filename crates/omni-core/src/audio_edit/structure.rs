//! Splitting one recording into numbered tracks and merging several into one
//! (#640). Planning is pure; only validated numbers reach FFmpeg's filter graph.

use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow, ensure};

use super::convert::{self, Stage, Target};
use super::options::{AudioExportOptions, sample_rates};
use crate::tools::{Encoders, ToolId};

/// Longest silence gap or crossfade a merge accepts.
pub const MAX_JOIN_MS: u64 = 10_000;
/// Most files one merge takes.
pub const MAX_MERGE_INPUTS: usize = 100;
/// Most tracks one split writes.
pub const MAX_SEGMENTS: usize = 999;
/// Markers closer than this are the same boundary seen by two readers.
const SAME_MARKER_MS: u64 = 50;
/// Longest track title kept in a file name, in bytes.
const MAX_TITLE_BYTES: usize = 120;

/// A boundary read from chapters, cues or placed by the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SplitMarker {
    pub at_ms: u64,
    pub title: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SplitSegment {
    pub start_ms: u64,
    pub end_ms: u64,
    /// File stem such as `01 - Intro`, safe to use as one path component.
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioSplitPlan {
    pub segments: Vec<SplitSegment>,
}

impl AudioSplitPlan {
    /// Order the markers into back-to-back segments covering the whole file.
    /// Audio before the first marker becomes a leading track.
    pub fn new(markers: &[SplitMarker], duration_ms: u64) -> Result<Self, String> {
        if duration_ms == 0 {
            return Err("The audio duration is unknown".into());
        }
        let mut sorted: Vec<&SplitMarker> =
            markers.iter().filter(|m| m.at_ms < duration_ms).collect();
        sorted.sort_by_key(|m| m.at_ms);
        let mut starts: Vec<(u64, Option<&str>)> = Vec::new();
        for marker in sorted {
            let title = marker.title.as_deref();
            match starts.last_mut() {
                Some(last) if marker.at_ms - last.0 < SAME_MARKER_MS => {
                    last.1 = last.1.or(title);
                }
                _ => starts.push((marker.at_ms, title)),
            }
        }
        match starts.first_mut() {
            Some(first) if first.0 < SAME_MARKER_MS => first.0 = 0,
            Some(_) => starts.insert(0, (0, Some("Intro"))),
            None => {}
        }
        if starts.len() < 2 {
            return Err("No markers, cues or chapters divide this audio".into());
        }
        if starts.len() > MAX_SEGMENTS {
            return Err(format!("Splitting is limited to {MAX_SEGMENTS} tracks"));
        }
        let width = starts.len().to_string().len().max(2);
        let segments = starts
            .iter()
            .enumerate()
            .map(|(index, (start_ms, title))| {
                let number = index + 1;
                let title = title
                    .map(sanitize_title)
                    .filter(|t| !t.is_empty())
                    .unwrap_or_else(|| format!("Track {number}"));
                SplitSegment {
                    start_ms: *start_ms,
                    end_ms: starts.get(index + 1).map_or(duration_ms, |next| next.0),
                    name: format!("{number:0width$} - {title}"),
                }
            })
            .collect();
        Ok(Self { segments })
    }

    /// Encode segment `index` of `source` and hand it to `publish` with the
    /// wanted sibling name; `publish` must never replace an existing file.
    pub fn export_segment(
        &self,
        index: usize,
        source: &Path,
        options: &AudioExportOptions,
        cancelled: &dyn Fn() -> bool,
        publish: &dyn Fn(&Path, &Path) -> Result<PathBuf, String>,
    ) -> Result<PathBuf> {
        let segment = self.segments.get(index).context("No such track")?;
        let parent = source.parent().context("Missing folder")?;
        let stage = Stage::new(parent)?;
        let mut options = options.clone();
        // The last track runs to the real end: probed durations can be short.
        let end = (index + 1 < self.segments.len()).then_some(segment.end_ms);
        options.trim_ms = Some((segment.start_ms, end));
        options.preserve_tags = false;
        let staged = convert::export_with_options(source, &stage, &options, cancelled)?;
        ensure!(!cancelled(), "Cancelled");
        let wanted = parent.join(format!("{}.{}", segment.name, options.target.extension()));
        publish(&staged, &wanted).map_err(|e| anyhow!(e))
    }
}

/// A title as one visible, portable file-name component.
fn sanitize_title(title: &str) -> String {
    let mut clean: String = title
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
            c if c.is_control() => ' ',
            // Bidirectional overrides can disguise an extension.
            '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => ' ',
            c => c,
        })
        .collect();
    while clean.len() > MAX_TITLE_BYTES {
        clean.pop();
    }
    clean
        .trim_matches(|c: char| c.is_whitespace() || c == '.')
        .to_owned()
}

/// What a merge needs to know about one file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioInput {
    pub path: PathBuf,
    pub duration_ms: u64,
    pub sample_rate: u32,
    pub channels: u32,
}

impl AudioInput {
    /// Read the first audio stream of `path` with FFprobe.
    pub fn probe(path: &Path, cancelled: &dyn Fn() -> bool) -> Result<Self> {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let report = convert::probe(path, cancelled)
            .with_context(|| format!("Cannot read '{name}' as audio"))?;
        let stream = report["streams"]
            .as_array()
            .and_then(|streams| streams.iter().find(|s| s["codec_type"] == "audio"))
            .with_context(|| format!("'{name}' has no audio stream"))?;
        let seconds = stream["duration"]
            .as_str()
            .or_else(|| report["format"]["duration"].as_str())
            .and_then(|s| s.parse::<f64>().ok())
            .with_context(|| format!("'{name}' has no known duration"))?;
        Ok(Self {
            path: path.to_path_buf(),
            duration_ms: (seconds * 1000.0).round() as u64,
            sample_rate: stream["sample_rate"]
                .as_str()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0),
            channels: stream["channels"].as_u64().unwrap_or(0) as u32,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Join {
    #[default]
    Butt,
    Gap(u64),
    Crossfade(u64),
}

/// Inputs in playback order, harmonized to one sample rate and layout.
#[derive(Clone, Debug, PartialEq)]
pub struct AudioConcatPlan {
    pub inputs: Vec<AudioInput>,
    pub join: Join,
    pub options: AudioExportOptions,
    pub sample_rate: u32,
    pub channels: u8,
}

impl AudioConcatPlan {
    /// Unless `options` chooses them, the highest input rate and the widest
    /// layout (up to stereo) win, so no input loses detail needlessly.
    pub fn new(
        inputs: Vec<AudioInput>,
        join: Join,
        options: AudioExportOptions,
    ) -> Result<Self, String> {
        options.validate()?;
        if !(2..=MAX_MERGE_INPUTS).contains(&inputs.len()) {
            return Err(format!("Merge takes 2 to {MAX_MERGE_INPUTS} audio files"));
        }
        for input in &inputs {
            if input.duration_ms == 0 || input.sample_rate == 0 || input.channels == 0 {
                let name = input.path.file_name().unwrap_or_default();
                return Err(format!(
                    "'{}' is not a usable audio stream",
                    name.to_string_lossy()
                ));
            }
        }
        match join {
            Join::Gap(ms) | Join::Crossfade(ms) if ms > MAX_JOIN_MS => {
                return Err(format!(
                    "Gap or crossfade is limited to {} s",
                    MAX_JOIN_MS / 1000
                ));
            }
            Join::Crossfade(ms) => {
                let last = inputs.len() - 1;
                // Inner files fade at both ends.
                let short = inputs.iter().enumerate().any(|(i, input)| {
                    let fades = if i == 0 || i == last { 1 } else { 2 };
                    input.duration_ms < ms * fades
                });
                if short {
                    return Err("The crossfade is longer than one of the files allows".into());
                }
            }
            _ => {}
        }
        let highest = inputs.iter().map(|i| i.sample_rate).max().unwrap_or(0);
        let sample_rate =
            options
                .sample_rate
                .unwrap_or_else(|| match sample_rates(options.target) {
                    [only] => *only,
                    [.., max] if highest > *max && *max < 96_000 => *max,
                    _ => highest,
                });
        let channels = options
            .channels
            .unwrap_or_else(|| inputs.iter().map(|i| i.channels).max().unwrap_or(1).min(2) as u8);
        Ok(Self {
            inputs,
            join,
            options,
            sample_rate,
            channels,
        })
    }

    pub fn total_ms(&self) -> u64 {
        let sum: u64 = self.inputs.iter().map(|i| i.duration_ms).sum();
        let joins = self.inputs.len() as u64 - 1;
        match self.join {
            Join::Butt => sum,
            Join::Gap(ms) => sum + ms * joins,
            Join::Crossfade(ms) => sum.saturating_sub(ms * joins),
        }
    }

    /// The filter graph from every input to `[out]`, ending with `tail`
    /// (loudness and gain filters, or empty).
    fn filter_graph(&self, tail: &str) -> String {
        let layout = if self.channels == 1 { "mono" } else { "stereo" };
        let seconds = |ms: u64| format!("{}.{:03}", ms / 1000, ms % 1000);
        let last = self.inputs.len() - 1;
        let mut graph = String::new();
        for i in 0..=last {
            graph += &format!(
                "[{i}:a:0]aresample={},aformat=sample_fmts=fltp:channel_layouts={layout},asetpts=PTS-STARTPTS",
                self.sample_rate
            );
            if let Join::Gap(ms) = self.join
                && ms > 0
                && i < last
            {
                graph += &format!(",apad=pad_dur={}", seconds(ms));
            }
            graph += &format!("[a{i}];");
        }
        match self.join {
            Join::Crossfade(ms) if ms > 0 => {
                let mut joined = "a0".to_owned();
                for i in 1..=last {
                    graph += &format!("[{joined}][a{i}]acrossfade=d={}[x{i}];", seconds(ms));
                    joined = format!("x{i}");
                }
                graph += &format!("[{joined}]");
            }
            _ => {
                for i in 0..=last {
                    graph += &format!("[a{i}]");
                }
                graph += &format!("concat=n={}:v=0:a=1[joined];[joined]", last + 1);
            }
        }
        graph += if tail.is_empty() { "anull" } else { tail };
        graph + "[out]"
    }

    /// FFmpeg arguments after the inputs, shared with the single-file export.
    fn output_args(&self, encoders: &Encoders) -> Result<Vec<std::ffi::OsString>, String> {
        let mut options = self.options.clone();
        options.trim_ms = None;
        options.preserve_tags = false;
        let mut args = options
            .ffmpeg_args(encoders, Some(self.sample_rate))?
            .output;
        // A mapped filter graph takes no `-af`, so those filters join the graph.
        let mut tail = String::new();
        if let Some(at) = args.iter().position(|a| a == "-af") {
            tail = args.remove(at + 1).to_string_lossy().into_owned();
            args.remove(at);
        }
        let mut all: Vec<std::ffi::OsString> = vec![
            "-filter_complex".into(),
            self.filter_graph(&tail).into(),
            "-map".into(),
            "[out]".into(),
        ];
        all.extend(args);
        Ok(all)
    }

    /// Encode the merged file into `stage`; publishing is the caller's.
    pub fn export(&self, stage: &Stage, cancelled: &dyn Fn() -> bool) -> Result<PathBuf> {
        let args = self
            .output_args(&convert::probe_encoders())
            .map_err(|e| anyhow!(e))?;
        let mut command = convert::tool(ToolId::Ffmpeg)?.args(["-n", "-xerror"]);
        for input in &self.inputs {
            command = command
                .args(["-format_whitelist", convert::INPUT_FORMATS, "-i"])
                .arg(crate::file_ops::canonical(&input.path)?);
        }
        let output = stage.output(&format!("audio.{}", self.options.target.extension()));
        let command = command
            .args(args)
            .args(["-bitexact", "-fs"])
            .arg(MAX_MERGE_BYTES.to_string())
            .arg(&output)
            .output(&output);
        convert::run_within(command, MAX_MERGE_BYTES, MERGE_TIMEOUT, cancelled)?;
        ensure!(
            (1..MAX_MERGE_BYTES).contains(&fs::metadata(&output)?.len()),
            "Empty or oversized audio result"
        );
        // A shortfall means an input was cut off or could not be decoded.
        let written = AudioInput::probe(&output, cancelled)?.duration_ms;
        let expected = self.total_ms();
        let tolerance = (expected / 33).max(1_000);
        ensure!(
            written.abs_diff(expected) <= tolerance,
            "The merged audio is {written} ms long instead of {expected} ms"
        );
        Ok(output)
    }
}

/// A merge may be a whole programme of uncompressed audio.
const MAX_MERGE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MERGE_TIMEOUT: Duration = Duration::from_secs(600);

/// The formats the local FFmpeg can write, in menu order.
pub fn writable_targets(encoders: &Encoders) -> Vec<Target> {
    [
        Target::Wav(16),
        Target::Flac,
        Target::Aac,
        Target::Alac,
        Target::Mp3,
        Target::Opus,
        Target::Vorbis,
        Target::Aiff,
        Target::Caf,
        Target::M4r,
        Target::Wma,
        Target::Ac3,
        Target::Amr,
    ]
    .into_iter()
    .filter(|&target| {
        AudioExportOptions::new(target)
            .ffmpeg_args(encoders, Some(44_100))
            .is_ok()
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio_edit::AudioBuffer;

    fn marker(at_ms: u64, title: &str) -> SplitMarker {
        SplitMarker {
            at_ms,
            title: (!title.is_empty()).then(|| title.to_owned()),
        }
    }

    #[test]
    fn split_segments_are_ordered_contiguous_and_deterministic() {
        let markers = [
            marker(7_000, "Outro"),
            marker(3_000, ""),
            marker(3_010, "Chapter 1"),
            marker(3_000, ""),
            marker(12_000, "Past the end"),
        ];
        let plan = AudioSplitPlan::new(&markers, 10_000).unwrap();
        let got: Vec<_> = plan
            .segments
            .iter()
            .map(|s| (s.start_ms, s.end_ms, s.name.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                (0, 3_000, "01 - Intro"),
                (3_000, 7_000, "02 - Chapter 1"),
                (7_000, 10_000, "03 - Outro"),
            ]
        );
        assert_eq!(plan, AudioSplitPlan::new(&markers, 10_000).unwrap());
    }

    #[test]
    fn hostile_and_duplicate_titles_stay_single_distinct_file_names() {
        let long = "é".repeat(400);
        let markers = [
            marker(0, "../../etc/passwd"),
            marker(1_000, "a\0b\n:c"),
            marker(2_000, "  ... "),
            marker(3_000, "Same"),
            marker(4_000, "Same"),
            marker(5_000, &long),
        ];
        let plan = AudioSplitPlan::new(&markers, 6_000).unwrap();
        let names: Vec<_> = plan.segments.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names[0], "01 - -..-etc-passwd");
        assert_eq!(names[1], "02 - a b -c");
        assert_eq!(names[2], "03 - Track 3");
        assert_eq!((names[3], names[4]), ("04 - Same", "05 - Same"));
        for name in names {
            assert_eq!(Path::new(name).file_name(), Some(name.as_ref()));
            assert!(name.len() <= 130);
        }
    }

    #[test]
    fn audio_without_an_inner_boundary_is_not_split() {
        for markers in [vec![], vec![marker(0, "Only")], vec![marker(9_000, "")]] {
            assert!(AudioSplitPlan::new(&markers, 9_000).is_err());
        }
        assert!(AudioSplitPlan::new(&[marker(5, "")], 0).is_err());
    }

    fn input(duration_ms: u64, sample_rate: u32, channels: u32) -> AudioInput {
        AudioInput {
            path: "a.wav".into(),
            duration_ms,
            sample_rate,
            channels,
        }
    }

    fn concat(
        inputs: Vec<AudioInput>,
        join: Join,
        target: Target,
    ) -> Result<AudioConcatPlan, String> {
        AudioConcatPlan::new(inputs, join, AudioExportOptions::new(target))
    }

    #[test]
    fn merging_harmonizes_streams_and_accounts_for_the_join() {
        let inputs = vec![
            input(2_000, 22_050, 1),
            input(3_000, 48_000, 6),
            input(4_000, 44_100, 2),
        ];
        let plan = concat(inputs.clone(), Join::Butt, Target::Flac).unwrap();
        assert_eq!((plan.sample_rate, plan.channels), (48_000, 2));
        assert_eq!(plan.total_ms(), 9_000);
        let gap = concat(inputs.clone(), Join::Gap(500), Target::Flac).unwrap();
        assert_eq!(gap.total_ms(), 10_000);
        assert_eq!(gap.filter_graph("").matches("apad=").count(), 2);
        let fade = concat(inputs, Join::Crossfade(1_000), Target::Flac).unwrap();
        assert_eq!(fade.total_ms(), 7_000);
        assert_eq!(fade.filter_graph("").matches("acrossfade=").count(), 2);
    }

    #[test]
    fn merging_rejects_unusable_streams_and_unbounded_joins() {
        let two = || vec![input(2_000, 8_000, 1), input(2_000, 8_000, 1)];
        let refused = |inputs, join| concat(inputs, join, Target::Flac).is_err();
        assert!(refused(vec![input(1, 8_000, 1)], Join::Butt));
        assert!(refused(
            vec![input(0, 8_000, 1), input(5, 8_000, 1)],
            Join::Butt
        ));
        assert!(refused(two(), Join::Gap(MAX_JOIN_MS + 1)));
        assert!(refused(two(), Join::Crossfade(2_001)));
        let mut three = two();
        three.push(input(2_000, 8_000, 1));
        assert!(refused(three, Join::Crossfade(1_500)));
    }

    #[test]
    fn loudness_and_gain_join_the_filter_graph() {
        let mut options = AudioExportOptions::new(Target::Flac);
        options.gain_db = 3.0;
        let inputs = vec![input(2_000, 8_000, 1), input(2_000, 8_000, 1)];
        let plan = AudioConcatPlan::new(inputs, Join::Butt, options).unwrap();
        let args = plan.output_args(&Encoders::from_names(["flac"])).unwrap();
        assert!(!args.iter().any(|a| a == "-af"));
        assert!(args[1].to_string_lossy().ends_with("volume=3.00dB[out]"));
    }

    fn wav(dir: &Path, name: &str, ms: u64, rate: u32, channels: u16) -> PathBuf {
        let samples = vec![0.1; (ms * u64::from(rate) / 1000) as usize * usize::from(channels)];
        let path = dir.join(name);
        fs::write(
            &path,
            AudioBuffer::new(rate, channels, samples)
                .encode_wav()
                .unwrap(),
        )
        .unwrap();
        path
    }

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("omni-640-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn local_ffmpeg_splits_and_merges_without_touching_sources() {
        if !convert::available() {
            eprintln!("skipped: FFmpeg is not installed");
            return;
        }
        let dir = scratch("roundtrip");
        let first = wav(&dir, "first.wav", 2_000, 8_000, 1);
        let second = wav(&dir, "second.wav", 3_000, 22_050, 2);
        let before = (fs::read(&first).unwrap(), fs::read(&second).unwrap());
        let options = AudioExportOptions::new(Target::Wav(16));

        // An existing sibling survives; the new track takes the next name.
        let taken = dir.join("01 - Intro.wav");
        fs::write(&taken, b"keep").unwrap();
        let plan = AudioSplitPlan::new(&[marker(750, "Body")], 2_000).unwrap();
        let tracks: Vec<_> = (0..2)
            .map(|i| {
                let publish = |staged: &Path, wanted: &Path| {
                    crate::jobs::publish_no_clobber(
                        staged,
                        wanted,
                        crate::jobs::Collision::NumberFrom(2),
                    )
                    .map_err(|e| e.to_string())
                };
                plan.export_segment(i, &first, &options, &|| false, &publish)
                    .unwrap()
            })
            .collect();
        assert!(tracks[0].ends_with("01 - Intro-2.wav"), "{tracks:?}");
        assert_eq!(fs::read(&taken).unwrap(), b"keep");
        let length = |path: &Path| AudioInput::probe(path, &|| false).unwrap().duration_ms;
        assert_eq!((length(&tracks[0]), length(&tracks[1])), (750, 1_250));

        let inputs: Vec<_> = [&second, &first]
            .iter()
            .map(|p| AudioInput::probe(p, &|| false).unwrap())
            .collect();
        for (join, expected) in [
            (Join::Butt, 5_000),
            (Join::Gap(500), 5_500),
            (Join::Crossfade(500), 4_500),
        ] {
            let plan = AudioConcatPlan::new(inputs.clone(), join, options.clone()).unwrap();
            let stage = Stage::new(&dir).unwrap();
            let out = plan.export(&stage, &|| false).unwrap();
            let got = AudioInput::probe(&out, &|| false).unwrap();
            assert!(got.duration_ms.abs_diff(expected) <= 5, "{join:?}: {got:?}");
            assert_eq!((got.sample_rate, got.channels), (22_050, 2));
        }
        let refuse = |_: &Path, _: &Path| panic!("a cancelled split publishes nothing");
        assert!(
            plan.export_segment(0, &first, &options, &|| true, &refuse)
                .is_err()
        );
        assert!(
            AudioConcatPlan::new(inputs, Join::Butt, options)
                .unwrap()
                .export(&Stage::new(&dir).unwrap(), &|| true)
                .is_err()
        );
        assert_eq!(
            (fs::read(&first).unwrap(), fs::read(&second).unwrap()),
            before
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
