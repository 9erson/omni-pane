use super::{Encoding, Mode, PAGE, Preview, Request, epub, page};
use anyhow::{Result, bail, ensure};
use flate2::read::MultiGzDecoder;
use serde::Serialize;
use sevenz_rust2::{ArchiveReader, EncoderMethod, EntryDecision, Password};
use std::{
    collections::HashSet,
    fs::File,
    io::{Cursor, Read, Seek, SeekFrom},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};
use zip::ZipArchive;

pub(crate) const ENTRIES: usize = 2048;
pub(crate) const PACKED: u64 = 128 << 20;
/// Expanded cap for document containers (EPUB, OFD), whose members are read
/// into memory together.
pub(crate) const EXPANDED: u64 = 64 << 20;
/// Expanded cap for listing an ordinary archive: the same as one extraction,
/// so whatever can be created can also be opened (#614). Listing holds names
/// and sizes, plus at most one member of [`MEMBER`] bytes.
pub(crate) const LISTED: u64 = crate::archive_extract::DEFAULT_EXPANDED;
/// What TAR headers, long-name records and padding may add to [`LISTED`].
pub(crate) const TAR_OVERHEAD: u64 = 32 << 20;
const MEMBER: u64 = 8 << 20;

pub(crate) fn is_zip(head: &[u8]) -> bool {
    head.starts_with(b"PK\x03\x04") || head.starts_with(b"PK\x05\x06")
}
pub(crate) fn is_tar(head: &[u8]) -> bool {
    head.get(257..262) == Some(b"ustar")
}
pub(crate) fn is_sevenz(head: &[u8]) -> bool {
    head.starts_with(b"7z\xBC\xAF\x27\x1C")
}
pub(crate) fn is_rar(head: &[u8]) -> bool {
    head.starts_with(b"Rar!\x1a\x07")
}
pub(crate) fn is_gzip(head: &[u8]) -> bool {
    head.starts_with(&[0x1f, 0x8b])
}
pub(crate) fn is_bzip2(head: &[u8]) -> bool {
    head.len() >= 4 && head.starts_with(b"BZh") && (b'1'..=b'9').contains(&head[3])
}
pub(crate) fn is_xz(head: &[u8]) -> bool {
    head.starts_with(b"\xFD7zXZ\x00")
}
pub(crate) fn is_zstd(head: &[u8]) -> bool {
    head.starts_with(&[0x28, 0xb5, 0x2f, 0xfd])
}

/// Compressed single-stream container formats that may wrap either a TAR
/// archive or a single payload file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StreamKind {
    Gzip,
    Bzip2,
    Xz,
    Zstd,
}

impl StreamKind {
    pub(crate) fn from_head(head: &[u8]) -> Option<Self> {
        if is_gzip(head) {
            Some(Self::Gzip)
        } else if is_bzip2(head) {
            Some(Self::Bzip2)
        } else if is_xz(head) {
            Some(Self::Xz)
        } else if is_zstd(head) {
            Some(Self::Zstd)
        } else {
            None
        }
    }

    pub(crate) fn decoder(self, file: File) -> Result<Box<dyn Read>> {
        match self {
            Self::Gzip => Ok(Box::new(MultiGzDecoder::new(file))),
            Self::Bzip2 => Ok(Box::new(bzip2::read::MultiBzDecoder::new(file))),
            // Match sevenz-rust2's 128 MiB per-block decoder memory cap.
            Self::Xz => Ok(Box::new(lzma_rust2::XzReader::new_mem_limit(
                file,
                true,
                128 * 1024,
            ))),
            Self::Zstd => Ok(Box::new(ZstdMultiReader::new(file)?)),
        }
    }

    fn container_names(self) -> (&'static str, &'static str) {
        match self {
            Self::Gzip => ("TGZ", "Gzip"),
            Self::Bzip2 => ("TBZ2", "Bzip2"),
            Self::Xz => ("TXZ", "XZ"),
            Self::Zstd => ("TZST", "Zstd"),
        }
    }

    fn method(self) -> &'static str {
        match self {
            Self::Gzip => "DEFLATE",
            Self::Bzip2 => "BZIP2",
            Self::Xz => "LZMA2",
            Self::Zstd => "ZSTD",
        }
    }

    fn payload_name(self) -> &'static str {
        match self {
            Self::Gzip => "Gzip payload",
            Self::Bzip2 => "Bzip2 payload",
            Self::Xz => "XZ payload",
            Self::Zstd => "Zstd payload",
        }
    }
}

/// Decodes one or more concatenated Zstandard frames from a seekable reader
/// using pure-Rust `ruzstd` (which enforces its own window-size cap).
struct ZstdMultiReader<R> {
    source: R,
    decoder: ruzstd::decoding::FrameDecoder,
    frame_start: u64,
}

impl<R: Read + Seek> ZstdMultiReader<R> {
    fn new(mut source: R) -> Result<Self> {
        let frame_start = source.stream_position()?;
        let mut decoder = ruzstd::decoding::FrameDecoder::new();
        decoder
            .init(&mut source)
            .map_err(|e| anyhow::anyhow!("Invalid zstd stream: {e}"))?;
        Ok(Self {
            source,
            decoder,
            frame_start,
        })
    }
}

impl<R: Read + Seek> Read for ZstdMultiReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        loop {
            if self.decoder.can_collect() > 0 {
                return self.decoder.read(buf);
            }
            if self.decoder.is_finished() {
                let next_offset = self
                    .frame_start
                    .saturating_add(self.decoder.bytes_read_from_source());
                self.source.seek(SeekFrom::Start(next_offset))?;
                let mut probe = [0u8; 4];
                match self.source.read(&mut probe)? {
                    0 => return Ok(0),
                    n => {
                        if n < 4 || !is_zstd(&probe) {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::InvalidData,
                                "Trailing garbage or truncated frame in zstd stream",
                            ));
                        }
                        self.source.seek(SeekFrom::Start(next_offset))?;
                        self.frame_start = next_offset;
                        self.decoder
                            .reset(&mut self.source)
                            .map_err(std::io::Error::other)?;
                    }
                }
            } else {
                self.decoder
                    .decode_blocks(
                        &mut self.source,
                        ruzstd::decoding::BlockDecodingStrategy::UptoBlocks(1),
                    )
                    .map_err(std::io::Error::other)?;
            }
        }
    }
}

pub(crate) fn recognized(head: &[u8]) -> bool {
    is_zip(head)
        || is_tar(head)
        || is_sevenz(head)
        || is_rar(head)
        || StreamKind::from_head(head).is_some()
}

/// Decode one RAR5 variable-length integer, returning its value and the
/// position just past it.
fn rar5_vint(head: &[u8], mut pos: usize) -> Option<(u64, usize)> {
    let mut value = 0u64;
    let mut shift = 0u32;
    while shift < 64 {
        let byte = *head.get(pos)?;
        value |= ((byte & 0x7f) as u64) << shift;
        pos += 1;
        if byte & 0x80 == 0 {
            return Some((value, pos));
        }
        shift += 7;
    }
    None
}

/// True when the archive header declares a split / multi-volume set, so the
/// listing can refuse before the parser ever touches it. Pure header sniff:
/// RAR4 volume flag lives in the main-header flags (bit 0), RAR5 in the main
/// archive header's archive flags (bit 0) or the generic split flags.
pub(crate) fn rar_split(head: &[u8]) -> bool {
    if head.starts_with(b"Rar!\x1a\x07\x00") {
        head.get(9) == Some(&0x73)
            && head
                .get(10..12)
                .is_some_and(|flags| u16::from_le_bytes([flags[0], flags[1]]) & 0x0001 != 0)
    } else if head.starts_with(b"Rar!\x1a\x07\x01\x00") {
        // RAR5 generic header: CRC32(4), then vints HeaderSize, HeaderType,
        // HeaderFlags, then optional area sizes and type-specific fields.
        let Some((_, after_size)) = rar5_vint(head, 12) else {
            return false;
        };
        let Some((ty, after_type)) = rar5_vint(head, after_size) else {
            return false;
        };
        let Some((flags, mut pos)) = rar5_vint(head, after_type) else {
            return false;
        };
        if flags & 0x0008 != 0 || flags & 0x0010 != 0 {
            return true; // generic header split-before / split-after
        }
        if ty == 1 {
            if flags & 0x0001 != 0 {
                match rar5_vint(head, pos) {
                    Some((_, next)) => pos = next,
                    None => return false,
                }
            }
            if flags & 0x0002 != 0 {
                match rar5_vint(head, pos) {
                    Some((_, next)) => pos = next,
                    None => return false,
                }
            }
            let Some((archive_flags, _)) = rar5_vint(head, pos) else {
                return false;
            };
            return archive_flags & 0x0001 != 0;
        }
        false
    } else {
        false
    }
}

// Never hand member names to the filesystem, even for safe entries. A selected
// file becomes a bounded byte snapshot for the normal new-file dialog.
pub(crate) fn safe(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 1024
        && !name.contains([':', '\\'])
        && !name.chars().any(char::is_control)
        && name.split('/').count() <= 32
        && name
            .strip_suffix('/')
            .unwrap_or(name)
            .split('/')
            .all(|part| !matches!(part, ".." | ""))
}

#[derive(Serialize)]
struct Member {
    name: String,
    size: u64,
    packed: Option<u64>,
    method: String,
    encrypted: bool,
    regular: bool,
    unsafe_path: bool,
}
impl Member {
    fn enabled(&self) -> bool {
        self.enabled_with(false)
    }
    /// Selectable / extractable slice. Without a password encrypted members
    /// stay out (#412); a verified session password makes them decodable, so
    /// they join it (#416). The status column keeps saying "Encrypted" —
    /// unlocked content is still encrypted, just readable now.
    fn enabled_with(&self, has_password: bool) -> bool {
        (!self.encrypted || has_password)
            && self.regular
            && !self.unsafe_path
            && self.size <= MEMBER
    }
}

struct Index {
    /// Declared expanded bytes this listing admits.
    limit: u64,
    entries: Vec<Member>,
    names: HashSet<String>,
    expanded: u64,
    selected: Option<Vec<u8>>,
    /// A session password was supplied, so encrypted members may be picked.
    unlocked: bool,
}
impl Index {
    fn new(limit: u64, unlocked: bool) -> Self {
        Self {
            limit,
            unlocked,
            entries: Vec::new(),
            names: HashSet::new(),
            expanded: 0,
            selected: None,
        }
    }
    fn add(&mut self, entry: Member, selected: Option<&str>) -> Result<bool> {
        ensure!(
            self.entries.len() < ENTRIES,
            "Over {ENTRIES} archive entries"
        );
        ensure!(
            entry.size <= self.limit - self.expanded,
            "Archive exceeds {} expanded",
            size_label(self.limit)
        );
        ensure!(
            entry.name.len() <= 4096 && self.names.insert(entry.name.clone()),
            "Oversized or duplicate member name"
        );
        self.expanded += entry.size;
        let pick = selected == Some(entry.name.as_str());
        ensure!(
            !pick || entry.enabled_with(self.unlocked),
            "Member is unsafe, encrypted, non-regular or over 8 MiB"
        );
        self.entries.push(entry);
        Ok(pick)
    }
    fn select(&mut self, reader: impl Read, size: u64) -> Result<()> {
        let mut bytes = Vec::new();
        reader.take(size + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() as u64 == size, "Member size mismatch");
        self.selected = Some(bytes);
        Ok(())
    }
}

fn size_label(bytes: u64) -> String {
    if bytes >= 1 << 30 {
        format!("{} GiB", bytes >> 30)
    } else {
        format!("{} MiB", bytes >> 20)
    }
}

/// Stops a long decompression as soon as the preview is no longer wanted.
struct Cancellable<'a, R> {
    inner: R,
    cancelled: &'a AtomicBool,
}
impl<R: Read> Read for Cancellable<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.cancelled.load(Ordering::Relaxed) {
            return Err(std::io::Error::other("Cancelled"));
        }
        self.inner.read(buf)
    }
}

// Bound central-directory allocation *before* ZipArchive builds its index.
// Classic, single-volume ZIP only. Reject ZIP64 and ambiguous trailers.
pub(crate) fn zip_count(file: &mut File) -> Result<usize> {
    let size = file.metadata()?.len();
    let len = size.min(65535 + 22);
    file.seek(SeekFrom::Start(size - len))?;
    let mut tail = vec![0; len as usize];
    file.read_exact(&mut tail)?;
    let pos = tail
        .windows(4)
        .rposition(|w| w == b"PK\x05\x06")
        .ok_or_else(|| anyhow::anyhow!("Missing ZIP trailer"))?;
    let e = &tail[pos..];
    ensure!(
        e.len() >= 22 && e[4..8] == [0; 4] && e[8..10] == e[10..12],
        "Invalid or multi-volume ZIP"
    );
    let entries = u16::from_le_bytes([e[10], e[11]]) as usize;
    let bytes = u32::from_le_bytes(e[12..16].try_into()?) as u64;
    let start = u32::from_le_bytes(e[16..20].try_into()?) as u64;
    ensure!(
        entries <= ENTRIES
            && bytes <= 4 << 20
            && start + bytes == size - len + pos as u64
            && e.len() == 22 + u16::from_le_bytes([e[20], e[21]]) as usize
            && (pos < 20 || &tail[pos - 20..pos - 16] != b"PK\x06\x07"),
        "ZIP64, ambiguous directory or archive over {ENTRIES} entries / 4 MiB directory"
    );
    file.rewind()?;
    Ok(entries)
}

fn zip_index(
    mut file: File,
    member: Option<&str>,
    password: Option<&str>,
    limit: u64,
    cancelled: &AtomicBool,
) -> Result<(Index, ZipArchive<File>)> {
    let count = zip_count(&mut file)?;
    let mut zip = ZipArchive::new(file)?;
    ensure!(zip.len() == count, "Duplicate or inconsistent ZIP entries");
    let mut index = Index::new(limit, password.is_some());
    for i in 0..count {
        ensure!(!cancelled.load(Ordering::Relaxed), "Cancelled");
        let entry = zip.by_index_raw(i)?;
        let size = entry.size();
        let pick = index.add(
            Member {
                name: entry.name().to_owned(),
                size,
                packed: Some(entry.compressed_size()),
                method: format!("{:?}", entry.compression()),
                encrypted: entry.encrypted(),
                regular: entry.is_file()
                    && entry
                        .unix_mode()
                        .is_none_or(|mode| matches!(mode & 0o170000, 0 | 0o100000)),
                unsafe_path: !safe(entry.name()) || entry.enclosed_name().is_none(),
            },
            member,
        )?;
        drop(entry);
        if pick {
            // Encrypted picks ride the session password (#416); ZipCrypto
            // validates through its check byte and the CRC, so a wrong
            // password errors instead of yielding garbage.
            let data = if password.is_some() {
                let entry = zip.by_index_decrypt(i, password.unwrap_or_default().as_bytes())?;
                let mut bytes = Vec::new();
                entry.take(size + 1).read_to_end(&mut bytes)?;
                bytes
            } else {
                let entry = zip.by_index(i)?;
                let mut bytes = Vec::new();
                entry.take(size + 1).read_to_end(&mut bytes)?;
                bytes
            };
            index.select(Cursor::new(data), size)?;
        }
    }
    Ok((index, zip))
}

// 7z indexes from parsed header metadata only, so encrypted-content archives
// still list (their entries surface as "Encrypted", never decoded without a
// password). The selected member is decoded afterwards via read_file, which
// rejects pick-time disabled entries upstream.
// The 7z crate's Display mirrors its Debug ("PasswordRequired"); name the
// password case plainly for the error card.
pub(crate) fn sevenz_error(error: sevenz_rust2::Error) -> anyhow::Error {
    match error {
        sevenz_rust2::Error::PasswordRequired => {
            anyhow::anyhow!("7z archive is password protected")
        }
        other => anyhow::anyhow!(other),
    }
}

// Name the RAR password cases plainly for the error card, mirroring
// [`sevenz_error`] (#416).
pub(crate) fn rar_error(error: unrar::error::UnrarError) -> anyhow::Error {
    match error.code {
        unrar::error::Code::MissingPassword => {
            anyhow::anyhow!("RAR archive is password protected")
        }
        unrar::error::Code::BadPassword => anyhow::anyhow!("Wrong RAR archive password"),
        _ => anyhow::anyhow!(error),
    }
}

// #416 password recovery. Verify honestly: decode one encrypted member
// end-to-end and let the format's own integrity check (ZIP CRC, 7z stream
// CRC, RAR decoder) refuse a wrong password — no partial reads, no
// guessing. An archive with no encrypted members accepts any password.

/// Whether `path` carries encrypted content or encrypted headers a listing
/// cannot open without a password. Pure header scan; never decodes member
/// data. A non-archive or unreadable file is simply not locked.
pub(super) fn is_locked(path: &Path) -> bool {
    let Ok(file) = File::open(path) else {
        return false;
    };
    let Ok(head) = archive_head(file) else {
        return false;
    };
    if is_zip(&head) {
        zip_locked(path)
    } else if is_sevenz(&head) {
        sevenz_locked(path)
    } else if is_rar(&head) {
        rar_locked(path)
    } else {
        // TAR and gzip members are never encrypted.
        false
    }
}

/// `Ok(true)` accepts `password` (unconditionally for an archive with no
/// encrypted members), `Ok(false)` refuses it. `Err` is for archive-level
/// failures the card should surface verbatim (not an archive, unsupported
/// crypto).
pub(super) fn verify_password(path: &Path, password: &str, cancelled: &AtomicBool) -> Result<bool> {
    let head = archive_head(File::open(path)?)?;
    if is_zip(&head) {
        zip_verify(path, password, cancelled)
    } else if is_sevenz(&head) {
        sevenz_verify(path, password, cancelled)
    } else if is_rar(&head) {
        rar_verify(path, password, cancelled)
    } else {
        // TAR and gzip members are never encrypted.
        Ok(true)
    }
}

fn archive_head(file: File) -> Result<Vec<u8>> {
    let mut file = file;
    let mut head = vec![0u8; 512];
    let read = file.read(&mut head)?;
    head.truncate(read);
    ensure!(recognized(&head), "Not a supported archive");
    Ok(head)
}

fn zip_locked(path: &Path) -> bool {
    let Ok(file) = File::open(path) else {
        return false;
    };
    let Ok(mut zip) = ZipArchive::new(file) else {
        return false;
    };
    (0..zip.len()).any(|i| zip.by_index_raw(i).is_ok_and(|entry| entry.encrypted()))
}

fn sevenz_locked(path: &Path) -> bool {
    let Ok(file) = File::open(path) else {
        return false;
    };
    // A failed open of an already signature-checked 7z means the header is
    // encrypted; otherwise any encrypted entry locks the listing's content.
    match ArchiveReader::new(file, Password::empty()) {
        Ok(reader) => {
            let archive = reader.archive();
            (0..archive.files.len()).any(|i| archive.is_file_encrypted(i))
        }
        Err(_) => true,
    }
}

fn rar_locked(path: &Path) -> bool {
    match unrar::Archive::new(path).open_for_listing() {
        Ok(mut entries) => entries.any(|entry| entry.is_ok_and(|e| e.is_encrypted())),
        Err(error)
            if error.code == unrar::error::Code::MissingPassword
                || error.code == unrar::error::Code::BadPassword =>
        {
            true
        }
        Err(_) => false,
    }
}

/// Decode `reader` into a sink, never buffering the member: `Ok(true)` only
/// when it yields exactly `size` bytes. `size` is capped at [`LISTED`].
fn drain_member(reader: impl Read, size: u64, cancelled: &AtomicBool) -> std::io::Result<bool> {
    if size > LISTED {
        return Err(std::io::Error::other("Member exceeds 2 GiB"));
    }
    let reader = Cancellable {
        inner: reader,
        cancelled,
    };
    Ok(std::io::copy(&mut reader.take(size + 1), &mut std::io::sink())? == size)
}

fn zip_verify(path: &Path, password: &str, cancelled: &AtomicBool) -> Result<bool> {
    let file = File::open(path)?;
    let mut zip = ZipArchive::new(file)?;
    for index in 0..zip.len() {
        let (encrypted, size) = {
            let entry = zip.by_index_raw(index)?;
            (entry.encrypted(), entry.size())
        };
        if !encrypted {
            continue;
        }
        let mut entry = match zip.by_index_decrypt(index, password.as_bytes()) {
            Ok(entry) => entry,
            // The check byte refused the password.
            Err(zip::result::ZipError::InvalidPassword) => return Ok(false),
            Err(zip::result::ZipError::UnsupportedArchive(message)) => {
                return Err(anyhow::anyhow!("{message}"));
            }
            Err(other) => return Err(anyhow::anyhow!(other)),
        };
        ensure!(size <= LISTED, "Member exceeds 2 GiB");
        let read = drain_member(&mut entry, size, cancelled);
        // A cancelled read is not a refused password.
        ensure!(!cancelled.load(Ordering::Relaxed), "Cancelled");
        // The trailing CRC refuses a wrong password the check byte let
        // through (~1/256 of them); a short read means the member never
        // decrypted fully.
        if !matches!(read, Ok(true)) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn sevenz_verify(path: &Path, password: &str, cancelled: &AtomicBool) -> Result<bool> {
    let file = File::open(path)?;
    let pw = Password::from(password);
    let mut reader = ArchiveReader::new(file, pw).map_err(sevenz_error)?;
    let archive = reader.archive().clone();
    let Some(index) = (0..archive.files.len()).find(|&i| archive.is_file_encrypted(i)) else {
        return Ok(true);
    };
    let target = archive.files[index].name();
    let mut verified = false;
    let walk = reader.for_each_entries_with_decision(|entry, data| {
        if cancelled.load(Ordering::Relaxed) {
            return Ok(EntryDecision::Stop);
        }
        // Blocks before the first encrypted entry hold nothing to check.
        if entry.name() != target {
            return Ok(EntryDecision::SkipBlock);
        }
        verified = drain_member(data, entry.size(), cancelled)?;
        Ok(EntryDecision::Stop)
    });
    ensure!(!cancelled.load(Ordering::Relaxed), "Cancelled");
    // The stream CRC refuses a wrong password before any use.
    Ok(walk.is_ok() && verified)
}

fn rar_verify(path: &Path, password: &str, cancelled: &AtomicBool) -> Result<bool> {
    let mut stream = unrar::Archive::with_password(path, password)
        .open_for_processing()
        .map_err(rar_error)?;
    while let Some(cursor) = stream.read_header().map_err(rar_error)? {
        ensure!(!cancelled.load(Ordering::Relaxed), "Cancelled");
        if cursor.entry().is_encrypted() {
            ensure!(
                cursor.entry().unpacked_size <= LISTED,
                "Member exceeds 2 GiB"
            );
            // Test the member without keeping its bytes: the RAR decoder
            // refuses a wrong password.
            stream = match cursor.test() {
                Ok(rest) => rest,
                Err(error)
                    if error.code == unrar::error::Code::BadPassword
                        || error.code == unrar::error::Code::MissingPassword =>
                {
                    return Ok(false);
                }
                Err(other) => return Err(rar_error(other)),
            };
        } else {
            stream = cursor.skip().map_err(rar_error)?;
        }
    }
    Ok(true)
}

fn sevenz_index(
    file: File,
    member: Option<&str>,
    password: Option<&str>,
    cancelled: &AtomicBool,
) -> Result<Index> {
    let pw = password.map(Password::from).unwrap_or_else(Password::empty);
    let mut reader = ArchiveReader::new(file, pw).map_err(sevenz_error)?;
    let archive = reader.archive().clone();
    let mut index = Index::new(LISTED, password.is_some());
    for (i, entry) in archive.files.iter().enumerate() {
        ensure!(!cancelled.load(Ordering::Relaxed), "Cancelled");
        let name = entry.name().to_owned();
        let mut methods = Vec::new();
        if entry.has_stream {
            reader.file_compression_methods(entry.name(), &mut methods)?;
        }
        let pick = index.add(
            Member {
                packed: (entry.compressed_size > 0).then_some(entry.compressed_size),
                method: sevenz_method(&methods),
                encrypted: archive.is_file_encrypted(i),
                regular: !entry.is_directory() && !entry.is_anti_item(),
                unsafe_path: !safe(&name),
                name,
                size: entry.size(),
            },
            member,
        )?;
        if pick {
            let data = reader.read_file(entry.name()).map_err(sevenz_error)?;
            index.select(data.as_slice(), entry.size())?;
        }
    }
    Ok(index)
}

// The status column names the compression step: crypto coders (AES) and BCJ /
// DELTA filters are not compression methods, and stream-less entries stored
// nothing. Unknown codec ids fall back to STORED.
fn sevenz_method(methods: &[EncoderMethod]) -> String {
    methods
        .iter()
        .map(EncoderMethod::name)
        .find(|name| !name.starts_with("BCJ") && *name != "DELTA" && *name != "AES256_SHA256")
        .or_else(|| methods.last().map(EncoderMethod::name))
        .unwrap_or("STORED")
        .to_owned()
}

fn tar_index(reader: impl Read, member: Option<&str>, cancelled: &AtomicBool) -> Result<Index> {
    let mut index = Index::new(LISTED, false);
    let reader = Cancellable {
        inner: reader,
        cancelled,
    };
    let mut tar = tar::Archive::new(reader.take(LISTED + TAR_OVERHEAD));
    for entry in tar.entries()? {
        ensure!(!cancelled.load(Ordering::Relaxed), "Cancelled");
        let entry = entry?;
        let size = entry.size();
        let name = std::str::from_utf8(&entry.path_bytes())?.to_owned();
        let pick = index.add(
            Member {
                unsafe_path: !safe(&name),
                name,
                size,
                packed: None,
                method: "TAR".into(),
                encrypted: false,
                regular: entry.header().entry_type().is_file(),
            },
            member,
        )?;
        if pick {
            index.select(entry, size)?;
        }
    }
    // Also check trailing padding, gzip trailers and concatenated streams.
    let mut reader = tar.into_inner();
    std::io::copy(&mut reader, &mut std::io::sink())?;
    ensure!(reader.limit() > 0, "TAR stream exceeds 2 GiB");
    Ok(index)
}

fn stream_index(
    kind: StreamKind,
    file: File,
    member: Option<&str>,
    cancelled: &AtomicBool,
) -> Result<(&'static str, Index)> {
    let mut decoder = kind.decoder(file)?;
    let mut head = Vec::new();
    decoder.by_ref().take(512).read_to_end(&mut head)?;
    let (tar_fmt, single_fmt) = kind.container_names();
    if is_tar(&head) {
        return Ok((
            tar_fmt,
            tar_index(Cursor::new(head).chain(decoder), member, cancelled)?,
        ));
    }
    let mut bytes = head;
    let remaining = (MEMBER + 1).saturating_sub(bytes.len() as u64);
    decoder.take(remaining).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MEMBER,
        "{single_fmt} member exceeds 8 MiB"
    );
    let mut index = Index::new(LISTED, false);
    if index.add(
        Member {
            name: kind.payload_name().into(),
            size: bytes.len() as u64,
            packed: None,
            method: kind.method().into(),
            encrypted: false,
            regular: true,
            unsafe_path: false,
        },
        member,
    )? {
        index.selected = Some(bytes);
    }
    Ok((single_fmt, index))
}

/// Build the bounded listing index for a RAR archive through the vendored
/// UnRAR library. RAR offers no random access, so the selected member is read
/// in a second streaming pass; caps, duplicate names and expanded bytes are
/// enforced by [`Index::add`] exactly as for ZIP/TAR/GZ.
fn rar_index(
    path: &Path,
    member: Option<&str>,
    password: Option<&str>,
    cancelled: &AtomicBool,
) -> Result<Index> {
    let open = || match password {
        Some(password) => unrar::Archive::with_password(path, password),
        None => unrar::Archive::new(path),
    };
    let mut index = Index::new(LISTED, password.is_some());
    {
        let mut listing = open().open_for_listing().map_err(rar_error)?;
        for entry in &mut listing {
            ensure!(!cancelled.load(Ordering::Relaxed), "Cancelled");
            let entry = entry?;
            ensure!(
                !entry.is_split(),
                "Split or multi-volume RAR archives are not supported"
            );
            let name = entry.filename.to_string_lossy().into_owned();
            index.add(
                Member {
                    name: name.clone(),
                    size: entry.unpacked_size,
                    packed: None,
                    method: if entry.method == 0x30 {
                        "STORE".into()
                    } else {
                        "RAR".into()
                    },
                    encrypted: entry.is_encrypted(),
                    // unrar's is_file() is !is_directory(); say the positive
                    // side so folder rows land on the "Folder/link" status.
                    regular: !entry.is_directory(),
                    unsafe_path: !safe(&name),
                },
                member,
            )?;
        }
    }
    if let Some(name) = member {
        let archive = open().open_for_processing().map_err(rar_error)?;
        index.selected = Some(rar_member(archive, name, cancelled)?);
    }
    Ok(index)
}

/// The second streaming pass of [`rar_index`]: walk to `name` and read it.
fn rar_member(
    mut archive: unrar::OpenArchive<unrar::Process, unrar::CursorBeforeHeader>,
    name: &str,
    cancelled: &AtomicBool,
) -> Result<Vec<u8>> {
    loop {
        ensure!(!cancelled.load(Ordering::Relaxed), "Cancelled");
        let Some(cursor) = archive.read_header()? else {
            anyhow::bail!("Selected archive member disappeared");
        };
        if cursor.entry().filename != std::path::Path::new(name) {
            archive = cursor.skip()?;
            continue;
        }
        let expected = cursor.entry().unpacked_size;
        let (bytes, _) = cursor.read()?;
        ensure!(bytes.len() as u64 == expected, "Member size mismatch");
        ensure!(bytes.len() as u64 <= MEMBER, "Member exceeds 8 MiB");
        return Ok(bytes);
    }
}

pub(super) fn browse(
    path: &Path,
    extension: &str,
    mut file: File,
    head: &[u8],
    member: Option<String>,
    password: Option<&str>,
    req: &Request,
    cancelled: &AtomicBool,
) -> Result<Preview> {
    let packed = file.metadata()?.len();
    ensure!(packed <= PACKED, "Archive exceeds 128 MiB on disk");
    file.rewind()?;
    let selected = member.as_deref();
    let unlocked = password.is_some();
    let (format, index, mut zip_archive) = if is_zip(head) {
        let limit = if matches!(extension, "epub" | "ofd") {
            EXPANDED
        } else {
            LISTED
        };
        let (index, zip) = zip_index(file, selected, password, limit, cancelled)?;
        ("ZIP", index, Some(zip))
    } else if is_tar(head) {
        ("TAR", tar_index(file, selected, cancelled)?, None)
    } else if is_sevenz(head) {
        (
            "7Z",
            sevenz_index(file, selected, password, cancelled)?,
            None,
        )
    } else if is_rar(head) {
        ensure!(
            !rar_split(head),
            "Split or multi-volume RAR archives are not supported"
        );
        ("RAR", rar_index(path, selected, password, cancelled)?, None)
    } else {
        let kind =
            StreamKind::from_head(head).ok_or_else(|| anyhow::anyhow!("Archive type changed"))?;
        let (fmt, index) = stream_index(kind, file, selected, cancelled)?;
        (fmt, index, None)
    };
    // Bounded OFD page plan (#435); unrecognized packages keep the generic
    // archive listing.
    let ofd = if extension == "ofd" {
        zip_archive.as_mut().and_then(|z| ofd_plan(z, cancelled))
    } else {
        None
    };
    let epub_book = if let Some(zip) = zip_archive.as_mut() {
        let enabled: HashSet<&str> = index
            .entries
            .iter()
            .filter(|e| e.enabled_with(unlocked))
            .map(|e| e.name.as_str())
            .collect();
        if epub::is_epub_archive(extension, zip, &enabled) {
            let ordered: Vec<&str> = index.entries.iter().map(|e| e.name.as_str()).collect();
            Some(epub::parse_package(zip, &enabled, &ordered, cancelled)?)
        } else {
            None
        }
    } else {
        None
    };
    // #402 retired the raw `content.xml` body extraction for `.odt`: those
    // files route to the doc viewer now, so only `.odp` keeps it here.
    let body = |name: &str| match extension {
        "odp" => name == "content.xml",
        "pptx" => name
            .strip_prefix("ppt/slides/slide")
            .and_then(|s| s.strip_suffix(".xml"))
            .is_some_and(|n| n.parse::<usize>().is_ok()),
        "epub" => name.ends_with(".xhtml") || name.ends_with(".html") || name.ends_with(".htm"),
        "ofd" => match &ofd {
            Some(plan) => plan.pages.iter().any(|page| page == name),
            None => name.contains("/Pages/") && name.ends_with(".xml"),
        },
        _ => false,
    };
    let mut metadata = epub_book
        .as_ref()
        .map(epub::EpubBook::metadata_rows)
        .unwrap_or_default();
    metadata.extend([
        ("Container".into(), format.into()),
        ("Packed".into(), packed.to_string()),
        ("Expanded".into(), index.expanded.to_string()),
        (
            "Encrypted".into(),
            index
                .entries
                .iter()
                .filter(|e| e.encrypted)
                .count()
                .to_string(),
        ),
        (
            "Unsafe paths".into(),
            index
                .entries
                .iter()
                .filter(|e| e.unsafe_path)
                .count()
                .to_string(),
        ),
    ]);
    let mut view = Preview {
        mode: Mode::Archive(member.clone()),
        metadata,
        ..Preview::default()
    };
    if let Some(name) = selected {
        let data = index
            .selected
            .ok_or_else(|| anyhow::anyhow!("Selected archive member disappeared"))?;
        let entry = index.entries.iter().find(|e| e.name == name).unwrap();
        let content = page(
            &mut Cursor::new(&data),
            entry.size,
            &data,
            Encoding::Auto,
            0,
            None,
        )?;
        view.summary = format!("{format} · 1 selected · {} bytes", entry.size);
        view.metadata.extend([
            ("Member".into(), name.into()),
            ("Method".into(), entry.method.clone()),
        ]);
        if let Some(ofd) = &ofd
            && let Some(index) = ofd.pages.iter().position(|p| p == name)
        {
            view.metadata.push(("Page".into(), (index + 1).to_string()));
        }
        view.text = content.text;
        view.warning = Some(format!(
            "{name} · {}{}",
            content.summary,
            if entry.size > PAGE {
                " · preview only"
            } else {
                ""
            }
        ));
        if let Some(book) = &epub_book
            && (book.chapter_for_path(name).is_some()
                || name.ends_with(".xhtml")
                || name.ends_with(".html")
                || name.ends_with(".htm"))
            && let Ok((plain, md)) = epub::extract_chapter(&data)
        {
            let words = plain.split_whitespace().count();
            if let Some(chapter) = book.chapter_for_path(name) {
                view.summary = format!(
                    "EPUB · Ch {}/{} · {} · {words} words",
                    chapter.number,
                    book.chapters.len(),
                    chapter.title
                );
                view.metadata.push((
                    "Chapter".into(),
                    format!(
                        "{} of {} · {}",
                        chapter.number,
                        book.chapters.len(),
                        chapter.title
                    ),
                ));
            } else {
                view.summary = format!("EPUB · {name} · {words} words");
            }
            view.warning = Some("Text extraction · layout and embedded objects omitted".into());
            view.text = plain.clone();
            view.output("Export text", "chapter.txt", plain.into_bytes());
            view.output("Export Markdown", "chapter.md", md.into_bytes());
        } else if body(name)
            && let Ok(text) = document_text(&data)
        {
            view.summary = format!(
                "{} · {name} · {} words",
                extension.to_uppercase(),
                text.split_whitespace().count()
            );
            view.warning = Some("Text extraction · layout and embedded objects omitted".into());
            view.text = text.clone();
            view.output("Export text", "body.txt", text.into_bytes());
        }
        view.output("Extract copy", "member.bin", data);
    } else if let Some(book) = &epub_book {
        let filter_lower = req.filter.to_ascii_lowercase();
        let chapter_paths: HashSet<&str> = book.chapters.iter().map(|c| c.path.as_str()).collect();
        let mut entries = Vec::new();
        for ch in &book.chapters {
            if filter_lower.is_empty()
                || ch.title.to_ascii_lowercase().contains(&filter_lower)
                || ch.path.to_ascii_lowercase().contains(&filter_lower)
            {
                let label = format!("Ch {} · {} · {}", ch.number, ch.title, ch.path);
                entries.push((label, ch.path.clone()));
            }
        }
        for entry in &index.entries {
            if chapter_paths.contains(entry.name.as_str()) {
                continue;
            }
            if !filter_lower.is_empty() && !entry.name.to_ascii_lowercase().contains(&filter_lower)
            {
                continue;
            }
            let status = if entry.unsafe_path {
                "Unsafe path"
            } else if entry.encrypted {
                "Encrypted"
            } else if !entry.regular {
                "Folder/link"
            } else if entry.size > MEMBER {
                "Over 8 MiB"
            } else {
                &entry.method
            };
            let label = format!(
                "{} · {} B · {status}",
                entry.name.escape_debug(),
                entry.size
            );
            entries.push((
                label,
                if entry.enabled_with(unlocked) {
                    entry.name.clone()
                } else {
                    String::new()
                },
            ));
        }
        view.summary = book.summary_line(index.entries.len());
        view.text = book.outline_text();
        if book.unsafe_links > 0 {
            view.warning = Some(format!(
                "Ignored {} unsafe or out-of-archive EPUB path reference(s)",
                book.unsafe_links
            ));
        }
        view.list(entries, req.offset);
        view.output(
            "Export outline",
            "outline.md",
            book.outline_markdown().into_bytes(),
        );
        view.output(
            "Manifest",
            "manifest.json",
            serde_json::to_vec_pretty(&index.entries)?,
        );
    } else {
        let mut entries = index
            .entries
            .iter()
            .filter(|entry| entry.name.contains(&req.filter))
            .map(|entry| {
                let status = if entry.unsafe_path {
                    "Unsafe path"
                } else if entry.encrypted {
                    "Encrypted"
                } else if !entry.regular {
                    "Folder/link"
                } else if entry.size > MEMBER {
                    "Over 8 MiB"
                } else {
                    &entry.method
                };
                let label = format!(
                    "{} · {} B · {status}",
                    entry.name.escape_debug(),
                    entry.size
                );
                (
                    label,
                    if entry.enabled_with(unlocked) {
                        entry.name.clone()
                    } else {
                        String::new()
                    },
                )
            })
            .collect::<Vec<_>>();
        view.summary = format!(
            "{format} · {} of {} entries · {} B expanded",
            entries.len(),
            index.entries.len(),
            index.expanded
        );
        let sections = entries.iter().filter(|(_, name)| body(name)).count();
        if sections > 0 {
            entries.sort_by_key(|(_, name)| {
                (
                    !body(name),
                    match &ofd {
                        // OFD pages stay in document order (#435).
                        Some(plan) => plan
                            .pages
                            .iter()
                            .position(|page| page == name)
                            .unwrap_or(usize::MAX),
                        None => name
                            .strip_prefix("ppt/slides/slide")
                            .and_then(|s| s.strip_suffix(".xml")?.parse::<usize>().ok())
                            .unwrap_or_default(),
                    },
                )
            });
            for (label, name) in &mut entries {
                if body(name) {
                    *label = match &ofd {
                        Some(plan) => format!(
                            "Read page {} · {name}",
                            plan.pages.iter().position(|p| p == name).unwrap_or(0) + 1
                        ),
                        None => format!("Read text · {name}"),
                    };
                }
            }
            view.metadata
                .push(("Text sections".into(), sections.to_string()));
            view.summary = if let Some(plan) = &ofd {
                view.metadata
                    .push(("Pages".into(), plan.pages.len().to_string()));
                view.metadata
                    .push(("Document".into(), plan.doc_root.clone()));
                format!(
                    "OFD · {} pages · {} entries",
                    plan.pages.len(),
                    entries.len()
                )
            } else {
                format!(
                    "{} · {sections} text sections · {} entries",
                    extension.to_uppercase(),
                    entries.len()
                )
            };
        }
        view.list(entries, req.offset);
        view.output(
            "Manifest",
            "manifest.json",
            serde_json::to_vec_pretty(&index.entries)?,
        );
    }
    Ok(view)
}

fn document_text(bytes: &[u8]) -> Result<String> {
    let source = std::str::from_utf8(bytes)?.replace("<!DOCTYPE html>", "");
    let doc = roxmltree::Document::parse_with_options(
        &source,
        roxmltree::ParsingOptions {
            nodes_limit: 100_000,
            ..Default::default()
        },
    )?;
    let mut text = String::new();
    for node in doc.descendants().filter(|n| n.is_text()) {
        if node
            .ancestors()
            .any(|p| matches!(p.tag_name().name(), "head" | "script" | "style"))
        {
            continue;
        }
        if let Some(t) = node.text().map(str::trim).filter(|t| !t.is_empty()) {
            text.push_str(t);
            text.push(
                if node.parent().is_some_and(|p| {
                    matches!(
                        p.tag_name().name(),
                        "p" | "h" | "t" | "h1" | "h2" | "li" | "TextCode"
                    )
                }) {
                    '\n'
                } else {
                    ' '
                },
            );
        }
    }
    ensure!(!text.is_empty(), "No readable text");
    Ok(text)
}

/// Bounded OFD (GB/T 33190) page plan (#435): the root `OFD.xml` names a
/// document whose `Page` entries reference page content members. `None` when
/// the archive is not a recognizable OFD — the generic bounded archive
/// listing covers it.
struct OfdPlan {
    doc_root: String,
    /// Page content member paths in document order.
    pages: Vec<String>,
}

fn ofd_plan(zip: &mut ZipArchive<File>, cancelled: &AtomicBool) -> Option<OfdPlan> {
    ofd_plan_inner(zip, cancelled).ok()
}

fn ofd_plan_inner(zip: &mut ZipArchive<File>, cancelled: &AtomicBool) -> Result<OfdPlan> {
    if !zip.file_names().any(|name| name == "OFD.xml") {
        bail!("No OFD.xml root");
    }
    let root = read_member_bounded(zip, "OFD.xml")?;
    let doc_root = ofd_doc_root(&root)?;
    let document = read_member_bounded(zip, &doc_root)?;
    let doc = roxmltree::Document::parse_with_options(
        std::str::from_utf8(&document)?,
        roxmltree::ParsingOptions {
            nodes_limit: 100_000,
            ..Default::default()
        },
    )?;
    let mut pages = Vec::new();
    for node in doc.root_element().descendants() {
        ensure!(!cancelled.load(Ordering::Relaxed), "Cancelled");
        if node.tag_name().name() == "Page"
            && let Some(base) = node.attribute("BaseLoc")
        {
            // No archive can hold more members than this.
            ensure!(pages.len() < ENTRIES, "Too many OFD pages");
            pages.push(join_member(&doc_root, base)?);
        }
    }
    ensure!(!pages.is_empty(), "OFD document lists no pages");
    Ok(OfdPlan { doc_root, pages })
}

/// Join a document-relative page `BaseLoc` into an exact archive member path,
/// rejecting escapes and `..` traversal through the same [`safe`] rule the
/// archive browser applies to every member.
fn join_member(doc_root: &str, base: &str) -> Result<String> {
    ensure!(base.len() <= 1024, "Oversized OFD page path");
    // A leading `/` is relative to the package root, not the document.
    let dir = match doc_root.rsplit_once('/') {
        Some((dir, _)) if !base.starts_with('/') => dir,
        _ => "",
    };
    let mut parts: Vec<&str> = dir
        .split('/')
        .filter(|p| !p.is_empty() && *p != ".")
        .collect();
    for part in base.split('/') {
        ensure!(part != "..", "Unsafe OFD page path");
        if !part.is_empty() && part != "." {
            parts.push(part);
        }
    }
    let joined = parts.join("/");
    ensure!(safe(&joined), "Unsafe OFD page path");
    Ok(joined)
}

/// One bounded member read: over-`MEMBER` entries and size mismatches fail
/// instead of allocating.
fn read_member_bounded(zip: &mut ZipArchive<File>, name: &str) -> Result<Vec<u8>> {
    let mut entry = zip.by_name(name)?;
    let size = entry.size();
    ensure!(size <= MEMBER, "Oversized OFD member");
    let mut buf = Vec::new();
    (&mut entry).take(MEMBER + 1).read_to_end(&mut buf)?;
    ensure!(buf.len() as u64 == size, "Member size mismatch");
    Ok(buf)
}

/// Parsed `<DocRoot>` reference from the OFD root: attribute form when
/// present, otherwise the element text. Defaults to the standard layout.
fn ofd_doc_root(bytes: &[u8]) -> Result<String> {
    let doc = roxmltree::Document::parse_with_options(
        std::str::from_utf8(bytes)?,
        roxmltree::ParsingOptions {
            nodes_limit: 10_000,
            ..Default::default()
        },
    )?;
    let node = doc
        .root_element()
        .descendants()
        .find(|n| n.tag_name().name() == "DocRoot")
        .ok_or_else(|| anyhow::anyhow!("OFD root names no document"))?;
    let referenced = node
        .attribute("DocRoot")
        .or_else(|| node.text())
        .unwrap_or("Doc_0/Document.xml");
    ensure!(referenced.len() <= 1024, "Oversized OFD document root");
    join_member("", referenced)
}

#[test]
fn extracts_body_without_code() {
    let body=document_text(b"<!DOCTYPE html><html><head><title>Title</title></head><body><p>Hello</p><script>ignored</script></body></html>").unwrap();
    assert_eq!(body, "Hello\n");
}

/// Whether `path` is a zip container admitted as an EPUB book (#475): a
/// `.epub` extension, or a readable `mimetype` member declaring
/// `application/epub+zip`. Content-first — the extension is only a shortcut,
/// so mimetype-classified EPUBs route to the dedicated reading surface even
/// without one. Bounded: a 4-byte head read plus at most the first 64 bytes
/// of the member.
pub(super) fn is_epub_file(path: &Path) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    if crate::fb2::is_fb2(path) {
        return true;
    }
    let mut head = [0u8; 4];
    if file.read_exact(&mut head).is_err() || !is_zip(&head) {
        return false;
    }
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if extension == "epub" {
        return true;
    }
    let Ok(mut zip) = zip::ZipArchive::new(file) else {
        return false;
    };
    let Ok(mut member) = zip.by_name("mimetype") else {
        return false;
    };
    let mut buf = vec![0u8; member.size().min(64) as usize];
    let Ok(read) = member.read(&mut buf) else {
        return false;
    };
    buf.truncate(read);
    std::str::from_utf8(&buf).is_ok_and(|text| text.trim() == "application/epub+zip")
}

/// The EPUB package behind a book path: the file itself, or for a
/// FictionBook an unnamed temporary EPUB made from it (#635).
pub(crate) fn book_file(path: &Path) -> Result<File> {
    if !crate::fb2::is_fb2(path) {
        return Ok(File::open(path)?);
    }
    let bytes = crate::epub_write::write_epub(&crate::fb2::read(path)?, &Default::default(), None)?;
    let mut file = tempfile::tempfile()?;
    std::io::Write::write_all(&mut file, &bytes)?;
    file.rewind()?;
    Ok(file)
}

/// Open the EPUB package at `path` for the dedicated reading surface (#383):
/// package metadata, spine and navigation resolved through the same bounded
/// parser the pager uses. `Ok(None)` when the archive is recognized but is
/// not an EPUB.
pub(super) fn epub_book(path: &Path, cancelled: &AtomicBool) -> Result<Option<epub::EpubBook>> {
    let mut file = book_file(path)?;
    let mut head = vec![0u8; 512];
    let read = file.read(&mut head)?;
    head.truncate(read);
    ensure!(recognized(&head), "Not an archive");
    file.rewind()?;
    // A FictionBook is read through the EPUB made from it.
    let extension = if crate::fb2::is_fb2(path) {
        "epub".to_owned()
    } else {
        path.extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase()
    };
    let (index, mut zip) = zip_index(file, None, None, EXPANDED, cancelled)?;
    let enabled: HashSet<&str> = index
        .entries
        .iter()
        .filter(|e| e.enabled())
        .map(|e| e.name.as_str())
        .collect();
    if !epub::is_epub_archive(&extension, &mut zip, &enabled) {
        return Ok(None);
    }
    let ordered: Vec<&str> = index.entries.iter().map(|e| e.name.as_str()).collect();
    Ok(Some(epub::parse_package(
        &mut zip, &enabled, &ordered, cancelled,
    )?))
}

/// Extract the reading content for one EPUB chapter member (#383). A missing
/// member resolves to [`epub::ChapterContent::Unavailable`]; a member the
/// archive bounds refuse (encrypted, oversized, unsafe) errors and the
/// reading surface degrades the same way.
pub(super) fn epub_chapter_content(
    path: &Path,
    member: &str,
    cancelled: &AtomicBool,
) -> Result<epub::ChapterContent> {
    let file = book_file(path)?;
    let (index, _zip) = zip_index(file, Some(member), None, EXPANDED, cancelled)?;
    Ok(epub::chapter_content(index.selected.as_deref()))
}

/// In-test ZipCrypto fixture writer (#416): the zip crate cannot write
/// encrypted members, so tests handcraft stored entries under the classic
/// PKZIP stream cipher, whose decryption the reader validates through its
/// check byte and trailing CRC.
#[cfg(test)]
pub(crate) fn write_zipcrypto_zip(path: &Path, password: &str, members: &[(&str, &[u8])]) {
    use std::io::Write as _;

    fn crc_table() -> [u32; 256] {
        let mut table = [0u32; 256];
        for (i, slot) in table.iter_mut().enumerate() {
            let mut c = i as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    0xEDB8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
            }
            *slot = c;
        }
        table
    }
    fn crc32(table: &[u32; 256], crc: u32, byte: u8) -> u32 {
        (crc >> 8) ^ table[(((crc & 0xff) as u8) ^ byte) as usize]
    }

    let table = crc_table();
    let update = |table: &[u32; 256], keys: &mut [u32; 3], byte: u8| {
        keys[0] = crc32(table, keys[0], byte);
        keys[1] = keys[1]
            .wrapping_add(keys[0] & 0xff)
            .wrapping_mul(0x0808_8405)
            .wrapping_add(1);
        keys[2] = crc32(table, keys[2], (keys[1] >> 24) as u8);
    };
    let encrypt = |table: &[u32; 256], keys: &mut [u32; 3], plain: u8| {
        let temp = ((keys[2] as u16) | 2) & 0xffff;
        let cipher = (((temp.wrapping_mul(temp ^ 1)) >> 8) & 0xff) as u8 ^ plain;
        update(table, keys, plain);
        cipher
    };

    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, data) in members {
        // The reader re-derives its keys from the password for every member.
        let mut keys = [0x1234_5678u32, 0x2345_6789, 0x3456_7890];
        for byte in password.as_bytes() {
            update(&table, &mut keys, *byte);
        }
        let crc = {
            let mut crc = 0xffff_ffffu32;
            for byte in *data {
                crc = crc32(&table, crc, *byte);
            }
            !crc
        };
        let mut encrypted = Vec::new();
        // 12-byte header; byte 11 carries the CRC check byte the reader
        // validates against.
        let mut header = [0x4bu8; 12];
        header[11] = (crc >> 24) as u8;
        for byte in header {
            encrypted.push(encrypt(&table, &mut keys, byte));
        }
        for byte in *data {
            encrypted.push(encrypt(&table, &mut keys, *byte));
        }
        let offset = out.len() as u32;
        out.extend_from_slice(b"PK\x03\x04");
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&1u16.to_le_bytes()); // encrypted flag
        out.extend_from_slice(&0u16.to_le_bytes()); // stored
        out.extend_from_slice(&[0u8; 4]); // time, date
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(encrypted.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(&encrypted);

        central.extend_from_slice(b"PK\x01\x02");
        central.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central.extend_from_slice(&1u16.to_le_bytes()); // encrypted flag
        central.extend_from_slice(&0u16.to_le_bytes()); // stored
        central.extend_from_slice(&[0u8; 4]); // time, date
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&(encrypted.len() as u32).to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(name.len() as u16).to_le_bytes());
        central.extend_from_slice(&[0u8; 8]); // extra, comment, disk, internal attrs
        central.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name.as_bytes());
    }
    let central_offset = out.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(b"PK\x05\x06");
    out.extend_from_slice(&[0u8; 4]); // disks
    out.extend_from_slice(&(members.len() as u16).to_le_bytes());
    out.extend_from_slice(&(members.len() as u16).to_le_bytes());
    out.extend_from_slice(&(central.len() as u32).to_le_bytes());
    out.extend_from_slice(&central_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment

    let mut file = std::fs::File::create(path).unwrap();
    file.write_all(&out).unwrap();
}

#[cfg(test)]
mod rar_tests {
    use super::*;

    #[test]
    fn the_member_pass_stops_when_cancelled() {
        let path = Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/pager/fixtures/basic.rar"
        ));
        let first = unrar::Archive::new(path)
            .open_for_listing()
            .unwrap()
            .map(Result::unwrap)
            .find(|entry| entry.is_file())
            .unwrap()
            .filename
            .to_string_lossy()
            .into_owned();
        let open = || unrar::Archive::new(path).open_for_processing().unwrap();
        assert!(rar_member(open(), &first, &AtomicBool::new(false)).is_ok());
        let error = rar_member(open(), &first, &AtomicBool::new(true)).unwrap_err();
        assert_eq!(error.to_string(), "Cancelled");
    }
}
