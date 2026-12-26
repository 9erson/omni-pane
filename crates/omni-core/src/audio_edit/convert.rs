//! Optional local FFmpeg adapter over the shared [`crate::tools`] discovery and
//! runner. No input playlists or user-supplied filter expressions. Write into a private staging directory
//! and publish by hard link so existing files can never be replaced.
use super::options::AudioExportOptions;
use crate::jobs::{Collision, JobStage, publish_no_clobber};
use crate::tools::{self, ToolCommand, ToolError, ToolId, ToolLimits, ToolOutput, ToolRegistry};
use anyhow::{Context, Result, bail, ensure};
use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

pub use crate::tools::Encoders;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    EditWav,
    Wav(u32),
    Flac,
    Aac,
    Mp3,
    Opus,
    Vorbis,
    Aiff,
    Caf,
    Alac,
    M4r,
    Wma,
    Ac3,
    Amr,
    ExtractAac,
    RemuxM4a,
    Artwork,
    Json,
}

impl Target {
    pub fn extension(self) -> &'static str {
        match self {
            Self::EditWav | Self::Wav(_) => "wav",
            Self::Flac => "flac",
            Self::Aac | Self::RemuxM4a => "m4a",
            Self::Mp3 => "mp3",
            Self::Opus => "opus",
            Self::Vorbis => "ogg",
            Self::Aiff => "aiff",
            Self::Caf => "caf",
            Self::Alac => "m4a",
            Self::M4r => "m4r",
            Self::Wma => "wma",
            Self::Ac3 => "ac3",
            Self::Amr => "amr",
            Self::ExtractAac => "aac",
            Self::Artwork => "png",
            Self::Json => "json",
        }
    }
}

pub struct Stage(JobStage);
impl Stage {
    pub fn new(parent: &Path) -> Result<Self> {
        Ok(Self(
            JobStage::new_in(parent).context("Cannot create audio staging directory")?,
        ))
    }

    pub fn write(&self, name: &str, bytes: &[u8]) -> Result<PathBuf> {
        ensure!(
            Path::new(name).file_name() == Some(name.as_ref()),
            "Invalid staging name"
        );
        let path = self.0.path().join(name);
        fs::write(&path, bytes)?;
        Ok(path)
    }
    /// Where a tool writes a result inside this private directory.
    pub(super) fn output(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }
}

pub fn publish(staged: &Path, source: &Path, target: Target) -> Result<PathBuf> {
    let stem = source.file_stem().context("Missing source name")?;
    let mut name = OsString::from(stem);
    name.push(format!("-copy.{}", target.extension()));
    let requested = source.with_file_name(name);
    Ok(publish_no_clobber(
        staged,
        &requested,
        Collision::NumberFrom(2),
    )?)
}

/// Demuxers audio jobs may open, which rules out playlists.
pub(super) const INPUT_FORMATS: &str = "wav,flac,mp3,ogg,mov,aac,aiff,caf,asf,ac3,amr";

pub fn available() -> bool {
    tool(ToolId::Ffmpeg).is_ok()
}

/// The local FFmpeg's audio encoders, from the shared discovery cache. Empty
/// without FFmpeg.
pub fn probe_encoders() -> Encoders {
    encoders_in(tools::registry())
}

fn encoders_in(tools: &ToolRegistry) -> Encoders {
    tools
        .tool(ToolId::Ffmpeg)
        .map(|ffmpeg| ffmpeg.audio_encoders)
        .unwrap_or_default()
}

/// The native Vorbis encoder exists in every FFmpeg build but is marked
/// experimental; prefer libvorbis when the local build ships it.
fn vorbis_encoder() -> &'static str {
    if probe_encoders().has("libvorbis") {
        "libvorbis"
    } else {
        "vorbis"
    }
}

/// Whether the local FFmpeg can encode a Vorbis stream into the OGG container.
fn has_vorbis(encoders: &Encoders) -> bool {
    encoders.has("libvorbis") || encoders.has("vorbis")
}

/// The FFmpeg encoder each in-place format needs (#370).
fn required_encoder(format: &str) -> Option<&'static str> {
    match format {
        "FLAC" => Some("flac"),
        "MP3" => Some("libmp3lame"),
        "M4A" => Some("aac"),
        "OPUS" => Some("libopus"),
        "AIFF" => Some("pcm_s16be"),
        "CAF" => Some("pcm_s16le"),
        _ => None,
    }
}

/// How the active file's edits can be saved (#370).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditCapability {
    /// Writable PCM/float WAV: byte-exact in-place save without FFmpeg.
    InPlaceNative,
    /// Supported single-stream format with a discovered local encoder:
    /// FFmpeg re-encodes the edited samples into the same container.
    InPlaceFfmpeg,
    /// Edits stay in memory; only a sibling `-copy` export is available.
    CopyOnly,
    /// No edit save path exists for this format.
    Unavailable,
}

/// Classification verdict plus the user-facing reason when in-place saving is
/// degraded to `CopyOnly` or unavailable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditDecision {
    pub capability: EditCapability,
    pub reason: Option<String>,
}

fn copy_only(reason: impl Into<String>) -> EditDecision {
    EditDecision {
        capability: EditCapability::CopyOnly,
        reason: Some(reason.into()),
    }
}

/// Pure edit-capability classification (#370): evaluated only from the format
/// label, file writability, audio stream count, buffer bounds and the injected
/// encoder set — no file system or process access, so tests stay hermetic.
pub fn classify_edit(
    format: &str,
    writable: bool,
    streams: usize,
    samples: usize,
    bytes: u64,
    encoders: &Encoders,
) -> EditDecision {
    if !writable {
        return copy_only("File is read-only");
    }
    if streams > 1 {
        return copy_only("Multi-stream container: a copy keeps every stream");
    }
    if samples > super::MAX_EDIT_SAMPLES || bytes > super::MAX_EDIT_BYTES {
        return copy_only("Exceeds the in-memory edit limit");
    }
    if format == "WAV" {
        return EditDecision {
            capability: EditCapability::InPlaceNative,
            reason: None,
        };
    }
    if format == "OGG" {
        return if has_vorbis(encoders) {
            EditDecision {
                capability: EditCapability::InPlaceFfmpeg,
                reason: None,
            }
        } else {
            copy_only("FFmpeg has no Vorbis encoder")
        };
    }
    match required_encoder(format) {
        Some(name) if encoders.has(name) => EditDecision {
            capability: EditCapability::InPlaceFfmpeg,
            reason: None,
        },
        Some(name) => copy_only(format!("FFmpeg encoder '{name}' not found")),
        None => EditDecision {
            capability: EditCapability::Unavailable,
            reason: Some("No in-place save for this format".into()),
        },
    }
}

pub(super) fn tool(id: ToolId) -> Result<ToolCommand> {
    tool_in(tools::registry(), id)
}

fn tool_in(tools: &ToolRegistry, id: ToolId) -> Result<ToolCommand> {
    let command = tools.command(id).map_err(|_| {
        anyhow::anyhow!(
            "{} unavailable. Install FFmpeg for this format.",
            id.binary()
        )
    })?;
    Ok(command)
}

fn run(command: ToolCommand, max_bytes: u64, cancelled: &dyn Fn() -> bool) -> Result<ToolOutput> {
    run_within(command, max_bytes, Duration::from_secs(120), cancelled)
}
pub(super) fn run_within(
    command: ToolCommand,
    max_bytes: u64,
    timeout: Duration,
    cancelled: &dyn Fn() -> bool,
) -> Result<ToolOutput> {
    let limits = ToolLimits {
        timeout,
        max_output_bytes: max_bytes,
    };
    command
        .run(&limits, cancelled)
        .map_err(|error| match error {
            ToolError::Cancelled | ToolError::TimedOut(..) | ToolError::OutputTooLarge(..) => {
                anyhow::anyhow!("Audio job cancelled or exceeded its time or size limit")
            }
            ToolError::Failed(..) => anyhow::anyhow!("Audio tool could not process this stream"),
            error => error.into(),
        })
}

pub fn probe(source: &Path, cancelled: &dyn Fn() -> bool) -> Result<serde_json::Value> {
    probe_in(tools::registry(), source, cancelled)
}

fn probe_in(
    tools: &ToolRegistry,
    source: &Path,
    cancelled: &dyn Fn() -> bool,
) -> Result<serde_json::Value> {
    let command = tool_in(tools, ToolId::Ffprobe)?
        .args(["-format_whitelist", INPUT_FORMATS])
        .args(["-show_format", "-show_streams", "-show_chapters"])
        .args(["-of", "json", "-i"])
        .arg(source.canonicalize()?);
    let report = run(command, 2 * 1024 * 1024, cancelled)?;
    Ok(serde_json::from_slice(&report.stdout)?)
}

/// Largest file an export may write.
const MAX_EXPORT_BYTES: u64 = 512 * 1024 * 1024;

/// Run one export with validated [`AudioExportOptions`] into `stage`.
pub fn export_with_options(
    source: &Path,
    stage: &Stage,
    options: &AudioExportOptions,
    cancelled: &dyn Fn() -> bool,
) -> Result<PathBuf> {
    export_with_tools(tools::registry(), source, stage, options, cancelled)
}

/// [`export_with_options`] through the engines of `tools`.
pub fn export_with_tools(
    tools: &ToolRegistry,
    source: &Path,
    stage: &Stage,
    options: &AudioExportOptions,
    cancelled: &dyn Fn() -> bool,
) -> Result<PathBuf> {
    let ffmpeg = tool_in(tools, ToolId::Ffmpeg)?;
    // `loudnorm` upsamples, so an "Original" rate has to be read back.
    let source_rate = if options.loudness_lufs.is_some() && options.sample_rate.is_none() {
        probe_in(tools, source, cancelled)?["streams"]
            .as_array()
            .and_then(|streams| streams.iter().find(|s| s["codec_type"] == "audio"))
            .and_then(|s| s["sample_rate"].as_str()?.parse().ok())
    } else {
        None
    };
    let args = options
        .ffmpeg_args(&encoders_in(tools), source_rate)
        .map_err(anyhow::Error::msg)?;
    let output = stage
        .0
        .path()
        .join(format!("audio.{}", options.target.extension()));
    let command = ffmpeg
        .args(["-format_whitelist", INPUT_FORMATS])
        .args(["-n", "-xerror"])
        .args(args.input)
        .arg("-i")
        .arg(source.canonicalize()?)
        .args(["-map", "0:a:0"])
        .args(args.output)
        .args(["-bitexact", "-fs"])
        .arg(MAX_EXPORT_BYTES.to_string())
        .arg(&output)
        .output(&output);
    run(command, MAX_EXPORT_BYTES, cancelled)?;
    ensure!(
        (1..MAX_EXPORT_BYTES).contains(&fs::metadata(&output)?.len()),
        "Empty or oversized audio result"
    );
    Ok(output)
}

/// Collects arguments across the branches below.
#[derive(Default)]
struct Args(Vec<OsString>);

impl Args {
    fn arg(&mut self, arg: impl Into<OsString>) -> &mut Self {
        self.0.push(arg.into());
        self
    }

    fn args<'a>(&mut self, args: impl IntoIterator<Item = &'a str>) -> &mut Self {
        self.0.extend(args.into_iter().map(OsString::from));
        self
    }
}

pub struct Conversion {
    pub target: Target,
    pub stream: usize,
    pub solo: Option<usize>,
    pub range_ms: Option<(u64, u64)>,
}

/// Encode `edited` as `target` for a save over `original`, whose tags and
/// cover art the result keeps.
pub fn encode_in_place(
    original: &Path,
    edited: &Path,
    target: Target,
    stage: &Stage,
    cancelled: &dyn Fn() -> bool,
) -> Result<PathBuf> {
    let job = Conversion {
        target,
        stream: 0,
        solo: None,
        range_ms: None,
    };
    if target == Target::Caf {
        // The tag library has no CAF support; FFmpeg copies its text values.
        return job.run(edited, Some(original), stage, cancelled);
    }
    let encoded = job.run(edited, None, stage, cancelled)?;
    crate::audio_tags::carry_tags(original, &encoded).map_err(|reason| {
        anyhow::anyhow!("{reason}. Export a copy to keep the original as it is.")
    })?;
    Ok(encoded)
}

impl Conversion {
    pub fn execute(
        &self,
        source: &Path,
        stage: &Stage,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<PathBuf> {
        self.run(source, None, stage, cancelled)
    }

    /// `tags` names a second file whose metadata the output takes.
    fn run(
        &self,
        source: &Path,
        tags: Option<&Path>,
        stage: &Stage,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<PathBuf> {
        let ffmpeg = tool(ToolId::Ffmpeg)?;
        let mut cmd = Args::default();
        let output = stage
            .0
            .path()
            .join(format!("audio.{}", self.target.extension()));
        let limit = if self.target == Target::EditWav {
            super::MAX_EDIT_BYTES
        } else {
            MAX_EXPORT_BYTES
        };
        cmd.args(["-format_whitelist", INPUT_FORMATS])
            .args(["-n", "-xerror", "-i"])
            .arg(source.canonicalize()?);
        if let Some(tags) = tags {
            cmd.args(["-format_whitelist", INPUT_FORMATS, "-i"])
                .arg(tags.canonicalize()?);
        }
        if self.target == Target::Artwork {
            cmd.args(["-map", "0:v:0", "-frames:v", "1", "-c:v", "png"]);
        } else {
            cmd.arg("-map").arg(format!("0:a:{}", self.stream));
            if let Some(solo) = self.solo {
                cmd.arg("-af").arg(format!("pan=mono|c0=c{solo}"));
            }
            if let Some((a, b)) = self.range_ms {
                ensure!(a < b, "Empty clip");
                cmd.arg("-ss")
                    .arg(format!("{:.3}", a as f64 / 1000.0))
                    .arg("-t")
                    .arg(format!("{:.3}", (b - a) as f64 / 1000.0));
            }
            let encoder = match self.target {
                Target::EditWav | Target::Wav(0..=16) => "pcm_s16le",
                Target::Wav(17..=24) => "pcm_s24le",
                Target::Wav(_) => "pcm_s32le",
                Target::Flac => "flac",
                Target::Aac => "aac",
                Target::Mp3 => "libmp3lame",
                Target::Opus => "libopus",
                Target::Vorbis => vorbis_encoder(),
                Target::Aiff => "pcm_s16be",
                Target::Caf => "pcm_s16le",
                Target::ExtractAac | Target::RemuxM4a => "copy",
                _ => bail!("Unsupported audio conversion"),
            };
            cmd.args(["-c:a", encoder]);
            if encoder == "vorbis" {
                // FFmpeg's own encoder; it takes stereo only.
                cmd.args(["-strict", "experimental"]);
            }
            if self.target == Target::RemuxM4a {
                cmd.args(["-bsf:a", "aac_adtstoasc"]);
            }
        }
        let metadata = if tags.is_some() { "1" } else { "-1" };
        cmd.args(["-map_metadata", metadata, "-map_chapters", "-1"]);
        cmd.args(["-bitexact", "-fs"])
            .arg(limit.to_string())
            .arg(&output);
        run(ffmpeg.args(cmd.0).output(&output), limit, cancelled)?;
        ensure!(
            (1..limit).contains(&fs::metadata(&output)?.len()),
            "Empty or oversized audio result"
        );
        if self.target == Target::EditWav {
            let info = super::WavInfo::inspect(fs::File::open(&output)?)?;
            info.check_edit(fs::metadata(&output)?.len())?;
        }
        Ok(output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sibling_creation_never_replaces_a_source_or_previous_copy() {
        let root = Stage::new(&std::env::temp_dir()).unwrap();
        let input = root.write("sound.mp3", b"disk").unwrap();
        let staged = root.write("clip.wav", b"new").unwrap();
        let existing = root.write("sound-copy.wav", b"keep").unwrap();
        let out = publish(&staged, &input, Target::EditWav).unwrap();
        assert!(out.ends_with("sound-copy-2.wav"));
        assert_eq!(fs::read(input).unwrap(), b"disk");
        assert_eq!(fs::read(existing).unwrap(), b"keep");
        assert_eq!(fs::read(out).unwrap(), b"new");
    }

    #[test]
    #[ignore = "requires FFmpeg with the AAC, libopus, FLAC and libmp3lame encoders"]
    fn local_codec_round_trips_when_ffmpeg_is_installed() {
        let root = Stage::new(&std::env::temp_dir()).unwrap();
        let wav = crate::audio_edit::AudioBuffer::new(48000, 1, vec![0.1; 24000])
            .encode_wav_pcm16()
            .unwrap();
        let input = root.write("misnamed.mp3", &wav).unwrap();
        for (target, codec) in [
            (Target::Flac, "flac"),
            (Target::Aac, "aac"),
            (Target::Mp3, "mp3"),
            (Target::Opus, "opus"),
        ] {
            let stage = Stage::new(root.0.path()).unwrap();
            let mut job = Conversion {
                target,
                stream: 0,
                solo: None,
                range_ms: None,
            };
            let path = job.execute(&input, &stage, &|| false).unwrap();
            let report = probe(&path, &|| false).unwrap();
            assert_eq!(report["streams"][0]["codec_name"], codec);
            job.target = Target::EditWav;
            let result = job.execute(&path, &stage, &|| false).unwrap();
            assert!(
                crate::audio_edit::AudioBuffer::decode_wav_pcm16(&fs::read(result).unwrap())
                    .unwrap()
                    .frame_count()
                    > 20000
            );
        }
        assert_eq!(fs::read(input).unwrap(), wav);
    }

    #[test]
    #[ignore = "requires FFmpeg with every in-place encoder"]
    fn an_in_place_encode_keeps_the_original_tags() {
        let root = Stage::new(&std::env::temp_dir()).unwrap();
        let wav = crate::audio_edit::AudioBuffer::new(48000, 2, vec![0.1; 24000])
            .encode_wav_pcm16()
            .unwrap();
        let edited = root.write("edited.wav", &wav).unwrap();
        for target in [
            Target::Mp3,
            Target::Flac,
            Target::Aac,
            Target::Vorbis,
            Target::Opus,
            Target::Aiff,
            Target::Caf,
        ] {
            let stage = Stage::new(root.0.path()).unwrap();
            let original = root.output(&format!("original.{}", target.extension()));
            let mut command = std::process::Command::new("ffmpeg");
            command.args(["-v", "error", "-y", "-i"]).arg(&edited);
            if target == Target::Vorbis {
                // Homebrew's FFmpeg has only the experimental encoder.
                command.args(["-c:a", vorbis_encoder(), "-strict", "experimental"]);
            }
            if target == Target::Aiff {
                command.args(["-write_id3v2", "1"]);
            }
            let status = command
                .args(["-metadata", "title=Kept Title"])
                .arg(&original)
                .status()
                .unwrap();
            assert!(status.success(), "{target:?}");
            let out = encode_in_place(&original, &edited, target, &stage, &|| false)
                .unwrap_or_else(|e| panic!("{target:?}: {e}"));
            let report = probe(&out, &|| false).unwrap();
            let title = ["format", "streams"].iter().find_map(|part| {
                let holder = if *part == "format" {
                    &report[part]
                } else {
                    &report[part][0]
                };
                let tags = holder["tags"].as_object()?;
                let (_, value) = tags.iter().find(|(k, _)| k.eq_ignore_ascii_case("title"))?;
                value.as_str().map(str::to_owned)
            });
            assert_eq!(title.as_deref(), Some("Kept Title"), "{target:?}");
        }
    }

    fn ffmpeg() -> Encoders {
        Encoders::from_names([
            "flac",
            "libmp3lame",
            "aac",
            "libopus",
            "pcm_s16be",
            "pcm_s16le",
            "libvorbis",
        ])
    }

    #[test]
    fn writable_wav_classifies_native_and_everything_else_filters_first() {
        let e = ffmpeg();
        assert_eq!(
            classify_edit("WAV", true, 1, 100, 44 + 200, &e),
            EditDecision {
                capability: EditCapability::InPlaceNative,
                reason: None
            }
        );
        // Non-writable, multi-stream and oversized files degrade to CopyOnly
        // regardless of format, and read-only wins over the other reasons.
        for format in ["WAV", "FLAC", "MP3"] {
            assert_eq!(
                classify_edit(format, false, 1, 100, 200, &e),
                copy_only("File is read-only")
            );
            assert_eq!(
                classify_edit(format, true, 2, 100, 200, &e),
                copy_only("Multi-stream container: a copy keeps every stream")
            );
            assert_eq!(
                classify_edit(format, true, 1, super::super::MAX_EDIT_SAMPLES + 1, 200, &e),
                copy_only("Exceeds the in-memory edit limit")
            );
            assert_eq!(
                classify_edit(format, true, 1, 100, super::super::MAX_EDIT_BYTES + 1, &e),
                copy_only("Exceeds the in-memory edit limit")
            );
        }
    }

    #[test]
    fn ffmpeg_formats_need_their_specific_encoder() {
        let full = ffmpeg();
        for (format, encoder) in [
            ("FLAC", "flac"),
            ("MP3", "libmp3lame"),
            ("M4A", "aac"),
            ("OPUS", "libopus"),
            ("AIFF", "pcm_s16be"),
            ("CAF", "pcm_s16le"),
        ] {
            assert_eq!(
                classify_edit(format, true, 1, 100, 200, &full),
                EditDecision {
                    capability: EditCapability::InPlaceFfmpeg,
                    reason: None
                },
                "{format} with a full encoder set is in-place"
            );
            let missing = Encoders::from_names(
                [
                    "flac",
                    "libmp3lame",
                    "aac",
                    "libopus",
                    "pcm_s16be",
                    "pcm_s16le",
                    "libvorbis",
                ]
                .into_iter()
                .filter(|n| *n != encoder),
            );
            assert_eq!(
                classify_edit(format, true, 1, 100, 200, &missing),
                copy_only(format!("FFmpeg encoder '{encoder}' not found")),
                "{format} without its encoder degrades to CopyOnly"
            );
        }
        assert_eq!(
            classify_edit("OGG", true, 1, 100, 200, &full),
            EditDecision {
                capability: EditCapability::InPlaceFfmpeg,
                reason: None
            }
        );
        assert_eq!(
            classify_edit("OGG", true, 1, 100, 200, &Encoders::default()),
            copy_only("FFmpeg has no Vorbis encoder")
        );
        // The experimental native encoder satisfies the OGG requirement too.
        assert!(
            classify_edit("OGG", true, 1, 100, 200, &Encoders::from_names(["vorbis"])).capability
                == EditCapability::InPlaceFfmpeg
        );
    }

    #[test]
    fn unsupported_formats_are_unavailable() {
        let e = ffmpeg();
        for format in ["AAC", "ALAC", "WMA", ""] {
            assert_eq!(
                classify_edit(format, true, 1, 100, 200, &e),
                EditDecision {
                    capability: EditCapability::Unavailable,
                    reason: Some("No in-place save for this format".into()),
                }
            );
        }
    }
}
