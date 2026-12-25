//! Comparing two PDFs (#599, #601): page alignment that survives inserted and
//! removed pages, a word diff mapped back onto page rectangles, the RGBA pixel
//! comparator and the report. GPUI- and PDFium-free: the caller supplies each
//! page's text layout and rasters.

use std::collections::HashSet;
use std::fmt::Write as _;

use similar::{Algorithm, DiffTag, capture_diff_slices};

use crate::pdf_selection::{PageTextLayout, Selection, SelectionRect, selection_rects};

/// `Compare Selected PDFs` takes exactly two PDF files.
pub fn selection_applicable(paths: &[std::path::PathBuf]) -> bool {
    paths.len() == 2 && crate::pdf_compress::selection_applicable(paths)
}

/// Longer documents are refused: alignment is quadratic in the page count.
pub const MAX_PAGES: usize = 2000;
/// Below this word overlap two pages are not the same page.
const SAME_PAGE: f32 = 0.3;

/// One row of the alignment; at least one side is present.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PagePair {
    pub a: Option<usize>,
    pub b: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeKind {
    Added,
    Removed,
    Modified,
}

impl ChangeKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Added => "Added",
            Self::Removed => "Removed",
            Self::Modified => "Changed",
        }
    }
}

/// One edit, with where it sits on each side.
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    pub kind: ChangeKind,
    /// Index into [`TextComparison::pairs`].
    pub pair: usize,
    pub page_a: Option<usize>,
    pub page_b: Option<usize>,
    pub before: String,
    pub after: String,
    pub rects_a: Vec<SelectionRect>,
    pub rects_b: Vec<SelectionRect>,
    /// The whole page exists on one side only.
    pub whole_page: bool,
}

impl Change {
    /// `p. 3`, `p. 3 → 4`, `B p. 5`.
    pub fn location(&self) -> String {
        match (self.page_a, self.page_b) {
            (Some(a), Some(b)) if a == b => format!("p. {}", a + 1),
            (Some(a), Some(b)) => format!("p. {} → {}", a + 1, b + 1),
            (Some(a), None) => format!("A p. {}", a + 1),
            (None, Some(b)) => format!("B p. {}", b + 1),
            (None, None) => String::new(),
        }
    }

    /// One line for lists.
    pub fn summary(&self) -> String {
        match self.kind {
            ChangeKind::Added => clip(&self.after),
            ChangeKind::Removed => clip(&self.before),
            ChangeKind::Modified => format!("{} → {}", clip(&self.before), clip(&self.after)),
        }
    }
}

fn clip(text: &str) -> String {
    const LIMIT: usize = 60;
    match text.char_indices().nth(LIMIT) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_owned(),
    }
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct TextComparison {
    pub pairs: Vec<PagePair>,
    pub changes: Vec<Change>,
}

impl TextComparison {
    /// `(added, removed, modified)`.
    pub fn counts(&self) -> (usize, usize, usize) {
        let of = |kind| self.changes.iter().filter(|c| c.kind == kind).count();
        (
            of(ChangeKind::Added),
            of(ChangeKind::Removed),
            of(ChangeKind::Modified),
        )
    }
}

/// A word and the byte range it covers in its page's text.
struct Word<'a> {
    text: &'a str,
    start: usize,
    end: usize,
}

fn words(text: &str) -> Vec<Word<'_>> {
    text.split(|c: char| c.is_whitespace() || c == '\0')
        .filter(|w| !w.is_empty())
        .map(|w| {
            let start = w.as_ptr() as usize - text.as_ptr() as usize;
            Word {
                text: w,
                start,
                end: start + w.len(),
            }
        })
        .collect()
}

fn fingerprint(page: &PageTextLayout) -> HashSet<String> {
    let lower: Vec<String> = words(&page.text)
        .iter()
        .map(|w| w.text.to_lowercase())
        .collect();
    // Word pairs keep two pages of the same vocabulary apart.
    lower
        .windows(2)
        .map(|w| w.join(" "))
        .chain(lower.iter().cloned())
        .collect()
}

fn similarity(a: &HashSet<String>, b: &HashSet<String>) -> f32 {
    if a.is_empty() && b.is_empty() {
        // Scans without text pair up by position.
        return SAME_PAGE;
    }
    let shared = a.intersection(b).count();
    2.0 * shared as f32 / (a.len() + b.len()) as f32
}

/// Match pages by their words, keeping both orders. Unmatched runs that sit
/// between the same two matches are paired by position, so a rewritten page
/// reads as changed; what is left over was inserted or removed.
pub fn align_pages(a: &[PageTextLayout], b: &[PageTextLayout]) -> Vec<PagePair> {
    let fa: Vec<_> = a.iter().map(fingerprint).collect();
    let fb: Vec<_> = b.iter().map(fingerprint).collect();
    let (n, m) = (fa.len(), fb.len());
    let width = m + 1;
    let mut best = vec![0f32; (n + 1) * width];
    let mut score = vec![0f32; n * m];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            let s = similarity(&fa[i], &fb[j]);
            score[i * m + j] = s;
            let skip = best[(i + 1) * width + j].max(best[i * width + j + 1]);
            best[i * width + j] = if s >= SAME_PAGE {
                skip.max(s + best[(i + 1) * width + j + 1])
            } else {
                skip
            };
        }
    }
    let mut pairs = Vec::with_capacity(n.max(m));
    let (mut i, mut j) = (0, 0);
    let (mut from_a, mut from_b) = (0, 0);
    let flush =
        |pairs: &mut Vec<PagePair>, a: std::ops::Range<usize>, b: std::ops::Range<usize>| {
            for k in 0..a.len().max(b.len()) {
                pairs.push(PagePair {
                    a: (k < a.len()).then(|| a.start + k),
                    b: (k < b.len()).then(|| b.start + k),
                });
            }
        };
    while i < n && j < m {
        let s = score[i * m + j];
        if s >= SAME_PAGE && best[i * width + j] == s + best[(i + 1) * width + j + 1] {
            flush(&mut pairs, from_a..i, from_b..j);
            pairs.push(PagePair {
                a: Some(i),
                b: Some(j),
            });
            i += 1;
            j += 1;
            (from_a, from_b) = (i, j);
        } else if best[i * width + j] == best[(i + 1) * width + j] {
            i += 1;
        } else {
            j += 1;
        }
    }
    flush(&mut pairs, from_a..n, from_b..m);
    pairs
}

fn span(page: &PageTextLayout, words: &[Word<'_>]) -> (String, Vec<SelectionRect>) {
    let (Some(first), Some(last)) = (words.first(), words.last()) else {
        return (String::new(), Vec::new());
    };
    let text = words.iter().map(|w| w.text).collect::<Vec<_>>().join(" ");
    let rects = selection_rects(
        page,
        Selection {
            start: first.start,
            end: last.end,
        },
    );
    (text, rects.into_iter().map(|r| r.rect).collect())
}

/// Align the pages and list every inserted, removed and replaced passage in
/// reading order.
pub fn compare_text(a: &[PageTextLayout], b: &[PageTextLayout]) -> TextComparison {
    let pairs = align_pages(a, b);
    let mut changes = Vec::new();
    for (index, pair) in pairs.iter().enumerate() {
        match (pair.a, pair.b) {
            (Some(ia), Some(ib)) => {
                let (wa, wb) = (words(&a[ia].text), words(&b[ib].text));
                let ta: Vec<&str> = wa.iter().map(|w| w.text).collect();
                let tb: Vec<&str> = wb.iter().map(|w| w.text).collect();
                for op in capture_diff_slices(Algorithm::Patience, &ta, &tb) {
                    let kind = match op.tag() {
                        DiffTag::Equal => continue,
                        DiffTag::Insert => ChangeKind::Added,
                        DiffTag::Delete => ChangeKind::Removed,
                        DiffTag::Replace => ChangeKind::Modified,
                    };
                    let (before, rects_a) = span(&a[ia], &wa[op.old_range()]);
                    let (after, rects_b) = span(&b[ib], &wb[op.new_range()]);
                    changes.push(Change {
                        kind,
                        pair: index,
                        page_a: pair.a,
                        page_b: pair.b,
                        before,
                        after,
                        rects_a,
                        rects_b,
                        whole_page: false,
                    });
                }
            }
            (ia, ib) => {
                let page = ia.map(|i| &a[i]).or_else(|| ib.map(|i| &b[i]));
                let Some(page) = page else { continue };
                let (text, rects) = span(page, &words(&page.text));
                let removed = ia.is_some();
                changes.push(Change {
                    kind: if removed {
                        ChangeKind::Removed
                    } else {
                        ChangeKind::Added
                    },
                    pair: index,
                    page_a: ia,
                    page_b: ib,
                    before: if removed { text.clone() } else { String::new() },
                    after: if removed { String::new() } else { text },
                    rects_a: if removed { rects.clone() } else { Vec::new() },
                    rects_b: if removed { Vec::new() } else { rects },
                    whole_page: true,
                });
            }
        }
    }
    TextComparison { pairs, changes }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReportFormat {
    Markdown,
    Text,
}

impl ReportFormat {
    pub fn from_path(path: &std::path::Path) -> Self {
        match path.extension().and_then(|e| e.to_str()) {
            Some(e) if e.eq_ignore_ascii_case("txt") => Self::Text,
            _ => Self::Markdown,
        }
    }
}

/// Keep document text from being read as Markdown.
fn escape(text: &str) -> String {
    text.chars()
        .flat_map(|c| {
            let special = matches!(
                c,
                '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '#' | '|'
            );
            special.then_some('\\').into_iter().chain([c])
        })
        .collect()
}

/// Every change, grouped by aligned page.
pub fn report(
    name_a: &str,
    name_b: &str,
    comparison: &TextComparison,
    format: ReportFormat,
) -> String {
    let markdown = format == ReportFormat::Markdown;
    let text = |t: &str| if markdown { escape(t) } else { t.to_owned() };
    let heading = |level: &str, title: &str| {
        if markdown {
            format!("{level} {title}\n\n")
        } else {
            format!("{title}\n\n")
        }
    };
    let (added, removed, modified) = comparison.counts();
    let mut out = heading("#", "Comparison report");
    let _ = writeln!(out, "- A: {}\n- B: {}", text(name_a), text(name_b));
    let _ = writeln!(
        out,
        "- {added} added, {removed} removed, {modified} changed\n"
    );
    out.push_str(&heading("##", "Text changes"));
    if comparison.changes.is_empty() {
        out.push_str("No text differences.\n");
        return out;
    }
    let mut current = None;
    for change in &comparison.changes {
        if current != Some(change.pair) {
            if current.is_some() {
                out.push('\n');
            }
            current = Some(change.pair);
            let title = match (change.page_a, change.page_b) {
                (Some(a), Some(b)) => format!("A page {} / B page {}", a + 1, b + 1),
                (Some(a), None) => format!("A page {} (removed page)", a + 1),
                (None, Some(b)) => format!("B page {} (inserted page)", b + 1),
                (None, None) => continue,
            };
            out.push_str(&heading("###", &title));
        }
        let line = match change.kind {
            ChangeKind::Added => format!("Added: {}", text(&change.after)),
            ChangeKind::Removed => format!("Removed: {}", text(&change.before)),
            ChangeKind::Modified => format!(
                "Changed: {} → {}",
                text(&change.before),
                text(&change.after)
            ),
        };
        let _ = writeln!(out, "- {line}");
    }
    out
}

#[cfg(test)]
mod tests;
