//! Tier 3 video operations (#638): transcode, remux, trim and audio
//! extraction through a local FFmpeg. Planning is pure; every argument comes
//! from a validated enum or a bounded number.

use std::cell::Cell;
use std::ffi::OsString;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::probe::{MediaInfo, StreamKind};
use super::{TRIM_FIELD, validate_trim};
use crate::convert::{
    ConversionRoute, EngineTier, FormatId, OperationKind, OptionField, OptionKind, OptionSchema,
    OptionValue, OptionValues, RouteProvider, ValidationError, VisibilityCondition,
};
use crate::tools::{Encoders, ToolCapabilities, ToolId, ToolLimits, ToolRegistry};

/// Containers FFmpeg reads and writes.
pub const CONTAINERS: &[FormatId] = &[
    FormatId::Mp4,
    FormatId::Mov,
    FormatId::M4v,
    FormatId::Mkv,
    FormatId::Webm,
    FormatId::Avi,
    FormatId::Flv,
    FormatId::Wmv,
    FormatId::Mpeg,
    FormatId::ThreeGp,
    FormatId::Ts,
];

const LIMITS: ToolLimits = ToolLimits {
    timeout: Duration::from_secs(8 * 60 * 60),
    max_output_bytes: 64 * 1024 * 1024 * 1024,
};
const MAX_EDGE: i64 = 8192;
const EVEN: &str = "crop=trunc(iw/2)*2:trunc(ih/2)*2";

type Choices = &'static [(&'static str, &'static str)];

/// Audio-only extraction targets: encoder, muxer, and whether a bitrate applies.
fn audio_output(target: FormatId) -> Option<(&'static str, &'static str, bool)> {
    match target {
        FormatId::M4a => Some(("aac", "ipod", true)),
        FormatId::Mp3 => Some(("libmp3lame", "mp3", true)),
        FormatId::Opus => Some(("libopus", "opus", true)),
        FormatId::Wav => Some(("pcm_s16le", "wav", false)),
        FormatId::Flac => Some(("flac", "flac", false)),
        _ => None,
    }
}

/// Whether FFmpeg should win over AVFoundation for the pairs both can write: it
/// alone offers CRF, bitrate, fit, frame rate and audio removal. Without an
/// H.264 encoder AVFoundation stays in charge.
pub(crate) fn preferred(caps: &ToolCapabilities) -> bool {
    caps.tool(ToolId::Ffmpeg)
        .is_some_and(|tool| tool.video_encoders.has("libx264"))
        && caps.has(ToolId::Ffprobe)
}

/// What one container accepts and how it is written by default.
struct Container {
    muxer: &'static str,
    /// FFprobe codec names that may be stream-copied into it.
    video: &'static [&'static str],
    audio: &'static [&'static str],
    default_video: &'static str,
    default_audio: &'static str,
    video_choices: Choices,
    audio_choices: Choices,
}

const H264: (&str, &str) = ("h264", "H.264");
const H264_HW: (&str, &str) = ("h264_hw", "H.264 (VideoToolbox)");
const HEVC: (&str, &str) = ("hevc", "HEVC");
const HEVC_HW: (&str, &str) = ("hevc_hw", "HEVC (VideoToolbox)");
const VP9: (&str, &str) = ("vp9", "VP9");
const AV1: (&str, &str) = ("av1", "AV1");
const PRORES: (&str, &str) = ("prores", "ProRes 422");
const MPEG4: (&str, &str) = ("mpeg4", "MPEG-4");
const AUTO: (&str, &str) = ("auto", "Auto (copy what fits)");
const COPY: (&str, &str) = ("copy", "Stream copy");
const AAC: (&str, &str) = ("aac", "AAC");
const MP3: (&str, &str) = ("mp3", "MP3");
const OPUS: (&str, &str) = ("opus", "Opus");
const STRIP: (&str, &str) = ("strip", "Remove audio");

fn container(target: FormatId) -> Option<Container> {
    let c = |muxer, video, audio, default_video, default_audio, video_choices, audio_choices| {
        Some(Container {
            muxer,
            video,
            audio,
            default_video,
            default_audio,
            video_choices,
            audio_choices,
        })
    };
    match target {
        FormatId::Mp4 => c(
            "mp4",
            &["h264", "hevc", "av1", "vp9", "mpeg4"],
            &["aac", "mp3", "ac3", "eac3", "alac", "opus"],
            "h264",
            "aac",
            &[AUTO, COPY, H264, H264_HW, HEVC, HEVC_HW, AV1, VP9],
            &[AUTO, COPY, AAC, MP3, OPUS, STRIP],
        ),
        FormatId::M4v => c(
            "mp4",
            &["h264", "hevc", "mpeg4"],
            &["aac", "ac3"],
            "h264",
            "aac",
            &[AUTO, COPY, H264, H264_HW, HEVC, HEVC_HW],
            &[AUTO, COPY, AAC, STRIP],
        ),
        FormatId::Mov => c(
            "mov",
            &["h264", "hevc", "prores", "mpeg4"],
            &[
                "aac",
                "mp3",
                "ac3",
                "alac",
                "pcm_s16le",
                "pcm_s16be",
                "pcm_s24le",
            ],
            "h264",
            "aac",
            &[AUTO, COPY, H264, H264_HW, HEVC, HEVC_HW, PRORES],
            &[AUTO, COPY, AAC, MP3, STRIP],
        ),
        FormatId::Mkv => c(
            "matroska",
            &[
                "h264",
                "hevc",
                "av1",
                "vp8",
                "vp9",
                "prores",
                "mpeg4",
                "mpeg2video",
                "mpeg1video",
                "flv1",
                "wmv1",
                "wmv2",
                "msmpeg4v3",
                "h263",
                "theora",
            ],
            &[
                "aac",
                "mp2",
                "mp3",
                "ac3",
                "eac3",
                "alac",
                "flac",
                "opus",
                "vorbis",
                "dts",
                "truehd",
                "wmav1",
                "wmav2",
                "pcm_s16le",
                "pcm_s24le",
            ],
            "h264",
            "aac",
            &[
                AUTO, COPY, H264, H264_HW, HEVC, HEVC_HW, AV1, VP9, PRORES, MPEG4,
            ],
            &[AUTO, COPY, AAC, MP3, OPUS, STRIP],
        ),
        FormatId::Webm => c(
            "webm",
            &["vp8", "vp9", "av1"],
            &["opus", "vorbis"],
            "vp9",
            "opus",
            &[AUTO, COPY, VP9, AV1],
            &[AUTO, COPY, OPUS, STRIP],
        ),
        FormatId::Avi => c(
            "avi",
            &["h264", "mpeg4", "msmpeg4v3"],
            &["mp3", "ac3", "pcm_s16le"],
            "mpeg4",
            "mp3",
            &[AUTO, COPY, MPEG4, H264],
            &[AUTO, COPY, MP3, STRIP],
        ),
        FormatId::Flv => c(
            "flv",
            &["h264", "flv1"],
            &["aac", "mp3"],
            "h264",
            "aac",
            &[AUTO, COPY, H264, ("flv1", "Sorenson H.263")],
            &[AUTO, COPY, AAC, STRIP],
        ),
        FormatId::Wmv => c(
            "asf",
            &["wmv1", "wmv2"],
            &["wmav1", "wmav2"],
            "wmv2",
            "wmav2",
            &[AUTO, COPY, ("wmv2", "Windows Media Video 8")],
            &[AUTO, COPY, ("wmav2", "WMA"), STRIP],
        ),
        FormatId::Mpeg => c(
            "mpeg",
            &["mpeg1video", "mpeg2video"],
            &["mp2", "mp3", "ac3"],
            "mpeg2",
            "mp2",
            &[AUTO, COPY, ("mpeg2", "MPEG-2")],
            &[AUTO, COPY, ("mp2", "MP2"), STRIP],
        ),
        FormatId::ThreeGp => c(
            "3gp",
            &["h264", "mpeg4", "h263"],
            &["aac"],
            "h264",
            "aac",
            &[AUTO, COPY, H264, MPEG4],
            &[AUTO, COPY, AAC, STRIP],
        ),
        FormatId::Ts => c(
            "mpegts",
            &["h264", "hevc", "mpeg2video"],
            &["aac", "mp2", "mp3", "ac3"],
            "h264",
            "aac",
            &[AUTO, COPY, H264, H264_HW, HEVC, HEVC_HW],
            &[AUTO, COPY, AAC, MP3, STRIP],
        ),
        _ => None,
    }
}

fn apple(target: FormatId) -> bool {
    matches!(target, FormatId::Mp4 | FormatId::Mov | FormatId::M4v)
}

/// Whether `auto` may copy this video codec: Apple containers only keep what
/// QuickTime plays.
fn auto_copies_video(target: FormatId, c: &Container, codec: &str) -> bool {
    c.video.contains(&codec)
        && (!apple(target)
            || matches!(codec, "h264" | "hevc")
            || (codec == "prores" && target == FormatId::Mov))
}

fn auto_copies_audio(target: FormatId, c: &Container, codec: &str) -> bool {
    c.audio.contains(&codec) && (!apple(target) || codec != "opus")
}

struct Options<'a>(&'a OptionValues);

impl Options<'_> {
    fn choice<'a>(&'a self, key: &str, default: &'a str) -> &'a str {
        self.0
            .get(key)
            .and_then(OptionValue::as_choice)
            .unwrap_or(default)
    }

    fn int(&self, key: &str, default: i64) -> i64 {
        self.0
            .get(key)
            .and_then(OptionValue::as_int)
            .unwrap_or(default)
    }
}

fn pick_encoder(encoders: &Encoders, names: &[&'static str]) -> Result<&'static str, String> {
    names
        .iter()
        .copied()
        .find(|name| encoders.has(name))
        .ok_or_else(|| format!("FFmpeg is missing the '{}' encoder", names[0]))
}

/// Speed preset as (x264 name, VP9/AOM cpu-used, SVT-AV1 preset).
fn preset(name: &str) -> (&'static str, u8, u8) {
    match name {
        "ultrafast" => ("ultrafast", 5, 12),
        "veryfast" => ("veryfast", 4, 10),
        "fast" => ("fast", 3, 9),
        "slow" => ("slow", 1, 5),
        "veryslow" => ("veryslow", 0, 3),
        _ => ("medium", 2, 8),
    }
}

fn video_args(
    codec: &str,
    target: FormatId,
    values: &Options,
    encoders: &Encoders,
) -> Result<Vec<String>, String> {
    let mut args: Vec<String> = Vec::new();
    let mut push = |items: &[&str]| args.extend(items.iter().map(|s| (*s).to_owned()));
    let by_bitrate = values.choice("rate_control", "crf") == "bitrate";
    let bitrate = format!("{}k", values.int("video_bitrate", 4000).clamp(100, 200_000));
    let crf = values.int("crf", -1).clamp(-1, 63);
    let quality = |default: i64| if crf < 0 { default } else { crf }.to_string();
    let (speed, cpu_used, svt) = preset(values.choice("preset", "medium"));
    let mut pix_fmt = "yuv420p";
    match codec {
        "h264" | "hevc" => {
            let h264 = codec == "h264";
            let name = if h264 { "libx264" } else { "libx265" };
            push(&["-c:v", pick_encoder(encoders, &[name])?, "-preset", speed]);
            if by_bitrate {
                push(&["-b:v", &bitrate]);
            } else {
                push(&["-crf", &quality(if h264 { 23 } else { 28 })]);
            }
            let key = if h264 { "h264_profile" } else { "hevc_profile" };
            match values.choice(key, "auto") {
                profile @ ("baseline" | "main" | "high") => push(&["-profile:v", profile]),
                "main10" => {
                    push(&["-profile:v", "main10"]);
                    pix_fmt = "yuv420p10le";
                }
                _ => {}
            }
        }
        "h264_hw" | "hevc_hw" => {
            let name = if codec == "h264_hw" {
                "h264_videotoolbox"
            } else {
                "hevc_videotoolbox"
            };
            push(&["-c:v", pick_encoder(encoders, &[name])?]);
            if by_bitrate {
                push(&["-b:v", &bitrate]);
            } else {
                // VideoToolbox has no CRF; its 1–100 quality runs the other way.
                let q = if crf < 0 {
                    65
                } else {
                    (100 - crf * 2).clamp(1, 100)
                };
                push(&["-q:v", &q.to_string()]);
            }
        }
        "vp9" => {
            let cpu = cpu_used.to_string();
            push(&["-c:v", pick_encoder(encoders, &["libvpx-vp9"])?]);
            push(&["-deadline", "good", "-cpu-used", &cpu, "-row-mt", "1"]);
            if by_bitrate {
                push(&["-b:v", &bitrate]);
            } else {
                push(&["-crf", &quality(32), "-b:v", "0"]);
            }
        }
        "av1" => {
            let name = pick_encoder(encoders, &["libsvtav1", "libaom-av1"])?;
            push(&["-c:v", name]);
            if name == "libsvtav1" {
                push(&["-preset", &svt.to_string()]);
            } else {
                push(&["-cpu-used", &(cpu_used + 2).to_string()]);
            }
            if by_bitrate {
                push(&["-b:v", &bitrate]);
            } else {
                push(&["-crf", &quality(35)]);
                if name == "libaom-av1" {
                    push(&["-b:v", "0"]);
                }
            }
        }
        "prores" => {
            push(&[
                "-c:v",
                pick_encoder(encoders, &["prores_ks"])?,
                "-profile:v",
                "2",
            ]);
            pix_fmt = "yuv422p10le";
        }
        "mpeg4" | "flv1" | "wmv2" | "mpeg2" => {
            let name = match codec {
                "flv1" => "flv",
                "mpeg2" => "mpeg2video",
                other => other,
            };
            let name = encoders
                .has(name)
                .then_some(name)
                .ok_or_else(|| format!("FFmpeg is missing the '{name}' encoder"))?;
            push(&["-c:v", name]);
            if by_bitrate {
                push(&["-b:v", &bitrate]);
            } else {
                let q = if crf < 0 { 4 } else { (crf / 3).clamp(2, 31) };
                push(&["-q:v", &q.to_string()]);
            }
        }
        other => {
            return Err(format!(
                "Codec '{other}' is not available in {}",
                target.label()
            ));
        }
    }
    push(&["-pix_fmt", pix_fmt]);
    if codec.starts_with("hevc") && apple(target) {
        push(&["-tag:v", "hvc1"]);
    }
    Ok(args)
}

/// Scale, crop, pad and frame-rate filters; `None` keeps the source frames.
fn filters(values: &OptionValues) -> Result<Option<String>, String> {
    let options = Options(values);
    let edge = |key: &str| -> Result<i64, String> {
        let value = options.int(key, 0);
        if !(0..=MAX_EDGE).contains(&value) || value % 2 != 0 {
            return Err(format!(
                "Size must be an even number of pixels up to {MAX_EDGE}"
            ));
        }
        Ok(value)
    };
    let (width, height) = (edge("width")?, edge("height")?);
    let fit = options.choice("fit", "max");
    let color = values
        .get("pad_color")
        .and_then(OptionValue::as_text)
        .and_then(crate::convert::schema::parse_color_hex)
        .unwrap_or_default();
    let mut chain = Vec::new();
    const SHRINK: &str = "force_original_aspect_ratio=decrease:force_divisible_by=2";
    match (width, height) {
        (0, 0) => {}
        (w, 0) if fit == "max" => chain.push(format!("scale=w='min({w},trunc(iw/2)*2)':h=-2")),
        (0, h) if fit == "max" => chain.push(format!("scale=w=-2:h='min({h},trunc(ih/2)*2)'")),
        (w, 0) => chain.push(format!("scale=w={w}:h=-2")),
        (0, h) => chain.push(format!("scale=w=-2:h={h}")),
        (w, h) => match fit {
            "crop" => chain.push(format!(
                "scale=w={w}:h={h}:force_original_aspect_ratio=increase,crop={w}:{h}"
            )),
            "scale" => chain.push(format!("scale=w={w}:h={h}")),
            "pad" => {
                let [r, g, b] = color;
                chain.push(format!(
                    "scale=w={w}:h={h}:{SHRINK},pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:color=0x{r:02X}{g:02X}{b:02X}"
                ));
            }
            _ => chain.push(format!("scale=w='min({w},iw)':h='min({h},ih)':{SHRINK}")),
        },
    }
    let fps = options.int("fps", 0);
    if !(0..=240).contains(&fps) {
        return Err("Frame rate must be between 0 and 240".into());
    }
    if fps > 0 {
        chain.push(format!("fps={fps}"));
    }
    Ok((!chain.is_empty()).then(|| chain.join(",")))
}

pub(super) fn seconds(ms: u64) -> String {
    format!("{}.{:03}", ms / 1000, ms % 1000)
}

/// One FFmpeg run: its arguments and the duration progress is measured
/// against.
#[derive(Debug, PartialEq)]
pub struct Plan {
    pub args: Vec<OsString>,
    pub duration_ms: Option<u64>,
}

/// A second input muxed or composited over the source (#648).
#[derive(Clone, Debug, Default)]
pub struct Extra {
    /// Input options and `-i` for the second file.
    pub input: Vec<OsString>,
    /// `overlay` position; the second input is drawn over the frames.
    pub overlay: Option<&'static str>,
    /// Codec of the soft subtitle track taken from the second input.
    pub subtitle: Option<&'static str>,
}

/// The soft subtitle codec `target` can hold.
pub fn soft_subtitle_codec(target: FormatId) -> Option<&'static str> {
    match target {
        FormatId::Mp4 | FormatId::M4v | FormatId::Mov => Some("mov_text"),
        FormatId::Mkv => Some("copy"),
        FormatId::Webm => Some("webvtt"),
        _ => None,
    }
}

/// Build the argument list. `progress` receives FFmpeg's `-progress` lines.
pub fn plan(
    source: &Path,
    output: &Path,
    progress: &Path,
    target: FormatId,
    values: &OptionValues,
    info: &MediaInfo,
    video_encoders: &Encoders,
    audio_encoders: &Encoders,
) -> Result<Plan, String> {
    plan_with(
        source,
        output,
        progress,
        target,
        values,
        info,
        video_encoders,
        audio_encoders,
        &Extra::default(),
    )
}

/// [`plan`] with a subtitle or overlay input.
pub fn plan_with(
    source: &Path,
    output: &Path,
    progress: &Path,
    target: FormatId,
    values: &OptionValues,
    info: &MediaInfo,
    video_encoders: &Encoders,
    audio_encoders: &Encoders,
    extra: &Extra,
) -> Result<Plan, String> {
    if [source, output, progress].iter().any(|p| !p.is_absolute()) {
        return Err("FFmpeg paths must be absolute".into());
    }
    let options = Options(values);
    let range = match values.get("trim") {
        Some(OptionValue::TimeRange { start_ms, end_ms }) => {
            validate_trim(*start_ms, *end_ms, info.duration_ms)?
        }
        _ => None,
    };
    let mut args: Vec<OsString> = ["-nostdin", "-n", "-nostats", "-progress"]
        .map(OsString::from)
        .into();
    args.push(progress.into());
    let text = |args: &mut Vec<OsString>, items: &[&str]| {
        args.extend(items.iter().map(OsString::from));
    };
    if let Some((start, end)) = range {
        text(
            &mut args,
            &["-ss", &seconds(start), "-t", &seconds(end - start)],
        );
    }
    text(&mut args, &["-protocol_whitelist", "file", "-i"]);
    args.push(source.into());
    args.extend(extra.input.iter().cloned());

    let bitrate = format!("{}k", options.choice("audio_bitrate", "192"));
    if let Some((encoder, muxer, lossy)) = audio_output(target) {
        if info.of_kind(StreamKind::Audio).next().is_none() {
            return Err("This video has no audio track".into());
        }
        let encoder = pick_encoder(audio_encoders, &[encoder])?;
        text(&mut args, &["-map", "0:a:0", "-vn", "-c:a", encoder]);
        if lossy {
            text(&mut args, &["-b:a", &bitrate]);
        }
        text(&mut args, &["-f", muxer]);
    } else {
        let c = container(target)
            .ok_or_else(|| format!("{} output is not a video target", target.label()))?;
        let video = info.video().ok_or("This file has no video stream")?;
        let filters = filters(values)?;
        let mut codec = options.choice("codec", "auto");
        if !c.video_choices.iter().any(|(id, _)| *id == codec) {
            return Err(format!(
                "Codec '{codec}' is not available in {}",
                target.label()
            ));
        }
        if codec == "auto" {
            codec = if filters.is_none()
                && extra.overlay.is_none()
                && auto_copies_video(target, &c, &video.codec)
            {
                "copy"
            } else {
                c.default_video
            };
        }
        let picture = match extra.overlay {
            Some(_) => "[v]".to_owned(),
            None => format!("0:{}", video.index),
        };
        text(&mut args, &["-map", &picture]);
        if codec == "copy" {
            if filters.is_some() || extra.overlay.is_some() {
                return Err("Stream copy cannot resize or change the frame rate".into());
            }
            if !c.video.contains(&video.codec.as_str()) {
                return Err(format!(
                    "{} cannot hold {} video without re-encoding",
                    target.label(),
                    video.codec
                ));
            }
            text(&mut args, &["-c:v", "copy"]);
            if video.codec == "hevc" && apple(target) {
                text(&mut args, &["-tag:v", "hvc1"]);
            }
            // AVI wants Annex B H.264, which MP4 and Matroska do not store.
            if video.codec == "h264" && target == FormatId::Avi {
                text(&mut args, &["-bsf:v", "h264_mp4toannexb"]);
            }
        } else {
            args.extend(
                video_args(codec, target, &options, video_encoders)?
                    .into_iter()
                    .map(OsString::from),
            );
            let mut filters = filters;
            // MPEG-2 only allows broadcast frame rates.
            let broadcast = [23.976, 24., 25., 29.97, 30., 50., 59.94, 60.];
            if codec == "mpeg2"
                && options.int("fps", 0) == 0
                && !video
                    .fps
                    .is_some_and(|fps| broadcast.iter().any(|b| (fps - b).abs() < 0.01))
            {
                filters = Some(match filters {
                    Some(chain) => format!("{chain},fps=30"),
                    None => "fps=30".into(),
                });
            }
            // 4:2:0 encoders need even frame sizes.
            if options.int("width", 0) == 0 && options.int("height", 0) == 0 {
                filters = Some(match filters {
                    Some(chain) => format!("{EVEN},{chain}"),
                    None => EVEN.into(),
                });
            }
            if let Some(position) = extra.overlay {
                let graph = format!(
                    "[0:{}]{}[base];[base][1:v]overlay={position}[v]",
                    video.index,
                    filters.as_deref().unwrap_or("null")
                );
                text(&mut args, &["-filter_complex", &graph]);
            } else if let Some(filters) = filters {
                text(&mut args, &["-vf", &filters]);
            }
        }

        let audio = options.choice("audio", "auto");
        if !c.audio_choices.iter().any(|(id, _)| *id == audio) {
            return Err(format!(
                "Audio '{audio}' is not available in {}",
                target.label()
            ));
        }
        let tracks: Vec<&str> = info
            .of_kind(StreamKind::Audio)
            .map(|s| s.codec.as_str())
            .collect();
        if audio == "strip" || tracks.is_empty() {
            text(&mut args, &["-an"]);
        } else {
            // The legacy containers reliably hold one track.
            let many = apple(target) || matches!(target, FormatId::Mkv | FormatId::Ts);
            let tracks = if many { &tracks[..] } else { &tracks[..1] };
            text(&mut args, &["-map", if many { "0:a" } else { "0:a:0" }]);
            let copy = match audio {
                "copy" => {
                    if let Some(bad) = tracks.iter().find(|t| !c.audio.contains(t)) {
                        return Err(format!(
                            "{} cannot hold {bad} audio without re-encoding",
                            target.label()
                        ));
                    }
                    true
                }
                "auto" => tracks.iter().all(|t| auto_copies_audio(target, &c, t)),
                _ => false,
            };
            if copy {
                text(&mut args, &["-c:a", "copy"]);
            } else {
                let codec = if audio == "auto" {
                    c.default_audio
                } else {
                    audio
                };
                let encoder = pick_encoder(
                    audio_encoders,
                    match codec {
                        "mp3" => &["libmp3lame"],
                        "opus" => &["libopus"],
                        "mp2" => &["mp2"],
                        "wmav2" => &["wmav2"],
                        _ => &["aac"],
                    },
                )?;
                text(&mut args, &["-c:a", encoder, "-b:a", &bitrate]);
                if target == FormatId::Mpeg {
                    text(&mut args, &["-ar", "48000"]);
                }
            }
        }
        if let Some(codec) = extra.subtitle {
            // Matroska keeps every track; the others only take text ones.
            if target == FormatId::Mkv {
                text(&mut args, &["-map", "0:s?"]);
            } else {
                let text_codecs = ["subrip", "mov_text", "webvtt", "ass", "ssa", "text"];
                for track in info.of_kind(StreamKind::Subtitle) {
                    if text_codecs.contains(&track.codec.as_str()) {
                        text(&mut args, &["-map", &format!("0:{}", track.index)]);
                    }
                }
            }
            text(&mut args, &["-map", "1:0", "-c:s", codec, "-dn"]);
        } else {
            text(&mut args, &["-sn", "-dn"]);
        }
        if apple(target) {
            text(&mut args, &["-movflags", "+faststart"]);
        }
        text(&mut args, &["-f", c.muxer]);
    }
    args.push(output.into());
    Ok(Plan {
        args,
        duration_ms: match range {
            Some((start, end)) => Some(end - start),
            None => info.duration_ms,
        },
    })
}

/// The newest position in FFmpeg `-progress` output, as `0.0..=1.0`.
pub fn parse_progress(text: &str, duration_ms: Option<u64>) -> Option<f32> {
    // Only complete lines: the file is read while FFmpeg is writing it.
    let complete = &text[..text.rfind('\n')?];
    let mut latest = None;
    for line in complete.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match (key.trim(), value.trim()) {
            ("progress", "end") => return Some(1.0),
            // Both keys carry microseconds.
            ("out_time_us" | "out_time_ms", value) => {
                if let (Ok(us), Some(ms @ 1..)) = (value.parse::<i64>(), duration_ms) {
                    latest = Some((us as f64 / (ms as f64 * 1000.0)).clamp(0.0, 1.0) as f32);
                }
            }
            _ => {}
        }
    }
    latest
}

fn tail(path: &Path) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(2048))).ok()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// One job's FFmpeg runs, sharing cancellation and progress.
pub(super) struct Run<'a> {
    pub registry: &'a ToolRegistry,
    pub log: std::path::PathBuf,
    pub cancelled: &'a dyn Fn() -> bool,
    pub progress: &'a dyn Fn(f32),
}

impl Run<'_> {
    /// Run `args` writing `output`, reporting progress across `span`.
    pub(super) fn ffmpeg(
        &self,
        args: &[OsString],
        output: &Path,
        duration_ms: Option<u64>,
        (from, to): (f32, f32),
    ) -> Result<(), String> {
        let logged = args.iter().any(|a| a == "-progress");
        let mut all: Vec<OsString> = Vec::new();
        if !logged {
            all.extend(["-progress".into(), self.log.clone().into()]);
        }
        all.extend_from_slice(args);
        let read_at = Cell::new(Instant::now());
        // The runner polls this while FFmpeg works, so it doubles as the reader.
        let watch = || {
            if read_at.get().elapsed() >= Duration::from_millis(200) {
                read_at.set(Instant::now());
                if let Some(fraction) =
                    tail(&self.log).and_then(|text| parse_progress(&text, duration_ms))
                {
                    (self.progress)(from + fraction * (to - from));
                }
            }
            (self.cancelled)()
        };
        let result = self
            .registry
            .command(ToolId::Ffmpeg)
            .map_err(|e| e.to_string())?
            .args(&all)
            .output(output)
            .run(&LIMITS, &watch);
        let _ = std::fs::remove_file(&self.log);
        if let Err(error) = result {
            if output.is_file() {
                let _ = std::fs::remove_file(output);
            }
            return Err(error.to_string());
        }
        (self.progress)(to);
        Ok(())
    }
}

/// Probe `source`, then run FFmpeg into the not-yet-existing `staged` path.
/// Helper files are written beside `staged`, which must be in a private stage.
/// Blocking: call off the main thread.
pub fn execute(
    registry: &ToolRegistry,
    source: &Path,
    staged: &Path,
    target: FormatId,
    values: &OptionValues,
    cancelled: &dyn Fn() -> bool,
    progress: &dyn Fn(f32),
) -> Result<(), String> {
    let tool = registry
        .tool(ToolId::Ffmpeg)
        .ok_or("Requires FFmpeg (not installed)")?;
    let source = std::path::absolute(source).map_err(|e| e.to_string())?;
    let staged = std::path::absolute(staged).map_err(|e| e.to_string())?;
    // Fail on a bad subtitle file before any process starts.
    let subtitles = values
        .get("subtitle_file")
        .and_then(OptionValue::as_text)
        .map(|path| super::overlay::load_subtitles(Path::new(path.trim())))
        .transpose()?;
    let info = super::probe::probe(registry, &source, cancelled)?;
    let run = Run {
        registry,
        log: staged.with_extension("progress"),
        cancelled,
        progress,
    };
    if matches!(target, FormatId::Gif | FormatId::WebP) {
        super::animate::execute(&run, &source, &staged, target, values, &info)?;
        progress(1.0);
        return Ok(());
    }
    let mut values = values.clone();
    let extra = extra_input(
        &run,
        &source,
        &staged,
        target,
        &mut values,
        &info,
        subtitles,
    )?;
    let plan = plan_with(
        &source,
        &staged,
        &run.log,
        target,
        &values,
        &info,
        &tool.video_encoders,
        &tool.audio_encoders,
        &extra,
    )?;
    run.ffmpeg(&plan.args, &staged, plan.duration_ms, (0.0, 1.0))?;
    progress(1.0);
    Ok(())
}

/// Stage the watermark or subtitle input the form asks for.
fn extra_input(
    run: &Run,
    source: &Path,
    staged: &Path,
    target: FormatId,
    values: &mut OptionValues,
    info: &MediaInfo,
    subtitles: Option<crate::subtitles::SubtitleDocument>,
) -> Result<Extra, String> {
    let mark = crate::watermark::spec_from_values(values);
    if mark.is_none() && subtitles.is_none() {
        return Ok(Extra::default());
    }
    let range = match values.get("trim") {
        Some(OptionValue::TimeRange { start_ms, end_ms }) => {
            validate_trim(*start_ms, *end_ms, info.duration_ms)?
        }
        _ => None,
    };
    let (start, end) = match range {
        Some((start, end)) => (start, Some(end)),
        None => (0, info.duration_ms),
    };
    let folder = staged.parent().ok_or("Invalid staging path")?;
    let input = |format: &[&str], path: &Path| {
        let mut args: Vec<OsString> = ["-protocol_whitelist", "file"]
            .iter()
            .chain(format)
            .chain(&["-i"])
            .map(OsString::from)
            .collect();
        args.push(path.into());
        args
    };
    let soft = subtitles.is_some()
        && values.get("subtitle_mode").and_then(OptionValue::as_choice) != Some("burn");
    if let (true, Some(doc)) = (soft, &subtitles) {
        let codec = soft_subtitle_codec(target).ok_or_else(|| {
            format!(
                "{} cannot hold a subtitle track; choose burn-in",
                target.label()
            )
        })?;
        let cues = super::overlay::cues(doc, start, end);
        if cues.is_empty() {
            return Err("No subtitle cue falls inside the video".into());
        }
        let srt = folder.join("track.srt");
        std::fs::write(&srt, super::overlay::to_srt(&cues)).map_err(|e| e.to_string())?;
        // A copied trim starts on a keyframe, which would shift the cues.
        if range.is_some()
            && let Some(c) = container(target)
        {
            values.insert(
                "codec".into(),
                OptionValue::Choice(c.default_video.to_owned()),
            );
        }
        return Ok(Extra {
            input: input(&[], &srt),
            overlay: None,
            subtitle: Some(codec),
        });
    }
    // The decoded frame size, after rotation and the even-size crop.
    let video = info.video().ok_or("This file has no video stream")?;
    let still = folder.join("frame.png");
    let mut args: Vec<OsString> = ["-n", "-nostats", "-ss", &seconds(start), "-i"]
        .map(OsString::from)
        .into();
    args.push(source.into());
    args.extend(
        [
            "-map",
            &format!("0:{}", video.index),
            "-vf",
            EVEN,
            "-frames:v",
            "1",
            "-update",
            "1",
        ]
        .map(OsString::from),
    );
    args.push(still.clone().into());
    run.ffmpeg(&args, &still, None, (0.0, 0.0))?;
    let frame = image::image_dimensions(&still).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(&still);
    if let Some(spec) = mark {
        let png = folder.join("watermark.png");
        super::overlay::watermark_png(&spec, frame, &png)?;
        return Ok(Extra {
            input: input(&[], &png),
            overlay: Some("0:0"),
            subtitle: None,
        });
    }
    let doc = subtitles.ok_or("No subtitle file")?;
    let cues = super::overlay::cues(&doc, start, end);
    let list = super::overlay::burn_track(&cues, frame, folder, run.cancelled)?;
    Ok(Extra {
        // The list names only files written above; `option` needs -safe 0.
        input: input(&["-f", "concat", "-safe", "0"], &list),
        overlay: Some("0:H-h"),
        subtitle: None,
    })
}

type SubtitleStamp = (std::path::PathBuf, std::time::SystemTime, u64);

/// The last subtitle file checked. The form revalidates on every keystroke,
/// so an unchanged file is not parsed again.
fn check_subtitles(path: &Path) -> Result<(), String> {
    static LAST: Mutex<Option<(SubtitleStamp, Result<(), String>)>> = Mutex::new(None);
    let load = || super::overlay::load_subtitles(path).map(drop);
    let Some((modified, len)) = std::fs::metadata(path)
        .ok()
        .and_then(|meta| Some((meta.modified().ok()?, meta.len())))
    else {
        return load();
    };
    let stamp = (path.to_path_buf(), modified, len);
    let mut last = LAST
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match &*last {
        Some((seen, result)) if *seen == stamp => result.clone(),
        _ => {
            let result = load();
            *last = Some((stamp, result.clone()));
            result
        }
    }
}

/// Form-level checks the schema cannot express.
pub(super) fn bounds_errors(schema: &OptionSchema, values: &OptionValues) -> Vec<ValidationError> {
    let mut errors = Vec::new();
    let has = |key: &str| schema.fields.iter().any(|f| f.key == key);
    if has("subtitle_file")
        && let Some(path) = values.get("subtitle_file").and_then(OptionValue::as_text)
        && let Err(message) = check_subtitles(Path::new(path.trim()))
    {
        errors.push(ValidationError {
            key: "subtitle_file",
            message,
        });
    }
    if !has("codec") || !has("fit") {
        return errors;
    }
    let options = Options(values);
    let mut push = |key, message: &str| {
        errors.push(ValidationError {
            key,
            message: message.to_owned(),
        });
    };
    for key in ["width", "height"] {
        if options.int(key, 0) % 2 != 0 {
            push(key, "Use an even number of pixels");
        }
    }
    let codec = options.choice("codec", "auto");
    if codec == "copy" {
        for key in ["width", "height", "fps"] {
            if options.int(key, 0) != 0 {
                push(key, "Stream copy cannot resize or change the frame rate");
            }
        }
    }
    if matches!(codec, "h264" | "hevc")
        && options.choice("rate_control", "crf") == "crf"
        && options.int("crf", -1) > 51
    {
        push("crf", "H.264 and HEVC accept CRF up to 51");
    }
    errors
}

fn field(
    key: &'static str,
    label: &'static str,
    description: &'static str,
    kind: OptionKind,
    visible_when: VisibilityCondition,
) -> OptionField {
    OptionField {
        key,
        label,
        description,
        kind,
        visible_when,
        required: true,
    }
}

fn choice(
    key: &'static str,
    label: &'static str,
    choices: Choices,
    default: &'static str,
    visible_when: VisibilityCondition,
) -> OptionField {
    field(
        key,
        label,
        "",
        OptionKind::EnumChoice { choices, default },
        visible_when,
    )
}

fn number(
    key: &'static str,
    label: &'static str,
    description: &'static str,
    (min, max, default): (i64, i64, i64),
    unit: &'static str,
    visible_when: VisibilityCondition,
) -> OptionField {
    field(
        key,
        label,
        description,
        OptionKind::IntRange {
            min,
            max,
            step: 1,
            unit,
            default,
        },
        visible_when,
    )
}

const AUDIO_BITRATE: Choices = &[
    ("96", "96 kbps"),
    ("128", "128 kbps"),
    ("192", "192 kbps"),
    ("256", "256 kbps"),
    ("320", "320 kbps"),
];

fn schema(operation: OperationKind, target: FormatId) -> OptionSchema {
    use VisibilityCondition::{Always, Equals};
    let Some(c) = container(target) else {
        let mut fields = vec![TRIM_FIELD];
        if audio_output(target).is_some_and(|(_, _, lossy)| lossy) {
            fields.push(choice(
                "audio_bitrate",
                "Bitrate",
                AUDIO_BITRATE,
                "192",
                Always,
            ));
        }
        return OptionSchema::new(fields);
    };
    // Compressing must re-encode, so it offers neither copy choice.
    let (choices, default) = match operation {
        OperationKind::Optimize => (&c.video_choices[2..], c.default_video),
        OperationKind::Trim => (c.video_choices, "copy"),
        _ => (c.video_choices, "auto"),
    };
    let when = |key, value| Equals { key, value };
    OptionSchema::new(vec![
        TRIM_FIELD,
        choice("codec", "Video Codec", choices, default, Always),
        choice(
            "rate_control",
            "Rate Control",
            &[("crf", "Constant quality"), ("bitrate", "Target bitrate")],
            "crf",
            VisibilityCondition::NotEquals {
                key: "codec",
                value: "copy",
            },
        ),
        number(
            "crf",
            "Quality (CRF)",
            "Lower is better; -1 uses the codec's default.",
            (-1, 63, -1),
            "",
            when("rate_control", "crf"),
        ),
        number(
            "video_bitrate",
            "Video Bitrate",
            "Average video bitrate.",
            (100, 200_000, 4000),
            " kbps",
            when("rate_control", "bitrate"),
        ),
        choice(
            "preset",
            "Encoder Preset",
            &[
                ("ultrafast", "Ultrafast"),
                ("veryfast", "Very fast"),
                ("fast", "Fast"),
                ("medium", "Medium"),
                ("slow", "Slow"),
                ("veryslow", "Very slow"),
            ],
            "medium",
            VisibilityCondition::NotEquals {
                key: "codec",
                value: "copy",
            },
        ),
        choice(
            "h264_profile",
            "Profile",
            &[
                ("auto", "Auto"),
                ("baseline", "Baseline"),
                ("main", "Main"),
                ("high", "High"),
            ],
            "auto",
            when("codec", "h264"),
        ),
        choice(
            "hevc_profile",
            "Profile",
            &[("auto", "Auto"), ("main", "Main"), ("main10", "Main 10")],
            "auto",
            when("codec", "hevc"),
        ),
        number(
            "width",
            "Width",
            "0 keeps the source width or follows the height.",
            (0, MAX_EDGE, 0),
            " px",
            Always,
        ),
        number(
            "height",
            "Height",
            "0 keeps the source height or follows the width.",
            (0, MAX_EDGE, 0),
            " px",
            Always,
        ),
        choice(
            "fit",
            "Fit",
            &[
                ("max", "Fit inside"),
                ("crop", "Crop to fill"),
                ("scale", "Stretch"),
                ("pad", "Pad"),
            ],
            "max",
            Always,
        ),
        field(
            "pad_color",
            "Pad Color",
            "Background around a padded frame.",
            OptionKind::ColorHex { default: "#000000" },
            when("fit", "pad"),
        ),
        number(
            "fps",
            "Frame Rate",
            "0 keeps the source frame rate.",
            (0, 240, 0),
            " fps",
            Always,
        ),
        choice("audio", "Audio", c.audio_choices, "auto", Always),
        choice(
            "audio_bitrate",
            "Audio Bitrate",
            AUDIO_BITRATE,
            "192",
            VisibilityCondition::NotEquals {
                key: "audio",
                value: "strip",
            },
        ),
    ])
}

fn crf_field(visible_when: VisibilityCondition) -> OptionField {
    number(
        "crf",
        "Quality (CRF)",
        "Lower is better; -1 uses the codec's default.",
        (-1, 51, -1),
        "",
        visible_when,
    )
}

fn animation_schema(target: FormatId) -> OptionSchema {
    use super::animate::{DEFAULT_FPS, DEFAULT_WIDTH, MAX_EDGE, MAX_FPS};
    use VisibilityCondition::Always;
    let mut fields = vec![
        TRIM_FIELD,
        number(
            "fps",
            "Frame Rate",
            "Frames sampled per second.",
            (1, MAX_FPS, DEFAULT_FPS),
            " fps",
            Always,
        ),
        number(
            "max_width",
            "Max Width",
            "Narrower videos keep their size.",
            (16, MAX_EDGE, DEFAULT_WIDTH),
            " px",
            Always,
        ),
        number(
            "loops",
            "Loop Count",
            "Total plays; 0 repeats forever.",
            (0, 1000, 0),
            "",
            Always,
        ),
    ];
    if target == FormatId::WebP {
        fields.push(field(
            "lossless",
            "Lossless",
            "",
            OptionKind::Bool { default: false },
            Always,
        ));
        fields.push(number(
            "quality",
            "Quality",
            "Lossy quality.",
            (1, 100, 80),
            "",
            Always,
        ));
    }
    OptionSchema::new(fields)
}

fn watermark_schema() -> OptionSchema {
    let mut schema = crate::convert::routes::watermark_schema();
    schema.fields.push(TRIM_FIELD);
    schema.fields.push(crf_field(VisibilityCondition::Always));
    schema
}

fn subtitle_schema(target: FormatId) -> OptionSchema {
    use VisibilityCondition::{Always, Equals};
    let (choices, default): (Choices, _) = if soft_subtitle_codec(target).is_some() {
        (
            &[("soft", "Separate track"), ("burn", "Burned into frames")],
            "soft",
        )
    } else {
        (&[("burn", "Burned into frames")], "burn")
    };
    OptionSchema::new(vec![
        field(
            "subtitle_file",
            "Subtitle File",
            "Path of an .srt or .vtt file.",
            OptionKind::Text {
                placeholder: "/path/to/subtitles.srt",
                default: "",
                max_len: 4096,
            },
            Always,
        ),
        choice("subtitle_mode", "Mode", choices, default, Always),
        TRIM_FIELD,
        crf_field(Equals {
            key: "subtitle_mode",
            value: "burn",
        }),
    ])
}

pub(super) fn routes() -> Vec<ConversionRoute> {
    let route = |id, sources, operation, target, encoders, summary| ConversionRoute {
        id,
        sources,
        operation,
        target,
        engine: EngineTier::OptionalCli(ToolId::Ffmpeg),
        required_encoders: encoders,
        schema: schema(operation, target),
        summary,
        provider: RouteProvider::Ffmpeg { target },
    };
    let mut routes = Vec::new();
    for (index, &target) in CONTAINERS.iter().enumerate() {
        // WebM can be neither compressed nor re-encoded without these.
        let needed: &[&str] = if target == FormatId::Webm {
            &["libvpx-vp9", "libsvtav1", "libaom-av1"]
        } else {
            &[]
        };
        let only = &CONTAINERS[index..=index];
        routes.push(route(
            "video.ffmpeg.convert",
            CONTAINERS,
            OperationKind::Convert,
            target,
            needed,
            "Transcode or remux with local FFmpeg",
        ));
        routes.push(route(
            "video.ffmpeg.optimize",
            only,
            OperationKind::Optimize,
            target,
            needed,
            "Compress with local FFmpeg",
        ));
        routes.push(route(
            "video.ffmpeg.trim",
            only,
            OperationKind::Trim,
            target,
            &[],
            "Cut the chosen range with local FFmpeg",
        ));
        routes.push(ConversionRoute {
            schema: watermark_schema(),
            ..route(
                "video.ffmpeg.watermark",
                only,
                OperationKind::Watermark,
                target,
                needed,
                "Text or logo burned into a new copy with local FFmpeg",
            )
        });
        routes.push(ConversionRoute {
            schema: subtitle_schema(target),
            ..route(
                "video.ffmpeg.subtitles",
                only,
                OperationKind::Subtitles,
                target,
                needed,
                "Attach or burn in SRT/VTT subtitles with local FFmpeg",
            )
        });
    }
    for target in [FormatId::Gif, FormatId::WebP] {
        routes.push(ConversionRoute {
            schema: animation_schema(target),
            ..route(
                "video.ffmpeg.animation",
                CONTAINERS,
                OperationKind::Convert,
                target,
                &[],
                "Animate a clip with local FFmpeg",
            )
        });
    }
    for (target, encoder, summary) in [
        (
            FormatId::M4a,
            &["aac"][..],
            "Extract the audio track as AAC with local FFmpeg",
        ),
        (
            FormatId::Mp3,
            &["libmp3lame"],
            "Extract the audio track as MP3 with local FFmpeg",
        ),
        (
            FormatId::Wav,
            &["pcm_s16le"],
            "Extract the audio track as WAV with local FFmpeg",
        ),
        (
            FormatId::Flac,
            &["flac"],
            "Extract the audio track as FLAC with local FFmpeg",
        ),
        (
            FormatId::Opus,
            &["libopus"],
            "Extract the audio track as Opus with local FFmpeg",
        ),
    ] {
        routes.push(route(
            "video.ffmpeg.audio",
            CONTAINERS,
            OperationKind::Convert,
            target,
            encoder,
            summary,
        ));
    }
    routes
}

#[cfg(test)]
mod tests;
