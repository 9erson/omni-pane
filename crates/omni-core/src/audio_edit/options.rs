//! Validated audio export options (#631) and the FFmpeg arguments they become.
//! Planning is pure: every argument comes from an enum or a bounded number, so
//! no user text ever reaches a filter graph.

use std::ffi::OsString;

use super::convert::Target;
use crate::convert::{
    FormatCategory, OptionKind, OptionSchema, OptionValue, OptionValues, SourceInfo,
    ValidationError,
};
use crate::tools::Encoders;

pub const SAMPLE_RATES: &[u32] = &[22_050, 44_100, 48_000, 96_000];
pub const BITRATES_KBPS: &[u32] = &[64, 96, 128, 192, 256, 320];
pub const LOUDNESS_RANGE: (f64, f64) = (-70.0, -5.0);
pub const GAIN_RANGE: (f64, f64) = (-30.0, 30.0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quality {
    High,
    Medium,
    Low,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RateControl {
    /// Constant (or, for Opus, hard-capped) bitrate in kbps.
    Bitrate(u32),
    /// Variable bitrate at the encoder's quality scale.
    Quality(Quality),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WavSample {
    Pcm16,
    Pcm24,
    Float32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AudioExportOptions {
    pub target: Target,
    /// `None` leaves the encoder's default.
    pub rate: Option<RateControl>,
    /// `None` keeps the source rate where the codec allows it.
    pub sample_rate: Option<u32>,
    /// `None` keeps the source layout.
    pub channels: Option<u8>,
    pub wav_sample: WavSample,
    pub loudness_lufs: Option<f64>,
    pub gain_db: f64,
    /// Start and optional end (`None` is the end of the source).
    pub trim_ms: Option<(u64, Option<u64>)>,
    pub preserve_tags: bool,
}

/// FFmpeg arguments split around `-i`: trimming happens on the input so
/// loudness is measured on the exported range only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FfmpegArgs {
    pub input: Vec<OsString>,
    pub output: Vec<OsString>,
}

/// Sample rates the codec behind `target` can write; empty when it is fixed.
pub fn sample_rates(target: Target) -> &'static [u32] {
    match target {
        Target::Opus => &[48_000],
        Target::Mp3 | Target::Wma => &[22_050, 44_100, 48_000],
        Target::Ac3 => &[44_100, 48_000],
        Target::Amr => &[],
        _ => SAMPLE_RATES,
    }
}

fn has_quality(target: Target) -> bool {
    matches!(
        target,
        Target::Mp3 | Target::Aac | Target::M4r | Target::Vorbis
    )
}

fn has_bitrate(target: Target) -> bool {
    has_quality(target) || matches!(target, Target::Opus | Target::Wma | Target::Ac3)
}

/// The encoder `target` needs, preferring `libvorbis` over the native one.
fn encoder(target: Target, wav: WavSample, encoders: &Encoders) -> Result<&'static str, String> {
    let name = match target {
        Target::Wav(_) => match wav {
            WavSample::Pcm16 => "pcm_s16le",
            WavSample::Pcm24 => "pcm_s24le",
            WavSample::Float32 => "pcm_f32le",
        },
        Target::Flac => "flac",
        Target::Aac | Target::M4r => "aac",
        Target::Alac => "alac",
        Target::Mp3 => "libmp3lame",
        Target::Opus => "libopus",
        Target::Vorbis if encoders.has("libvorbis") => "libvorbis",
        Target::Vorbis => "vorbis",
        Target::Aiff => "pcm_s16be",
        Target::Caf => "pcm_s16le",
        Target::Wma => "wmav2",
        Target::Ac3 => "ac3",
        Target::Amr => "libopencore_amrnb",
        _ => return Err("Unsupported audio export target".into()),
    };
    if encoders.has(name) {
        Ok(name)
    } else {
        Err(format!("FFmpeg is missing required encoder '{name}'"))
    }
}

impl AudioExportOptions {
    /// Defaults matching the one-click exports.
    pub fn new(target: Target) -> Self {
        Self {
            target,
            rate: has_bitrate(target).then_some(RateControl::Bitrate(192)),
            sample_rate: None,
            channels: None,
            wav_sample: WavSample::Pcm16,
            loudness_lufs: None,
            gain_db: 0.0,
            trim_ms: None,
            preserve_tags: false,
        }
    }

    /// Read `ConvertSheet` values; absent keys keep the defaults.
    pub fn from_values(target: Target, values: &OptionValues) -> Result<Self, String> {
        let choice = |key: &str| values.get(key).and_then(OptionValue::as_choice);
        let number = |text: &str| {
            text.parse::<u32>()
                .map_err(|_| format!("'{text}' is not a number"))
        };
        let float = |key: &str| values.get(key).and_then(OptionValue::as_float);
        let mut options = Self::new(target);
        if choice("rate_mode") == Some("vbr") && has_quality(target) {
            options.rate = Some(RateControl::Quality(match choice("vbr_quality") {
                Some("high") | None => Quality::High,
                Some("medium") => Quality::Medium,
                Some("low") => Quality::Low,
                Some(other) => return Err(format!("Unknown quality '{other}'")),
            }));
        } else if let (Some(text), true) = (choice("bitrate"), has_bitrate(target)) {
            options.rate = Some(RateControl::Bitrate(number(text)?));
        }
        if let Some(text) = choice("sample_rate").filter(|t| *t != "original") {
            options.sample_rate = Some(number(text)?);
        }
        options.channels = match choice("channels") {
            None | Some("original") => None,
            Some("mono") => Some(1),
            Some("stereo") => Some(2),
            Some(other) => return Err(format!("Unknown channel layout '{other}'")),
        };
        options.wav_sample = match choice("bit_depth") {
            None | Some("16") => WavSample::Pcm16,
            Some("24") => WavSample::Pcm24,
            Some("32f") => WavSample::Float32,
            Some(other) => return Err(format!("Unknown bit depth '{other}'")),
        };
        if values.get("loudness").and_then(OptionValue::as_bool) == Some(true) {
            options.loudness_lufs = Some(float("lufs").unwrap_or(-16.0));
        }
        options.gain_db = float("gain_db").unwrap_or(0.0);
        if let Some(OptionValue::TimeRange { start_ms, end_ms }) = values.get("trim") {
            let end = (*end_ms > 0).then_some(*end_ms);
            if *start_ms > 0 || end.is_some() {
                options.trim_ms = Some((*start_ms, end));
            }
        }
        options.preserve_tags =
            values.get("strip_metadata").and_then(OptionValue::as_bool) == Some(false);
        options.validate()?;
        Ok(options)
    }

    pub fn validate(&self) -> Result<(), String> {
        let within = |value: f64, (min, max): (f64, f64)| value >= min && value <= max;
        if let Some(RateControl::Bitrate(kbps)) = self.rate {
            if !has_bitrate(self.target) || !BITRATES_KBPS.contains(&kbps) {
                return Err(format!("{kbps} kbps is not available for this format"));
            }
            if self.target == Target::Opus && self.channels == Some(1) && kbps > 256 {
                return Err("Mono Opus is limited to 256 kbps".into());
            }
        }
        if matches!(self.rate, Some(RateControl::Quality(_))) && !has_quality(self.target) {
            return Err("Variable quality is not available for this format".into());
        }
        if let Some(rate) = self.sample_rate
            && !sample_rates(self.target).contains(&rate)
        {
            return Err(format!("{rate} Hz is not available for this format"));
        }
        if !matches!(self.channels, None | Some(1 | 2)) {
            return Err("Channels must be Original, Mono or Stereo".into());
        }
        if self
            .loudness_lufs
            .is_some_and(|lufs| !within(lufs, LOUDNESS_RANGE))
        {
            return Err("Loudness target must be between -70 and -5 LUFS".into());
        }
        if !within(self.gain_db, GAIN_RANGE) {
            return Err("Gain must be between -30 and 30 dB".into());
        }
        if let Some((start, Some(end))) = self.trim_ms
            && start >= end
        {
            return Err("Trim end must be after trim start".into());
        }
        Ok(())
    }

    /// The arguments for one export. `source_rate` is needed only to undo
    /// `loudnorm`'s 192 kHz upsampling when the rate stays "Original".
    pub fn ffmpeg_args(
        &self,
        encoders: &Encoders,
        source_rate: Option<u32>,
    ) -> Result<FfmpegArgs, String> {
        self.validate()?;
        let encoder = encoder(self.target, self.wav_sample, encoders)?;
        let mut input = Vec::new();
        if let Some((start, end)) = self.trim_ms {
            let seconds = |ms: u64| format!("{}.{:03}", ms / 1000, ms % 1000);
            input.extend(["-ss".into(), seconds(start)]);
            if let Some(end) = end {
                input.extend(["-t".into(), seconds(end - start)]);
            }
        }

        let mut channels = self.channels;
        if self.target == Target::Amr {
            channels = Some(1);
        }
        // FFmpeg's own Vorbis encoder writes stereo only, and is experimental.
        if encoder == "vorbis" {
            if channels == Some(1) {
                return Err("Mono OGG needs FFmpeg built with libvorbis".into());
            }
            channels = Some(2);
        }

        let mut sample_rate = self.sample_rate;
        if self.target == Target::Amr {
            sample_rate = Some(8_000);
        } else if sample_rate.is_none() && self.loudness_lufs.is_some() {
            sample_rate = Some(match (self.target, source_rate) {
                (Target::Opus, _) => 48_000,
                (_, None) => return Err("Cannot read the source sample rate".into()),
                (target, Some(rate)) => match sample_rates(target) {
                    [.., max] if rate > *max && *max < 96_000 => *max,
                    _ => rate,
                },
            });
        }

        let mut filters = Vec::new();
        if let Some(lufs) = self.loudness_lufs {
            // Measure the layout that is written, not the one being mixed down.
            if let Some(count) = channels {
                let layout = if count == 1 { "mono" } else { "stereo" };
                filters.push(format!("aformat=channel_layouts={layout}"));
            }
            filters.push(format!("loudnorm=I={lufs:.1}:TP=-1.5:LRA=11"));
        }
        if self.gain_db != 0.0 {
            filters.push(format!("volume={:.2}dB", self.gain_db));
        }

        let mut output: Vec<String> = vec!["-c:a".into(), encoder.into()];
        match self.rate {
            Some(RateControl::Bitrate(kbps)) => {
                output.extend(["-b:a".into(), format!("{kbps}k")]);
                if self.target == Target::Opus {
                    output.extend(["-vbr".into(), "constrained".into()]);
                }
            }
            Some(RateControl::Quality(quality)) => {
                let [high, medium, low] = match self.target {
                    Target::Mp3 => ["0", "4", "7"],
                    Target::Vorbis => ["6", "4", "2"],
                    _ => ["2", "1", "0.5"],
                };
                let scale = match quality {
                    Quality::High => high,
                    Quality::Medium => medium,
                    Quality::Low => low,
                };
                output.extend(["-q:a".into(), scale.into()]);
            }
            None => {}
        }
        if self.target == Target::Amr {
            output.extend(["-b:a".into(), "12.2k".into()]);
        }
        if encoder == "vorbis" {
            output.extend(["-strict".into(), "experimental".into()]);
        }
        if !filters.is_empty() {
            output.extend(["-af".into(), filters.join(",")]);
        }
        if let Some(rate) = sample_rate {
            output.extend(["-ar".into(), rate.to_string()]);
        }
        if let Some(count) = channels {
            output.extend(["-ac".into(), count.to_string()]);
        }
        if !self.preserve_tags {
            output.extend(["-map_metadata", "-1", "-map_chapters", "-1"].map(String::from));
        }
        // FFmpeg does not know the ringtone extension.
        if self.target == Target::M4r {
            output.extend(["-f".into(), "ipod".into()]);
        }
        Ok(FfmpegArgs {
            input: input.into_iter().map(OsString::from).collect(),
            output: output.into_iter().map(OsString::from).collect(),
        })
    }
}

/// Cross-field errors the declarative schema cannot express, for
/// `ConvertSheet`'s live validation.
pub(crate) fn bounds_errors(
    schema: &OptionSchema,
    source: &SourceInfo,
    values: &OptionValues,
) -> Vec<ValidationError> {
    if source.format.category() != FormatCategory::Audio {
        return Vec::new();
    }
    let choice = |key: &str| values.get(key).and_then(OptionValue::as_choice);
    let mut errors = Vec::new();
    // Only the Opus form offers a single fixed sample rate.
    let opus = schema.fields.iter().any(|field| {
        matches!(field.kind, OptionKind::EnumChoice { choices, .. }
            if field.key == "sample_rate" && choices.len() == 2)
    });
    if opus && choice("channels") == Some("mono") && choice("bitrate") == Some("320") {
        errors.push(ValidationError {
            key: "bitrate",
            message: "Mono Opus is limited to 256 kbps".into(),
        });
    }
    for field in &schema.fields {
        if matches!(field.kind, OptionKind::TimeRange { .. })
            && let Some(OptionValue::TimeRange { start_ms, end_ms }) = values.get(field.key)
            && let Some(duration) = source.duration_ms
            && (*start_ms >= duration || *end_ms > duration + 50 || start_ms == end_ms)
        {
            errors.push(ValidationError {
                key: field.key,
                message: format!("Trim range is outside the audio ({duration} ms long)"),
            });
        }
    }
    errors
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encoders() -> Encoders {
        Encoders::from_names([
            "pcm_s16le",
            "pcm_s24le",
            "pcm_f32le",
            "pcm_s16be",
            "flac",
            "aac",
            "alac",
            "libmp3lame",
            "libopus",
            "vorbis",
            "wmav2",
            "ac3",
            "libopencore_amrnb",
        ])
    }

    fn values(pairs: &[(&str, OptionValue)]) -> OptionValues {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect()
    }

    fn choice(text: &str) -> OptionValue {
        OptionValue::Choice(text.into())
    }

    fn text(args: &[OsString]) -> Vec<&str> {
        args.iter().map(|a| a.to_str().unwrap()).collect()
    }

    fn build(target: Target, pairs: &[(&str, OptionValue)]) -> FfmpegArgs {
        AudioExportOptions::from_values(target, &values(pairs))
            .unwrap()
            .ffmpeg_args(&encoders(), Some(44_100))
            .unwrap()
    }

    #[test]
    fn every_option_becomes_a_separate_structured_argument() {
        let args = build(
            Target::Mp3,
            &[
                ("bitrate", choice("128")),
                ("sample_rate", choice("22050")),
                ("channels", choice("mono")),
                ("loudness", OptionValue::Bool(true)),
                ("lufs", OptionValue::Float(-19.0)),
                ("gain_db", OptionValue::Float(-3.5)),
                (
                    "trim",
                    OptionValue::TimeRange {
                        start_ms: 1500,
                        end_ms: 4000,
                    },
                ),
                ("strip_metadata", OptionValue::Bool(false)),
            ],
        );
        assert_eq!(text(&args.input), ["-ss", "1.500", "-t", "2.500"]);
        assert_eq!(
            text(&args.output),
            [
                "-c:a",
                "libmp3lame",
                "-b:a",
                "128k",
                "-af",
                "aformat=channel_layouts=mono,loudnorm=I=-19.0:TP=-1.5:LRA=11,volume=-3.50dB",
                "-ar",
                "22050",
                "-ac",
                "1",
            ]
        );
    }

    #[test]
    fn variable_quality_wav_depth_and_extended_codecs() {
        let vbr = build(
            Target::Mp3,
            &[
                ("rate_mode", choice("vbr")),
                ("vbr_quality", choice("medium")),
            ],
        );
        assert_eq!(text(&vbr.output)[..4], ["-c:a", "libmp3lame", "-q:a", "4"]);
        let float = build(Target::Wav(16), &[("bit_depth", choice("32f"))]);
        assert_eq!(text(&float.output)[..2], ["-c:a", "pcm_f32le"]);
        for (target, codec) in [
            (Target::Alac, "alac"),
            (Target::M4r, "aac"),
            (Target::Wma, "wmav2"),
            (Target::Ac3, "ac3"),
        ] {
            assert_eq!(text(&build(target, &[]).output)[..2], ["-c:a", codec]);
        }
        assert!(text(&build(Target::M4r, &[]).output).ends_with(&["-f", "ipod"]));
        let amr = build(Target::Amr, &[]);
        assert!(text(&amr.output).windows(2).any(|w| w == ["-ar", "8000"]));
        assert!(text(&amr.output).windows(2).any(|w| w == ["-ac", "1"]));
    }

    #[test]
    fn loudness_restores_a_rate_the_codec_accepts() {
        let rate = |target, source| {
            let mut options = AudioExportOptions::new(target);
            options.loudness_lufs = Some(-16.0);
            let args = options.ffmpeg_args(&encoders(), Some(source)).unwrap();
            let args = text(&args.output);
            let at = args.iter().position(|a| *a == "-ar").unwrap();
            args[at + 1].to_owned()
        };
        assert_eq!(rate(Target::Flac, 44_100), "44100");
        assert_eq!(rate(Target::Mp3, 96_000), "48000");
        assert_eq!(rate(Target::Opus, 44_100), "48000");
    }

    #[test]
    fn invalid_parameters_and_missing_encoders_are_refused() {
        let refused = |target, pairs: &[(&str, OptionValue)]| {
            AudioExportOptions::from_values(target, &values(pairs)).unwrap_err()
        };
        refused(Target::Mp3, &[("bitrate", choice("999"))]);
        refused(Target::Mp3, &[("sample_rate", choice("96000"))]);
        refused(Target::Ac3, &[("sample_rate", choice("22050"))]);
        refused(Target::Flac, &[("channels", choice("5.1"))]);
        refused(Target::Flac, &[("gain_db", OptionValue::Float(f64::NAN))]);
        refused(
            Target::Flac,
            &[
                ("loudness", OptionValue::Bool(true)),
                ("lufs", OptionValue::Float(0.0)),
            ],
        );
        refused(
            Target::Flac,
            &[(
                "trim",
                OptionValue::TimeRange {
                    start_ms: 9,
                    end_ms: 3,
                },
            )],
        );
        let error = AudioExportOptions::new(Target::Amr)
            .ffmpeg_args(&Encoders::from_names(["aac"]), None)
            .unwrap_err();
        assert!(error.contains("libopencore_amrnb"), "{error}");
    }

    #[test]
    fn registry_reports_missing_optional_encoders_before_dispatch() {
        use crate::convert::{
            EngineAvailability, FormatId, OperationKind, available_targets_for_source,
        };
        use crate::tools::{Tool, ToolCapabilities, ToolId};
        let caps = ToolCapabilities::with([(
            ToolId::Ffmpeg,
            Tool {
                audio_encoders: Encoders::from_names(["aac", "alac", "ac3"]),
                ..Tool::default()
            },
        )]);
        let targets = available_targets_for_source(
            &SourceInfo::new(FormatId::Wav),
            OperationKind::Convert,
            &caps,
        );
        let option = |id| targets.iter().find(|t| t.target == id).unwrap();
        for id in [FormatId::Alac, FormatId::M4r, FormatId::Ac3] {
            assert!(option(id).is_available(), "{id:?}");
        }
        for id in [FormatId::Wma, FormatId::Amr] {
            assert!(matches!(
                option(id).availability,
                EngineAvailability::MissingEncoder { .. }
            ));
        }
        for (name, id) in [
            ("a.wma", FormatId::Wma),
            ("a.ac3", FormatId::Ac3),
            ("a.amr", FormatId::Amr),
            ("a.m4r", FormatId::M4r),
            ("a.m4a", FormatId::M4a),
        ] {
            assert_eq!(FormatId::from_path(std::path::Path::new(name)), Some(id));
        }
    }

    #[test]
    #[ignore = "requires FFmpeg with the aac, alac, libmp3lame, libopus, wmav2 and ac3 encoders"]
    fn local_exports_decode_with_the_requested_shape() {
        use super::super::convert::{Stage, export_with_options, probe};
        let root = tempfile::tempdir().unwrap();
        let input = root.path().join("in.wav");
        let samples = (0..96_000 * 2)
            .map(|i| ((i % 200) as f32 - 100.0) / 300.0)
            .collect();
        std::fs::write(
            &input,
            crate::audio_edit::AudioBuffer::new(48_000, 2, samples)
                .encode_wav_pcm16()
                .unwrap(),
        )
        .unwrap();
        for (target, codec, rate, channels, loudness) in [
            (Target::Wav(16), "pcm_f32le", 96_000, 1, false),
            (Target::Flac, "flac", 22_050, 2, true),
            (Target::Alac, "alac", 44_100, 1, false),
            (Target::M4r, "aac", 44_100, 2, true),
            (Target::Aac, "aac", 48_000, 1, false),
            (Target::Mp3, "mp3", 22_050, 1, true),
            (Target::Opus, "opus", 48_000, 1, true),
            (Target::Vorbis, "vorbis", 44_100, 2, false),
            (Target::Wma, "wmav2", 44_100, 2, false),
            (Target::Ac3, "ac3", 48_000, 2, false),
            (Target::Aiff, "pcm_s16be", 44_100, 2, false),
            (Target::Caf, "pcm_s16le", 44_100, 2, false),
        ] {
            let mut options = AudioExportOptions::new(target);
            options.wav_sample = WavSample::Float32;
            options.sample_rate = (target != Target::Opus).then_some(rate);
            options.channels = Some(channels);
            options.loudness_lufs = loudness.then_some(-16.0);
            options.gain_db = -3.0;
            options.trim_ms = Some((500, Some(1_500)));
            let stage = Stage::new(root.path()).unwrap();
            let out = export_with_options(&input, &stage, &options, &|| false)
                .unwrap_or_else(|e| panic!("{target:?}: {e:#}"));
            let report = probe(&out, &|| false).unwrap();
            let stream = &report["streams"][0];
            assert_eq!(stream["codec_name"], codec, "{target:?}");
            assert_eq!(stream["sample_rate"], rate.to_string(), "{target:?}");
            assert_eq!(stream["channels"], channels, "{target:?}");
            let seconds: f64 = report["format"]["duration"]
                .as_str()
                .unwrap()
                .parse()
                .unwrap();
            assert!((seconds - 1.0).abs() < 0.1, "{target:?}: {seconds}");
            // Incoming formats decode again through the same adapter.
            let back = Stage::new(root.path()).unwrap();
            export_with_options(&out, &back, &AudioExportOptions::new(Target::Flac), &|| {
                false
            })
            .unwrap_or_else(|e| panic!("{target:?} decode: {e:#}"));
        }
    }
}
