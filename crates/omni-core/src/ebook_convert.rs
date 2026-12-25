//! Tier 3 e-book conversion (#635): `.mobi`, `.azw3`, `.pdb` and `.lrf`
//! through a local Calibre `ebook-convert`, run by the sandboxed engine
//! runner. Text and HTML come from the EPUB Calibre makes.

use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use crate::convert::FormatId;
use crate::tools::{ToolId, ToolLimits, ToolRegistry};

const LIMITS: ToolLimits = ToolLimits {
    timeout: Duration::from_secs(300),
    max_output_bytes: 512 * 1024 * 1024,
};

/// Convert `source` into the not yet existing `staged` file.
pub fn execute(
    tools: &ToolRegistry,
    source: &Path,
    target: FormatId,
    staged: &Path,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), String> {
    let text = |e: &dyn std::fmt::Display| e.to_string();
    // Engines run inside their own scratch folder.
    let source = std::path::absolute(source).map_err(|e| text(&e))?;
    let staged = std::path::absolute(staged).map_err(|e| text(&e))?;
    let direct = matches!(target, FormatId::Epub | FormatId::Pdf);
    let made = if direct {
        staged.clone()
    } else {
        staged.with_extension("calibre.epub")
    };
    tools
        .command(ToolId::Calibre)
        .map_err(|e| text(&e))?
        .arg(&source)
        .arg(&made)
        .output(&made)
        .run(&LIMITS, cancelled)
        .map_err(|e| text(&e))?;
    if !std::fs::metadata(&made).is_ok_and(|m| m.len() > 0) {
        return Err("Calibre produced no output".into());
    }
    if !direct {
        let bytes = from_epub(&made, target)?;
        std::fs::write(&staged, bytes).map_err(|e| text(&e))?;
        let _ = std::fs::remove_file(made);
    }
    Ok(())
}

/// An EPUB or FictionBook as plain text, Markdown or self-contained HTML.
pub fn from_epub(path: &Path, target: FormatId) -> Result<Vec<u8>, String> {
    use crate::pager::{EpubTextFormat, epub_book, export_book_text};
    let error = |e: anyhow::Error| format!("{e:#}");
    if target == FormatId::Html {
        return Ok(crate::epub_rich::document(path)
            .map_err(error)?
            .into_bytes());
    }
    let format = match target {
        FormatId::Markdown => EpubTextFormat::Markdown,
        FormatId::PlainText => EpubTextFormat::Text,
        _ => return Err("Unsupported e-book target".into()),
    };
    let cancelled = AtomicBool::new(false);
    let book = epub_book(path, &cancelled)
        .map_err(error)?
        .ok_or("Not an EPUB book")?;
    let order: Vec<_> = book
        .chapters
        .iter()
        .map(|c| (c.title.clone(), c.path.clone()))
        .collect();
    Ok(export_book_text(path, &order, format, &cancelled)
        .map_err(error)?
        .bytes)
}
