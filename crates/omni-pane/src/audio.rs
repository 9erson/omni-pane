use super::{Command, name};
use gpui::{
    Animation, AnimationExt, AnyElement, App, Bounds, Context, FocusHandle, Focusable, MouseButton,
    MouseDownEvent, MouseMoveEvent, Pixels, Render, Task, Timer, Window, canvas, div,
    ease_out_quint, fill, prelude::*, px, quad,
};
use gpui_component::{
    ActiveTheme, Sizable,
    button::Button,
    menu::{ContextMenuExt, PopupMenu, PopupMenuItem},
};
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
    io::Write,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime},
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

type FileStamp = Option<(SystemTime, u64)>;

fn shared_stamp(stamp: FileStamp) -> crate::file_watch::Stamp {
    crate::file_watch::Stamp::from_tuple(stamp)
}

// ---- Shared audio output engine -------------------------------------------

/// One lazily opened OS output stream shared by every open audio tab (mirrors
/// pdf.rs's shared engine). Per-tab `Player`s attach to its `Mixer`; the sink
/// stays alive for the whole process so later tabs avoid device re-open races.
static OUTPUT: Mutex<Option<Arc<MixerDeviceSink>>> = Mutex::new(None);

fn ensure_output() -> Result<Mixer, String> {
    let mut guard = OUTPUT
        .lock()
        .map_err(|_| "Audio output lock poisoned".to_owned())?;
    if let Some(sink) = guard.as_ref() {
        return Ok(sink.mixer().clone());
    }
    let sink =
        DeviceSinkBuilder::open_default_sink().map_err(|_| AUDIO_OUTPUT_UNAVAILABLE.to_owned())?;
    let mixer = sink.mixer().clone();
    *guard = Some(Arc::new(sink));
    Ok(mixer)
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
}

struct ProbeOutcome {
    stamp: FileStamp,
    file_size: u64,
    result: Result<AudioMeta, String>,
}

fn short_io_error(err: &std::io::Error) -> String {
    crate::file_watch::short_error(&err.to_string(), "Unable to read audio")
}

fn format_symphonia_error(err: &SymphoniaError) -> String {
    match err {
        SymphoniaError::IoError(io) => short_io_error(io),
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

fn probe_audio(path: &Path) -> ProbeOutcome {
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(err) => {
            return ProbeOutcome {
                stamp: None,
                file_size: 0,
                result: Err(short_io_error(&err)),
            };
        }
    };
    if !meta.is_file() {
        return ProbeOutcome {
            stamp: None,
            file_size: 0,
            result: Err("Not a regular file".to_owned()),
        };
    }
    let file_size = meta.len();
    let stamp = meta.modified().ok().map(|m| (m, file_size));
    if file_size == 0 {
        return ProbeOutcome {
            stamp,
            file_size,
            result: Err("File is empty".to_owned()),
        };
    }

    match open_track(path) {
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
            let bitrate_kbps = if duration_ms > 0 {
                let seconds = (duration_ms / 1000).max(1);
                Some(
                    (((file_size * 8) / seconds) / 1000)
                        .max(1)
                        .min(u32::MAX as u64) as u32,
                )
            } else {
                None
            };
            ProbeOutcome {
                stamp,
                file_size,
                result: Ok(AudioMeta {
                    duration_ms,
                    codec: Some(codec_label(params.codec, params.bits_per_sample)),
                    sample_rate: params.sample_rate,
                    channels: params.channels.map(|c| c.count() as u32),
                    bitrate_kbps,
                }),
            }
        }
        Err(reason) => ProbeOutcome {
            stamp,
            file_size,
            result: Err(reason),
        },
    }
}

/// Opens the file with symphonia's probe and returns the demuxing format reader
/// plus the default audio track's codec parameters. Reads headers only — no
/// audio data is decoded.
fn open_track(
    path: &Path,
) -> Result<
    (
        Box<dyn symphonia::core::formats::FormatReader>,
        CodecParameters,
    ),
    String,
> {
    let file = fs::File::open(path).map_err(|err| short_io_error(&err))?;
    let mss = MediaSourceStream::new(
        Box::new(file) as Box<dyn symphonia::core::io::MediaSource>,
        Default::default(),
    );
    let probed = get_probe()
        .format(
            &Hint::new(),
            mss,
            &FormatOptions {
                enable_gapless: true,
                ..Default::default()
            },
            &MetadataOptions::default(),
        )
        .map_err(|err| format_symphonia_error(&err))?;
    let track = probed
        .format
        .default_track()
        .ok_or_else(|| "No audio streams found in file".to_owned())?;
    let params = track.codec_params.clone();
    Ok((probed.format, params))
}

// ---- Waveform peaks (streaming, cancellable) -------------------------------

/// Decodes the file streaming with symphonia and accumulates min/max peaks into
/// `WAVEFORM_BUCKETS` fixed buckets. Returns `None` when cancelled by a newer
/// generation; peaks may be empty when the container reports no length or the
/// codec cannot be decoded. Decode caps at `WAVEFORM_MAX_DECODE_SECS`.
fn decode_peaks(path: &Path, expected_gen: u64, active_gen: &AtomicU64) -> Option<Vec<f32>> {
    let (mut track, params) = open_track(path).ok()?;
    let Some(frames_total) = params.n_frames else {
        return Some(Vec::new());
    };
    if frames_total == 0 {
        return Some(Vec::new());
    }
    let channels = params.channels.map(|c| c.count().max(1)).unwrap_or(1);
    let sample_rate = params.sample_rate.unwrap_or(48_000).max(1) as u64;
    let cap_frames = WAVEFORM_MAX_DECODE_SECS.saturating_mul(sample_rate);
    let mut decoder = match get_codecs().make(&params, &Default::default()) {
        Ok(decoder) => decoder,
        // Unsupported codec (e.g. Opus): no waveform, playback shows the error card.
        Err(_) => return Some(Vec::new()),
    };

    let mut peaks = vec![0.0_f32; WAVEFORM_BUCKETS];
    let samples_per_bucket = (frames_total as usize / WAVEFORM_BUCKETS).max(1);
    let mut bucket = 0usize;
    let mut next_boundary = samples_per_bucket as u64;
    let mut frame_index: u64 = 0;
    let mut sample_buf: Option<SampleBuffer<f32>> = None;

    loop {
        if active_gen.load(Ordering::Relaxed) != expected_gen {
            return None;
        }
        if frame_index >= cap_frames {
            break;
        }
        let packet = match track.next_packet() {
            Ok(packet) => packet,
            // symphonia signals EOF (and unrecoverable states) via errors.
            Err(_) => break,
        };
        let Ok(decoded) = decoder.decode(&packet) else {
            // Skip malformed packets; keep demuxing the rest of the stream.
            continue;
        };
        let spec = *decoded.spec();
        let frames = decoded.frames() as u64;
        let buf = sample_buf.get_or_insert_with(|| SampleBuffer::new(frames.max(1), spec));
        if buf.capacity() < (frames * channels.max(1) as u64) as usize {
            *buf = SampleBuffer::new(frames.max(1), spec);
        }
        buf.copy_interleaved_ref(decoded);
        for chunk in buf.samples().chunks(channels) {
            if chunk.is_empty() {
                continue;
            }
            let peak = chunk.iter().fold(0.0_f32, |m, s| m.max(s.abs()));
            if frame_index >= next_boundary && bucket + 1 < WAVEFORM_BUCKETS {
                bucket += 1;
                next_boundary += samples_per_bucket as u64;
            }
            peaks[bucket] = peaks[bucket].max(peak);
            frame_index += 1;
            if frame_index >= cap_frames {
                break;
            }
        }
    }

    let max_peak = peaks.iter().fold(0.0_f32, |m, &p| m.max(p));
    if max_peak > 1e-6 {
        for peak in &mut peaks {
            *peak /= max_peak;
        }
    }
    Some(peaks)
}

/// Downsamples fixed buckets into visible bars, taking the max of each range so
/// narrow seek bars still show the loudest peak per bar.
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

// ---- Pure display helpers --------------------------------------------------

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
    stamp: FileStamp,
    file_size: u64,
    result: Result<OpenedAudio, String>,
}

struct OpenedAudio {
    player: Arc<Player>,
    meta: AudioMeta,
}

/// Opens a fresh decoder on the background executor (used by playback restart
/// after the track ended and by seek-after-end re-arming).
fn open_decoder(path: PathBuf) -> Result<Decoder<std::io::BufReader<std::fs::File>>, String> {
    let file = fs::File::open(&path).map_err(|err| short_io_error(&err))?;
    Decoder::try_from(file).map_err(format_decoder_error)
}

pub struct AudioView {
    path: PathBuf,
    format: String,
    focus: FocusHandle,
    file_size: u64,
    meta: AudioMeta,
    probed: bool,
    watch: crate::file_watch::FileWatch,
    error: Option<String>,

    player: Option<Arc<Player>>,
    position_ms: u64,
    speed: f32,
    volume: f32,
    playing: bool,

    peaks: Option<Arc<Vec<f32>>>,
    peaks_generation: u64,
    active_peaks_gen: Arc<AtomicU64>,

    hud_visible: bool,
    hud_fade_epoch: u64,
    hud_hide_task: Option<Task<()>>,

    seek_bar_bounds: Rc<Cell<Bounds<Pixels>>>,

    editing: bool,
    edit_buffer: Option<omni_core::audio_edit::AudioBuffer>,
    edit_sel: (f32, f32),
    edit_status: Option<String>,

    /// The owning tab's dispatch path: activation-before-dispatch on this
    /// tab, so surface menus act on their own tab in background panes.
    pub(crate) workspace_run: Option<Arc<dyn Fn(Command, &mut Window, &mut App)>>,
}

impl AudioView {
    pub fn new(
        path: PathBuf,
        position_ms: u64,
        speed: f32,
        on_command: Arc<dyn Fn(Command, &mut Window, &mut App)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let format = detect_audio_format(&path).unwrap_or("Audio").to_owned();
        let watch = crate::file_watch::FileWatch::for_path(path.clone());
        let mut this = Self {
            path,
            format,
            focus: cx.focus_handle(),
            file_size: 0,
            meta: AudioMeta::default(),
            probed: false,
            watch,
            error: None,
            player: None,
            position_ms,
            speed: clamp_audio_speed(speed),
            volume: 1.0,
            playing: false,
            peaks: None,
            peaks_generation: 1,
            active_peaks_gen: Arc::new(AtomicU64::new(1)),
            hud_visible: false,
            hud_fade_epoch: 0,
            hud_hide_task: None,
            seek_bar_bounds: Rc::new(Cell::new(Bounds::default())),
            editing: false,
            edit_buffer: None,
            edit_sel: (0.0, 1.0),
            edit_status: None,
            workspace_run: Some(on_command),
        };
        cx.on_release(|this, _| {
            // Dropping the Player stops its source on the audio thread.
            this.player = None;
            this.playing = false;
        })
        .detach();
        this.reload(window, cx);
        crate::file_watch::poll_loop(window, cx);
        this.start_position_ticker(cx);
        this
    }

    pub fn set_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.path != path {
            self.path = path;
            self.watch.set_path(self.path.clone());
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

    pub(super) fn footer_edit_range(&self) -> Option<String> {
        let buffer = self.edit_buffer.as_ref().filter(|_| self.editing)?;
        let (start, end) = self.edit_frame_range();
        let rate = u64::from(buffer.sample_rate()).max(1);
        Some(format!(
            "{} ms selected · {}",
            (end - start) as u64 * 1000 / rate,
            format_audio_time(buffer.duration_ms())
        ))
    }

    pub(super) fn footer_time(&self) -> String {
        format_audio_time(self.position_ms)
    }

    pub(super) fn footer_error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn summary(&self) -> omni_core::tab_footer::TabSummary {
        let duration = (self.probed && self.error.is_none() && self.meta.duration_ms > 0)
            .then(|| format_audio_time(self.meta.duration_ms));
        let sample_rate = (self.probed && self.error.is_none())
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
        if self.probed && self.error.is_none() {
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
        if self.file_size > 0 || self.error.is_none() {
            rows.push((
                "Size".into(),
                omni_core::tab_footer::format_bytes_verbose(self.file_size),
            ));
        }
        rows
    }

    fn duration_ms(&self) -> u64 {
        self.meta.duration_ms
    }

    fn bump_peaks_generation(&mut self) -> u64 {
        self.peaks_generation += 1;
        self.active_peaks_gen
            .store(self.peaks_generation, Ordering::Relaxed);
        self.peaks_generation
    }

    /// The audio player's own command surface, matched exhaustively over
    /// its sub-enum — no wildcard fallthrough over foreign viewer verbs.
    pub fn apply_audio_command(
        &mut self,
        cmd: crate::viewer_commands::AudioCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::viewer_commands::AudioCommand;
        match cmd {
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

    fn toggle_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editing {
            if self.playing {
                self.toggle_play(window, cx);
            }
            if self.edit_buffer.is_none() {
                match fs::read(&self.path)
                    .map_err(anyhow::Error::from)
                    .and_then(|bytes| omni_core::audio_edit::AudioBuffer::decode_wav_pcm16(&bytes))
                {
                    Ok(buf) => {
                        self.edit_buffer = Some(buf);
                        self.edit_sel = (0.0, 1.0);
                        self.edit_status = Some("WAV loaded for editing".into());
                    }
                    Err(err) => {
                        self.edit_status =
                            Some(format!("Edit save supports 16-bit PCM WAV ({err})"));
                    }
                }
            }
        } else if self.is_dirty() {
            self.edit_status = Some("Unsaved WAV edits kept in memory".into());
        } else {
            self.reload(window, cx);
        }
        self.editing = !self.editing;
        cx.notify();
    }

    pub fn is_dirty(&self) -> bool {
        self.edit_buffer
            .as_ref()
            .is_some_and(omni_core::audio_edit::AudioBuffer::is_dirty)
    }

    /// True while the audio view shows its waveform edit controls
    /// (Play|Edit toolbar segment and Save button reflect this).
    pub fn is_editing(&self) -> bool {
        self.editing
    }

    fn edit_frame_range(&self) -> (usize, usize) {
        let Some(buf) = self.edit_buffer.as_ref() else {
            return (0, 0);
        };
        let frames = buf.frame_count();
        let a = ((self.edit_sel.0.clamp(0.0, 1.0)) * frames as f32).round() as usize;
        let b = ((self.edit_sel.1.clamp(0.0, 1.0)) * frames as f32).round() as usize;
        (a.min(b), a.max(b))
    }

    pub fn save_edits(&mut self, cx: &mut Context<Self>) -> gpui::Task<Result<(), String>> {
        let Some(buf) = self.edit_buffer.as_ref() else {
            let msg = "Only 16-bit PCM WAV files can be overwritten in place".to_owned();
            self.edit_status = Some(msg.clone());
            cx.notify();
            return gpui::Task::ready(Err(msg));
        };
        let path = self.path.clone();
        let expected = self.watch.loaded();
        let snapshot = buf.clone();
        let work = cx.background_executor().spawn(async move {
            crate::file_watch::check_save_conflict(&path, expected)?;
            let bytes = snapshot.encode_wav_pcm16();
            save_via_unique_temp(&path, "wav", &bytes).map_err(|err| format!("{err}"))?;
            Ok::<_, String>((crate::file_watch::Stamp::read(&path), snapshot))
        });
        cx.spawn(async move |weak, cx| {
            let result = work.await;
            let _ = weak.update(cx, |this, cx| match &result {
                Ok((stamp, snapshot)) => {
                    this.watch.observe(*stamp);
                    this.file_size = stamp.len;
                    if let Some(buf) = this.edit_buffer.as_mut()
                        && buf.samples() == snapshot.samples()
                    {
                        buf.clear_dirty();
                    }
                    this.edit_status = Some("Saved WAV".into());
                    cx.notify();
                }
                Err(err) => {
                    omni_core::observability::error(
                        "omni_pane::audio",
                        "save_error",
                        format!("Failed to save WAV: {err}"),
                        Some(serde_json::json!({ "path": this.path.display().to_string() })),
                    );
                    this.edit_status = Some(format!("Save failed: {err}"));
                    cx.notify();
                }
            });
            result.map(|_| ())
        })
    }

    fn render_edit_mode(&self, cx: &mut Context<Self>) -> AnyElement {
        let peaks: Vec<f32> = self
            .edit_buffer
            .as_ref()
            .map(|b| b.peaks(96))
            .or_else(|| {
                self.peaks
                    .as_ref()
                    .map(|p| p.iter().copied().take(96).collect())
            })
            .unwrap_or_default();
        let status = self
            .edit_status
            .clone()
            .unwrap_or_else(|| "Edit mode".into());
        let (sel_start, sel_end) = (
            self.edit_sel.0.min(self.edit_sel.1),
            self.edit_sel.0.max(self.edit_sel.1),
        );
        let bar_count = peaks.len().max(1);
        let waveform = div()
            .w_full()
            .h(px(120.))
            .px_2()
            .rounded_md()
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().muted)
            .flex()
            .items_center()
            .gap(px(2.))
            .children(peaks.into_iter().enumerate().map(|(i, amp)| {
                let frac = i as f32 / bar_count as f32;
                let selected = frac >= sel_start && frac <= sel_end;
                let h = (amp * 96.0).max(4.0);
                div().flex_1().h(px(h)).rounded_sm().bg(if selected {
                    cx.theme().accent
                } else {
                    cx.theme().muted_foreground.opacity(0.45)
                })
            }));

        let btn = |id: &'static str, label: &'static str| {
            div()
                .id(id)
                .px_2()
                .py_1()
                .rounded_sm()
                .text_size(px(12.))
                .bg(cx.theme().background)
                .border_1()
                .border_color(cx.theme().border)
                .cursor_pointer()
                .child(label)
        };

        div()
            .size_full()
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        btn("audio-cut", "Cut").on_click(cx.listener(|this, _, _, cx| {
                            let (a, b) = this.edit_frame_range();
                            if let Some(buf) = this.edit_buffer.as_mut()
                                && buf.cut(a, b)
                            {
                                this.edit_status = Some("Cut selection".into());
                                cx.notify();
                            }
                        })),
                    )
                    .child(
                        btn("audio-copy", "Copy").on_click(cx.listener(|this, _, _, cx| {
                            let (a, b) = this.edit_frame_range();
                            if let Some(buf) = this.edit_buffer.as_mut()
                                && buf.copy(a, b)
                            {
                                this.edit_status = Some("Copied selection".into());
                                cx.notify();
                            }
                        })),
                    )
                    .child(
                        btn("audio-paste", "Paste").on_click(cx.listener(|this, _, _, cx| {
                            let (a, _) = this.edit_frame_range();
                            if let Some(buf) = this.edit_buffer.as_mut()
                                && buf.paste(a)
                            {
                                this.edit_status = Some("Pasted".into());
                                cx.notify();
                            }
                        })),
                    )
                    .child(
                        btn("audio-trim", "Trim").on_click(cx.listener(|this, _, _, cx| {
                            let (a, b) = this.edit_frame_range();
                            if let Some(buf) = this.edit_buffer.as_mut()
                                && buf.trim(a, b)
                            {
                                this.edit_sel = (0.0, 1.0);
                                this.edit_status = Some("Trimmed".into());
                                cx.notify();
                            }
                        })),
                    )
                    .child(btn("audio-normalize", "Normalize").on_click(cx.listener(
                        |this, _, _, cx| {
                            let (a, b) = this.edit_frame_range();
                            if let Some(buf) = this.edit_buffer.as_mut()
                                && buf.normalize(a, b)
                            {
                                this.edit_status = Some("Normalized".into());
                                cx.notify();
                            }
                        },
                    )))
                    .child(
                        btn("audio-undo", "Undo").on_click(cx.listener(|this, _, _, cx| {
                            if let Some(buf) = this.edit_buffer.as_mut()
                                && buf.undo()
                            {
                                this.edit_status = Some("Undid edit".into());
                                cx.notify();
                            }
                        })),
                    )
                    .child(
                        btn("audio-redo", "Redo").on_click(cx.listener(|this, _, _, cx| {
                            if let Some(buf) = this.edit_buffer.as_mut()
                                && buf.redo()
                            {
                                this.edit_status = Some("Redid edit".into());
                                cx.notify();
                            }
                        })),
                    )
                    .child(btn("audio-save", "Save WAV").on_click(cx.listener(
                        |this, _, _, cx| {
                            this.save_edits(cx).detach();
                        },
                    ))),
            )
            .child(waveform)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_size(px(11.))
                    .text_color(cx.theme().muted_foreground)
                    .child(format!(
                        "Selection: {}%–{}% · {}",
                        (sel_start * 100.0).round() as i32,
                        (sel_end * 100.0).round() as i32,
                        status
                    )),
            )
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

    /// Re-opens a decoder and appends it to the same `Player`, starting paused
    /// unless `autoplay` (a fresh source never auto-plays into the mixer).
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
        let path = self.path.clone();
        let generation = self.watch.generation();
        let duration = self.duration_ms();
        let target = clamp_audio_position(target_ms, duration);
        let volume = self.volume;
        let speed = self.speed;
        let work = cx
            .background_executor()
            .spawn(async move { open_decoder(path) });
        cx.spawn_in(window, async move |weak, cx| {
            let outcome = work.await;
            let _ = weak.update_in(cx, |this, _, cx| {
                if !this.watch.fresh(generation) {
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
                        this.error = Some(reason);
                        this.playing = false;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn start_position_ticker(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |weak, cx| {
            loop {
                Timer::after(Duration::from_millis(POSITION_TICK_MS)).await;
                let Ok(()) = weak.update(cx, |this, cx| this.tick(cx)) else {
                    break;
                };
            }
        })
        .detach();
    }

    /// Polls the shared `Player` into `position_ms`/`playing` so the transport,
    /// tab indicator and session persistence stay current.
    fn tick(&mut self, cx: &mut Context<Self>) {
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
                // Natural track end: stop state at (known) duration.
                let duration = self.duration_ms();
                if duration > 0 {
                    self.position_ms = duration;
                }
            }
        }
        if playing_now {
            let pos = progress_to_file_ms(player.get_pos(), self.speed);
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
        self.watch.bump();
        let generation = self.watch.generation();
        self.probed = false;
        self.error = None;
        // Stopping playback on reload is deliberate: a changed file must never
        // keep sounding, and restored tabs resume paused at the saved position.
        self.player = None;
        self.playing = false;
        self.peaks = None;
        let peaks_gen = self.bump_peaks_generation();
        let active_peaks_gen = self.active_peaks_gen.clone();

        let path = self.path.clone();
        let resume_ms = self.position_ms;
        let speed = self.speed;
        let volume = self.volume;
        let work = cx.background_executor().spawn(async move {
            let probe = probe_audio(&path);
            let (stamp, file_size) = (probe.stamp, probe.file_size);
            let meta = match probe.result {
                Ok(meta) => meta,
                Err(reason) => {
                    return OpenOutcome {
                        stamp,
                        file_size,
                        result: Err(reason),
                    };
                }
            };
            let mixer = match ensure_output() {
                Ok(mixer) => mixer,
                Err(reason) => {
                    return OpenOutcome {
                        stamp,
                        file_size,
                        result: Err(reason),
                    };
                }
            };
            let decoder = match open_decoder(path) {
                Ok(decoder) => decoder,
                Err(reason) => {
                    return OpenOutcome {
                        stamp,
                        file_size,
                        result: Err(reason),
                    };
                }
            };
            // Never auto-play: construct paused, seek to the clamped resume
            // position, then hand the source to the shared mixer. set_speed
            // lands before the seek so rodio's Speed::try_seek scales the
            // converted target by the restored factor.
            let speed = clamp_audio_speed(speed);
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
            OpenOutcome {
                stamp,
                file_size,
                result: Ok(OpenedAudio {
                    player: Arc::new(player),
                    meta,
                }),
            }
        });

        cx.spawn_in(window, async move |weak, cx| {
            let outcome = work.await;
            let _ = weak.update_in(cx, |this, _, cx| {
                if !this.watch.fresh(generation) {
                    return;
                }
                this.watch.observe(shared_stamp(outcome.stamp));
                this.file_size = outcome.file_size;
                this.probed = true;
                match outcome.result {
                    Ok(opened) => {
                        this.player = Some(opened.player);
                        let duration = opened.meta.duration_ms;
                        this.meta = opened.meta;
                        this.position_ms = clamp_audio_position(this.position_ms, duration);
                        this.error = None;
                    }
                    Err(reason) => {
                        this.player = None;
                        this.meta = AudioMeta::default();
                        this.error = Some(reason);
                    }
                }
                cx.notify();
            });
        })
        .detach();

        let peaks_path = self.path.clone();
        let peaks_work = cx
            .background_executor()
            .spawn(async move { decode_peaks(&peaks_path, peaks_gen, &active_peaks_gen) });
        cx.spawn_in(window, async move |weak, cx| {
            let peaks = peaks_work.await;
            let _ = weak.update(cx, |this, cx| {
                if !this.watch.fresh(generation) || this.peaks_generation != peaks_gen {
                    return;
                }
                this.peaks = peaks.map(Arc::new);
                cx.notify();
            });
        })
        .detach();
    }

    fn reveal_hud(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.hud_fade_epoch += 1;
        let epoch = self.hud_fade_epoch;
        if !self.hud_visible {
            self.hud_visible = true;
            cx.notify();
        }
        self.hud_hide_task = Some(cx.spawn_in(window, async move |weak, cx| {
            Timer::after(Duration::from_millis(HUD_FADE_DELAY_MS)).await;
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
        if self.probed && self.error.is_none() {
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
        let subtitle = if parts.is_empty() {
            "Press space to play".to_owned()
        } else {
            parts.join(" · ")
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_1()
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
            .into_any_element()
    }

    fn render_transport(&self, w: &Window, cx: &mut Context<Self>) -> AnyElement {
        if self.error.is_some() || !self.probed || self.player.is_none() {
            return div().into_any_element();
        }
        // Deliberate exception to the 2s fade: while playing the transport
        // stays visible so pause remains one click away.
        if !self.playing && !self.hud_visible {
            return div().into_any_element();
        }

        let duration_ms = self.duration_ms();
        let fraction = if duration_ms > 0 {
            (self.position_ms as f64 / duration_ms as f64).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let playing = self.playing;
        let peaks = self.peaks.clone().unwrap_or_default();
        let accent = cx.theme().accent;
        let track_color = cx.theme().border;
        let bar_color = cx.theme().muted_foreground;
        let seek_bar_bounds = self.seek_bar_bounds.clone();
        let bar_canvas = canvas(
            move |bounds, _, _| {
                seek_bar_bounds.set(bounds);
            },
            move |bounds, _, window, _| {
                paint_seek_bar(
                    bounds,
                    fraction,
                    &peaks,
                    accent,
                    track_color,
                    bar_color,
                    window,
                );
            },
        )
        .absolute()
        .inset_0();

        let run_play = self.workspace_run.clone();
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
            .child(
                Button::new("audio-play-pause")
                    .xsmall()
                    .label(if playing { "⏸" } else { "▶" })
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
                div()
                    .id("audio-seek")
                    .relative()
                    .flex_1()
                    .min_w(px(28.))
                    .h(px(30.))
                    .child(bar_canvas)
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::on_seek_down)),
            )
            .child(
                Button::new("audio-speed")
                    .xsmall()
                    .label(speed_label(self.speed))
                    .tooltip(speed_tip)
                    .on_click(cx.listener(|this, _, w, cx| this.cycle_speed(w, cx))),
            )
            .child(
                Button::new("audio-volume")
                    .xsmall()
                    .label(volume_label(self.volume))
                    .tooltip(volume_tip)
                    .on_click(cx.listener(|this, _, w, cx| this.cycle_volume(w, cx))),
            )
            .with_animation(
                "audio-transport-in",
                Animation::new(Duration::from_millis(140)).with_easing(ease_out_quint()),
                |el, delta| el.opacity(0.25 + 0.75 * delta),
            )
            .into_any_element()
    }

    fn render_error_card(&self, reason: &str, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let card_bg = cx.theme().muted;
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .p_6()
            .child(
                div()
                    .max_w(px(420.))
                    .p_4()
                    .rounded_md()
                    .border_1()
                    .border_color(border)
                    .bg(card_bg)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(name(&self.path)),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(muted)
                            .child(format!("Format: {}", self.format)),
                    )
                    .child(div().text_color(cx.theme().danger).child(reason.to_owned()))
                    .child(
                        div()
                            .mt_1()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("audio-retry")
                                    .small()
                                    .label("Retry")
                                    .on_click(cx.listener(|this, _, w, cx| this.reload(w, cx))),
                            )
                            .child(
                                Button::new("audio-reveal")
                                    .small()
                                    .label("Show in Finder")
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        if let Some(run) = &this.workspace_run {
                                            run(Command::ShowInFinder, w, cx);
                                        }
                                    })),
                            )
                            .child(
                                Button::new("audio-open-with")
                                    .small()
                                    .label("Open With…")
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        if let Some(run) = &this.workspace_run {
                                            run(Command::OpenWith, w, cx);
                                        }
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }
}

fn paint_seek_bar(
    bounds: Bounds<Pixels>,
    fraction: f64,
    peaks: &[f32],
    accent: gpui::Hsla,
    track_color: gpui::Hsla,
    bar_color: gpui::Hsla,
    window: &mut Window,
) {
    let width = px_f64(bounds.size.width).max(1.0);
    let height = px_f64(bounds.size.height);
    let mid_y = px_f64(bounds.origin.y) + height / 2.0;

    // Plain progress track (also the pre-waveform state).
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

    // Waveform bars overlay once peaks are ready, downsampled to visible bars.
    let bar_w = 3.0_f64;
    let bar_count = ((width / bar_w).floor() as usize)
        .min(WAVEFORM_BUCKETS)
        .max(1);
    let bars = visible_bar_peaks(peaks, bar_count);
    if bars.is_empty() {
        return;
    }
    let bar_pitch = width / bars.len() as f64;
    let max_h = (height - 8.0).max(4.0);
    let mut muted = bar_color;
    muted.a *= 0.6;
    for (ix, &peak) in bars.iter().enumerate() {
        let played = (ix as f64 + 0.5) / bars.len() as f64 <= fraction;
        let bar_h = (2.0 + peak as f64 * max_h).max(2.0);
        let x = px_f64(bounds.origin.x) + ix as f64 * bar_pitch;
        window.paint_quad(fill(
            Bounds {
                origin: gpui::point(px(x as f32), px((mid_y - bar_h / 2.0) as f32)),
                size: gpui::size(px((bar_pitch - 1.0).max(1.0) as f32), px(bar_h as f32)),
            },
            if played { accent } else { muted },
        ));
    }
}

use crate::viewer::px_f64;

impl crate::file_watch::Watched for AudioView {
    fn watch(&self) -> &crate::file_watch::FileWatch {
        &self.watch
    }
    fn watch_mut(&mut self) -> &mut crate::file_watch::FileWatch {
        &mut self.watch
    }
    fn changed_on_disk(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.is_dirty() {
            self.edit_status =
                Some("File changed on disk — save or discard edits before reloading".into());
            cx.notify();
            return;
        }
        self.reload(w, cx);
    }
}

impl Focusable for AudioView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for AudioView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let run_cb = self.workspace_run.clone();
        let context_menu =
            move |mut menu: PopupMenu, w: &mut Window, _: &mut Context<PopupMenu>| {
                use crate::viewer_commands::{AudioCommand, ViewerCommand};
                let audio = |c| Command::Viewer(ViewerCommand::Audio(c));
                for (label, cmd) in [
                    ("Play/Pause Audio", audio(AudioCommand::PlayPause)),
                    ("Seek Audio Backward", audio(AudioCommand::SeekBackward)),
                    ("Seek Audio Forward", audio(AudioCommand::SeekForward)),
                    ("Go to Audio Start", audio(AudioCommand::GoToStart)),
                    ("Go to Audio End", audio(AudioCommand::GoToEnd)),
                    ("Edit / Play Audio", audio(AudioCommand::ToggleEdit)),
                ] {
                    let run_cb = run_cb.clone();
                    menu = menu.item(
                        PopupMenuItem::new(super::commands::shortcut_label(label, cmd, w))
                            .on_click(move |_, w, cx| {
                                if let Some(run) = &run_cb {
                                    run(cmd, w, cx);
                                }
                            }),
                    );
                }
                // #326: standardized unified external-handoff commands; every
                // item rides the owning tab's dispatch path
                // (activation-before-dispatch) so a background pane's menu
                // acts on its own tab.
                let run_reveal = run_cb.clone();
                let run_open_with = run_cb.clone();
                menu = menu
                    .separator()
                    .item(
                        PopupMenuItem::new("Show in Finder").on_click(move |_, w, cx| {
                            if let Some(run) = &run_reveal {
                                run(Command::ShowInFinder, w, cx);
                            }
                        }),
                    );
                menu.item(PopupMenuItem::new("Open With…").on_click(move |_, w, cx| {
                    if let Some(run) = &run_open_with {
                        run(Command::OpenWith, w, cx);
                    }
                }))
            };

        let content: AnyElement = if self.editing {
            self.render_edit_mode(cx)
        } else if let Some(reason) = self.error.clone() {
            self.render_error_card(&reason, cx)
        } else if !self.probed {
            div().size_full().into_any_element()
        } else {
            self.render_summary(cx)
        };

        let surface = div()
            .id("audio-viewer-surface")
            .key_context(crate::command_registry::KEY_CTX_AUDIO)
            .track_focus(&self.focus)
            .size_full()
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

/// Unique temp path beside `path` for an atomic save: pid plus an invocation
/// counter, mirroring `omni_core::store::save_text`, so overlapping saves
/// never share (and truncate) one deterministic temp file.
fn unique_temp_path(path: &Path, label: &str) -> PathBuf {
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    path.with_extension(format!(
        "{label}-{}-{}.omni-tmp",
        std::process::id(),
        SERIAL.fetch_add(1, Ordering::Relaxed)
    ))
}

/// Write `bytes` to `path` atomically: create a unique temp file exclusively
/// (no-clobber), write, then rename over `path`. The temp is removed if any
/// step fails.
fn save_via_unique_temp(path: &Path, label: &str, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = unique_temp_path(path, label);
    let result = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        file.write_all(bytes)?;
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_save_temp_names_are_unique_and_leave_no_debris() {
        let dir = std::env::temp_dir().join(format!("omni-audio-tmp-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("clip.wav");
        // Per-invocation names never collide, so overlapping saves cannot
        // truncate each other's temp file.
        assert_ne!(
            unique_temp_path(&path, "wav"),
            unique_temp_path(&path, "wav")
        );
        save_via_unique_temp(&path, "wav", b"first").unwrap();
        save_via_unique_temp(&path, "wav", b"second").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"second");
        let leftovers = fs::read_dir(&dir).unwrap().count();
        assert_eq!(leftovers, 1, "temp files must not outlive the save");
        fs::remove_dir_all(dir).unwrap();
    }

    #[::core::prelude::v1::test]
    fn seek_steps_clamp_to_known_duration() {
        assert_eq!(step_position(30_000, -5_000, 120_000), 25_000);
        assert_eq!(step_position(3_000, -5_000, 120_000), 0);
        assert_eq!(step_position(118_000, 5_000, 120_000), 120_000);
        // Unknown duration (0) still clamps the lower bound and allows stepping.
        assert_eq!(step_position(10_000, 5_000, 0), 15_000);
        assert_eq!(step_position(3_000, -5_000, 0), 0);
    }

    #[::core::prelude::v1::test]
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

    #[::core::prelude::v1::test]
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

    #[::core::prelude::v1::test]
    fn waveform_peaks_stream_decode_normalize_and_bucket() {
        let dir = std::env::temp_dir().join(format!("omni-audio-peaks-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rising.wav");
        fs::write(&path, rising_sine_wav_bytes()).unwrap();

        let active = Arc::new(AtomicU64::new(1));
        let peaks = decode_peaks(&path, 1, &active).expect("peaks task not cancelled");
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

    #[::core::prelude::v1::test]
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

    #[::core::prelude::v1::test]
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
}
