//! Bounded, local, read-only container metadata inspection for video files
//! (`.mp4`, `.mov`, `.m4v`, `.mkv`, `.webm`). Never writes or modifies source files.
use super::{Mode, Preview};
use anyhow::{Result, ensure};
use serde::Serialize;
use std::{
    collections::BTreeSet,
    fmt::Write as _,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

const MAX_META_BYTES: u64 = 2 * 1024 * 1024;
const QUICK_META_BYTES: u64 = 512 * 1024;
const MAX_BOXES_PER_CONTAINER: usize = 256;
const MAX_DEPTH: usize = 8;
const MAX_TRACKS: usize = 32;
const MAX_EBML_ELEMENTS: usize = 1024;

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct VideoTrack {
    pub kind: String,
    pub codec: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps: Option<f64>,
    pub rotation: Option<u16>,
    pub channels: Option<u16>,
    pub sample_rate: Option<u32>,
    pub language: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct VideoMetadata {
    pub container: String,
    pub major_brand: Option<String>,
    pub compatible_brands: Vec<String>,
    pub doc_type: Option<String>,
    pub duration_ms: Option<u64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps: Option<f64>,
    pub rotation: Option<u16>,
    pub title: Option<String>,
    pub muxer: Option<String>,
    pub tracks: Vec<VideoTrack>,
    pub file_size: u64,
    pub warning: Option<String>,
}

impl VideoMetadata {
    pub fn primary_video_codec(&self) -> Option<&str> {
        self.tracks
            .iter()
            .find(|t| t.kind == "Video")
            .and_then(|t| t.codec.as_deref())
    }

    pub fn primary_audio_summary(&self) -> Option<String> {
        let track = self.tracks.iter().find(|t| t.kind == "Audio")?;
        let mut parts = Vec::new();
        if let Some(codec) = &track.codec {
            parts.push(codec.clone());
        }
        if let Some(ch) = track.channels
            && ch > 0
        {
            parts.push(match ch {
                1 => "Mono".into(),
                2 => "Stereo".into(),
                n => format!("{n} ch"),
            });
        }
        if let Some(sr) = track.sample_rate
            && sr > 0
        {
            parts.push(format!("{:.1} kHz", sr as f64 / 1000.0));
        }
        (!parts.is_empty()).then(|| parts.join(" · "))
    }

    pub fn approx_bitrate_bps(&self) -> Option<u64> {
        let ms = self.duration_ms.filter(|&d| d > 0)?;
        let bits = (self.file_size as u128).saturating_mul(8_000);
        let bps = bits / (ms as u128);
        (bps > 0).then_some(bps.min(u64::MAX as u128) as u64)
    }

    pub fn footer_summary(&self) -> String {
        let mut parts = vec![self.container.clone()];
        if let (Some(w), Some(h)) = (self.width, self.height)
            && w > 0
            && h > 0
        {
            parts.push(format!("{w}×{h}"));
        }
        if let Some(ms) = self.duration_ms {
            parts.push(crate::viewer::format_audio_time(ms));
        }
        if let Some(codec) = self.primary_video_codec() {
            parts.push(codec.to_owned());
        }
        if !self.tracks.is_empty() {
            let label = if self.tracks.len() == 1 {
                "track"
            } else {
                "tracks"
            };
            parts.push(format!("{} {label}", self.tracks.len()));
        } else if self.warning.is_some() {
            parts.push("Header unreadable".into());
        }
        parts.join(" · ")
    }

    pub fn inspector_rows(&self) -> Vec<(String, String)> {
        let mut rows = Vec::new();
        let container_value = if let Some(brand) = &self.major_brand {
            format!("{} ({})", self.container, brand.trim())
        } else if let Some(doc) = &self.doc_type {
            format!("{} ({doc})", self.container)
        } else {
            self.container.clone()
        };
        rows.push(("Container".into(), container_value));
        if let (Some(w), Some(h)) = (self.width, self.height)
            && w > 0
            && h > 0
        {
            rows.push(("Dimensions".into(), format!("{w} × {h} px")));
        }
        if let Some(ms) = self.duration_ms {
            rows.push(("Duration".into(), crate::viewer::format_audio_time(ms)));
        }
        if let Some(fps) = self.fps
            && fps.is_finite()
            && fps > 0.0
        {
            rows.push(("Frame rate".into(), format_fps(fps)));
        }
        if let Some(rot) = self.rotation
            && rot != 0
        {
            rows.push(("Rotation".into(), format!("{rot}°")));
        }
        if let Some(codec) = self.primary_video_codec() {
            rows.push(("Video codec".into(), codec.to_owned()));
        }
        if let Some(audio) = self.primary_audio_summary() {
            rows.push(("Audio codec".into(), audio));
        }
        if !self.tracks.is_empty() {
            rows.push(("Tracks".into(), format_track_counts(&self.tracks)));
        }
        let langs: BTreeSet<&str> = self
            .tracks
            .iter()
            .filter_map(|t| t.language.as_deref())
            .collect();
        if !langs.is_empty() {
            rows.push((
                "Languages".into(),
                langs.into_iter().collect::<Vec<_>>().join(", "),
            ));
        }
        if let Some(bps) = self.approx_bitrate_bps() {
            rows.push(("Approx. bitrate".into(), format_bitrate(bps)));
        }
        if let Some(title) = &self.title {
            rows.push(("Title".into(), title.clone()));
        }
        if let Some(muxer) = &self.muxer {
            rows.push(("Muxer".into(), muxer.clone()));
        }
        rows.push((
            "Playback".into(),
            "Read-only container summary · Open With… to play".into(),
        ));
        rows
    }

    pub fn report_text(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "{} Video Container (Read-Only)", self.container);
        let _ = writeln!(
            out,
            "File size: {}",
            crate::tab_footer::format_bytes(self.file_size)
        );
        if let Some(brand) = &self.major_brand {
            let _ = write!(out, "Major brand: {}", brand.trim());
            if !self.compatible_brands.is_empty() {
                let _ = write!(out, " (compatible: {})", self.compatible_brands.join(", "));
            }
            out.push('\n');
        }
        if let Some(doc) = &self.doc_type {
            let _ = writeln!(out, "EBML DocType: {doc}");
        }
        if let (Some(w), Some(h)) = (self.width, self.height)
            && w > 0
            && h > 0
        {
            let _ = writeln!(out, "Dimensions: {w} × {h} px");
        }
        if let Some(ms) = self.duration_ms {
            let _ = writeln!(out, "Duration: {}", crate::viewer::format_audio_time(ms));
        }
        if let Some(fps) = self.fps
            && fps.is_finite()
            && fps > 0.0
        {
            let _ = writeln!(out, "Frame rate: {}", format_fps(fps));
        }
        if let Some(rot) = self.rotation
            && rot != 0
        {
            let _ = writeln!(out, "Rotation: {rot}°");
        }
        if let Some(bps) = self.approx_bitrate_bps() {
            let _ = writeln!(out, "Approximate bitrate: {}", format_bitrate(bps));
        }
        if let Some(title) = &self.title {
            let _ = writeln!(out, "Title: {title}");
        }
        if let Some(muxer) = &self.muxer {
            let _ = writeln!(out, "Muxer: {muxer}");
        }
        if !self.tracks.is_empty() {
            let _ = writeln!(out, "\nTracks ({}):", self.tracks.len());
            for (idx, track) in self.tracks.iter().enumerate() {
                let mut detail = vec![track.kind.clone()];
                if let Some(codec) = &track.codec {
                    detail.push(codec.clone());
                }
                if let (Some(w), Some(h)) = (track.width, track.height)
                    && w > 0
                    && h > 0
                {
                    detail.push(format!("{w}×{h}"));
                }
                if let Some(fps) = track.fps
                    && fps.is_finite()
                    && fps > 0.0
                {
                    detail.push(format_fps(fps));
                }
                if let Some(rot) = track.rotation
                    && rot != 0
                {
                    detail.push(format!("{rot}°"));
                }
                if let Some(ch) = track.channels
                    && ch > 0
                {
                    detail.push(format!("{ch} ch"));
                }
                if let Some(sr) = track.sample_rate
                    && sr > 0
                {
                    detail.push(format!("{:.1} kHz", sr as f64 / 1000.0));
                }
                if let Some(lang) = &track.language {
                    detail.push(format!("lang:{lang}"));
                }
                let _ = writeln!(out, "  {}. {}", idx + 1, detail.join(" · "));
            }
        }
        if let Some(warning) = &self.warning {
            let _ = writeln!(out, "\nNote: {warning}");
        }
        out
    }
}

pub fn inspect(format: &str, mut file: File, size: u64, cancelled: &AtomicBool) -> Result<Preview> {
    ensure!(!cancelled.load(Ordering::Relaxed), "Cancelled");
    file.rewind()?;
    let meta = parse_reader_bounded(format, &mut file, size, MAX_META_BYTES, cancelled);
    ensure!(!cancelled.load(Ordering::Relaxed), "Cancelled");
    let json = serde_json::to_vec_pretty(&meta)?;
    let mut preview = Preview {
        mode: Mode::Video,
        summary: meta.footer_summary(),
        text: meta.report_text(),
        warning: meta.warning.clone(),
        metadata: meta.inspector_rows(),
        ..Preview::default()
    };
    preview.output("Metadata JSON", "video-metadata.json", json);
    Ok(preview)
}

/// Fast, bounded container metadata rows for Inspector Get Info (without opening a tab).
pub fn quick_metadata_rows(path: &Path) -> Option<Vec<(String, String)>> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let size = meta.len();
    let mut file = File::open(path).ok()?;
    let mut head = vec![0u8; size.min(512) as usize];
    file.read_exact(&mut head).ok()?;
    let format = crate::viewer::detect_video_format_from_bytes(path, Some(&head))?;
    file.rewind().ok()?;
    let cancelled = AtomicBool::new(false);
    let parsed = parse_reader_bounded(format, &mut file, size, QUICK_META_BYTES, &cancelled);
    Some(parsed.inspector_rows())
}

pub fn parse_reader(
    format: &str,
    reader: &mut (impl Read + Seek),
    size: u64,
    cancelled: &AtomicBool,
) -> VideoMetadata {
    parse_reader_bounded(format, reader, size, MAX_META_BYTES, cancelled)
}

fn parse_reader_bounded(
    format: &str,
    reader: &mut (impl Read + Seek),
    size: u64,
    budget: u64,
    cancelled: &AtomicBool,
) -> VideoMetadata {
    let mut meta = VideoMetadata {
        container: format.to_owned(),
        file_size: size,
        ..VideoMetadata::default()
    };
    if size < 8 {
        meta.warning = Some("File too small to contain a valid video container header".into());
        return meta;
    }
    let mut probe = [0u8; 16];
    let probe_len = size.min(probe.len() as u64) as usize;
    if reader.seek(SeekFrom::Start(0)).is_err()
        || reader.read_exact(&mut probe[..probe_len]).is_err()
    {
        meta.warning = Some("Could not read container header".into());
        return meta;
    }
    let _ = reader.seek(SeekFrom::Start(0));

    let mut read_budget = budget;
    if probe_len >= 4 && probe[..4] == [0x1A, 0x45, 0xDF, 0xA3] {
        parse_ebml(reader, size, &mut read_budget, cancelled, &mut meta);
    } else if probe_len >= 8 && is_isobmff_top_box(&probe[4..8]) {
        parse_isobmff(reader, size, &mut read_budget, cancelled, &mut meta);
    } else {
        meta.warning = Some("Unrecognized or damaged video container header".into());
    }
    finalize_summary(&mut meta);
    meta
}

fn finalize_summary(meta: &mut VideoMetadata) {
    if let Some(video) = meta.tracks.iter().find(|t| t.kind == "Video") {
        if meta.width.is_none() {
            meta.width = video.width;
        }
        if meta.height.is_none() {
            meta.height = video.height;
        }
        if meta.fps.is_none() {
            meta.fps = video.fps;
        }
        if meta.rotation.is_none() {
            meta.rotation = video.rotation;
        }
    }
    if meta.major_brand.is_none()
        && meta.doc_type.is_none()
        && meta.duration_ms.is_none()
        && meta.tracks.is_empty()
        && meta.warning.is_none()
    {
        meta.warning = Some("Container parsed with no readable stream metadata".into());
    }
}

fn is_isobmff_top_box(fourcc: &[u8]) -> bool {
    matches!(
        fourcc,
        b"ftyp" | b"moov" | b"mdat" | b"free" | b"skip" | b"wide" | b"pnot" | b"pdin"
    )
}

fn read_bounded(
    reader: &mut (impl Read + Seek),
    offset: u64,
    len: usize,
    budget: &mut u64,
) -> Option<Vec<u8>> {
    let want = len as u64;
    if want > *budget {
        return None;
    }
    reader.seek(SeekFrom::Start(offset)).ok()?;
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).ok()?;
    *budget -= want;
    Some(buf)
}

// ---------------------------------------------------------------------------
// ISO-BMFF (MP4 / MOV / M4V) bounded parser
// ---------------------------------------------------------------------------

struct BoxHeader {
    fourcc: [u8; 4],
    payload_start: u64,
    end: u64,
}

fn read_box_header(
    reader: &mut (impl Read + Seek),
    pos: u64,
    parent_end: u64,
    budget: &mut u64,
) -> Option<BoxHeader> {
    if pos.checked_add(8)? > parent_end {
        return None;
    }
    let hdr = read_bounded(reader, pos, 8, budget)?;
    let raw_size = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as u64;
    let fourcc = [hdr[4], hdr[5], hdr[6], hdr[7]];
    let (header_len, total_size) = if raw_size == 0 {
        (8u64, parent_end - pos)
    } else if raw_size == 1 {
        if pos.checked_add(16)? > parent_end {
            return None;
        }
        let ext = read_bounded(reader, pos + 8, 8, budget)?;
        let ext_size = u64::from_be_bytes(ext.try_into().ok()?);
        if ext_size < 16 {
            return None;
        }
        (16u64, ext_size)
    } else if raw_size >= 8 {
        (8u64, raw_size)
    } else {
        return None;
    };
    let end = pos.checked_add(total_size)?.min(parent_end);
    let payload_start = pos.checked_add(header_len)?;
    if payload_start > end {
        return None;
    }
    Some(BoxHeader {
        fourcc,
        payload_start,
        end,
    })
}

fn parse_isobmff(
    reader: &mut (impl Read + Seek),
    size: u64,
    budget: &mut u64,
    cancelled: &AtomicBool,
    meta: &mut VideoMetadata,
) {
    let mut pos = 0u64;
    let mut count = 0usize;
    let mut saw_moov = false;
    while pos < size && count < MAX_BOXES_PER_CONTAINER {
        if cancelled.load(Ordering::Relaxed) {
            return;
        }
        count += 1;
        let Some(bx) = read_box_header(reader, pos, size, budget) else {
            if !saw_moov && meta.major_brand.is_none() {
                meta.warning = Some("Damaged or truncated ISO-BMFF box header".into());
            }
            break;
        };
        let payload_len = bx.end - bx.payload_start;
        match &bx.fourcc {
            b"ftyp" => {
                let take = payload_len.min(128) as usize;
                if let Some(buf) = read_bounded(reader, bx.payload_start, take, budget) {
                    parse_ftyp(&buf, meta);
                }
            }
            b"moov" => {
                saw_moov = true;
                parse_moov(reader, bx.payload_start, bx.end, 1, budget, cancelled, meta);
            }
            _ => {}
        }
        if bx.end <= pos {
            break;
        }
        pos = bx.end;
        if saw_moov && meta.major_brand.is_some() {
            break;
        }
    }
}

fn parse_ftyp(buf: &[u8], meta: &mut VideoMetadata) {
    if buf.len() < 4 {
        return;
    }
    if let Some(major) = ascii_fourcc(&buf[0..4]) {
        if major.trim() == "qt" {
            meta.container = "MOV".into();
        } else if major.trim().eq_ignore_ascii_case("m4v") {
            meta.container = "M4V".into();
        }
        meta.major_brand = Some(major);
    }
    if buf.len() >= 12 {
        for chunk in buf[8..].chunks_exact(4).take(16) {
            if let Some(brand) = ascii_fourcc(chunk) {
                let trimmed = brand.trim().to_owned();
                if !trimmed.is_empty() && !meta.compatible_brands.contains(&trimmed) {
                    meta.compatible_brands.push(trimmed);
                }
            }
        }
    }
}

fn parse_moov(
    reader: &mut (impl Read + Seek),
    start: u64,
    end: u64,
    depth: usize,
    budget: &mut u64,
    cancelled: &AtomicBool,
    meta: &mut VideoMetadata,
) {
    if depth > MAX_DEPTH {
        return;
    }
    let mut pos = start;
    let mut count = 0usize;
    while pos < end && count < MAX_BOXES_PER_CONTAINER {
        if cancelled.load(Ordering::Relaxed) {
            return;
        }
        count += 1;
        let Some(bx) = read_box_header(reader, pos, end, budget) else {
            break;
        };
        let payload_len = bx.end - bx.payload_start;
        match &bx.fourcc {
            b"mvhd" => {
                let take = payload_len.min(128) as usize;
                if let Some(buf) = read_bounded(reader, bx.payload_start, take, budget) {
                    meta.duration_ms = parse_mvhd(&buf);
                }
            }
            b"trak" if meta.tracks.len() < MAX_TRACKS => {
                if let Some(track) = parse_trak(
                    reader,
                    bx.payload_start,
                    bx.end,
                    depth + 1,
                    budget,
                    cancelled,
                ) {
                    meta.tracks.push(track);
                }
            }
            _ => {}
        }
        if bx.end <= pos {
            break;
        }
        pos = bx.end;
    }
}

fn parse_mvhd(buf: &[u8]) -> Option<u64> {
    if buf.len() < 4 {
        return None;
    }
    let version = buf[0];
    let (timescale, duration) = if version == 0 {
        if buf.len() < 20 {
            return None;
        }
        let ts = u32::from_be_bytes(buf[12..16].try_into().ok()?) as u64;
        let dur = u32::from_be_bytes(buf[16..20].try_into().ok()?);
        if dur == u32::MAX {
            return None;
        }
        (ts, dur as u64)
    } else if version == 1 {
        if buf.len() < 32 {
            return None;
        }
        let ts = u32::from_be_bytes(buf[20..24].try_into().ok()?) as u64;
        let dur = u64::from_be_bytes(buf[24..32].try_into().ok()?);
        if dur == u64::MAX {
            return None;
        }
        (ts, dur)
    } else {
        return None;
    };
    if timescale == 0 {
        return None;
    }
    let ms = (duration as u128).saturating_mul(1000) / (timescale as u128);
    Some(ms.min(u64::MAX as u128) as u64)
}

#[derive(Default)]
struct TrackAccum {
    kind: Option<String>,
    codec: Option<String>,
    tkhd_width: Option<u32>,
    tkhd_height: Option<u32>,
    stsd_width: Option<u32>,
    stsd_height: Option<u32>,
    stsd_bytes: Option<Vec<u8>>,
    rotation: Option<u16>,
    timescale: Option<u32>,
    stts_samples: u64,
    stts_duration: u64,
    channels: Option<u16>,
    sample_rate: Option<u32>,
    language: Option<String>,
}

fn parse_trak(
    reader: &mut (impl Read + Seek),
    start: u64,
    end: u64,
    depth: usize,
    budget: &mut u64,
    cancelled: &AtomicBool,
) -> Option<VideoTrack> {
    let mut acc = TrackAccum::default();
    walk_track_boxes(reader, start, end, depth, budget, cancelled, &mut acc);
    if let Some(stsd) = acc.stsd_bytes.take() {
        parse_stsd(&stsd, &mut acc);
    }
    let kind = acc.kind?;
    let width = acc.stsd_width.or(acc.tkhd_width);
    let height = acc.stsd_height.or(acc.tkhd_height);
    let fps = if kind == "Video"
        && acc.stts_samples > 0
        && acc.stts_duration > 0
        && let Some(ts) = acc.timescale.filter(|&t| t > 0)
    {
        let rate = (acc.stts_samples as f64 * ts as f64) / acc.stts_duration as f64;
        (rate.is_finite() && rate > 0.1 && rate < 1000.0).then_some(rate)
    } else {
        None
    };
    Some(VideoTrack {
        kind,
        codec: acc.codec,
        width,
        height,
        fps,
        rotation: acc.rotation,
        channels: acc.channels,
        sample_rate: acc.sample_rate,
        language: acc.language,
    })
}

fn walk_track_boxes(
    reader: &mut (impl Read + Seek),
    start: u64,
    end: u64,
    depth: usize,
    budget: &mut u64,
    cancelled: &AtomicBool,
    acc: &mut TrackAccum,
) {
    if depth > MAX_DEPTH {
        return;
    }
    let mut pos = start;
    let mut count = 0usize;
    while pos < end && count < MAX_BOXES_PER_CONTAINER {
        if cancelled.load(Ordering::Relaxed) {
            return;
        }
        count += 1;
        let Some(bx) = read_box_header(reader, pos, end, budget) else {
            break;
        };
        let payload_len = bx.end - bx.payload_start;
        match &bx.fourcc {
            b"tkhd" => {
                let take = payload_len.min(128) as usize;
                if let Some(buf) = read_bounded(reader, bx.payload_start, take, budget) {
                    parse_tkhd(&buf, acc);
                }
            }
            b"mdia" | b"minf" | b"stbl" => {
                walk_track_boxes(
                    reader,
                    bx.payload_start,
                    bx.end,
                    depth + 1,
                    budget,
                    cancelled,
                    acc,
                );
            }
            b"mdhd" => {
                let take = payload_len.min(64) as usize;
                if let Some(buf) = read_bounded(reader, bx.payload_start, take, budget) {
                    parse_mdhd(&buf, acc);
                }
            }
            b"hdlr" => {
                let take = payload_len.min(64) as usize;
                if let Some(buf) = read_bounded(reader, bx.payload_start, take, budget) {
                    parse_hdlr(&buf, acc);
                }
            }
            b"stsd" => {
                let take = payload_len.min(512) as usize;
                if let Some(buf) = read_bounded(reader, bx.payload_start, take, budget) {
                    acc.stsd_bytes = Some(buf);
                }
            }
            b"stts" => {
                let take = payload_len.min(2056) as usize;
                if let Some(buf) = read_bounded(reader, bx.payload_start, take, budget) {
                    parse_stts(&buf, acc);
                }
            }
            _ => {}
        }
        if bx.end <= pos {
            break;
        }
        pos = bx.end;
    }
}

fn parse_tkhd(buf: &[u8], acc: &mut TrackAccum) {
    if buf.len() < 4 {
        return;
    }
    let version = buf[0];
    let (matrix_off, dims_off) = match version {
        0 => (40usize, 76usize),
        1 => (52usize, 88usize),
        _ => return,
    };
    if buf.len() >= matrix_off + 20 {
        let a = i32::from_be_bytes(buf[matrix_off..matrix_off + 4].try_into().unwrap()) as f64
            / 65536.0;
        let b = i32::from_be_bytes(buf[matrix_off + 4..matrix_off + 8].try_into().unwrap()) as f64
            / 65536.0;
        if a.abs() > 1e-3 || b.abs() > 1e-3 {
            let deg = b.atan2(a).to_degrees().rem_euclid(360.0);
            let snapped = ((deg / 90.0).round() as u16 * 90) % 360;
            if snapped != 0 {
                acc.rotation = Some(snapped);
            }
        }
    }
    if buf.len() >= dims_off + 8 {
        let w = u32::from_be_bytes(buf[dims_off..dims_off + 4].try_into().unwrap()) >> 16;
        let h = u32::from_be_bytes(buf[dims_off + 4..dims_off + 8].try_into().unwrap()) >> 16;
        if w > 0 && h > 0 {
            acc.tkhd_width = Some(w);
            acc.tkhd_height = Some(h);
        }
    }
}

fn parse_mdhd(buf: &[u8], acc: &mut TrackAccum) {
    if buf.len() < 4 {
        return;
    }
    let version = buf[0];
    let (ts_off, lang_off) = match version {
        0 => (12usize, 20usize),
        1 => (20usize, 32usize),
        _ => return,
    };
    if buf.len() >= ts_off + 4 {
        let ts = u32::from_be_bytes(buf[ts_off..ts_off + 4].try_into().unwrap());
        if ts > 0 {
            acc.timescale = Some(ts);
        }
    }
    if buf.len() >= lang_off + 2 {
        let bits = u16::from_be_bytes([buf[lang_off], buf[lang_off + 1]]);
        let c1 = (((bits >> 10) & 0x1F) as u8).saturating_add(0x60);
        let c2 = (((bits >> 5) & 0x1F) as u8).saturating_add(0x60);
        let c3 = ((bits & 0x1F) as u8).saturating_add(0x60);
        if [c1, c2, c3].iter().all(|b| b.is_ascii_lowercase()) {
            let lang = String::from_utf8_lossy(&[c1, c2, c3]).into_owned();
            if lang != "und" {
                acc.language = Some(lang);
            }
        }
    }
}

fn parse_hdlr(buf: &[u8], acc: &mut TrackAccum) {
    if buf.len() < 12 {
        return;
    }
    acc.kind = Some(
        match &buf[8..12] {
            b"vide" => "Video",
            b"soun" => "Audio",
            b"subt" | b"sbtl" | b"text" => "Subtitle",
            b"tmcd" => "Timecode",
            b"meta" => "Metadata",
            _ => "Other",
        }
        .into(),
    );
}

fn parse_stsd(buf: &[u8], acc: &mut TrackAccum) {
    if buf.len() < 16 {
        return;
    }
    let entry_count = u32::from_be_bytes(buf[4..8].try_into().unwrap());
    if entry_count == 0 {
        return;
    }
    let entry = &buf[8..];
    if entry.len() < 8 {
        return;
    }
    let fourcc = &entry[4..8];
    acc.codec = Some(isobmff_codec_label(fourcc));
    if acc.kind.as_deref() == Some("Video") && entry.len() >= 36 {
        let w = u16::from_be_bytes([entry[32], entry[33]]) as u32;
        let h = u16::from_be_bytes([entry[34], entry[35]]) as u32;
        if w > 0 && h > 0 {
            acc.stsd_width = Some(w);
            acc.stsd_height = Some(h);
        }
    } else if acc.kind.as_deref() == Some("Audio") && entry.len() >= 36 {
        let ch = u16::from_be_bytes([entry[24], entry[25]]);
        let sr = u16::from_be_bytes([entry[32], entry[33]]) as u32;
        if ch > 0 && ch <= 32 {
            acc.channels = Some(ch);
        }
        if sr > 0 {
            acc.sample_rate = Some(sr);
        }
    }
}

fn parse_stts(buf: &[u8], acc: &mut TrackAccum) {
    if buf.len() < 8 {
        return;
    }
    let entry_count = u32::from_be_bytes(buf[4..8].try_into().unwrap()) as usize;
    let available = (buf.len() - 8) / 8;
    let pairs = entry_count.min(available).min(256);
    for i in 0..pairs {
        let off = 8 + i * 8;
        let count = u32::from_be_bytes(buf[off..off + 4].try_into().unwrap()) as u64;
        let delta = u32::from_be_bytes(buf[off + 4..off + 8].try_into().unwrap()) as u64;
        acc.stts_samples = acc.stts_samples.saturating_add(count);
        acc.stts_duration = acc
            .stts_duration
            .saturating_add(count.saturating_mul(delta));
    }
}

fn isobmff_codec_label(fourcc: &[u8]) -> String {
    match fourcc {
        b"avc1" | b"avc3" => "H.264 / AVC".into(),
        b"hvc1" | b"hev1" => "H.265 / HEVC".into(),
        b"av01" => "AV1".into(),
        b"vp09" => "VP9".into(),
        b"vp08" => "VP8".into(),
        b"mp4v" => "MPEG-4 Video".into(),
        b"apch" | b"apcn" | b"apcs" | b"apco" | b"ap4h" | b"ap4x" => "Apple ProRes".into(),
        b"jpeg" | b"mjpa" | b"mjpb" => "Motion JPEG".into(),
        b"mp4a" => "AAC".into(),
        b"ac-3" => "AC-3".into(),
        b"ec-3" => "E-AC-3".into(),
        b"Opus" => "Opus".into(),
        b"fLaC" => "FLAC".into(),
        b"alac" => "ALAC".into(),
        b"lpcm" | b"sowt" | b"twos" | b"in24" | b"fl32" => "PCM".into(),
        b"tx3g" | b"wvtt" | b"stpp" => "Timed Text".into(),
        other => ascii_fourcc(other).unwrap_or_else(|| "Unknown".into()),
    }
}

// ---------------------------------------------------------------------------
// EBML (Matroska / WebM) bounded parser
// ---------------------------------------------------------------------------

struct EbmlElement {
    id: u32,
    data_start: u64,
    data_end: u64,
    unknown_size: bool,
}

fn read_ebml_id(buf: &[u8]) -> Option<(u32, usize)> {
    let first = *buf.first()?;
    if first == 0 {
        return None;
    }
    let len = first.leading_zeros() as usize + 1;
    if len > 4 || buf.len() < len {
        return None;
    }
    let mut id = 0u32;
    for &b in &buf[..len] {
        id = (id << 8) | b as u32;
    }
    Some((id, len))
}

fn read_ebml_size(buf: &[u8]) -> Option<(Option<u64>, usize)> {
    let first = *buf.first()?;
    if first == 0 {
        return None;
    }
    let len = first.leading_zeros() as usize + 1;
    if len > 8 || buf.len() < len {
        return None;
    }
    let mask = if len == 8 {
        0u8
    } else {
        (1u8 << (8 - len)) - 1
    };
    let mut val = (first & mask) as u64;
    let mut all_ones = (first & mask) == mask;
    for &b in &buf[1..len] {
        val = (val << 8) | b as u64;
        if b != 0xFF {
            all_ones = false;
        }
    }
    Some((if all_ones { None } else { Some(val) }, len))
}

fn read_ebml_header(
    reader: &mut (impl Read + Seek),
    pos: u64,
    parent_end: u64,
    budget: &mut u64,
) -> Option<EbmlElement> {
    if pos >= parent_end {
        return None;
    }
    let avail = (parent_end - pos).min(12) as usize;
    let buf = read_bounded(reader, pos, avail, budget)?;
    let (id, id_len) = read_ebml_id(&buf)?;
    let (size_opt, size_len) = read_ebml_size(&buf[id_len..])?;
    let data_start = pos.checked_add((id_len + size_len) as u64)?;
    if data_start > parent_end {
        return None;
    }
    let (data_end, unknown_size) = match size_opt {
        Some(len) => (data_start.checked_add(len)?.min(parent_end), false),
        None => (parent_end, true),
    };
    Some(EbmlElement {
        id,
        data_start,
        data_end,
        unknown_size,
    })
}

fn parse_ebml(
    reader: &mut (impl Read + Seek),
    size: u64,
    budget: &mut u64,
    cancelled: &AtomicBool,
    meta: &mut VideoMetadata,
) {
    let mut pos = 0u64;
    let mut visited = 0usize;
    while pos < size && visited < MAX_EBML_ELEMENTS {
        if cancelled.load(Ordering::Relaxed) {
            return;
        }
        visited += 1;
        let Some(elem) = read_ebml_header(reader, pos, size, budget) else {
            break;
        };
        match elem.id {
            0x1A45_DFA3 => {
                // EBML Header
                parse_ebml_doc_header(
                    reader,
                    elem.data_start,
                    elem.data_end,
                    budget,
                    cancelled,
                    meta,
                );
            }
            0x1853_8067 => {
                // Segment
                parse_ebml_segment(
                    reader,
                    elem.data_start,
                    elem.data_end,
                    budget,
                    cancelled,
                    &mut visited,
                    meta,
                );
                break;
            }
            _ => {}
        }
        if elem.unknown_size || elem.data_end <= pos {
            break;
        }
        pos = elem.data_end;
    }
}

fn parse_ebml_doc_header(
    reader: &mut (impl Read + Seek),
    start: u64,
    end: u64,
    budget: &mut u64,
    cancelled: &AtomicBool,
    meta: &mut VideoMetadata,
) {
    let mut pos = start;
    let mut count = 0usize;
    while pos < end && count < 64 {
        if cancelled.load(Ordering::Relaxed) {
            return;
        }
        count += 1;
        let Some(elem) = read_ebml_header(reader, pos, end, budget) else {
            break;
        };
        if elem.id == 0x4282 {
            let len = (elem.data_end - elem.data_start).min(64) as usize;
            if let Some(bytes) = read_bounded(reader, elem.data_start, len, budget)
                && let Some(doc_type) = clean_ebml_string(&bytes)
            {
                if doc_type.eq_ignore_ascii_case("webm") {
                    meta.container = "WebM".into();
                } else if doc_type.eq_ignore_ascii_case("matroska") {
                    meta.container = "MKV".into();
                }
                meta.doc_type = Some(doc_type);
            }
        }
        if elem.unknown_size || elem.data_end <= pos {
            break;
        }
        pos = elem.data_end;
    }
}

fn parse_ebml_segment(
    reader: &mut (impl Read + Seek),
    start: u64,
    end: u64,
    budget: &mut u64,
    cancelled: &AtomicBool,
    visited: &mut usize,
    meta: &mut VideoMetadata,
) {
    let mut pos = start;
    let mut saw_info = false;
    let mut saw_tracks = false;
    while pos < end && *visited < MAX_EBML_ELEMENTS {
        if cancelled.load(Ordering::Relaxed) {
            return;
        }
        *visited += 1;
        let Some(elem) = read_ebml_header(reader, pos, end, budget) else {
            break;
        };
        match elem.id {
            0x1549_A966 => {
                // Segment Info
                saw_info = true;
                parse_ebml_info(
                    reader,
                    elem.data_start,
                    elem.data_end,
                    budget,
                    cancelled,
                    meta,
                );
            }
            0x1654_AE6B => {
                // Tracks
                saw_tracks = true;
                parse_ebml_tracks(
                    reader,
                    elem.data_start,
                    elem.data_end,
                    budget,
                    cancelled,
                    visited,
                    meta,
                );
            }
            0x1F43_B675 => {
                // Media Cluster: stop scanning once media clusters begin.
                break;
            }
            _ => {}
        }
        if saw_info && saw_tracks {
            break;
        }
        if elem.unknown_size || elem.data_end <= pos {
            break;
        }
        pos = elem.data_end;
    }
}

fn parse_ebml_info(
    reader: &mut (impl Read + Seek),
    start: u64,
    end: u64,
    budget: &mut u64,
    cancelled: &AtomicBool,
    meta: &mut VideoMetadata,
) {
    let mut pos = start;
    let mut count = 0usize;
    let mut scale_ns: u64 = 1_000_000;
    let mut raw_duration: Option<f64> = None;
    while pos < end && count < 128 {
        if cancelled.load(Ordering::Relaxed) {
            return;
        }
        count += 1;
        let Some(elem) = read_ebml_header(reader, pos, end, budget) else {
            break;
        };
        let len = (elem.data_end - elem.data_start).min(256) as usize;
        match elem.id {
            0x2A_D7B1 => {
                if let Some(b) = read_bounded(reader, elem.data_start, len, budget)
                    && let Some(v) = ebml_uint(&b)
                    && v > 0
                {
                    scale_ns = v;
                }
            }
            0x4489 => {
                if let Some(b) = read_bounded(reader, elem.data_start, len, budget) {
                    raw_duration = ebml_float(&b);
                }
            }
            0x7BA9 => {
                if let Some(b) = read_bounded(reader, elem.data_start, len, budget) {
                    meta.title = clean_ebml_string(&b);
                }
            }
            0x4D80 | 0x5741 if meta.muxer.is_none() => {
                if let Some(b) = read_bounded(reader, elem.data_start, len, budget) {
                    meta.muxer = clean_ebml_string(&b);
                }
            }
            _ => {}
        }
        if elem.unknown_size || elem.data_end <= pos {
            break;
        }
        pos = elem.data_end;
    }
    if let Some(dur) = raw_duration
        && dur.is_finite()
        && dur > 0.0
    {
        let ms = dur * (scale_ns as f64) / 1_000_000.0;
        if ms.is_finite() && ms >= 0.0 {
            meta.duration_ms = Some(ms.round() as u64);
        }
    }
}

fn parse_ebml_tracks(
    reader: &mut (impl Read + Seek),
    start: u64,
    end: u64,
    budget: &mut u64,
    cancelled: &AtomicBool,
    visited: &mut usize,
    meta: &mut VideoMetadata,
) {
    let mut pos = start;
    while pos < end && *visited < MAX_EBML_ELEMENTS && meta.tracks.len() < MAX_TRACKS {
        if cancelled.load(Ordering::Relaxed) {
            return;
        }
        *visited += 1;
        let Some(elem) = read_ebml_header(reader, pos, end, budget) else {
            break;
        };
        if elem.id == 0xAE
            && let Some(track) =
                parse_ebml_track_entry(reader, elem.data_start, elem.data_end, budget, cancelled)
        {
            meta.tracks.push(track);
        }
        if elem.unknown_size || elem.data_end <= pos {
            break;
        }
        pos = elem.data_end;
    }
}

fn parse_ebml_track_entry(
    reader: &mut (impl Read + Seek),
    start: u64,
    end: u64,
    budget: &mut u64,
    cancelled: &AtomicBool,
) -> Option<VideoTrack> {
    let mut pos = start;
    let mut count = 0usize;
    let mut track = VideoTrack::default();
    while pos < end && count < 128 {
        if cancelled.load(Ordering::Relaxed) {
            return None;
        }
        count += 1;
        let Some(elem) = read_ebml_header(reader, pos, end, budget) else {
            break;
        };
        let len = (elem.data_end - elem.data_start).min(128) as usize;
        match elem.id {
            0x83 => {
                if let Some(b) = read_bounded(reader, elem.data_start, len, budget)
                    && let Some(kind) = ebml_uint(&b)
                {
                    track.kind = match kind {
                        1 => "Video",
                        2 => "Audio",
                        17 => "Subtitle",
                        _ => "Other",
                    }
                    .into();
                }
            }
            0x86 => {
                if let Some(b) = read_bounded(reader, elem.data_start, len, budget)
                    && let Some(raw) = clean_ebml_string(&b)
                {
                    track.codec = Some(matroska_codec_label(&raw));
                }
            }
            0x22_B59C | 0x22_B59D => {
                if let Some(b) = read_bounded(reader, elem.data_start, len, budget)
                    && let Some(lang) = clean_ebml_string(&b)
                    && !lang.eq_ignore_ascii_case("und")
                {
                    track.language = Some(lang);
                }
            }
            0x23_E383 => {
                if let Some(b) = read_bounded(reader, elem.data_start, len, budget)
                    && let Some(ns) = ebml_uint(&b)
                    && ns > 0
                {
                    let fps = 1_000_000_000.0 / ns as f64;
                    if fps.is_finite() && fps > 0.1 && fps < 1000.0 {
                        track.fps = Some(fps);
                    }
                }
            }
            0xE0 => {
                // Video settings
                let mut vp = elem.data_start;
                let mut vc = 0;
                while vp < elem.data_end && vc < 64 {
                    vc += 1;
                    let Some(sub) = read_ebml_header(reader, vp, elem.data_end, budget) else {
                        break;
                    };
                    let slen = (sub.data_end - sub.data_start).min(16) as usize;
                    if sub.id == 0xB0
                        && let Some(b) = read_bounded(reader, sub.data_start, slen, budget)
                        && let Some(v) = ebml_uint(&b)
                    {
                        track.width = u32::try_from(v).ok();
                    } else if sub.id == 0xBA
                        && let Some(b) = read_bounded(reader, sub.data_start, slen, budget)
                        && let Some(v) = ebml_uint(&b)
                    {
                        track.height = u32::try_from(v).ok();
                    }
                    if sub.unknown_size || sub.data_end <= vp {
                        break;
                    }
                    vp = sub.data_end;
                }
            }
            0xE1 => {
                // Audio settings
                let mut ap = elem.data_start;
                let mut ac = 0;
                while ap < elem.data_end && ac < 64 {
                    ac += 1;
                    let Some(sub) = read_ebml_header(reader, ap, elem.data_end, budget) else {
                        break;
                    };
                    let slen = (sub.data_end - sub.data_start).min(16) as usize;
                    if sub.id == 0xB5
                        && let Some(b) = read_bounded(reader, sub.data_start, slen, budget)
                        && let Some(v) = ebml_float(&b)
                        && v.is_finite()
                        && v > 0.0
                    {
                        track.sample_rate = Some(v.round() as u32);
                    } else if sub.id == 0x9F
                        && let Some(b) = read_bounded(reader, sub.data_start, slen, budget)
                        && let Some(v) = ebml_uint(&b)
                    {
                        track.channels = u16::try_from(v).ok();
                    }
                    if sub.unknown_size || sub.data_end <= ap {
                        break;
                    }
                    ap = sub.data_end;
                }
            }
            _ => {}
        }
        if elem.unknown_size || elem.data_end <= pos {
            break;
        }
        pos = elem.data_end;
    }
    (!track.kind.is_empty()).then_some(track)
}

fn ebml_uint(bytes: &[u8]) -> Option<u64> {
    if bytes.is_empty() || bytes.len() > 8 {
        return None;
    }
    let mut v = 0u64;
    for &b in bytes {
        v = (v << 8) | b as u64;
    }
    Some(v)
}

fn ebml_float(bytes: &[u8]) -> Option<f64> {
    match bytes.len() {
        4 => Some(f32::from_be_bytes(bytes.try_into().ok()?) as f64),
        8 => Some(f64::from_be_bytes(bytes.try_into().ok()?)),
        _ => None,
    }
}

fn clean_ebml_string(bytes: &[u8]) -> Option<String> {
    let trimmed = bytes.split(|&b| b == 0).next()?;
    let text = std::str::from_utf8(trimmed).ok()?.trim();
    if text.is_empty() {
        return None;
    }
    let clean: String = text.chars().filter(|c| !c.is_control()).take(160).collect();
    (!clean.is_empty()).then_some(clean)
}

fn matroska_codec_label(raw: &str) -> String {
    match raw {
        "V_VP8" => "VP8".into(),
        "V_VP9" => "VP9".into(),
        "V_AV1" => "AV1".into(),
        "V_MPEG4/ISO/AVC" => "H.264 / AVC".into(),
        "V_MPEGH/ISO/HEVC" => "H.265 / HEVC".into(),
        "A_OPUS" => "Opus".into(),
        "A_VORBIS" => "Vorbis".into(),
        "A_AAC" | "A_AAC/MPEG4/LC" => "AAC".into(),
        "A_FLAC" => "FLAC".into(),
        "A_AC3" => "AC-3".into(),
        "A_EAC3" => "E-AC-3".into(),
        "A_MPEG/L3" => "MP3".into(),
        "S_TEXT/UTF8" => "SRT".into(),
        "S_TEXT/WEBVTT" => "WebVTT".into(),
        "S_TEXT/ASS" | "S_TEXT/SSA" => "ASS / SSA".into(),
        other => other.to_owned(),
    }
}

fn ascii_fourcc(bytes: &[u8]) -> Option<String> {
    if bytes.len() == 4 && bytes.iter().all(|b| b.is_ascii_graphic() || *b == b' ') {
        Some(String::from_utf8_lossy(bytes).into_owned())
    } else {
        None
    }
}

fn format_fps(fps: f64) -> String {
    if (fps - fps.round()).abs() < 0.01 {
        format!("{} fps", fps.round() as u64)
    } else {
        format!("{fps:.2} fps")
    }
}

fn format_bitrate(bps: u64) -> String {
    if bps >= 1_000_000 {
        format!("{:.2} Mbps", bps as f64 / 1_000_000.0)
    } else if bps >= 1_000 {
        format!("{:.0} kbps", bps as f64 / 1_000.0)
    } else {
        format!("{bps} bps")
    }
}

fn format_track_counts(tracks: &[VideoTrack]) -> String {
    let mut video = 0usize;
    let mut audio = 0usize;
    let mut subtitle = 0usize;
    let mut other = 0usize;
    for t in tracks {
        match t.kind.as_str() {
            "Video" => video += 1,
            "Audio" => audio += 1,
            "Subtitle" => subtitle += 1,
            _ => other += 1,
        }
    }
    let mut parts = Vec::new();
    if video > 0 {
        parts.push(format!("{video} video"));
    }
    if audio > 0 {
        parts.push(format!("{audio} audio"));
    }
    if subtitle > 0 {
        parts.push(format!("{subtitle} subtitle"));
    }
    if other > 0 {
        parts.push(format!("{other} other"));
    }
    if parts.is_empty() {
        tracks.len().to_string()
    } else {
        format!("{} ({})", tracks.len(), parts.join(", "))
    }
}
