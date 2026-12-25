//! `ffprobe` stream inspection (#638): one hardened run, parsed into the
//! facts the planner and the Inspector need.

use std::path::Path;
use std::time::Duration;

use serde_json::Value;

use crate::tools::{ToolId, ToolLimits, ToolRegistry};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamKind {
    Video,
    Audio,
    Subtitle,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Stream {
    pub index: u32,
    pub kind: StreamKind,
    pub codec: String,
    pub width: u32,
    pub height: u32,
    pub fps: Option<f64>,
    pub pix_fmt: Option<String>,
    pub bit_rate: Option<u64>,
    pub channels: u32,
    pub sample_rate: Option<u32>,
    pub language: Option<String>,
    /// Cover art stored as a video stream.
    pub attached_pic: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MediaInfo {
    pub duration_ms: Option<u64>,
    pub bit_rate: Option<u64>,
    pub streams: Vec<Stream>,
}

impl MediaInfo {
    /// The picture stream, skipping cover art.
    pub fn video(&self) -> Option<&Stream> {
        self.streams
            .iter()
            .find(|s| s.kind == StreamKind::Video && !s.attached_pic)
    }

    pub fn of_kind(&self, kind: StreamKind) -> impl Iterator<Item = &Stream> {
        self.streams.iter().filter(move |s| s.kind == kind)
    }

    /// Inspector rows.
    pub fn rows(&self) -> Vec<(String, String)> {
        let mut rows = Vec::new();
        if let Some(ms) = self.duration_ms {
            rows.push((
                "Stream duration".into(),
                crate::viewer::format_audio_time(ms),
            ));
        }
        if let Some(rate) = self.bit_rate {
            rows.push(("Overall bitrate".into(), kbps(rate)));
        }
        let mut counts = [0usize; 3];
        for stream in self.streams.iter().filter(|s| !s.attached_pic) {
            let (slot, name) = match stream.kind {
                StreamKind::Video => (0, "Video"),
                StreamKind::Audio => (1, "Audio"),
                StreamKind::Subtitle => (2, "Subtitle"),
            };
            counts[slot] += 1;
            let mut parts = vec![stream.codec.clone()];
            match stream.kind {
                StreamKind::Video => {
                    if stream.width > 0 && stream.height > 0 {
                        parts.push(format!("{}×{}", stream.width, stream.height));
                    }
                    if let Some(fps) = stream.fps {
                        let text = format!("{fps:.3}");
                        let text = text.trim_end_matches('0').trim_end_matches('.');
                        parts.push(format!("{text} fps"));
                    }
                    parts.extend(stream.pix_fmt.clone());
                }
                StreamKind::Audio => {
                    if stream.channels > 0 {
                        parts.push(format!("{} ch", stream.channels));
                    }
                    parts.extend(stream.sample_rate.map(|hz| format!("{hz} Hz")));
                }
                StreamKind::Subtitle => {}
            }
            parts.extend(stream.bit_rate.map(kbps));
            parts.extend(stream.language.clone().filter(|l| l != "und"));
            rows.push((format!("{name} {}", counts[slot]), parts.join(" · ")));
        }
        rows
    }
}

fn kbps(bits_per_second: u64) -> String {
    format!("{} kbps", bits_per_second / 1000)
}

/// Parse `-print_format json -show_format -show_streams` output.
pub fn parse(json: &[u8]) -> Result<MediaInfo, String> {
    let root: Value =
        serde_json::from_slice(json).map_err(|e| format!("Unreadable FFprobe output: {e}"))?;
    let number = |value: &Value| -> Option<f64> {
        value
            .as_f64()
            .or_else(|| value.as_str()?.parse().ok())
            .filter(|n| n.is_finite() && *n >= 0.0)
    };
    let streams = root["streams"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter_map(|s| {
            let kind = match s["codec_type"].as_str()? {
                "video" => StreamKind::Video,
                "audio" => StreamKind::Audio,
                "subtitle" => StreamKind::Subtitle,
                _ => return None,
            };
            let text = |v: &Value| v.as_str().map(str::to_owned);
            Some(Stream {
                index: s["index"].as_u64()? as u32,
                kind,
                codec: text(&s["codec_name"]).unwrap_or_else(|| "unknown".into()),
                width: s["width"].as_u64().unwrap_or(0) as u32,
                height: s["height"].as_u64().unwrap_or(0) as u32,
                fps: s["avg_frame_rate"].as_str().and_then(ratio),
                pix_fmt: text(&s["pix_fmt"]),
                bit_rate: number(&s["bit_rate"]).map(|n| n as u64),
                channels: s["channels"].as_u64().unwrap_or(0) as u32,
                sample_rate: number(&s["sample_rate"]).map(|n| n as u32),
                language: text(&s["tags"]["language"]),
                attached_pic: s["disposition"]["attached_pic"].as_u64() == Some(1),
            })
        })
        .collect();
    Ok(MediaInfo {
        duration_ms: number(&root["format"]["duration"]).map(|s| (s * 1000.0).round() as u64),
        bit_rate: number(&root["format"]["bit_rate"]).map(|n| n as u64),
        streams,
    })
}

/// `30000/1001` as frames per second.
fn ratio(text: &str) -> Option<f64> {
    let (top, bottom) = text.split_once('/')?;
    let value = top.parse::<f64>().ok()? / bottom.parse::<f64>().ok()?;
    (value.is_finite() && value > 0.0).then_some(value)
}

/// Run FFprobe over a local file. Blocking: call off the main thread.
pub fn probe(
    registry: &ToolRegistry,
    path: &Path,
    cancelled: &dyn Fn() -> bool,
) -> Result<MediaInfo, String> {
    let path = std::path::absolute(path).map_err(|e| e.to_string())?;
    let limits = ToolLimits {
        timeout: Duration::from_secs(60),
        max_output_bytes: 8 * 1024 * 1024,
    };
    let output = registry
        .command(ToolId::Ffprobe)
        .map_err(|e| e.to_string())?
        .args(["-print_format", "json", "-show_format", "-show_streams"])
        .arg("-i")
        .arg(&path)
        .run(&limits, cancelled)
        .map_err(|e| e.to_string())?;
    parse(&output.stdout)
}
