//! Font inspection, specimen drawing and web-font conversion (#636).
//!
//! TTF/OTF, WOFF and WOFF2 wrap the same SFNT tables, so those conversions
//! are lossless and built in. Changing outlines, EOT and subsetting use the
//! optional local FontForge and `pyftsubset` engines. Sources are only read.

mod convert;
#[doc(hidden)]
pub mod fixtures;
mod info;
mod specimen;
#[cfg(test)]
mod tests;

pub use convert::{
    SUBSET_CHOICES, bounds_errors, convert, convert_file, encode_eot, parse_unicode_ranges,
    sfnt_tables, subset_unicodes, to_sfnt,
};
pub use info::{FontAxis, FontInfo, inspect};
pub use specimen::{
    CHARSET_PAGE, DEFAULT_PREVIEW, MAX_PREVIEW_CHARS, SIZE_LADDER, charset_pages, render_charset,
    render_waterfall,
};

use std::io::Read;
use std::path::Path;

/// Largest font file read, and largest SFNT a web font may expand to.
pub const MAX_FONT_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FontContainer {
    TrueType,
    OpenTypeCff,
    Collection,
    Woff,
    Woff2,
}

impl FontContainer {
    pub fn label(self) -> &'static str {
        match self {
            Self::TrueType => "TrueType",
            Self::OpenTypeCff => "OpenType (CFF)",
            Self::Collection => "TrueType Collection",
            Self::Woff => "WOFF",
            Self::Woff2 => "WOFF2",
        }
    }
}

/// What the bytes are, by signature.
pub fn container(bytes: &[u8]) -> Option<FontContainer> {
    Some(match bytes.get(..4)? {
        [0, 1, 0, 0] | b"true" => FontContainer::TrueType,
        b"OTTO" => FontContainer::OpenTypeCff,
        b"ttcf" => FontContainer::Collection,
        b"wOFF" => FontContainer::Woff,
        b"wOF2" => FontContainer::Woff2,
        _ => return None,
    })
}

/// Whether the name is one the Font viewer opens.
pub fn is_font_path(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        ["ttf", "otf", "ttc", "woff", "woff2"]
            .iter()
            .any(|known| e.eq_ignore_ascii_case(known))
    })
}

/// The whole file, refusing anything over [`MAX_FONT_BYTES`].
pub fn read(path: &Path) -> Result<Vec<u8>, String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    file.take(MAX_FONT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_FONT_BYTES {
        return Err("Font files over 64 MB are not supported".into());
    }
    Ok(bytes)
}
