//! Subtitle and watermark assets for FFmpeg (#648). Text never reaches a
//! filter string: watermarks and burned-in cues are drawn into PNGs beside the
//! staged output, and soft tracks are muxed from a normalized SRT rewritten
//! from the parsed cues. Nothing here depends on libass or drawtext.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::Path;

use image::{Rgba, RgbaImage, imageops};

use crate::subtitles::{self, SubtitleDocument};
use crate::watermark::{self, WatermarkSpec};

/// A cue ready to draw or mux, in output time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cue {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
}

/// Read and check an `.srt` or `.vtt` file before anything is spawned.
pub fn load_subtitles(path: &Path) -> Result<SubtitleDocument, String> {
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .filter(|e| e == "srt" || e == "vtt")
        .ok_or("Choose an .srt or .vtt subtitle file")?;
    let size = std::fs::metadata(path)
        .ok()
        .filter(std::fs::Metadata::is_file)
        .ok_or_else(|| format!("Subtitle file not found: {}", path.display()))?
        .len();
    if size > crate::buffers::MAX_EDITABLE_BYTES as u64 {
        return Err("The subtitle file is too large".into());
    }
    let text = std::fs::read(path)
        .map_err(|e| format!("Unreadable subtitle file: {e}"))
        .and_then(|bytes| {
            String::from_utf8(bytes).map_err(|_| "The subtitle file is not UTF-8 text".into())
        })?;
    let doc = subtitles::parse(&extension, &text).map_err(|e| format!("{e:#}"))?;
    if doc.malformed_blocks > 0 {
        return Err(format!(
            "Malformed subtitle file: {} block(s) could not be read",
            doc.malformed_blocks
        ));
    }
    if doc.truncated {
        return Err(format!(
            "Subtitle files are limited to {} cues",
            subtitles::MAX_CUES
        ));
    }
    if !doc
        .cues
        .iter()
        .any(|c| c.end_ms > c.start_ms && !plain(&c.text).is_empty())
    {
        return Err("The subtitle file has no cues".into());
    }
    Ok(doc)
}

/// Parsed cue text (the parser already drops tags and entities) without SRT
/// position overrides such as `{\\an8}`, or anything an SRT reads as timing.
fn plain(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find("{\\") {
        let Some(end) = rest[at..].find('}') else {
            break;
        };
        out.push_str(&rest[..at]);
        rest = &rest[at + end + 1..];
    }
    out.push_str(rest);
    out.replace("-->", "→")
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The cues inside the trimmed range `start..end`, shifted to output time.
pub fn cues(doc: &SubtitleDocument, start: u64, end: Option<u64>) -> Vec<Cue> {
    let mut cues: Vec<Cue> = doc
        .cues
        .iter()
        .filter_map(|cue| {
            let from = cue.start_ms.max(start);
            let to = end.map_or(cue.end_ms, |end| cue.end_ms.min(end));
            let text = plain(&cue.text);
            (to > from && !text.is_empty()).then(|| Cue {
                start_ms: from - start,
                end_ms: to - start,
                text,
            })
        })
        .collect();
    cues.sort_by_key(|c| c.start_ms);
    cues
}

pub fn to_srt(cues: &[Cue]) -> String {
    let stamp = |ms: u64| {
        format!(
            "{:02}:{:02}:{:02},{:03}",
            ms / 3_600_000,
            ms / 60_000 % 60,
            ms / 1000 % 60,
            ms % 1000
        )
    };
    let mut out = String::new();
    for (index, cue) in cues.iter().enumerate() {
        let _ = write!(
            out,
            "{}\n{} --> {}\n{}\n\n",
            index + 1,
            stamp(cue.start_ms),
            stamp(cue.end_ms),
            cue.text
        );
    }
    out
}

/// Consecutive spans and the text showing during each; `""` is a gap.
fn timeline(cues: &[Cue]) -> Vec<(u64, String)> {
    let mut edges: Vec<u64> = cues.iter().flat_map(|c| [c.start_ms, c.end_ms]).collect();
    edges.push(0);
    edges.sort_unstable();
    edges.dedup();
    let mut spans: Vec<(u64, String)> = Vec::new();
    let (mut next, mut active) = (0, Vec::<&Cue>::new());
    for pair in edges.windows(2) {
        let at = pair[0];
        while cues.get(next).is_some_and(|c| c.start_ms <= at) {
            active.push(&cues[next]);
            next += 1;
        }
        active.retain(|c| c.end_ms > at);
        let text = active
            .iter()
            .map(|c| c.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        match spans.last_mut() {
            Some((length, last)) if *last == text => *length += pair[1] - at,
            _ => spans.push((pair[1] - at, text)),
        }
    }
    spans
}

const WRAP_CHARS: usize = 60;
const MAX_LINES: usize = 8;

fn wrap(text: &str) -> Vec<String> {
    let mut lines = Vec::new();
    for source in text.lines() {
        let mut line = String::new();
        for word in source.split_whitespace() {
            let mut word: Vec<char> = word.chars().collect();
            if !line.is_empty() && line.chars().count() + 1 + word.len() > WRAP_CHARS {
                lines.push(std::mem::take(&mut line));
            }
            while word.len() > WRAP_CHARS {
                lines.push(word.drain(..WRAP_CHARS).collect());
            }
            if !line.is_empty() {
                line.push(' ');
            }
            line.extend(word);
        }
        if !line.is_empty() {
            lines.push(line);
        }
    }
    lines.truncate(MAX_LINES);
    lines
}

fn save(image: &RgbaImage, path: &Path) -> Result<(), String> {
    image.save(path).map_err(|e| e.to_string())
}

/// Draw the watermark onto a transparent `frame`-sized PNG.
pub fn watermark_png(spec: &WatermarkSpec, frame: (u32, u32), path: &Path) -> Result<(), String> {
    let mut canvas = RgbaImage::new(frame.0, frame.1);
    watermark::apply(&mut canvas, spec)?;
    save(&canvas, path)
}

/// Write the burned-in subtitle track: one PNG strip per distinct caption and
/// the concat list that times them. The strip sits at the bottom of the frame.
pub fn burn_track(
    cues: &[Cue],
    (width, height): (u32, u32),
    folder: &Path,
    cancelled: &dyn Fn() -> bool,
) -> Result<std::path::PathBuf, String> {
    if cues.is_empty() {
        return Err("No subtitle cue falls inside the video".into());
    }
    let spans = timeline(cues);
    let line = (height / 18).max(10);
    let pitch = line * 5 / 4;
    let margin = height / 24;
    let most = spans.iter().map(|(_, t)| wrap(t).len()).max().unwrap_or(1) as u32;
    let band = (most.max(1) * pitch + margin).min(height);

    let mut names: HashMap<&str, String> = HashMap::new();
    let mut list = String::from("ffconcat version 1.0\n");
    let mut last = String::new();
    for (length, text) in &spans {
        if cancelled() {
            return Err("Cancelled".into());
        }
        let name = match names.get(text.as_str()) {
            Some(name) => name.clone(),
            None => {
                let name = format!("caption-{}.png", names.len());
                save(
                    &strip(text, (width, height), band, line)?,
                    &folder.join(&name),
                )?;
                names.insert(text, name.clone());
                name
            }
        };
        let _ = write!(
            list,
            "file '{name}'\noption framerate 1000\nduration {}.{:03}\n",
            length / 1000,
            length % 1000
        );
        last = name;
    }
    // A blank tail clears the last caption; concat needs it listed to apply
    // the duration before it.
    let blank = "caption-blank.png";
    save(&RgbaImage::new(width, band), &folder.join(blank))?;
    if !last.is_empty() {
        let _ = write!(list, "file '{blank}'\noption framerate 1000\n");
    }
    let path = folder.join("captions.ffconcat");
    std::fs::write(&path, list).map_err(|e| e.to_string())?;
    Ok(path)
}

fn strip(
    text: &str,
    (width, height): (u32, u32),
    band: u32,
    line: u32,
) -> Result<RgbaImage, String> {
    let mut canvas = RgbaImage::new(width, band);
    let lines = wrap(text);
    let pitch = line * 5 / 4;
    let bottom = band.saturating_sub(height / 24);
    for (index, content) in lines.iter().enumerate() {
        let mark = watermark::text_mark(content, Some(line), [255, 255, 255], (width, height))?;
        let x = i64::from(width.saturating_sub(mark.width()) / 2);
        let y = i64::from(bottom) - i64::from((lines.len() - index) as u32 * pitch);
        let pad = line / 4;
        let mut backing = RgbaImage::from_pixel(
            (mark.width() + pad * 2).min(width),
            pitch,
            Rgba([0, 0, 0, 150]),
        );
        imageops::overlay(&mut backing, &mark, i64::from(pad), 0);
        imageops::overlay(&mut canvas, &backing, x - i64::from(pad), y);
    }
    Ok(canvas)
}

#[cfg(test)]
mod tests;
