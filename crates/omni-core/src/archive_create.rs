//! Archive creation (#641): ZIP, TAR, TAR.GZ, TAR.BZ2, TAR.XZ, TAR.ZST and 7Z.
//!
//! [`plan`] walks the selection once and [`write`] streams the planned entries
//! into a file the caller staged privately, so an archive can never contain
//! itself. [`job`] is both, published without ever replacing anything. The
//! pipeline's fan-in ZIP and the packed batch use the same writer.

use std::collections::HashSet;
use std::fs::{self, File, Metadata};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::archive_extract::Budget;
use crate::convert::Secret;
use crate::jobs::{
    Collision, ConcurrencyClass, Job, JobContext, JobItemOutcome, JobKind, JobStage,
};
use crate::pager::archive::safe;

/// How a ZIP member is compressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZipMethod {
    Store,
    Deflate,
    Zstd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArchiveFormat {
    Zip(ZipMethod),
    Tar,
    TarGz,
    TarBz2,
    TarXz,
    TarZst,
    SevenZ,
}

impl ArchiveFormat {
    /// One entry per container, in the order a picker lists them.
    pub const CONTAINERS: [Self; 7] = [
        Self::Zip(ZipMethod::Deflate),
        Self::SevenZ,
        Self::Tar,
        Self::TarGz,
        Self::TarBz2,
        Self::TarXz,
        Self::TarZst,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Zip(_) => "ZIP",
            Self::Tar => "TAR",
            Self::TarGz => "TAR.GZ",
            Self::TarBz2 => "TAR.BZ2",
            Self::TarXz => "TAR.XZ",
            Self::TarZst => "TAR.ZST",
            Self::SevenZ => "7Z",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Zip(_) => "zip",
            Self::Tar => "tar",
            Self::TarGz => "tar.gz",
            Self::TarBz2 => "tar.bz2",
            Self::TarXz => "tar.xz",
            Self::TarZst => "tar.zst",
            Self::SevenZ => "7z",
        }
    }

    pub fn takes_password(self) -> bool {
        matches!(self, Self::Zip(_) | Self::SevenZ)
    }

    /// Whether [`Level`] changes anything.
    pub fn takes_level(self) -> bool {
        !matches!(self, Self::Tar | Self::Zip(ZipMethod::Store))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Level {
    Fast,
    #[default]
    Balanced,
    Maximum,
}

impl Level {
    /// The codec's own number for this level.
    fn pick(self, fast: u32, balanced: u32, maximum: u32) -> u32 {
        match self {
            Self::Fast => fast,
            Self::Balanced => balanced,
            Self::Maximum => maximum,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreateOptions {
    pub format: ArchiveFormat,
    pub level: Level,
    /// ZIP (AES-256) and 7Z only. Held in memory for the job alone.
    pub password: Option<Secret>,
    /// Leave out `.DS_Store` and AppleDouble `._*` files.
    pub exclude_macos_metadata: bool,
    /// Leave out every other dotfile and dot folder too.
    pub exclude_hidden: bool,
    /// Archive what links point at instead of skipping them.
    pub follow_symlinks: bool,
    /// Entry and input-byte caps: the extraction defaults, so whatever is
    /// created here can be unpacked here.
    pub budget: Budget,
}

impl CreateOptions {
    pub fn new(format: ArchiveFormat) -> Self {
        Self {
            format,
            level: Level::default(),
            password: None,
            exclude_macos_metadata: true,
            exclude_hidden: false,
            follow_symlinks: false,
            budget: Budget::default(),
        }
    }
}

/// One member to write. Directories are planned only when empty.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub source: PathBuf,
    /// Relative POSIX path inside the archive.
    pub name: String,
    pub directory: bool,
    pub size: u64,
    mode: u32,
    modified: Option<SystemTime>,
}

impl Entry {
    fn new(source: PathBuf, name: String, meta: &Metadata) -> Self {
        Self {
            source,
            name,
            directory: meta.is_dir(),
            size: if meta.is_dir() { 0 } else { meta.len() },
            mode: permission_bits(meta),
            modified: meta.modified().ok(),
        }
    }

    /// A finished output to be packed under `name`.
    pub fn file(source: &Path, name: String) -> Result<Self, String> {
        let meta = fs::metadata(source).map_err(|e| e.to_string())?;
        Ok(Self::new(source.to_path_buf(), name, &meta))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub entries: Vec<Entry>,
    /// What was left out and why. Exclusion filters are not listed.
    pub skipped: Vec<(PathBuf, String)>,
}

/// `name`, or its first `-N` variant not yet in `taken` (case-insensitively,
/// as macOS volumes compare names), which then claims it.
pub fn unique_name(name: &str, taken: &mut HashSet<String>) -> String {
    let path = Path::new(name);
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let ext = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    let mut unique = name.to_owned();
    let mut serial = 1;
    while !taken.insert(unique.to_lowercase()) {
        unique = format!("{stem}-{serial}{ext}");
        serial += 1;
    }
    unique
}

/// Where a new archive of `inputs` goes: beside the first, named after it when
/// it is alone and `Archive` otherwise.
pub fn default_archive_path(inputs: &[PathBuf], format: ArchiveFormat) -> PathBuf {
    let first = inputs
        .first()
        .map(PathBuf::as_path)
        .unwrap_or(Path::new(""));
    let stem = match inputs {
        [only] if only.is_dir() => only.file_name(),
        [only] => only.file_stem(),
        _ => None,
    }
    .map_or("Archive".into(), |s| s.to_string_lossy());
    first.with_file_name(format!("{stem}.{}", format.extension()))
}

/// Walk `inputs` in name order. Each becomes a top-level member; one already
/// inside another selected folder is not added twice.
pub fn plan(
    inputs: &[PathBuf],
    options: &CreateOptions,
    cancelled: &dyn Fn() -> bool,
) -> Result<Plan, String> {
    let mut walk = Walk {
        options,
        cancelled,
        plan: Plan::default(),
        bytes: 0,
        ancestors: Vec::new(),
    };
    let mut taken = HashSet::new();
    let mut seen = HashSet::new();
    for input in inputs {
        let nested = inputs.iter().any(|other| {
            other != input
                && input.starts_with(other)
                && fs::symlink_metadata(other).is_ok_and(|m| m.is_dir())
        });
        if nested || !seen.insert(input) {
            continue;
        }
        let Some(name) = input.file_name().and_then(|n| n.to_str()) else {
            walk.skip(input, "Name cannot be stored");
            continue;
        };
        let name = unique_name(name, &mut taken);
        walk.visit(input.clone(), name)?;
    }
    Ok(walk.plan)
}

/// The Unix permissions stored for a member. Where the file system has none, a
/// folder and a file get the usual ones, without write access if read-only.
fn permission_bits(meta: &Metadata) -> u32 {
    #[cfg(unix)]
    return std::os::unix::fs::MetadataExt::mode(meta) & 0o777;
    #[cfg(not(unix))]
    match (meta.is_dir(), meta.permissions().readonly()) {
        (true, _) => 0o755,
        (false, false) => 0o644,
        (false, true) => 0o444,
    }
}

/// What tells one folder from another, however it was reached.
#[cfg(unix)]
type FolderId = (u64, u64);
#[cfg(not(unix))]
type FolderId = PathBuf;

#[cfg(unix)]
fn folder_id(_: &Path, meta: &Metadata) -> io::Result<FolderId> {
    use std::os::unix::fs::MetadataExt as _;
    Ok((meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn folder_id(path: &Path, _: &Metadata) -> io::Result<FolderId> {
    fs::canonicalize(path)
}

struct Walk<'a> {
    options: &'a CreateOptions,
    cancelled: &'a dyn Fn() -> bool,
    plan: Plan,
    bytes: u64,
    /// The folders being walked, to stop link cycles.
    ancestors: Vec<FolderId>,
}

impl Walk<'_> {
    fn skip(&mut self, path: &Path, reason: impl Into<String>) {
        self.plan.skipped.push((path.to_path_buf(), reason.into()));
    }

    fn excluded(&self, name: &str) -> bool {
        let junk = name == ".DS_Store" || name.starts_with("._");
        if junk {
            // Hidden-file exclusion does not override a request to keep these.
            self.options.exclude_macos_metadata
        } else {
            self.options.exclude_hidden && name.starts_with('.')
        }
    }

    fn visit(&mut self, path: PathBuf, name: String) -> Result<(), String> {
        if (self.cancelled)() {
            return Err("Cancelled".into());
        }
        let leaf = path.file_name().unwrap_or_default().to_string_lossy();
        if self.excluded(&leaf) {
            return Ok(());
        }
        let mut meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) => {
                self.skip(&path, format!("Cannot be read: {e}"));
                return Ok(());
            }
        };
        if meta.is_symlink() {
            if !self.options.follow_symlinks {
                self.skip(&path, "Symbolic link");
                return Ok(());
            }
            meta = match fs::metadata(&path) {
                Ok(meta) => meta,
                Err(e) => {
                    self.skip(&path, format!("Broken or looping link: {e}"));
                    return Ok(());
                }
            };
        }
        // What the reader would refuse to extract is never written.
        if !safe(&name) {
            self.skip(&path, "Name cannot be stored safely");
            return Ok(());
        }
        if meta.is_file() {
            return self.push(Entry::new(path, name, &meta));
        }
        if !meta.is_dir() {
            self.skip(&path, "Not a regular file");
            return Ok(());
        }
        let id = match folder_id(&path, &meta) {
            Ok(id) => id,
            Err(e) => {
                self.skip(&path, format!("Cannot be read: {e}"));
                return Ok(());
            }
        };
        if self.ancestors.contains(&id) {
            self.skip(&path, "Link cycle");
            return Ok(());
        }
        let children = fs::read_dir(&path).and_then(|list| {
            list.map(|e| e.map(|e| e.file_name()))
                .collect::<io::Result<Vec<_>>>()
        });
        let mut children = match children {
            Ok(children) => children,
            Err(e) => {
                self.skip(&path, format!("Cannot be read: {e}"));
                return Ok(());
            }
        };
        children.sort();
        let before = self.plan.entries.len();
        self.ancestors.push(id);
        for child in children {
            match child.to_str() {
                Some(leaf) => self.visit(path.join(leaf), format!("{name}/{leaf}"))?,
                None => self.skip(&path.join(&child), "Name is not valid Unicode"),
            }
        }
        self.ancestors.pop();
        if self.plan.entries.len() == before {
            self.push(Entry::new(path, name, &meta))?;
        }
        Ok(())
    }

    fn push(&mut self, entry: Entry) -> Result<(), String> {
        let budget = self.options.budget;
        if self.plan.entries.len() >= budget.entries {
            return Err(format!(
                "Over {} entries; nothing was written",
                budget.entries
            ));
        }
        self.bytes = self.bytes.saturating_add(entry.size);
        if self.bytes > budget.expanded {
            return Err(format!(
                "Over {} MiB of input; nothing was written",
                budget.expanded >> 20
            ));
        }
        self.plan.entries.push(entry);
        Ok(())
    }
}

/// Exactly the planned number of bytes from `file`, stopping on cancellation.
struct Member<'a> {
    file: File,
    left: u64,
    done: &'a mut u64,
    cancelled: &'a dyn Fn() -> bool,
    progress: &'a mut dyn FnMut(u64),
}

impl Read for Member<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // Not `Interrupted`: `io::copy` would retry that forever.
        if (self.cancelled)() {
            return Err(io::Error::other("Cancelled"));
        }
        let max = buf
            .len()
            .min(usize::try_from(self.left).unwrap_or(usize::MAX));
        if max == 0 {
            return Ok(0);
        }
        let n = self.file.read(&mut buf[..max])?;
        if n == 0 {
            return Err(io::Error::other("A file changed while it was being read"));
        }
        self.left -= n as u64;
        *self.done += n as u64;
        (self.progress)(*self.done);
        Ok(n)
    }
}

fn open(entry: &Entry, follow: bool) -> io::Result<File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    // Never wait on a pipe, and never follow a link put there since the walk.
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        let link = if follow { 0 } else { libc::O_NOFOLLOW };
        options.custom_flags(libc::O_NONBLOCK | link);
    }
    #[cfg(windows)]
    if !follow {
        use std::os::windows::fs::OpenOptionsExt as _;
        // Opens a link itself, which the check below then refuses.
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(&entry.source)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("Not a regular file"));
    }
    Ok(file)
}

/// Reusable read/write buffer size for streaming archive entries.
const COPY_BUF_SIZE: usize = 256 * 1024;

type BufferedFile = io::BufWriter<File>;

/// The container being written.
enum Sink {
    Zip(Box<zip::ZipWriter<BufferedFile>>),
    Tar(Box<tar::Builder<Encoder>>),
    SevenZ(Box<sevenz_rust2::ArchiveWriter<BufferedFile>>),
}

enum Encoder {
    Plain(BufferedFile),
    Gz(flate2::write::GzEncoder<BufferedFile>),
    Bz2(bzip2::write::BzEncoder<BufferedFile>),
    Xz(Box<lzma_rust2::XzWriter<BufferedFile>>),
    Zst(zstd::stream::write::Encoder<'static, BufferedFile>),
}

impl Encoder {
    fn new(format: ArchiveFormat, level: Level, file: BufferedFile) -> io::Result<Self> {
        Ok(match format {
            ArchiveFormat::TarGz => Self::Gz(flate2::write::GzEncoder::new(
                file,
                flate2::Compression::new(level.pick(1, 6, 9)),
            )),
            ArchiveFormat::TarBz2 => Self::Bz2(bzip2::write::BzEncoder::new(
                file,
                bzip2::Compression::new(level.pick(1, 6, 9)),
            )),
            ArchiveFormat::TarXz => Self::Xz(Box::new(lzma_rust2::XzWriter::new(
                file,
                lzma_rust2::XzOptions::with_preset(level.pick(1, 6, 9)),
            )?)),
            ArchiveFormat::TarZst => Self::Zst(zstd::stream::write::Encoder::new(
                file,
                level.pick(1, 3, 19) as i32,
            )?),
            _ => Self::Plain(file),
        })
    }

    fn finish(self) -> io::Result<BufferedFile> {
        match self {
            Self::Plain(file) => Ok(file),
            Self::Gz(w) => w.finish(),
            Self::Bz2(w) => w.finish(),
            Self::Xz(w) => w.finish(),
            Self::Zst(w) => w.finish(),
        }
    }
}

impl Write for Encoder {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Plain(w) => w.write(buf),
            Self::Gz(w) => w.write(buf),
            Self::Bz2(w) => w.write(buf),
            Self::Xz(w) => w.write(buf),
            Self::Zst(w) => w.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Plain(w) => w.flush(),
            Self::Gz(w) => w.flush(),
            Self::Bz2(w) => w.flush(),
            Self::Xz(w) => w.flush(),
            Self::Zst(w) => w.flush(),
        }
    }
}

fn unix_seconds(time: Option<SystemTime>) -> u64 {
    time.and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs())
}

/// ZIP stores a calendar date (from 1980, two-second steps); written as UTC.
fn zip_time(time: Option<SystemTime>) -> zip::DateTime {
    use chrono::{Datelike as _, Timelike as _};
    let Some(at) = i64::try_from(unix_seconds(time))
        .ok()
        .and_then(|seconds| chrono::DateTime::from_timestamp(seconds, 0))
    else {
        return zip::DateTime::default();
    };
    zip::DateTime::from_date_and_time(
        u16::try_from(at.year()).unwrap_or(1980),
        at.month() as u8,
        at.day() as u8,
        at.hour() as u8,
        at.minute() as u8,
        at.second() as u8,
    )
    .unwrap_or_default()
}

impl Sink {
    fn new(options: &CreateOptions, staged: &Path) -> Result<Self, String> {
        let file = io::BufWriter::with_capacity(
            COPY_BUF_SIZE,
            File::create_new(staged).map_err(|e| e.to_string())?,
        );
        Ok(match options.format {
            ArchiveFormat::Zip(_) => Self::Zip(Box::new(zip::ZipWriter::new(file))),
            ArchiveFormat::SevenZ => {
                use sevenz_rust2::encoder_options::{AesEncoderOptions, Lzma2Options};
                let mut writer =
                    sevenz_rust2::ArchiveWriter::new(file).map_err(|e| e.to_string())?;
                let mut methods: Vec<sevenz_rust2::EncoderConfiguration> = Vec::new();
                if let Some(password) = &options.password {
                    methods.push(AesEncoderOptions::new(password.reveal().into()).into());
                }
                methods.push(Lzma2Options::from_level(options.level.pick(1, 6, 9)).into());
                writer.set_content_methods(methods);
                Self::SevenZ(Box::new(writer))
            }
            format => Self::Tar(Box::new(tar::Builder::new(
                Encoder::new(format, options.level, file).map_err(|e| e.to_string())?,
            ))),
        })
    }

    fn add(
        &mut self,
        options: &CreateOptions,
        entry: &Entry,
        content: Option<Member<'_>>,
        copy_buf: &mut [u8],
    ) -> Result<(), String> {
        let text = |e: &dyn std::fmt::Display| e.to_string();
        match self {
            Self::Zip(zip) => {
                use zip::CompressionMethod;
                use zip::write::SimpleFileOptions;
                let ArchiveFormat::Zip(method) = options.format else {
                    return Err("Not a ZIP".into());
                };
                let (method, level) = match method {
                    ZipMethod::Store => (CompressionMethod::Stored, None),
                    ZipMethod::Deflate => (
                        CompressionMethod::Deflated,
                        Some(options.level.pick(1, 6, 9)),
                    ),
                    ZipMethod::Zstd => {
                        (CompressionMethod::Zstd, Some(options.level.pick(1, 3, 19)))
                    }
                };
                let zipped = SimpleFileOptions::default()
                    .compression_method(method)
                    .compression_level(level.map(i64::from))
                    .last_modified_time(zip_time(entry.modified))
                    .unix_permissions(entry.mode)
                    .large_file(entry.size >= u64::from(u32::MAX));
                let Some(mut content) = content else {
                    return zip
                        .add_directory(entry.name.as_str(), zipped)
                        .map_err(|e| text(&e));
                };
                let name = entry.name.as_str();
                match &options.password {
                    Some(password) => zip.start_file(
                        name,
                        zipped.with_aes_encryption(zip::AesMode::Aes256, password.reveal()),
                    ),
                    None => zip.start_file(name, zipped),
                }
                .map_err(|e| text(&e))?;
                copy_with_buf(&mut content, zip, copy_buf).map_err(|e| text(&e))?;
            }
            Self::Tar(tar) => {
                let mut header = tar::Header::new_gnu();
                header.set_mode(entry.mode);
                header.set_mtime(unix_seconds(entry.modified));
                header.set_size(entry.size);
                match content {
                    Some(content) => {
                        header.set_entry_type(tar::EntryType::Regular);
                        tar.append_data(&mut header, &entry.name, content)
                    }
                    None => {
                        header.set_entry_type(tar::EntryType::Directory);
                        tar.append_data(&mut header, format!("{}/", entry.name), io::empty())
                    }
                }
                .map_err(|e| text(&e))?;
            }
            Self::SevenZ(writer) => {
                let mut member = if entry.directory {
                    sevenz_rust2::ArchiveEntry::new_directory(&entry.name)
                } else {
                    sevenz_rust2::ArchiveEntry::new_file(&entry.name)
                };
                if let Some(Ok(time)) = entry.modified.map(sevenz_rust2::NtTime::try_from) {
                    member.has_last_modified_date = true;
                    member.last_modified_date = time;
                }
                writer
                    .push_archive_entry(member, content)
                    .map_err(|e| text(&e))?;
            }
        }
        Ok(())
    }

    fn finish(self) -> Result<(), String> {
        let text = |e: &dyn std::fmt::Display| e.to_string();
        let buf = match self {
            Self::Zip(zip) => zip.finish().map_err(|e| text(&e))?,
            Self::Tar(tar) => tar
                .into_inner()
                .and_then(Encoder::finish)
                .map_err(|e| text(&e))?,
            Self::SevenZ(writer) => writer.finish().map_err(|e| text(&e))?,
        };
        let file = buf.into_inner().map_err(|e| text(&e))?;
        file.sync_all().map_err(|e| text(&e))
    }
}

fn copy_with_buf<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    buf: &mut [u8],
) -> io::Result<()> {
    loop {
        let n = match reader.read(buf) {
            Ok(0) => return Ok(()),
            Ok(n) => n,
            Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        writer.write_all(&buf[..n])?;
    }
}

type ZipShard = (
    zip::ZipArchive<io::Cursor<Vec<u8>>>,
    Vec<(PathBuf, String)>,
    u64,
);

fn build_zip_shard(
    entries: &[Entry],
    method: ZipMethod,
    level: Level,
    follow_symlinks: bool,
) -> Result<ZipShard, String> {
    let text = |e: &dyn std::fmt::Display| e.to_string();
    let est_bytes = entries
        .iter()
        .fold(0u64, |acc, e| {
            acc.saturating_add(e.size).saturating_add(128)
        })
        .min(64 * 1024 * 1024) as usize;
    let mut writer = zip::ZipWriter::new(io::Cursor::new(Vec::with_capacity(est_bytes)));
    let mut skipped = Vec::new();
    let mut consumed = 0u64;
    let mut buf = vec![0u8; COPY_BUF_SIZE];
    let zipped_method = match method {
        ZipMethod::Store => zip::CompressionMethod::Stored,
        ZipMethod::Deflate => zip::CompressionMethod::Deflated,
        ZipMethod::Zstd => zip::CompressionMethod::Zstd,
    };
    let zipped_level = match method {
        ZipMethod::Store => None,
        ZipMethod::Deflate => Some(i64::from(level.pick(1, 6, 9))),
        ZipMethod::Zstd => Some(i64::from(level.pick(1, 3, 19))),
    };
    for entry in entries {
        let zipped = zip::write::SimpleFileOptions::default()
            .compression_method(zipped_method)
            .compression_level(zipped_level)
            .last_modified_time(zip_time(entry.modified))
            .unix_permissions(entry.mode)
            .large_file(entry.size >= u64::from(u32::MAX));
        if entry.directory {
            writer
                .add_directory(entry.name.as_str(), zipped)
                .map_err(|e| text(&e))?;
            continue;
        }
        let mut file = match open(entry, follow_symlinks) {
            Ok(file) => file,
            Err(e) => {
                skipped.push((entry.source.clone(), format!("Cannot be read: {e}")));
                continue;
            }
        };
        writer
            .start_file(entry.name.as_str(), zipped)
            .map_err(|e| text(&e))?;
        let mut left = entry.size;
        while left > 0 {
            let max = buf.len().min(usize::try_from(left).unwrap_or(usize::MAX));
            let n = match file.read(&mut buf[..max]) {
                Ok(n) => n,
                Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(text(&e)),
            };
            if n == 0 {
                return Err("A file changed while it was being read".into());
            }
            writer.write_all(&buf[..n]).map_err(|e| text(&e))?;
            left -= n as u64;
            consumed += n as u64;
        }
    }
    let archive = writer.finish_into_readable().map_err(|e| text(&e))?;
    Ok((archive, skipped, consumed))
}

fn write_zip_parallel(
    entries: &[Entry],
    options: &CreateOptions,
    method: ZipMethod,
    staged: &Path,
    cancelled: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(u64),
) -> Result<Vec<(PathBuf, String)>, String> {
    let text = |e: &dyn std::fmt::Display| e.to_string();
    let workers = std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .min(entries.len())
        .max(1);
    let chunk_size = entries.len().div_ceil(workers).clamp(1, 64);
    let file = io::BufWriter::with_capacity(
        COPY_BUF_SIZE,
        File::create_new(staged).map_err(|e| e.to_string())?,
    );
    let mut zip = zip::ZipWriter::new(file);
    let mut skipped = Vec::new();
    let mut done = 0u64;
    let level = options.level;
    let follow_symlinks = options.follow_symlinks;
    let mut start = 0usize;
    while start < entries.len() {
        if cancelled() {
            return Err("Cancelled".into());
        }
        let end = (start + workers * chunk_size).min(entries.len());
        let wave = &entries[start..end];
        let shards: Vec<Result<ZipShard, String>> = std::thread::scope(|scope| {
            let handles: Vec<_> = wave
                .chunks(chunk_size)
                .map(|chunk| {
                    scope.spawn(move || build_zip_shard(chunk, method, level, follow_symlinks))
                })
                .collect();
            handles
                .into_iter()
                .map(|h| {
                    h.join()
                        .unwrap_or_else(|_| Err("Archive compression worker panicked".into()))
                })
                .collect()
        });
        for shard in shards {
            if cancelled() {
                return Err("Cancelled".into());
            }
            let (archive, shard_skipped, consumed) = shard?;
            zip.merge_archive(archive).map_err(|e| text(&e))?;
            skipped.extend(shard_skipped);
            done += consumed;
            progress(done);
        }
        start = end;
    }
    if cancelled() {
        return Err("Cancelled".into());
    }
    let buf = zip.finish().map_err(|e| text(&e))?;
    let file = buf.into_inner().map_err(|e| text(&e))?;
    file.sync_all().map_err(|e| text(&e))?;
    Ok(skipped)
}

/// Write `entries` into the new file `staged`. Returns the files that could
/// not be opened and were left out. Any other error, or cancellation, leaves
/// `staged` incomplete: the caller discards its stage instead of publishing.
/// `progress` receives the input bytes consumed so far.
pub fn write(
    entries: &[Entry],
    options: &CreateOptions,
    staged: &Path,
    cancelled: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(u64),
) -> Result<Vec<(PathBuf, String)>, String> {
    if options.password.is_some() && !options.format.takes_password() {
        return Err("Only ZIP and 7Z archives take a password".into());
    }
    if options
        .password
        .as_ref()
        .is_some_and(|p| p.reveal().is_empty())
    {
        return Err("Enter a password".into());
    }
    if let ArchiveFormat::Zip(method @ (ZipMethod::Deflate | ZipMethod::Zstd)) = options.format
        && options.password.is_none()
        && entries.len() >= 16
        && entries
            .iter()
            .fold(0u64, |acc, e| acc.saturating_add(e.size))
            <= 128 * 1024 * 1024
    {
        return write_zip_parallel(entries, options, method, staged, cancelled, progress);
    }
    let mut sink = Sink::new(options, staged)?;
    let mut copy_buf = vec![0u8; COPY_BUF_SIZE];
    let mut skipped = Vec::new();
    let mut done = 0;
    for entry in entries {
        if cancelled() {
            return Err("Cancelled".into());
        }
        let content = if entry.directory {
            None
        } else {
            match open(entry, options.follow_symlinks) {
                Ok(file) => Some(Member {
                    file,
                    left: entry.size,
                    done: &mut done,
                    cancelled,
                    progress: &mut *progress,
                }),
                Err(e) => {
                    skipped.push((entry.source.clone(), format!("Cannot be read: {e}")));
                    continue;
                }
            }
        };
        sink.add(options, entry, content, &mut copy_buf)?;
    }
    if cancelled() {
        return Err("Cancelled".into());
    }
    sink.finish()?;
    Ok(skipped)
}

/// Finished outputs as one Deflate ZIP at `staged`, for the pipeline fan-in and
/// the packed batch. These are all expected to be there, so none may be lost.
/// The extraction caps do not apply: they are the user's own converted files.
pub(crate) fn pack_zip(
    ctx: &JobContext,
    entries: &[Entry],
    staged: &Path,
    password: Option<Secret>,
) -> Result<(), String> {
    let mut options = CreateOptions::new(ArchiveFormat::Zip(ZipMethod::Deflate));
    options.password = password;
    let unread = write(
        entries,
        &options,
        staged,
        &|| ctx.is_cancelled(),
        &mut |_| {},
    )?;
    match unread.first() {
        Some((path, reason)) => Err(format!("{}: {reason}", path.display())),
        None => Ok(()),
    }
}

/// Refuse to publish an archive this app's own reader would turn away.
pub(crate) fn check_openable(staged: &Path) -> Result<(), String> {
    let packed = fs::metadata(staged).map_err(|e| e.to_string())?.len();
    if packed > crate::pager::archive::PACKED {
        return Err(
            "The archive would be over 128 MiB, which Omni Pane can't open; nothing was written"
                .into(),
        );
    }
    Ok(())
}

/// One managed job: archive `inputs` as `wanted`, leaving every source as is.
pub fn job(
    inputs: Vec<PathBuf>,
    wanted: PathBuf,
    options: CreateOptions,
    collision: Collision,
) -> Job {
    let name = wanted
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    Job::new(
        JobKind::ArchiveCreate,
        ConcurrencyClass::CpuBounded,
        format!("Create {name}"),
        inputs.first().cloned().into_iter().collect(),
        move |ctx, _| run(ctx, &inputs, &wanted, &options, collision),
    )
}

fn run(
    ctx: &JobContext,
    inputs: &[PathBuf],
    wanted: &Path,
    options: &CreateOptions,
    collision: Collision,
) -> Result<(), String> {
    let cancelled = || ctx.is_cancelled();
    ctx.step("Scanning files");
    let plan = plan(inputs, options, &cancelled)?;
    if plan.entries.is_empty() {
        return Err(match plan.skipped.first() {
            Some((path, reason)) => format!("Nothing to archive: {}: {reason}", path.display()),
            None => "Nothing to archive".into(),
        });
    }
    let stage = JobStage::beside(wanted).map_err(|e| e.to_string())?;
    let staged = stage.file(
        &wanted
            .file_name()
            .ok_or("Missing file name")?
            .to_string_lossy(),
    );
    let total = plan.entries.iter().map(|e| e.size).sum::<u64>().max(1);
    ctx.step(format!("Compressing {} entries", plan.entries.len()));
    let unread = write(&plan.entries, options, &staged, &cancelled, &mut |done| {
        ctx.fraction(done as f32 / total as f32)
    })?;
    check_openable(&staged)?;
    let output = ctx.publish(&staged, wanted, collision)?;
    let skipped: Vec<_> = plan.skipped.into_iter().chain(unread).collect();
    let mut message = format!(
        "Created {}",
        output.file_name().unwrap_or_default().to_string_lossy()
    );
    if let Some((path, reason)) = skipped.first() {
        message.push_str(&format!(
            " · {} skipped ({}: {reason})",
            skipped.len(),
            path.file_name().unwrap_or_default().to_string_lossy()
        ));
    }
    ctx.completion_message(message);
    for (source, reason) in skipped {
        ctx.record(JobItemOutcome::Skipped { source, reason });
    }
    Ok(())
}

#[cfg(test)]
mod tests;
