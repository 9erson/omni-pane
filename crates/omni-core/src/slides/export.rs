use super::error_text;
use super::*;
use std::io::{Read, Write};

fn slide_heading(index: usize, slide: &Slide) -> String {
    let hidden = if slide.hidden { " (hidden)" } else { "" };
    let title = slide.title.replace('\n', " ");
    if title.is_empty() {
        format!("Slide {}{hidden}", index + 1)
    } else {
        format!("Slide {}: {title}{hidden}", index + 1)
    }
}

/// Deck text is data: keep it from turning into Markdown or HTML structure.
fn escape(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    for (index, ch) in line.chars().enumerate() {
        let leading = index == 0 && matches!(ch, '#' | '-' | '+' | '=');
        if leading || matches!(ch, '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

pub fn to_markdown(deck: &Deck) -> String {
    let mut out = String::new();
    for (index, slide) in deck.slides.iter().enumerate() {
        out.push_str(&format!("## {}\n\n", escape(&slide_heading(index, slide))));
        for paragraph in &slide.body {
            for line in paragraph.lines() {
                out.push_str(&format!("{}\n", escape(line.trim())));
            }
            out.push('\n');
        }
        if !slide.notes.is_empty() {
            out.push_str("### Speaker notes\n\n");
            for paragraph in &slide.notes {
                for line in paragraph.lines() {
                    out.push_str(&format!("{}\n", escape(line.trim())));
                }
                out.push('\n');
            }
        }
    }
    out
}

pub fn to_text(deck: &Deck) -> String {
    let mut out = String::new();
    for (index, slide) in deck.slides.iter().enumerate() {
        out.push_str(&format!("{}\n\n", slide_heading(index, slide)));
        for paragraph in &slide.body {
            out.push_str(&format!("{paragraph}\n"));
        }
        if !slide.notes.is_empty() {
            out.push_str("\nSpeaker notes:\n");
            for paragraph in &slide.notes {
                out.push_str(&format!("{paragraph}\n"));
            }
        }
        out.push('\n');
    }
    out
}

/// Write the deck's text and notes into the not yet existing `staged` file.
pub fn export_text(source: &Path, staged: &Path, markdown: bool) -> Result<(), String> {
    let deck = read_deck(source)?;
    if deck.truncated {
        return Err(format!("The deck has more than {MAX_SLIDES} slides"));
    }
    let text = if markdown {
        to_markdown(&deck)
    } else {
        to_text(&deck)
    };
    std::fs::write(staged, text).map_err(|e| e.to_string())
}

/// Copy every embedded media member into a ZIP at `staged`. Returns the count.
pub fn export_media_zip(
    source: &Path,
    staged: &Path,
    cancelled: &dyn Fn() -> bool,
) -> Result<usize, String> {
    let deck = read_deck(source)?;
    if deck.media.is_empty() {
        return Err("The presentation has no embedded media".into());
    }
    let mut package = super::parse::open(source)?;
    let file = std::fs::File::create_new(staged).map_err(|e| error_text(&e))?;
    let mut out = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default().large_file(true);
    let mut taken = std::collections::HashSet::new();
    let mut budget = MAX_MEDIA_BYTES;
    let mut buffer = vec![0; 64 * 1024];
    for media in &deck.media {
        // Base names only, so no member can escape on extraction.
        let base = media.name.rsplit(['/', '\\']).next().unwrap_or_default();
        let base = if matches!(base, "" | "." | "..") {
            "media"
        } else {
            base
        };
        let name = crate::archive_create::unique_name(base, &mut taken);
        let mut entry = package.by_name(&media.name).map_err(|e| error_text(&e))?;
        out.start_file(name, options).map_err(|e| error_text(&e))?;
        loop {
            if cancelled() {
                return Err("Cancelled".into());
            }
            let read = entry.read(&mut buffer).map_err(|e| error_text(&e))?;
            if read == 0 {
                break;
            }
            budget = budget
                .checked_sub(read as u64)
                .ok_or("The embedded media is larger than the safety limit")?;
            out.write_all(&buffer[..read]).map_err(|e| error_text(&e))?;
        }
    }
    out.finish().map_err(|e| error_text(&e))?;
    Ok(deck.media.len())
}
