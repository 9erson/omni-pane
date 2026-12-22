//! Shared file-watch lifecycle for the media viewers: the file stamp
//! (modification time plus byte size) with its comparison, the roughly
//! one-second background poll loop scheduled through the GPUI background
//! executor, the generation counter that marks superseded background
//! completions stale, and the set-path entry point that re-arms the
//! lifecycle for a newly opened or newly targeted file, leaving no residue
//! from the previous file.
//!
//! Adapter shape: a viewer embeds [`FileWatch`] (through [`Watched`]) and
//! supplies only its change-detected step to [`poll_loop`]; stamping,
//! polling, staleness handling and reset are this module's job. The stamp
//! state machine and the formatters carry no GPUI types.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use gpui::{Context, Timer, Window};

/// The file stamp: modification time plus byte size. `None` time means the
/// file's metadata has no readable modification time; a missing file reads
/// as a stamp with no metadata at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Stamp {
    pub modified: Option<SystemTime>,
    pub len: u64,
    /// `false` when the file does not exist or metadata is unreadable.
    pub exists: bool,
}

impl Stamp {
    /// The viewers' legacy tuple stamp, converted at the migration seam.
    pub fn from_tuple(stamp: Option<(SystemTime, u64)>) -> Self {
        match stamp {
            Some((modified, len)) => Self {
                modified: Some(modified),
                len,
                exists: true,
            },
            None => Self::default(),
        }
    }

    /// Read the stamp for `path`; a missing or unreadable file yields the
    /// not-existing stamp.
    pub fn read(path: &Path) -> Self {
        match std::fs::metadata(path) {
            Ok(meta) => Self {
                modified: meta.modified().ok(),
                len: meta.len(),
                exists: true,
            },
            Err(_) => Self {
                modified: None,
                len: 0,
                exists: false,
            },
        }
    }

    /// Whether the stamp differs from `other` in either component.
    pub fn changed_from(&self, other: &Stamp) -> bool {
        self != other
    }
}

/// Verify `path`'s current disk stamp still matches `expected` before
/// overwriting it, returning a clear error message on conflict.
pub fn check_save_conflict(path: &Path, expected: Option<Stamp>) -> Result<(), String> {
    let Some(expected) = expected else {
        return Ok(());
    };
    let current = Stamp::read(path);
    if current.changed_from(&expected) {
        return Err(format!(
            "Cannot save {}: the file changed on disk since it was opened.",
            path.display()
        ));
    }
    Ok(())
}

/// The embedded watch state a viewer carries.
#[derive(Clone, Debug, Default)]
pub struct FileWatch {
    path: PathBuf,
    observed: Option<Stamp>,
    generation: u64,
}

impl FileWatch {
    /// Construct a watcher already armed for `path`, with no observed stamp yet.
    pub fn for_path(path: PathBuf) -> Self {
        Self {
            path,
            observed: None,
            generation: 0,
        }
    }

    /// Arm the lifecycle for a new file: no residue from the previous file
    /// survives — the path replaces, the observed stamp clears and the
    /// generation bumps so any superseded completion is stale.
    pub fn set_path(&mut self, path: PathBuf) {
        if self.path != path {
            self.path = path;
            self.observed = None;
            self.generation += 1;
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
        self.generation += 1;
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn observed(&self) -> Option<Stamp> {
        self.observed
    }

    /// Record the stamp as seen after applying this watcher's change step.
    pub fn observe(&mut self, stamp: Stamp) {
        self.observed = Some(stamp);
    }

    pub fn generation(&self) -> u64 {
        self.generation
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

/// The viewer side of the adapter: embed a [`FileWatch`] and expose it.
pub trait Watched {
    fn watch(&self) -> &FileWatch;
    fn watch_mut(&mut self) -> &mut FileWatch;
    /// The change-detected step: re-decode, re-render, re-read. Stamping,
    /// staleness and reset are the module's job.
    fn changed_on_disk(&mut self, w: &mut Window, cx: &mut Context<Self>)
    where
        Self: Sized;
}

/// The roughly one-second background poll loop: stats the watched file,
/// compares stamps, and runs the viewer's change-detected step exactly when
/// the stamp changed and the completion is still current.
pub fn poll_loop<V: Watched + 'static>(window: &mut Window, cx: &mut Context<V>) {
    cx.spawn_in(window, async move |weak, cx| {
        loop {
            Timer::after(Duration::from_secs(1)).await;
            let Ok((path, previous, generation)) = weak.update(cx, |this, _| {
                (
                    this.watch().path().to_path_buf(),
                    this.watch().observed(),
                    this.watch().generation(),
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
                if this.watch().applies(&path, previous) && this.watch().fresh(generation) {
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
                    this.watch_mut().observe(current);
                    this.changed_on_disk(w, cx);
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
    use crate::file_watch::{FileWatch, Stamp, check_save_conflict, short_error};
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};

    fn stamp(len: u64) -> Stamp {
        Stamp {
            modified: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
            len,
            exists: true,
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
            len: 100,
            exists: true,
        };
        assert!(later.changed_from(&a));
        // Existence is part of the stamp: deletion reports changed.
        assert!(
            Stamp {
                modified: None,
                len: 0,
                exists: false
            }
            .changed_from(&a)
        );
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
