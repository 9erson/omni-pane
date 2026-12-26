use super::{Command, name};
use crate::file_watch::Stamp;
use crate::save_flow::{SaveFailure, SavePlan};
use crate::surface_a11y::spoken_time;
use crate::tab_capabilities::{Activity, TabCapabilities, TabEdits, ViewerVerbs, ZoomGesture};
use crate::viewer_commands::{AudioCommand, ViewerCommand};
use gpui::AccessibleAction;
use gpui::Role;
use gpui::accesskit::ActionData;
use gpui::{
    Animation, AnimationExt, AnyElement, App, Bounds, Context, FocusHandle, Focusable, MouseButton,
    MouseDownEvent, MouseMoveEvent, Pixels, Render, Task, Window, canvas, div, ease_out_quint,
    fill, prelude::*, px, quad,
};
use gpui_component::{
    ActiveTheme,
    button::Button,
    menu::{ContextMenuExt, PopupMenu},
};
use omni_core::audio_edit::structure::{AudioSplitPlan, SplitMarker};
use omni_core::audio_edit::{
    AudioBuffer, AudioSelection, BufferAnalysis, CLIP_THRESHOLD, Handle, MAX_EDIT_BYTES,
    MAX_EDIT_SAMPLES, PressKind, SPECTRUM_BANDS, WavInfo,
    convert::{
        self, Conversion, EditCapability, EditDecision, Stage, Target, classify_edit,
        probe_encoders,
    },
    selection::CLICK_SLOP_PX,
};
use omni_core::tab_footer::{TabFooterInfo, TabSummary};
use omni_core::{
    MediaState, Resource,
    viewer::{
        clamp_audio_position, clamp_audio_speed, detect_audio_format, format_audio_time,
        next_audio_speed,
    },
};
use rodio::mixer::Mixer;
use rodio::{Decoder, DeviceSinkBuilder, MixerDeviceSink, Player};
use std::{
    cell::Cell,
    fs,
    io::Read,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use symphonia::{
    core::{
        audio::SampleBuffer,
        codecs::{
            CODEC_TYPE_AAC, CODEC_TYPE_FLAC, CODEC_TYPE_MP3, CODEC_TYPE_OPUS, CODEC_TYPE_PCM_F32BE,
            CODEC_TYPE_PCM_F32LE, CODEC_TYPE_PCM_F64BE, CODEC_TYPE_PCM_F64LE, CODEC_TYPE_PCM_S8,
            CODEC_TYPE_PCM_S16BE, CODEC_TYPE_PCM_S16LE, CODEC_TYPE_PCM_S24BE, CODEC_TYPE_PCM_S24LE,
            CODEC_TYPE_PCM_S32BE, CODEC_TYPE_PCM_S32LE, CODEC_TYPE_PCM_U8, CODEC_TYPE_VORBIS,
            CodecParameters, CodecType,
        },
        errors::Error as SymphoniaError,
        formats::FormatOptions,
        io::MediaSourceStream,
        meta::MetadataOptions,
        probe::Hint,
    },
    default::{get_codecs, get_probe},
};

/// Fixed peak-bucket count for the waveform; decode memory stays O(buckets).
pub(crate) const WAVEFORM_BUCKETS: usize = 2000;
/// Waveform decode stops after 30 minutes so hour-long files open promptly.
const WAVEFORM_MAX_DECODE_SECS: u64 = 30 * 60;
const POSITION_TICK_MS: u64 = 200;
const SEEK_STEP_MS: u64 = 5000;
const HUD_FADE_DELAY_MS: u64 = 2000;
const AUDIO_OUTPUT_UNAVAILABLE: &str = "Audio output unavailable";

// ---- Control groups (#429) -------------------------------------------------
//
// GPUI-free descriptor of the audio surface's labeled control rows. Group
// membership, ordering, labels and per-entry visibility are computed here so
// unit tests can pin them without a window; the render code only iterates the
// descriptor and dispatches each entry through the command-button helper.
// Presentational only: no new commands, no registry/palette/shortcut change.

const FIXED_TIMELINE_REASON: &str = "Length locked (extra chunks or cues)";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ControlGroupKind {
    Selection,
    Playback,
    File,
}

/// One button in a labeled group. `visible` resolves the entry's gating
/// condition against the live state; invisible entries stay in the vector so
/// tests can pin both membership and the condition that hides them.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AudioControl {
    pub id: &'static str,
    pub label: &'static str,
    pub command: AudioCommand,
    pub visible: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ControlGroup {
    pub kind: ControlGroupKind,
    pub title: &'static str,
    pub controls: Vec<AudioControl>,
}

/// The live gating state the flat rows read today, gathered once per render.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct ControlGating {
    /// A/B pin is in progress (`Set B` shown) or complete (`Clear loop`).
    selection_active: bool,
    loop_active: bool,
    /// User markers or file cues exist.
    markers: bool,
    multi_stream: bool,
    multi_channel: bool,
    artwork: bool,
    exporting: bool,
    spectrum: bool,
}

impl ControlGating {
    pub(crate) fn selection_active(mut self, active: bool) -> Self {
        self.selection_active = active;
        self
    }

    pub(crate) fn loop_active(mut self, active: bool) -> Self {
        self.loop_active = active;
        self
    }

    pub(crate) fn markers(mut self, present: bool) -> Self {
        self.markers = present;
        self
    }

    pub(crate) fn multi_stream(mut self, multi: bool) -> Self {
        self.multi_stream = multi;
        self
    }

    pub(crate) fn multi_channel(mut self, multi: bool) -> Self {
        self.multi_channel = multi;
        self
    }

    pub(crate) fn artwork(mut self, present: bool) -> Self {
        self.artwork = present;
        self
    }

    pub(crate) fn exporting(mut self, active: bool) -> Self {
        self.exporting = active;
        self
    }

    pub(crate) fn spectrum(mut self, on: bool) -> Self {
        self.spectrum = on;
        self
    }
}

fn entry(
    id: &'static str,
    label: &'static str,
    command: AudioCommand,
    visible: bool,
) -> AudioControl {
    AudioControl {
        id,
        label,
        command,
        visible,
    }
}

/// Labeled control groups for Play mode (#429). Editing verbs live in the
/// docked toolbar (#725), while Selection, Playback and File keep transport,
/// loop, marker, spectrogram and WAV-copy controls at hand.
pub(crate) fn control_groups(gating: ControlGating) -> Vec<ControlGroup> {
    let mut groups = Vec::new();

    let loop_label = if gating.loop_active {
        "Clear loop"
    } else if gating.selection_active {
        "Set B"
    } else {
        "Set A"
    };
    groups.push(ControlGroup {
        kind: ControlGroupKind::Selection,
        title: "Selection",
        controls: vec![
            entry("audio-loop", loop_label, AudioCommand::SetLoop, true),
            entry(
                "audio-clear",
                "Clear selection",
                AudioCommand::ClearSelection,
                gating.selection_active,
            ),
            entry("audio-marker", "Add marker", AudioCommand::AddMarker, true),
            entry(
                "audio-next-marker",
                "Next marker",
                AudioCommand::NextMarker,
                gating.markers,
            ),
            entry(
                "audio-chapter",
                "Loop chapter",
                AudioCommand::LoopChapter,
                gating.markers,
            ),
        ],
    });
    groups.push(ControlGroup {
        kind: ControlGroupKind::Playback,
        title: "Playback",
        controls: vec![
            entry(
                "audio-track",
                "Next stream",
                AudioCommand::NextTrack,
                gating.multi_stream,
            ),
            entry(
                "audio-solo",
                "Cycle solo",
                AudioCommand::NextChannel,
                gating.multi_channel,
            ),
            entry(
                "audio-spectrum",
                if gating.spectrum {
                    "Waveform"
                } else {
                    "Spectrogram"
                },
                AudioCommand::ToggleSpectrum,
                true,
            ),
        ],
    });
    groups.push(ControlGroup {
        kind: ControlGroupKind::File,
        title: "File",
        controls: vec![
            entry(
                "audio-wav-copy",
                "Edit a WAV Copy",
                AudioCommand::EditWavCopy,
                true,
            ),
            entry(
                "audio-cancel",
                "Cancel export",
                AudioCommand::CancelExport,
                gating.exporting,
            ),
        ],
    });

    groups
}

// ---- Shared audio output engine -------------------------------------------

/// One lazily opened OS output stream shared by every open audio tab (mirrors
/// pdf.rs's shared engine). Per-tab `Player`s attach to its `Mixer`; the sink
/// stays alive for the whole process so later tabs avoid device re-open races.
static OUTPUT: Mutex<Option<Arc<MixerDeviceSink>>> = Mutex::new(None);

fn ensure_output() -> Result<Mixer, String> {
    Ok(shared_output()?.mixer().clone())
}

/// The shared output stream, also played through by the Score tab (#669).
pub(crate) fn shared_output() -> Result<Arc<MixerDeviceSink>, String> {
    let mut guard = OUTPUT
        .lock()
        .map_err(|_| "Audio output lock poisoned".to_owned())?;
    if let Some(sink) = guard.as_ref() {
        return Ok(sink.clone());
    }
    let sink =
        DeviceSinkBuilder::open_default_sink().map_err(|_| AUDIO_OUTPUT_UNAVAILABLE.to_owned())?;
    let sink = Arc::new(sink);
    *guard = Some(sink.clone());
    Ok(sink)
}

// ---- Probe (metadata only) -------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq)]
struct AudioMeta {
    /// 0 when the container does not report a length.
    duration_ms: u64,
    codec: Option<String>,
    sample_rate: Option<u32>,
    channels: Option<u32>,
    /// Approximate rate derived from size/duration; `None` when unknown.
    bitrate_kbps: Option<u32>,
    details: Vec<(String, String)>,
    report: Option<serde_json::Value>,
    streams: usize,
    bits: u32,
    markers: Vec<(u64, String)>,
    edit_refusal: Option<String>,
    artwork: bool,
}

struct ProbeOutcome {
    result: Result<AudioMeta, String>,
}

fn format_symphonia_error(err: &SymphoniaError) -> String {
    match err {
        SymphoniaError::IoError(io) => {
            crate::file_watch::short_error(&io.to_string(), "Unable to read audio")
        }
        SymphoniaError::DecodeError(msg) => format!("Corrupt audio data ({msg})"),
        SymphoniaError::SeekError(_) => "Unsupported seek in audio file".to_owned(),
        SymphoniaError::Unsupported(_) => "Unsupported audio format".to_owned(),
        SymphoniaError::LimitError(_) => "Audio exceeds decoder limits".to_owned(),
        SymphoniaError::ResetRequired => "Corrupt audio data".to_owned(),
    }
}

fn format_decoder_error(err: rodio::decoder::DecoderError) -> String {
    use rodio::decoder::DecoderError;
    match err {
        DecoderError::UnrecognizedFormat => "Unsupported or corrupt audio format".to_owned(),
        DecoderError::NoStreams => "No audio streams found in file".to_owned(),
        DecoderError::IoError(msg) => msg,
        _ => "Unable to open audio file".to_owned(),
    }
}

fn codec_label(codec: CodecType, bits_per_sample: Option<u32>) -> String {
    match codec {
        CODEC_TYPE_MP3 => "MP3".to_owned(),
        CODEC_TYPE_AAC => "AAC".to_owned(),
        CODEC_TYPE_FLAC => "FLAC".to_owned(),
        CODEC_TYPE_VORBIS => "Vorbis".to_owned(),
        CODEC_TYPE_OPUS => "Opus".to_owned(),
        CODEC_TYPE_PCM_S8 | CODEC_TYPE_PCM_U8 | CODEC_TYPE_PCM_S16LE | CODEC_TYPE_PCM_S16BE
        | CODEC_TYPE_PCM_S24LE | CODEC_TYPE_PCM_S24BE | CODEC_TYPE_PCM_S32LE
        | CODEC_TYPE_PCM_S32BE | CODEC_TYPE_PCM_F32LE | CODEC_TYPE_PCM_F32BE
        | CODEC_TYPE_PCM_F64LE | CODEC_TYPE_PCM_F64BE => match bits_per_sample {
            Some(bits) => format!("PCM {bits}-bit"),
            None => "PCM".to_owned(),
        },
        _ => "Unknown".to_owned(),
    }
}

fn bitrate(file_size: u64, duration_ms: u64) -> Option<u32> {
    (duration_ms > 0).then(|| {
        (u128::from(file_size) * 8 / u128::from(duration_ms)).clamp(1, u32::MAX as u128) as u32
    })
}

fn editable_info(path: &Path) -> anyhow::Result<WavInfo> {
    let meta = fs::symlink_metadata(path)?;
    anyhow::ensure!(
        meta.is_file() && !meta.permissions().readonly(),
        "In-place editing requires a writable regular file"
    );
    let info = WavInfo::inspect(fs::File::open(path)?)?;
    info.check_edit(meta.len())?;
    Ok(info)
}

fn inspect_source(path: &Path, meta: &mut AudioMeta, stream: usize, cancelled: &dyn Fn() -> bool) {
    meta.edit_refusal = editable_info(path).err().map(|e| e.to_string());
    if let Ok(info) = fs::File::open(path)
        .map_err(anyhow::Error::from)
        .and_then(WavInfo::inspect)
    {
        if !info.extras.is_empty() {
            meta.details
                .push(("RIFF chunks".into(), info.extras.join(", ")));
        }
        if info.fixed_timeline {
            meta.details.push((
                "Timeline".into(),
                "Fixed to preserve cues or extra chunks".into(),
            ));
        }
        for (id, frame) in info.cues {
            meta.markers.push((
                frame as u64 * 1000 / info.sample_rate.max(1) as u64,
                format!("Cue {id}"),
            ));
        }
    }
    let mut bytes = vec![];
    if let Ok(file) = fs::File::open(path) {
        let _ = file.take(8192).read_to_end(&mut bytes);
        if bytes.starts_with(b"ID3") && bytes.len() >= 5 {
            meta.details
                .push(("ID3".into(), format!("v2.{}.{}", bytes[3], bytes[4])));
        }
        if meta.codec.as_deref() == Some("MP3") {
            if bytes.windows(4).any(|b| b == b"Xing" || b == b"VBRI") {
                meta.details.push(("Bitrate mode".into(), "VBR".into()));
            } else if bytes.windows(4).any(|b| b == b"Info") {
                meta.details.push(("Bitrate mode".into(), "CBR".into()));
            }
        }
        if bytes.starts_with(b"OggS")
            && let Some(i) = bytes.windows(8).position(|b| b == b"OpusHead")
            && let Some(h) = bytes.get(i..i + 19)
        {
            meta.details.push((
                "Pre-skip".into(),
                format!("{} samples", u16::from_le_bytes([h[10], h[11]])),
            ));
            let rate = u32::from_le_bytes([h[12], h[13], h[14], h[15]]);
            if rate > 0 {
                meta.details
                    .push(("Original rate".into(), format!("{rate} Hz")));
            }
            meta.details
                .push(("Mapping family".into(), h[18].to_string()));
            meta.details.push((
                "Output gain".into(),
                format!(
                    "{:.2} dB",
                    i16::from_le_bytes([h[16], h[17]]) as f32 / 256.0
                ),
            ));
        }
    }
    let Ok(report) = convert::probe(path, cancelled) else {
        return;
    };
    // Warm the shared cache here, off the main thread: the Edit-mode badge
    // asks for the encoders while rendering.
    probe_encoders();
    let Some(streams) = report["streams"].as_array() else {
        return;
    };
    let audio: Vec<_> = streams
        .iter()
        .filter(|s| s["codec_type"] == "audio")
        .collect();
    let Some(track) = audio.get(stream) else {
        return;
    };
    meta.streams = audio.len();
    meta.artwork |= streams
        .iter()
        .any(|s| s["disposition"]["attached_pic"] == 1);
    let format = &report["format"];
    for (label, value) in [
        ("Container", &format["format_name"]),
        ("Profile", &track["profile"]),
        ("Layout", &track["channel_layout"]),
        ("Sample type", &track["sample_fmt"]),
        ("Frames", &track["nb_frames"]),
    ] {
        if let Some(v) = value.as_str() {
            meta.details.push((label.into(), v.into()));
        }
    }
    if let Some(codec) = track["codec_name"].as_str() {
        meta.codec = Some(codec.to_ascii_uppercase());
        if codec == "aac" && format["format_name"] == "aac" {
            meta.details
                .push(("Transport".into(), "ADTS · estimated duration".into()));
        }
    }
    if let Some(rate) = track["sample_rate"].as_str().and_then(|r| r.parse().ok()) {
        meta.sample_rate = Some(rate);
    }
    if let Some(ch) = track["channels"].as_u64() {
        meta.channels = Some(ch as u32);
    }
    if let Some(bits) = track["bits_per_raw_sample"]
        .as_str()
        .and_then(|r| r.parse().ok())
        .or_else(|| track["bits_per_sample"].as_u64().map(|v| v as u32))
        .filter(|&b| b > 0)
    {
        meta.bits = bits;
    }
    if let Some(duration) = track["duration"]
        .as_str()
        .or_else(|| format["duration"].as_str())
        .and_then(|r| r.parse::<f64>().ok())
    {
        meta.duration_ms = (1000. * duration).round() as u64;
    }
    if let Some(size) = format["size"].as_str().and_then(|r| r.parse().ok()) {
        meta.bitrate_kbps = bitrate(size, meta.duration_ms);
        if meta.codec.as_deref() == Some("FLAC")
            && meta.bits > 0
            && let (Some(ch), Some(rate), Some(kbps)) =
                (meta.channels, meta.sample_rate, meta.bitrate_kbps)
        {
            meta.details.push((
                "PCM / FLAC".into(),
                format!(
                    "{:.2}×",
                    ch as f64 * rate as f64 * meta.bits as f64 / (kbps as f64 * 1000.)
                ),
            ));
        }
    }
    for tags in [&format["tags"], &track["tags"]] {
        if let Some(tags) = tags.as_object() {
            for (key, value) in tags.iter().take(64) {
                if let Some(v) = value.as_str()
                    && !meta
                        .details
                        .iter()
                        .any(|(k, text)| k.eq_ignore_ascii_case(key) && text == v)
                {
                    meta.details.push((
                        key.chars().take(80).collect(),
                        v.chars().take(512).collect(),
                    ));
                }
            }
        }
    }
    if let Some(chapters) = report["chapters"].as_array() {
        for chapter in chapters.iter().take(256) {
            if let Some(at) = chapter["start_time"]
                .as_str()
                .and_then(|s| s.parse::<f64>().ok())
            {
                meta.markers.push((
                    (at * 1000.) as u64,
                    chapter["tags"]["title"]
                        .as_str()
                        .unwrap_or("Chapter")
                        .chars()
                        .take(100)
                        .collect(),
                ));
            }
        }
    }
    meta.report = Some(report);
}

fn probe_audio(path: &Path) -> ProbeOutcome {
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(err) => {
            return ProbeOutcome {
                result: Err(crate::file_watch::short_error(
                    &err.to_string(),
                    "Unable to read audio",
                )),
            };
        }
    };
    if !meta.is_file() {
        return ProbeOutcome {
            result: Err("Not a regular file".to_owned()),
        };
    }
    let file_size = meta.len();

    if file_size == 0 {
        return ProbeOutcome {
            result: Err("File is empty".to_owned()),
        };
    }

    let mut native = AudioMeta::default();
    match open_track(path, Some(&mut native)) {
        Ok((_, params)) => {
            let params = &params;
            let duration_ms = params
                .time_base
                .zip(params.n_frames)
                .map(|(base, frames)| {
                    let time = base.calc_time(frames);
                    time.seconds * 1000 + (time.frac * 1000.0) as u64
                })
                .unwrap_or(0);
            // symphonia 0.5 does not expose container bitrate; derive an
            // approximate average from file size and duration (bits/sec → kbps).
            let bitrate_kbps = bitrate(file_size, duration_ms);
            let mut details = std::mem::take(&mut native.details);
            if let Some(delay) = params.delay {
                details.push(("Encoder delay".into(), format!("{delay} samples")));
            }
            if let Some(padding) = params.padding {
                details.push(("End padding".into(), format!("{padding} samples")));
            }
            ProbeOutcome {
                result: Ok(AudioMeta {
                    duration_ms,
                    codec: Some(codec_label(params.codec, params.bits_per_sample)),
                    sample_rate: params.sample_rate,
                    channels: params.channels.map(|c| c.count() as u32),
                    bitrate_kbps,
                    details,
                    bits: params.bits_per_sample.unwrap_or_default(),
                    ..native
                }),
            }
        }
        Err(reason) => ProbeOutcome {
            result: Err(reason),
        },
    }
}

/// Opens the file with symphonia's probe and returns the demuxing format reader
/// plus the default audio track's codec parameters. Reads headers only — no
/// audio data is decoded.
fn open_track(
    path: &Path,
    metadata: Option<&mut AudioMeta>,
) -> Result<
    (
        Box<dyn symphonia::core::formats::FormatReader>,
        CodecParameters,
    ),
    String,
> {
    let file = fs::File::open(path)
        .map_err(|err| crate::file_watch::short_error(&err.to_string(), "Unable to read audio"))?;
    let mss = MediaSourceStream::new(
        Box::new(file) as Box<dyn symphonia::core::io::MediaSource>,
        Default::default(),
    );
    let mut probed = get_probe()
        .format(
            &Hint::new(),
            mss,
            &FormatOptions {
                enable_gapless: true,
                ..Default::default()
            },
            &MetadataOptions {
                limit_metadata_bytes: symphonia::core::meta::Limit::Maximum(1024 * 1024),
                limit_visual_bytes: symphonia::core::meta::Limit::Maximum(8 * 1024 * 1024),
            },
        )
        .map_err(|err| format_symphonia_error(&err))?;
    if let Some(meta) = metadata {
        meta.streams = probed.format.tracks().len();
        if let Some(track) = probed.format.default_track()
            && track.codec_params.codec == CODEC_TYPE_FLAC
            && let Some(rate) = track.codec_params.sample_rate.filter(|r| *r > 0)
        {
            for cue in probed.format.cues().iter().take(256) {
                if track
                    .codec_params
                    .n_frames
                    .is_some_and(|n| cue.start_ts >= n)
                {
                    continue;
                }
                meta.markers.push((
                    cue.start_ts.saturating_mul(1000) / u64::from(rate),
                    format!("Track {}", cue.index),
                ));
            }
        }
        let mut append = |revision: &symphonia::core::meta::MetadataRevision| {
            meta.artwork |= !revision.visuals().is_empty();
            for tag in revision.tags().iter().take(64) {
                use symphonia::core::meta::Value;
                if let Value::String(value) = &tag.value {
                    let label = tag
                        .std_key
                        .as_ref()
                        .map(|k| format!("{k:?}"))
                        .unwrap_or_else(|| tag.key.chars().take(80).collect());
                    meta.details
                        .push((label, value.chars().take(512).collect()));
                }
            }
        };
        if let Some(container) = probed.metadata.get()
            && let Some(revision) = container.current()
        {
            append(revision);
        }
        if let Some(revision) = probed.format.metadata().current() {
            append(revision);
        }
    }
    let track = probed
        .format
        .default_track()
        .ok_or_else(|| "No audio streams found in file".to_owned())?;
    let params = track.codec_params.clone();
    Ok((probed.format, params))
}

// ---- Waveform peaks (streaming, cancellable) -------------------------------

#[derive(Default)]
struct Waveform {
    peaks: Vec<f32>,
    channels: Vec<Vec<f32>>,
    spectrum: Vec<[f32; SPECTRUM_BANDS]>,
    peak: f32,
    rms: f64,
    clipped: u64,
    coverage: f64,
}
// A short Hann-windowed spectrum sampled at each timeline bucket, low to high.
use omni_core::audio_edit::spectrum_bins as spectrum;

/// Seconds decoded for the fast leading-waveform preview before the full
/// background peak decode finishes.
const WAVEFORM_PREVIEW_SECS: u64 = 2;

fn decode_peaks_preview(
    path: &Path,
    expected_gen: u64,
    active_gen: &AtomicU64,
) -> Option<Waveform> {
    decode_peaks_inner(
        path,
        expected_gen,
        active_gen,
        true,
        Some(WAVEFORM_PREVIEW_SECS),
    )
}

fn decode_peaks(path: &Path, expected_gen: u64, active_gen: &AtomicU64) -> Option<Waveform> {
    decode_peaks_inner(path, expected_gen, active_gen, true, None)
}

/// The test seam: `false` forces every packet through the symphonia decoder,
/// so the little-endian i16 shortcut can be checked against it exactly.
#[cfg(test)]
fn decode_peaks_via_decoder(
    path: &Path,
    expected_gen: u64,
    active_gen: &AtomicU64,
) -> Option<Waveform> {
    decode_peaks_inner(path, expected_gen, active_gen, false, None)
}

fn decode_peaks_inner(
    path: &Path,
    expected_gen: u64,
    active_gen: &AtomicU64,
    fast_pcm: bool,
    max_secs: Option<u64>,
) -> Option<Waveform> {
    let (mut track, params) = open_track(path, None).ok()?;
    let id = track.default_track()?.id;
    let total = params.n_frames.filter(|&n| n > 0)?;
    let cap = max_secs.unwrap_or(WAVEFORM_MAX_DECODE_SECS) * u64::from(params.sample_rate?);
    let limit = cap.min(total);
    // Little-endian 16-bit PCM carries raw samples in every packet; converting
    // them here skips the codec's per-sample loop entirely.
    let pcm_channels = (fast_pcm && params.codec == symphonia::core::codecs::CODEC_TYPE_PCM_S16LE)
        .then_some(params.channels)
        .flatten()
        .map(symphonia::core::audio::Channels::count)
        .filter(|&channels| channels > 0);
    let mut decoder = None;
    if pcm_channels.is_none() {
        decoder = Some(get_codecs().make(&params, &Default::default()).ok()?);
    }
    let count = usize::try_from(total.min(WAVEFORM_BUCKETS as u64)).ok()?;
    let mut wave = Waveform {
        peaks: vec![0.; count],
        spectrum: vec![[0.; 24]; count],
        ..Default::default()
    };
    let mut fold = PeaksFold::default();
    let mut sample_buf: Option<SampleBuffer<f32>> = None;
    let mut interleaved: Vec<f32> = Vec::new();
    while fold.frames < limit {
        if active_gen.load(Ordering::Relaxed) != expected_gen {
            return None;
        }
        let Ok(packet) = track.next_packet() else {
            break;
        };
        if packet.track_id() != id {
            continue;
        }
        let mut channels = 0usize;
        let samples: &[f32] = if let Some(pcm_channels) = pcm_channels {
            channels = pcm_channels;
            interleaved.clear();
            interleaved.reserve(packet.buf().len() / 2);
            for pair in packet.buf().chunks_exact(2) {
                interleaved.push(i16::from_le_bytes([pair[0], pair[1]]) as f32 / 32_768.0);
            }
            interleaved.truncate(interleaved.len() - interleaved.len() % channels);
            &interleaved[..]
        } else {
            let Some(decoder) = decoder.as_mut() else {
                break;
            };
            let Ok(decoded) = decoder.decode(&packet) else {
                break;
            };
            let spec = *decoded.spec();
            channels = spec.channels.count();
            if channels == 0 {
                break;
            }
            let len = decoded.frames().max(1);
            let buf = sample_buf.get_or_insert_with(|| SampleBuffer::new(len as u64, spec));
            if buf.capacity() < len * channels {
                *buf = SampleBuffer::new(len as u64, spec);
            }
            buf.copy_interleaved_ref(decoded);
            buf.samples()
        };
        if !fold.fold(
            &mut wave,
            samples,
            channels,
            count,
            total,
            limit,
            expected_gen,
            active_gen,
        ) {
            return None;
        }
    }
    if fold.frames == 0 {
        return None;
    }
    // Mono files only folded the per-bucket maxima: the single lane mirrors
    // them exactly.
    if !fold.lanes_written && wave.channels.len() == 1 {
        wave.channels[0] = wave.peaks.clone();
    }
    wave.spectrum[fold.previous] = spectrum(&fold.window);
    wave.coverage = fold.frames as f64 / total as f64;
    wave.rms = (fold.energy / fold.samples.max(1) as f64).sqrt();
    let peak = wave.peaks.iter().copied().fold(0f32, f32::max);
    wave.peak = peak;
    for lane in std::iter::once(&mut wave.peaks).chain(wave.channels.iter_mut()) {
        lane.truncate(fold.previous + 1);
        for peak in lane {
            *peak /= wave.peak.max(1e-6);
        }
    }
    wave.spectrum.truncate(fold.previous + 1);
    Some(wave)
}

/// Downsamples fixed buckets into visible bars, taking the max of each range so
/// narrow timeline widths still show the loudest peak per bar (#428: the
/// transport seek bar no longer paints bars — this helper serves the shared
/// timeline only).
fn visible_bar_peaks(peaks: &[f32], bar_count: usize) -> Vec<f32> {
    if peaks.is_empty() || bar_count == 0 {
        return Vec::new();
    }
    (0..bar_count)
        .map(|bar| {
            let start = bar * peaks.len() / bar_count;
            let end = (((bar + 1) * peaks.len() / bar_count).max(start + 1)).min(peaks.len());
            peaks[start..end].iter().fold(0.0_f32, |m, &p| m.max(p))
        })
        .collect()
}

/// Folding state for one `decode_peaks` pass over interleaved samples.
#[derive(Default)]
struct PeaksFold {
    frames: u64,
    samples: u64,
    energy: f64,
    clipped: u64,
    /// The bucket the last frame landed in.
    previous: usize,
    /// First-channel samples of the current bucket, for the spectrum.
    window: Vec<f32>,
    /// Current bucket, and `frames*count - bucket*total` so the bucket index
    /// advances with an add-and-carry instead of a per-frame wide division.
    bucket: usize,
    numer: u64,
    /// Whether any per-channel lane took a sample; mono files skip the lanes.
    lanes_written: bool,
}

impl PeaksFold {
    /// Fold interleaved `samples` into `wave`. `false` = cancelled.
    fn fold(
        &mut self,
        wave: &mut Waveform,
        samples: &[f32],
        channels: usize,
        count: usize,
        total: u64,
        limit: u64,
        expected_gen: u64,
        active_gen: &AtomicU64,
    ) -> bool {
        for frame in samples.chunks_exact(channels) {
            if self.frames >= limit {
                return true;
            }
            if active_gen.load(Ordering::Relaxed) != expected_gen {
                return false;
            }
            if wave.channels.is_empty() {
                wave.channels = vec![vec![0.; count]; channels.min(8)];
            }
            let b = self.bucket;
            if b != self.previous {
                wave.spectrum[self.previous] = spectrum(&self.window);
                self.previous = b;
                self.window.clear();
            }
            if self.window.len() < 64 {
                self.window.push(frame[0]);
            }
            let mono = channels == 1;
            let peaks = &mut wave.peaks[b];
            if mono {
                for &sample in frame {
                    let v = sample.abs();
                    if !v.is_finite() {
                        continue;
                    }
                    if v > *peaks {
                        *peaks = v;
                    }
                    self.clipped += u64::from(v >= CLIP_THRESHOLD);
                    self.energy += f64::from(v) * f64::from(v);
                    self.samples += 1;
                }
            } else {
                let lanes = wave.channels.as_mut_slice();
                for (i, &sample) in frame.iter().enumerate() {
                    let v = sample.abs();
                    if !v.is_finite() {
                        continue;
                    }
                    if let Some(lane) = lanes.get_mut(i) {
                        self.lanes_written = true;
                        let cell = &mut lane[b];
                        if v > *cell {
                            *cell = v;
                        }
                    }
                    if v > *peaks {
                        *peaks = v;
                    }
                    self.clipped += u64::from(v >= CLIP_THRESHOLD);
                    self.energy += f64::from(v) * f64::from(v);
                    self.samples += 1;
                }
            }
            self.frames += 1;
            // Advance to the next frame's bucket; `numer` holds
            // `frames*count - bucket*total`, so this is an add-and-carry.
            self.numer += count as u64;
            while self.numer >= total {
                self.numer -= total;
                self.bucket += 1;
            }
        }
        true
    }
}

// ---- Pure display helpers --------------------------------------------------

fn chapter_range(
    boundaries: impl Iterator<Item = u64>,
    position: u64,
    duration: u64,
) -> Option<(u64, u64)> {
    let mut start = None;
    let mut end = duration;
    for at in boundaries {
        if at <= position {
            start = Some(at.max(start.unwrap_or(0)));
        } else {
            end = end.min(at);
        }
    }
    start.filter(|a| *a < end).map(|a| (a, end))
}

fn dbfs(value: f64) -> String {
    if value > 0. {
        format!("{:.1} dBFS", 20. * value.log10())
    } else {
        "−∞ dBFS".into()
    }
}
fn coverage_label(fraction: f64) -> String {
    if fraction < 1. {
        format!(
            "{:.1}% analyzed · tail unavailable",
            (fraction * 100.).min(99.9)
        )
    } else {
        "Complete".into()
    }
}

fn speed_label(speed: f32) -> String {
    format!("{}×", clamp_audio_speed(speed))
}

fn volume_label(volume: f32) -> String {
    format!("{}%", (volume.clamp(0.0, 1.0) * 100.0).round() as i64)
}

/// Volume levels the transport's single volume button cycles through,
/// loudest first; it wraps from mute back to full.
const VOLUME_STEPS: [f32; 5] = [1.0, 0.7, 0.4, 0.1, 0.0];

fn next_volume(current: f32) -> f32 {
    let current = current.clamp(0.0, 1.0);
    let index = VOLUME_STEPS
        .iter()
        .position(|&v| v <= current + f32::EPSILON)
        .unwrap_or(0);
    VOLUME_STEPS[(index + 1) % VOLUME_STEPS.len()]
}

fn sample_rate_label(rate: Option<u32>) -> Option<String> {
    rate.filter(|r| *r > 0)
        .map(|r| format!("{:.1} kHz", r as f64 / 1000.0))
}

fn channels_label(channels: Option<u32>) -> Option<String> {
    match channels {
        Some(1) => Some("Mono".to_owned()),
        Some(2) => Some("Stereo".to_owned()),
        Some(n) if n > 0 => Some(format!("{n} channels")),
        _ => None,
    }
}

fn bitrate_label(kbps: Option<u32>) -> Option<String> {
    kbps.filter(|k| *k > 0).map(|k| format!("≈{k} kbps"))
}

/// Position after a ±`delta_ms` seek, clamped to `[0, duration]` (the upper
/// bound only applies when the duration is known).
fn step_position(current_ms: u64, delta_ms: i64, duration_ms: u64) -> u64 {
    if delta_ms >= 0 {
        let next = current_ms.saturating_add(delta_ms as u64);
        if duration_ms > 0 {
            next.min(duration_ms)
        } else {
            next
        }
    } else {
        current_ms.saturating_sub(delta_ms.unsigned_abs())
    }
}

/// rodio's `Player::get_pos()` reports progress in wall-clock space (its
/// `Speed` wrapper raises the nominal sample rate by the factor, and its
/// `try_seek` multiplies the target by the factor), so the file position is
/// progress × speed and a file-space target must be divided by speed before
/// seeking. All UI/persisted positions live in file space.
fn progress_to_file_ms(progress: Duration, speed: f32) -> u64 {
    let speed = clamp_audio_speed(speed);
    (progress.as_secs_f64() * speed as f64 * 1000.0) as u64
}

fn file_to_progress_ms(file_ms: u64, speed: f32) -> Duration {
    let speed = clamp_audio_speed(speed);
    Duration::from_secs_f64(file_ms as f64 / 1000.0 / speed as f64)
}

// ---- View ------------------------------------------------------------------

struct OpenOutcome {
    stamp: Stamp,
    meta: AudioMeta,
    play_path: PathBuf,
    stage: Option<Arc<Stage>>,
    player: Result<Arc<Player>, String>,
}

fn playback(
    path: &Path,
    stream: usize,
    solo: Option<usize>,
    speed: f32,
    volume: f32,
    resume_ms: u64,
    cancelled: &dyn Fn() -> bool,
) -> OpenOutcome {
    let stamp = Stamp::read(path);
    let probe = probe_audio(path);
    let mut meta = probe.result.clone().unwrap_or_default();
    if stamp.exists && stamp.len > 0 && path.is_file() {
        inspect_source(path, &mut meta, stream, cancelled);
    }
    let mut play_path = path.to_owned();
    let mut stage = None;
    let player = (|| {
        if cancelled() {
            return Err("Cancelled".to_owned());
        }
        if meta.report.is_none()
            && let Err(reason) = probe.result
        {
            return Err(reason);
        }
        let fallback = stream != 0
            || solo.is_some()
            || matches!(meta.codec.as_deref(), Some("OPUS" | "ALAC" | "Opus"))
            || (meta.report.is_some()
                && (meta.duration_ms == 0 || detect_audio_format(path) == Some("AAC")));
        let native = if fallback {
            None
        } else {
            open_decoder(path.to_owned()).ok()
        };
        let decoder = if let Some(decoder) = native {
            decoder
        } else {
            let temp = Arc::new(Stage::new(&std::env::temp_dir()).map_err(|e| e.to_string())?);
            let job = Conversion {
                target: Target::Wav(16),
                stream,
                solo,
                range_ms: None,
            };
            play_path = job
                .execute(path, &temp, cancelled)
                .map_err(|e| format!("Decoder unavailable · {e}"))?;
            stage = Some(temp);
            if let Ok(decoded) = probe_audio(&play_path).result {
                meta.duration_ms = decoded.duration_ms;
                meta.bitrate_kbps = bitrate(stamp.len, meta.duration_ms);
            }
            open_decoder(play_path.clone())?
        };
        let mixer = ensure_output()?;
        let (player, source) = Player::new();
        player.pause();
        player.append(decoder);
        mixer.add(source);
        player.set_speed(speed);
        player.set_volume(volume);
        let _ = player.try_seek(file_to_progress_ms(
            clamp_audio_position(resume_ms, meta.duration_ms),
            speed,
        ));
        Ok(Arc::new(player))
    })();
    OpenOutcome {
        stamp,
        meta,
        play_path,
        stage,
        player,
    }
}

/// The built-in playback codecs can always produce an editable copy without
/// requiring an external encoder. Refuse partial output on limit or cancellation.
fn native_wav_copy(
    path: &Path,
    range_ms: Option<(u64, u64)>,
    cancelled: &dyn Fn() -> bool,
) -> anyhow::Result<Vec<u8>> {
    use rodio::Source;
    let mut source = open_decoder(path.to_owned()).map_err(anyhow::Error::msg)?;
    let rate = source.sample_rate().get();
    let channels = source.channels().get();
    let mut samples = Vec::new();
    let (start, end) = range_ms.unwrap_or((0, u64::MAX));
    if start > 0 {
        source
            .try_seek(Duration::from_millis(start))
            .map_err(|e| anyhow::anyhow!("Cannot seek · {e}"))?;
    }
    let count = ((end.saturating_sub(start) as u128 * rate as u128) / 1000 * channels as u128)
        .min(usize::MAX as u128) as usize;
    for sample in source.take(count) {
        if samples.len() % 8192 == 0 {
            anyhow::ensure!(!cancelled(), "Export cancelled");
        }
        anyhow::ensure!(
            samples.len() < ((MAX_EDIT_BYTES - 44) / 2) as usize,
            "WAV exceeds the 128 MiB edit limit"
        );
        samples.push(sample);
    }
    anyhow::ensure!(!samples.is_empty(), "No decoded samples");
    AudioBuffer::new(rate, channels, samples).encode_wav_pcm16()
}

/// Opens a fresh decoder on the background executor (used by playback restart
/// after the track ended and by seek-after-end re-arming).
fn open_decoder(path: PathBuf) -> Result<Decoder<std::io::BufReader<std::fs::File>>, String> {
    let file = fs::File::open(&path)
        .map_err(|err| crate::file_watch::short_error(&err.to_string(), "Unable to read audio"))?;
    Decoder::try_from(file).map_err(format_decoder_error)
}

pub struct AudioView {
    path: PathBuf,
    format: String,
    shell: crate::viewer_shell::ViewerShell,
    meta: AudioMeta,

    player: Option<Arc<Player>>,
    position_ms: u64,
    speed: f32,
    volume: f32,
    playing: bool,

    peaks: Option<Arc<Waveform>>,
    play_path: PathBuf,
    stage: Option<Arc<Stage>>,
    workspace: gpui::WeakEntity<crate::Workspace>,
    stream: usize,
    solo: Option<usize>,
    /// Shared Play/Edit selection over the file timeline (#367).
    selection: AudioSelection,
    markers: Vec<u64>,
    spectrum: bool,
    refresh_after_save: bool,

    edit_baseline: Option<(Stamp, u64)>,
    edit_peaks: Vec<f32>,
    edit_bounds: Rc<Cell<Bounds<Pixels>>>,
    timeline_drag: Option<TimelineDrag>,

    peaks_generation: u64,
    active_peaks_gen: Arc<AtomicU64>,

    hud_visible: bool,
    hud_fade_epoch: u64,
    hud_hide_task: Option<Task<()>>,

    seek_bar_bounds: Rc<Cell<Bounds<Pixels>>>,

    editing: bool,
    edit_buffer: Option<omni_core::audio_edit::AudioBuffer>,
    edit_status: Option<String>,
    /// Analysis of the last synced `edit_buffer` revision (#369).
    edit_analysis: Option<Arc<BufferAnalysis>>,
    /// `edit_buffer.revision()` the analysis and playback source reflect.
    synced_revision: u64,
    /// True once the active `Player` runs on `SamplesBuffer` from `edit_buffer`.
    buffer_playback: bool,
}

/// In-progress timeline gesture: a grabbed handle, or a press that becomes a
/// sweep after `CLICK_SLOP_PX` and otherwise ends as a click-to-seek.
#[derive(Clone, Copy)]
enum TimelineDrag {
    Handle(Handle),
    Press { x_px: f64, at_ms: u64 },
    Sweep,
}

impl AudioView {
    pub fn new(
        path: PathBuf,
        position_ms: u64,
        speed: f32,
        on_command: Arc<dyn Fn(Command, &mut Window, &mut App)>,
        workspace: gpui::WeakEntity<crate::Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let format = detect_audio_format(&path).unwrap_or("Audio").to_owned();
        let shell = crate::viewer_shell::ViewerShell::new(&path, on_command, cx);
        let mut this = Self {
            path,
            format,
            shell,
            meta: AudioMeta::default(),
            player: None,
            position_ms,
            speed: clamp_audio_speed(speed),
            volume: 1.0,
            playing: false,
            peaks: None,
            play_path: PathBuf::new(),
            stage: None,
            workspace,
            stream: 0,
            solo: None,
            selection: AudioSelection::new(),
            markers: vec![],
            spectrum: false,
            refresh_after_save: false,
            edit_baseline: None,
            edit_peaks: vec![],
            edit_bounds: Rc::new(Cell::new(Bounds::default())),
            timeline_drag: None,
            peaks_generation: 1,
            active_peaks_gen: Arc::new(AtomicU64::new(1)),
            hud_visible: false,
            hud_fade_epoch: 0,
            hud_hide_task: None,
            seek_bar_bounds: Rc::new(Cell::new(Bounds::default())),
            editing: false,
            edit_buffer: None,
            edit_status: None,
            edit_analysis: None,
            synced_revision: 0,
            buffer_playback: false,
        };
        cx.on_release(|this, _| {
            this.bump_peaks_generation();
            // Dropping the Player stops its source on the audio thread.
            this.player = None;
            this.playing = false;
        })
        .detach();
        this.reload(window, cx);
        crate::file_watch::poll_loop(
            window,
            cx,
            |this| &this.shell.watch,
            |this| &mut this.shell.watch,
            |this, w, cx| {
                if this.shell.skip_reload(this.is_dirty()) {
                    this.edit_status = Some(
                        "File changed on disk · export a WAV copy to keep both versions".into(),
                    );
                    cx.notify();
                    return;
                }
                this.reload(w, cx);
            },
        );
        this.start_position_ticker(window, cx);
        this
    }

    pub fn set_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.path != path {
            self.format = detect_audio_format(&path).unwrap_or("Audio").into();
            self.path = path;
            self.shell.watch.set_path(self.path.clone());
            self.reload(window, cx);
        }
    }

    pub fn resource(&self) -> Resource {
        Resource::Media {
            path: self.path.clone(),
            state: MediaState::Audio {
                position_ms: self.position_ms,
                speed: self.speed,
            },
        }
    }

    /// Cheap liveness flag polled by the tab strip for the playing indicator.
    pub fn is_playing(&self) -> bool {
        self.playing
    }

    /// The timeline the shared selection and playhead map onto: the decoded
    /// edit buffer's (possibly trimmed) timeline whenever it is loaded (#369),
    /// otherwise the probed file duration.
    fn timeline_ms(&self) -> u64 {
        if let Some(buf) = self.edit_buffer.as_ref() {
            return buf.duration_ms();
        }
        self.duration_ms()
    }

    pub(super) fn footer_edit_range(&self) -> Option<String> {
        let duration = self.selection.duration_ms().filter(|&d| d > 0)?;
        let total = self.timeline_ms();
        Some(format!(
            "{} – {} · {} selected",
            format_audio_time(self.selection.start_ms()),
            format_audio_time(self.selection.end_ms()),
            format_audio_time(duration.min(total))
        ))
    }

    pub(super) fn footer_time(&self) -> String {
        format_audio_time(self.position_ms)
    }

    pub(super) fn footer_error(&self) -> Option<&str> {
        self.shell.load.error.as_deref()
    }

    pub fn summary(&self) -> omni_core::tab_footer::TabSummary {
        let duration = (self.shell.load.probed
            && self.shell.load.error.is_none()
            && self.meta.duration_ms > 0)
            .then(|| format_audio_time(self.meta.duration_ms));
        let sample_rate = (self.shell.load.probed && self.shell.load.error.is_none())
            .then(|| sample_rate_label(self.meta.sample_rate))
            .flatten();
        omni_core::tab_footer::TabSummary::Audio {
            format: self.format.clone(),
            duration,
            speed_label: speed_label(self.speed),
            sample_rate,
        }
    }

    pub fn metadata(&self) -> Vec<(String, String)> {
        let mut rows = vec![
            ("Name".into(), name(&self.path)),
            ("Format".into(), self.format.clone()),
        ];
        if self.shell.load.probed {
            if let Some(reason) = &self.shell.load.error {
                rows.push(("Playback".into(), reason.clone()));
            }
            rows.push((
                "Edit".into(),
                self.meta
                    .edit_refusal
                    .clone()
                    .unwrap_or_else(|| "PCM/float WAV".into()),
            ));
            if self.meta.streams > 0 {
                rows.push((
                    "Audio stream".into(),
                    format!("{} of {}", self.stream + 1, self.meta.streams),
                ));
            }
            if self.meta.bits > 0 {
                rows.push(("Depth".into(), format!("{} bit", self.meta.bits)));
            }
            if self.meta.artwork {
                rows.push(("Cover".into(), "Embedded · export as PNG".into()));
            }
            if let Some(analysis) = &self.edit_analysis {
                // Meters follow the edited buffer (#369), not the file probe.
                rows.push(("Waveform".into(), "Complete · edited buffer".into()));
                rows.push(("Peak".into(), dbfs(analysis.peak as f64)));
                rows.push(("RMS".into(), dbfs(analysis.rms)));
                rows.push(("Full-scale samples".into(), analysis.clipped.to_string()));
            } else if let Some(wave) = &self.peaks {
                rows.push(("Waveform".into(), coverage_label(wave.coverage)));
                rows.push(("Peak".into(), dbfs(wave.peak as f64)));
                rows.push(("RMS".into(), dbfs(wave.rms)));
                rows.push(("Full-scale samples".into(), wave.clipped.to_string()));
            }
            rows.extend(self.meta.details.iter().cloned());
            for (time, title) in &self.meta.markers {
                rows.push((title.clone(), format_audio_time(*time)));
            }
            for (i, time) in self.markers.iter().enumerate() {
                rows.push((format!("Marker {}", i + 1), format_audio_time(*time)));
            }
            if self.meta.duration_ms > 0 {
                rows.push(("Duration".into(), format_audio_time(self.meta.duration_ms)));
            }
            if let Some(codec) = &self.meta.codec {
                rows.push(("Codec".into(), codec.clone()));
            }
            if let Some(rate) = sample_rate_label(self.meta.sample_rate) {
                rows.push(("Sample rate".into(), rate));
            }
            if let Some(channels) = channels_label(self.meta.channels) {
                rows.push(("Channels".into(), channels));
            }
            if let Some(bitrate) = bitrate_label(self.meta.bitrate_kbps) {
                rows.push(("Bitrate".into(), bitrate));
            }
        }
        if self.shell.load.file_size > 0 || self.shell.load.error.is_none() {
            rows.push((
                "Size".into(),
                omni_core::tab_footer::format_bytes_verbose(self.shell.load.file_size),
            ));
        }
        rows
    }

    /// Duration the transport and seek clamps use: the edited buffer's
    /// timeline while it drives playback (#369), otherwise the probed file.
    fn duration_ms(&self) -> u64 {
        if self.buffer_playback
            && let Some(buf) = self.edit_buffer.as_ref()
        {
            return buf.duration_ms();
        }
        self.meta.duration_ms
    }

    fn bump_peaks_generation(&mut self) -> u64 {
        self.peaks_generation += 1;
        self.active_peaks_gen
            .store(self.peaks_generation, Ordering::Relaxed);
        self.peaks_generation
    }

    fn export(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        if self.shell.load.exporting.is_some() {
            self.edit_status = Some("An export is already running".into());
            cx.notify();
            return;
        }
        let raw = matches!(target, Target::ExtractAac | Target::RemuxM4a);
        if raw
            && (self.meta.codec.as_deref() != Some("AAC")
                || self.format
                    != if target == Target::ExtractAac {
                        "M4A"
                    } else {
                        "AAC"
                    })
        {
            self.edit_status =
                Some("Requires an AAC stream in the matching source container".into());
            cx.notify();
            return;
        }
        if target == Target::Artwork && !self.meta.artwork {
            self.edit_status = Some("No embedded cover found".into());
            cx.notify();
            return;
        }
        let source = self.path.clone();
        let expected = self.shell.watch.observed();
        let disk_only = raw || matches!(target, Target::Artwork | Target::Json);
        let mut clip = None;
        if !disk_only && (self.editing || self.is_dirty()) {
            let (a, b) = self.edit_frame_range();
            clip = self.edit_buffer.as_ref().and_then(|buf| {
                if self.editing {
                    buf.clip(a, b)
                } else {
                    buf.clip(0, buf.frame_count())
                }
            });
            if clip.is_none() {
                self.edit_status = Some("Select audio to export".into());
                cx.notify();
                return;
            }
        }
        let report = if target == Target::Json {
            self.meta
                .report
                .clone()
                .or_else(|| Some(serde_json::json!(self.metadata())))
        } else {
            None
        };
        let range_ms = if disk_only || clip.is_some() {
            None
        } else {
            self.selection.range_ms().filter(|(a, b)| b > a)
        };
        let clip = clip.map(Arc::new);
        let stream = if clip.is_some() { 0 } else { self.stream };
        let class = if target == Target::Json {
            omni_core::jobs::ConcurrencyClass::CpuBounded
        } else {
            omni_core::jobs::ConcurrencyClass::HeavyExclusive
        };
        let managed = omni_core::jobs::Job::new(
            omni_core::jobs::JobKind::AudioExport,
            class,
            "Export audio copy",
            vec![source.clone()],
            move |ctx, src| {
                ctx.check()?;
                let cancelled = || ctx.is_cancelled();
                let job = Conversion {
                    target,
                    stream,
                    solo: None,
                    range_ms,
                };
                let stage = Stage::new(src.parent().ok_or_else(|| "Missing folder".to_owned())?)
                    .map_err(|e| e.to_string())?;
                let check = || crate::file_watch::check_save_conflict(src, expected);
                if clip.is_none() {
                    check()?;
                }
                let staged = if let Some(report) = &report {
                    let bytes = serde_json::to_vec_pretty(report).map_err(|e| e.to_string())?;
                    stage
                        .write("tags.json", &bytes)
                        .map_err(|e| e.to_string())?
                } else if let Some(clip) = &clip {
                    let encoded = clip.encode_wav_pcm16().map_err(|e| e.to_string())?;
                    let wav = stage
                        .write("selection.wav", &encoded)
                        .map_err(|e| e.to_string())?;
                    if matches!(target, Target::EditWav | Target::Wav(_)) {
                        wav
                    } else {
                        job.execute(&wav, &stage, &cancelled)
                            .map_err(|e| e.to_string())?
                    }
                } else if matches!(target, Target::EditWav | Target::Wav(16))
                    && job.stream == 0
                    && !convert::available()
                {
                    let bytes =
                        native_wav_copy(src, range_ms, &cancelled).map_err(|e| e.to_string())?;
                    stage
                        .write("decoded.wav", &bytes)
                        .map_err(|e| e.to_string())?
                } else {
                    job.execute(src, &stage, &cancelled)
                        .map_err(|e| e.to_string())?
                };
                if clip.is_none() {
                    check()?;
                }
                if cancelled() {
                    return Err("Export cancelled".into());
                }
                let out = convert::publish(&staged, src, target).map_err(|e| e.to_string())?;
                let bytes = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
                ctx.record(omni_core::jobs::JobItemOutcome::Written {
                    source: src.to_path_buf(),
                    output: out.clone(),
                    bytes,
                });
                ctx.completion_message(format!("Created {}", name(&out)));
                Ok(())
            },
        );
        let (job_id, rx) = crate::jobs::JobManager::global(cx)
            .update(cx, |jobs, cx| jobs.submit_observed(managed, cx));
        self.shell.load.exporting = Some(job_id);
        self.edit_status = Some("Exporting a sibling copy…".into());
        cx.notify();
        let workspace = self.workspace.clone();
        let source_for_open = self.path.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let Ok(outcome) = rx.await else {
                return;
            };
            let result: Result<PathBuf, String> = match outcome.state {
                omni_core::jobs::JobState::Succeeded => outcome
                    .outputs
                    .into_iter()
                    .next()
                    .ok_or_else(|| "Export produced no output".into()),
                omni_core::jobs::JobState::Cancelled => Err("Export cancelled".into()),
                _ => Err(outcome
                    .first_error
                    .unwrap_or_else(|| "Export failed".into())),
            };
            let opened = weak.update(cx, |this, cx| {
                this.shell.load.exporting = None;
                this.edit_status = Some(match &result {
                    Ok(path) => format!("Created {}", name(path)),
                    Err(e) => format!("Export failed · {e}"),
                });
                cx.notify();
                result
                    .ok()
                    .filter(|_| target == Target::EditWav && this.path == source_for_open)
            });
            if let Ok(Some(path)) = opened {
                let _ = workspace.update_in(cx, |ws, w, cx| {
                    ws.open_path(path.clone(), false, w, cx);
                    if let Some(crate::tab_view::TabView::Audio(view)) = ws.active_view()
                        && view.read(cx).path == path
                        && !view.read(cx).editing
                    {
                        view.update(cx, |v, cx| v.toggle_edit(w, cx));
                    }
                });
            }
        })
        .detach();
    }

    /// The active selection as `ConvertSheet` trim values, with the timeline
    /// it was made on. Unsaved edits are not in the file being converted, so
    /// their timeline is never applied to it.
    pub(crate) fn convert_prefill(&self) -> Option<(u64, u64, u64)> {
        let (start, end) = self.selection.range_ms().filter(|(a, b)| b > a)?;
        (!self.is_dirty()).then(|| (start, end, self.timeline_ms().max(end)))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    #[cfg(test)]
    pub(crate) fn place_marker(&mut self, at_ms: u64) {
        self.markers.push(at_ms);
    }

    /// Tracks between the file's cues or chapters and the user's markers.
    pub(crate) fn split_plan(&self) -> Result<(PathBuf, AudioSplitPlan), String> {
        if self.is_dirty() {
            return Err("Save or undo your edits before splitting".into());
        }
        let from_file = self.meta.markers.iter().map(|(at_ms, title)| SplitMarker {
            at_ms: *at_ms,
            // Placeholder labels would only repeat the track number.
            title: (!["Cue ", "Track "].iter().any(|p| title.starts_with(p)) && title != "Chapter")
                .then(|| title.clone()),
        });
        let placed = self
            .markers
            .iter()
            .map(|&at_ms| SplitMarker { at_ms, title: None });
        let markers: Vec<_> = from_file.chain(placed).collect();
        let duration = match self.meta.duration_ms {
            0 => self.timeline_ms(),
            known => known,
        };
        Ok((self.path.clone(), AudioSplitPlan::new(&markers, duration)?))
    }

    /// Stand in for what a probe of another file would have found.
    #[cfg(test)]
    pub(crate) fn probed_as_for_test(
        &mut self,
        format: &str,
        codec: &str,
        artwork: bool,
        cx: &mut Context<Self>,
    ) {
        self.format = format.into();
        self.meta.codec = Some(codec.into());
        self.meta.artwork = artwork;
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn is_probed_for_test(&self) -> bool {
        self.shell.load.probed
    }

    /// What the view can run right now: [`Self::offers`] for its own verbs.
    fn offers_command(&self, command: &Command) -> bool {
        match command {
            Command::Viewer(crate::viewer_commands::ViewerCommand::Audio(command)) => {
                self.offers(*command)
            }
            _ => true,
        }
    }

    /// The context menu: the rows the gate offers for this audio file.
    pub(crate) fn menu_entries(&self) -> Vec<crate::viewer_shell::ViewerMenuEntry> {
        crate::offer::menu(
            &self.path,
            omni_core::ViewerKind::Audio,
            Default::default(),
            &self.shell.facts,
            |c| {
                matches!(
                    c,
                    Command::Viewer(crate::viewer_commands::ViewerCommand::Audio(_))
                        | Command::MergeAudio
                        | Command::EditAudioMetadata
                )
            },
            |c| self.offers_command(c),
        )
        .build()
    }

    /// The audio player's own command surface, matched exhaustively over
    /// its sub-enum — no wildcard fallthrough over foreign viewer verbs.
    /// Whether the probed source can serve `command`: stream copies need AAC
    /// in the matching container and cover export needs a cover.
    fn fixed_timeline_blocks(&self, command: AudioCommand) -> bool {
        self.edit_buffer
            .as_ref()
            .is_some_and(AudioBuffer::fixed_timeline)
            && matches!(
                command,
                AudioCommand::Cut
                    | AudioCommand::Paste
                    | AudioCommand::Trim
                    | AudioCommand::FadeIn
                    | AudioCommand::FadeOut
            )
    }

    pub(crate) fn offers(&self, command: crate::viewer_commands::AudioCommand) -> bool {
        use crate::viewer_commands::AudioCommand;
        if self.fixed_timeline_blocks(command) {
            return false;
        }
        let aac_in = |format| self.meta.codec.as_deref() == Some("AAC") && self.format == format;
        match command {
            AudioCommand::ExtractAac => aac_in("M4A"),
            AudioCommand::RemuxM4a => aac_in("AAC"),
            AudioCommand::ExportArtwork => self.meta.artwork,
            AudioCommand::SplitByMarkers => {
                !self.markers.is_empty() || !self.meta.markers.is_empty()
            }
            _ => true,
        }
    }

    pub fn apply_audio_command(
        &mut self,
        cmd: crate::viewer_commands::AudioCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use AudioCommand::*;
        // #367: transport, looping and view controls stay live in Edit mode —
        // both modes share one timeline, selection and player.
        match cmd {
            EditWavCopy => self.export(Target::EditWav, window, cx),
            ExportWav => self.export(Target::Wav(self.meta.bits.max(16)), window, cx),
            ExportFlac => self.export(Target::Flac, window, cx),
            ExportAac => self.export(Target::Aac, window, cx),
            ExportMp3 => self.export(Target::Mp3, window, cx),
            ExportOpus => self.export(Target::Opus, window, cx),
            ExportArtwork => self.export(Target::Artwork, window, cx),
            // Opens a workspace sheet, so `Workspace::run` handles it.
            ConvertWithOptions | SplitByMarkers => {}
            ExportTags => self.export(Target::Json, window, cx),
            ExtractAac => self.export(Target::ExtractAac, window, cx),
            RemuxM4a => self.export(Target::RemuxM4a, window, cx),
            CancelExport => {
                if let Some(job_id) = self.shell.load.exporting {
                    crate::jobs::JobManager::global(cx)
                        .update(cx, |jobs, cx| jobs.cancel(job_id, cx));
                }
            }
            CopyDetails => {
                let text = self
                    .metadata()
                    .into_iter()
                    .map(|(k, v)| format!("{k}\t{v}"))
                    .collect::<Vec<_>>()
                    .join("\n");
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                self.edit_status = Some("Copied technical details".into());
                cx.notify();
            }
            NextTrack | NextChannel => {
                if cmd == NextTrack && self.meta.streams > 1 {
                    self.stream = (self.stream + 1) % self.meta.streams;
                    self.solo = None;
                } else if cmd == NextChannel && self.meta.channels.unwrap_or(0) > 1 {
                    let next = self.solo.map_or(0, |c| c + 1);
                    self.solo =
                        (next < self.meta.channels.unwrap_or_default() as usize).then_some(next);
                } else {
                    self.edit_status = Some("No additional streams or channels".into());
                    cx.notify();
                    return;
                }
                self.refresh_playback(window, cx);
            }
            SetLoop => {
                let timeline = self.timeline_ms();
                match self.selection.range_ms() {
                    Some((a, b)) if b > a => self.selection.clear(),
                    Some((a, _)) if self.position_ms > a => {
                        self.selection.set_end(self.position_ms, timeline);
                        self.seek_to_ms(a, window, cx);
                    }
                    _ => self.selection.set_start(self.position_ms, timeline),
                }
                cx.notify();
            }
            AddMarker => {
                self.markers.push(self.position_ms);
                self.markers.sort_unstable();
                self.markers.dedup();
                cx.notify();
            }
            LoopChapter => {
                let boundaries = self
                    .meta
                    .markers
                    .iter()
                    .map(|(at, _)| *at)
                    .chain(self.markers.iter().copied());
                if let Some((a, b)) =
                    chapter_range(boundaries, self.position_ms, self.duration_ms())
                {
                    let timeline = self.timeline_ms();
                    self.selection.begin_sweep(a, timeline);
                    self.selection.extend_sweep(b, timeline);
                    self.seek_to_ms(a, window, cx);
                    self.edit_status =
                        Some("Chapter selected · audio exports use this range".into());
                } else {
                    self.edit_status = Some("No chapter or cue at this position".into());
                }
                cx.notify();
            }
            NextMarker => {
                let times = self
                    .markers
                    .iter()
                    .copied()
                    .chain(self.meta.markers.iter().map(|m| m.0));
                if let Some(at) = times
                    .clone()
                    .filter(|&t| t > self.position_ms)
                    .min()
                    .or_else(|| times.min())
                {
                    self.seek_to_ms(at, window, cx);
                }
            }
            ToggleSpectrum => {
                self.spectrum = !self.spectrum;
                cx.notify();
            }
            SetSelectionStart => {
                self.selection
                    .set_start(self.position_ms, self.timeline_ms());
                cx.notify();
            }
            SetSelectionEnd => {
                self.selection.set_end(self.position_ms, self.timeline_ms());
                cx.notify();
            }
            ClearSelection => {
                self.selection.clear();
                cx.notify();
            }

            Cut | Copy | Paste | Trim | Normalize | FadeIn | FadeOut | Undo | Redo | SelectAll => {
                self.edit_verb(cmd, cx);
            }

            AudioCommand::PlayPause => self.toggle_play(window, cx),
            AudioCommand::SeekBackward => {
                self.seek_to_ms(
                    step_position(self.position_ms, -(SEEK_STEP_MS as i64), self.duration_ms()),
                    window,
                    cx,
                );
            }
            AudioCommand::SeekForward => {
                self.seek_to_ms(
                    step_position(self.position_ms, SEEK_STEP_MS as i64, self.duration_ms()),
                    window,
                    cx,
                );
            }
            AudioCommand::GoToStart => self.seek_to_ms(0, window, cx),
            AudioCommand::GoToEnd => {
                let duration = self.duration_ms();
                if duration > 0 {
                    self.seek_to_ms(duration, window, cx);
                }
            }
            AudioCommand::ToggleEdit => self.toggle_edit(window, cx),
        }
    }

    /// Edit-buffer verb body for the `AudioCommand` edit variants (#371).
    /// Every source — Edit toolbar buttons, palette, shortcuts, Inspector and
    /// context menus — lands here through `apply_audio_command`, so the
    /// saving gate, fixed-timeline gating, status readout and #369 analysis
    /// sync behave identically everywhere.
    fn edit_verb(&mut self, cmd: AudioCommand, cx: &mut Context<Self>) {
        if self.shell.flow.is_saving() {
            return;
        }
        let (label, fade_in) = match cmd {
            AudioCommand::Cut => ("Cut", None),
            AudioCommand::Copy => ("Copy", None),
            AudioCommand::Paste => ("Paste", None),
            AudioCommand::Trim => ("Trim", None),
            AudioCommand::Normalize => ("Normalize", None),
            AudioCommand::FadeIn => ("Fade In", Some(true)),
            AudioCommand::FadeOut => ("Fade Out", Some(false)),
            AudioCommand::Undo => ("Undo", None),
            AudioCommand::Redo => ("Redo", None),
            AudioCommand::SelectAll => ("Select All", None),
            _ => return,
        };
        if self.fixed_timeline_blocks(cmd) {
            self.edit_status = Some(format!(
                "{label} unavailable · {}",
                FIXED_TIMELINE_REASON.to_ascii_lowercase()
            ));
            cx.notify();
            return;
        }
        let (a, b) = self.edit_frame_range();
        let timeline = self.timeline_ms();
        let Some(buf) = self.edit_buffer.as_mut() else {
            return;
        };
        let done = match cmd {
            AudioCommand::Cut => buf.cut(a, b),
            AudioCommand::Copy => buf.copy(a, b),
            AudioCommand::Paste => buf.paste(a),
            AudioCommand::Trim => buf.trim(a, b),
            AudioCommand::Normalize => buf.normalize(a, b),
            AudioCommand::FadeIn | AudioCommand::FadeOut => buf.fade(a, b, fade_in.unwrap()),
            AudioCommand::Undo => buf.undo(),
            AudioCommand::Redo => buf.redo(),
            AudioCommand::SelectAll => {
                self.selection.select_all(timeline);
                true
            }
            _ => false,
        };
        if done && cmd == AudioCommand::Trim {
            self.selection.select_all(buf.duration_ms());
        }
        // #369: every revision bump recomputes the waveform, spectrogram and
        // meters; Copy and SelectAll leave the buffer untouched.
        if done && !matches!(cmd, AudioCommand::Copy | AudioCommand::SelectAll) {
            self.sync_edit(cx);
        }
        self.edit_status = Some(if done {
            label.to_owned()
        } else {
            format!("{label} unavailable for this selection")
        });
        cx.notify();
    }

    fn toggle_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.shell.flow.is_saving() {
            return;
        }
        if self.editing {
            self.editing = false;
            self.edit_status = self
                .is_dirty()
                .then(|| "Playing saved audio · unsaved edits retained".into());
            if !self.is_dirty() {
                self.refresh_playback(window, cx);
            }
        } else if self.edit_buffer.is_some() {
            // Playback keeps running across the mode switch (#367): both modes
            // share one timeline and one transport.
            self.editing = true;
            self.edit_status = None;
        } else {
            let path = self.path.clone();
            let generation = self.shell.watch.generation();
            let expected = self.shell.watch.observed();
            if fs::metadata(&path).is_ok_and(|m| m.len() <= 1024 * 1024) {
                self.finish_edit_load(load_edit(&path, expected), window, cx);
            } else {
                self.edit_status = Some("Checking WAV for editing…".into());
                let work = cx
                    .background_executor()
                    .spawn(async move { load_edit(&path, expected) });
                cx.spawn_in(window, async move |weak, cx| {
                    let result = work.await;
                    let _ = weak.update_in(cx, |this, w, cx| {
                        if this.shell.watch.fresh(generation) && this.edit_buffer.is_none() {
                            this.finish_edit_load(result, w, cx);
                        }
                    });
                })
                .detach();
            }
        }
        cx.notify();
    }

    fn finish_edit_load(
        &mut self,
        result: anyhow::Result<(AudioBuffer, (Stamp, u64))>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok((buf, revision)) => {
                self.edit_baseline = Some(revision);
                self.edit_buffer = Some(buf);
                self.editing = true;
                self.edit_status = None;
                self.sync_edit(cx);
            }
            Err(e) => {
                self.edit_status = Some(format!("Cannot edit in place · {e}. Try Edit a WAV Copy."))
            }
        }
        cx.notify();
    }

    /// Recomputes analysis and swaps playback onto fresh samples whenever the
    /// edit buffer's revision advanced (edit, undo, redo or reload) (#369).
    fn sync_edit(&mut self, cx: &mut Context<Self>) {
        let Some(buf) = self.edit_buffer.as_ref() else {
            return;
        };
        let revision = buf.revision();
        if revision == self.synced_revision {
            return;
        }
        self.synced_revision = revision;
        // Cheap synchronous lane so the edit waveform never lags a keystroke;
        // the full multi-channel analysis below lands a moment later.
        self.edit_peaks = buf.peaks(96);
        let snapshot = buf.snapshot();
        let fresh = revision;
        let speed = self.speed;
        let volume = self.volume;
        let rebuild = self.buffer_playback;
        let autoplay = self.playing;
        let resume = self.position_ms.min(snapshot.duration_ms());
        let work = cx.background_executor().spawn(async move {
            let analysis = snapshot.analyze(WAVEFORM_BUCKETS);
            let player = if rebuild {
                let (rate, channels, samples) = snapshot.into_playback();
                build_buffer_player(samples, rate, channels, speed, volume).ok()
            } else {
                None
            };
            (analysis, player)
        });
        cx.spawn(async move |weak, cx| {
            let (analysis, player) = work.await;
            let _ = weak.update(cx, |this, cx| {
                if this
                    .edit_buffer
                    .as_ref()
                    .is_some_and(|b| b.revision() == fresh)
                {
                    this.edit_analysis = Some(Arc::new(analysis));
                }
                if let Some((player, source)) = player {
                    this.attach_buffer_player(player, source, resume, autoplay, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Switches live playback onto `SamplesBuffer` from `edit_buffer`
    /// (preserving position, speed, volume and the playing state) (#369).
    fn adopt_buffer_playback(&mut self, cx: &mut Context<Self>) {
        let Some(buf) = self.edit_buffer.as_ref() else {
            return;
        };
        if buf.frame_count() == 0 {
            return;
        }
        self.buffer_playback = true;
        self.sync_edit(cx);
    }

    /// Attaches a freshly built buffer player to the shared output stream and
    /// seeks it to `resume_ms` (in file space) once the audio thread polls it.
    fn attach_buffer_player(
        &mut self,
        player: Arc<Player>,
        source: rodio::queue::SourcesQueueOutput,
        resume_ms: u64,
        autoplay: bool,
        cx: &mut Context<Self>,
    ) {
        match ensure_output() {
            Ok(mixer) => {
                mixer.add(source);
                let _ = player.try_seek(file_to_progress_ms(resume_ms, self.speed));
                if autoplay {
                    player.play();
                }
                self.player = Some(player);
            }
            Err(reason) => {
                self.shell.load.error = Some(reason);
                self.playing = false;
            }
        }
        cx.notify();
    }

    pub fn is_dirty(&self) -> bool {
        self.edit_buffer
            .as_ref()
            .is_some_and(omni_core::audio_edit::AudioBuffer::is_dirty)
    }

    /// Pure edit-capability classification for the active file (#370). The
    /// encoder probe is cached process-wide; sample bounds come from the
    /// loaded edit buffer when present.
    fn edit_decision(&self) -> EditDecision {
        let writable = fs::symlink_metadata(&self.path)
            .map(|m| m.is_file() && !m.permissions().readonly())
            .unwrap_or(false);
        let encoders = probe_encoders();
        classify_edit(
            &self.format,
            writable,
            self.meta.streams,
            self.edit_buffer.as_ref().map_or(0, |b| b.samples().len()),
            self.shell.load.file_size,
            &encoders,
        )
    }

    /// Header badge text for the mode bar (#370).
    fn capability_label(&self) -> String {
        let decision = self.edit_decision();
        let label = match decision.capability {
            EditCapability::InPlaceNative => "Save in place".into(),
            EditCapability::InPlaceFfmpeg => "Save in place · FFmpeg".into(),
            EditCapability::CopyOnly => "Copy only".into(),
            EditCapability::Unavailable => "Save unavailable".into(),
        };
        match decision.reason {
            Some(reason) => format!("{label} · {reason}"),
            None => label,
        }
    }

    /// True while the audio view shows its waveform edit controls
    /// (Play|Edit toolbar segment and Save button reflect this).
    pub fn is_editing(&self) -> bool {
        self.editing
    }

    #[cfg(test)]
    pub(crate) fn edit_buffer_dirty(&self) -> bool {
        self.edit_buffer.as_ref().is_some_and(AudioBuffer::is_dirty)
    }

    #[cfg(test)]
    pub(crate) fn edit_status_text(&self) -> Option<String> {
        self.edit_status.clone()
    }

    fn edit_frame_range(&self) -> (usize, usize) {
        let Some(buf) = self.edit_buffer.as_ref() else {
            return (0, 0);
        };
        let timeline = buf.duration_ms().max(1);
        self.selection.frame_range(buf.frame_count(), timeline)
    }

    pub fn save_edits(&mut self, cx: &mut Context<Self>) -> gpui::Task<Result<(), String>> {
        let (Some(buf), Some(expected)) = (&self.edit_buffer, self.edit_baseline) else {
            let reason = "Open a writable PCM or float WAV in Edit before saving".to_owned();
            self.edit_status = Some(reason.clone());
            cx.notify();
            return Task::ready(Err(reason));
        };
        if self.shell.flow.is_saving() {
            return Task::ready(Err("WAV save already in progress".into()));
        }
        if !buf.is_dirty() {
            return Task::ready(Ok(()));
        }
        // #370: dispatch on the pure classification. FFmpeg-capable formats
        // re-encode in place; CopyOnly formats keep the sibling -copy export.
        let decision = self.edit_decision();
        match decision.capability {
            EditCapability::InPlaceFfmpeg => return self.save_edits_ffmpeg(cx),
            EditCapability::CopyOnly | EditCapability::Unavailable if self.format != "WAV" => {
                let reason = decision
                    .reason
                    .unwrap_or_else(|| "No in-place save for this format".into());
                let message = format!("Cannot save in place · {reason}. Export a -copy instead.");
                self.edit_status = Some(message.clone());
                cx.notify();
                return Task::ready(Err(message));
            }
            _ => (),
        }
        // The byte-exact in-place save rides the shared save flow (spec
        // #473): the flow owns the conflict guard, the unique no-clobber
        // temp publish, the completion-time target re-check and the
        // watch-stamp observation. The baseline's full-content fingerprint
        // re-verification rides the flow's pre-rename hook, so an interior
        // rewrite with a stable mtime is still refused.
        let snapshot = buf.snapshot();
        let path = self.path.clone();
        let baseline = baseline_reverify(
            &path,
            expected,
            "WAV changed on disk. Export a copy to keep both versions.",
        );
        let verify = Arc::new(move || {
            editable_info(&path).map_err(|e| SaveFailure::failed(e.to_string()))?;
            baseline()
        });
        let plan = SavePlan::new(
            "WAV save already in progress".into(),
            "Audio changed during save".into(),
            "Audio viewer closed during save".into(),
        )
        .with_reverify(verify);
        self.shell.run_save(
            cx,
            |this| &mut this.shell,
            Some(expected.0),
            plan,
            move || {
                let bytes = snapshot
                    .encode_wav_pcm16()
                    .map_err(|e| SaveFailure::failed(e.to_string()))?;
                if bytes.len() as u64 > MAX_EDIT_BYTES {
                    return Err(SaveFailure::failed("Edited WAV exceeds the 128 MiB limit"));
                }
                Ok(bytes)
            },
            |this, _cx, result| match result {
                Ok(outcome) => {
                    this.shell.load.file_size = outcome.stamp.len;
                    this.edit_baseline = Some((outcome.stamp, fingerprint(&outcome.bytes)));
                    if let Some(buf) = this.edit_buffer.as_mut() {
                        buf.clear_dirty();
                    }
                    this.refresh_after_save = !this.editing;
                    this.edit_status = Some("Saved WAV".into());
                    Ok(())
                }
                Err(failure) => {
                    let reason = save_failure_reason(failure);
                    this.edit_status = Some(format!("Save failed · {reason}"));
                    Err(reason)
                }
            },
        )
    }

    /// Conflict-checked atomic in-place save for `InPlaceFfmpeg` formats
    /// (#370), expressed as the shared save flow's serializer (spec #473)
    /// rather than a second skeleton: the double stamp-and-fingerprint
    /// verification runs once before the encode inside the serializer and
    /// again immediately before the rename via the flow's re-verification
    /// hook, and the flow owns the conflict guard, the unique no-clobber
    /// publish, the completion-time target re-check and the
    /// watch-stamp observation.
    fn save_edits_ffmpeg(&mut self, cx: &mut Context<Self>) -> gpui::Task<Result<(), String>> {
        let Some(buf) = self.edit_buffer.as_ref() else {
            let reason = "Open the file in Edit before saving".to_owned();
            return Task::ready(Err(reason));
        };
        let Some(expected) = self.edit_baseline else {
            let reason = "File too large to verify for an in-place save".to_owned();
            self.edit_status = Some(reason.clone());
            cx.notify();
            return Task::ready(Err(reason));
        };
        if self.shell.flow.is_saving() {
            return Task::ready(Err("Save already in progress".into()));
        }
        let snapshot = buf.snapshot();
        let format = self.format.clone();
        let path = self.path.clone();
        let saved_format = format.clone();
        let verify = baseline_reverify(
            &path,
            expected,
            "File changed on disk. Export a copy to keep both versions.",
        );
        let plan = SavePlan::new(
            "Save already in progress".into(),
            "Audio changed during save".into(),
            "Audio viewer closed during save".into(),
        )
        .with_reverify(verify.clone());
        self.shell.run_save(
            cx,
            |this| &mut this.shell,
            Some(expected.0),
            plan,
            move || {
                let edited_wav = snapshot
                    .encode_wav_pcm16()
                    .map_err(|e| SaveFailure::failed(e.to_string()))?;
                ffmpeg_transcode(&format, &edited_wav, verify.as_ref())
            },
            move |this, _cx, result| match result {
                Ok(outcome) => {
                    this.shell.load.file_size = outcome.stamp.len;
                    this.edit_baseline = Some((outcome.stamp, fingerprint(&outcome.bytes)));
                    if let Some(buf) = this.edit_buffer.as_mut() {
                        buf.clear_dirty();
                    }
                    this.refresh_after_save = !this.editing;
                    this.edit_status = Some(format!("Saved {saved_format} in place"));
                    Ok(())
                }
                Err(failure) => {
                    let reason = save_failure_reason(failure);
                    this.edit_status = Some(format!("Save failed · {reason}"));
                    Err(reason)
                }
            },
        )
    }

    fn command_button(&self, id: &'static str, label: &'static str, cmd: AudioCommand) -> Button {
        let run = self.shell.workspace_run.clone();
        crate::ui::labeled_button(id, gpui_component::Size::Small)
            .label(label)
            .on_click(move |_, w, cx| {
                if let Some(run) = &run {
                    run(Command::Viewer(ViewerCommand::Audio(cmd)), w, cx);
                }
            })
    }

    /// Live gating for the Play-mode descriptor — the same flags the flat
    /// rows read before the grouped regrouping (#429).
    fn play_gating(&self) -> ControlGating {
        ControlGating::default()
            .selection_active(self.selection.range_ms().is_some())
            .loop_active(matches!(self.selection.range_ms(), Some((a, b)) if b > a))
            .markers(!self.markers.is_empty() || !self.meta.markers.is_empty())
            .multi_stream(self.meta.streams > 1)
            .multi_channel(self.meta.channels.unwrap_or_default() > 1)
            .artwork(self.meta.artwork)
            .exporting(self.shell.load.exporting.is_some())
            .spectrum(self.spectrum)
    }

    /// Labeled group rows laid out from the GPUI-free descriptor; each
    /// visible entry dispatches through the same command-button helper so
    /// every click flows through the workspace command registry (#429).
    fn render_control_groups(&self, groups: &[ControlGroup], cx: &Context<Self>) -> gpui::Div {
        let mut column = div().flex().flex_col().gap_2();
        for group in groups {
            let visible: Vec<&AudioControl> = group.controls.iter().filter(|c| c.visible).collect();
            if visible.is_empty() {
                continue;
            }
            column = column.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(cx.theme().muted_foreground)
                            .child(group.title),
                    )
                    .child(
                        div().flex().flex_wrap().items_center().gap_1().children(
                            visible
                                .into_iter()
                                .map(|c| self.command_button(c.id, c.label, c.command)),
                        ),
                    ),
            );
        }
        column
    }

    /// A painted track, described as a slider over the file's time.
    fn position_slider(
        &self,
        id: &'static str,
        name: &'static str,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        const STEP_MS: u64 = 5_000;
        let duration = self.duration_ms();
        let seek = |to: fn(u64, Option<&ActionData>) -> Option<u64>| {
            let view = cx.weak_entity();
            move |data: Option<&ActionData>, window: &mut Window, cx: &mut App| {
                let _ = view.update(cx, |this, cx| {
                    if let Some(target) = to(this.position_ms, data) {
                        this.seek_to_ms(target, window, cx);
                        cx.notify();
                    }
                });
            }
        };
        div()
            .id(id)
            .role(Role::Slider)
            .aria_label(name)
            .aria_value(format!(
                "{} of {}",
                spoken_time(self.position_ms),
                spoken_time(duration)
            ))
            .aria_numeric_value((self.position_ms / 1000) as f64)
            .aria_min_numeric_value(0.)
            .aria_max_numeric_value((duration / 1000) as f64)
            .aria_numeric_value_step((STEP_MS / 1000) as f64)
            .on_a11y_action(
                AccessibleAction::Increment,
                seek(|at, _| Some(at + STEP_MS)),
            )
            .on_a11y_action(
                AccessibleAction::Decrement,
                seek(|at, _| Some(at.saturating_sub(STEP_MS))),
            )
            .on_a11y_action(
                AccessibleAction::SetValue,
                seek(|_, data| match data {
                    Some(ActionData::NumericValue(seconds)) => Some((seconds * 1000.) as u64),
                    _ => None,
                }),
            )
    }

    fn selection_fraction(&self, x: Pixels) -> f32 {
        let bounds = self.edit_bounds.get();
        ((px_f64(x) - px_f64(bounds.origin.x)) / px_f64(bounds.size.width).max(1.)).clamp(0., 1.)
            as f32
    }

    /// Timeline position under a pointer x within the shared canvas bounds.
    fn pointer_ms(&self, x: Pixels) -> u64 {
        (self.selection_fraction(x) as f64 * self.timeline_ms() as f64) as u64
    }

    fn selected_ms(&self) -> u64 {
        self.selection.duration_ms().unwrap_or(0)
    }

    fn render_edit_mode(&self, cx: &mut Context<Self>) -> AnyElement {
        let fixed = self
            .edit_buffer
            .as_ref()
            .is_some_and(AudioBuffer::fixed_timeline);
        let lock_reason =
            "Length locked to preserve cues or extra chunks. Export a selection to change length.";
        div()
            .id("audio-edit-view")
            .size_full()
            .overflow_y_scroll()
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .child(self.render_selection_bar(cx))
            .when(fixed, |el| el.child(lock_reason))
            .child("[ pins start · ] pins end · Shift+Click extends · drag a handle to adjust")
            .child(self.render_analysis(cx))
            .into_any_element()
    }

    /// Play/pause toggle. After natural track end, play re-opens the decoder
    /// and restarts from the stored position (0 when it reached the end).
    fn toggle_play(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(player) = self.player.clone() else {
            return;
        };
        if player.empty() {
            let duration = self.duration_ms();
            let at_end = duration > 0 && self.position_ms >= duration;
            let target = if at_end { 0 } else { self.position_ms };
            self.rearm(target, true, window, cx);
            return;
        }
        if player.is_paused() {
            // A paused player sitting at the end has no samples left; playing
            // it would stop again immediately, so restart from the top.
            let duration = self.duration_ms();
            if duration > 0 && self.position_ms >= duration {
                if let Err(err) = player.try_seek(file_to_progress_ms(0, self.speed)) {
                    omni_core::observability::warn(
                        "omni_pane::audio",
                        "restart_seek_failed",
                        format!("Audio restart seek failed: {err}"),
                        Some(serde_json::json!({ "path": self.path.display().to_string() })),
                    );
                }
                self.position_ms = 0;
            }
            player.play();
            self.playing = true;
        } else {
            player.pause();
            self.playing = false;
        }
        self.reveal_hud(window, cx);
        cx.notify();
    }

    fn cycle_volume(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.volume = next_volume(self.volume);
        if let Some(player) = &self.player {
            player.set_volume(self.volume);
        }
        self.reveal_hud(window, cx);
        cx.notify();
    }

    /// Cycles the playback rate. rodio's tracked position is discontinuous
    /// across factor changes once a seek re-anchored it, so re-seek to the same
    /// file position under the new factor to keep the transport steady.
    fn cycle_speed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(player) = self.player.clone() else {
            return;
        };
        let file_ms = if player.empty() {
            self.position_ms
        } else {
            progress_to_file_ms(player.get_pos(), self.speed)
        };
        self.speed = next_audio_speed(self.speed);
        player.set_speed(self.speed);
        if !player.empty() {
            let _ = player.try_seek(file_to_progress_ms(file_ms, self.speed));
        }
        self.position_ms = file_ms;
        self.reveal_hud(window, cx);
        cx.notify();
    }

    fn seek_to_ms(&mut self, target_ms: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(player) = self.player.clone() else {
            return;
        };
        let duration = self.duration_ms();
        let target = clamp_audio_position(target_ms, duration);
        if player.empty() {
            // The source finished; re-open the decoder paused at the target.
            self.rearm(target, false, window, cx);
            return;
        }
        if let Err(err) = player.try_seek(file_to_progress_ms(target, self.speed)) {
            omni_core::observability::warn(
                "omni_pane::audio",
                "seek_failed",
                format!("Audio seek failed: {err}"),
                Some(
                    serde_json::json!({ "path": self.path.display().to_string(), "target_ms": target }),
                ),
            );
        }
        self.position_ms = target;
        self.reveal_hud(window, cx);
        cx.notify();
    }

    /// Re-opens a decoder (or rebuilds the buffer source, #369) and appends it
    /// to the same `Player`, starting paused unless `autoplay` (a fresh source
    /// never auto-plays into the mixer).
    fn rearm(
        &mut self,
        target_ms: u64,
        autoplay: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(player) = self.player.clone() else {
            return;
        };
        if self.buffer_playback && self.edit_buffer.is_some() {
            // Rebuild the SamplesBuffer source at the target position instead
            // of reopening a file decoder over stale samples.
            let target = clamp_audio_position(target_ms, self.duration_ms());
            self.position_ms = target;
            let snapshot = self.edit_buffer.as_ref().expect("checked above").snapshot();
            let speed = self.speed;
            let volume = self.volume;
            let resume = target.min(snapshot.duration_ms());
            let work = cx.background_executor().spawn(async move {
                let (rate, channels, samples) = snapshot.into_playback();
                build_buffer_player(samples, rate, channels, speed, volume)
            });
            cx.spawn_in(window, async move |weak, cx| {
                let outcome = work.await;
                let _ = weak.update_in(cx, |this, _, cx| match outcome {
                    Ok((player, source)) => {
                        this.attach_buffer_player(player, source, resume, autoplay, cx)
                    }
                    Err(reason) => {
                        this.shell.load.error = Some(reason);
                        this.playing = false;
                        cx.notify();
                    }
                });
            })
            .detach();
            cx.notify();
            return;
        }
        let path = self.play_path.clone();
        let stage = self.stage.clone();
        let generation = self.shell.watch.generation();
        let duration = self.duration_ms();
        let target = clamp_audio_position(target_ms, duration);
        let volume = self.volume;
        let speed = self.speed;
        let work = cx.background_executor().spawn(async move {
            let _keep = stage;
            open_decoder(path)
        });
        cx.spawn_in(window, async move |weak, cx| {
            let outcome = work.await;
            let _ = weak.update_in(cx, |this, _, cx| {
                if !this.shell.watch.fresh(generation) {
                    return;
                }
                match outcome {
                    Ok(decoder) => {
                        if !autoplay {
                            // Store the pause flag before the source can be polled.
                            player.pause();
                        }
                        player.append(decoder);
                        // set_speed must land before the seek: rodio's
                        // Speed::try_seek multiplies the target by the active
                        // factor, and the seek order is processed by the same
                        // audio-thread poll that applies it.
                        player.set_volume(volume);
                        player.set_speed(speed);
                        let _ = player.try_seek(file_to_progress_ms(target, speed));
                        if autoplay {
                            player.play();
                        }
                        this.position_ms = target;
                        this.playing = autoplay && !player.empty();
                    }
                    Err(reason) => {
                        this.shell.load.error = Some(reason);
                        this.playing = false;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn start_position_ticker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |weak, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(POSITION_TICK_MS))
                    .await;
                let Ok(()) = weak.update_in(cx, |this, w, cx| this.tick(w, cx)) else {
                    break;
                };
            }
        })
        .detach();
    }

    /// Polls the shared `Player` into `position_ms`/`playing` so the transport,
    /// tab indicator and session persistence stay current.
    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.refresh_after_save) {
            self.refresh_playback(window, cx);
            return;
        }
        let Some(player) = self.player.clone() else {
            return;
        };
        let empty = player.empty();
        let paused = player.is_paused();
        let playing_now = !paused && !empty;
        let mut changed = false;

        if playing_now != self.playing {
            self.playing = playing_now;
            changed = true;
            if !playing_now && empty {
                if let Some((a, _)) = self.selection.range_ms().filter(|(a, b)| b > a) {
                    self.rearm(a, true, window, cx);
                    return;
                }
                // Natural track end: stop state at (known) duration.
                let duration = self.duration_ms();
                if duration > 0 {
                    self.position_ms = duration;
                }
            }
        }
        if playing_now {
            let pos = progress_to_file_ms(player.get_pos(), self.speed);
            if let Some((a, b)) = self.selection.range_ms().filter(|(a, b)| b > a)
                && pos >= b
            {
                if player.try_seek(file_to_progress_ms(a, self.speed)).is_ok() {
                    self.position_ms = a;
                } else {
                    self.selection.clear();
                }
                cx.notify();
                return;
            }
            if pos != self.position_ms {
                self.position_ms = pos;
                changed = true;
            }
        }
        if changed {
            cx.notify();
        }
    }

    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_dirty() && !self.shell.flow.is_saving() {
            self.edit_buffer = None;
            self.edit_baseline = None;
            self.editing = false;
            self.edit_peaks.clear();
            self.edit_analysis = None;
            self.synced_revision = 0;
            self.buffer_playback = false;
        }
        self.stream = 0;
        self.solo = None;
        self.selection.clear();
        self.markers.clear();
        self.refresh_playback(window, cx);
    }

    fn refresh_playback(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.shell.watch.bump();
        let generation = self.shell.watch.generation();
        self.shell.load.probed = false;
        self.shell.load.error = None;
        self.player = None;
        self.playing = false;
        self.peaks = None;
        self.stage = None;
        let expected = self.bump_peaks_generation();
        let active = self.active_peaks_gen.clone();
        let path = self.path.clone();
        let observed = self.shell.watch.observed();
        let (stream, solo, speed, volume, resume) = (
            self.stream,
            self.solo,
            self.speed,
            self.volume,
            self.position_ms,
        );
        let work = cx.background_executor().spawn(async move {
            playback(&path, stream, solo, speed, volume, resume, &|| {
                active.load(Ordering::Relaxed) != expected
            })
        });
        cx.spawn_in(window, async move |weak, cx| {
            let outcome = work.await;
            let _ = weak.update_in(cx, |this, window, cx| {
                if !this.shell.watch.fresh(generation) {
                    return;
                }
                this.shell.watch.observe(outcome.stamp);
                this.shell.load.file_size = outcome.stamp.len;
                this.shell.load.probed = true;
                this.meta = outcome.meta;
                this.play_path = outcome.play_path;
                this.stage = outcome.stage;
                this.position_ms = clamp_audio_position(this.position_ms, this.duration_ms());
                match outcome.player {
                    Ok(player) => this.player = Some(player),
                    Err(reason) => this.shell.load.error = Some(reason),
                }
                // #369: whenever an edit buffer is loaded, playback and exports
                // are driven from it in both modes.
                if this.edit_buffer.is_some() {
                    this.adopt_buffer_playback(cx);
                }
                // Load (or reload) the edit buffer for every decodable source.
                let edit_path = this.path.clone();
                let edit_generation = this.shell.watch.generation();
                let edit_baseline = this.edit_baseline;
                let edit_work = cx
                    .background_executor()
                    .spawn(async move { load_edit_source(&edit_path, observed, &|| false) });
                cx.spawn_in(window, async move |weak, cx| {
                    let load = edit_work.await;
                    let _ = weak.update_in(cx, |this, _, cx| {
                        // Never load disk samples over unsaved edits, a save
                        // in flight, or a revision saved since this read.
                        if !this.shell.watch.fresh(edit_generation)
                            || this.shell.skip_reload(this.is_dirty())
                            || this.edit_baseline != edit_baseline
                        {
                            return;
                        }
                        match load {
                            Ok(EditLoad::InPlace(buf, baseline)) => {
                                this.edit_baseline = Some(baseline);
                                this.edit_buffer = Some(buf);
                                this.adopt_buffer_playback(cx);
                            }
                            Ok(EditLoad::Memory(buf, baseline)) => {
                                this.edit_baseline = baseline;
                                this.edit_buffer = Some(buf);
                                this.adopt_buffer_playback(cx);
                            }
                            Ok(EditLoad::TooBig) | Err(_) => (),
                        }
                        cx.notify();
                    });
                })
                .detach();
                let active = this.active_peaks_gen.clone();
                let path = this.play_path.clone();
                let stage = this.stage.clone();
                let preview_path = path.clone();
                let preview_active = active.clone();
                let preview_work = cx.background_executor().spawn(async move {
                    decode_peaks_preview(&preview_path, expected, &preview_active)
                });
                let work = cx.background_executor().spawn(async move {
                    let _keep = stage;
                    decode_peaks(&path, expected, &active)
                });
                cx.spawn(async move |weak, cx| {
                    if let Some(preview) = preview_work.await {
                        let _ = weak.update(cx, |this, cx| {
                            if this.peaks_generation == expected && this.peaks.is_none() {
                                this.peaks = Some(Arc::new(preview));
                                cx.notify();
                            }
                        });
                    }
                    let wave = work.await;
                    let _ = weak.update(cx, |this, cx| {
                        if this.peaks_generation == expected {
                            this.peaks = wave.map(Arc::new);
                            cx.notify();
                        }
                    });
                })
                .detach();
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn reveal_hud(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.hud_fade_epoch += 1;
        let epoch = self.hud_fade_epoch;
        if !self.hud_visible {
            self.hud_visible = true;
            cx.notify();
        }
        self.hud_hide_task = Some(cx.spawn_in(window, async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(HUD_FADE_DELAY_MS))
                .await;
            let _ = weak.update(cx, |this, cx| {
                // While playing the transport stays visible; the 2s fade only
                // applies to the paused state.
                if this.hud_fade_epoch == epoch && !this.playing {
                    this.hud_visible = false;
                    cx.notify();
                }
            });
        }));
    }

    fn on_mouse_move(&mut self, _: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editing && self.shell.load.probed && self.shell.load.error.is_none() {
            self.reveal_hud(window, cx);
        }
    }

    fn on_seek_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let duration = self.duration_ms();
        let bounds = self.seek_bar_bounds.get();
        if duration == 0 || px_f64(bounds.size.width) <= 1.0 {
            return;
        }
        let fraction = ((px_f64(event.position.x) - px_f64(bounds.origin.x))
            / px_f64(bounds.size.width))
        .clamp(0.0, 1.0);
        let target = (fraction * duration as f64) as u64;
        self.seek_to_ms(target, window, cx);
        cx.stop_propagation();
    }

    fn render_analysis(&self, cx: &mut Context<Self>) -> AnyElement {
        let duration = self.timeline_ms();
        if duration == 0 {
            return div().into_any_element();
        }
        let spectrum = self.spectrum;
        let muted = cx.theme().muted_foreground;
        let accent = cx.theme().accent;
        let position = (self.position_ms.min(duration) as f32 / duration as f32).clamp(0., 1.);
        let (sel_start, sel_end, sel_active) = if self.selection.is_active() {
            (
                self.selection.start_ms() as f32 / duration as f32,
                self.selection.end_ms() as f32 / duration as f32,
                true,
            )
        } else {
            (0., 0., false)
        };
        let marks: Vec<_> = self
            .markers
            .iter()
            .copied()
            .chain(self.meta.markers.iter().map(|v| v.0))
            .collect();
        // Edit mode renders the edited buffer's multi-channel analysis
        // (falling back to the synchronous peak lane); Play mode renders the
        // multi-channel waveform or spectrogram probe. Same timeline either way.
        let edit_lanes: Option<Arc<BufferAnalysis>> = if self.editing {
            Some(self.edit_analysis.clone().unwrap_or_else(|| {
                Arc::new(BufferAnalysis {
                    peaks: self.edit_peaks.clone(),
                    channels: vec![self.edit_peaks.clone()],
                    ..Default::default()
                })
            }))
        } else {
            None
        };
        let wave = self.peaks.clone();
        let bounds = self.edit_bounds.clone();
        let chart = canvas(
            move |rect, _, _| bounds.set(rect),
            move |rect, _, window, _| {
                let width = px_f64(rect.size.width) as f32;
                let height = px_f64(rect.size.height) as f32;
                let mut paint = |x: f32, y: f32, w: f32, h: f32, color| {
                    window.paint_quad(fill(
                        Bounds {
                            origin: gpui::point(rect.origin.x + px(x), rect.origin.y + px(y)),
                            size: gpui::size(px(w), px(h)),
                        },
                        color,
                    ))
                };
                // Selection shading spans the full canvas height.
                if sel_active {
                    let x0 = sel_start * width;
                    let x1 = sel_end * width;
                    paint(x0, 0., (x1 - x0).max(1.), height, accent.opacity(0.18));
                }
                let covered = match (&edit_lanes, &wave) {
                    (Some(analysis), _) => {
                        if spectrum {
                            // Edited-buffer spectrogram, full width (#369).
                            let cols = analysis.spectrum.len().max(1);
                            let w = width / cols as f32;
                            let h = height / SPECTRUM_BANDS as f32;
                            for (i, bins) in analysis.spectrum.iter().enumerate() {
                                for (j, &v) in bins.iter().rev().enumerate() {
                                    if v > 0.04 {
                                        paint(i as f32 * w, j as f32 * h, w, h, accent.opacity(v));
                                    }
                                }
                            }
                        } else {
                            // One waveform lane per channel, up to 8 (#369).
                            let rows = analysis.channels.len().max(1) as f32;
                            for (row, lane) in analysis.channels.iter().enumerate() {
                                if lane.is_empty() {
                                    continue;
                                }
                                let h = height / rows;
                                let count = lane.len();
                                let pitch = width / count as f32;
                                for (i, &v) in lane.iter().enumerate() {
                                    let x = i as f32 * pitch;
                                    let bar = (v * h * 0.9).max(1.);
                                    paint(
                                        x,
                                        (row as f32 + 0.5) * h - bar / 2.,
                                        (pitch - 1.).max(1.),
                                        bar,
                                        if x <= position * width { accent } else { muted },
                                    );
                                }
                            }
                        }
                        width
                    }
                    (None, Some(wave)) => {
                        if spectrum {
                            let covered = width * wave.coverage as f32;
                            let cols = (covered / 3.).ceil().clamp(1., 360.) as usize;
                            for i in 0..cols {
                                let bins = &wave.spectrum[i * wave.spectrum.len() / cols];
                                let w = covered / cols as f32;
                                let h = height / bins.len() as f32;
                                for (j, &v) in bins.iter().rev().enumerate() {
                                    if v > 0.04 {
                                        paint(i as f32 * w, j as f32 * h, w, h, accent.opacity(v));
                                    }
                                }
                            }
                            covered
                        } else {
                            let covered = width * wave.coverage as f32;
                            let h = height / wave.channels.len().max(1) as f32;
                            let count = (covered / 3.).ceil().clamp(1., 1000.) as usize;
                            let pitch = covered / count as f32;
                            for (row, channel) in wave.channels.iter().enumerate() {
                                for (i, v) in
                                    visible_bar_peaks(channel, count).into_iter().enumerate()
                                {
                                    let x = i as f32 * pitch;
                                    let bar = (v * h * 0.9).max(1.);
                                    paint(
                                        x,
                                        (row as f32 + 0.5) * h - bar / 2.,
                                        (pitch - 1.).max(1.),
                                        bar,
                                        if x <= position * width { accent } else { muted },
                                    );
                                }
                            }
                            covered
                        }
                    }
                    (None, None) => width,
                };
                for at in marks {
                    paint(at as f32 / duration as f32 * width, 0., 1., height, muted);
                }
                if sel_active {
                    // Independent draggable Start/End handles.
                    for (edge, handle_start) in [(sel_start, true), (sel_end, false)] {
                        let x = edge * width;
                        paint(
                            x - 2.,
                            0.,
                            4.,
                            height,
                            if handle_start {
                                accent
                            } else {
                                accent.opacity(0.7)
                            },
                        );
                    }
                }
                paint(position * width, 0., 2., height, accent);
                let _ = covered;
            },
        )
        .absolute()
        .inset_0();
        self.position_slider("audio-timeline", "Waveform timeline", cx)
            .relative()
            .w_full()
            .h(px(132.))
            .flex_shrink_0()
            .overflow_hidden()
            .bg(cx.theme().muted)
            .rounded_md()
            .cursor_pointer()
            .child(chart)
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_timeline_down))
            .on_mouse_move(cx.listener(Self::on_timeline_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_timeline_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_timeline_up))
            .into_any_element()
    }

    /// Timeline press: Shift+Click extends the selection, a handle grab drags
    /// that boundary, and anything else stays a pending press until the drag
    /// distance classifies it as a sweep or a click-to-seek.
    fn on_timeline_down(
        &mut self,
        event: &MouseDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let bounds = self.edit_bounds.get();
        let width = px_f64(bounds.size.width);
        if width <= 1.0 {
            return;
        }
        let timeline = self.timeline_ms();
        let x = px_f64(event.position.x);
        if event.modifiers.shift {
            self.selection
                .extend_to(self.pointer_ms(event.position.x), timeline);
            cx.notify();
            return;
        }
        match AudioSelection::press_kind(
            self.selection.is_active(),
            x,
            px_f64(bounds.origin.x),
            width,
            self.selection.start_ms(),
            self.selection.end_ms(),
            timeline,
        ) {
            Some(PressKind::DragHandle(handle)) => {
                self.selection
                    .drag_handle(handle, self.pointer_ms(event.position.x), timeline);
                self.timeline_drag = Some(TimelineDrag::Handle(handle));
            }
            _ => {
                self.timeline_drag = Some(TimelineDrag::Press {
                    x_px: x,
                    at_ms: self.pointer_ms(event.position.x),
                });
            }
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn on_timeline_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = self.timeline_drag else {
            return;
        };
        let timeline = self.timeline_ms();
        match drag {
            TimelineDrag::Handle(handle) => {
                self.selection
                    .drag_handle(handle, self.pointer_ms(event.position.x), timeline);
                cx.notify();
            }
            TimelineDrag::Press { x_px, at_ms } => {
                if (px_f64(event.position.x) - x_px).abs() >= CLICK_SLOP_PX {
                    self.selection.begin_sweep(at_ms, timeline);
                    self.selection
                        .extend_sweep(self.pointer_ms(event.position.x), timeline);
                    self.timeline_drag = Some(TimelineDrag::Sweep);
                    cx.notify();
                }
            }
            TimelineDrag::Sweep => {
                self.selection
                    .extend_sweep(self.pointer_ms(event.position.x), timeline);
                cx.notify();
            }
        }
    }

    /// Gesture end: a press that never grew past the click slop was a
    /// click-to-seek and leaves the selection untouched.
    fn on_timeline_up(
        &mut self,
        _: &gpui::MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(TimelineDrag::Press { at_ms, .. }) = self.timeline_drag {
            self.seek_to_ms(at_ms, window, cx);
        }
        self.timeline_drag = None;
        cx.notify();
    }

    /// Mode header plus live selection readout above the shared timeline.
    fn render_selection_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let mode = if self.editing { "Edit" } else { "Play" };
        let (start, end, duration, status) = if self.selection.is_active() {
            (
                format_audio_time(self.selection.start_ms()),
                format_audio_time(self.selection.end_ms()),
                format_audio_time(self.selected_ms()),
                "selected",
            )
        } else {
            (
                format_audio_time(self.position_ms),
                "—".into(),
                "no selection".into(),
                "click to seek · drag to select",
            )
        };
        let spoken = self.selection.is_active().then(|| {
            format!(
                "Selection start {}, end {}, length {}",
                spoken_time(self.selection.start_ms()),
                spoken_time(self.selection.end_ms()),
                spoken_time(self.selected_ms())
            )
        });
        div()
            .id("audio-selection-bar")
            .when_some(spoken, |el, spoken| el.role(Role::Group).aria_label(spoken))
            .flex()
            .items_center()
            .gap_2()
            .flex_wrap()
            .text_size(px(12.))
            .child(div().font_weight(gpui::FontWeight::SEMIBOLD).child(mode))
            // EditCapability badge (#370): shows how saves work and why a
            // format is CopyOnly or unavailable.
            .child(
                div()
                    .text_color(cx.theme().muted_foreground)
                    .child(self.capability_label()),
            )
            .child(
                div()
                    .text_color(cx.theme().muted_foreground)
                    .child(format!("{start} – {end} · {duration}")),
            )
            .when_some(self.edit_status.clone(), |el, status| {
                el.child(div().text_color(cx.theme().muted_foreground).child(status))
            })
            .child(div().text_color(cx.theme().muted_foreground).child(status))
            .into_any_element()
    }

    fn render_summary(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut parts: Vec<String> = Vec::new();
        if let Some(codec) = &self.meta.codec {
            parts.push(codec.clone());
        }
        if let Some(rate) = sample_rate_label(self.meta.sample_rate) {
            parts.push(rate);
        }
        if let Some(channels) = channels_label(self.meta.channels) {
            parts.push(channels);
        }
        if self.meta.streams > 1 {
            parts.push(format!("Stream {}/{}", self.stream + 1, self.meta.streams));
        }
        if let Some(solo) = self.solo {
            parts.push(format!("Solo channel {}", solo + 1));
        }
        if let Some((a, b)) = self.selection.range_ms() {
            parts.push(format!(
                "A/B {}–{}",
                format_audio_time(a),
                format_audio_time(b)
            ));
        }
        if !self.markers.is_empty() {
            parts.push(format!("{} markers", self.markers.len()));
        }
        if let Some(wave) = &self.peaks
            && wave.coverage < 1.
        {
            parts.push(coverage_label(wave.coverage));
        }
        if self.spectrum {
            parts.push("Spectrogram · first channel".into());
        }
        let subtitle = parts.join(" · ");
        // #429: Selection / Playback / File rows laid out from the GPUI-free
        // `control_groups()` descriptor; the transport pill stays the
        // play/pause home and belongs to no group.
        let controls = self.render_control_groups(&control_groups(self.play_gating()), cx);
        let export_note = "Copies use the current stream or A/B range. Edit copies use 16-bit PCM. Audio exports omit original tags, cues and artwork. Lossless conversion cannot recover lost detail.";
        div()
            .id("audio-summary")
            .size_full()
            .overflow_y_scroll()
            .p_4()
            .pb(px(60.))
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_size(px(15.))
                    .child(name(&self.path)),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(cx.theme().muted_foreground)
                    .child(subtitle),
            )
            .child(self.render_selection_bar(cx))
            .child(self.render_analysis(cx))
            .child(controls)
            .when_some(self.meta.edit_refusal.clone(), |el, reason| {
                el.child(
                    div()
                        .text_size(px(12.))
                        .child(format!("In-place editing unavailable · {reason}")),
                )
            })
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(cx.theme().muted_foreground)
                    .child(export_note),
            )
            .when_some(self.edit_status.clone(), |el, status| el.child(status))
            .into_any_element()
    }

    fn render_transport(&self, w: &Window, cx: &mut Context<Self>) -> AnyElement {
        // #367: the transport is always accessible — Play and Edit share it.
        if self.shell.load.error.is_some() || !self.shell.load.probed || self.player.is_none() {
            return div().into_any_element();
        }
        // Deliberate exception to the 2s fade: while playing the transport
        // stays visible so pause remains one click away.
        // A screen reader reaches it without a pointer: it is then built
        // while hidden, and painted clear.
        let shown = self.playing || self.hud_visible;
        if !shown && !w.is_a11y_active() {
            return div().into_any_element();
        }

        let duration_ms = self.duration_ms();
        let fraction = if duration_ms > 0 {
            (self.position_ms as f64 / duration_ms as f64).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let playing = self.playing;
        let accent = cx.theme().accent;
        let track_color = cx.theme().border;
        let playhead_color = cx.theme().foreground;
        let seek_bar_bounds = self.seek_bar_bounds.clone();
        let bar_canvas = canvas(
            move |bounds, _, _| {
                seek_bar_bounds.set(bounds);
            },
            move |bounds, _, window, _| {
                paint_seek_bar(
                    bounds,
                    fraction,
                    accent,
                    track_color,
                    playhead_color,
                    window,
                );
            },
        )
        .absolute()
        .inset_0();

        let run_play = self.shell.workspace_run.clone();
        // #303: the transport joins the shared tooltip convention. Play/pause
        // names its click-action for the current state and resolves the live
        // `Space` binding; speed and volume have no command surface, so they
        // render the bare action label through the same formatter.
        let play_command =
            crate::commands::Command::Viewer(crate::viewer_commands::ViewerCommand::Audio(
                crate::viewer_commands::AudioCommand::PlayPause,
            ));
        let play_action = crate::tooltip::toggle_action(playing, "Play", "Pause");
        let play_tip = crate::commands::tooltip_text(play_action, play_command, w);
        let speed_tip = crate::tooltip::format_tooltip("Playback Speed", None);
        let volume_tip = crate::tooltip::format_tooltip("Volume", None);
        let time_text = if duration_ms > 0 {
            format!(
                "{} / {}",
                format_audio_time(self.position_ms),
                format_audio_time(duration_ms)
            )
        } else {
            format_audio_time(self.position_ms)
        };

        div()
            .id("audio-transport")
            .occlude()
            .absolute()
            .left_0()
            .right_0()
            .bottom_0()
            .flex()
            .items_center()
            .gap_1p5()
            .px_2()
            .py_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().popover)
            .text_size(px(12.))
            .when(!shown, |el| el.opacity(0.))
            .child(
                crate::ui::labeled_button("audio-play-pause", gpui_component::Size::XSmall)
                    .label(if playing { "⏸" } else { "▶" })
                    .accessibility_label(play_action)
                    .tooltip(play_tip)
                    .on_click(move |_, w, cx| {
                        if let Some(run) = &run_play {
                            run(
                                crate::commands::Command::Viewer(
                                    crate::viewer_commands::ViewerCommand::Audio(
                                        crate::viewer_commands::AudioCommand::PlayPause,
                                    ),
                                ),
                                w,
                                cx,
                            );
                        }
                    }),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_color(cx.theme().muted_foreground)
                    .child(time_text),
            )
            .child(
                self.position_slider("audio-seek", "Playback position", cx)
                    .relative()
                    .flex_1()
                    .min_w(px(28.))
                    .h(px(30.))
                    .child(bar_canvas)
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::on_seek_down)),
            )
            .child(
                crate::ui::labeled_button("audio-speed", gpui_component::Size::XSmall)
                    .label(speed_label(self.speed))
                    .accessibility_label(format!("Playback Speed {}", speed_label(self.speed)))
                    .tooltip(speed_tip)
                    .on_click(cx.listener(|this, _, w, cx| this.cycle_speed(w, cx))),
            )
            .child(
                crate::ui::labeled_button("audio-volume", gpui_component::Size::XSmall)
                    .label(volume_label(self.volume))
                    .accessibility_label(format!("Volume {}", volume_label(self.volume)))
                    .tooltip(volume_tip)
                    .on_click(cx.listener(|this, _, w, cx| this.cycle_volume(w, cx))),
            )
            .with_animation(
                "audio-transport-in",
                Animation::new(Duration::from_millis(140)).with_easing(ease_out_quint()),
                move |el, delta| el.opacity(if shown { 0.25 + 0.75 * delta } else { 0. }),
            )
            .into_any_element()
    }
}

fn paint_seek_bar(
    bounds: Bounds<Pixels>,
    fraction: f64,
    accent: gpui::Hsla,
    track_color: gpui::Hsla,
    playhead_color: gpui::Hsla,
    window: &mut Window,
) {
    let width = px_f64(bounds.size.width).max(1.0);
    let height = px_f64(bounds.size.height);
    let mid_y = px_f64(bounds.origin.y) + height / 2.0;

    // Plain progress track (#428): the shared timeline is the only waveform,
    // so the bar never paints peak data.
    let track_h = 6.0_f64;
    let track_bounds = Bounds {
        origin: gpui::point(bounds.origin.x, px((mid_y - track_h / 2.0) as f32)),
        size: gpui::size(px(width as f32), px(track_h as f32)),
    };
    window.paint_quad(quad(
        track_bounds,
        px(3.),
        track_color,
        gpui::Edges::all(px(0.)),
        gpui::transparent_black(),
        gpui::BorderStyle::Solid,
    ));
    let played_w = (width * fraction).max(0.0);
    if played_w > 0.0 {
        window.paint_quad(quad(
            Bounds {
                origin: track_bounds.origin,
                size: gpui::size(px(played_w as f32), px(track_h as f32)),
            },
            px(3.),
            accent,
            gpui::Edges::all(px(0.)),
            gpui::transparent_black(),
            gpui::BorderStyle::Solid,
        ));
    }

    // Distinct playhead marker at the current fraction, kept inside bounds
    // even at 0 and 1.
    let head_w = 2.0_f64;
    let head_h = height.min(14.0).max(track_h + 2.0);
    let center_x = (width * fraction).clamp(head_w / 2.0, width - head_w / 2.0);
    window.paint_quad(fill(
        Bounds {
            origin: gpui::point(
                px((px_f64(bounds.origin.x) + center_x - head_w / 2.0) as f32),
                px((mid_y - head_h / 2.0) as f32),
            ),
            size: gpui::size(px(head_w as f32), px(head_h as f32)),
        },
        playhead_color,
    ));
}

use crate::viewer::px_f64;

impl TabCapabilities for gpui::Entity<AudioView> {
    fn edits(&self) -> Option<&dyn TabEdits> {
        Some(self)
    }

    fn offers(&self, command: &crate::commands::Command, cx: &gpui::App) -> bool {
        self.read(cx).offers_command(command)
    }

    fn unavailable(&self, command: &crate::commands::Command, cx: &gpui::App) -> Option<String> {
        let Command::Viewer(ViewerCommand::Audio(command)) = command else {
            return None;
        };
        self.read(cx)
            .fixed_timeline_blocks(*command)
            .then(|| FIXED_TIMELINE_REASON.to_owned())
    }

    fn activity(&self, cx: &gpui::App) -> Activity {
        if self.read(cx).is_playing() {
            Activity::Playing
        } else {
            Activity::Idle
        }
    }

    fn is_oversized(&self) -> bool {
        false
    }

    fn summary(&self, _: Option<&std::path::Path>, cx: &gpui::App) -> TabSummary {
        self.read(cx).summary()
    }

    fn inspector_metadata(&self, cx: &gpui::App) -> Vec<(String, String)> {
        self.read(cx).metadata()
    }

    fn footer_detail(
        &self,
        summary: &TabSummary,
        info: &mut TabFooterInfo,
        cx: &gpui::App,
    ) -> Option<String> {
        let audio = self.read(cx);
        if let Some(range) = audio.footer_edit_range() {
            info.left = range;
        } else if let TabSummary::Audio {
            duration,
            speed_label,
            ..
        } = summary
        {
            let time = audio.footer_time();
            info.left = match duration {
                Some(total) => format!("{time} / {total} · {speed_label}"),
                None => format!("{time} · {speed_label}"),
            };
        }
        audio.footer_error().map(str::to_owned)
    }

    fn viewer(&self) -> Option<&dyn ViewerVerbs> {
        Some(self)
    }

    fn live_resource(&self, cx: &gpui::App) -> Option<omni_core::Resource> {
        Some(self.read(cx).resource())
    }

    fn live_title(&self, _: &gpui::App) -> Option<String> {
        None
    }

    fn set_path(&self, path: std::path::PathBuf, window: &mut gpui::Window, cx: &mut gpui::App) {
        self.update(cx, |view, cx| view.set_path(path, window, cx));
    }

    fn toolbar(&self, cx: &gpui::App) -> Option<crate::toolbar::ToolbarLive> {
        let view = self.read(cx);
        let editing = view.is_editing();
        let buffer = view.edit_buffer.as_ref();
        Some(crate::toolbar::ToolbarLive {
            shown: view.shell.load.error.is_none(),
            editing,
            can_undo: buffer.is_some_and(AudioBuffer::can_undo),
            can_redo: buffer.is_some_and(AudioBuffer::can_redo),
            view: editing.into(),
            ..crate::toolbar::ToolbarLive::new(&crate::toolbar::audio::DECL)
        })
    }

    fn focus_target(&self, cx: &gpui::App) -> Option<gpui::FocusHandle> {
        Some(gpui::Focusable::focus_handle(self, cx))
    }

    fn element(&self) -> gpui::AnyElement {
        use gpui::IntoElement as _;
        self.clone().into_any_element()
    }
}

impl ViewerVerbs for gpui::Entity<AudioView> {
    fn file_facts<'a>(&self, cx: &'a gpui::App) -> &'a crate::offer::SharedFacts {
        &self.read(cx).shell.facts
    }

    fn zoom_command(&self, _: ZoomGesture) -> Option<crate::viewer_commands::ViewerCommand> {
        None
    }

    fn dispatch(
        &self,
        command: crate::viewer_commands::ViewerCommand,
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) -> bool {
        let crate::viewer_commands::ViewerCommand::Audio(command) = command else {
            return false;
        };
        self.update(cx, |view, cx| view.apply_audio_command(command, window, cx));
        true
    }
}

impl TabEdits for gpui::Entity<AudioView> {
    fn is_dirty(&self, cx: &gpui::App) -> bool {
        self.read(cx).is_dirty()
    }

    fn save_edits(&self, cx: &mut gpui::App) -> gpui::Task<Result<(), String>> {
        self.update(cx, |view, cx| view.save_edits(cx))
    }
}

impl Focusable for AudioView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.shell.focus.clone()
    }
}

impl Render for AudioView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The context menu is generated from the registry rows the palette
        // and shortcuts already show, plus the shared #326 tail — palette,
        // shortcuts and right-click menu share one truth (ViewerShell).
        let run_cb = self.shell.workspace_run.clone();
        let menu_rows = self.menu_entries();
        let context_menu = move |menu: PopupMenu, w: &mut Window, _: &mut Context<PopupMenu>| {
            crate::viewer_shell::fill_popup_menu(menu, &menu_rows, &run_cb, w)
        };

        let content: AnyElement = if self.editing {
            self.render_edit_mode(cx)
        } else if let Some(reason) = self.shell.load.error.clone() {
            crate::viewer_shell::render_error_card(
                &name(&self.path),
                &[format!("Format: {}", self.format)],
                None,
                self.edit_status.clone(),
                &reason,
                |this, w, cx| this.reload(w, cx),
                &self.shell,
                cx,
            )
        } else if !self.shell.load.probed {
            div()
                .size_full()
                .child(crate::surface_a11y::loading())
                .into_any_element()
        } else {
            self.render_summary(cx)
        };

        let surface = self
            .shell
            .surface(
                "audio-viewer-surface",
                crate::command_registry::KEY_CTX_AUDIO,
            )
            .relative()
            .overflow_hidden()
            .bg(cx.theme().background)
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .child(content)
            .child(self.render_transport(window, cx));

        div()
            .id("audio-viewer-menu")
            .size_full()
            .child(surface.context_menu(context_menu))
            .into_any_element()
    }
}

fn fingerprint(bytes: &[u8]) -> u64 {
    use std::hash::{DefaultHasher, Hasher};
    let mut h = DefaultHasher::new();
    h.write(bytes);
    h.finish()
}

fn read_edit_bytes(path: &Path) -> anyhow::Result<Vec<u8>> {
    let mut bytes = vec![];
    fs::File::open(path)?
        .take(MAX_EDIT_BYTES + 1)
        .read_to_end(&mut bytes)?;
    anyhow::ensure!(bytes.len() as u64 <= MAX_EDIT_BYTES, "File too large");
    Ok(bytes)
}

fn load_edit(path: &Path, expected: Option<Stamp>) -> anyhow::Result<(AudioBuffer, (Stamp, u64))> {
    editable_info(path)?;
    let stamp = Stamp::read(path);
    crate::file_watch::check_save_conflict(path, expected).map_err(anyhow::Error::msg)?;
    let bytes = read_edit_bytes(path)?;
    let buf = AudioBuffer::decode_wav_pcm16(&bytes)?;
    crate::file_watch::check_save_conflict(path, Some(stamp)).map_err(anyhow::Error::msg)?;
    Ok((buf, (stamp, fingerprint(&bytes))))
}

/// Result of loading a source into the edit buffer (#369). In-place WAV loads
/// keep their save baseline; every other decodable format becomes a memory
/// copy; files past `MAX_EDIT_SAMPLES` stay stream-only so playback is never
/// blocked by an unbounded decode.
enum EditLoad {
    InPlace(AudioBuffer, (Stamp, u64)),
    /// Memory copies carry a load-time baseline (Stamp plus content
    /// fingerprint) so FFmpeg in-place saves can reject external writes (#370).
    /// `None` when the file is too large to fingerprint.
    Memory(AudioBuffer, Option<(Stamp, u64)>),
    TooBig,
}

/// Load-time baseline for a memory-copied source: the current `Stamp` plus the
/// full-content fingerprint, bounded by the edit size limit.
fn memory_baseline(path: &Path) -> Option<(Stamp, u64)> {
    let bytes = read_edit_bytes(path).ok()?;
    Some((Stamp::read(path), fingerprint(&bytes)))
}

/// Loads the edit buffer for any supported audio source: writable PCM/float
/// WAVs in place, MP3/FLAC/OGG Vorbis/M4A-AAC via symphonia, and Opus, AIFF or
/// CAF via an FFmpeg-decoded WAV copy when FFmpeg is installed.
fn load_edit_source(
    path: &Path,
    expected: Option<Stamp>,
    cancelled: &dyn Fn() -> bool,
) -> Result<EditLoad, String> {
    if editable_info(path).is_ok() {
        return load_edit(path, expected)
            .map(|(buf, baseline)| EditLoad::InPlace(buf, baseline))
            .map_err(|e| e.to_string());
    }
    match decode_compressed(path, cancelled) {
        Ok(Some(buf)) => return Ok(EditLoad::Memory(buf, memory_baseline(path))),
        Ok(None) => return Ok(EditLoad::TooBig),
        Err(reason) if cancelled() => return Err(reason.to_string()),
        Err(_) => (),
    }
    // symphonia cannot decode this container or codec (Opus, AIFF, CAF, ALAC):
    // fall back to a bounded 16-bit WAV decode through the local FFmpeg.
    let stage = Stage::new(&std::env::temp_dir()).map_err(|e| e.to_string())?;
    let job = Conversion {
        target: Target::EditWav,
        stream: 0,
        solo: None,
        range_ms: None,
    };
    let staged = job
        .execute(path, &stage, cancelled)
        .map_err(|e| format!("Decoder unavailable · {e}"))?;
    let bytes = fs::read(&staged).map_err(|e| e.to_string())?;
    drop(stage);
    let baseline = memory_baseline(path);
    AudioBuffer::decode_wav_pcm16(&bytes)
        .map(|buf| EditLoad::Memory(buf, baseline))
        .map_err(|e| e.to_string())
}

/// Decodes a symphonia-supported compressed file into `f32` samples, capped at
/// `MAX_EDIT_SAMPLES`. `Ok(None)` means the file exceeds the edit capacity and
/// should keep playing from its streaming decoder instead.
fn decode_compressed(
    path: &Path,
    cancelled: &dyn Fn() -> bool,
) -> anyhow::Result<Option<AudioBuffer>> {
    use symphonia::core::audio::SampleBuffer;
    let (mut track, params) = open_track(path, None).map_err(anyhow::Error::msg)?;
    let id = track
        .default_track()
        .map(|t| t.id)
        .ok_or_else(|| anyhow::anyhow!("No audio streams found in file"))?;
    let rate = params
        .sample_rate
        .filter(|r| *r > 0)
        .ok_or_else(|| anyhow::anyhow!("Unknown sample rate"))?;
    let mut decoder = get_codecs().make(&params, &Default::default())?;
    let mut samples: Vec<f32> = Vec::new();
    let mut sample_buf: Option<SampleBuffer<f32>> = None;
    let mut spec = None;
    loop {
        anyhow::ensure!(!cancelled(), "Edit decode cancelled");
        let Ok(packet) = track.next_packet() else {
            break;
        };
        if packet.track_id() != id {
            continue;
        }
        let Ok(decoded) = decoder.decode(&packet) else {
            break;
        };
        let decoded_spec = *decoded.spec();
        let channels = decoded_spec.channels.count();
        anyhow::ensure!(channels > 0, "No decoded channels");
        if let Some(spec) = spec {
            anyhow::ensure!(spec == decoded_spec, "Changing stream layout");
        } else {
            spec = Some(decoded_spec);
        }
        let len = decoded.frames().max(1);
        let buf = sample_buf.get_or_insert_with(|| SampleBuffer::new(len as u64, decoded_spec));
        if buf.capacity() < len * channels {
            *buf = SampleBuffer::new(len as u64, decoded_spec);
        }
        buf.copy_interleaved_ref(decoded);
        anyhow::ensure!(
            samples.len() + len as usize * channels <= MAX_EDIT_SAMPLES,
            "Audio exceeds the edit sample capacity"
        );
        samples.extend_from_slice(buf.samples());
    }
    anyhow::ensure!(!samples.is_empty(), "No decoded samples");
    let channels = u16::try_from(spec.unwrap().channels.count())?;
    Ok(Some(AudioBuffer::from_decoded(rate, channels, samples)))
}

/// Builds a paused `Player` whose source is the edited buffer's samples
/// (#369). Speed and volume apply immediately; the caller seeks *after*
/// attaching the output, because `Player::try_seek` blocks on feedback from
/// the audio thread, which only polls sources that reached a mixer.
fn build_buffer_player(
    samples: Vec<f32>,
    sample_rate: u32,
    channels: u16,
    speed: f32,
    volume: f32,
) -> Result<(Arc<Player>, rodio::queue::SourcesQueueOutput), String> {
    use rodio::buffer::SamplesBuffer;
    use std::num::{NonZeroU16, NonZeroU32};
    let channels = NonZeroU16::new(channels.max(1)).ok_or("No audio channels".to_owned())?;
    let rate = NonZeroU32::new(sample_rate.max(1)).ok_or("Invalid sample rate".to_owned())?;
    let source = SamplesBuffer::new(channels, rate, samples);
    let (player, output) = Player::new();
    player.pause();
    player.append(source);
    player.set_speed(clamp_audio_speed(speed));
    player.set_volume(volume);
    Ok((Arc::new(player), output))
}

/// Background body of an `InPlaceFfmpeg` save (#370), now the shared save
/// flow's serializer (spec #473): the caller runs the load-baseline
/// stamp-and-fingerprint verification *before* the encode and hands the
/// same hook to the flow, which re-runs it immediately before the rename;
/// the transcode itself stages the edited samples as a private WAV,
/// transcodes through the whitelisted local FFmpeg into the same container,
/// and returns the encoded bytes for the flow's atomic publish.
fn ffmpeg_transcode(
    format: &str,
    edited_wav: &[u8],
    verify: &(impl Fn() -> Result<(), SaveFailure> + ?Sized),
) -> Result<Vec<u8>, SaveFailure> {
    verify()?;
    let stage =
        Stage::new(&std::env::temp_dir()).map_err(|e| SaveFailure::failed(e.to_string()))?;
    let input = stage
        .write("edited.wav", edited_wav)
        .map_err(|e| SaveFailure::failed(e.to_string()))?;
    let job = Conversion {
        target: ffmpeg_target(format),
        stream: 0,
        solo: None,
        range_ms: None,
    };
    let staged = job
        .execute(&input, &stage, &|| false)
        .map_err(|e| SaveFailure::failed(e.to_string()))?;
    let bytes = fs::read(&staged).map_err(|e| SaveFailure::failed(e.to_string()))?;
    drop(stage);
    if bytes.len() as u64 > MAX_EDIT_BYTES {
        return Err(SaveFailure::failed(
            "Encoded output exceeds the 128 MiB limit",
        ));
    }
    Ok(bytes)
}

/// The FFmpeg container each in-place format saves into (#370). Only formats
/// `classify_edit` admitted as `InPlaceFfmpeg` reach this.
fn ffmpeg_target(format: &str) -> Target {
    match format {
        "FLAC" => Target::Flac,
        "MP3" => Target::Mp3,
        "M4A" => Target::Aac,
        "OPUS" => Target::Opus,
        "OGG" => Target::Vorbis,
        "AIFF" => Target::Aiff,
        "CAF" => Target::Caf,
        _ => Target::Flac,
    }
}

/// The bare reason behind a failed save. The audio status line adds its own
/// "Save failed · ", so the flow's I/O prefix must not repeat it.
fn save_failure_reason(failure: SaveFailure) -> String {
    let message = failure.message();
    match message.strip_prefix("Save failed: ") {
        Some(reason) => reason.to_owned(),
        None => message,
    }
}

/// The load-baseline re-verification both in-place save paths ride the
/// flow's pre-rename hook (spec #473): the load-time `Stamp` must hold and
/// the full-content fingerprint must match — so an interior rewrite with a
/// stable mtime and size is still refused. Format-neutral: the WAV-only
/// `editable_info` gate belongs to the native save. Returns the hook the
/// `SavePlan` carries.
fn baseline_reverify(
    path: &Path,
    expected: (Stamp, u64),
    mismatch: &'static str,
) -> std::sync::Arc<dyn Fn() -> Result<(), SaveFailure> + Send + Sync> {
    let path = path.to_path_buf();
    std::sync::Arc::new(move || {
        crate::file_watch::check_save_conflict(&path, Some(expected.0))
            .map_err(SaveFailure::Conflict)?;
        if fingerprint(&read_edit_bytes(&path).map_err(|e| SaveFailure::failed(e.to_string()))?)
            != expected.1
        {
            return Err(SaveFailure::Conflict(mismatch.into()));
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small mono 16-bit PCM WAV with varied samples, so peak/rms/spectrum
    /// all carry real values.
    fn write_test_wav(path: &std::path::Path, frames: usize) {
        use std::io::Write as _;
        let mut out = std::io::BufWriter::new(fs::File::create(path).unwrap());
        out.write_all(b"RIFF").unwrap();
        out.write_all(&((36 + frames * 2) as u32).to_le_bytes())
            .unwrap();
        out.write_all(b"WAVEfmt ").unwrap();
        out.write_all(&16u32.to_le_bytes()).unwrap();
        out.write_all(&1u16.to_le_bytes()).unwrap(); // PCM
        out.write_all(&1u16.to_le_bytes()).unwrap(); // mono
        out.write_all(&8000u32.to_le_bytes()).unwrap();
        out.write_all(&16000u32.to_le_bytes()).unwrap();
        out.write_all(&2u16.to_le_bytes()).unwrap();
        out.write_all(&16u16.to_le_bytes()).unwrap();
        out.write_all(b"data").unwrap();
        out.write_all(&(frames as u32 * 2).to_le_bytes()).unwrap();
        for frame in 0..frames {
            let sample: i16 = match frame % 7 {
                0 => 20_000,
                1 => -32_767,
                2 => 0,
                3 => 123,
                4 => -456,
                5 => 32_767,
                _ => ((frame % 13) as i16 - 6) * 1_000,
            };
            out.write_all(&sample.to_le_bytes()).unwrap();
        }
        out.flush().unwrap();
    }

    #[test]
    fn pcm_shortcut_decodes_identically_to_the_symphonia_decoder() {
        let dir = std::env::temp_dir().join(format!("omni-audio-peaks-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("peaks.wav");
        // Past one spectrum window so bucket changes and window flushes run.
        write_test_wav(&path, 512);
        let active = Arc::new(AtomicU64::new(1));
        let shortcut = decode_peaks(&path, 1, &active).expect("shortcut peaks");
        let decoded = decode_peaks_via_decoder(&path, 1, &active).expect("decoder peaks");
        assert_eq!(shortcut.coverage, decoded.coverage);
        assert_eq!(shortcut.peak, decoded.peak);
        assert_eq!(shortcut.rms, decoded.rms, "same accumulation order");
        assert_eq!(shortcut.clipped, decoded.clipped);
        assert_eq!(shortcut.peaks.len(), decoded.peaks.len());
        assert_eq!(shortcut.channels.len(), decoded.channels.len());
        for (index, (a, b)) in shortcut
            .peaks
            .iter()
            .zip(&decoded.peaks)
            .chain(shortcut.channels[0].iter().zip(&decoded.channels[0]))
            .enumerate()
        {
            assert_eq!(a, b, "peak lane sample {index}");
        }
        assert_eq!(shortcut.spectrum, decoded.spectrum, "spectrum buckets");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn wav_saves_publish_through_the_shared_flow_and_leave_no_debris() {
        let dir = std::env::temp_dir().join(format!("omni-audio-tmp-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("clip.wav");
        let baseline = (Stamp::read(&path), fingerprint(b""));
        let verify = baseline_reverify(
            &path,
            baseline,
            "WAV changed on disk. Export a copy to keep both versions.",
        );
        // Baseline (0, empty) vs a missing file: the stamp guard refuses
        // before any temp file exists.
        assert!(
            crate::save_flow::publish_bytes(
                &path,
                b"first".to_vec(),
                Some(baseline.0),
                Some(&*verify)
            )
            .is_err()
        );
        assert!(!path.exists());
        assert!(
            !dir.read_dir().unwrap().any(|entry| entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains(".tmp")),
            "a refused save must not leave temp debris"
        );
        fs::write(&path, &rising_sine_wav_bytes()).unwrap();
        let original = fs::read(&path).unwrap();
        let baseline = (Stamp::read(&path), fingerprint(&original));
        let verify = baseline_reverify(
            &path,
            baseline,
            "WAV changed on disk. Export a copy to keep both versions.",
        );
        // A real WAV publishes byte-exactly through the flow.
        crate::save_flow::publish_bytes(&path, original.clone(), Some(baseline.0), Some(&*verify))
            .unwrap();
        assert_eq!(fs::read(&path).unwrap(), original);
        let leftovers = fs::read_dir(&dir).unwrap().count();
        assert_eq!(leftovers, 1, "temp files must not outlive the save");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn ffmpeg_targets_map_every_in_place_format() {
        for (format, target) in [
            ("FLAC", Target::Flac),
            ("MP3", Target::Mp3),
            ("M4A", Target::Aac),
            ("OPUS", Target::Opus),
            ("OGG", Target::Vorbis),
            ("AIFF", Target::Aiff),
            ("CAF", Target::Caf),
        ] {
            assert_eq!(ffmpeg_target(format), target);
        }
    }

    #[test]
    fn save_failure_reasons_never_repeat_the_status_prefix() {
        assert_eq!(
            save_failure_reason(SaveFailure::io("disk full")),
            "disk full"
        );
        assert_eq!(
            save_failure_reason(SaveFailure::Conflict("changed on disk".into())),
            "changed on disk"
        );
    }

    /// The shared re-verification runs for FLAC, MP3 and the other
    /// transcoded formats too, so it must not demand a WAV container.
    #[test]
    fn baseline_reverify_accepts_unchanged_non_wav_files() {
        let dir = Stage::new(&std::env::temp_dir()).unwrap();
        let path = dir.write("tone.flac", b"fLaC not a RIFF file").unwrap();
        let baseline = (Stamp::read(&path), fingerprint(b"fLaC not a RIFF file"));
        let verify = baseline_reverify(&path, baseline, "changed on disk");
        assert!(verify().is_ok());
        fs::write(&path, b"fLaC external change").unwrap();
        assert!(matches!(verify(), Err(SaveFailure::Conflict(_))));
    }

    #[test]
    #[ignore = "requires FFmpeg with the FLAC encoder"]
    fn ffmpeg_transcode_serializer_round_trips_edits_and_rejects_external_changes() {
        let dir = Stage::new(&std::env::temp_dir()).unwrap();
        let wav = dir.write("tone.wav", &rising_sine_wav_bytes()).unwrap();
        let flac = dir.write("tone.flac", &[]).unwrap();
        let status = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-i"])
            .arg(&wav)
            .arg(&flac)
            .status()
            .expect("ffmpeg present");
        assert!(status.success());
        let original = fs::read(&flac).unwrap();
        let baseline = (Stamp::read(&flac), fingerprint(&original));
        let edited_wav = {
            let mut buf = AudioBuffer::decode_wav_pcm16(&rising_sine_wav_bytes()).unwrap();
            assert!(buf.normalize(0, buf.frame_count()));
            buf.encode_wav_pcm16().unwrap()
        };

        // A concurrent external change after load is rejected by the
        // serializer's pre-encode verification, never overwritten.
        fs::write(&flac, b"external edit").unwrap();
        let verify = baseline_reverify(
            &flac,
            baseline,
            "File changed on disk. Export a copy to keep both versions.",
        );
        let err = ffmpeg_transcode("FLAC", &edited_wav, verify.as_ref()).unwrap_err();
        let message = err.message();
        assert!(message.contains("changed on disk"), "{message}");
        assert_eq!(fs::read(&flac).unwrap(), b"external edit");
        fs::write(&flac, &original).unwrap();
        // Restoring the bytes still moves the Stamp's mtime; the view would
        // have reloaded a fresh baseline in this situation.
        let restored = (Stamp::read(&flac), fingerprint(&original));
        let verify = baseline_reverify(
            &flac,
            restored,
            "File changed on disk. Export a copy to keep both versions.",
        );

        // A clean save publishes the edited, FLAC-encoded samples atomically
        // through the flow: the serializer transcodes, the flow re-runs the
        // verification immediately before the rename.
        let bytes = ffmpeg_transcode("FLAC", &edited_wav, verify.as_ref()).unwrap();
        let (stamp, published) =
            crate::save_flow::publish_bytes(&flac, bytes, Some(restored.0), Some(&*verify))
                .unwrap();
        let written = fs::read(&flac).unwrap();
        assert_ne!(written, original, "the edited samples were saved");
        assert!(
            written.starts_with(b"fLaC"),
            "output stays in the container"
        );
        assert_eq!(&*published, &written[..]);
        assert_eq!(stamp.len, written.len() as u64);
        drop(dir);
    }

    #[test]
    fn built_in_decoder_clips_pcm16_and_obeys_cancellation() {
        let stage = Stage::new(&std::env::temp_dir()).unwrap();
        let input = stage.write("sine.wav", &rising_sine_wav_bytes()).unwrap();
        let wav = native_wav_copy(&input, Some((0, 100)), &|| false).unwrap();
        let clip = AudioBuffer::decode_wav_pcm16(&wav).unwrap();
        assert_eq!(clip.frame_count(), 4410);
        assert!(native_wav_copy(&input, None, &|| true).is_err());
    }

    #[test]
    fn audio_edit_guard_rejects_mislabeled_and_read_only_inputs() {
        let dir = Stage::new(&std::env::temp_dir()).unwrap();
        let wrong = dir.write("bad.wav", b"ID3 invalid bytes").unwrap();
        assert!(load_edit(&wrong, None).is_err());
        let file = dir.write("audio.mp3", &rising_sine_wav_bytes()).unwrap();
        assert!(load_edit(&file, None).is_ok(), "actual WAV content matters");
        let mut permissions = fs::metadata(&file).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&file, permissions).unwrap();
        assert!(load_edit(&file, None).is_err());
    }

    #[test]
    fn load_edit_accepts_every_supported_wav_encoding() {
        let dir = Stage::new(&std::env::temp_dir()).unwrap();
        let wav = |encoding: u16, bits: u16, data: &[u8]| {
            let align = bits / 8;
            let mut bytes = Vec::new();
            bytes.extend_from_slice(b"RIFF\0\0\0\0WAVEfmt ");
            bytes.extend_from_slice(&16u32.to_le_bytes());
            bytes.extend_from_slice(&encoding.to_le_bytes());
            bytes.extend_from_slice(&1u16.to_le_bytes());
            bytes.extend_from_slice(&8000u32.to_le_bytes());
            bytes.extend_from_slice(&(8000u32 * u32::from(align)).to_le_bytes());
            bytes.extend_from_slice(&(align as u16).to_le_bytes());
            bytes.extend_from_slice(&bits.to_le_bytes());
            bytes.extend_from_slice(b"data");
            bytes.extend_from_slice(&(data.len() as u32).to_le_bytes());
            bytes.extend_from_slice(data);
            if data.len() % 2 == 1 {
                bytes.push(0); // RIFF pad byte
            }
            bytes.extend_from_slice(b"cue \x1c\0\0\0\x01\0\0\0");
            bytes.extend_from_slice(&[0; 24]);
            let size = (bytes.len() - 8) as u32;
            bytes[4..8].copy_from_slice(&size.to_le_bytes());
            bytes
        };
        for (encoding, bits, data) in [
            (1u16, 8u16, &[128u8, 200, 55][..]),
            (1, 16, &(-8192i16).to_le_bytes()),
            (1, 24, &[0x00, 0x00, 0x80]),
            (1, 32, &(1i32 << 30).to_le_bytes()),
            (3, 32, &0.5f32.to_le_bytes()),
        ] {
            let path = dir
                .write(
                    &format!("enc-{encoding}-{bits}.wav"),
                    &wav(encoding, bits, data),
                )
                .unwrap();
            let (mut buffer, _) = load_edit(&path, None).unwrap();
            assert_eq!(buffer.encoding(), encoding, "{encoding}/{bits}");
            assert_eq!(buffer.bits(), bits);
            assert!(!buffer.is_dirty());
            // Normalize survives and the encoded WAV keeps the original format
            // (prefix header and trailing cue chunk byte-identical lengths).
            let frames = buffer.frame_count();
            assert!(buffer.normalize(0, frames));
            let bytes = buffer.encode_wav_pcm16().unwrap();
            let expected_len = wav(encoding, bits, data).len();
            assert_eq!(bytes.len(), expected_len);
            assert_eq!(&bytes[..40], &wav(encoding, bits, data)[..40]);
            let re = AudioBuffer::decode_wav_pcm16(&bytes).unwrap();
            assert_eq!((re.encoding(), re.bits()), (encoding, bits));
        }
    }

    #[test]
    fn poll_does_not_authorize_saving_over_external_changes() {
        let dir = Stage::new(&std::env::temp_dir()).unwrap();
        let mut original = rising_sine_wav_bytes();
        let path = dir.write("edit.wav", &original).unwrap();
        let (mut buffer, baseline) = load_edit(&path, None).unwrap();
        assert!(buffer.fade(0, 100, true));
        original[10000] ^= 1;
        fs::write(&path, &original).unwrap();
        let mut watch = crate::file_watch::FileWatch::for_path(path.clone());
        watch.observe(Stamp::read(&path));
        let encoded = buffer.encode_wav_pcm16().unwrap();
        let verify = baseline_reverify(
            &path,
            baseline,
            "WAV changed on disk. Export a copy to keep both versions.",
        );
        assert!(
            crate::save_flow::publish_bytes(
                &path,
                encoded.clone(),
                Some(baseline.0),
                Some(&*verify)
            )
            .is_err()
        );
        // Even a matching mtime and head/tail fingerprint cannot hide an interior change.
        let same_metadata = (Stamp::read(&path), baseline.1);
        let verify = baseline_reverify(
            &path,
            same_metadata,
            "WAV changed on disk. Export a copy to keep both versions.",
        );
        assert!(
            crate::save_flow::publish_bytes(&path, encoded, Some(same_metadata.0), Some(&*verify))
                .is_err()
        );
        assert_eq!(fs::read(&path).unwrap(), original);
        assert!(buffer.is_dirty());
    }

    #[test]
    fn chapter_loop_uses_the_next_distinct_cue_and_clamps_to_end() {
        let range = |position| chapter_range([100, 300, 100, 200].into_iter(), position, 350);
        assert_eq!(range(99), None);
        assert_eq!(range(100), Some((100, 200)));
        assert_eq!(range(299), Some((200, 300)));
        assert_eq!(range(300), Some((300, 350)));
    }

    #[test]
    fn short_audio_bitrate_and_partial_waveform_labels_are_honest() {
        assert_eq!(bitrate(8000, 500), Some(128));
        assert_eq!(bitrate(24000, 1500), Some(128));
        assert_eq!(bitrate(u64::MAX, 1), Some(u32::MAX));
        assert_eq!(bitrate(0, 0), None);
        assert!(coverage_label(0.99999).contains("tail unavailable"));
        assert_eq!(coverage_label(1.), "Complete");
        let tone = (0..64)
            .map(|i| (std::f32::consts::TAU * i as f32 * 4. / 64.).sin())
            .collect::<Vec<_>>();
        let bands = spectrum(&tone);
        assert!(bands[3] > bands[1] && bands[3] > bands[6]);
    }

    #[test]
    fn seek_steps_clamp_to_known_duration() {
        assert_eq!(step_position(30_000, -5_000, 120_000), 25_000);
        assert_eq!(step_position(3_000, -5_000, 120_000), 0);
        assert_eq!(step_position(118_000, 5_000, 120_000), 120_000);
        // Unknown duration (0) still clamps the lower bound and allows stepping.
        assert_eq!(step_position(10_000, 5_000, 0), 15_000);
        assert_eq!(step_position(3_000, -5_000, 0), 0);
    }

    #[test]
    fn display_labels_match_transport_conventions() {
        assert_eq!(speed_label(1.0), "1×");
        assert_eq!(speed_label(0.5), "0.5×");
        assert_eq!(speed_label(1.25), "1.25×");
        assert_eq!(speed_label(2.0), "2×");
        assert_eq!(speed_label(f32::NAN), "1×");
        assert_eq!(volume_label(1.0), "100%");
        assert_eq!(volume_label(0.35), "35%");
        assert_eq!(volume_label(1.5), "100%");
        // Volume cycling walks VOLUME_STEPS down and wraps mute → full.
        assert_eq!(next_volume(1.0), 0.7);
        assert_eq!(next_volume(0.7), 0.4);
        assert_eq!(next_volume(0.0), 1.0);
        // Non-step values snap to the first step at-or-below before stepping.
        assert_eq!(next_volume(0.35), 0.0);
        assert_eq!(next_volume(2.0), 0.7);
        assert_eq!(sample_rate_label(Some(44_100)), Some("44.1 kHz".to_owned()));
        assert_eq!(sample_rate_label(Some(48_000)), Some("48.0 kHz".to_owned()));
        assert_eq!(sample_rate_label(None), None);
        assert_eq!(channels_label(Some(1)), Some("Mono".to_owned()));
        assert_eq!(channels_label(Some(2)), Some("Stereo".to_owned()));
        assert_eq!(channels_label(Some(6)), Some("6 channels".to_owned()));
        assert_eq!(channels_label(None), None);
        assert_eq!(bitrate_label(Some(192)), Some("≈192 kbps".to_owned()));
        assert_eq!(bitrate_label(None), None);
        assert_eq!(
            codec_label(CODEC_TYPE_PCM_S16LE, Some(16)),
            "PCM 16-bit".to_owned()
        );
        assert_eq!(codec_label(CODEC_TYPE_MP3, None), "MP3".to_owned());
        assert_eq!(codec_label(CODEC_TYPE_AAC, None), "AAC".to_owned());
        assert_eq!(codec_label(CODEC_TYPE_FLAC, None), "FLAC".to_owned());
        assert_eq!(codec_label(CODEC_TYPE_VORBIS, None), "Vorbis".to_owned());
        assert_eq!(codec_label(CODEC_TYPE_OPUS, None), "Opus".to_owned());
    }

    #[test]
    fn waveform_bars_downsample_preserving_loudest_peak() {
        let peaks = vec![0.1, 0.5, 0.2, 0.9, 0.3, 0.4];
        // Two visible bars cover 3 buckets each; each bar shows its loudest peak.
        assert_eq!(visible_bar_peaks(&peaks, 2), vec![0.5, 0.9]);
        assert_eq!(visible_bar_peaks(&peaks, 6), peaks);
        // More bars than buckets: every bar still draws from a real bucket.
        let fine = visible_bar_peaks(&peaks, 12);
        assert_eq!(fine.len(), 12);
        assert!(fine.iter().all(|p| peaks.contains(p)));
        assert!(visible_bar_peaks(&[], 4).is_empty());
        assert!(visible_bar_peaks(&peaks, 0).is_empty());
    }

    /// Minimal 16-bit mono PCM WAV (RIFF) with a rising-amplitude 440 Hz sine.
    fn rising_sine_wav_bytes() -> Vec<u8> {
        const SAMPLE_RATE: u32 = 44100;
        const SECONDS: u32 = 1;
        let sample_count = (SAMPLE_RATE * SECONDS) as usize;
        let mut data = Vec::with_capacity(sample_count * 2);
        for i in 0..sample_count {
            let t = i as f64 / SAMPLE_RATE as f64;
            let amp = 0.1 + 0.85 * (t / SECONDS as f64);
            let v = (amp * i16::MAX as f64 * (2.0 * std::f64::consts::PI * 440.0 * t).sin()) as i16;
            data.extend_from_slice(&v.to_le_bytes());
        }
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&((36 + data.len()) as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16_u32.to_le_bytes());
        wav.extend_from_slice(&1_u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&1_u16.to_le_bytes()); // mono
        wav.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
        wav.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes()); // byte rate
        wav.extend_from_slice(&2_u16.to_le_bytes()); // block align
        wav.extend_from_slice(&16_u16.to_le_bytes()); // bits per sample
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(data.len() as u32).to_le_bytes());
        wav.extend_from_slice(&data);
        wav
    }

    #[test]
    fn waveform_peaks_stream_decode_normalize_and_bucket() {
        let dir = std::env::temp_dir().join(format!("omni-audio-peaks-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rising.wav");
        fs::write(&path, rising_sine_wav_bytes()).unwrap();

        let active = Arc::new(AtomicU64::new(1));
        let wave = decode_peaks(&path, 1, &active).expect("peaks task not cancelled");
        assert_eq!(wave.coverage, 1.);
        assert!(wave.peak > 0.9 && wave.rms > 0.);
        assert_eq!(wave.channels.len(), 1);
        let peaks = wave.peaks;
        assert_eq!(peaks.len(), WAVEFORM_BUCKETS);
        let max = peaks.iter().fold(0.0_f32, |m, &p| m.max(p));
        assert!(
            (max - 1.0).abs() < 1e-4,
            "peaks normalize to 0..=1 (max {max})"
        );
        // Rising amplitude: the final bucket is far louder than the early ones.
        assert!(
            peaks[WAVEFORM_BUCKETS - 1] > 4.0 * peaks[10],
            "late bucket {} should dominate early bucket {}",
            peaks[WAVEFORM_BUCKETS - 1],
            peaks[10]
        );

        // A bumped generation cancels the decode.
        let cancelled = decode_peaks(&path, 1, &Arc::new(AtomicU64::new(2)));
        assert!(cancelled.is_none());

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rodio_player_plays_seeks_pauses_and_speeds_when_device_present() {
        let dir = std::env::temp_dir().join(format!("omni-audio-play-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tone.wav");
        fs::write(&path, rising_sine_wav_bytes()).unwrap();

        let Ok(mixer) = ensure_output() else {
            // No audio device in this environment; the live checklist covers playback.
            return;
        };
        // Volume 0 keeps the test silent while the samples still flow.
        let decoder = open_decoder(path).expect("hand-built wav decodes");
        let (player, source) = Player::new();
        player.set_volume(0.0);
        player.pause();
        player.append(decoder);
        mixer.add(source);

        // Playing advances the tracked position (drives the 200ms UI ticker).
        player.play();
        std::thread::sleep(Duration::from_millis(400));
        assert!(!player.empty());
        assert!(
            player.get_pos() >= Duration::from_millis(100),
            "position should advance while playing, got {:?}",
            player.get_pos()
        );

        // Pausing freezes the position. The pause flag applies on the audio
        // thread within one ~5ms poll, so let it land before reading.
        player.pause();
        std::thread::sleep(Duration::from_millis(50));
        let frozen = player.get_pos();
        std::thread::sleep(Duration::from_millis(250));
        assert_eq!(player.get_pos(), frozen, "position freezes while paused");

        // Seeking while paused applies on the audio thread and updates get_pos.
        player
            .try_seek(Duration::from_millis(200))
            .expect("wav seeks");
        assert_eq!(player.get_pos(), Duration::from_millis(200));

        // At 2×, get_pos stays in wall-clock/progress space while the file
        // position is progress × speed; seeks take file space divided by speed.
        player.set_speed(2.0);
        player
            .try_seek(file_to_progress_ms(200, 2.0))
            .expect("wav seeks at 2x");
        assert_eq!(player.get_pos(), Duration::from_millis(100));
        player.play();
        std::thread::sleep(Duration::from_millis(300));
        let progress = player.get_pos();
        let file_ms = progress_to_file_ms(progress, 2.0);
        assert!(
            file_ms >= 500,
            "2x speed should cover ~600ms of file audio over 300ms wall time, \
             progress {progress:?} -> file {file_ms}ms"
        );

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn load_edit_source_keeps_wavs_in_place_and_decodes_readonly_files_to_memory() {
        let dir = Stage::new(&std::env::temp_dir()).unwrap();
        let wav = dir.write("in-place.wav", &rising_sine_wav_bytes()).unwrap();
        // A writable PCM WAV keeps its in-place save baseline.
        match load_edit_source(&wav, None, &|| false).unwrap() {
            EditLoad::InPlace(buf, baseline) => {
                assert!(!buf.is_dirty());
                assert_eq!(buf.revision(), 1);
                assert_eq!(baseline.0.len, wav.metadata().unwrap().len());
            }
            _ => panic!("expected in-place load"),
        }
        // A read-only file of identical PCM content decodes into a memory
        // copy instead of refusing to edit (#369).
        let readonly = dir.write("readonly.wav", &rising_sine_wav_bytes()).unwrap();
        let mut permissions = fs::metadata(&readonly).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&readonly, permissions).unwrap();
        match load_edit_source(&readonly, None, &|| false).unwrap() {
            EditLoad::Memory(mut buf, baseline) => {
                assert_eq!(buf.revision(), 1);
                assert_eq!(buf.frame_count(), 44100);
                assert!(!buf.fixed_timeline(), "decoded copies get a free timeline");
                // Every edit operation works on the decoded copy.
                assert!(buf.normalize(0, buf.frame_count()));
                assert!(buf.cut(0, 100));
                assert!(buf.undo());
                assert!(buf.redo());
                // #370: memory copies carry a save baseline so FFmpeg
                // in-place saves can reject external writes.
                let (stamp, hash) = baseline.expect("read-only file carries a baseline");
                assert_eq!(stamp.len, readonly.metadata().unwrap().len());
                assert_eq!(fingerprint(&read_edit_bytes(&readonly).unwrap()), hash);
            }
            _ => panic!("expected memory load"),
        }
        // Cancellation aborts the decode without inventing a buffer.
        assert!(load_edit_source(&readonly, None, &|| true).is_err());
        drop(dir);
    }

    #[test]
    fn rodio_player_plays_from_edit_buffer_samples_when_device_present() {
        let samples: Vec<f32> = (0..44100)
            .map(|i| {
                let t = i as f32 / 44100.;
                0.9 * (t / 1.).max(0.05) * (2. * std::f32::consts::PI * 440. * t).sin()
            })
            .collect();
        let Ok(mixer) = ensure_output() else {
            // No audio device in this environment; the live checklist covers playback.
            return;
        };
        let (player, source) =
            build_buffer_player(samples, 44100, 1, 1.0, 0.0).expect("buffer player builds");
        mixer.add(source);
        assert!(player.is_paused(), "built players start paused");
        assert_eq!(player.get_pos(), Duration::from_millis(0));

        player.play();
        std::thread::sleep(Duration::from_millis(300));
        assert!(!player.empty());
        assert!(player.get_pos() >= Duration::from_millis(100));

        // Seeking lands exactly, since SamplesBuffer seeks by sample index.
        player.pause();
        std::thread::sleep(Duration::from_millis(50));
        player
            .try_seek(Duration::from_millis(200))
            .expect("buffer seeks");
        assert_eq!(player.get_pos(), Duration::from_millis(200));

        // Speed stays in progress space: at 2×, a 200ms file target reads back 100ms.
        player.set_speed(2.0);
        player
            .try_seek(file_to_progress_ms(200, 2.0))
            .expect("buffer seeks at 2x");
        assert_eq!(player.get_pos(), Duration::from_millis(100));
    }

    #[test]
    #[ignore = "requires FFmpeg to encode an AIFF fixture"]
    fn load_edit_source_decodes_aiff_through_the_ffmpeg_fallback() {
        let dir = Stage::new(&std::env::temp_dir()).unwrap();
        let wav = dir.write("tone.wav", &rising_sine_wav_bytes()).unwrap();
        let aiff = dir.write("tone.aiff", &[]).unwrap();
        let status = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-i"])
            .arg(&wav)
            .arg(&aiff)
            .status()
            .expect("ffmpeg present");
        assert!(status.success());
        match load_edit_source(&aiff, None, &|| false).unwrap() {
            EditLoad::Memory(mut buf, baseline) => {
                assert_eq!(buf.frame_count(), 44100);
                assert!(buf.normalize(0, buf.frame_count()));
                assert!(baseline.is_some(), "AIFF copies carry a save baseline");
            }
            _ => panic!("expected memory load"),
        }
        drop(dir);
    }

    #[test]
    fn probe_reports_clean_errors_for_missing_and_empty_files() {
        let dir = std::env::temp_dir().join(format!("omni-audio-probe-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();

        let missing = probe_audio(&dir.join("missing.mp3"));
        assert!(missing.result.is_err());

        let empty = dir.join("empty.wav");
        fs::write(&empty, b"").unwrap();
        let outcome = probe_audio(&empty);
        assert_eq!(outcome.result.err().as_deref(), Some("File is empty"));

        let corrupt = dir.join("corrupt.flac");
        fs::write(&corrupt, b"fLaC not-really").unwrap();
        let outcome = probe_audio(&corrupt);
        assert!(outcome.result.is_err());

        fs::remove_dir_all(dir).unwrap();
    }

    fn gating(
        selection_active: bool,
        loop_active: bool,
        markers: bool,
        multi_stream: bool,
        multi_channel: bool,
        artwork: bool,
        exporting: bool,
        spectrum: bool,
    ) -> ControlGating {
        ControlGating {
            selection_active,
            loop_active,
            markers,
            multi_stream,
            multi_channel,
            artwork,
            exporting,
            spectrum,
        }
    }

    /// Every visible button carries the registered command the ticket pins:
    /// membership is per group, in the spec's order, one group per button.
    #[test]
    fn control_groups_pin_play_mode_membership_and_ordering() {
        let state = gating(true, true, true, true, true, true, true, true);
        let groups = control_groups(state);
        let names = |g: &ControlGroup| -> Vec<(&'static str, AudioCommand)> {
            g.controls
                .iter()
                .filter(|c| c.visible)
                .map(|c| (c.label, c.command))
                .collect()
        };
        assert_eq!(
            groups.iter().map(|g| (g.title, g.kind)).collect::<Vec<_>>(),
            vec![
                ("Selection", ControlGroupKind::Selection),
                ("Playback", ControlGroupKind::Playback),
                ("File", ControlGroupKind::File),
            ]
        );
        assert_eq!(
            names(&groups[0]),
            vec![
                ("Clear loop", AudioCommand::SetLoop),
                ("Clear selection", AudioCommand::ClearSelection),
                ("Add marker", AudioCommand::AddMarker),
                ("Next marker", AudioCommand::NextMarker),
                ("Loop chapter", AudioCommand::LoopChapter),
            ]
        );
        assert_eq!(
            names(&groups[1]),
            vec![
                ("Next stream", AudioCommand::NextTrack),
                ("Cycle solo", AudioCommand::NextChannel),
                ("Waveform", AudioCommand::ToggleSpectrum),
            ]
        );
        assert_eq!(
            names(&groups[2]),
            vec![
                ("Edit a WAV Copy", AudioCommand::EditWavCopy),
                ("Cancel export", AudioCommand::CancelExport),
            ]
        );
        // The transport pill belongs to no group.
        assert!(
            groups
                .iter()
                .flat_map(|g| g.controls.iter())
                .all(|c| c.command != AudioCommand::PlayPause)
        );
    }

    #[test]
    fn control_groups_resolve_conditional_entries_and_state_labels() {
        // Nothing is gated in: only the always-visible buttons survive.
        let bare = control_groups(ControlGating::default());
        let visible: Vec<&str> = bare
            .iter()
            .flat_map(|g| g.controls.iter())
            .filter(|c| c.visible)
            .map(|c| c.label)
            .collect();
        assert_eq!(
            visible,
            vec!["Set A", "Add marker", "Spectrogram", "Edit a WAV Copy"]
        );
        // Marker buttons need markers; streams and solo need the media to
        // offer them; cancel needs an export.
        let needs_media: Vec<&str> = bare
            .iter()
            .flat_map(|g| g.controls.iter())
            .filter(|c| !c.visible)
            .map(|c| c.label)
            .collect();
        assert_eq!(
            needs_media,
            vec![
                "Clear selection",
                "Next marker",
                "Loop chapter",
                "Next stream",
                "Cycle solo",
                "Cancel export",
            ]
        );

        // State labels resolve from the same live flags the flat rows used:
        // loop state and spectrogram toggle.
        let set_b = control_groups(gating(
            true, false, false, false, false, false, false, false,
        ));
        assert_eq!(set_b[0].controls[0].label, "Set B");
        assert!(set_b[0].controls[0].visible);

        let spectrum_on = control_groups(gating(
            false, false, false, false, false, false, false, true,
        ));
        let playback = &spectrum_on[1];
        assert_eq!(playback.controls[2].label, "Waveform");
        assert_eq!(playback.controls[2].command, AudioCommand::ToggleSpectrum);
    }
}

#[cfg(test)]
mod perf;
