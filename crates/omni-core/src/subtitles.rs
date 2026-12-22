//! Bounded, local, read-only parsing and formatting for subtitle files (`.srt`, `.vtt`).
use anyhow::{Result, ensure};
use std::fmt::Write as _;

pub const MAX_CUES: usize = 5_000;
const MAX_CUE_TEXT_BYTES: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SubtitleFormat {
    Srt,
    Vtt,
}

impl SubtitleFormat {
    pub fn label(self) -> &'static str {
        match self {
            Self::Srt => "SubRip (SRT)",
            Self::Vtt => "WebVTT",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SubtitleCue {
    pub index: usize,
    pub id: Option<String>,
    pub start_ms: u64,
    pub end_ms: u64,
    pub start_raw: String,
    pub end_raw: String,
    pub text: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SubtitleDocument {
    pub format: SubtitleFormat,
    pub header: Option<String>,
    pub cues: Vec<SubtitleCue>,
    pub malformed_blocks: usize,
    pub truncated: bool,
    pub notes: usize,
    pub styles: usize,
}

impl SubtitleDocument {
    pub fn duration_ms(&self) -> Option<u64> {
        self.cues.iter().map(|c| c.end_ms).max()
    }

    pub fn words(&self) -> usize {
        self.cues
            .iter()
            .map(|c| c.text.split_whitespace().count())
            .sum()
    }

    pub fn span_label(&self) -> Option<String> {
        let first = self.cues.iter().map(|c| c.start_ms).min()?;
        let last = self.cues.iter().map(|c| c.end_ms).max()?;
        Some(format!(
            "{}–{}",
            crate::viewer::format_audio_time(first),
            crate::viewer::format_audio_time(last)
        ))
    }

    pub fn metadata_rows(&self) -> Vec<(String, String)> {
        let mut rows = vec![
            ("Subtitle format".into(), self.format.label().into()),
            (
                "Cues".into(),
                if self.truncated {
                    format!("{} (capped at {MAX_CUES})", self.cues.len())
                } else {
                    self.cues.len().to_string()
                },
            ),
        ];
        if let Some(span) = self.span_label() {
            rows.push(("Time span".into(), span));
        }
        if let Some(duration) = self.duration_ms() {
            rows.push((
                "Duration".into(),
                crate::viewer::format_audio_time(duration),
            ));
        }
        if self.notes > 0 {
            rows.push(("VTT notes".into(), self.notes.to_string()));
        }
        if self.styles > 0 {
            rows.push(("VTT style blocks".into(), self.styles.to_string()));
        }
        if self.malformed_blocks > 0 {
            rows.push(("Malformed blocks".into(), self.malformed_blocks.to_string()));
        }
        rows
    }

    pub fn format_snapshot(&self) -> String {
        let mut out = String::new();
        let cue_word = if self.cues.len() == 1 { "cue" } else { "cues" };
        let _ = write!(
            out,
            "{} · {} {cue_word}",
            self.format.label(),
            self.cues.len()
        );
        if let Some(span) = self.span_label() {
            let _ = write!(out, " · span {span}");
        }
        if self.malformed_blocks > 0 {
            let _ = write!(out, " · {} malformed", self.malformed_blocks);
        }
        if self.truncated {
            let _ = write!(out, " · capped at {MAX_CUES} cues");
        }
        out.push('\n');
        if let Some(header) = &self.header
            && !header.is_empty()
        {
            let _ = writeln!(out, "{header}");
        }
        if self.cues.is_empty() {
            out.push_str("\nNo valid subtitle cues found.\n");
            return out;
        }
        out.push('\n');
        for cue in &self.cues {
            let _ = write!(
                out,
                "#{}  {} → {}",
                cue.index,
                format_timestamp_ms(cue.start_ms),
                format_timestamp_ms(cue.end_ms)
            );
            if let Some(id) = &cue.id
                && id != &cue.index.to_string()
            {
                let _ = write!(out, "  [{id}]");
            }
            out.push('\n');
            if !cue.text.is_empty() {
                out.push_str(&cue.text);
                out.push('\n');
            }
            out.push('\n');
        }
        if self.truncated {
            let _ = writeln!(out, "… remaining cues omitted ({MAX_CUES} cue limit)");
        }
        out
    }

    pub fn plain_transcript(&self) -> String {
        let mut out = String::new();
        for cue in &self.cues {
            if cue.text.is_empty() {
                continue;
            }
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&cue.text);
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out
    }
}

pub fn parse(ext: &str, text: &str) -> Result<SubtitleDocument> {
    ensure!(
        text.len() <= crate::buffers::MAX_EDITABLE_BYTES,
        "Subtitle input exceeds the reading limit"
    );
    let format = if ext.eq_ignore_ascii_case("vtt") {
        SubtitleFormat::Vtt
    } else if ext.eq_ignore_ascii_case("srt") {
        SubtitleFormat::Srt
    } else if text
        .strip_prefix('\u{feff}')
        .unwrap_or(text)
        .trim_start()
        .starts_with("WEBVTT")
    {
        SubtitleFormat::Vtt
    } else {
        SubtitleFormat::Srt
    };
    let clean = text
        .strip_prefix('\u{feff}')
        .unwrap_or(text)
        .replace("\r\n", "\n")
        .replace('\r', "\n");

    let mut doc = SubtitleDocument {
        format,
        header: None,
        cues: Vec::new(),
        malformed_blocks: 0,
        truncated: false,
        notes: 0,
        styles: 0,
    };

    let mut blocks = split_blocks(&clean).peekable();
    if format == SubtitleFormat::Vtt {
        if let Some(first) = blocks.peek() {
            let first_line = first.first().copied().unwrap_or_default().trim();
            if let Some(rest) = first_line.strip_prefix("WEBVTT")
                && (rest.is_empty() || rest.starts_with([' ', '\t', '-', ':']))
            {
                let title = rest.trim_start_matches([' ', '\t', '-', ':']).trim();
                if !title.is_empty() {
                    doc.header = Some(title.chars().take(160).collect());
                }
                blocks.next();
            } else {
                doc.malformed_blocks += 1;
            }
        }
    }

    for block in blocks {
        if block.is_empty() {
            continue;
        }
        let first_trimmed = block[0].trim();
        if format == SubtitleFormat::Vtt {
            if first_trimmed == "NOTE" || first_trimmed.starts_with("NOTE ") {
                doc.notes += 1;
                continue;
            }
            if first_trimmed == "STYLE" || first_trimmed.starts_with("STYLE ") {
                doc.styles += 1;
                continue;
            }
            if first_trimmed == "REGION" || first_trimmed.starts_with("REGION ") {
                continue;
            }
        }
        let timing_idx = if block[0].contains("-->") {
            Some(0)
        } else if block.len() >= 2 && block[1].contains("-->") {
            Some(1)
        } else {
            None
        };
        let Some(timing_idx) = timing_idx else {
            doc.malformed_blocks += 1;
            continue;
        };
        let Some((start_ms, end_ms, start_raw, end_raw)) =
            parse_timing_line(block[timing_idx], format)
        else {
            doc.malformed_blocks += 1;
            continue;
        };
        if end_ms < start_ms {
            doc.malformed_blocks += 1;
            continue;
        }
        if doc.cues.len() >= MAX_CUES {
            doc.truncated = true;
            break;
        }
        let id = if timing_idx == 1 {
            let raw_id = block[0].trim();
            (!raw_id.is_empty()).then(|| raw_id.chars().take(80).collect())
        } else {
            None
        };
        let payload = clean_cue_lines(&block[timing_idx + 1..], format);
        let index = doc.cues.len() + 1;
        doc.cues.push(SubtitleCue {
            index,
            id,
            start_ms,
            end_ms,
            start_raw,
            end_raw,
            text: payload,
        });
    }

    Ok(doc)
}

fn split_blocks(text: &str) -> impl Iterator<Item = Vec<&str>> {
    let mut blocks = Vec::new();
    let mut current = Vec::new();
    for line in text.split('\n') {
        if line.trim().is_empty() {
            if !current.is_empty() {
                blocks.push(std::mem::take(&mut current));
            }
        } else {
            current.push(line);
        }
    }
    if !current.is_empty() {
        blocks.push(current);
    }
    blocks.into_iter()
}

fn parse_timing_line(line: &str, format: SubtitleFormat) -> Option<(u64, u64, String, String)> {
    let (left, right) = line.split_once("-->")?;
    let start_raw = left.trim();
    let end_raw = right.split_whitespace().next()?;
    let start_ms = parse_timestamp(start_raw, format)?;
    let end_ms = parse_timestamp(end_raw, format)?;
    Some((start_ms, end_ms, start_raw.to_owned(), end_raw.to_owned()))
}

fn parse_timestamp(raw: &str, format: SubtitleFormat) -> Option<u64> {
    let (hms, frac) = raw
        .split_once(',')
        .or_else(|| raw.split_once('.'))
        .unwrap_or((raw, "0"));
    if frac.is_empty() || frac.len() > 3 || !frac.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let millis: u64 = match frac.len() {
        1 => frac.parse::<u64>().ok()? * 100,
        2 => frac.parse::<u64>().ok()? * 10,
        3 => frac.parse::<u64>().ok()?,
        _ => return None,
    };
    let parts: Vec<&str> = hms.split(':').collect();
    let (hours, minutes, seconds) = match parts.as_slice() {
        [h, m, s] => (
            h.parse::<u64>().ok()?,
            m.parse::<u64>().ok()?,
            s.parse::<u64>().ok()?,
        ),
        [m, s] if format == SubtitleFormat::Vtt => {
            (0u64, m.parse::<u64>().ok()?, s.parse::<u64>().ok()?)
        }
        _ => return None,
    };
    if minutes >= 60 || seconds >= 60 {
        return None;
    }
    hours
        .checked_mul(3_600_000)?
        .checked_add(minutes.checked_mul(60_000)?)?
        .checked_add(seconds.checked_mul(1_000)?)?
        .checked_add(millis)
}

pub fn format_timestamp_ms(ms: u64) -> String {
    let millis = ms % 1000;
    let total_secs = ms / 1000;
    let secs = total_secs % 60;
    let mins = (total_secs / 60) % 60;
    let hours = total_secs / 3600;
    if hours > 0 {
        format!("{hours}:{mins:02}:{secs:02}.{millis:03}")
    } else {
        format!("{mins:02}:{secs:02}.{millis:03}")
    }
}

fn clean_cue_lines(lines: &[&str], format: SubtitleFormat) -> String {
    let mut out = String::new();
    for line in lines {
        if out.len() >= MAX_CUE_TEXT_BYTES {
            break;
        }
        let cleaned = strip_inline_tags(line, format);
        let trimmed = cleaned.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        let remaining = MAX_CUE_TEXT_BYTES.saturating_sub(out.len());
        let slice = &trimmed[..trimmed.floor_char_boundary(remaining.min(trimmed.len()))];
        out.push_str(slice);
    }
    out
}

fn strip_inline_tags(input: &str, format: SubtitleFormat) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '<' {
            let mut tag = String::new();
            let mut closed = false;
            for next in chars.by_ref() {
                if next == '>' {
                    closed = true;
                    break;
                }
                if tag.len() < 128 {
                    tag.push(next);
                }
            }
            if !closed {
                out.push('<');
                out.push_str(&tag);
                break;
            }
            // WebVTT voice span `<v Speaker Name>` becomes a readable speaker prefix.
            if format == SubtitleFormat::Vtt
                && let Some(rest) = tag.strip_prefix('v')
                && (rest.starts_with(' ') || rest.starts_with('.'))
            {
                let speaker = rest
                    .split_once(' ')
                    .map(|(_, name)| name.trim())
                    .unwrap_or_default();
                if !speaker.is_empty() {
                    out.push_str(speaker);
                    out.push_str(": ");
                }
            }
        } else {
            out.push(c);
        }
    }
    decode_entities(&out)
}

fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    s.replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_srt_with_bom_crlf_tags_and_entities() {
        let srt = "\u{feff}1\r\n00:00:01,500 --> 00:00:04,250 X1:0 X2:100\r\n<i>Hello</i> &amp; welcome!\r\nSecond line\r\n\r\n2\r\n00:01:02,000 --> 00:01:05,000\r\n<b>Done</b> &quot;now&quot;\r\n";
        let doc = parse("srt", srt).unwrap();
        assert_eq!(doc.format, SubtitleFormat::Srt);
        assert_eq!(doc.cues.len(), 2);
        assert_eq!(doc.malformed_blocks, 0);
        assert!(!doc.truncated);
        assert_eq!(doc.cues[0].start_ms, 1_500);
        assert_eq!(doc.cues[0].end_ms, 4_250);
        assert_eq!(doc.cues[0].text, "Hello & welcome!\nSecond line");
        assert_eq!(doc.cues[1].start_ms, 62_000);
        assert_eq!(doc.cues[1].text, "Done \"now\"");
        assert_eq!(doc.duration_ms(), Some(65_000));
        assert_eq!(doc.span_label().as_deref(), Some("0:01–1:05"));

        let snap = doc.format_snapshot();
        assert!(snap.contains("SubRip (SRT) · 2 cues · span 0:01–1:05"));
        assert!(snap.contains("#1  00:01.500 → 00:04.250"));
        assert!(snap.contains("Hello & welcome!"));
        assert_eq!(
            doc.plain_transcript(),
            "Hello & welcome!\nSecond line\nDone \"now\"\n"
        );
    }

    #[test]
    fn parses_vtt_header_notes_styles_voice_spans_and_short_timestamps() {
        let vtt = "WEBVTT - Demo Talk\n\nNOTE\nDraft comment ignored\n\nSTYLE\n::cue { color: white; }\n\nintro\n00:02.500 --> 00:05.000 align:start\n<v Alice>Good morning</v>\n\n01:00:00.000 --> 01:00:03.200\n<c.highlight>Hour mark</c>\n";
        let doc = parse("vtt", vtt).unwrap();
        assert_eq!(doc.format, SubtitleFormat::Vtt);
        assert_eq!(doc.header.as_deref(), Some("Demo Talk"));
        assert_eq!(doc.notes, 1);
        assert_eq!(doc.styles, 1);
        assert_eq!(doc.malformed_blocks, 0);
        assert_eq!(doc.cues.len(), 2);
        assert_eq!(doc.cues[0].id.as_deref(), Some("intro"));
        assert_eq!(doc.cues[0].text, "Alice: Good morning");
        assert_eq!(doc.cues[1].start_ms, 3_600_000);
        assert_eq!(doc.cues[1].text, "Hour mark");

        let snap = doc.format_snapshot();
        assert!(snap.contains("WebVTT · 2 cues"));
        assert!(snap.contains("Demo Talk"));
        assert!(snap.contains("[intro]"));
        assert!(snap.contains("Alice: Good morning"));
        assert!(snap.contains("1:00:00.000 → 1:00:03.200"));

        let rows = doc.metadata_rows();
        assert!(rows.contains(&("Subtitle format".into(), "WebVTT".into())));
        assert!(rows.contains(&("Cues".into(), "2".into())));
        assert!(rows.contains(&("VTT notes".into(), "1".into())));
    }

    #[test]
    fn tolerates_malformed_and_reversed_blocks_and_caps_cue_count() {
        let mixed = "1\n00:00:05,000 --> 00:00:02,000\nReversed\n\nnot a cue\n\n2\n00:00:06,000 --> 00:00:08,000\nValid\n";
        let doc = parse("srt", mixed).unwrap();
        assert_eq!(doc.cues.len(), 1);
        assert_eq!(doc.malformed_blocks, 2);
        assert_eq!(doc.cues[0].text, "Valid");
        assert!(doc.format_snapshot().contains("2 malformed"));

        let mut huge = String::new();
        for i in 0..=(MAX_CUES + 10) {
            let _ = writeln!(huge, "{}\n00:00:01,000 --> 00:00:02,000\nLine {i}\n", i + 1);
        }
        let capped = parse("srt", &huge).unwrap();
        assert_eq!(capped.cues.len(), MAX_CUES);
        assert!(capped.truncated);
        assert!(capped.format_snapshot().contains("capped at 5000 cues"));
    }

    #[test]
    fn handles_empty_and_missing_vtt_header() {
        let empty = parse("srt", "   \n\n").unwrap();
        assert!(empty.cues.is_empty());
        assert!(empty.format_snapshot().contains("No valid subtitle cues"));
        assert_eq!(empty.plain_transcript(), "");

        let no_header = parse("vtt", "00:01.000 --> 00:02.000\nHello\n").unwrap();
        assert_eq!(no_header.malformed_blocks, 1);
        assert_eq!(no_header.cues.len(), 1);
    }
}
