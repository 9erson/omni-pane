//! Shared file-watch lifecycle for the media viewers: the file stamp
//! (modification time plus byte size plus a bounded content fingerprint)
//! with its comparison, the roughly
//! one-second background poll loop scheduled through the GPUI background
//! executor, the generation counter that marks superseded background
//! completions stale, and the set-path entry point that re-arms the
//! lifecycle for a newly opened or newly targeted file, leaving no residue
//! from the previous file.
//!
//! Adapter shape: a viewer embeds [`FileWatch`] and supplies its watch
//! getter and change-detected step to [`poll_loop`]; stamping,
//! polling, staleness handling and reset are this module's job. The stamp
//! state machine and the formatters carry no GPUI types.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use gpui::{Context, Window};

/// The file stamp: modification time plus byte size plus a bounded content
/// fingerprint. `None` time means the file's metadata has no readable
/// modification time; a missing file reads as a stamp with no metadata at
/// all.
///
/// The fingerprint covers the first and last 4 KiB so same-size rewrites
/// inside the volume's mtime granularity (or with the mtime preserved by
/// `cp -p`, `rsync --times`, `touch -r`) are still detected. It is
/// in-memory only — never persisted — so std's `DefaultHasher` suffices.
/// A `None` fingerprint means the content could not be read (vanished
/// between the metadata stat and the open, permissions) or the stamp was
/// built without a content read (`from_metadata`, `synthetic`);
/// comparison then degrades to the (mtime, size) behavior. Residual window: a same-size rewrite whose
/// head and tail 4 KiB both match, e.g. a purely interior edit, still
/// compares unchanged.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Stamp {
    pub modified: Option<SystemTime>,
    pub len: u64,
    /// `false` when the file does not exist or metadata is unreadable.
    pub exists: bool,
    /// [`std::collections::hash_map::DefaultHasher`] hash of the head and,
    /// for files larger than one window, tail 4 KiB. `None` when the
    /// content could not be read or the stamp was built without a
    /// content read; comparison then degrades to (mtime, size, existence).
    pub fingerprint: Option<u64>,
}

/// How many bytes are fingerprinted at each end of the file.
const FINGERPRINT_WINDOW: u64 = 4 * 1024;

impl Stamp {
    /// A metadata-only stamp for a file known to exist, without a content
    /// fingerprint. For sources that hold a directory entry but not the
    /// file's bytes; comparison degrades to (mtime, size).
    pub fn from_metadata(meta: &std::fs::Metadata) -> Self {
        Self {
            modified: meta.modified().ok(),
            len: meta.len(),
            exists: true,
            fingerprint: None,
        }
    }

    /// A stamp with a synthesized modification time for cache entries that
    /// stand in for a real file stamp (bounded folder-size/count caches).
    /// Test-only: production sources stamp through `read` or `from_metadata`.
    #[cfg(test)]
    pub fn synthetic(modified: Option<SystemTime>, len: u64) -> Self {
        Self {
            modified,
            len,
            exists: modified.is_some(),
            fingerprint: None,
        }
    }

    /// Read the stamp for `path`; a missing or unreadable file yields the
    /// not-existing stamp. A file whose content cannot be read (vanished
    /// after the stat, permissions) keeps its metadata but loses the
    /// fingerprint, degrading the comparison to (mtime, size).
    pub fn read(path: &Path) -> Self {
        match std::fs::metadata(path) {
            Ok(meta) => Self {
                modified: meta.modified().ok(),
                len: meta.len(),
                exists: true,
                fingerprint: content_fingerprint(path, meta.len()),
            },
            Err(_) => Self {
                modified: None,
                len: 0,
                exists: false,
                fingerprint: None,
            },
        }
    }

    /// Whether the stamp differs in any compared component. Fingerprints
    /// count only when both stamps carry one; a `None` on either side
    /// (unreadable content, metadata-only construction) leaves the
    /// decision to mtime, size and existence.
    pub fn changed_from(&self, other: &Stamp) -> bool {
        self.modified != other.modified
            || self.len != other.len
            || self.exists != other.exists
            || match (self.fingerprint, other.fingerprint) {
                (Some(a), Some(b)) => a != b,
                _ => false,
            }
    }
}

/// Hash the first and — for files larger than one window — last
/// [`FINGERPRINT_WINDOW`] bytes of `path`. Any read failure yields `None`
/// rather than an error: the stamp simply degrades to metadata only.
fn content_fingerprint(path: &Path, len: u64) -> Option<u64> {
    use std::hash::Hasher;
    use std::io::{Read, Seek, SeekFrom};

    fn window(file: &mut std::fs::File, offset: u64, take: u64) -> Option<Vec<u8>> {
        file.seek(SeekFrom::Start(offset)).ok()?;
        let mut buf = vec![0_u8; take as usize];
        file.read_exact(&mut buf).ok()?;
        Some(buf)
    }

    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let head = window(&mut file, 0, len.min(FINGERPRINT_WINDOW))?;
    hasher.write(&head);
    if len > FINGERPRINT_WINDOW {
        let tail_offset = len - FINGERPRINT_WINDOW;
        let tail = window(&mut file, tail_offset, FINGERPRINT_WINDOW)?;
        hasher.write(&tail);
    }
    Some(hasher.finish())
}

/// Verify `path`'s current disk stamp still matches `expected` before
/// overwriting it, returning a clear error message on conflict.
pub fn check_save_conflict(path: &Path, expected: Option<Stamp>) -> Result<(), String> {
    let Some(expected) = expected else {
        return Ok(());
    };
    let current = Stamp::read(path);
    if current.changed_from(&expected) {
        return Err(conflict_message(path));
    }
    Ok(())
}

/// The exact file revision a document was loaded from: the stamp plus a
/// digest of every byte. The stamp alone misses a same-size rewrite that
/// keeps the mtime and both fingerprinted ends, so package saves compare
/// this instead. It costs one sequential read per check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Revision {
    pub stamp: Stamp,
    /// `None` when the content could not be read, which never matches.
    digest: Option<u64>,
}

impl Revision {
    pub fn read(path: &Path) -> Self {
        Self {
            stamp: Stamp::read(path),
            digest: content_digest(path),
        }
    }

    /// Refuse when `path` no longer holds this revision.
    pub fn check(&self, path: &Path) -> Result<(), String> {
        check_save_conflict(path, Some(self.stamp))?;
        if self.digest.is_none() || content_digest(path) != self.digest {
            return Err(conflict_message(path));
        }
        Ok(())
    }
}

fn content_digest(path: &Path) -> Option<u64> {
    use std::hash::Hasher;
    use std::io::Read;

    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let mut buf = vec![0_u8; 64 * 1024];
    loop {
        match file.read(&mut buf).ok()? {
            0 => return Some(hasher.finish()),
            n => hasher.write(&buf[..n]),
        }
    }
}

fn conflict_message(path: &Path) -> String {
    format!(
        "Cannot save {}: the file changed on disk since it was opened.",
        path.display()
    )
}

/// The embedded watch state a viewer carries.
#[derive(Clone, Debug, Default)]
pub struct FileWatch {
    path: PathBuf,
    observed: Option<Stamp>,
    // Poll notifications must never advance the revision used for Save.
    loaded: Option<Stamp>,
    generation: u64,
    /// Moves only when the watch is pointed elsewhere, never on `bump`.
    target: u64,
}

impl FileWatch {
    /// Construct a watcher already armed for `path`, with no observed stamp yet.
    pub fn for_path(path: PathBuf) -> Self {
        Self {
            path,
            observed: None,
            loaded: None,
            generation: 0,
            target: 0,
        }
    }

    /// Arm the lifecycle for a new file: no residue from the previous file
    /// survives — the path replaces, the observed stamp clears and the
    /// generation bumps so any superseded completion is stale.
    pub fn set_path(&mut self, path: PathBuf) {
        if self.path != path {
            self.path = path;
            self.observed = None;
            self.loaded = None;
            self.generation += 1;
            self.target += 1;
        }
    }

    /// Invalidate in-flight work without clearing the observed stamp: a
    /// viewer-initiated reload supersedes its previous background work.
    pub fn bump(&mut self) {
        self.generation += 1;
    }

    /// Reset to an unarmed state. Part of the module's lifecycle surface
    /// (ticket #49); the viewer adapters currently re-arm via set_path.
    #[allow(dead_code)]
    pub fn reset(&mut self) {
        self.path.clear();
        self.observed = None;
        self.loaded = None;
        self.generation += 1;
        self.target += 1;
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn observed(&self) -> Option<Stamp> {
        self.observed
    }

    #[cfg(test)]
    pub fn loaded(&self) -> Option<Stamp> {
        self.loaded
    }

    /// Only a completed load or save may establish a new write baseline.
    pub fn observe(&mut self, stamp: Stamp) {
        self.observed = Some(stamp);
        self.loaded = Some(stamp);
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Identifies the file the watch points at. A save compares this rather
    /// than the generation: a same-file reload supersedes older reads, but
    /// not bytes already published to that file.
    pub fn target(&self) -> u64 {
        self.target
    }

    /// Whether work tagged with `tagged` is still current. A superseded
    /// generation (set-path or reset happened mid-flight) is stale.
    pub fn fresh(&self, tagged: u64) -> bool {
        tagged == self.generation
    }

    /// Whether a change completion for `path` with `previous` as the last
    /// seen stamp still applies: the path must be non-empty and unchanged, and
    /// the seen stamp must not have moved while the stat was in flight.
    pub fn applies(&self, path: &Path, previous: Stamp) -> bool {
        !self.path.as_os_str().is_empty() && self.path == path && self.observed == Some(previous)
    }
}

/// The roughly one-second background poll loop: stats the watched file,
/// compares stamps, and runs the viewer's change-detected step exactly when
/// the stamp changed and the completion is still current. `watch` /
/// `watch_mut` reach the viewer's embedded [`FileWatch`]; `changed_on_disk`
/// is the change-detected step (re-decode, re-render, re-read) — stamping,
/// staleness and reset are this module's job.
pub fn poll_loop<V: 'static>(
    window: &mut Window,
    cx: &mut Context<V>,
    watch: impl Fn(&V) -> &FileWatch + 'static,
    watch_mut: impl Fn(&mut V) -> &mut FileWatch + 'static,
    changed_on_disk: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
) {
    cx.spawn_in(window, async move |weak, cx| {
        loop {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let Ok((path, previous, generation)) = weak.update(cx, |this, _| {
                (
                    watch(this).path().to_path_buf(),
                    watch(this).observed(),
                    watch(this).generation(),
                )
            }) else {
                break;
            };
            let Some(previous) = previous else {
                continue;
            };
            if path.as_os_str().is_empty() {
                continue;
            }
            let watched_path = path.clone();
            let current = cx
                .background_executor()
                .spawn(async move { Stamp::read(&watched_path) })
                .await;
            if !current.changed_from(&previous) {
                continue;
            }
            if let Err(error) = weak.update_in(cx, |this, w, cx| {
                if watch(this).applies(&path, previous) && watch(this).fresh(generation) {
                    omni_core::observability::info(
                        "omni_pane::file_watch",
                        "file_changed",
                        "Watched file stamp changed; reloading viewer",
                        Some(serde_json::json!({
                            "path": path.display().to_string(),
                            "len": current.len,
                            "exists": current.exists,
                        })),
                    );
                    watch_mut(this).observed = Some(current);
                    changed_on_disk(this, w, cx);
                }
            }) {
                omni_core::observability::warn(
                    "omni_pane::file_watch",
                    "viewer_reload_failed",
                    format!("Watched file changed but the viewer could not reload: {error}"),
                    Some(serde_json::json!({
                        "path": path.display().to_string(),
                        "error": error.to_string(),
                    })),
                );
            }
        }
    })
    .detach();
}

/// The first line of a raw error with the common error prefixes stripped.
/// `fallback` covers empty or line-free input.
pub fn short_error(raw: &str, fallback: &str) -> String {
    let first = raw.lines().next().unwrap_or(fallback).trim();
    let stripped = first
        .strip_prefix("image error: ")
        .or_else(|| first.strip_prefix("svg error: "))
        .or_else(|| first.strip_prefix("IO error: "))
        .or_else(|| first.strip_prefix("error: "))
        .unwrap_or(first);
    if stripped.is_empty() {
        fallback.to_owned()
    } else {
        stripped.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use crate::file_watch::{FileWatch, Revision, Stamp, check_save_conflict, short_error};
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};

    #[test]
    fn poll_does_not_acknowledge_external_edits_for_save() {
        let mut watch = FileWatch::for_path("draft".into());
        watch.observe(stamp(1));
        watch.observed = Some(stamp(2));
        assert_eq!(watch.loaded(), Some(stamp(1)));
        watch.observe(stamp(2));
        assert_eq!(watch.loaded(), Some(stamp(2)));
        watch.set_path("other".into());
        assert_eq!(watch.loaded(), None);
    }

    fn stamp(len: u64) -> Stamp {
        Stamp {
            modified: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
            len,
            exists: true,
            fingerprint: None,
        }
    }

    fn stamped(len: u64, fingerprint: u64) -> Stamp {
        Stamp {
            fingerprint: Some(fingerprint),
            ..stamp(len)
        }
    }

    #[test]
    fn identical_stamps_compare_equal_and_either_component_changes() {
        let a = stamp(100);
        assert!(!a.changed_from(&stamp(100)));
        // Size change alone reports changed.
        assert!(stamp(101).changed_from(&a));
        // Mtime change alone reports changed.
        let later = Stamp {
            modified: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_001)),
            ..stamp(100)
        };
        assert!(later.changed_from(&a));
        // Existence is part of the stamp: deletion reports changed.
        assert!(Stamp::default().changed_from(&a));
    }

    #[test]
    fn same_size_same_mtime_different_content_counts_as_changed() {
        // Coarse-clock case: equal mtime and size, the fingerprint is the
        // only witness to the rewrite.
        let before = stamped(4096, 0xdead);
        let after = stamped(4096, 0xbeef);
        assert!(after.changed_from(&before));
        assert!(before.changed_from(&after));
    }

    #[test]
    fn identical_fingerprinted_stamps_compare_unchanged() {
        let a = stamped(4096, 0x1234);
        assert!(!a.changed_from(&stamped(4096, 0x1234)));
        // The fingerprint compares only against another fingerprint: a
        // stamp without one (metadata-only, unreadable content) falls back
        // to the (mtime, size, exists) comparison.
        assert!(!stamped(4096, 0x1234).changed_from(&stamp(4096)));
        assert!(!stamp(4096).changed_from(&stamped(4096, 0x1234)));
    }

    #[test]
    fn capture_fingerprints_content_and_detects_same_size_rewrites() {
        let dir =
            std::env::temp_dir().join(format!("omni-stamp-fingerprint-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join("sample.bin");

        std::fs::write(&file, b"head....tail").unwrap();
        let initial = Stamp::read(&file);
        assert!(initial.exists);
        assert!(
            initial.fingerprint.is_some(),
            "readable content fingerprints"
        );
        // A stable file re-reads unchanged.
        assert!(!Stamp::read(&file).changed_from(&initial));

        // Same length, different bytes: must be detected whether the
        // filesystem exposed the new mtime or its granularity swallowed it.
        let len = initial.len;
        std::fs::write(&file, b"head....f431").unwrap();
        let rewritten = Stamp::read(&file);
        assert_eq!(rewritten.len, len, "rewrite preserves the size");
        assert!(
            rewritten.changed_from(&initial),
            "same-size rewrite must be detected"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fingerprint_degrades_when_content_is_unreadable() {
        // A directory stats fine but its content cannot be read as bytes:
        // the stamp keeps its metadata and drops the fingerprint.
        let dir = std::env::temp_dir().join(format!("omni-stamp-degrade-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let stamp = Stamp::read(&dir);
        assert!(stamp.exists);
        assert_eq!(
            stamp.fingerprint, None,
            "unreadable content degrades to None"
        );

        // None fingerprints never disagree with each other: the comparison
        // falls back to (mtime, size, exists).
        let unlocked = Stamp { ..stamp };
        assert!(!stamp.changed_from(&unlocked));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // A permission-denied file also degrades: metadata stays, no
            // fingerprint. Skipped under a privileged runner, where the
            // mode bits do not deny anything.
            let file = dir.join("locked.txt");
            std::fs::write(&file, "secret").unwrap();
            let _ = std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000));
            let locked = Stamp::read(&file);
            if locked.exists && locked.fingerprint.is_some() {
                eprintln!("skipping permission-denied check: running privileged");
            } else {
                assert!(locked.exists);
                assert_eq!(locked.fingerprint, None);
            }
            let _ = std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644));
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn superseded_generations_are_stale() {
        let mut watch = FileWatch::default();
        let tagged = watch.generation();
        assert!(watch.fresh(tagged));
        watch.set_path(PathBuf::from("/tmp/other.txt"));
        assert!(!watch.fresh(tagged), "set-path supersedes in-flight work");
        let new_tagged = watch.generation();
        assert!(watch.fresh(new_tagged));
        watch.reset();
        assert!(!watch.fresh(new_tagged), "reset supersedes in-flight work");
    }

    #[test]
    fn switching_paths_leaves_no_residue() {
        let mut watch = FileWatch::default();
        watch.set_path(PathBuf::from("/tmp/a.txt"));
        watch.observe(stamp(10));
        assert_eq!(watch.observed(), Some(stamp(10)));
        watch.set_path(PathBuf::from("/tmp/b.txt"));
        assert_eq!(watch.observed(), None, "the old stamp must not survive");
        // A completion for the old path no longer applies, and the unarmed
        // new path accepts no completion at all (it never polled yet).
        assert!(!watch.applies(&PathBuf::from("/tmp/a.txt"), stamp(10)));
        assert!(!watch.applies(&PathBuf::from("/tmp/b.txt"), stamp(10)));
        // Setting the same path again is a no-op: nothing is disturbed.
        let generation = watch.generation();
        watch.set_path(PathBuf::from("/tmp/b.txt"));
        assert_eq!(watch.generation(), generation);
        assert_eq!(watch.observed(), None);
    }

    #[test]
    fn change_completions_apply_only_when_the_seen_stamp_holds() {
        let mut watch = FileWatch::default();
        watch.set_path(PathBuf::from("/tmp/a.txt"));
        let previous = stamp(10);
        watch.observe(previous);
        assert!(watch.applies(&PathBuf::from("/tmp/a.txt"), previous));
        // A concurrent observe moved the seen stamp: the completion is late.
        let mut moved = watch.clone();
        moved.observe(stamp(11));
        assert!(!moved.applies(&PathBuf::from("/tmp/a.txt"), previous));
    }

    #[test]
    fn check_save_conflict_detects_changed_disk_stamp() {
        let dir = std::env::temp_dir().join(format!("omni-save-conflict-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join("sample.txt");
        std::fs::write(&file, "v1").unwrap();
        let initial = Stamp::read(&file);

        assert!(check_save_conflict(&file, None).is_ok());
        assert!(check_save_conflict(&file, Some(initial)).is_ok());

        std::fs::write(&file, "v2-longer").unwrap();
        assert!(check_save_conflict(&file, Some(initial)).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Rewrites one byte in the middle of `path`, keeping its size, mtime
    /// and both fingerprinted ends.
    #[test]
    fn a_revision_catches_an_interior_edit_the_stamp_misses() {
        let dir = std::env::temp_dir().join(format!("omni-revision-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("package.bin");
        let mut bytes = vec![b'a'; 20_000];
        std::fs::write(&file, &bytes).unwrap();
        let loaded = Revision::read(&file);
        assert!(loaded.check(&file).is_ok());

        let modified = std::fs::metadata(&file).unwrap().modified().unwrap();
        bytes[10_000] = b'b';
        std::fs::write(&file, &bytes).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        assert!(check_save_conflict(&file, Some(loaded.stamp)).is_ok());
        assert!(loaded.check(&file).unwrap_err().contains("changed on disk"));
        std::fs::remove_file(&file).unwrap();
        assert!(loaded.check(&file).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn short_errors_take_the_first_line_and_strip_prefixes() {
        assert_eq!(
            short_error("error: bad thing\nsecond line", "fallback"),
            "bad thing"
        );
        assert_eq!(
            short_error("IO error: No such file", "fallback"),
            "No such file"
        );
        assert_eq!(
            short_error("\n  \n", "Unable to decode image"),
            "Unable to decode image"
        );
        assert_eq!(short_error("", "fallback"), "fallback");
        assert_eq!(short_error("plain failure", "fallback"), "plain failure");
    }

    #[test]
    fn for_path_arms_watcher_and_empty_path_never_applies() {
        let mut unarmed = FileWatch::default();
        let seen = stamp(42);
        unarmed.observe(seen);
        assert!(
            !unarmed.applies(&PathBuf::new(), seen),
            "empty path must never report an applicable change"
        );

        let path = PathBuf::from("/tmp/photo.jpg");
        let mut armed = FileWatch::for_path(path.clone());
        assert_eq!(armed.path(), path.as_path());
        assert_eq!(armed.observed(), None);
        assert_eq!(armed.generation(), 0);
        armed.observe(seen);
        assert!(armed.applies(&path, seen));
    }
}
