//! Local, read-only previews. Every export belongs to the displayed snapshot.
//! File offsets are zero-based, with an exclusive end.
pub(crate) mod archive;
pub(crate) mod epub;
pub use epub::{
    ChapterContent, EpubBook, EpubChapter, ResolvedChapter, TocEntry, chapter_content,
    next_chapter, previous_chapter,
};
mod sqlite;
pub mod video;

/// Open the EPUB package at `path` for the dedicated reading surface (#383).
/// `Ok(None)` when the archive is recognized but is not an EPUB.
pub fn epub_book(path: &Path, cancelled: &AtomicBool) -> Result<Option<EpubBook>> {
    archive::epub_book(path, cancelled)
}

/// Extract the reading content for one EPUB chapter member (#383). A missing
/// or unextractable member resolves to [`ChapterContent::Unavailable`].
pub fn epub_chapter_content(
    path: &Path,
    member: &str,
    cancelled: &AtomicBool,
) -> Result<ChapterContent> {
    archive::epub_chapter_content(path, member, cancelled)
}

/// Check the requested scope before asking for a destination. Extraction
/// rejects blank bodies. Stop at the first readable member, preserving the
/// original order so conversion can report skipped chapters.
pub fn validate_epub_export_plan(
    path: &Path,
    order: &[(String, String)],
    chapter: Option<usize>,
) -> Result<()> {
    let scope = match chapter {
        Some(index) => order.get(index..=index).unwrap_or_default(),
        None => order,
    };
    let cancelled = AtomicBool::new(false);
    ensure!(
        scope.iter().any(|(_, member)| matches!(
            epub_chapter_content(path, member, &cancelled),
            Ok(ChapterContent::Available { .. })
        )),
        if chapter.is_some() {
            "No readable text in this chapter — nothing to export"
        } else {
            "No readable chapters in this book — nothing to export"
        }
    );
    Ok(())
}

/// Export the whole EPUB book at `path` as a bounded PDF (#384). `order` is
/// the reading surface's resolved chapter plan in reading order as
/// `(title, member)` pairs; members that are missing or unextractable count
/// as skipped chapters instead of failing the export. Refuses with a clear
/// error — writing nothing — when no chapter is readable.
pub fn export_book_pdf(
    path: &Path,
    order: &[(String, String)],
    cancelled: &AtomicBool,
) -> Result<crate::epub_pdf::EpubPdfExport> {
    let chapters: Vec<crate::epub_pdf::EpubChapter> = order
        .iter()
        .map(|(title, member)| {
            let text = epub_chapter_content(path, member, cancelled)
                .ok()
                .and_then(|content| match content {
                    ChapterContent::Available { plain, .. } => Some(plain),
                    ChapterContent::Unavailable => None,
                })
                .unwrap_or_default();
            crate::epub_pdf::EpubChapter::new(title.clone(), text)
        })
        .collect();
    crate::epub_pdf::export_epub_pdf(&chapters)
}

/// Output format of the whole-book and per-chapter text exports (#398).
/// Both variants come straight from the pager seam's per-chapter
/// extraction — no conversion logic of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EpubTextFormat {
    /// The per-chapter plain-text extraction.
    Text,
    /// The per-chapter Markdown projection.
    Markdown,
}

impl EpubTextFormat {
    /// Save-dialog file extension for the chosen format.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Text => "txt",
            Self::Markdown => "md",
        }
    }
}

/// Output cap of the text/Markdown exports (#398), mirroring the archive
/// reader's on-disk budget: pagination stops here and the summary notes it.
pub const MAX_TEXT_EXPORT_BYTES: usize = 32 * 1024 * 1024;

/// Result of a successful text/Markdown export (#398).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EpubTextExport {
    pub bytes: Vec<u8>,
    /// Chapters whose extraction was written.
    pub chapters_exported: usize,
    /// Chapters that were missing or unextractable (omitted and counted).
    pub chapters_skipped: usize,
    /// True when output stopped at [`MAX_TEXT_EXPORT_BYTES`] with content
    /// left over.
    pub truncated: bool,
}

/// Human-readable completion summary for a finished text/Markdown export
/// (#398): the exported chapter count always, plus skipped-chapter and
/// truncation notices when they apply.
pub fn text_export_summary(export: &EpubTextExport) -> String {
    let mut out = format!(
        "Exported {} chapter{}",
        export.chapters_exported,
        if export.chapters_exported == 1 {
            ""
        } else {
            "s"
        }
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
    if export.truncated {
        out.push_str(&format!(
            " · stopped at the {} MiB cap",
            MAX_TEXT_EXPORT_BYTES / (1024 * 1024)
        ));
    }
    out
}

/// Export the whole EPUB book at `path` as plain text or Markdown (#398).
/// `order` is the reading surface's resolved chapter plan in reading order
/// as `(title, member)` pairs; every chapter is re-extracted from the
/// archive, and members that are missing or unextractable are omitted and
/// counted instead of failing the export. Refuses with a clear error —
/// writing nothing — when no chapter is readable.
pub fn export_book_text(
    path: &Path,
    order: &[(String, String)],
    format: EpubTextFormat,
    cancelled: &AtomicBool,
) -> Result<EpubTextExport> {
    let chapters = order.iter().map(|(_, member)| member.as_str());
    export_epub_text(path, chapters, cancelled, format)
}

/// Export the single chapter at `index` of the reading-order plan as plain
/// text or Markdown (#398). Out-of-range indexes and unreadable chapters
/// refuse with a clear error — writing nothing.
pub fn export_chapter_text(
    path: &Path,
    index: usize,
    order: &[(String, String)],
    format: EpubTextFormat,
    cancelled: &AtomicBool,
) -> Result<EpubTextExport> {
    let member = order
        .get(index)
        .map(|(_, member)| member.as_str())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "Chapter {} is outside this book's {} chapters",
                index + 1,
                order.len()
            )
        })?;
    export_epub_text(path, std::iter::once(member), cancelled, format)
}

/// Shared text/Markdown extraction: re-reads each planned member from the
/// archive, joins the extractions in order, counts skips, refuses a
/// zero-readable run before anything is written, and bounds the output at
/// [`MAX_TEXT_EXPORT_BYTES`].
fn export_epub_text<'a>(
    path: &Path,
    members: impl Iterator<Item = &'a str>,
    cancelled: &AtomicBool,
    format: EpubTextFormat,
) -> Result<EpubTextExport> {
    let mut bytes = Vec::new();
    let mut exported = 0;
    let mut skipped = 0;
    let mut truncated = false;
    for member in members {
        ensure!(!cancelled.load(Ordering::Relaxed), "Cancelled");
        let content = epub_chapter_content(path, member, cancelled).ok();
        let Some(ChapterContent::Available { plain, markdown }) = content else {
            skipped += 1;
            continue;
        };
        let text = match format {
            EpubTextFormat::Text => plain,
            EpubTextFormat::Markdown => markdown,
        };
        if text.is_empty() {
            skipped += 1;
            continue;
        }
        // One blank line between consecutive chapters; the extraction of
        // each chapter already ends with exactly one newline.
        let mut chunk = String::new();
        if !bytes.is_empty() && !bytes.ends_with(b"\n\n") {
            chunk.push('\n');
        }
        chunk.push_str(&text);
        let room = MAX_TEXT_EXPORT_BYTES - bytes.len();
        if chunk.len() > room {
            let cut = (0..=room)
                .rev()
                .find(|i| chunk.as_bytes().get(*i).is_none_or(|b| *b & 0xC0 != 0x80))
                .unwrap_or(0);
            bytes.extend_from_slice(&chunk.as_bytes()[..cut]);
            truncated = true;
            if cut > 0 {
                exported += 1;
            }
            break;
        }
        bytes.extend_from_slice(chunk.as_bytes());
        exported += 1;
    }
    ensure!(
        exported > 0,
        "No readable chapters in this book — nothing to export"
    );
    Ok(EpubTextExport {
        bytes,
        chapters_exported: exported,
        chapters_skipped: skipped,
        truncated,
    })
}

use anyhow::{Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use memchr::{memchr_iter, memmem};
use std::{
    fmt::Write as _,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

pub fn is_container(head: &[u8]) -> bool {
    head.starts_with(b"SQLite format 3\0") || archive::recognized(head)
}

/// Whether `path` is a zip container the pager's own classification admits
/// as an EPUB book (#475): a `.epub` extension, or a readable `mimetype`
/// member declaring `application/epub+zip`. The same rule the archive
/// overview applies, so the route seam and the reading surface can never
/// disagree. Bounded: reads the container head plus at most the first
/// 64 bytes of the member.
pub fn is_epub_file(path: &Path) -> bool {
    archive::is_epub_file(path)
}

pub const PAGE: u64 = 64 * 1024;
const LIST_PAGE: u64 = 50;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Encoding {
    #[default]
    Auto,
    Hex,
    Utf8,
    Windows,
    Little,
    Big,
}
impl Encoding {
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Hex => "Hex",
            Self::Utf8 => "UTF-8",
            Self::Windows => "Windows-1252",
            Self::Little => "UTF-16LE",
            Self::Big => "UTF-16BE",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Detect,
    Bytes(Encoding),
    Archive(Option<String>),
    Sqlite(Option<String>),
    Video,
}

#[derive(Clone, Debug)]
pub enum Search {
    Find(String),
    Line(u64),
    Lines(u64, u64),
}

#[derive(Default, Clone, Debug)]
pub struct Request {
    pub mode: Mode,
    pub offset: u64,
    pub length: Option<u64>,
    pub filter: String,
    pub search: Option<Search>,
    pub tail: bool,
}

impl Request {
    /// An explicit byte selection never expands to a character boundary.
    pub fn jump(value: &str, encoding: Encoding) -> Result<Self> {
        let mut req = Self {
            mode: Mode::Bytes(encoding),
            ..Self::default()
        };
        let value = value.trim();
        if let Some(line) = value.strip_prefix('#') {
            let mut parts = line.splitn(2, '-');
            let first = parts.next().unwrap().parse()?;
            ensure!(first > 0, "Lines start at 1");
            req.search = Some(if let Some(last) = parts.next() {
                let last = last.parse()?;
                ensure!(last >= first, "Line range is reversed");
                Search::Lines(first, last)
            } else {
                Search::Line(first)
            });
        } else {
            let mut parts = value.splitn(2, '+');
            let number = |s: &str| match s.strip_prefix("0x") {
                Some(hex) => u64::from_str_radix(hex, 16),
                None => s.parse::<u64>(),
            };
            req.offset = number(parts.next().unwrap())?;
            if let Some(count) = parts.next() {
                let len = number(count)?;
                ensure!((1..=PAGE).contains(&len), "Select 1–65536 bytes");
                req.mode = Mode::Bytes(Encoding::Hex);
                req.length = Some(len);
            }
        }
        Ok(req)
    }
}

pub struct Output {
    pub label: &'static str,
    pub filename: &'static str,
    pub data: Arc<[u8]>,
}

#[derive(Default)]
pub struct Preview {
    pub mode: Mode,
    pub summary: String,
    pub text: String,
    pub warning: Option<String>,
    pub metadata: Vec<(String, String)>,
    pub outputs: Vec<Output>,
    /// (display label, exact member or table name)
    pub choices: Vec<(String, String)>,
    pub offset: u64,
    pub previous: Option<u64>,
    pub next: Option<u64>,
    pub last: Option<u64>,
    pub raw: Option<Arc<[u8]>>,
    pub decoded: bool,
}

impl Preview {
    fn output(&mut self, label: &'static str, filename: &'static str, data: impl Into<Arc<[u8]>>) {
        self.outputs.push(Output {
            label,
            filename,
            data: data.into(),
        });
    }
    fn list(&mut self, entries: Vec<(String, String)>, offset: u64) {
        let last = (entries.len() as u64).saturating_sub(1) / LIST_PAGE * LIST_PAGE;
        self.offset = offset.min(last);
        self.previous = self.offset.checked_sub(LIST_PAGE);
        self.last = Some(last);
        self.next = (self.offset < last).then_some(self.offset + LIST_PAGE);
        self.choices = entries
            .into_iter()
            .skip(self.offset as usize)
            .take(LIST_PAGE as usize)
            .collect();
    }
}

/// Read-only notice for Illustrator files the PDF viewer cannot render.
pub const AI_WITHOUT_PDF: &str =
    "No PDF data in this Illustrator file · read-only; use Open With… to view it";

/// Read one bounded preview. `password` is a session secret (#416): the
/// shell passes the password it verified for this tab and nothing else —
/// it is never persisted, logged or written into any [`Request`].
pub fn read(
    path: &Path,
    request: &Request,
    password: Option<&str>,
    cancelled: Arc<AtomicBool>,
) -> Result<Preview> {
    ensure!(request.filter.len() <= 4096, "Filter exceeds 4096 bytes");
    ensure!(!cancelled.load(Ordering::Relaxed), "Cancelled");
    let mut file = File::open(path)?;
    let meta = file.metadata()?;
    ensure!(meta.is_file(), "Select a regular file");
    let size = meta.len();
    let mut head = vec![0; size.min(512) as usize];
    file.read_exact(&mut head)?;
    // Binary plists preview as XML everywhere (#435); PSET printer presets
    // additionally parse XML plists so the file never lands in raw byte paging.
    let pset = request.mode == Mode::Detect
        && path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("pset"));
    let xml_plist = head.starts_with(b"<?xml")
        && head[..head.len().min(512)]
            .windows(6)
            .any(|w| w.eq_ignore_ascii_case(b"<plist"));
    if request.mode == Mode::Detect && (head.starts_with(b"bplist00") || (pset && xml_plist)) {
        ensure!(
            size <= 8 * 1024 * 1024,
            "Property list exceeds 8 MiB. Use Hex to inspect bytes"
        );
        let binary = head.starts_with(b"bplist00");
        file.rewind()?;
        let value = if binary {
            plist::Value::from_reader(file)?
        } else {
            plist::Value::from_reader_xml(file)?
        };
        let mut xml = Vec::new();
        value.to_writer_xml(&mut xml)?;
        let mut preview = Preview {
            summary: if pset {
                "Printer presets · XML preview".into()
            } else {
                "Binary plist · XML preview".into()
            },
            text: String::from_utf8(xml.clone())?,
            metadata: vec![(
                "Format".into(),
                if binary {
                    "Apple binary property list"
                } else {
                    "Apple XML property list"
                }
                .into(),
            )],
            ..Default::default()
        };
        preview.output("Export XML", "copy.plist", xml);
        return Ok(preview);
    }
    let mode = match &request.mode {
        Mode::Detect if head.starts_with(b"SQLite format 3\0") => Mode::Sqlite(None),
        Mode::Detect if archive::recognized(&head) => Mode::Archive(None),
        Mode::Detect
            if crate::viewer::detect_video_format_from_bytes(path, Some(&head)).is_some() =>
        {
            Mode::Video
        }
        Mode::Detect => Mode::Bytes(Encoding::Auto),
        other => other.clone(),
    };
    match mode {
        Mode::Video => {
            let format =
                crate::viewer::detect_video_format_from_bytes(path, Some(&head)).unwrap_or("Video");
            video::inspect(format, file, size, &cancelled)
        }
        Mode::Sqlite(table) => sqlite::browse(path, table, request, cancelled),
        Mode::Archive(member) => archive::browse(
            path,
            &path
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_ascii_lowercase(),
            file,
            &head,
            member,
            password,
            request,
            &cancelled,
        ),
        Mode::Bytes(encoding) => {
            let mut offset = request.offset;
            if request.tail {
                offset = size.saturating_sub(PAGE);
            } else if let Some(search) = &request.search {
                offset = locate(&mut file, offset, size, search, &cancelled)?;
            }
            let mut length = request.length;
            if let Some(Search::Lines(first, last)) = &request.search {
                ensure!(*first > 0 && first <= last, "Invalid line range");
                file.seek(SeekFrom::Start(offset))?;
                let mut chunk = Vec::new();
                file.by_ref().take(PAGE + 1).read_to_end(&mut chunk)?;
                let mut count = last - first + 1;
                let mut end = 0;
                for line in chunk.split_inclusive(|b| *b == b'\n') {
                    end += line.len();
                    count -= 1;
                    if count == 0 {
                        break;
                    }
                }
                ensure!(
                    end as u64 <= PAGE && count == 0,
                    "Line range exceeds 64 KiB or end of file"
                );
                length = Some(end as u64);
            }
            let mut result = page(&mut file, size, &head, encoding, offset, length)?;
            if let Some(Search::Line(first) | Search::Lines(first, _)) = &request.search {
                result.metadata.push((
                    "Indexed through".into(),
                    format!("Line {first} · byte {offset}"),
                ));
            }
            // Illustrator files reach byte paging only when they carry no
            // PDF stream (#435).
            if request.mode == Mode::Detect
                && path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("ai"))
                && !head.starts_with(b"%PDF")
            {
                result.summary = format!("Illustrator without PDF data · {}", result.summary);
                result.warning = Some(AI_WITHOUT_PDF.into());
            }
            if !request.filter.is_empty() {
                ensure!(result.decoded, "Select a text encoding to filter");
                result.text = result
                    .text
                    .split_inclusive('\n')
                    .filter(|line| line.contains(&request.filter))
                    .collect();
                result
                    .summary
                    .push_str(&format!(" · {} matches", result.text.lines().count()));
                result.outputs.truncate(1);
                result.output(
                    "Filtered text",
                    "filtered.txt",
                    result.text.as_bytes().to_vec(),
                );
            }
            Ok(result)
        }
        Mode::Detect => unreachable!(),
    }
}

/// Verify a candidate password against the archive at `path` (#416) by
/// decoding its encrypted content end-to-end — ZIP's CRC check, 7z's
/// stream CRC and RAR's decoder all refuse a wrong password. `Ok(true)`
/// accepts the password (an archive with no encrypted members accepts any),
/// `Ok(false)` refuses it honestly; `Err` reports archive-level failures.
pub fn verify_archive_password(
    path: &Path,
    password: &str,
    cancelled: &AtomicBool,
) -> Result<bool> {
    archive::verify_password(path, password, cancelled)
}

/// Whether the archive at `path` carries encrypted content a listing cannot
/// open without a password (#416). Header-and-header-crypt scan only; a
/// non-archive or unreadable file is simply not locked.
pub fn archive_locked(path: &Path) -> bool {
    archive::is_locked(path)
}

/// Streaming literal UTF-8 byte search and LF line lookup with a bounded overlap.
fn locate(
    file: &mut File,
    start: u64,
    size: u64,
    search: &Search,
    cancelled: &AtomicBool,
) -> Result<u64> {
    let (mut base, mut lines, needle) = match search {
        Search::Find(s) => {
            ensure!(
                !s.is_empty() && s.len() <= 4096,
                "Find needs 1–4096 UTF-8 bytes"
            );
            (start, 0, s.as_bytes())
        }
        Search::Line(1) | Search::Lines(1, _) => return Ok(0),
        Search::Line(n) | Search::Lines(n, _) => {
            ensure!(*n > 0, "Lines start at 1");
            (0, n - 1, &[][..])
        }
    };
    file.seek(SeekFrom::Start(base))?;
    let mut buf = vec![0; PAGE as usize + needle.len()];
    let mut keep = 0;
    while base + (keep as u64) < size {
        ensure!(!cancelled.load(Ordering::Relaxed), "Cancelled");
        let n = file.read(&mut buf[keep..])?;
        if n == 0 {
            break;
        }
        let chunk = &buf[..keep + n];
        if needle.is_empty() {
            for i in memchr_iter(b'\n', chunk) {
                lines -= 1;
                if lines == 0 {
                    return Ok(base + i as u64 + 1);
                }
            }
        } else if let Some(i) = memmem::find(chunk, needle) {
            return Ok(base + i as u64);
        }
        let len = chunk.len();
        keep = needle.len().saturating_sub(1).min(len);
        buf.copy_within(len - keep..len, 0);
        base += (len - keep) as u64;
    }
    bail!("No match through byte {size}")
}

// Only advance over a *valid* split scalar. Skipping arbitrary continuation
// bytes would silently drop malformed bytes, including at the start of a file.
fn boundary(data: &[u8], at: usize, encoding: Encoding, base: u64) -> usize {
    if at == 0 || at == data.len() {
        return at;
    }
    match encoding {
        Encoding::Utf8 | Encoding::Auto => {
            for i in at.saturating_sub(3)..at {
                let width = match data[i] {
                    0xc2..=0xdf => 2,
                    0xe0..=0xef => 3,
                    0xf0..=0xf4 => 4,
                    _ => continue,
                };
                if i + width > at
                    && data
                        .get(i..i + width)
                        .is_some_and(|s| std::str::from_utf8(s).is_ok())
                {
                    return i + width;
                }
            }
        }
        Encoding::Little | Encoding::Big => {
            let i = at + ((base as usize + at) % 2);
            let unit = |a, b| {
                if encoding == Encoding::Little {
                    u16::from_le_bytes([a, b])
                } else {
                    u16::from_be_bytes([a, b])
                }
            };
            if i >= 2
                && i + 2 <= data.len()
                && (0xd800..=0xdbff).contains(&unit(data[i - 2], data[i - 1]))
                && (0xdc00..=0xdfff).contains(&unit(data[i], data[i + 1]))
            {
                return i + 2;
            }
            return i;
        }
        _ => {}
    }
    at
}

fn page(
    reader: &mut (impl Read + Seek),
    size: u64,
    head: &[u8],
    requested: Encoding,
    offset: u64,
    length: Option<u64>,
) -> Result<Preview> {
    ensure!(offset <= size, "Offset {offset} exceeds {size} bytes");
    if let Some(len) = length {
        ensure!(
            len > 0 && len <= PAGE && len <= size - offset,
            "Byte selection exceeds file or page"
        );
    }
    let bom = if head.starts_with(&[0xff, 0xfe]) {
        Some(Encoding::Little)
    } else if head.starts_with(&[0xfe, 0xff]) {
        Some(Encoding::Big)
    } else if head.starts_with(&[0xef, 0xbb, 0xbf]) {
        Some(Encoding::Utf8)
    } else {
        None
    };
    let mut encoding = if requested == Encoding::Auto {
        bom.unwrap_or(Encoding::Auto)
    } else {
        requested
    };
    ensure!(
        length.is_none() || !matches!(encoding, Encoding::Little | Encoding::Big),
        "LF line ranges require byte-oriented text"
    );
    let base = offset.saturating_sub(4);
    reader.seek(SeekFrom::Start(base))?;
    let mut data = vec![0; (size - base).min(PAGE + 8) as usize];
    reader.read_exact(&mut data)?;
    let start = (offset - base) as usize;
    let end = (start + length.unwrap_or(PAGE) as usize).min(data.len());
    let from = boundary(&data, start, encoding, base);
    let to = boundary(&data, end, encoding, base);
    let bytes = &data[from..to];
    let offset = base + from as u64;
    let end = base + to as u64;
    let mut warning = None;
    if requested == Encoding::Auto && matches!(encoding, Encoding::Auto | Encoding::Utf8) {
        let invalid = std::str::from_utf8(bytes).err().map(|e| e.valid_up_to());
        let nul = bytes.iter().position(|b| *b == 0);
        encoding = if let Some(i) = invalid.into_iter().chain(nul).min() {
            warning = Some(format!(
                "{} at byte {} · showing hex",
                if nul == Some(i) {
                    "NUL"
                } else {
                    "Invalid UTF-8"
                },
                offset + i as u64
            ));
            Encoding::Hex
        } else {
            Encoding::Utf8
        };
    }
    let mut replacements = 0;
    let text = match encoding {
        Encoding::Hex => hex_dump(bytes, offset),
        Encoding::Windows => encoding_rs::WINDOWS_1252
            .decode_without_bom_handling(bytes)
            .0
            .into_owned(),
        Encoding::Little | Encoding::Big => {
            let units = bytes.chunks_exact(2).map(|b| {
                if encoding == Encoding::Little {
                    u16::from_le_bytes([b[0], b[1]])
                } else {
                    u16::from_be_bytes([b[0], b[1]])
                }
            });
            let mut text: String = char::decode_utf16(units)
                .map(|c| {
                    c.unwrap_or_else(|_| {
                        replacements += 1;
                        char::REPLACEMENT_CHARACTER
                    })
                })
                .collect();
            if bytes.len() % 2 == 1 {
                text.push(char::REPLACEMENT_CHARACTER);
                replacements += 1;
            }
            text
        }
        _ => {
            let mut text = String::new();
            for chunk in bytes.utf8_chunks() {
                text.push_str(chunk.valid());
                if !chunk.invalid().is_empty() {
                    replacements += 1;
                    text.push(char::REPLACEMENT_CHARACTER);
                }
            }
            text
        }
    };
    if replacements != 0 {
        warning = Some(format!(
            "{replacements} decoding replacements · UTF-8 export includes �"
        ));
    }
    let percent = if size == 0 {
        100
    } else {
        (end as u128 * 100 / size as u128) as u64
    };
    let raw: Arc<[u8]> = bytes.into();
    let mut view = Preview {
        mode: Mode::Bytes(requested),
        summary: if encoding == Encoding::Hex {
            format!("0x{offset:X} · {} bytes · Hex · {percent}%", bytes.len())
        } else {
            format!("{offset}–{end} · {percent}% · {} page", encoding.label())
        },
        text,
        offset,
        warning,
        metadata: vec![
            ("Range".into(), format!("{offset}..{end}")),
            ("Signature".into(), hex(&head[..head.len().min(16)])),
            ("BOM".into(), bom.map_or("None", Encoding::label).into()),
            ("Page only".into(), encoding.label().into()),
            ("Replacements".into(), replacements.to_string()),
        ],
        raw: Some(raw.clone()),
        decoded: encoding != Encoding::Hex,
        ..Preview::default()
    };
    view.output("Bytes", "slice.bin", raw);
    if encoding != Encoding::Hex {
        view.metadata.push((
            "Longest line on page".into(),
            view.text
                .lines()
                .map(|s| s.chars().count())
                .max()
                .unwrap_or(0)
                .to_string(),
        ));
        view.output(
            "UTF-8 page",
            "page.txt",
            view.text
                .strip_prefix('\u{feff}')
                .filter(|_| offset == 0)
                .unwrap_or(&view.text)
                .as_bytes()
                .to_vec(),
        );
    } else if let Some(b) = bytes.first() {
        view.metadata
            .push(("First byte".into(), format!("0x{b:02X} · {b} · {b:08b}")));
        if let Some(pair) = bytes.first_chunk::<2>() {
            view.metadata.push((
                "First u16".into(),
                format!(
                    "LE {} · BE {}",
                    u16::from_le_bytes(*pair),
                    u16::from_be_bytes(*pair)
                ),
            ));
        }
    }
    // Navigation follows nominal offsets, independent of decoder adjustments.
    let nominal = base + start as u64;
    view.previous = (nominal > 0).then(|| nominal.saturating_sub(PAGE));
    view.next = (end < size).then_some(if length.is_some() {
        end
    } else {
        nominal.saturating_add(PAGE)
    });
    view.last = Some(size.saturating_sub(1) / PAGE * PAGE);
    Ok(view)
}

pub fn hex(bytes: &[u8]) -> String {
    let mut result = String::with_capacity(bytes.len() * 3);
    for b in bytes {
        write!(result, "{b:02X} ").unwrap();
    }
    result.pop();
    result
}

pub fn base64(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

fn hex_dump(bytes: &[u8], offset: u64) -> String {
    let mut text = String::new();
    for (i, row) in bytes.chunks(16).enumerate() {
        let ascii: String = row
            .iter()
            .map(|b| {
                if (32..127).contains(b) {
                    *b as char
                } else {
                    '.'
                }
            })
            .collect();
        writeln!(
            text,
            "{:08X}  {:47}  |{}|",
            offset + i as u64 * 16,
            hex(row),
            ascii
        )
        .unwrap();
    }
    text
}

pub fn compare(path: &Path, offset: u64, bytes: &[u8]) -> Result<String> {
    let mut other = File::open(path)?;
    other.seek(SeekFrom::Start(offset))?;
    let mut buf = Vec::new();
    other.take(bytes.len() as u64).read_to_end(&mut buf)?;
    let mut differences = bytes
        .iter()
        .enumerate()
        .filter(|(i, b)| Some(*b) != buf.get(*i));
    Ok(match differences.next() {
        Some((i, _)) => format!(
            "{} differences in slice · first at 0x{:X}",
            differences.count() + 1,
            offset + i as u64
        ),
        None => format!("{} bytes match at 0x{offset:X}", bytes.len()),
    })
}

/// A cancelled dialog never calls this. Install only a complete, unique new
/// file, even when a chosen destination is a hard link or a symlink.
pub fn export_new(path: &Path, data: &[u8]) -> Result<()> {
    use std::io::Write;
    let mut out = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
    out.write_all(data)?;
    out.as_file().sync_all()?;
    out.persist_noclobber(path)?;
    Ok(())
}

#[cfg(test)]
mod tests;
