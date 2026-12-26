//! Comparing two PDFs (#599, #601): page alignment that survives inserted and
//! removed pages, a word diff mapped back onto page rectangles, the RGBA pixel
//! comparator and the report. GPUI- and PDFium-free: the caller supplies each
//! page's text layout and rasters.

use std::fmt::Write as _;

#[cfg(test)]
use image::Rgba;
use image::RgbaImage;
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

/// FNV-1a over bytes, seeded so unigrams and bigrams share one mixer.
const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x100_0000_01b3;

fn fnv1a(seed: u64, bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .fold(seed, |h, b| (h ^ u64::from(*b)).wrapping_mul(FNV_PRIME))
}

/// splitmix64 finalizer, so near-identical words spread over the whole range.
fn avalanche(mut h: u64) -> u64 {
    h ^= h >> 30;
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^= h >> 31;
    h
}

/// The hash of one word lowercased, without building the lowercase copy.
fn word_hash(word: &str) -> u64 {
    let mut h = FNV_OFFSET;
    for c in word.chars().flat_map(char::to_lowercase) {
        let mut buf = [0u8; 4];
        h = fnv1a(h, c.encode_utf8(&mut buf).as_bytes());
    }
    avalanche(h)
}

/// One page's fingerprint: every word and word pair hashed once, kept as a
/// sorted vector for exact overlap counts and a 4096-bit summary for a cheap
/// upper bound on the overlap of two pages that share nothing.
struct Fingerprints {
    /// Sorted, deduplicated unigram and bigram hashes.
    sorted: Vec<u64>,
    bits: [u64; 64],
    bits_count: u32,
}

impl Fingerprints {
    fn of(page: &PageTextLayout) -> Self {
        let word_hashes: Vec<u64> = words(&page.text)
            .iter()
            .map(|w| word_hash(w.text))
            .collect();
        // Word pairs keep two pages of the same vocabulary apart.
        let mut hashes: Vec<u64> = word_hashes.clone();
        hashes.extend(
            word_hashes
                .windows(2)
                .map(|pair| avalanche(fnv1a(pair[0], &pair[1].to_le_bytes()))),
        );
        let mut bits = [0u64; 64];
        for &h in &hashes {
            let slot = (h % 4096) as usize;
            bits[slot / 64] |= 1 << (slot % 64);
        }
        hashes.sort_unstable();
        hashes.dedup();
        Fingerprints {
            bits_count: bits.iter().map(|b| b.count_ones()).sum(),
            bits,
            sorted: hashes,
        }
    }
}

fn similarity(a: &Fingerprints, b: &Fingerprints) -> f32 {
    if a.sorted.is_empty() && b.sorted.is_empty() {
        // Scans without text pair up by position.
        return SAME_PAGE;
    }
    // Shared summary bits bound the shared words from above (shared words
    // imply shared bits, and the bit counts never exceed the set sizes), so a
    // summary Dice below the threshold rules the pair out without a merge.
    let shared_bits = a
        .bits
        .iter()
        .zip(b.bits)
        .map(|(&x, y)| (x & y).count_ones())
        .sum::<u32>();
    let bound = 2.0 * shared_bits as f32 / (a.bits_count + b.bits_count) as f32;
    if bound < SAME_PAGE {
        return bound;
    }
    let shared = a
        .sorted
        .iter()
        .filter(|h| b.sorted.binary_search(h).is_ok())
        .count();
    2.0 * shared as f32 / (a.sorted.len() + b.sorted.len()) as f32
}

/// Match pages by their words, keeping both orders. Unmatched runs that sit
/// between the same two matches are paired by position, so a rewritten page
/// reads as changed; what is left over was inserted or removed.
pub fn align_pages(a: &[PageTextLayout], b: &[PageTextLayout]) -> Vec<PagePair> {
    let fa: Vec<_> = a.iter().map(Fingerprints::of).collect();
    let fb: Vec<_> = b.iter().map(Fingerprints::of).collect();
    let (n, m) = (fa.len(), fb.len());
    let width = m + 1;
    let mut best = vec![0f32; (n + 1) * width];
    let mut score = vec![0f32; n * m];
    {
        // Every cell is independent, so wide comparisons fill the score
        // matrix across threads; the walk itself stays sequential.
        let wide = n.saturating_mul(m) >= 256 * 1024;
        let threads = if wide {
            std::thread::available_parallelism().map_or(1, |p| p.get().min(16).min(n.max(1)))
        } else {
            1
        };
        if threads <= 1 {
            for i in 0..n {
                for (j, cell) in score[i * m..(i + 1) * m].iter_mut().enumerate() {
                    *cell = similarity(&fa[i], &fb[j]);
                }
            }
        } else {
            std::thread::scope(|scope| {
                let chunk = n.div_ceil(threads);
                let mut slice = &mut score[..];
                let mut start = 0;
                while start < n {
                    let upto = (start + chunk).min(n);
                    let (head, tail) = slice.split_at_mut((upto - start) * m);
                    let (fa, fb) = (&fa, &fb);
                    scope.spawn(move || {
                        for i in start..upto {
                            let row = &mut head[(i - start) * m..(i - start + 1) * m];
                            for (j, cell) in row.iter_mut().enumerate() {
                                *cell = similarity(&fa[i], &fb[j]);
                            }
                        }
                    });
                    start = upto;
                    slice = tail;
                }
            });
        }
    }
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            let s = score[i * m + j];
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

/// Channel differences up to this are antialiasing, not edits.
pub const PIXEL_TOLERANCE: u8 = 40;

/// How [`overlay`] draws a page pair.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OverlayStyle {
    /// 0 shows only A, 0.5 both in full, 1 only B.
    pub blend: f32,
    /// Fade what did not change nearly away.
    pub diffs_only: bool,
    pub tolerance: u8,
}

impl Default for OverlayStyle {
    fn default() -> Self {
        Self {
            blend: 0.5,
            diffs_only: false,
            tolerance: PIXEL_TOLERANCE,
        }
    }
}

pub struct Overlay {
    pub image: RgbaImage,
    /// Changed pixels over all pixels of the larger canvas.
    pub changed: f32,
}

/// The pixel as seen on white paper.
#[inline]
fn on_white_px(px: &[u8]) -> [u8; 3] {
    let a = px[3];
    if a == 255 {
        return [px[0], px[1], px[2]];
    }
    let a32 = u32::from(a);
    let inv = 255 * (255 - a32);
    [
        ((u32::from(px[0]) * a32 + inv) / 255) as u8,
        ((u32::from(px[1]) * a32 + inv) / 255) as u8,
        ((u32::from(px[2]) * a32 + inv) / 255) as u8,
    ]
}

/// Fixed-point Rec. 601 ink density (0 = white, 255 = black).
#[inline]
fn ink([r, g, b]: [u8; 3]) -> u32 {
    let luma = (77 * u32::from(r) + 150 * u32::from(g) + 29 * u32::from(b)) >> 8;
    255 - luma
}

#[inline]
fn overlay_pixel(
    pa: [u8; 3],
    pb: [u8; 3],
    weight_a_q8: u32,
    weight_b_q8: u32,
    kept_q8: u32,
    tol: u8,
) -> ([u8; 4], bool) {
    let differs =
        pa[0].abs_diff(pb[0]) > tol || pa[1].abs_diff(pb[1]) > tol || pa[2].abs_diff(pb[2]) > tol;
    if !differs {
        let v = 255u32.saturating_sub((ink(pa) * kept_q8) >> 8) as u8;
        return ([v, v, v, 255], false);
    }
    let (ia, ib) = (ink(pa), ink(pb));
    if ia.abs_diff(ib) <= u32::from(tol) {
        // Same weight of ink in another colour.
        return ([200, 0, 200, 255], true);
    }
    let r = 255u32.saturating_sub((ia * weight_a_q8) >> 8) as u8;
    let gb = 255u32.saturating_sub((ib * weight_b_q8) >> 8) as u8;
    ([r, gb, gb, 255], true)
}

struct OverlayParams<'a> {
    a_raw: &'a [u8],
    aw: usize,
    ah: usize,
    b_raw: &'a [u8],
    bw: usize,
    bh: usize,
    width: usize,
    weight_a_q8: u32,
    weight_b_q8: u32,
    kept_q8: u32,
    tol: u8,
}

fn overlay_rows(out: &mut [u8], y_start: usize, p: &OverlayParams<'_>) -> u64 {
    if p.width == 0 || out.is_empty() {
        return 0;
    }
    let row_bytes = p.width * 4;
    let rows = out.len() / row_bytes;
    let white = [255u8; 3];
    let mut changed = 0u64;

    for dy in 0..rows {
        let y = y_start + dy;
        let out_row = &mut out[dy * row_bytes..(dy + 1) * row_bytes];
        let a_row = (y < p.ah).then(|| &p.a_raw[y * p.aw * 4..(y + 1) * p.aw * 4]);
        let b_row = (y < p.bh).then(|| &p.b_raw[y * p.bw * 4..(y + 1) * p.bw * 4]);
        match (a_row, b_row) {
            (Some(ar), Some(br)) => {
                let both = p.aw.min(p.bw);
                let mut x = 0;
                while x < both {
                    let o = x * 4;
                    let (px, diff) = overlay_pixel(
                        on_white_px(&ar[o..o + 4]),
                        on_white_px(&br[o..o + 4]),
                        p.weight_a_q8,
                        p.weight_b_q8,
                        p.kept_q8,
                        p.tol,
                    );
                    out_row[o..o + 4].copy_from_slice(&px);
                    changed += u64::from(diff);
                    x += 1;
                }
                if p.aw > both {
                    let mut x = both;
                    while x < p.aw {
                        let o = x * 4;
                        let (px, diff) = overlay_pixel(
                            on_white_px(&ar[o..o + 4]),
                            white,
                            p.weight_a_q8,
                            p.weight_b_q8,
                            p.kept_q8,
                            p.tol,
                        );
                        out_row[o..o + 4].copy_from_slice(&px);
                        changed += u64::from(diff);
                        x += 1;
                    }
                } else if p.bw > both {
                    let mut x = both;
                    while x < p.bw {
                        let o = x * 4;
                        let (px, diff) = overlay_pixel(
                            white,
                            on_white_px(&br[o..o + 4]),
                            p.weight_a_q8,
                            p.weight_b_q8,
                            p.kept_q8,
                            p.tol,
                        );
                        out_row[o..o + 4].copy_from_slice(&px);
                        changed += u64::from(diff);
                        x += 1;
                    }
                }
            }
            (Some(ar), None) => {
                let mut x = 0;
                while x < p.aw {
                    let o = x * 4;
                    let (px, diff) = overlay_pixel(
                        on_white_px(&ar[o..o + 4]),
                        white,
                        p.weight_a_q8,
                        p.weight_b_q8,
                        p.kept_q8,
                        p.tol,
                    );
                    out_row[o..o + 4].copy_from_slice(&px);
                    changed += u64::from(diff);
                    x += 1;
                }
                out_row[p.aw * 4..].fill(255);
            }
            (None, Some(br)) => {
                let mut x = 0;
                while x < p.bw {
                    let o = x * 4;
                    let (px, diff) = overlay_pixel(
                        white,
                        on_white_px(&br[o..o + 4]),
                        p.weight_a_q8,
                        p.weight_b_q8,
                        p.kept_q8,
                        p.tol,
                    );
                    out_row[o..o + 4].copy_from_slice(&px);
                    changed += u64::from(diff);
                    x += 1;
                }
                out_row[p.bw * 4..].fill(255);
            }
            (None, None) => {
                out_row.fill(255);
            }
        }
    }
    changed
}

/// Composite two rasters of one page rendered at the same scale, anchored top
/// left; where one is smaller it counts as blank paper. Ink only in A turns
/// cyan, ink only in B red, unchanged ink a faded grey.
pub fn overlay(a: &RgbaImage, b: &RgbaImage, style: OverlayStyle) -> Overlay {
    let (aw, ah) = (a.width() as usize, a.height() as usize);
    let (bw, bh) = (b.width() as usize, b.height() as usize);
    let (width, height) = (aw.max(bw), ah.max(bh));
    let weight_a_q8 = ((2. * (1. - style.blend)).clamp(0., 1.) * 256.).round() as u32;
    let weight_b_q8 = ((2. * style.blend).clamp(0., 1.) * 256.).round() as u32;
    let kept_q8 = if style.diffs_only { 20u32 } else { 102u32 };
    let tol = style.tolerance;
    let params = OverlayParams {
        a_raw: a.as_raw(),
        aw,
        ah,
        b_raw: b.as_raw(),
        bw,
        bh,
        width,
        weight_a_q8,
        weight_b_q8,
        kept_q8,
        tol,
    };
    let mut raw = vec![0u8; width * height * 4];
    let threads = if width.saturating_mul(height) >= 262_144 && height >= 2 {
        std::thread::available_parallelism().map_or(1, |p| p.get().min(16).min(height))
    } else {
        1
    };
    let changed = if threads <= 1 {
        overlay_rows(&mut raw, 0, &params)
    } else {
        let band_rows = height.div_ceil(threads);
        let row_bytes = width * 4;
        let params = &params;
        std::thread::scope(|scope| {
            let mut slice = &mut raw[..];
            let mut y = 0;
            let mut first = None;
            let mut handles = Vec::with_capacity(threads);
            while y < height {
                let y_end = (y + band_rows).min(height);
                let (head, tail) = slice.split_at_mut((y_end - y) * row_bytes);
                slice = tail;
                if first.is_none() {
                    first = Some((head, y));
                } else {
                    handles.push(scope.spawn(move || overlay_rows(head, y, params)));
                }
                y = y_end;
            }
            let mut total = match first {
                Some((head, y0)) => overlay_rows(head, y0, params),
                None => 0,
            };
            for handle in handles {
                if let Ok(part) = handle.join() {
                    total += part;
                }
            }
            total
        })
    };
    let image =
        RgbaImage::from_raw(width as u32, height as u32, raw).expect("overlay buffer matches size");
    let total = (width as u64) * (height as u64);
    Overlay {
        image,
        changed: if total == 0 {
            0.
        } else {
            changed as f32 / total as f32
        },
    }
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

fn page_title(pair: PagePair) -> Option<String> {
    Some(match (pair.a, pair.b) {
        (Some(a), Some(b)) => format!("A page {} / B page {}", a + 1, b + 1),
        (Some(a), None) => format!("A page {} (removed page)", a + 1),
        (None, Some(b)) => format!("B page {} (inserted page)", b + 1),
        (None, None) => return None,
    })
}

/// Every change, grouped by aligned page. `visual` is the changed-pixel ratio
/// of each of `comparison.pairs`, when the pages were rendered.
pub fn report(
    name_a: &str,
    name_b: &str,
    comparison: &TextComparison,
    visual: Option<&[f32]>,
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
    }
    let mut current = None;
    for change in &comparison.changes {
        if current != Some(change.pair) {
            if current.is_some() {
                out.push('\n');
            }
            current = Some(change.pair);
            let Some(title) = page_title(PagePair {
                a: change.page_a,
                b: change.page_b,
            }) else {
                continue;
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
    let Some(visual) = visual else {
        return out;
    };
    out.push('\n');
    out.push_str(&heading("##", "Visual differences"));
    let mut differing = false;
    for (&pair, &ratio) in comparison.pairs.iter().zip(visual) {
        // Inserted and removed pages differ even when they are blank.
        if ratio <= 0. && pair.a.is_some() && pair.b.is_some() {
            continue;
        }
        if let Some(title) = page_title(pair) {
            differing = true;
            let _ = writeln!(out, "- {title}: {} of pixels differ", percent(ratio));
        }
    }
    if !differing {
        out.push_str("No visual differences.\n");
    }
    out
}

/// A changed-pixel ratio; a real but tiny difference never reads as zero.
pub fn percent(ratio: f32) -> String {
    match ratio * 100. {
        p if p > 0. && p < 0.01 => "<0.01%".into(),
        p => format!("{p:.2}%"),
    }
}

#[cfg(test)]
mod tests;
