//! GPUI-free explorer startup state (#312): persistence of the last visited
//! folder and Favorites expansion flag, plus the pure startup resolver.
//!
//! State lives in a dedicated JSON file beside the favorites store
//! (`Library/Application Support/Omni Pane/explorer-state.json`). Loading
//! degrades backward-compatibly to defaults; saves are atomic
//! (temp file + rename in the same directory). All data stays local.

use std::path::{Path, PathBuf};

/// Lightweight persisted explorer state. Missing fields in the JSON file
/// deserialize to these defaults via `#[serde(default)]`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ExplorerState {
    /// Last folder the explorer visited, if any.
    pub last_folder: Option<PathBuf>,
    /// Whether the Favorites group is expanded. Defaults to expanded.
    pub favorites_expanded: bool,
}

impl Default for ExplorerState {
    fn default() -> Self {
        Self {
            last_folder: None,
            favorites_expanded: true,
        }
    }
}

/// Production accessibility predicate: a path exists, canonicalizes to a
/// directory (following symlinks), and its directory stream can be read.
/// Missing folders, regular files, broken symlinks and permission/TCC
/// denials are uniformly inaccessible.
pub fn is_accessible_dir(path: &Path) -> bool {
    std::fs::read_dir(path).is_ok()
}

/// Load persisted explorer state from `path`. Any failure — absent file,
/// malformed or truncated JSON, unreadable file — yields the default state
/// without panicking. Failures other than an absent file emit a
/// `explorer_state_load_error` warn so silent resets stay observable.
pub fn load_explorer_state(path: &Path) -> ExplorerState {
    match std::fs::read(path) {
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(state) => state,
            Err(error) => {
                crate::observability::warn(
                    "omni_core::explorer_state",
                    "explorer_state_load_error",
                    format!("Cannot parse explorer state; using defaults: {error}"),
                    Some(serde_json::json!({
                        "path": path.display().to_string(),
                        "error": error.to_string(),
                    })),
                );
                ExplorerState::default()
            }
        },
        // A missing file is the normal first-run shape; anything else that
        // blocks reading an existing file is worth surfacing.
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            crate::observability::warn(
                "omni_core::explorer_state",
                "explorer_state_load_error",
                format!("Cannot read explorer state; using defaults: {error}"),
                Some(serde_json::json!({
                    "path": path.display().to_string(),
                    "error": error.to_string(),
                })),
            );
            ExplorerState::default()
        }
        Err(_) => ExplorerState::default(),
    }
}

/// Atomically save explorer state to `path`: write a temp file in the same
/// directory, then rename over the destination. A failed save never leaves a
/// partial state file.
pub fn save_explorer_state(path: &Path, state: &ExplorerState) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir)?;
    let mut temp = dir.join(
        path.file_name()
            .unwrap_or_else(|| std::ffi::OsStr::new("state")),
    );
    temp.set_extension("tmp");
    std::fs::write(&temp, serde_json::to_vec(state)?)?;
    std::fs::rename(&temp, path)?;
    Ok(())
}

/// The shared last-folder → Downloads → Home fallback chain. Returns the
/// first accessible candidate, or `None` when all are inaccessible.
pub fn resolve_fallback_folder(
    last_folder: Option<&Path>,
    home_dir: &Path,
    is_accessible: &dyn Fn(&Path) -> bool,
) -> Option<PathBuf> {
    [
        last_folder.map(Path::to_owned),
        Some(home_dir.join("Downloads")),
        Some(home_dir.to_owned()),
    ]
    .into_iter()
    .flatten()
    .find(|p| is_accessible(p))
}

/// Record `path` as the last visited folder (#314). Only directories enter
/// the store: the path is canonicalized first (so macOS /tmp-style symlinks
/// persist as their real location), non-directories and missing paths are
/// ignored, and an unchanged visit is a no-op. Returns whether the state
/// changed and needs saving.
pub fn record_visit(state: &mut ExplorerState, path: &Path) -> bool {
    let canonical = path.canonicalize().unwrap_or_else(|_| path.to_owned());
    if !canonical.is_dir() {
        return false;
    }
    if state.last_folder.as_deref() == Some(canonical.as_path()) {
        return false;
    }
    state.last_folder = Some(canonical);
    true
}

/// Rewrite the remembered folder across an internal explorer move or rename
/// (#314): an exact match moves to `to`, and a remembered folder under a
/// moved ancestor is re-anchored under `to`. Returns whether the state
/// changed and needs saving.
pub fn rewrite_moved_folder(state: &mut ExplorerState, from: &Path, to: &Path) -> bool {
    let Some(last) = state.last_folder.as_ref() else {
        return false;
    };
    let rewritten = if last == from {
        Some(to.to_owned())
    } else {
        last.strip_prefix(from).ok().map(|suffix| to.join(suffix))
    };
    match rewritten {
        Some(next) if next != *last => {
            state.last_folder = Some(next);
            true
        }
        _ => false,
    }
}

/// Outcome of the pure startup resolver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitialExplorerState {
    pub roots: Vec<PathBuf>,
    /// Always empty: no root is auto-expanded at startup.
    pub expanded: std::collections::HashSet<PathBuf>,
    pub favorites_expanded: bool,
}

/// Pure startup resolver: pick the initial explorer roots from session roots
/// and persisted state, all subject to the injectable accessibility
/// predicate. Returns the initial roots, an always-empty expansion set, and
/// the persisted Favorites expansion flag.
pub fn resolve_initial_explorer_state(
    session_roots: &[PathBuf],
    persisted: &ExplorerState,
    home_dir: &Path,
    is_accessible: &dyn Fn(&Path) -> bool,
) -> InitialExplorerState {
    let roots = if session_roots.is_empty() {
        resolve_fallback_folder(persisted.last_folder.as_deref(), home_dir, is_accessible)
            .into_iter()
            .collect()
    } else {
        let accessible: Vec<PathBuf> = session_roots
            .iter()
            .filter(|r| is_accessible(r))
            .cloned()
            .collect();
        if accessible.is_empty() {
            resolve_fallback_folder(persisted.last_folder.as_deref(), home_dir, is_accessible)
                .into_iter()
                .collect()
        } else {
            accessible
        }
    };
    InitialExplorerState {
        roots,
        expanded: Default::default(),
        favorites_expanded: persisted.favorites_expanded,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            // A process-wide counter in addition to the timestamp: two
            // parallel tests can observe the same clock tick, which once
            // made them share a directory and flake the residue assert.
            static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "omni-explorer-state-{}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos(),
                SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn path(&self) -> PathBuf {
            self.0.join("explorer-state.json")
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// A unique throwaway "home" directory (never deleted by this helper).
    fn home() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "omni-explorer-home-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn mkdirs(root: &Path, names: &[&str]) -> Vec<PathBuf> {
        names
            .iter()
            .map(|n| {
                let p = root.join(n);
                fs::create_dir_all(&p).unwrap();
                p
            })
            .collect()
    }

    fn ok_accessible(p: &Path) -> bool {
        fs::read_dir(p).is_ok()
    }

    fn roots(v: &[PathBuf]) -> Vec<PathBuf> {
        v.to_vec()
    }

    #[test]
    fn defaults_when_file_absent() {
        let tmp = TempDir::new();
        let state = load_explorer_state(&tmp.path());
        assert_eq!(state, ExplorerState::default());
        assert_eq!(state.last_folder, None);
        assert!(state.favorites_expanded);
    }

    #[test]
    fn corrupt_json_degrades_to_defaults() {
        let tmp = TempDir::new();
        fs::write(tmp.path(), "{\"last_folder\": \"~/Doc").unwrap();
        assert_eq!(load_explorer_state(&tmp.path()), ExplorerState::default());
        fs::write(tmp.path(), "not json at all").unwrap();
        assert_eq!(load_explorer_state(&tmp.path()), ExplorerState::default());
    }

    #[test]
    fn missing_fields_take_defaults() {
        let tmp = TempDir::new();
        fs::write(tmp.path(), "{\"favorites_expanded\": false}").unwrap();
        let state = load_explorer_state(&tmp.path());
        assert_eq!(state.last_folder, None);
        assert!(!state.favorites_expanded);
    }

    #[test]
    fn persistence_round_trips_in_temp_dir() {
        let tmp = TempDir::new();
        let state = ExplorerState {
            last_folder: Some(tmp.0.join("somewhere")),
            favorites_expanded: false,
        };
        save_explorer_state(&tmp.path(), &state).unwrap();
        assert_eq!(load_explorer_state(&tmp.path()), state);
    }

    #[test]
    fn atomic_save_never_leaves_partial_file() {
        let tmp = TempDir::new();
        let state = ExplorerState {
            last_folder: None,
            favorites_expanded: true,
        };
        save_explorer_state(&tmp.path(), &state).unwrap();
        // No temp residue beside the state file.
        let entries: Vec<_> = fs::read_dir(&tmp.0).unwrap().collect();
        assert_eq!(entries.len(), 1);
        // Overwriting keeps the file valid JSON.
        save_explorer_state(&tmp.path(), &ExplorerState::default()).unwrap();
        assert_eq!(load_explorer_state(&tmp.path()), ExplorerState::default());
    }

    #[test]
    fn fallback_chain_prefers_last_then_downloads_then_home() {
        let h = home();
        let last = mkdirs(&h, &["last"]).remove(0);
        let downloads = h.join("Downloads");
        fs::create_dir_all(&downloads).unwrap();
        assert_eq!(
            resolve_fallback_folder(Some(&last), &h, &ok_accessible),
            Some(last)
        );
        // No remembered folder: Downloads first.
        assert_eq!(
            resolve_fallback_folder(None, &h, &ok_accessible),
            Some(downloads.clone())
        );
        // Deleted last folder: Downloads.
        assert_eq!(
            resolve_fallback_folder(Some(&h.join("gone")), &h, &ok_accessible),
            Some(downloads)
        );
    }

    #[test]
    fn fallback_chain_falls_to_home_when_downloads_missing() {
        let h = home();
        // No Downloads created under this throwaway home.
        assert_eq!(
            resolve_fallback_folder(Some(&h.join("gone")), &h, &ok_accessible),
            Some(h.clone())
        );
        assert_eq!(resolve_fallback_folder(None, &h, &ok_accessible), Some(h));
    }

    #[test]
    fn fallback_chain_none_when_all_inaccessible() {
        let h = home();
        assert_eq!(resolve_fallback_folder(None, &h, &|_| false), None);
        assert_eq!(
            resolve_fallback_folder(Some(&h.join("x")), &h, &|_| false),
            None
        );
    }

    #[test]
    fn resolver_downloads_first_when_no_roots_no_last_folder() {
        let h = home();
        let downloads = h.join("Downloads");
        fs::create_dir_all(&downloads).unwrap();
        let r = resolve_initial_explorer_state(&[], &ExplorerState::default(), &h, &ok_accessible);
        assert_eq!(r.roots, roots(&[downloads]));
        assert!(r.expanded.is_empty());
        assert!(r.favorites_expanded);
    }

    #[test]
    fn resolver_falls_to_home_when_downloads_missing() {
        let h = home();
        let r = resolve_initial_explorer_state(&[], &ExplorerState::default(), &h, &ok_accessible);
        assert_eq!(r.roots, roots(&[h.clone()]));
        assert_eq!(r.roots, roots(&[h]));
    }

    #[test]
    fn accessible_last_folder_wins() {
        let h = home();
        let last = h.join("last");
        fs::create_dir_all(&last).unwrap();
        fs::create_dir_all(h.join("Downloads")).unwrap();
        let persisted = ExplorerState {
            last_folder: Some(last.clone()),
            favorites_expanded: true,
        };
        let r = resolve_initial_explorer_state(&[], &persisted, &h, &ok_accessible);
        assert_eq!(r.roots, roots(&[last]));
    }

    #[test]
    fn deleted_last_folder_falls_back_downloads_then_home() {
        let h = home();
        fs::create_dir_all(h.join("Downloads")).unwrap();
        let persisted = ExplorerState {
            last_folder: Some(h.join("deleted-folder")),
            favorites_expanded: true,
        };
        let r = resolve_initial_explorer_state(&[], &persisted, &h, &ok_accessible);
        assert_eq!(r.roots, roots(&[h.join("Downloads")]));

        let h2 = home();
        let persisted2 = ExplorerState {
            last_folder: Some(h2.join("deleted-folder")),
            favorites_expanded: true,
        };
        let r2 = resolve_initial_explorer_state(&[], &persisted2, &h2, &ok_accessible);
        assert_eq!(r2.roots, roots(&[h2]));
    }

    #[test]
    fn inaccessible_kinds_of_last_folder_fall_back() {
        let h = home();
        fs::create_dir_all(h.join("Downloads")).unwrap();
        // Regular file.
        fs::write(h.join("afile"), "x").unwrap();
        // Broken symlink.
        #[cfg(unix)]
        std::os::unix::fs::symlink(h.join("nowhere"), h.join("alink")).unwrap();
        for name in ["afile", "alink"] {
            let persisted = ExplorerState {
                last_folder: Some(h.join(name)),
                favorites_expanded: true,
            };
            let r = resolve_initial_explorer_state(&[], &persisted, &h, &ok_accessible);
            assert_eq!(r.roots, roots(&[h.join("Downloads")]), "for {name}");
        }
    }

    #[test]
    fn session_roots_kept_in_order_inaccessible_filtered() {
        let h = home();
        let [a, b, c] = mkdirs(&h, &["a", "b", "c"]).try_into().unwrap();
        let session = vec![a.clone(), h.join("gone"), b.clone(), c.clone()];
        let r =
            resolve_initial_explorer_state(&session, &ExplorerState::default(), &h, &ok_accessible);
        assert_eq!(r.roots, roots(&[a, b, c]));
        assert!(r.expanded.is_empty());
    }

    #[test]
    fn all_inaccessible_roots_yield_empty_roots() {
        // A "home" that was never created, so the whole fallback chain misses.
        let missing_home = std::env::temp_dir().join(format!(
            "omni-explorer-missing-home-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let session = vec![missing_home.join("gone1"), missing_home.join("gone2")];
        let r = resolve_initial_explorer_state(
            &session,
            &ExplorerState::default(),
            &missing_home,
            &ok_accessible,
        );
        assert!(r.roots.is_empty());
        assert!(r.expanded.is_empty());
    }

    #[test]
    fn record_visit_persists_a_directory_and_round_trips() {
        let h = home();
        // record_visit canonicalizes, so compare against the canonical home
        // (macOS /var → /private/var symlink resolution).
        let h = fs::canonicalize(&h).unwrap();
        fs::create_dir_all(h.join("visited")).unwrap();
        let mut state = ExplorerState::default();
        assert!(record_visit(&mut state, &h.join("visited")));
        assert_eq!(state.last_folder, Some(h.join("visited")));
        let tmp = TempDir::new();
        save_explorer_state(&tmp.path(), &state).unwrap();
        assert_eq!(load_explorer_state(&tmp.path()), state);
    }

    #[test]
    fn record_visit_canonicalizes_symlinked_directories() {
        let h = home();
        let h = fs::canonicalize(&h).unwrap();
        let real = h.join("real-dir");
        fs::create_dir_all(&real).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real, h.join("link-dir")).unwrap();
        let mut state = ExplorerState::default();
        let entry = if cfg!(unix) {
            h.join("link-dir")
        } else {
            real.clone()
        };
        assert!(record_visit(&mut state, &entry));
        assert_eq!(state.last_folder, Some(real));
    }

    #[test]
    fn record_visit_ignores_files_missing_and_unchanged() {
        let h = home();
        let h = fs::canonicalize(&h).unwrap();
        fs::write(h.join("afile"), "x").unwrap();
        let mut state = ExplorerState::default();
        // Regular file and missing path never enter the store.
        assert!(!record_visit(&mut state, &h.join("afile")));
        assert!(!record_visit(&mut state, &h.join("gone")));
        assert_eq!(state.last_folder, None);
        // An unchanged visit saves nothing.
        fs::create_dir_all(h.join("dir")).unwrap();
        assert!(record_visit(&mut state, &h.join("dir")));
        assert!(!record_visit(&mut state, &h.join("dir")));
        assert_eq!(state.last_folder, Some(h.join("dir")));
    }

    #[test]
    fn moved_folder_rewrites_exact_and_descendant_matches() {
        // Exact match moves wholesale.
        let mut state = ExplorerState {
            last_folder: Some(PathBuf::from("/a/b")),
            favorites_expanded: true,
        };
        assert!(rewrite_moved_folder(
            &mut state,
            Path::new("/a/b"),
            Path::new("/c/d")
        ));
        assert_eq!(state.last_folder, Some(PathBuf::from("/c/d")));

        // A descendant under a moved ancestor is re-anchored.
        let mut state = ExplorerState {
            last_folder: Some(PathBuf::from("/a/b/sub/leaf")),
            favorites_expanded: true,
        };
        assert!(rewrite_moved_folder(
            &mut state,
            Path::new("/a/b"),
            Path::new("/c/d")
        ));
        assert_eq!(state.last_folder, Some(PathBuf::from("/c/d/sub/leaf")));

        // Unrelated remembered folder is untouched.
        let mut state = ExplorerState {
            last_folder: Some(PathBuf::from("/elsewhere")),
            favorites_expanded: true,
        };
        assert!(!rewrite_moved_folder(
            &mut state,
            Path::new("/a/b"),
            Path::new("/c/d")
        ));
        assert_eq!(state.last_folder, Some(PathBuf::from("/elsewhere")));

        // Nothing remembered is a no-op.
        let mut state = ExplorerState::default();
        assert!(!rewrite_moved_folder(
            &mut state,
            Path::new("/a/b"),
            Path::new("/c/d")
        ));
        assert_eq!(state.last_folder, None);
    }

    #[test]
    fn production_accessibility_check() {
        let h = home();
        let dir = h.join("real");
        fs::create_dir_all(&dir).unwrap();
        fs::write(h.join("file.txt"), "x").unwrap();
        assert!(is_accessible_dir(&dir));
        assert!(!is_accessible_dir(&h.join("missing")));
        assert!(!is_accessible_dir(&h.join("file.txt")));
        assert!(!is_accessible_dir(&h.join("broken-link")));
    }
}
