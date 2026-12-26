//! Read-only presentations (#634): a bounded PPTX/ODP reader, Markdown, text
//! and media-ZIP exports, and the optional LibreOffice renderer.
//!
//! Every part is inflated under a byte cap whatever its header declares, and
//! sources are only read.

mod convert;
mod export;
#[doc(hidden)]
pub mod fixtures;
pub mod office;
mod parse;
#[cfg(test)]
pub(crate) mod tests;

pub use convert::convert;
pub use export::{export_media_zip, export_text, to_markdown, to_text};
pub use parse::{embedded_thumbnail, read_deck};

use std::path::Path;

/// Largest presentation file opened.
pub const MAX_FILE_BYTES: u64 = 512 * 1024 * 1024;
/// Most ZIP members a package may hold.
pub const MAX_ENTRIES: usize = 10_000;
/// Largest single XML part, inflated.
pub const MAX_XML_BYTES: u64 = 16 * 1024 * 1024;
/// Most XML inflated from one package.
pub const MAX_TOTAL_XML_BYTES: u64 = 96 * 1024 * 1024;
/// Most slides read; a longer deck is marked truncated.
pub const MAX_SLIDES: usize = 2_000;
/// Most media bytes written into one export.
pub const MAX_MEDIA_BYTES: u64 = 2 * 1024 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeckFormat {
    Pptx,
    Odp,
}

impl DeckFormat {
    pub fn label(self) -> &'static str {
        match self {
            Self::Pptx => "PPTX",
            Self::Odp => "ODP",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Slide {
    pub title: String,
    /// Body paragraphs, in document order.
    pub body: Vec<String>,
    /// Speaker-note paragraphs.
    pub notes: Vec<String>,
    /// Pictures, audio and video the slide refers to.
    pub media: usize,
    pub hidden: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MediaEntry {
    /// Member name inside the package.
    pub name: String,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Deck {
    pub format: DeckFormat,
    pub slides: Vec<Slide>,
    pub media: Vec<MediaEntry>,
    pub truncated: bool,
}

/// Whether the name is a presentation by extension. `.ppt` and `.key` also
/// need matching content: see [`crate::viewer::detect_kind_from_bytes`].
pub fn is_package_path(path: &Path) -> bool {
    has_extension(path, &["pptx", "ppsx", "odp"])
}

pub(crate) fn has_extension(path: &Path, known: &[&str]) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| known.iter().any(|k| e.eq_ignore_ascii_case(k)))
}

/// An error's text, for the `map_err`s over the module's varied error types.
fn error_text<E: std::fmt::Display>(e: &E) -> String {
    e.to_string()
}
