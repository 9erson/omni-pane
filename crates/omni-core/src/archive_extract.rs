//! Pure archive extraction engine (#412): sanitized member paths, collision
//! policy, entry/byte budget and a completion summary. GPUI-free: the shell
//! supplies inputs and renders [`Extraction`] through [`summary`].

/// Expanded-bytes budget for one extraction run: deliberately distinct from
/// any one preview so legitimately larger archives still unpack
/// (spec #391). Hitting the cap stops the run with a truncation note.
pub const DEFAULT_EXPANDED: u64 = 2 << 30;

/// Same entry cap as the listing.
pub const DEFAULT_ENTRIES: usize = crate::pager::archive::ENTRIES;

/// What to do when an extracted name already exists in the destination.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictPolicy {
    /// Consult the shell's conflict sheet per collision (#415).
    Ask,
    /// Publish a numbered sibling without replacing any existing name.
    Numbered,
    ReplaceAll,
    SkipAll,
}

/// One answer from the shell's conflict sheet. The apply-to-all answers
/// adopt [`ConflictPolicy::ReplaceAll`] / [`ConflictPolicy::SkipAll`] for
/// the rest of the run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictChoice {
    Replace,
    Skip,
    ReplaceAll,
    SkipAll,
    Cancel,
}

/// Entry and expanded-byte caps for one extraction run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    pub entries: usize,
    pub expanded: u64,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            entries: DEFAULT_ENTRIES,
            expanded: DEFAULT_EXPANDED,
        }
    }
}

/// Why an entry was not written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkipReason {
    /// The name already existed and the policy said keep the existing file.
    Collision,
    /// The run stopped (user cancel or conflict-sheet Cancel) before it.
    Cancelled,
    /// An earlier damaged member ended the run before this one was read.
    NotReached,
    Budget,
    /// A hostile or unusable path; never composed for the filesystem.
    UnsafePath,
    Encrypted,
    NotRegular,
}

impl SkipReason {
    pub fn label(self) -> &'static str {
        match self {
            Self::Collision => "Name already exists",
            Self::NotReached => "not reached after a damaged member",
            Self::Cancelled => "Run stopped",
            Self::Budget => "Over the extraction budget",
            Self::UnsafePath => "Unsafe path",
            Self::Encrypted => "Encrypted",
            Self::NotRegular => "Not a regular file",
        }
    }
}

/// Per-entry result of one extraction run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Written { name: String, bytes: u64 },
    Skipped { name: String, reason: SkipReason },
    Failed { name: String, message: String },
}

/// Result of one extraction run: per-entry outcomes plus the run-level
/// notes the summary surfaces.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Extraction {
    pub outcomes: Vec<Outcome>,
    /// True when the run stopped at [`Budget`] with content left over.
    pub truncated: bool,
    /// True when cancellation (flag or conflict-sheet Cancel) ended the run
    /// early; what was already written stays.
    pub cancelled: bool,
    /// True when a damaged member ended the run with members left unread.
    pub stopped_early: bool,
}

const STOPPED_EARLY: &str = " · stopped early at a damaged member";

impl Extraction {
    pub fn extracted(&self) -> usize {
        self.outcomes
            .iter()
            .filter(|o| matches!(o, Outcome::Written { .. }))
            .count()
    }

    pub fn skipped(&self) -> usize {
        self.outcomes
            .iter()
            .filter(|o| matches!(o, Outcome::Skipped { .. }))
            .count()
    }

    pub fn failed(&self) -> usize {
        self.outcomes
            .iter()
            .filter(|o| matches!(o, Outcome::Failed { .. }))
            .count()
    }
}

/// The "Extracted N files · X skipped · Y failed" counts prefix shared by
/// [`completion_message`].
fn counts_prefix(run: &Extraction) -> String {
    let mut out = format!(
        "Extracted {} file{}",
        run.extracted(),
        if run.extracted() == 1 { "" } else { "s" }
    );
    if run.skipped() > 0 {
        out.push_str(&format!(" · {} skipped", run.skipped(),));
    }
    if run.failed() > 0 {
        out.push_str(&format!(" · {} failed", run.failed()));
    }
    out
}

/// Add one actionable diagnostic to the counts, prioritizing read errors
/// over skips (which often just describe directory entries). Skips the
/// conflict sheet answered (`Collision`) are accounted by name count, so
/// the completion toast says exactly how many existing files were kept,
/// before the run-level truncation and cancellation notes.
pub fn completion_message(run: &Extraction) -> String {
    let collisions = run
        .outcomes
        .iter()
        .filter(|entry| {
            matches!(
                entry,
                Outcome::Skipped {
                    reason: SkipReason::Collision,
                    ..
                }
            )
        })
        .count();
    let failure = run.outcomes.iter().find_map(|entry| match entry {
        Outcome::Failed { name, message } => Some(format!("{name}: {message}")),
        _ => None,
    });
    let collision_note = (collisions > 0).then(|| {
        format!(
            "{collisions} name{} already existed",
            if collisions == 1 { "" } else { "s" }
        )
    });
    let detail = failure.or(collision_note).or_else(|| {
        run.outcomes.iter().find_map(|entry| match entry {
            Outcome::Skipped { reason, .. } if *reason != SkipReason::NotRegular => {
                Some(reason.label().to_owned())
            }
            _ => None,
        })
    });
    let mut text = counts_prefix(run);
    if let Some(detail) = detail {
        text.push_str(&format!(" · {detail}"));
    }
    if run.stopped_early {
        text.push_str(STOPPED_EARLY);
    }
    if run.truncated {
        text.push_str(" · stopped at the extraction budget");
    }
    if run.cancelled {
        text.push_str(" · cancelled, kept what was written");
    }
    text
}

/// The shell's collision-sheet answers for one run (#415): a Replace /
/// Skip answer per scanned collision, plus an optional apply-to-all
/// answer that overrides every per-entry decision.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConflictDecisions {
    /// `true` replaces the existing file; `false` skips and keeps it.
    pub per_entry: std::collections::BTreeMap<String, bool>,
    /// `Some(true)` replaces every collision, `Some(false)` skips every
    /// collision, `None` consults [`Self::per_entry`].
    pub apply_all: Option<bool>,
}

impl ConflictDecisions {
    /// The run policy the sheet's answers select: apply-to-all collapses
    /// to [`ConflictPolicy::ReplaceAll`] / [`ConflictPolicy::SkipAll`];
    /// per-entry answers run under [`ConflictPolicy::Ask`] with
    /// [`Self::resolve`] as the consult hook.
    pub fn policy(&self) -> ConflictPolicy {
        match self.apply_all {
            Some(true) => ConflictPolicy::ReplaceAll,
            Some(false) => ConflictPolicy::SkipAll,
            None => ConflictPolicy::Ask,
        }
    }

    /// The answer for one colliding name. A name the scan missed — the
    /// destination changed between sheet and run — defaults to Skip, so
    /// an unlisted collision can never invent a replacement.
    pub fn resolve(&self, name: &str) -> ConflictChoice {
        match self.apply_all {
            Some(true) => ConflictChoice::ReplaceAll,
            Some(false) => ConflictChoice::SkipAll,
            None => match self.per_entry.get(name) {
                Some(true) => ConflictChoice::Replace,
                _ => ConflictChoice::Skip,
            },
        }
    }
}

/// Open `archive` within the on-disk cap, returning it rewound along with
/// the recognized leading bytes.
fn open_sniffed(archive: &Path) -> Result<(fs::File, Vec<u8>)> {
    let mut source = fs::File::open(archive)?;
    let packed = source.metadata()?.len();
    ensure!(packed <= listing::PACKED, "Archive exceeds 128 MiB on disk");
    source.rewind()?;
    let mut head = vec![0u8; 512];
    let read = source.read(&mut head)?;
    head.truncate(read);
    ensure!(listing::recognized(&head), "Not a supported archive");
    source.rewind()?;
    Ok((source, head))
}

/// The one synthetic member of a plain compressed stream.
fn stream_member_name(archive: &Path) -> String {
    archive
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("payload")
        .to_owned()
}

/// The names among `selection` (empty: every regular, safe member) that
/// already exist under `destination` (#415). A header-only scan: nothing is
/// written and the destination is never created. Encrypted members are
/// listed only when the run will carry the session password (`password`
/// #416) — without one they can never be written anyway.
pub fn collisions(
    archive: &Path,
    destination: &Path,
    selection: &[String],
    password: Option<&str>,
) -> Result<Vec<String>> {
    let (mut source, head) = open_sniffed(archive)?;

    let selected = if selection.is_empty() {
        None
    } else {
        Some(selection.iter().map(String::as_str).collect::<HashSet<_>>())
    };
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    let mut consider = |name: &str, regular: bool, encrypted: bool| {
        if !regular || (encrypted && password.is_none()) || !listing::safe(name) {
            return;
        }
        if selected.as_ref().is_some_and(|set| !set.contains(name)) {
            return;
        }
        if seen.insert(name.to_owned())
            && target_path(destination, name).is_some_and(|target| target.exists())
        {
            found.push(name.to_owned());
        }
    };

    if listing::is_zip(&head) {
        let count = listing::zip_count(&mut source)?;
        let mut zip = zip::ZipArchive::new(source)?;
        ensure!(zip.len() == count, "Duplicate or inconsistent ZIP entries");
        for index in 0..count {
            let entry = zip.by_index_raw(index)?;
            consider(entry.name(), zip_entry_regular(&entry), entry.encrypted());
        }
    } else if listing::is_sevenz(&head) {
        use sevenz_rust2::{ArchiveReader, Password};
        let pw = password.map(Password::from).unwrap_or_else(Password::empty);
        let mut reader = ArchiveReader::new_with_memory_limit(source, pw, 128 * 1024)
            .map_err(listing::sevenz_error)?;
        reader.set_thread_count(1);
        let archive = reader.archive();
        ensure!(
            archive.files.len() <= DEFAULT_ENTRIES,
            "Too many 7z entries"
        );
        for (index, entry) in archive.files.iter().enumerate() {
            consider(
                entry.name(),
                !entry.is_directory() && !entry.is_anti_item(),
                archive.is_file_encrypted(index),
            );
        }
    } else if listing::is_rar(&head) {
        ensure!(
            !listing::rar_split(&head),
            "Split or multi-volume RAR archives are not supported"
        );
        let rar = match password {
            Some(password) => unrar::Archive::with_password(archive, password),
            None => unrar::Archive::new(archive),
        };
        let mut headers = rar.open_for_listing().map_err(listing::rar_error)?;
        for entry in &mut headers {
            let entry = entry.map_err(listing::rar_error)?;
            ensure!(
                !entry.is_split(),
                "Split or multi-volume RAR archives are not supported"
            );
            let name = listing::rar_name(&entry.filename);
            consider(&name, !entry.is_directory(), entry.is_encrypted());
        }
    } else if listing::is_tar(&head) {
        scan_tar(tar::Archive::new(source), &mut consider)?;
    } else {
        let kind = listing::StreamKind::from_head(&head)
            .ok_or_else(|| anyhow::anyhow!("Archive type changed"))?;
        // The run's own recognition order: a compressed stream that hides a
        // TAR (TGZ/TBZ2/TXZ/TZST) scans its member names; plain streams scan
        // their one synthetic stem member. Bounded by the expanded budget.
        let mut decoder = kind.decoder(source)?;
        let mut inner = Vec::new();
        std::io::Read::by_ref(&mut decoder)
            .take(512)
            .read_to_end(&mut inner)?;
        if listing::is_tar(&inner) {
            let bounded = std::io::Cursor::new(inner)
                .chain(decoder.take(DEFAULT_EXPANDED + listing::TAR_OVERHEAD));
            scan_tar(tar::Archive::new(bounded), &mut consider)?;
        } else {
            let name = stream_member_name(archive);
            consider(&name, true, false);
        }
    }
    Ok(found)
}

// Header-only TAR walk for [`collisions`]: over a seekable source entries
// seek past member data; over bounded compressed decoders it reads through.
fn scan_tar<R: Read>(
    mut tar: tar::Archive<R>,
    consider: &mut dyn FnMut(&str, bool, bool),
) -> Result<()> {
    let mut count = 0usize;
    for entry in tar.entries()? {
        count += 1;
        ensure!(count <= DEFAULT_ENTRIES, "Too many TAR entries");
        let entry = entry?;
        let path_bytes = entry.path_bytes();
        let name = std::str::from_utf8(&path_bytes)?;
        consider(name, entry.header().entry_type().is_file(), false);
    }
    Ok(())
}

/// Whether Windows would write a name component somewhere else: it opens a
/// device for names such as `NUL` or `com1.txt`, drops trailing dots and
/// spaces, and refuses the rest.
fn windows_rewrites(part: &str) -> bool {
    let stem = part.split('.').next().unwrap_or_default().trim_end();
    let numbered = |port: &str| {
        stem.get(..3).is_some_and(|s| s.eq_ignore_ascii_case(port))
            && matches!(
                stem.get(3..),
                Some("0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
            )
    };
    part.ends_with(['.', ' ']) && !matches!(part, "." | "..")
        || part.contains(['<', '>', '"', '|', '?', '*'])
        || ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"]
            .iter()
            .any(|device| stem.eq_ignore_ascii_case(device))
        || numbered("COM")
        || numbered("LPT")
}

/// Compose the destination path for one member from the listing's own
/// archive-path guard (`pager::archive::safe`), joining sanitized
/// components under the destination. `None` for names that must never
/// reach the filesystem: traversal (`..`), absolute paths, Windows
/// separators or drive letters, control characters, oversized names.
pub fn target_path(destination: &Path, name: &str) -> Option<PathBuf> {
    if !crate::pager::archive::safe(name)
        || name.trim_end_matches('/').rsplit('/').next() == Some(".")
    {
        return None;
    }
    if cfg!(windows) && name.split('/').any(windows_rewrites) {
        return None;
    }
    let mut path = destination.to_path_buf();
    for part in name.split('/').filter(|part| !part.is_empty()) {
        path.push(part);
    }
    Some(path)
}

use crate::pager::archive as listing;
use anyhow::{Result, ensure};
use std::{
    collections::HashSet,
    fs,
    io::{Read, Seek, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// What the gate decided about one entry before anything touches disk.
enum Gate {
    /// Read the bytes and place them under the destination.
    Write,
    /// Not in the selection; no outcome, never recorded.
    Unselected,
    /// Recorded as skipped.
    Skip(SkipReason),
    /// The run stops here (budget or cancellation); the rest of the
    /// archive is covered by the run-level note, not per-entry outcomes.
    Stop,
}

struct Runner<'a> {
    destination: &'a Path,
    policy: ConflictPolicy,
    password: Option<&'a str>,
    budget: Budget,
    cancelled: &'a AtomicBool,
    on_conflict: &'a mut dyn FnMut(&str) -> ConflictChoice,
    /// Names still owed by the archive; `None` selects everything.
    pending: Option<HashSet<&'a str>>,
    out: Extraction,
    progress: &'a mut dyn FnMut(usize),
    used_entries: usize,
    used_bytes: u64,
    /// Set for a repack (#649): folders are created too, and each member's
    /// mode and modification time are kept to restore afterwards.
    stamps: Option<Vec<(String, Stamp)>>,
    /// Unix mode of the member being placed, when the archive records one.
    mode: Option<u32>,
}

/// Permission bits an extracted file gets: the archive's, never setuid,
/// setgid or sticky, and always readable by its owner.
#[cfg_attr(not(unix), allow(dead_code))]
fn file_mode(mode: Option<u32>) -> u32 {
    mode.map(|m| m & 0o777).filter(|m| *m != 0).unwrap_or(0o644) | 0o400
}

/// A member's Unix permission bits and modification time, when recorded.
type Stamp = (Option<u32>, Option<SystemTime>);

impl<'a> Runner<'a> {
    // Cancellation is consulted before anything else so a cancelled run
    // never even indexes the next member.
    fn gate(&mut self, name: &str, size: u64, kind: Kind, encrypted: bool) -> Gate {
        if self.cancelled.load(Ordering::Relaxed) {
            self.out.cancelled = true;
            return Gate::Stop;
        }
        if !self.pending.as_ref().is_none_or(|set| set.contains(name)) {
            return Gate::Unselected;
        }
        if self.used_entries >= self.budget.entries
            || self.used_bytes.saturating_add(size) > self.budget.expanded
        {
            self.out.truncated = true;
            return Gate::Stop;
        }
        self.used_entries += 1;
        self.used_bytes += size;
        self.take(name);
        if kind == Kind::Directory && self.stamps.is_some() {
            return self.folder(name);
        }
        if kind != Kind::File {
            return Gate::Skip(SkipReason::NotRegular);
        }
        if !listing::safe(name) {
            return Gate::Skip(SkipReason::UnsafePath);
        }
        if encrypted && self.password.is_none() {
            return Gate::Skip(SkipReason::Encrypted);
        }
        Gate::Write
    }

    /// Create a folder member inside a repack's private stage, which holds
    /// no links.
    fn folder(&mut self, name: &str) -> Gate {
        if name.trim_end_matches('/') == "." {
            return Gate::Unselected;
        }
        match target_path(self.destination, name) {
            Some(path) if fs::create_dir_all(&path).is_ok() => Gate::Unselected,
            Some(_) => Gate::Skip(SkipReason::Collision),
            None => Gate::Skip(SkipReason::UnsafePath),
        }
    }

    fn stamp(&mut self, name: &str, mode: Option<u32>, modified: Option<SystemTime>) {
        self.mode = mode;
        if let Some(stamps) = &mut self.stamps {
            stamps.push((name.to_owned(), (mode, modified)));
        }
    }

    fn take(&mut self, name: &str) {
        if let Some(pending) = self.pending.as_mut() {
            pending.remove(name);
        }
    }

    fn mark(&mut self, name: &str, reason: SkipReason) {
        self.out.outcomes.push(Outcome::Skipped {
            name: name.into(),
            reason,
        });
        (self.progress)(self.out.outcomes.len());
    }

    fn fail(&mut self, name: &str, message: String) {
        self.out.outcomes.push(Outcome::Failed {
            name: name.into(),
            message,
        });
        (self.progress)(self.out.outcomes.len());
    }

    /// Write one member atomically: temp file in the destination, then a
    /// rename into place, so a crash or cancel never leaves a half-written
    /// member under its final name. `Ok(false)`: the conflict sheet
    /// cancelled the run; what was already written stays.
    fn place(&mut self, name: &str, data: &[u8]) -> Result<bool> {
        let Some(target) = target_path(self.destination, name) else {
            self.mark(name, SkipReason::UnsafePath);
            return Ok(true);
        };
        // A sanitized relative name can still escape through an existing
        // directory symlink. Check each component before creating the next.
        let mut parent = self.destination.to_owned();
        for component in target
            .parent()
            .unwrap()
            .strip_prefix(self.destination)?
            .components()
        {
            parent.push(component);
            if let Err(error) = fs::create_dir(&parent) {
                if error.kind() != std::io::ErrorKind::AlreadyExists {
                    return Err(error.into());
                }
                if !fs::symlink_metadata(&parent)?.is_dir() {
                    self.mark(name, SkipReason::UnsafePath);
                    return Ok(true);
                }
            }
        }
        if self.policy != ConflictPolicy::Numbered && target.exists() {
            match self.policy {
                ConflictPolicy::ReplaceAll | ConflictPolicy::Numbered => {}
                ConflictPolicy::SkipAll => {
                    self.mark(name, SkipReason::Collision);
                    return Ok(true);
                }
                ConflictPolicy::Ask => match (self.on_conflict)(name) {
                    ConflictChoice::Replace => {}
                    ConflictChoice::ReplaceAll => self.policy = ConflictPolicy::ReplaceAll,
                    ConflictChoice::Skip => {
                        self.mark(name, SkipReason::Collision);
                        return Ok(true);
                    }
                    ConflictChoice::SkipAll => {
                        self.policy = ConflictPolicy::SkipAll;
                        self.mark(name, SkipReason::Collision);
                        return Ok(true);
                    }
                    ConflictChoice::Cancel => {
                        self.out.cancelled = true;
                        return Ok(false);
                    }
                },
            }
        }
        let mut temp = tempfile::NamedTempFile::new_in(self.destination)?;
        temp.write_all(data)?;
        #[cfg(unix)]
        temp.as_file()
            .set_permissions(std::os::unix::fs::PermissionsExt::from_mode(file_mode(
                self.mode,
            )))?;
        if self.policy == ConflictPolicy::Numbered {
            let stem = target.file_stem().unwrap().to_string_lossy();
            let ext = target
                .extension()
                .map(|e| format!(".{}", e.to_string_lossy()))
                .unwrap_or_default();
            let mut candidate = target.clone();
            for n in 1.. {
                if self.cancelled.load(Ordering::Relaxed) {
                    self.out.cancelled = true;
                    return Ok(false);
                }
                match temp.persist_noclobber(&candidate) {
                    Ok(_) => break,
                    Err(e)
                        if e.error.kind() == std::io::ErrorKind::AlreadyExists
                            && n <= DEFAULT_ENTRIES =>
                    {
                        temp = e.file;
                        candidate = target.with_file_name(format!("{stem}-{n}{ext}"));
                    }
                    Err(e) => return Err(e.error.into()),
                }
            }
        } else {
            temp.persist(&target).map_err(|e| e.error)?;
        }
        self.out.outcomes.push(Outcome::Written {
            name: name.into(),
            bytes: data.len() as u64,
        });
        (self.progress)(self.out.outcomes.len());
        Ok(true)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    File,
    Directory,
    /// Links, devices and everything else that is never written.
    Other,
}

impl Kind {
    fn new(directory: bool, regular: bool) -> Self {
        match (directory, regular) {
            (true, _) => Self::Directory,
            (false, true) => Self::File,
            (false, false) => Self::Other,
        }
    }
}

/// Whether Unix mode bits, when there are any, name a symbolic link.
fn is_link(mode: u32) -> bool {
    mode & 0o170000 == 0o120000
}

/// A calendar date as stored by ZIP, read back as UTC like
/// [`crate::archive_create`] writes it.
fn civil_time(date: (u16, u8, u8), time: (u8, u8, u8)) -> Option<SystemTime> {
    let midnight = chrono::NaiveDate::from_ymd_opt(date.0.into(), date.1.into(), date.2.into())?
        .and_time(chrono::NaiveTime::MIN)
        .and_utc()
        .timestamp();
    // Added rather than validated: a stray 62 seconds keeps the date.
    let seconds = midnight + i64::from(time.0) * 3600 + i64::from(time.1) * 60 + i64::from(time.2);
    Some(UNIX_EPOCH + Duration::from_secs(u64::try_from(seconds).ok()?))
}

/// 7Z keeps Unix modes in the high half of the Windows attributes.
fn sevenz_mode(entry: &sevenz_rust2::ArchiveEntry) -> Option<u32> {
    (entry.has_windows_attributes && entry.windows_attributes & 0x8000 != 0)
        .then(|| entry.windows_attributes >> 16)
}

fn sevenz_stamp(entry: &sevenz_rust2::ArchiveEntry, runner: &mut Runner<'_>) -> Kind {
    let mode = sevenz_mode(entry);
    let modified = entry
        .has_last_modified_date
        .then(|| SystemTime::from(entry.last_modified_date));
    runner.stamp(entry.name(), mode, modified);
    Kind::new(
        entry.is_directory(),
        !entry.is_anti_item() && !mode.is_some_and(is_link),
    )
}

// Bound every read by the member's declared size so a lying directory
// entry cannot expand past what the budget vetted. A size mismatch is a
// per-entry failure, not a run abort.
fn read_member(
    zip: &mut zip::ZipArchive<fs::File>,
    index: usize,
    size: u64,
    password: Option<&str>,
    encrypted: bool,
) -> std::result::Result<Vec<u8>, String> {
    let mut entry = if encrypted {
        zip.by_index_decrypt(index, password.unwrap_or_default().as_bytes())
            .map_err(|e| e.to_string())?
    } else {
        zip.by_index(index).map_err(|e| e.to_string())?
    };
    let mut bytes = Vec::new();
    (&mut entry)
        .take(size + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 != size {
        return Err("Member size mismatch".into());
    }
    Ok(bytes)
}

// A ZIP entry is written only when it is a file bit-wise and, when the
// mode is present, a regular file — matching the listing's own rule.
fn zip_entry_regular<R: Read>(entry: &zip::read::ZipFile<'_, R>) -> bool {
    entry.is_file()
        && entry
            .unix_mode()
            .is_none_or(|mode| matches!(mode & 0o170000, 0 | 0o100000))
}

// TAR and TGZ share this loop: per-entry gate, a read bounded and verified
// against the declared size, then the same atomic place() as ZIP.
fn extract_tar<R: Read>(archive: &mut tar::Archive<R>, runner: &mut Runner<'_>) -> Result<()> {
    for entry in archive.entries()? {
        let mut entry = entry?;
        let name = std::str::from_utf8(&entry.path_bytes())?.to_owned();
        let size = entry.size();
        let kind = entry.header().entry_type();
        // Archive-wide metadata (as `git archive` writes), not a member.
        if kind.is_pax_global_extensions() {
            continue;
        }
        let modified = entry.header().mtime().ok();
        runner.stamp(
            &name,
            entry.header().mode().ok(),
            modified.map(|s| UNIX_EPOCH + Duration::from_secs(s)),
        );
        match runner.gate(&name, size, Kind::new(kind.is_dir(), kind.is_file()), false) {
            Gate::Write => {
                let mut bytes = Vec::new();
                let read = (&mut entry)
                    .take(size + 1)
                    .read_to_end(&mut bytes)
                    .map(|_| bytes.len() as u64 == size);
                match read {
                    Ok(true) => {
                        if !runner.place(&name, &bytes)? {
                            break;
                        }
                    }
                    _ => runner.fail(&name, "Member size mismatch".into()),
                }
            }
            Gate::Skip(reason) => runner.mark(&name, reason),
            Gate::Stop => break,
            Gate::Unselected => {}
        }
    }
    Ok(())
}

fn extract_sevenz(source: fs::File, runner: &mut Runner<'_>) -> Result<()> {
    use sevenz_rust2::{ArchiveReader, Password};
    let password = runner
        .password
        .map(Password::from)
        .unwrap_or_else(Password::empty);
    let mut reader = ArchiveReader::new_with_memory_limit(source, password, 128 * 1024)
        .map_err(listing::sevenz_error)?;
    reader.set_thread_count(1);
    let archive = reader.archive();
    ensure!(
        archive.files.len() <= DEFAULT_ENTRIES,
        "Too many 7z entries"
    );
    let mut names = HashSet::new();
    ensure!(
        archive.files.iter().all(|e| names.insert(e.name())),
        "Duplicate 7z entries"
    );
    // Random reads of solid archives repeatedly inflate all preceding
    // members. Walk each block once when the decoder can open every stream.
    if archive.is_solid && (0..archive.files.len()).all(|i| !archive.is_file_encrypted(i)) {
        use sevenz_rust2::EntryDecision;
        reader
            .for_each_entries_with_decision(|entry, stream| {
                let name = entry.name();
                let size = entry.size();
                let kind = sevenz_stamp(entry, runner);
                match runner.gate(name, size, kind, false) {
                    Gate::Write => {
                        let mut bytes = Vec::new();
                        stream.take(size + 1).read_to_end(&mut bytes)?;
                        if bytes.len() as u64 != size {
                            runner.fail(name, "Member size mismatch".into());
                        } else if !runner.place(name, &bytes).map_err(std::io::Error::other)? {
                            return Ok(EntryDecision::Stop);
                        }
                    }
                    Gate::Skip(reason) => runner.mark(name, reason),
                    Gate::Unselected => {}
                    Gate::Stop => return Ok(EntryDecision::Stop),
                }
                Ok(EntryDecision::Continue)
            })
            .map_err(listing::sevenz_error)?;
        return Ok(());
    }
    for index in 0..archive.files.len() {
        let entry = &reader.archive().files[index];
        let name = entry.name().to_owned();
        let size = entry.size();
        let kind = sevenz_stamp(entry, runner);
        match runner.gate(&name, size, kind, reader.archive().is_file_encrypted(index)) {
            Gate::Write => match reader.read_file(&name) {
                Ok(bytes) if bytes.len() as u64 == size => {
                    if !runner.place(&name, &bytes)? {
                        break;
                    }
                }
                Ok(_) => runner.fail(&name, "Member size mismatch".into()),
                Err(e) => runner.fail(&name, listing::sevenz_error(e).to_string()),
            },
            Gate::Skip(reason) => runner.mark(&name, reason),
            Gate::Unselected => {}
            Gate::Stop => break,
        }
    }
    Ok(())
}

fn extract_rar(path: &Path, runner: &mut Runner<'_>) -> Result<()> {
    let open = || match runner.password {
        Some(password) => unrar::Archive::with_password(path, password),
        None => unrar::Archive::new(path),
    };
    // Preflight headers so a split volume lacking the main-header flag is
    // still refused before creating or writing anything.
    let mut names = Vec::new();
    {
        let mut headers = open().open_for_listing().map_err(listing::rar_error)?;
        for entry in &mut headers {
            let entry = entry.map_err(listing::rar_error)?;
            ensure!(
                !entry.is_split(),
                "Split or multi-volume RAR archives are not supported"
            );
            names.push((listing::rar_name(&entry.filename), entry.is_directory()));
        }
    }
    let mut read = 0;
    fs::create_dir_all(runner.destination)?;
    // Never let UnRAR choose output paths. Decode to bytes only after the gate.
    let mut stream = open().open_for_processing().map_err(listing::rar_error)?;
    while let Some(cursor) = stream.read_header().map_err(listing::rar_error)? {
        let entry = cursor.entry();
        ensure!(
            !entry.is_split(),
            "Split or multi-volume RAR archives are not supported"
        );
        let name = listing::rar_name(&entry.filename);
        let size = entry.unpacked_size;
        read += 1;
        // Unix hosts store the mode here; DOS attributes are far smaller.
        let mode = (entry.file_attr & 0o170000 != 0).then_some(entry.file_attr);
        let (date, time) = (entry.file_time >> 16, entry.file_time & 0xffff);
        let modified = civil_time(
            (
                1980 + (date >> 9) as u16,
                (date >> 5 & 15) as u8,
                (date & 31) as u8,
            ),
            (
                (time >> 11) as u8,
                (time >> 5 & 63) as u8,
                (time & 31) as u8 * 2,
            ),
        );
        runner.stamp(&name, mode, modified);
        let kind = Kind::new(entry.is_directory(), !mode.is_some_and(is_link));
        match runner.gate(&name, size, kind, entry.is_encrypted()) {
            Gate::Write => {
                match cursor.read() {
                    Ok((bytes, rest)) => {
                        if bytes.len() as u64 != size {
                            runner.fail(&name, "Member size mismatch".into());
                        } else if !runner.place(&name, &bytes)? {
                            break;
                        }
                        stream = rest;
                        continue;
                    }
                    Err(e) => {
                        // `cursor.read()` consumes the archive handle on error,
                        // so record the per-entry failure and stop cleanly.
                        runner.fail(&name, listing::rar_error(e).to_string());
                        for (name, directory) in names.iter().skip(read) {
                            let selected = runner
                                .pending
                                .as_ref()
                                .is_none_or(|set| set.contains(name.as_str()));
                            if selected && !directory {
                                runner.out.stopped_early = true;
                                runner.take(name);
                                runner.mark(name, SkipReason::NotReached);
                            }
                        }
                        break;
                    }
                }
            }
            Gate::Skip(reason) => runner.mark(&name, reason),
            Gate::Unselected => {}
            Gate::Stop => break,
        }
        stream = cursor.skip().map_err(listing::rar_error)?;
    }
    Ok(())
}

/// Extract the archive at `archive` into `destination` (#412). Only the
/// names in `selection` are written (empty selection: every entry), under
/// `policy` for collisions, with `password` for encrypted members, within
/// `budget`, stopping when `cancelled` is set. Collisions under
/// [`ConflictPolicy::Ask`] consult `on_conflict` per name. The source is
/// opened read-only and never modified; every written path is composed
/// through [`target_path`], so traversal names write nothing anywhere;
/// nested archives come out as opaque files. Archive-level refusals (not
/// an archive, over the listing's packed/entry caps, split volumes)
/// surface as `Err` before anything is written. `progress` reports completed
/// entries as they land (#413).
#[allow(clippy::too_many_arguments)]
pub fn extract_with_progress(
    archive: &Path,
    destination: &Path,
    selection: &[String],
    policy: ConflictPolicy,
    password: Option<&str>,
    budget: Budget,
    cancelled: &AtomicBool,
    on_conflict: &mut dyn FnMut(&str) -> ConflictChoice,
    progress: &mut dyn FnMut(usize),
) -> Result<Extraction> {
    run_stamped(
        archive,
        destination,
        selection,
        policy,
        password,
        budget,
        cancelled,
        on_conflict,
        progress,
        None,
    )
}

/// Whole-listing command. Report completed entries and keep every existing
/// file. `password` is the tab's verified session secret (#416) for
/// encrypted members; without one they are skipped as [`SkipReason::Encrypted`].
pub fn extract_whole(
    archive: &Path,
    destination: &Path,
    password: Option<&str>,
    cancelled: &AtomicBool,
    progress: &mut dyn FnMut(usize),
) -> Result<Extraction> {
    run_stamped(
        archive,
        destination,
        &[],
        ConflictPolicy::Numbered,
        password,
        Budget::default(),
        cancelled,
        &mut |_| ConflictChoice::Skip,
        progress,
        None,
    )
}

/// Everything safe in `archive`, folders included, into the private and empty
/// `destination`, restoring permissions and times (#649). A name that appears
/// twice keeps the first and reports the rest.
pub(crate) fn extract_for_repack(
    archive: &Path,
    destination: &Path,
    password: Option<&str>,
    cancelled: &AtomicBool,
) -> Result<Extraction> {
    run_stamped(
        archive,
        destination,
        &[],
        ConflictPolicy::SkipAll,
        password,
        Budget::default(),
        cancelled,
        &mut |_| ConflictChoice::Skip,
        &mut |_| {},
        Some(Vec::new()),
    )
}

/// Put back what extraction's private temp files do not carry. Best effort:
/// a member that was skipped has nothing to restore.
fn restore(destination: &Path, stamps: &[(String, Stamp)], run: &Extraction) {
    let written: HashSet<&str> = run
        .outcomes
        .iter()
        .filter_map(|o| match o {
            Outcome::Written { name, .. } => Some(name.as_str()),
            _ => None,
        })
        .collect();
    let mut done = HashSet::new();
    // The first of equal names is the one that was written.
    for (name, (mode, modified)) in stamps {
        if !written.contains(name.as_str()) || !done.insert(name) {
            continue;
        }
        let Some(path) = target_path(destination, name) else {
            continue;
        };
        // Windows changes times only through a handle that may write.
        let file = fs::OpenOptions::new()
            .read(true)
            .write(cfg!(windows))
            .open(&path);
        if let (Some(time), Ok(file)) = (modified, file) {
            let _ = file.set_modified(*time);
        }
        #[cfg(unix)]
        let _ = fs::set_permissions(
            &path,
            std::os::unix::fs::PermissionsExt::from_mode(file_mode(*mode)),
        );
        #[cfg(not(unix))]
        let _ = mode;
    }
}

#[allow(clippy::too_many_arguments)]
fn run_stamped(
    archive: &Path,
    destination: &Path,
    selection: &[String],
    policy: ConflictPolicy,
    password: Option<&str>,
    budget: Budget,
    cancelled: &AtomicBool,
    on_conflict: &mut dyn FnMut(&str) -> ConflictChoice,
    progress: &mut dyn FnMut(usize),
    stamps: Option<Vec<(String, Stamp)>>,
) -> Result<Extraction> {
    let (source, head) = open_sniffed(archive)?;

    let pending = if selection.is_empty() {
        None
    } else {
        Some(selection.iter().map(String::as_str).collect::<HashSet<_>>())
    };
    let mut runner = Runner {
        destination,
        policy,
        password,
        budget,
        cancelled,
        on_conflict,
        pending,
        out: Extraction::default(),
        progress,
        used_entries: 0,
        used_bytes: 0,
        stamps,
        mode: None,
    };

    if listing::is_zip(&head) {
        // Bound the central directory before ZipArchive builds its index,
        // exactly like the listing: classic single-volume ZIP only, capped
        // at the same 2,048 entries.
        let mut bounded = source;
        let count = listing::zip_count(&mut bounded)?;
        let mut zip = zip::ZipArchive::new(bounded)?;
        ensure!(zip.len() == count, "Duplicate or inconsistent ZIP entries");
        fs::create_dir_all(runner.destination)?;
        for index in 0..count {
            let (name, size, kind, encrypted) = {
                let entry = zip.by_index_raw(index)?;
                let modified = entry.last_modified().and_then(|t| {
                    civil_time(
                        (t.year(), t.month(), t.day()),
                        (t.hour(), t.minute(), t.second()),
                    )
                });
                runner.stamp(entry.name(), entry.unix_mode(), modified);
                (
                    entry.name().to_owned(),
                    entry.size(),
                    Kind::new(entry.is_dir(), zip_entry_regular(&entry)),
                    entry.encrypted(),
                )
            };
            match runner.gate(&name, size, kind, encrypted) {
                Gate::Write => {
                    let outcome = read_member(&mut zip, index, size, runner.password, encrypted);
                    match outcome {
                        Ok(bytes) => {
                            if !runner.place(&name, &bytes)? {
                                break;
                            }
                        }
                        Err(message) => runner.fail(&name, message),
                    }
                }
                Gate::Skip(reason) => runner.mark(&name, reason),
                Gate::Stop => break,
                Gate::Unselected => {}
            }
        }
    } else if listing::is_sevenz(&head) {
        fs::create_dir_all(runner.destination)?;
        extract_sevenz(source, &mut runner)?;
    } else if listing::is_rar(&head) {
        ensure!(
            !listing::rar_split(&head),
            "Split or multi-volume RAR archives are not supported"
        );
        extract_rar(archive, &mut runner)?;
    } else if listing::is_tar(&head) {
        fs::create_dir_all(runner.destination)?;
        extract_tar(&mut tar::Archive::new(source), &mut runner)?;
    } else {
        let kind = listing::StreamKind::from_head(&head)
            .ok_or_else(|| anyhow::anyhow!("Archive type changed"))?;
        // The listing's own recognition order: a compressed stream may still
        // hide a TAR (TGZ/TBZ2/TXZ/TZST), which extracts under the same rules.
        let mut decoder = kind.decoder(source)?;
        let mut inner = Vec::new();
        std::io::Read::by_ref(&mut decoder)
            .take(512)
            .read_to_end(&mut inner)?;
        fs::create_dir_all(runner.destination)?;
        if listing::is_tar(&inner) {
            // Hard cap on decompressed TAR stream bytes (payload budget plus
            // header/padding overhead) so trailing padding bombs halt cleanly.
            let stream_cap = runner
                .budget
                .expanded
                .saturating_add((runner.budget.entries as u64 + 2).saturating_mul(1024))
                .saturating_add(1024);
            let remaining = stream_cap.saturating_sub(inner.len() as u64);
            let mut tar =
                tar::Archive::new(std::io::Cursor::new(inner).chain(decoder.take(remaining)));
            extract_tar(&mut tar, &mut runner)?;
        } else {
            // Plain compressed stream: one synthetic member named after the
            // archive stem, so outcomes and the written file agree.
            let name = stream_member_name(archive);
            if runner.cancelled.load(Ordering::Relaxed) {
                runner.out.cancelled = true;
            } else if runner
                .pending
                .as_ref()
                .is_some_and(|set| !set.contains(name.as_str()))
            {
                // Not selected: nothing to do.
            } else if runner.used_entries >= runner.budget.entries {
                runner.out.truncated = true;
            } else {
                // The sniffed head is already decompressed output: keep it.
                // Bound the rest by what the budget could still admit; a
                // payload past it truncates the run without writing.
                let remaining = runner.budget.expanded.saturating_sub(runner.used_bytes);
                let mut bytes = inner;
                let had = bytes.len() as u64;
                if had > remaining {
                    runner.out.truncated = true;
                } else {
                    decoder.take(remaining - had + 1).read_to_end(&mut bytes)?;
                    if bytes.len() as u64 > remaining {
                        runner.out.truncated = true;
                    } else {
                        runner.used_entries += 1;
                        runner.used_bytes += bytes.len() as u64;
                        runner.take(&name);
                        if !runner.place(&name, &bytes)? {
                            runner.out.cancelled = true;
                        }
                    }
                }
            }
        }
    }

    // Selected names the archive never had are failures, not silence.
    if let Some(missing) = runner.pending.take() {
        for name in missing {
            runner.fail(name, "Not present in archive".into());
        }
    }
    if let Some(stamps) = &runner.stamps {
        restore(destination, stamps, &runner.out);
    }
    Ok(runner.out)
}

/// Shared unpack/output helpers for the archive test modules.
#[cfg(test)]
pub(crate) mod test_support {
    use super::extract_whole;
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::Path;
    use std::sync::atomic::AtomicBool;

    /// Unpack `archive` into a scratch dir and map every extracted file's
    /// name to its bytes. Fails the test when any member failed.
    pub(crate) fn unpack(
        archive: &Path,
        password: Option<&str>,
        cancel: &AtomicBool,
    ) -> BTreeMap<String, Vec<u8>> {
        let dir = tempfile::tempdir().unwrap();
        let run = extract_whole(
            archive,
            dir.path(),
            password,
            &Default::default(),
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(run.failed(), 0, "{:?}", run.outcomes);
        let mut found = BTreeMap::new();
        let mut folders = vec![dir.path().to_path_buf()];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                let name = path.strip_prefix(dir.path()).unwrap().to_string_lossy();
                if path.is_dir() {
                    folders.push(path.clone());
                } else {
                    found.insert(
                        name.replace(std::path::MAIN_SEPARATOR, "/"),
                        fs::read(&path).unwrap(),
                    );
                }
            }
        }
        found
    }

    /// Every entry of `dir`, sorted.
    pub(crate) fn sorted_dir_names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::BTreeMap, fs, io::Write, sync::Arc};

    use tempfile::tempdir;

    #[test]
    fn names_windows_would_write_elsewhere_are_recognized() {
        for name in [
            "NUL", "nul.txt", "Com1", "lpt9.log", "COM¹", "con .txt", "a.", "a ", "a?b", "a|b",
        ] {
            assert!(windows_rewrites(name), "{name}");
        }
        for name in [
            "null",
            "com",
            "com10",
            "console.txt",
            "a.b",
            ".env",
            ".",
            "",
            "é",
        ] {
            assert!(!windows_rewrites(name), "{name}");
        }
    }

    #[test]
    fn zip_dates_read_back_as_utc_and_an_impossible_date_is_dropped() {
        let at = |date, time| civil_time(date, time).map(|t| t.duration_since(UNIX_EPOCH).unwrap());
        assert_eq!(
            at((2024, 2, 29), (13, 45, 62)),
            Some(Duration::from_secs(1_709_214_362))
        );
        assert_eq!(at((1980, 0, 0), (0, 0, 0)), None);
    }

    // Programmatic fixtures, as the listing tests do; tiny zip bytes for
    // nested-archive opacity checks.
    fn zip_fixture(path: &Path, members: &[(&str, Vec<u8>)]) {
        let file = fs::File::create(path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        for (name, data) in members {
            zip.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(data).unwrap();
        }
        zip.finish().unwrap();
    }

    fn extract(
        archive: &Path,
        destination: &Path,
        selection: &[String],
        policy: ConflictPolicy,
        password: Option<&str>,
        budget: Budget,
        cancelled: &AtomicBool,
        on_conflict: &mut dyn FnMut(&str) -> ConflictChoice,
    ) -> Result<Extraction> {
        extract_with_progress(
            archive,
            destination,
            selection,
            policy,
            password,
            budget,
            cancelled,
            on_conflict,
            &mut |_| {},
        )
    }

    fn extract_selected(
        archive: &Path,
        destination: &Path,
        selection: &[String],
        password: Option<&str>,
        cancelled: &AtomicBool,
        progress: &mut dyn FnMut(usize),
    ) -> Result<Extraction> {
        run_stamped(
            archive,
            destination,
            selection,
            ConflictPolicy::Numbered,
            password,
            Budget::default(),
            cancelled,
            &mut |_| ConflictChoice::Skip,
            progress,
            None,
        )
    }

    fn no_conflicts() -> impl FnMut(&str) -> ConflictChoice {
        |_| panic!("conflict sheet must not be consulted without a collision")
    }

    #[test]
    fn listing_formats_unpack_safe_files_only() -> Result<()> {
        for (fixture, name, expected, count) in [
            ("testdata/basic.7z", "notes.txt", "seven notes", 2),
            ("fixtures/basic.rar", "docs/note.txt", "hello rar\n", 2),
            ("fixtures/basic5.rar", "docs/note.txt", "hello rar\n", 1),
        ] {
            let dir = tempdir()?;
            let dest = dir.path().join("out");
            let source = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("src/pager")
                .join(fixture);
            let run = extract(
                &source,
                &dest,
                &[],
                ConflictPolicy::SkipAll,
                None,
                Budget::default(),
                &AtomicBool::new(false),
                &mut no_conflicts(),
            )?;
            assert_eq!(run.extracted(), count);
            assert_eq!(fs::read_to_string(dest.join(name))?, expected);
            assert!(!dir.path().join("escape").exists());
        }
        Ok(())
    }

    #[test]
    fn whole_archive_progress_can_cancel_after_a_numbered_write() -> Result<()> {
        let dir = tempdir()?;
        let archive = dir.path().join("bundle.zip");
        zip_fixture(&archive, &two_files());
        fs::write(dir.path().join("notes.txt"), "keep")?;
        let flag = AtomicBool::new(false);
        let run = extract_whole(&archive, dir.path(), None, &flag, &mut |done| {
            if done == 1 {
                flag.store(true, Ordering::Relaxed);
            }
        })?;
        assert!(run.cancelled);
        assert_eq!(fs::read(dir.path().join("notes.txt"))?, b"keep");
        assert_eq!(fs::read(dir.path().join("notes-1.txt"))?, b"hello");
        assert!(!dir.path().join("fresh.txt").exists());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn whole_archive_never_follows_directory_links() -> Result<()> {
        let dir = tempdir()?;
        let archive = dir.path().join("bundle.zip");
        let dest = dir.path().join("out");
        fs::create_dir(&dest)?;
        std::os::unix::fs::symlink(dir.path(), dest.join("link"))?;
        zip_fixture(&archive, &[("link/escaped", vec![1])]);
        let run = extract_whole(&archive, &dest, None, &AtomicBool::new(false), &mut |_| {})?;
        assert_eq!(run.skipped(), 1);
        assert!(!dir.path().join("escaped").exists());
        Ok(())
    }

    #[test]
    fn selected_extraction_preserves_structure_and_accounts_partial_failures() -> Result<()> {
        let dir = tempdir()?;
        let archive = dir.path().join("bundle.zip");
        zip_fixture(
            &archive,
            &[
                ("notes.txt", b"hello".to_vec()),
                ("docs/deep/file.md", b"md".to_vec()),
            ],
        );
        let destination = dir.path().join("out");

        let run = extract_selected(
            &archive,
            &destination,
            &[
                "notes.txt".into(),
                "docs/deep/file.md".into(),
                "gone.txt".into(),
            ],
            None,
            &AtomicBool::new(false),
            &mut |_| {},
        )?;

        // Internal directory structure is preserved under the destination.
        assert_eq!(fs::read(destination.join("notes.txt"))?, b"hello");
        assert_eq!(fs::read(destination.join("docs/deep/file.md"))?, b"md");
        // A selected name the archive never had is a per-entry failure, and
        // the summary accounts for it alongside the writes.
        assert_eq!(
            completion_message(&run),
            "Extracted 2 files · 1 failed · gone.txt: Not present in archive"
        );
        assert!(run.outcomes.contains(&Outcome::Failed {
            name: "gone.txt".into(),
            message: "Not present in archive".into(),
        }));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn selected_extraction_never_follows_links_or_selected_hostile_paths() -> Result<()> {
        let dir = tempdir()?;
        let archive = dir.path().join("bundle.zip");
        let dest = dir.path().join("out");
        fs::create_dir(&dest)?;
        // An existing directory symlink inside the destination must not
        // give a selected member an escape route.
        std::os::unix::fs::symlink(dir.path(), dest.join("link"))?;
        zip_fixture(
            &archive,
            &[
                ("link/escaped", vec![1]),
                ("../evil.txt", b"x".to_vec()),
                ("safe.txt", b"ok".to_vec()),
            ],
        );

        let run = extract_selected(
            &archive,
            &dest,
            &[
                "link/escaped".into(),
                "../evil.txt".into(),
                "safe.txt".into(),
            ],
            None,
            &AtomicBool::new(false),
            &mut |_| {},
        )?;

        assert!(!dir.path().join("escaped").exists());
        assert!(!dir.path().join("evil.txt").exists());
        assert_eq!(fs::read(dest.join("safe.txt"))?, b"ok");
        assert_eq!(run.extracted(), 1);
        assert_eq!(run.skipped(), 2);
        Ok(())
    }

    #[test]
    fn selected_extraction_numbers_collisions_and_cancels_like_the_whole_run() -> Result<()> {
        let dir = tempdir()?;
        let archive = dir.path().join("bundle.zip");
        zip_fixture(&archive, &two_files());
        fs::write(dir.path().join("notes.txt"), "keep")?;
        let flag = AtomicBool::new(false);

        let run = extract_selected(
            &archive,
            dir.path(),
            &two_files()
                .into_iter()
                .map(|(n, _)| n.into())
                .collect::<Vec<_>>(),
            None,
            &flag,
            &mut |done| {
                if done == 1 {
                    flag.store(true, Ordering::Relaxed);
                }
            },
        )?;

        // Numbered-sibling policy on collision, shared cancellation flag,
        // and what was already written stays.
        assert!(run.cancelled);
        assert_eq!(fs::read(dir.path().join("notes.txt"))?, b"keep");
        assert_eq!(fs::read(dir.path().join("notes-1.txt"))?, b"hello");
        assert!(!dir.path().join("fresh.txt").exists());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn extraction_keeps_file_modes_without_special_bits() -> Result<()> {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempdir()?;
        let archive = dir.path().join("modes.zip");
        let mut zip = zip::ZipWriter::new(fs::File::create(&archive)?);
        for (name, mode) in [("run.sh", 0o755), ("note.txt", 0o640)] {
            let options = zip::write::SimpleFileOptions::default().unix_permissions(mode);
            zip.start_file(name, options)?;
            zip.write_all(b"x")?;
        }
        zip.finish()?;
        let tar = dir.path().join("suid.tar");
        let mut builder = tar::Builder::new(fs::File::create(&tar)?);
        let mut header = tar::Header::new_gnu();
        header.set_mode(0o6755);
        header.set_size(1);
        builder.append_data(&mut header, "suid", &b"x"[..])?;
        builder.finish()?;
        let out = dir.path().join("out");
        extract_all(&archive, &out);
        extract_all(&tar, &out);
        for (name, mode) in [("run.sh", 0o755), ("note.txt", 0o640), ("suid", 0o755)] {
            let held = fs::metadata(out.join(name))?.permissions().mode();
            assert_eq!(held & 0o7777, mode, "{name}");
        }
        Ok(())
    }

    #[test]
    fn a_damaged_rar_member_reports_the_members_it_never_reached() -> Result<()> {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/pager/fixtures");
        let mut bytes = fs::read(fixtures.join("basic.rar"))?;
        let at = bytes
            .windows(9)
            .position(|w| w == b"hello rar")
            .expect("a stored member");
        bytes[at] ^= 0xff;
        let dir = tempdir()?;
        let archive = dir.path().join("damaged.rar");
        fs::write(&archive, bytes)?;
        let run = extract_all(&archive, &dir.path().join("out"));
        assert!(run.stopped_early, "{:?}", run.outcomes);
        assert!(run.outcomes.iter().any(|o| matches!(
            o,
            Outcome::Skipped {
                reason: SkipReason::NotReached,
                ..
            }
        )));
        assert!(completion_message(&run).contains("stopped early"));
        Ok(())
    }

    #[test]
    fn traversal_names_never_compose_outside_the_destination() {
        let dest = Path::new("/dest");
        for hostile in [
            "../evil",
            "a/../../b",
            "/etc/passwd",
            "C:\\evil",
            "ok\\..\\x",
            "a\0b",
            "",
            "a//b",
            ".",
            "a/.",
        ] {
            assert_eq!(
                target_path(dest, hostile),
                None,
                "hostile name {hostile:?} must not compose"
            );
        }
        assert_eq!(
            target_path(dest, "docs/readme.md"),
            Some(dest.join("docs/readme.md"))
        );
    }

    #[test]
    fn summary_reports_successes_skips_failures_and_notes() {
        let run = Extraction {
            outcomes: vec![
                Outcome::Written {
                    name: "a.txt".into(),
                    bytes: 3,
                },
                Outcome::Written {
                    name: "b/c.txt".into(),
                    bytes: 5,
                },
                Outcome::Skipped {
                    name: "d.txt".into(),
                    reason: SkipReason::Collision,
                },
                Outcome::Skipped {
                    name: "../e".into(),
                    reason: SkipReason::UnsafePath,
                },
                Outcome::Failed {
                    name: "f.txt".into(),
                    message: "size mismatch".into(),
                },
            ],
            ..Extraction::default()
        };
        assert_eq!(
            completion_message(&run),
            "Extracted 2 files · 2 skipped · 1 failed · f.txt: size mismatch"
        );
        assert!(completion_message(&run).ends_with("f.txt: size mismatch"));

        let skipped_only = Extraction {
            outcomes: vec![
                Outcome::Written {
                    name: "a.txt".into(),
                    bytes: 3,
                },
                Outcome::Skipped {
                    name: "d".into(),
                    reason: SkipReason::NotRegular,
                },
                Outcome::Skipped {
                    name: "e.txt".into(),
                    reason: SkipReason::Encrypted,
                },
            ],
            ..Extraction::default()
        };
        assert_eq!(
            completion_message(&skipped_only),
            "Extracted 1 file · 2 skipped · Encrypted"
        );

        let one = Extraction {
            outcomes: vec![Outcome::Written {
                name: "a.txt".into(),
                bytes: 3,
            }],
            ..Extraction::default()
        };
        assert_eq!(completion_message(&one), "Extracted 1 file");

        let mut stopped = one.clone();
        stopped.truncated = true;
        assert!(completion_message(&stopped).ends_with(" · stopped at the extraction budget"));

        let mut cancelled = one;
        cancelled.cancelled = true;
        assert!(completion_message(&cancelled).ends_with(" · cancelled, kept what was written"));
    }

    fn extract_all(archive: &Path, destination: &Path) -> Extraction {
        extract(
            archive,
            destination,
            &[],
            ConflictPolicy::SkipAll,
            None,
            Budget::default(),
            &AtomicBool::new(false),
            &mut no_conflicts(),
        )
        .unwrap()
    }

    #[test]
    fn whole_zip_writes_sanitized_members_and_keeps_nested_archives_opaque() -> Result<()> {
        let dir = tempdir()?;
        let archive = dir.path().join("bundle.zip");
        let inner = dir.path().join("scratch");
        fs::create_dir(&inner)?;
        let inner_path = inner.join("inner.zip");
        zip_fixture(&inner_path, &[("x.txt", b"inside".to_vec())]);
        let inner_bytes = fs::read(&inner_path)?;
        zip_fixture(
            &archive,
            &[
                ("notes.txt", b"hello".to_vec()),
                ("docs/deep/file.md", b"md".to_vec()),
                ("inner.zip", inner_bytes.clone()),
                ("../evil.txt", b"x".to_vec()),
            ],
        );
        let source_before = fs::read(&archive)?;
        let destination = dir.path().join("out");
        let outside = dir.path().join("evil.txt");

        let run = extract_all(&archive, &destination);

        // Nothing was ever written outside the destination.
        assert!(!outside.exists(), "traversal member must not escape");
        assert_eq!(fs::read(&archive)?, source_before, "source unmodified");
        assert_eq!(fs::read(destination.join("notes.txt"))?, b"hello");
        assert_eq!(fs::read(destination.join("docs/deep/file.md"))?, b"md");
        // Nested archive: opaque bytes, never re-extracted.
        assert_eq!(fs::read(destination.join("inner.zip"))?, inner_bytes);
        assert_eq!(
            run.outcomes,
            vec![
                Outcome::Written {
                    name: "notes.txt".into(),
                    bytes: 5,
                },
                Outcome::Written {
                    name: "docs/deep/file.md".into(),
                    bytes: 2,
                },
                Outcome::Written {
                    name: "inner.zip".into(),
                    bytes: inner_bytes.len() as u64,
                },
                Outcome::Skipped {
                    name: "../evil.txt".into(),
                    reason: SkipReason::UnsafePath,
                },
            ]
        );
        assert_eq!(
            completion_message(&run),
            "Extracted 3 files · 1 skipped · Unsafe path"
        );
        Ok(())
    }

    #[test]
    fn selection_writes_only_chosen_entries_and_reports_missing_names() -> Result<()> {
        let dir = tempdir()?;
        let archive = dir.path().join("bundle.zip");
        zip_fixture(
            &archive,
            &[
                ("notes.txt", b"hello".to_vec()),
                ("docs/deep/file.md", b"md".to_vec()),
            ],
        );
        let destination = dir.path().join("out");

        let run = extract(
            &archive,
            &destination,
            &["docs/deep/file.md".into()],
            ConflictPolicy::SkipAll,
            None,
            Budget::default(),
            &AtomicBool::new(false),
            &mut no_conflicts(),
        )
        .unwrap();

        assert!(!destination.join("notes.txt").exists());
        assert_eq!(fs::read(destination.join("docs/deep/file.md"))?, b"md");
        assert_eq!(completion_message(&run), "Extracted 1 file");

        let missing = extract(
            &archive,
            &dir.path().join("out2"),
            &["gone.txt".into()],
            ConflictPolicy::SkipAll,
            None,
            Budget::default(),
            &AtomicBool::new(false),
            &mut no_conflicts(),
        )
        .unwrap();
        assert_eq!(
            missing.outcomes,
            vec![Outcome::Failed {
                name: "gone.txt".into(),
                message: "Not present in archive".into(),
            }]
        );
        Ok(())
    }

    fn two_files() -> Vec<(&'static str, Vec<u8>)> {
        vec![
            ("notes.txt", b"hello".to_vec()),
            ("fresh.txt", b"new".to_vec()),
        ]
    }

    #[test]
    fn skip_all_never_touches_existing_names() -> Result<()> {
        let dir = tempdir()?;
        let archive = dir.path().join("bundle.zip");
        zip_fixture(&archive, &two_files());
        let destination = dir.path().join("out");
        fs::create_dir_all(&destination)?;
        fs::write(destination.join("notes.txt"), b"old")?;

        let run = extract_all(&archive, &destination);

        assert_eq!(fs::read(destination.join("notes.txt"))?, b"old");
        assert_eq!(fs::read(destination.join("fresh.txt"))?, b"new");
        assert_eq!(
            run.outcomes,
            vec![
                Outcome::Skipped {
                    name: "notes.txt".into(),
                    reason: SkipReason::Collision,
                },
                Outcome::Written {
                    name: "fresh.txt".into(),
                    bytes: 3,
                },
            ]
        );
        Ok(())
    }

    #[test]
    fn replace_all_overwrites_existing_names_with_new_bytes() -> Result<()> {
        let dir = tempdir()?;
        let archive = dir.path().join("bundle.zip");
        zip_fixture(&archive, &two_files());
        let destination = dir.path().join("out");
        fs::create_dir_all(&destination)?;
        fs::write(destination.join("notes.txt"), b"old and much longer")?;

        let run = extract(
            &archive,
            &destination,
            &[],
            ConflictPolicy::ReplaceAll,
            None,
            Budget::default(),
            &AtomicBool::new(false),
            &mut no_conflicts(),
        )
        .unwrap();

        assert_eq!(fs::read(destination.join("notes.txt"))?, b"hello");
        assert_eq!(run.extracted(), 2);
        assert_eq!(completion_message(&run), "Extracted 2 files");
        Ok(())
    }

    #[test]
    fn ask_resolves_one_collision_at_a_time_until_apply_to_all() -> Result<()> {
        let dir = tempdir()?;
        let archive = dir.path().join("bundle.zip");
        zip_fixture(&archive, &two_files());
        let destination = dir.path().join("out");
        fs::create_dir_all(&destination)?;
        fs::write(destination.join("notes.txt"), b"old")?;
        fs::write(destination.join("fresh.txt"), b"old")?;

        let mut asked = Vec::new();
        let mut choices = [ConflictChoice::Replace, ConflictChoice::Skip].into_iter();
        let run = extract(
            &archive,
            &destination,
            &[],
            ConflictPolicy::Ask,
            None,
            Budget::default(),
            &AtomicBool::new(false),
            &mut |name: &str| {
                asked.push(name.to_owned());
                choices.next().unwrap_or(ConflictChoice::Cancel)
            },
        )
        .unwrap();

        // Consulted once per collision, in archive order; existing bytes
        // only change for the Replace answer.
        assert_eq!(asked, ["notes.txt", "fresh.txt"]);
        assert_eq!(fs::read(destination.join("notes.txt"))?, b"hello");
        assert_eq!(fs::read(destination.join("fresh.txt"))?, b"old");
        assert_eq!(
            completion_message(&run),
            "Extracted 1 file · 1 skipped · 1 name already existed"
        );
        Ok(())
    }

    #[test]
    fn ask_adopted_replace_all_answers_the_rest_silently() -> Result<()> {
        let dir = tempdir()?;
        let archive = dir.path().join("bundle.zip");
        zip_fixture(&archive, &two_files());
        let destination = dir.path().join("out");
        fs::create_dir_all(&destination)?;
        fs::write(destination.join("notes.txt"), b"old")?;
        fs::write(destination.join("fresh.txt"), b"old")?;

        let mut asked = 0;
        let run = extract(
            &archive,
            &destination,
            &[],
            ConflictPolicy::Ask,
            None,
            Budget::default(),
            &AtomicBool::new(false),
            &mut |_name: &str| {
                asked += 1;
                ConflictChoice::ReplaceAll
            },
        )
        .unwrap();

        assert_eq!(asked, 1, "apply-to-all must not consult again");
        assert_eq!(fs::read(destination.join("notes.txt"))?, b"hello");
        assert_eq!(fs::read(destination.join("fresh.txt"))?, b"new");
        assert_eq!(run.extracted(), 2);
        Ok(())
    }

    #[test]
    fn ask_cancel_backs_out_before_writing_and_keeps_what_was_written() -> Result<()> {
        let dir = tempdir()?;
        let archive = dir.path().join("bundle.zip");
        zip_fixture(&archive, &two_files());
        let destination = dir.path().join("out");
        fs::create_dir_all(&destination)?;
        fs::write(destination.join("notes.txt"), b"old")?;

        let run = extract(
            &archive,
            &destination,
            &[],
            ConflictPolicy::Ask,
            None,
            Budget::default(),
            &AtomicBool::new(false),
            &mut |_| ConflictChoice::Cancel,
        )
        .unwrap();

        assert_eq!(fs::read(destination.join("notes.txt"))?, b"old");
        assert!(!destination.join("fresh.txt").exists());
        assert!(run.cancelled);
        // The cancelled-on entry was never written nor decided: no outcome.
        assert_eq!(
            completion_message(&run),
            "Extracted 0 files · cancelled, kept what was written"
        );
        Ok(())
    }

    #[test]
    fn budget_stops_the_run_with_a_truncation_note() -> Result<()> {
        let dir = tempdir()?;
        let archive = dir.path().join("bundle.zip");
        zip_fixture(
            &archive,
            &[
                ("a.txt", vec![b'a'; 10]),
                ("b.txt", vec![b'b'; 10]),
                ("c.txt", vec![b'c'; 10]),
            ],
        );
        let destination = dir.path().join("out");

        let run = extract(
            &archive,
            &destination,
            &[],
            ConflictPolicy::SkipAll,
            None,
            Budget {
                entries: 2,
                ..Budget::default()
            },
            &AtomicBool::new(false),
            &mut no_conflicts(),
        )
        .unwrap();

        assert!(destination.join("a.txt").exists());
        assert!(destination.join("b.txt").exists());
        assert!(!destination.join("c.txt").exists());
        assert!(run.truncated);
        assert!(!run.cancelled);
        assert_eq!(
            completion_message(&run),
            "Extracted 2 files · stopped at the extraction budget"
        );

        // A byte budget that the second entry would overflow stops too.
        let bytes_only = extract(
            &archive,
            &dir.path().join("out2"),
            &[],
            ConflictPolicy::SkipAll,
            None,
            Budget {
                expanded: 15,
                ..Budget::default()
            },
            &AtomicBool::new(false),
            &mut no_conflicts(),
        )
        .unwrap();
        assert!(dir.path().join("out2/a.txt").exists());
        assert!(!dir.path().join("out2/b.txt").exists());
        assert_eq!(bytes_only.extracted(), 1);
        assert!(bytes_only.truncated);
        Ok(())
    }

    #[test]
    fn cancellation_keeps_what_was_already_written() -> Result<()> {
        let dir = tempdir()?;
        let archive = dir.path().join("bundle.zip");
        zip_fixture(&archive, &two_files());
        let destination = dir.path().join("out");
        fs::create_dir_all(&destination)?;
        fs::write(destination.join("notes.txt"), b"old")?;

        // Cancel from the conflict callback after the first member lands:
        // the flag is consulted before every entry.
        let cancelled = Arc::new(AtomicBool::new(false));
        let flag = cancelled.clone();
        let run = extract(
            &archive,
            &destination,
            &[],
            ConflictPolicy::Ask,
            None,
            Budget::default(),
            &cancelled,
            &mut move |_| {
                flag.store(true, Ordering::Relaxed);
                ConflictChoice::Replace
            },
        )
        .unwrap();

        assert_eq!(fs::read(destination.join("notes.txt"))?, b"hello");
        assert!(!destination.join("fresh.txt").exists());
        assert!(run.cancelled);
        assert!(!run.truncated);
        Ok(())
    }

    fn tar_fixture(path: &Path, members: &[(&str, Option<Vec<u8>>)]) {
        // tar::Builder refuses hostile paths, so every entry is a
        // handcrafted ustar record; hostile names are exactly what a
        // hostile archive would carry.
        let mut out = Vec::new();
        for (name, data) in members {
            out.extend(match data {
                Some(bytes) => raw_tar_entry(name, bytes, b'0'),
                None => raw_tar_entry(name, &[], b'5'),
            });
        }
        out.extend(vec![0u8; 1024]); // end-of-archive blocks
        fs::write(path, out).unwrap();
    }

    // One handcrafted ustar header + data record.
    fn raw_tar_entry(name: &str, data: &[u8], kind: u8) -> Vec<u8> {
        let mut header = vec![0u8; 512];
        let name_bytes = name.as_bytes();
        header[..name_bytes.len()].copy_from_slice(name_bytes);
        header[100..108].copy_from_slice(b"0000644\0");
        header[108..116].copy_from_slice(b"0000000\0");
        header[116..124].copy_from_slice(b"0000000\0");
        let size = format!("{:011o}\0", data.len());
        header[124..136].copy_from_slice(size.as_bytes());
        header[136..148].copy_from_slice(b"00000000000\0");
        header[156] = kind;
        header[257..262].copy_from_slice(b"ustar");
        header[263..265].copy_from_slice(b"00");
        for byte in &mut header[148..156] {
            *byte = b' ';
        }
        let sum: u32 = header.iter().map(|&byte| u32::from(byte)).sum();
        let checksum = format!("{:06o}\0 ", sum);
        header[148..156].copy_from_slice(checksum.as_bytes());
        let mut out = header;
        out.extend_from_slice(data);
        let padding = (512 - data.len() % 512) % 512;
        out.extend(std::iter::repeat(0u8).take(padding));
        out
    }

    fn gzip_bytes(data: &[u8]) -> Vec<u8> {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn tar_writes_regular_members_and_skips_unsafe_and_non_regular() -> Result<()> {
        let dir = tempdir()?;
        let archive = dir.path().join("bundle.tar");
        tar_fixture(
            &archive,
            &[
                ("notes.txt", Some(b"hello".to_vec())),
                ("docs/", None),
                ("sub/deep.md", Some(b"md".to_vec())),
                ("../evil.txt", Some(b"x".to_vec())),
            ],
        );
        let destination = dir.path().join("out");

        let run = extract_all(&archive, &destination);

        assert_eq!(fs::read(destination.join("notes.txt"))?, b"hello");
        assert_eq!(fs::read(destination.join("sub/deep.md"))?, b"md");
        assert!(!dir.path().join("evil.txt").exists());
        assert_eq!(
            run.outcomes,
            vec![
                Outcome::Written {
                    name: "notes.txt".into(),
                    bytes: 5,
                },
                Outcome::Skipped {
                    name: "docs/".into(),
                    reason: SkipReason::NotRegular,
                },
                Outcome::Written {
                    name: "sub/deep.md".into(),
                    bytes: 2,
                },
                Outcome::Skipped {
                    name: "../evil.txt".into(),
                    reason: SkipReason::UnsafePath,
                },
            ]
        );
        Ok(())
    }

    #[test]
    fn tgz_decompresses_and_extracts_under_the_same_rules() -> Result<()> {
        let dir = tempdir()?;
        let archive = dir.path().join("bundle.tar.gz");
        let mut tar = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(5);
        header.set_cksum();
        tar.append_data(&mut header, "inner.txt", b"hello".as_slice())?;
        let bytes = tar.into_inner()?;
        fs::write(&archive, gzip_bytes(&bytes))?;
        let destination = dir.path().join("out");

        let run = extract_all(&archive, &destination);

        assert_eq!(fs::read(destination.join("inner.txt"))?, b"hello");
        assert_eq!(run.extracted(), 1);
        Ok(())
    }

    #[test]
    fn gzip_payload_writes_the_archive_stem() -> Result<()> {
        let dir = tempdir()?;
        let archive = dir.path().join("notes.txt.gz");
        fs::write(&archive, gzip_bytes(b"hello"))?;
        let destination = dir.path().join("out");

        let run = extract_all(&archive, &destination);

        assert_eq!(fs::read(destination.join("notes.txt"))?, b"hello");
        assert_eq!(
            run.outcomes,
            vec![Outcome::Written {
                name: "notes.txt".into(),
                bytes: 5,
            }]
        );
        Ok(())
    }

    // #415: the pre-write collision scan and the sheet's decisions.

    #[test]
    fn collision_scan_lists_existing_selected_regular_safe_names_only() -> Result<()> {
        let dir = tempdir()?;
        let archive = dir.path().join("bundle.zip");
        zip_fixture(
            &archive,
            &[
                ("notes.txt", b"hello".to_vec()),
                ("docs/deep/file.md", b"md".to_vec()),
                ("fresh.txt", b"new".to_vec()),
                ("../evil.txt", b"x".to_vec()),
            ],
        );
        let destination = dir.path().join("out");
        // The parent of a member exists but the member itself does not:
        // no collision for docs/deep/file.md.
        fs::create_dir_all(destination.join("docs/deep"))?;
        fs::write(destination.join("notes.txt"), "old")?;
        fs::write(destination.join("fresh.txt"), "old")?;
        fs::write(destination.join("unrelated.zip"), b"z")?;

        let found = collisions(&archive, &destination, &[], None)?;
        assert_eq!(found, ["notes.txt", "fresh.txt"]);

        // The sheet's scan honors the selection exactly like the run.
        let selected = collisions(&archive, &destination, &["fresh.txt".into()], None)?;
        assert_eq!(selected, ["fresh.txt"]);

        // A missing destination is scanned, never created.
        let never = dir.path().join("never");
        assert!(collisions(&archive, &never, &[], None)?.is_empty());
        assert!(!never.exists());
        Ok(())
    }

    #[test]
    fn collision_scan_covers_tar_members_and_the_gzip_stem() -> Result<()> {
        let dir = tempdir()?;
        let tar_path = dir.path().join("bundle.tar");
        tar_fixture(
            &tar_path,
            &[
                ("notes.txt", Some(b"hello".to_vec())),
                ("docs/", None),
                ("../evil.txt", Some(b"x".to_vec())),
            ],
        );
        let destination = dir.path().join("out");
        fs::create_dir_all(destination.join("docs"))?;
        fs::write(destination.join("notes.txt"), "old")?;

        // Folder members are never written, so "docs" existing is no
        // collision; only the regular name is listed.
        assert_eq!(
            collisions(&tar_path, &destination, &[], None)?,
            ["notes.txt"]
        );

        // TGZ: same member names behind gzip.
        let mut tar = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(5);
        header.set_cksum();
        tar.append_data(&mut header, "inner.txt", b"hello".as_slice())?;
        let tgz_path = dir.path().join("bundle.tar.gz");
        fs::write(&tgz_path, gzip_bytes(&tar.into_inner()?))?;
        fs::write(destination.join("inner.txt"), "old")?;
        assert_eq!(
            collisions(&tgz_path, &destination, &[], None)?,
            ["inner.txt"]
        );

        // Plain gzip: the synthetic stem name the run will write.
        let gz_path = dir.path().join("notes.txt.gz");
        fs::write(&gz_path, gzip_bytes(b"hello"))?;
        assert_eq!(
            collisions(&gz_path, &destination, &[], None)?,
            ["notes.txt"]
        );
        Ok(())
    }

    #[test]
    fn sheet_decisions_replace_and_skip_per_entry_and_default_to_skip() -> Result<()> {
        let dir = tempdir()?;
        let archive = dir.path().join("bundle.zip");
        zip_fixture(&archive, &two_files());
        let destination = dir.path().join("out");
        fs::create_dir_all(&destination)?;
        fs::write(destination.join("notes.txt"), b"old")?;
        fs::write(destination.join("fresh.txt"), b"old")?;

        let decisions = ConflictDecisions {
            per_entry: BTreeMap::from([("notes.txt".into(), true)]),
            ..ConflictDecisions::default()
        };
        assert_eq!(decisions.policy(), ConflictPolicy::Ask);
        // A collision the scan missed defaults to keeping the existing file.
        assert_eq!(decisions.resolve("unlisted.txt"), ConflictChoice::Skip);
        assert_eq!(decisions.resolve("notes.txt"), ConflictChoice::Replace);

        let run = extract(
            &archive,
            &destination,
            &[],
            decisions.policy(),
            None,
            Budget::default(),
            &AtomicBool::new(false),
            &mut |name: &str| decisions.resolve(name),
        )?;

        assert_eq!(fs::read(destination.join("notes.txt"))?, b"hello");
        assert_eq!(fs::read(destination.join("fresh.txt"))?, b"old");
        assert_eq!(
            completion_message(&run),
            "Extracted 1 file · 1 skipped · 1 name already existed"
        );
        Ok(())
    }

    #[test]
    fn apply_to_all_sheet_decisions_drive_the_whole_run() -> Result<()> {
        let dir = tempdir()?;
        let archive = dir.path().join("bundle.zip");
        zip_fixture(&archive, &two_files());

        let replace = ConflictDecisions {
            apply_all: Some(true),
            ..ConflictDecisions::default()
        };
        assert_eq!(replace.policy(), ConflictPolicy::ReplaceAll);
        let destination = dir.path().join("replace");
        fs::create_dir_all(&destination)?;
        fs::write(destination.join("notes.txt"), b"old")?;
        let run = extract(
            &archive,
            &destination,
            &[],
            replace.policy(),
            None,
            Budget::default(),
            &AtomicBool::new(false),
            &mut |name: &str| replace.resolve(name),
        )?;
        assert_eq!(fs::read(destination.join("notes.txt"))?, b"hello");
        assert_eq!(fs::read(destination.join("fresh.txt"))?, b"new");
        assert_eq!(completion_message(&run), "Extracted 2 files");

        let skip = ConflictDecisions {
            apply_all: Some(false),
            ..ConflictDecisions::default()
        };
        assert_eq!(skip.policy(), ConflictPolicy::SkipAll);
        let destination = dir.path().join("skip");
        fs::create_dir_all(&destination)?;
        fs::write(destination.join("notes.txt"), b"old")?;
        let run = extract(
            &archive,
            &destination,
            &[],
            skip.policy(),
            None,
            Budget::default(),
            &AtomicBool::new(false),
            &mut |name: &str| skip.resolve(name),
        )?;
        assert_eq!(fs::read(destination.join("notes.txt"))?, b"old");
        assert_eq!(fs::read(destination.join("fresh.txt"))?, b"new");
        assert_eq!(
            completion_message(&run),
            "Extracted 1 file · 1 skipped · 1 name already existed"
        );
        Ok(())
    }

    #[test]
    fn completion_message_accounts_collision_skips_and_cancellation() {
        let mut run = Extraction {
            outcomes: vec![
                Outcome::Written {
                    name: "a.txt".into(),
                    bytes: 3,
                },
                Outcome::Skipped {
                    name: "notes.txt".into(),
                    reason: SkipReason::Collision,
                },
                Outcome::Skipped {
                    name: "fresh.txt".into(),
                    reason: SkipReason::Collision,
                },
            ],
            ..Extraction::default()
        };
        assert!(completion_message(&run).contains(" · 2 names already existed"));

        run.outcomes[1] = Outcome::Skipped {
            name: "notes.txt".into(),
            reason: SkipReason::Collision,
        };
        run.outcomes[2] = Outcome::Skipped {
            name: "docs/".into(),
            reason: SkipReason::NotRegular,
        };
        assert!(completion_message(&run).contains(" · 1 name already existed"));

        // A sheet Cancel mid-run keeps the written files and says so.
        run.cancelled = true;
        assert_eq!(
            completion_message(&run),
            "Extracted 1 file · 2 skipped · 1 name already existed · \
             cancelled, kept what was written"
        );
    }

    #[test]
    fn non_archives_are_refused_before_anything_is_written() -> Result<()> {
        let dir = tempdir()?;
        let archive = dir.path().join("plain.txt");
        fs::write(&archive, b"not an archive")?;
        let destination = dir.path().join("out");

        let refused = extract(
            &archive,
            &destination,
            &[],
            ConflictPolicy::SkipAll,
            None,
            Budget::default(),
            &AtomicBool::new(false),
            &mut no_conflicts(),
        );
        assert!(refused.is_err());
        assert!(!destination.join("plain.txt").exists());
        Ok(())
    }

    // #416: the tab's verified session password rides the same run seam.

    const SEVENZ_ENCRYPTED: &[u8] = include_bytes!("pager/testdata/encrypted.7z");

    #[test]
    fn password_runs_write_encrypted_members_and_the_scan_sees_them() -> Result<()> {
        let dir = tempdir()?;
        let archive = dir.path().join("vault.7z");
        fs::write(&archive, SEVENZ_ENCRYPTED)?;
        let destination = dir.path().join("out");

        // Without a password the encrypted member is skipped honestly.
        let locked = extract_whole(
            &archive,
            &destination,
            None,
            &AtomicBool::new(false),
            &mut |_| {},
        )?;
        assert_eq!(
            completion_message(&locked),
            "Extracted 0 files · 1 skipped · Encrypted"
        );
        assert!(!destination.join("vault.txt").exists());

        // With the verified password the same run writes it.
        let run = extract_whole(
            &archive,
            &destination,
            Some("secret"),
            &AtomicBool::new(false),
            &mut |_| {},
        )?;
        assert_eq!(fs::read(destination.join("vault.txt"))?, b"hush hush");
        assert_eq!(run.extracted(), 1);

        // A wrong password surfaces as a per-entry failure, never silence.
        let wrong = extract(
            &archive,
            &dir.path().join("out-wrong"),
            &[],
            ConflictPolicy::Numbered,
            Some("nope"),
            Budget::default(),
            &AtomicBool::new(false),
            &mut no_conflicts(),
        )?;
        assert_eq!(wrong.failed(), 1);
        assert!(
            wrong
                .outcomes
                .iter()
                .any(|o| matches!(o, Outcome::Failed { name, .. } if name == "vault.txt"))
        );

        // Selected extraction honors the password too.
        let selected = extract_selected(
            &archive,
            &dir.path().join("out-sel"),
            &["vault.txt".into()],
            Some("secret"),
            &AtomicBool::new(false),
            &mut |_| {},
        )?;
        assert_eq!(
            fs::read(dir.path().join("out-sel/vault.txt"))?,
            b"hush hush"
        );
        assert_eq!(selected.extracted(), 1);

        // The collision scan lists encrypted members only when the run will
        // carry the password.
        fs::write(destination.join("vault.txt"), b"existing")?;
        assert!(collisions(&archive, &destination, &[], None)?.is_empty());
        assert_eq!(
            collisions(&archive, &destination, &[], Some("secret"))?,
            ["vault.txt"]
        );
        Ok(())
    }

    #[test]
    fn password_runs_cover_zipcrypto_entries() -> Result<()> {
        let dir = tempdir()?;
        let archive = dir.path().join("vault.zip");
        crate::pager::archive::write_zipcrypto_zip(
            &archive,
            "hush",
            &[("vault.txt", b"inside".as_slice())],
        );
        let destination = dir.path().join("out");

        let locked = extract_whole(
            &archive,
            &destination,
            None,
            &AtomicBool::new(false),
            &mut |_| {},
        )?;
        assert_eq!(locked.skipped(), 1);
        assert!(!destination.join("vault.txt").exists());

        let run = extract_whole(
            &archive,
            &destination,
            Some("hush"),
            &AtomicBool::new(false),
            &mut |_| {},
        )?;
        assert_eq!(fs::read(destination.join("vault.txt"))?, b"inside");
        assert_eq!(run.extracted(), 1);

        let wrong = extract_whole(
            &archive,
            &dir.path().join("out-wrong"),
            Some("nope"),
            &AtomicBool::new(false),
            &mut |_| {},
        )?;
        assert_eq!(wrong.failed(), 1);
        Ok(())
    }

    fn bzip2_bytes(data: &[u8]) -> Vec<u8> {
        let mut encoder = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::fast());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    fn xz_bytes(data: &[u8]) -> Vec<u8> {
        let options = lzma_rust2::XzOptions::with_preset(1);
        let mut writer = lzma_rust2::XzWriter::new(Vec::new(), options).unwrap();
        writer.write_all(data).unwrap();
        writer.finish().unwrap()
    }

    fn zstd_bytes(data: &[u8]) -> Vec<u8> {
        ruzstd::encoding::compress_to_vec(data, ruzstd::encoding::CompressionLevel::Fastest)
    }

    fn raw_tar_bytes(members: &[(&str, Option<&[u8]>)]) -> Vec<u8> {
        let mut out = Vec::new();
        for (name, data) in members {
            out.extend(match data {
                Some(bytes) => raw_tar_entry(name, bytes, b'0'),
                None => raw_tar_entry(name, &[], b'5'),
            });
        }
        out.extend(std::iter::repeat_n(0u8, 1024));
        out
    }

    #[test]
    fn bzip2_xz_zstd_extract_all_selected_collisions_and_nested_opacity() -> Result<()> {
        let dir = tempdir()?;
        let inner_zip_path = dir.path().join("inner.zip");
        zip_fixture(&inner_zip_path, &[("nested.txt", b"stay opaque".to_vec())]);
        let inner_zip = fs::read(&inner_zip_path)?;
        let tar = raw_tar_bytes(&[
            ("notes.txt", Some(b"hello")),
            ("docs/", None),
            ("sub/deep.md", Some(b"md")),
            ("inner.zip", Some(&inner_zip)),
            ("../evil.txt", Some(b"x")),
            ("/abs.txt", Some(b"x")),
            ("C:\\win.txt", Some(b"x")),
            ("ok\\..\\x", Some(b"x")),
            ("bad\x01name", Some(b"x")),
        ]);

        for (tar_ext, single_ext, compress) in [
            ("tar.bz2", "bz2", bzip2_bytes as fn(&[u8]) -> Vec<u8>),
            ("tar.xz", "xz", xz_bytes),
            ("tar.zst", "zst", zstd_bytes),
        ] {
            let archive = dir.path().join(format!("bundle.{tar_ext}"));
            fs::write(&archive, compress(&tar))?;
            let dest = dir.path().join(format!("out-{tar_ext}"));
            let run = extract_all(&archive, &dest);

            assert_eq!(fs::read(dest.join("notes.txt"))?, b"hello");
            assert_eq!(fs::read(dest.join("sub/deep.md"))?, b"md");
            // Nested archive comes out opaque, never re-extracted.
            assert_eq!(fs::read(dest.join("inner.zip"))?, inner_zip);
            assert!(!dest.join("nested.txt").exists());
            // Hostile traversal paths never write outside destination.
            assert!(!dir.path().join("evil.txt").exists());
            assert!(!dir.path().join("abs.txt").exists());
            assert_eq!(run.extracted(), 3, "{tar_ext}: {:?}", run.outcomes);
            let unsafe_skips = run
                .outcomes
                .iter()
                .filter(|o| {
                    matches!(
                        o,
                        Outcome::Skipped {
                            reason: SkipReason::UnsafePath,
                            ..
                        }
                    )
                })
                .count();
            assert_eq!(unsafe_skips, 5, "{tar_ext}: {:?}", run.outcomes);

            // Selected extraction writes only chosen member.
            let sel_dest = dir.path().join(format!("sel-{tar_ext}"));
            let sel = extract_selected(
                &archive,
                &sel_dest,
                &["sub/deep.md".into()],
                None,
                &AtomicBool::new(false),
                &mut |_| {},
            )?;
            assert_eq!(sel.extracted(), 1);
            assert_eq!(fs::read(sel_dest.join("sub/deep.md"))?, b"md");
            assert!(!sel_dest.join("notes.txt").exists());

            // Collision scan sees existing safe regular entries only.
            let coll_dest = dir.path().join(format!("coll-{tar_ext}"));
            fs::create_dir_all(coll_dest.join("docs"))?;
            fs::write(coll_dest.join("notes.txt"), b"old")?;
            assert_eq!(collisions(&archive, &coll_dest, &[], None)?, ["notes.txt"]);

            // Single-stream extraction writes the archive stem.
            let single = dir.path().join(format!("payload.txt.{single_ext}"));
            fs::write(&single, compress(b"stream data"))?;
            let single_dest = dir.path().join(format!("out-{single_ext}"));
            let single_run = extract_all(&single, &single_dest);
            assert_eq!(single_run.extracted(), 1);
            assert_eq!(fs::read(single_dest.join("payload.txt"))?, b"stream data");
            fs::write(single_dest.join("payload.txt"), b"old")?;
            assert_eq!(
                collisions(&single, &single_dest, &[], None)?,
                ["payload.txt"]
            );
        }
        Ok(())
    }

    #[test]
    fn bzip2_xz_zstd_enforce_entry_and_expanded_budgets() -> Result<()> {
        let dir = tempdir()?;
        let tar = raw_tar_bytes(&[
            ("a.txt", Some(b"1234567890")),
            ("b.txt", Some(b"1234567890")),
        ]);
        for (ext, single_ext, compress) in [
            ("tar.bz2", "bz2", bzip2_bytes as fn(&[u8]) -> Vec<u8>),
            ("tar.xz", "xz", xz_bytes),
            ("tar.zst", "zst", zstd_bytes),
            ("tar.gz", "gz", gzip_bytes),
        ] {
            let archive = dir.path().join(format!("budget.{ext}"));
            fs::write(&archive, compress(&tar))?;
            let run = extract(
                &archive,
                &dir.path().join(format!("e-{ext}")),
                &[],
                ConflictPolicy::SkipAll,
                None,
                Budget {
                    entries: 1,
                    ..Budget::default()
                },
                &AtomicBool::new(false),
                &mut no_conflicts(),
            )?;
            assert_eq!(run.extracted(), 1, "{ext}");
            assert!(run.truncated, "{ext}");

            let by_bytes = extract(
                &archive,
                &dir.path().join(format!("b-{ext}")),
                &[],
                ConflictPolicy::SkipAll,
                None,
                Budget {
                    expanded: 15,
                    ..Budget::default()
                },
                &AtomicBool::new(false),
                &mut no_conflicts(),
            )?;
            assert_eq!(by_bytes.extracted(), 1, "{ext}");
            assert!(by_bytes.truncated, "{ext}");

            // Single-stream obeys both entries: 0 and expanded byte cap.
            let single = dir.path().join(format!("one.txt.{single_ext}"));
            fs::write(&single, compress(b"0123456789"))?;
            let zero_entries = extract(
                &single,
                &dir.path().join(format!("z-{single_ext}")),
                &[],
                ConflictPolicy::SkipAll,
                None,
                Budget {
                    entries: 0,
                    ..Budget::default()
                },
                &AtomicBool::new(false),
                &mut no_conflicts(),
            )?;
            assert_eq!(zero_entries.extracted(), 0, "{single_ext}");
            assert!(zero_entries.truncated, "{single_ext}");

            let over_bytes = extract(
                &single,
                &dir.path().join(format!("o-{single_ext}")),
                &[],
                ConflictPolicy::SkipAll,
                None,
                Budget {
                    expanded: 5,
                    ..Budget::default()
                },
                &AtomicBool::new(false),
                &mut no_conflicts(),
            )?;
            assert_eq!(over_bytes.extracted(), 0, "{single_ext}");
            assert!(over_bytes.truncated, "{single_ext}");
        }
        Ok(())
    }

    #[test]
    fn rar_selected_traversal_and_split_refusal_never_write_outside_or_create_dest() -> Result<()> {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/pager/fixtures");
        // Selected extraction on RAR4 and RAR5.
        for (fixture, member, expected) in [
            ("basic.rar", "docs/note.txt", "hello rar\n"),
            ("basic5.rar", "docs/note.txt", "hello rar\n"),
        ] {
            let dir = tempdir()?;
            let dest = dir.path().join("sel");
            let run = extract_selected(
                &fixtures.join(fixture),
                &dest,
                &[member.into()],
                None,
                &AtomicBool::new(false),
                &mut |_| {},
            )?;
            assert_eq!(run.extracted(), 1);
            assert_eq!(fs::read_to_string(dest.join(member))?, expected);
        }

        // Hostile traversal entry in folders.rar is skipped, never escapes.
        let dir = tempdir()?;
        let dest = dir.path().join("out");
        let run = extract_all(&fixtures.join("folders.rar"), &dest);
        assert!(!dir.path().join("outside.txt").exists());
        assert!(run.outcomes.iter().any(|o| matches!(
            o,
            Outcome::Skipped {
                name,
                reason: SkipReason::UnsafePath
            } if name.contains("outside.txt")
        )));
        assert!(dest.join("docs/deep.txt").exists());

        // Split/multi-volume RAR4 and RAR5 refuse before creating destination.
        for split in ["split.rar", "split5.rar"] {
            let dir = tempdir()?;
            let dest = dir.path().join("never-created");
            let err = extract(
                &fixtures.join(split),
                &dest,
                &[],
                ConflictPolicy::Numbered,
                None,
                Budget::default(),
                &AtomicBool::new(false),
                &mut no_conflicts(),
            )
            .unwrap_err();
            assert!(
                err.to_string().contains("Split or multi-volume RAR"),
                "{split}: {err}"
            );
            assert!(!dest.exists(), "{split} must not create destination");
        }
        Ok(())
    }
}
