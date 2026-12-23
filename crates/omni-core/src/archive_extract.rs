//! Pure archive extraction engine (#412): sanitized member paths, collision
//! policy, entry/byte budget and a completion summary. GPUI-free: the shell
//! supplies inputs and renders [`Extraction`] through [`summary`].

/// Expanded-bytes budget for one extraction run: deliberately distinct from
/// the 64 MiB listing cap so legitimately larger archives still unpack
/// (spec #391). Hitting the cap stops the run with a truncation note.
pub const DEFAULT_EXPANDED: u64 = 2 << 30;

/// Same entry cap as the listing.
pub const DEFAULT_ENTRIES: usize = crate::pager::archive::ENTRIES;

/// What to do when an extracted name already exists in the destination.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictPolicy {
    /// Consult the shell's conflict sheet per collision (#415).
    Ask,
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
}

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

/// Human-readable completion summary for a finished extraction (#412): the
/// success count always, plus skip/failure counts and budget-truncation or
/// cancellation notes when they apply. Mirrors the EPUB export summary.
pub fn summary(run: &Extraction) -> String {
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
    if run.truncated {
        out.push_str(" · stopped at the extraction budget");
    }
    if run.cancelled {
        out.push_str(" · cancelled, kept what was written");
    }
    out
}

/// Compose the destination path for one member from the listing's own
/// archive-path guard (`pager::archive::safe`), joining sanitized
/// components under the destination. `None` for names that must never
/// reach the filesystem: traversal (`..`), absolute paths, Windows
/// separators or drive letters, control characters, oversized names.
pub fn target_path(destination: &Path, name: &str) -> Option<PathBuf> {
    if !crate::pager::archive::safe(name) {
        return None;
    }
    let mut path = destination.to_path_buf();
    for part in name.split('/').filter(|part| !part.is_empty()) {
        path.push(part);
    }
    Some(path)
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
/// surface as `Err` before anything is written.
use crate::pager::archive as listing;
use anyhow::{Result, ensure};
use std::{
    collections::HashSet,
    fs,
    io::{Read, Seek, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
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
    used_entries: usize,
    used_bytes: u64,
}

impl<'a> Runner<'a> {
    // Cancellation is consulted before anything else so a cancelled run
    // never even indexes the next member.
    fn gate(&mut self, name: &str, size: u64, regular: bool, encrypted: bool) -> Gate {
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
        if !regular {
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
    }

    fn fail(&mut self, name: &str, message: String) {
        self.out.outcomes.push(Outcome::Failed {
            name: name.into(),
            message,
        });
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
        if target.exists() {
            match self.policy {
                ConflictPolicy::ReplaceAll => {}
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
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut temp = tempfile::NamedTempFile::new_in(self.destination)?;
        temp.write_all(data)?;
        temp.persist(&target)
            .map_err(|e| anyhow::anyhow!("{}", e.error))?;
        self.out.outcomes.push(Outcome::Written {
            name: name.into(),
            bytes: data.len() as u64,
        });
        Ok(true)
    }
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

// TAR and TGZ share this loop: per-entry gate, a read bounded and verified
// against the declared size, then the same atomic place() as ZIP.
fn extract_tar<R: Read>(archive: &mut tar::Archive<R>, runner: &mut Runner<'_>) -> Result<()> {
    for entry in archive.entries()? {
        let mut entry = entry?;
        let name = std::str::from_utf8(&entry.path_bytes())?.to_owned();
        let size = entry.size();
        let regular = entry.header().entry_type().is_file();
        match runner.gate(&name, size, regular, false) {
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

pub fn extract(
    archive: &Path,
    destination: &Path,
    selection: &[String],
    policy: ConflictPolicy,
    password: Option<&str>,
    budget: Budget,
    cancelled: &AtomicBool,
    on_conflict: &mut dyn FnMut(&str) -> ConflictChoice,
) -> Result<Extraction> {
    fs::create_dir_all(destination)?;
    let mut source = fs::File::open(archive)?;
    let packed = source.metadata()?.len();
    ensure!(packed <= listing::PACKED, "Archive exceeds 128 MiB on disk");
    source.rewind()?;
    let mut head = vec![0u8; 512];
    let read = source.read(&mut head)?;
    head.truncate(read);
    ensure!(listing::recognized(&head), "Not a supported archive");
    source.rewind()?;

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
        used_entries: 0,
        used_bytes: 0,
    };

    if listing::is_zip(&head) {
        // Bound the central directory before ZipArchive builds its index,
        // exactly like the listing: classic single-volume ZIP only, capped
        // at the same 2,048 entries.
        let mut bounded = source;
        let count = listing::zip_count(&mut bounded)?;
        let mut zip = zip::ZipArchive::new(bounded)?;
        ensure!(zip.len() == count, "Duplicate or inconsistent ZIP entries");
        for index in 0..count {
            let (name, size, regular, encrypted) = {
                let entry = zip.by_index_raw(index)?;
                (
                    entry.name().to_owned(),
                    entry.size(),
                    entry.is_file()
                        && entry
                            .unix_mode()
                            .is_none_or(|mode| matches!(mode & 0o170000, 0 | 0o100000)),
                    entry.encrypted(),
                )
            };
            match runner.gate(&name, size, regular, encrypted) {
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
    } else if listing::is_tar(&head) {
        extract_tar(&mut tar::Archive::new(source), &mut runner)?;
    } else {
        ensure!(head.starts_with(&[0x1f, 0x8b]), "Archive type changed");
        // The listing's own recognition order: gzip may still hide a TAR
        // (TGZ), which extracts under the same per-entry rules.
        let mut decoder = flate2::read::MultiGzDecoder::new(source);
        let mut inner = Vec::new();
        std::io::Read::by_ref(&mut decoder)
            .take(512)
            .read_to_end(&mut inner)?;
        if listing::is_tar(&inner) {
            let mut tar = tar::Archive::new(std::io::Cursor::new(inner).chain(decoder));
            extract_tar(&mut tar, &mut runner)?;
        } else {
            // Plain gzip: one synthetic member named after the archive
            // stem, so outcomes and the written file agree.
            let name = archive
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or("payload")
                .to_owned();
            if runner.cancelled.load(Ordering::Relaxed) {
                runner.out.cancelled = true;
            } else if runner
                .pending
                .as_ref()
                .is_some_and(|set| !set.contains(name.as_str()))
            {
                // Not selected: nothing to do.
            } else {
                // The sniffed head is already decompressed output: keep it.
                // Bound the rest by what the budget could still admit; a
                // payload past it truncates the run without writing.
                let remaining = runner.budget.expanded - runner.used_bytes;
                let mut bytes = inner;
                let had = bytes.len() as u64;
                if had > remaining {
                    runner.out.truncated = true;
                } else {
                    decoder.take(remaining - had + 1).read_to_end(&mut bytes)?;
                    if bytes.len() as u64 > remaining {
                        runner.out.truncated = true;
                    } else {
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
    Ok(runner.out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, io, io::Write, sync::Arc};

    use tempfile::tempdir;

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

    fn no_conflicts() -> impl FnMut(&str) -> ConflictChoice {
        |_| panic!("conflict sheet must not be consulted without a collision")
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
        assert_eq!(summary(&run), "Extracted 2 files · 2 skipped · 1 failed");

        let one = Extraction {
            outcomes: vec![Outcome::Written {
                name: "a.txt".into(),
                bytes: 3,
            }],
            ..Extraction::default()
        };
        assert_eq!(summary(&one), "Extracted 1 file");

        let mut stopped = one.clone();
        stopped.truncated = true;
        assert!(summary(&stopped).ends_with(" · stopped at the extraction budget"));

        let mut cancelled = one;
        cancelled.cancelled = true;
        assert!(summary(&cancelled).ends_with(" · cancelled, kept what was written"));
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
        assert_eq!(summary(&run), "Extracted 3 files · 1 skipped");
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
        assert_eq!(summary(&run), "Extracted 1 file");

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
        assert_eq!(summary(&run), "Extracted 2 files");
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
        assert_eq!(summary(&run), "Extracted 1 file · 1 skipped");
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
            summary(&run),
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
            summary(&run),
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
}
