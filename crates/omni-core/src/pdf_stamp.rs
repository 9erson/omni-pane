//! PDF stamping (#577): byte-level rewrites of a PDF with `lopdf`. One
//! [`Rewrite`] drives Apply to Document, Export Copy and the live preview, so
//! the three can never disagree.

pub(crate) mod font;
mod geometry;
mod headers;
mod image;
mod labels;
mod watermark;
pub(crate) mod write;

#[cfg(test)]
mod tests;

pub use font::{FontChoice, FontFamily};
pub use geometry::{PageFrame, Placed, place};
pub use headers::{HeaderFooter, ZONES, bates_job, bates_starts, expand};
pub use labels::{LabelStyle, PageLabelRange, read as read_page_labels, validate};
pub use watermark::{ImageWidth, Layer, Mark, Watermark};

use lopdf::Document;

/// A page of a larger document rendered on its own, for previews.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AsPage {
    /// Zero-based index in the real document.
    pub index: usize,
    pub count: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Rewrite {
    Watermark(Watermark),
    HeaderFooter(HeaderFooter),
    /// The whole `/PageLabels` tree; no page content changes.
    Labels(Vec<PageLabelRange>),
}

impl Rewrite {
    /// Naming suffix of an exported copy.
    pub fn suffix(&self) -> &'static str {
        match self {
            Self::Watermark(_) => "watermarked",
            Self::HeaderFooter(_) => "numbered",
            Self::Labels(_) => "labeled",
        }
    }

    /// Short description for status lines.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Watermark(_) => "Watermark",
            Self::HeaderFooter(_) => "Page numbers",
            Self::Labels(_) => "Page labels",
        }
    }

    /// Zero-based pages whose content this rewrite draws on.
    pub fn pages(&self, page_count: usize) -> Result<Vec<usize>, String> {
        match self {
            Self::Watermark(spec) => select_pages(&spec.pages, page_count),
            Self::HeaderFooter(spec) => spec.selected(page_count),
            Self::Labels(ranges) => validate(ranges, page_count).map(|()| Vec::new()),
        }
    }
}

/// Whether `paths` is a selection of several PDFs.
pub fn numberable(paths: &[std::path::PathBuf]) -> bool {
    paths.len() >= 2
        && paths
            .iter()
            .all(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf")))
}

/// The pages a range such as `2-4, 7, 9-end` names; blank means all.
pub fn select_pages(range: &str, page_count: usize) -> Result<Vec<usize>, String> {
    let range = range.to_ascii_lowercase().replace("end", "");
    let count = u32::try_from(page_count).map_err(|_| "Too many pages")?;
    let pages = crate::print_options::parse_page_range(&range, count)
        .map_err(|e| format!("Page range: {e}"))?;
    Ok(pages.into_iter().map(|p| p as usize - 1).collect())
}

/// `bytes` with `rewrite` applied to the whole document.
pub fn apply(bytes: &[u8], rewrite: &Rewrite) -> Result<Vec<u8>, String> {
    run(bytes, rewrite, None)
}

/// `bytes` is one page standing in for page `as_page.index` of a document;
/// pages outside the rewrite's range come back unchanged.
pub fn apply_preview(bytes: &[u8], rewrite: &Rewrite, as_page: AsPage) -> Result<Vec<u8>, String> {
    run(bytes, rewrite, Some(as_page))
}

fn load(bytes: &[u8]) -> Result<Document, String> {
    let doc = Document::load_mem(bytes).map_err(|_| "Cannot safely rewrite this PDF")?;
    if doc.is_encrypted() || doc.was_encrypted() {
        return Err("Protected PDF · it can't be changed".into());
    }
    Ok(doc)
}

fn run(bytes: &[u8], rewrite: &Rewrite, preview: Option<AsPage>) -> Result<Vec<u8>, String> {
    let mut doc = load(bytes)?;
    let ids: Vec<_> = doc.get_pages().into_values().collect();
    let count = preview.map_or(ids.len(), |p| p.count);
    // (document page index, object) pairs to draw on.
    let targets: Vec<(usize, lopdf::ObjectId)> = rewrite
        .pages(count)?
        .into_iter()
        .filter_map(|index| match preview {
            Some(p) => (p.index == index).then(|| ids.first().map(|&id| (index, id)))?,
            None => ids.get(index).map(|&id| (index, id)),
        })
        .collect();
    if targets.is_empty() && preview.is_none() && !matches!(rewrite, Rewrite::Labels(_)) {
        return Err("No page is in the range".into());
    }
    match rewrite {
        Rewrite::Watermark(spec) => watermark::stamp(&mut doc, &targets, spec)?,
        Rewrite::HeaderFooter(spec) => headers::stamp(&mut doc, &targets, count, spec)?,
        Rewrite::Labels(ranges) => labels::write(&mut doc, count, ranges)?,
    }
    let mut out = Vec::new();
    doc.save_to(&mut out)
        .map_err(|_| "Cannot write the stamped PDF")?;
    let reopened = Document::load_mem(&out).map_err(|_| "Cannot reopen the stamped PDF")?;
    if reopened.get_pages().len() != ids.len() {
        return Err("Could not verify the stamped PDF · nothing was changed".into());
    }
    Ok(out)
}
