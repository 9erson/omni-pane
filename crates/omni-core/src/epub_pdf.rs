//! EPUB-to-PDF export is a bounded, pure-Rust transform (#382).
//!
//! Whole-book export is computable end-to-end in `omni-core` with no GPUI
//! and no new dependency: chapter texts paginate into fixed Letter pages
//! (612x792 pt, 1-inch margins, 12 pt type) with word wrapping and
//! overlong-word truncation, and a hand-rolled PDF 1.4 writer emits valid
//! bytes (catalog, page tree, base-14 Helvetica content streams, a
//! byte-precise xref table and trailer). Text encodes as WinAnsi (cp1252)
//! with replacement for unmappable characters and a surfaced replacement
//! count. Images and inline layout are omitted; this is text-only by
//! design and the documented limitation.
//!
//! Output is bounded: pagination stops at [`MAX_PDF_PAGES`] and the
//! truncation is surfaced in the result. A book with zero readable
//! chapters refuses export with a clear error and no bytes.

use anyhow::{Result, bail};

/// Hard page cap for a single exported PDF.
pub const MAX_PDF_PAGES: usize = 1_000;

/// Page width in points (US Letter).
pub const PAGE_WIDTH_PT: f32 = 612.0;
/// Page height in points (US Letter).
pub const PAGE_HEIGHT_PT: f32 = 792.0;
/// 1-inch margins on every edge.
pub const MARGIN_PT: f32 = 72.0;
/// Body font size in points.
pub const FONT_SIZE_PT: f32 = 12.0;
/// Line height in points (~1.35 x 12 pt, fitting 46 lines per page).
pub const LINE_HEIGHT_PT: f32 = 14.0;
/// Maximum rendered lines per page.
pub const LINES_PER_PAGE: usize = 46;
/// Maximum characters per line (~80 characters across the 468 pt column).
pub const MAX_LINE_CHARS: usize = 80;

/// One chapter of the source book.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EpubChapter {
    /// Chapter heading rendered as its own line before the body text.
    pub title: String,
    /// Chapter body text; blank bodies mark the chapter unreadable.
    pub text: String,
}

impl EpubChapter {
    pub fn new(title: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            text: text.into(),
        }
    }

    /// A chapter is readable when it carries any non-whitespace body text.
    pub fn is_readable(&self) -> bool {
        !self.text.trim().is_empty()
    }
}

/// A paginated page: at most [`LINES_PER_PAGE`] wrapped lines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageLines {
    pub lines: Vec<String>,
}

/// Pagination of a whole book before PDF serialization.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaginatedBook {
    pub pages: Vec<PageLines>,
    /// True when pagination stopped at [`MAX_PDF_PAGES`] with content left over.
    pub truncated: bool,
}

struct Paginator {
    pages: Vec<PageLines>,
    current: Vec<String>,
    truncated: bool,
}

impl Paginator {
    fn new() -> Self {
        Self {
            pages: Vec::new(),
            current: Vec::with_capacity(LINES_PER_PAGE),
            truncated: false,
        }
    }

    fn push(&mut self, line: String) -> bool {
        if self.pages.len() >= MAX_PDF_PAGES {
            self.truncated = true;
            return false;
        }
        if self.current.len() == LINES_PER_PAGE {
            let full = std::mem::replace(&mut self.current, Vec::with_capacity(LINES_PER_PAGE));
            self.pages.push(PageLines { lines: full });
            if self.pages.len() >= MAX_PDF_PAGES {
                self.truncated = true;
                return false;
            }
        }
        self.current.push(line);
        true
    }

    fn finish(mut self) -> PaginatedBook {
        if !self.current.is_empty() {
            if self.pages.len() < MAX_PDF_PAGES {
                self.pages.push(PageLines {
                    lines: self.current,
                });
            } else {
                self.truncated = true;
            }
        }
        PaginatedBook {
            pages: self.pages,
            truncated: self.truncated,
        }
    }
}

/// Wraps one logical line into rendered lines of at most [`MAX_LINE_CHARS`],
/// streaming them directly into `paginator`. Words longer than the column are
/// truncated; the overflow is dropped. Returns `false` if pagination hit
/// [`MAX_PDF_PAGES`].
fn wrap_line_into(line: &str, paginator: &mut Paginator) -> bool {
    let mut emitted = false;
    for logical in line.split('\n') {
        let mut current = String::new();
        let mut current_chars = 0usize;
        for word in logical.split_whitespace() {
            let word_chars = if word.is_ascii() {
                word.len()
            } else {
                word.chars().count()
            };
            if word_chars > MAX_LINE_CHARS {
                if !current.is_empty() {
                    if !paginator.push(std::mem::take(&mut current)) {
                        return false;
                    }
                    emitted = true;
                    current_chars = 0;
                }
                let truncated: String = word.chars().take(MAX_LINE_CHARS).collect();
                if !paginator.push(truncated) {
                    return false;
                }
                emitted = true;
                continue;
            }
            if !current.is_empty() && current_chars + 1 + word_chars > MAX_LINE_CHARS {
                if !paginator.push(std::mem::take(&mut current)) {
                    return false;
                }
                emitted = true;
                current_chars = 0;
            }
            if current.is_empty() {
                current.reserve(logical.len().min(MAX_LINE_CHARS));
            } else {
                current.push(' ');
                current_chars += 1;
            }
            current.push_str(word);
            current_chars += word_chars;
        }
        if !current.is_empty() {
            if !paginator.push(current) {
                return false;
            }
            emitted = true;
        }
    }
    if !emitted && !paginator.push(String::new()) {
        return false;
    }
    true
}

/// Paginates chapter texts into bounded Letter-page line layouts.
///
/// Blank (unreadable) chapters contribute nothing; callers surface skipped
/// counts themselves via [`count_readable`]. Pagination stops at
/// [`MAX_PDF_PAGES`] with [`PaginatedBook::truncated`] set.
pub fn paginate_chapters(chapters: &[EpubChapter]) -> PaginatedBook {
    let mut paginator = Paginator::new();

    for (ci, chapter) in chapters.iter().enumerate() {
        if !chapter.title.trim().is_empty() && !wrap_line_into(&chapter.title, &mut paginator) {
            break;
        }
        let mut stopped = false;
        for line in chapter.text.lines() {
            let ok = if line.trim().is_empty() {
                paginator.push(String::new())
            } else {
                wrap_line_into(line, &mut paginator)
            };
            if !ok {
                stopped = true;
                break;
            }
        }
        if stopped {
            break;
        }
        // Blank line between chapters, not after the last one.
        if ci + 1 < chapters.len() && !paginator.push(String::new()) {
            break;
        }
    }

    paginator.finish()
}

/// How many of the given chapters carry readable body text.
pub fn count_readable(chapters: &[EpubChapter]) -> usize {
    chapters.iter().filter(|c| c.is_readable()).count()
}

/// Result of a successful export.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EpubPdfExport {
    pub bytes: Vec<u8>,
    pub page_count: usize,
    /// True when output stopped at [`MAX_PDF_PAGES`] with content left over.
    pub truncated: bool,
    /// Chapters whose body text was blank or whitespace-only (omitted).
    pub chapters_skipped: usize,
    /// Characters not representable in WinAnsi, each replaced.
    pub replacements: usize,
}

/// Human-readable completion summary for a finished export (#384): the
/// page count always, plus skipped-chapter, replacement-character and
/// page-cap truncation notices when they apply.
pub fn export_summary(export: &EpubPdfExport) -> String {
    let mut out = format!(
        "Exported {} page{}",
        export.page_count,
        if export.page_count == 1 { "" } else { "s" }
    );
    if export.chapters_skipped > 0 {
        out.push_str(&format!(
            " · {} chapter{} skipped",
            export.chapters_skipped,
            if export.chapters_skipped == 1 {
                ""
            } else {
                "s"
            }
        ));
    }
    if export.replacements > 0 {
        out.push_str(&format!(
            " · {} character{} replaced",
            export.replacements,
            if export.replacements == 1 { "" } else { "s" }
        ));
    }
    if export.truncated {
        out.push_str(" · stopped at the 1,000-page cap");
    }
    out
}

/// Encodes one Unicode scalar as a WinAnsi (cp1252) byte, or `None` when
/// the scalar has no WinAnsi mapping (callers replace it and count).
pub fn winansi_encode(ch: char) -> Option<u8> {
    let cp = ch as u32;
    match cp {
        // Latin-1 range maps identity.
        0x00..=0x7F | 0xA0..=0xFF => Some(cp as u8),
        // cp1252 high-bit specials in the 0x80..=0x9F hole.
        0x20AC => Some(0x80), // euro
        0x201A => Some(0x82), // single low-9 quote
        0x0192 => Some(0x83), // florin
        0x201E => Some(0x84), // double low-9 quote
        0x2026 => Some(0x85), // ellipsis
        0x2020 => Some(0x86), // dagger
        0x2021 => Some(0x87), // double dagger
        0x02C6 => Some(0x88), // circumflex
        0x2030 => Some(0x89), // per mille
        0x0160 => Some(0x8A), // S caron
        0x2039 => Some(0x8B), // single left angle quote
        0x0152 => Some(0x8C), // OE ligature
        0x017D => Some(0x8E), // Z caron
        0x2018 => Some(0x91), // left single quote
        0x2019 => Some(0x92), // right single quote
        0x201C => Some(0x93), // left double quote
        0x201D => Some(0x94), // right double quote
        0x2022 => Some(0x95), // bullet
        0x2013 => Some(0x96), // en dash
        0x2014 => Some(0x97), // em dash
        0x02DC => Some(0x98), // small tilde
        0x2122 => Some(0x99), // trademark
        0x0161 => Some(0x9A), // s caron
        0x203A => Some(0x9B), // single right angle quote
        0x0153 => Some(0x9C), // oe ligature
        0x017E => Some(0x9E), // z caron
        0x0178 => Some(0x9F), // Y diaeresis
        _ => None,
    }
}

/// Encodes text as WinAnsi bytes, replacing each unmappable scalar with
/// `'?'` and returning the replacement count alongside the bytes.
pub fn encode_winansi(text: &str) -> (Vec<u8>, usize) {
    let mut bytes = Vec::with_capacity(text.len());
    let mut replacements = 0usize;
    for ch in text.chars() {
        match winansi_encode(ch) {
            Some(b) => bytes.push(b),
            None => {
                bytes.push(b'?');
                replacements += 1;
            }
        }
    }
    (bytes, replacements)
}

/// Escapes PDF string-literal specials after WinAnsi encoding.
fn pdf_escape(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    for &b in bytes {
        match b {
            b'\\' | b'(' | b')' => {
                out.push(b'\\');
                out.push(b);
            }
            _ => out.push(b),
        }
    }
    out
}

fn fmt_f32(v: f32) -> String {
    let s = format!("{v:.2}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// Serializes paginated pages into PDF 1.4 bytes.
///
/// Object layout: 1 = Catalog, 2 = Pages, 3 = Helvetica font, then each
/// page contributes a Page object (even ids) and a content stream (odd
/// ids) starting at 4. The xref table carries byte-precise offsets and
/// the trailer names the catalog root.
pub fn write_pdf(pages: &[PageLines]) -> (Vec<u8>, usize) {
    let page_count = pages.len();
    let mut replacements_total = 0usize;

    let mut content_streams: Vec<Vec<u8>> = Vec::with_capacity(page_count);
    for page in pages {
        let mut stream = Vec::new();
        let top = PAGE_HEIGHT_PT - MARGIN_PT - FONT_SIZE_PT;
        let mut first = true;
        for line in &page.lines {
            let (encoded, replacements) = encode_winansi(line);
            replacements_total += replacements;
            let escaped = pdf_escape(&encoded);
            if first {
                stream.extend_from_slice(
                    format!(
                        "BT /F1 {} Tf {} TL {} {} Td ",
                        fmt_f32(FONT_SIZE_PT),
                        fmt_f32(LINE_HEIGHT_PT),
                        fmt_f32(MARGIN_PT),
                        fmt_f32(top)
                    )
                    .as_bytes(),
                );
                first = false;
            } else {
                stream.extend_from_slice(b"T* ");
            }
            stream.extend_from_slice(b"(");
            stream.extend_from_slice(&escaped);
            stream.extend_from_slice(b") Tj\n");
        }
        stream.extend_from_slice(b"ET");
        content_streams.push(stream);
    }

    let mut objects: Vec<Vec<u8>> = Vec::new();
    // Object numbering: 1 catalog, 2 pages, 3 font, 4.. page/content pairs.
    let pages_obj = 2;
    objects.push(format!("<< /Type /Catalog /Pages {pages_obj} 0 R >>").into_bytes());
    let kids: Vec<String> = (0..page_count)
        .map(|i| format!("{} 0 R", 4 + 2 * i))
        .collect();
    objects.push(
        format!(
            "<< /Type /Pages /Count {page_count} /Kids [{}] >>",
            kids.join(" ")
        )
        .into_bytes(),
    );
    objects.push(
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
            .to_vec(),
    );
    for (i, stream) in content_streams.iter().enumerate() {
        let content_obj = 5 + 2 * i;
        objects.push(
            format!(
                "<< /Type /Page /Parent {pages_obj} 0 R /MediaBox [0 0 {} {}] /Resources << /Font << /F1 3 0 R >> >> /Contents {content_obj} 0 R >>",
                fmt_f32(PAGE_WIDTH_PT),
                fmt_f32(PAGE_HEIGHT_PT),
            )
            .into_bytes(),
        );
        let mut obj = format!("<< /Length {} >>\nstream\n", stream.len()).into_bytes();
        obj.extend_from_slice(stream);
        obj.extend_from_slice(b"\nendstream");
        objects.push(obj);
    }

    let mut out: Vec<u8> = Vec::new();
    out.extend_from_slice(b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n");
    let mut offsets: Vec<usize> = Vec::with_capacity(objects.len());
    for (i, obj) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(obj);
        out.extend_from_slice(b"\nendobj\n");
    }

    let xref_offset = out.len();
    let count = objects.len() + 1;
    out.extend_from_slice(format!("xref\n0 {count}\n").as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for offset in &offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!("trailer\n<< /Size {count} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n")
            .as_bytes(),
    );

    (out, replacements_total)
}

/// Exports a whole book of chapter texts as bounded PDF 1.4 bytes.
///
/// Refuses with a clear error when no chapter is readable; otherwise
/// paginates and serializes, surfacing the page cap truncation, the
/// skipped-chapter count and the WinAnsi replacement count.
pub fn export_epub_pdf(chapters: &[EpubChapter]) -> Result<EpubPdfExport> {
    let readable = count_readable(chapters);
    if readable == 0 {
        bail!("No readable chapters: EPUB export needs at least one chapter with text");
    }
    let skipped = chapters.len() - readable;
    let PaginatedBook { pages, truncated } = paginate_chapters(chapters);
    let (bytes, replacements) = write_pdf(&pages);
    Ok(EpubPdfExport {
        bytes,
        page_count: pages.len(),
        truncated,
        chapters_skipped: skipped,
        replacements,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one_line_page(text: &str) -> Vec<PageLines> {
        paginate_chapters(&[EpubChapter::new("", text)]).pages
    }

    #[test]
    fn wraps_long_lines_at_max_chars() {
        let text = "word ".repeat(40); // 200 chars incl. spaces
        let pages = one_line_page(text.trim_end());
        assert_eq!(pages.len(), 1);
        for line in &pages[0].lines {
            assert!(line.chars().count() <= MAX_LINE_CHARS);
        }
        // Rejoining the wrapped lines preserves the words in order.
        let rejoined = pages[0]
            .lines
            .iter()
            .cloned()
            .reduce(|a, b| format!("{a} {b}"))
            .unwrap();
        assert_eq!(
            rejoined.split_whitespace().collect::<Vec<_>>(),
            text.trim_end().split_whitespace().collect::<Vec<_>>()
        );
    }

    #[test]
    fn exactly_max_chars_word_wraps_without_leading_blank_line() {
        let word = "y".repeat(MAX_LINE_CHARS);
        let pages = one_line_page(&word);
        assert_eq!(pages[0].lines, vec![word]);
    }

    #[test]
    fn truncates_overlong_words() {
        let pages = one_line_page("ok");
        assert_eq!(pages[0].lines, vec!["ok"]);
        let long_word = "x".repeat(200);
        let pages = one_line_page(&format!("lead {long_word}"));
        // The overlong word is truncated to the column width.
        assert!(
            pages[0]
                .lines
                .iter()
                .all(|l| l.chars().count() <= MAX_LINE_CHARS)
        );
        assert_eq!(pages[0].lines[0], "lead");
        assert_eq!(
            pages[0].lines[1],
            "x".repeat(MAX_LINE_CHARS),
            "overlong word truncates to exactly one full line"
        );
        assert_eq!(pages[0].lines.len(), 2);
    }

    #[test]
    fn paginates_at_lines_per_page() {
        let text: String = (0..100).map(|i| format!("line {i}\n")).collect();
        let pages = one_line_page(&text);
        assert_eq!(pages.len(), 3); // 100 lines -> 46 + 46 + 8
        assert_eq!(pages[0].lines.len(), LINES_PER_PAGE);
        assert_eq!(pages[1].lines.len(), LINES_PER_PAGE);
        assert_eq!(pages[2].lines.len(), 8);
    }

    #[test]
    fn page_cap_truncates() {
        let text: String = (0..MAX_PDF_PAGES * LINES_PER_PAGE + 10)
            .map(|i| format!("line {i}\n"))
            .collect();
        let book = paginate_chapters(&[EpubChapter::new("", &text)]);
        assert_eq!(book.pages.len(), MAX_PDF_PAGES);
        assert!(book.truncated);
    }

    #[test]
    fn blank_chapters_are_not_readable() {
        assert!(!EpubChapter::new("Chapter", "   \n\t").is_readable());
        assert!(EpubChapter::new("Chapter", "body").is_readable());
        assert_eq!(
            count_readable(&[EpubChapter::new("a", "  "), EpubChapter::new("b", "x")]),
            1
        );
    }

    #[test]
    fn winansi_maps_latin1_and_specials() {
        assert_eq!(winansi_encode('A'), Some(b'A'));
        assert_eq!(winansi_encode('\u{e9}'), Some(0xe9)); // e-acute
        assert_eq!(winansi_encode('\u{2014}'), Some(0x97)); // em dash
        assert_eq!(winansi_encode('\u{20ac}'), Some(0x80)); // euro
        assert_eq!(winansi_encode('\u{201c}'), Some(0x93)); // left double quote
        assert_eq!(winansi_encode('\u{1f600}'), None); // emoji: unmappable
        assert_eq!(winansi_encode('\u{4e2d}'), None); // CJK: unmappable
    }

    #[test]
    fn winansi_replacement_counting_round_trip() {
        let (bytes, replaced) = encode_winansi("caf\u{e9} \u{1f600} \u{4e2d}");
        assert_eq!(bytes, b"caf\xe9 ? ?");
        assert_eq!(replaced, 2);
        // Latin-1 text is a lossless byte round trip.
        let (bytes, replaced) = encode_winansi("caf\u{e9}");
        assert_eq!(bytes, vec![b'c', b'a', b'f', 0xe9]);
        assert_eq!(replaced, 0);
    }

    #[test]
    fn pdf_header_and_eof() {
        let (bytes, _) = write_pdf(&[PageLines {
            lines: vec!["hi".into()],
        }]);
        assert!(bytes.starts_with(b"%PDF-1.4\n"));
        assert!(bytes.windows(5).rev().any(|w| w == b"%%EOF"));
        assert!(bytes.ends_with(b"%%EOF\n"));
    }

    #[test]
    fn content_stream_sets_text_leading_after_font_selection() {
        // `T*` advances by the current leading; without an explicit `TL`
        // after `Tf` every line on a page overprints at the first baseline.
        let (bytes, _) = write_pdf(&[PageLines {
            lines: vec!["one".into(), "two".into()],
        }]);
        let tf = bytes
            .windows(3)
            .position(|w| w == b"Tf ")
            .expect("content stream selects /F1 with Tf");
        // PDF postfix order: the leading operand precedes the TL operator.
        assert!(
            bytes[tf..].windows(5).any(|w| w == b"14 TL"),
            "leading must be set ({LINE_HEIGHT_PT} TL) right after Tf; found: {}",
            String::from_utf8_lossy(&bytes[tf..tf + 40])
        );
    }

    #[test]
    fn pdf_xref_offsets_are_byte_precise() {
        let text: String = (0..120).map(|i| format!("line {i} words here\n")).collect();
        let book = paginate_chapters(&[EpubChapter::new("Title", &text)]);
        let (bytes, _) = write_pdf(&book.pages);

        // Helper: find a byte pattern and the line after it.
        let find = |needle: &[u8]| -> usize {
            bytes
                .windows(needle.len())
                .position(|w| w == needle)
                .unwrap()
        };
        let line_at = |pos: usize| -> &[u8] {
            let end = bytes[pos..]
                .iter()
                .position(|&b| b == b'\n')
                .map(|i| pos + i)
                .unwrap_or(bytes.len());
            &bytes[pos..end]
        };

        // The startxref value points exactly at the xref keyword.
        let sx = find(b"startxref");
        let value: usize = std::str::from_utf8(line_at(sx + "startxref".len() + 1))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert_eq!(&bytes[value..value + 4], b"xref");

        // Free entry then one entry per object; each offset lands on "N 0 obj".
        let expected_objects = 3 + 2 * book.pages.len();
        assert_eq!(
            line_at(value + 5),
            format!("0 {}", expected_objects + 1).as_bytes()
        );
        let mut obj_count = 0usize;
        let mut pos = value + 5; // skip the "xref" line
        loop {
            let line_start = pos + line_at(pos).len() + 1;
            let line = line_at(line_start).to_vec();
            if line.starts_with(b"trailer") {
                break;
            }
            assert_eq!(
                line.len() + 1,
                20,
                "xref entries are exactly 20 bytes including EOL"
            );
            if obj_count == 0 {
                assert_eq!(line, b"0000000000 65535 f ");
            } else {
                let offset: usize = std::str::from_utf8(&line[..10]).unwrap().parse().unwrap();
                let expected = format!("{obj_count} 0 obj");
                assert_eq!(
                    &bytes[offset..offset + expected.len()],
                    expected.as_bytes(),
                    "object {obj_count} xref offset byte-precise"
                );
            }
            obj_count += 1;
            pos = line_start;
        }
        assert_eq!(obj_count, expected_objects + 1); // + free entry
    }

    #[test]
    fn pdf_multi_page_page_tree_counts() {
        let text: String = (0..200).map(|i| format!("line {i}\n")).collect();
        let book = paginate_chapters(&[EpubChapter::new("", &text)]);
        let (bytes, _) = write_pdf(&book.pages);
        let text = String::from_utf8_lossy(&bytes);
        let count = format!("/Count {}", book.pages.len());
        assert!(text.contains(&count), "page tree /Count matches page count");
        assert_eq!(text.matches("/Type /Page ").count(), book.pages.len());
        assert!(text.contains("/MediaBox [0 0 612 792]"));
        assert!(text.contains("/BaseFont /Helvetica"));
    }

    #[test]
    fn pdf_content_uses_winansi_bytes() {
        let (bytes, _) = write_pdf(&[PageLines {
            lines: vec!["caf\u{e9} cr\u{e8}me".into()],
        }]);
        // WinAnsi bytes appear raw inside the literal string; e-acute = 0xe9.
        let needle = b"(caf\xe9 cr\xe8me) Tj";
        assert!(bytes.windows(needle.len()).any(|w| w == needle));
        let enc = b"/Encoding /WinAnsiEncoding";
        assert!(bytes.windows(enc.len()).any(|w| w == enc));
    }

    #[test]
    fn pdf_escapes_string_specials() {
        let (bytes, _) = write_pdf(&[PageLines {
            lines: vec!["a(b)c \\ x".into()],
        }]);
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("(a\\(b\\)c \\\\ x) Tj"));
    }

    #[test]
    fn export_refuses_zero_readable_chapters() {
        let empty: Vec<EpubChapter> = Vec::new();
        let err = export_epub_pdf(&empty).unwrap_err();
        assert!(err.to_string().to_lowercase().contains("readable chapters"));
        let blank = vec![EpubChapter::new("One", "  "), EpubChapter::new("Two", "")];
        let err = export_epub_pdf(&blank).unwrap_err();
        assert!(err.to_string().to_lowercase().contains("readable chapters"));
    }

    #[test]
    fn export_reports_skipped_and_replacement_counts() {
        let chapters = vec![
            EpubChapter::new("One", "readable body"),
            EpubChapter::new("Two", "   "),
            EpubChapter::new("Three", "emoji \u{1f600} body"),
        ];
        let out = export_epub_pdf(&chapters).unwrap();
        assert_eq!(out.chapters_skipped, 1);
        assert_eq!(out.replacements, 1);
        assert!(!out.truncated);
        assert!(out.bytes.starts_with(b"%PDF-1.4"));
    }

    #[test]
    fn export_surfaces_truncation() {
        let text: String = (0..MAX_PDF_PAGES * LINES_PER_PAGE + 5)
            .map(|i| format!("line {i}\n"))
            .collect();
        let out = export_epub_pdf(&[EpubChapter::new("", &text)]).unwrap();
        assert!(out.truncated);
        assert_eq!(out.page_count, MAX_PDF_PAGES);
    }

    #[test]
    fn summary_surfaces_pages_skipped_replacements_and_truncation() {
        let clean = export_epub_pdf(&[EpubChapter::new("One", "body")]).unwrap();
        assert_eq!(export_summary(&clean), "Exported 1 page");

        let messy = export_epub_pdf(&[
            EpubChapter::new("One", "readable"),
            EpubChapter::new("Two", "  "),
            EpubChapter::new("Three", "caf\u{e9} \u{1f600}"),
        ])
        .unwrap();
        assert_eq!(
            export_summary(&messy),
            "Exported 1 page · 1 chapter skipped · 1 character replaced"
        );

        let text: String = (0..MAX_PDF_PAGES * LINES_PER_PAGE + 5)
            .map(|i| format!("line {i}\n"))
            .collect();
        let capped = export_epub_pdf(&[EpubChapter::new("", &text)]).unwrap();
        assert!(export_summary(&capped).ends_with("stopped at the 1,000-page cap"));
    }

    #[test]
    fn export_end_to_end_multi_chapter() {
        let chapters = vec![
            EpubChapter::new("Chapter One", "The first chapter.\nSecond line."),
            EpubChapter::new("Chapter Two", "It\u{2019}s the second caf\u{e9}."),
        ];
        let out = export_epub_pdf(&chapters).unwrap();
        assert_eq!(out.page_count, 1); // two short chapters share one page
        assert_eq!(out.chapters_skipped, 0);
        assert_eq!(out.replacements, 0);
        let bytes = &out.bytes;
        let contains = |needle: &[u8]| bytes.windows(needle.len()).any(|w| w == needle);
        let mut smart_quote = b"(It".to_vec();
        smart_quote.push(0x92);
        smart_quote.extend_from_slice(b"s");
        assert!(contains(&smart_quote), "smart quote becomes WinAnsi 0x92");
        assert!(contains(b"(The first chapter.) Tj"));
        assert!(contains(b"(Chapter Two) Tj"));
    }
}
