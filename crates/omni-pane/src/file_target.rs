//! GPUI-free external-handoff target resolution (#321).
//!
//! One deterministic helper decides the ordered targets the unified
//! `Show in Finder` / `Open With…` commands act on, and applicability
//! predicates evaluate the new `FileOrFolderTarget` / `FileTarget`
//! registry scopes from the resolved result. Resolution and scope checks
//! are shared verbatim by shortcut dispatch, the `⌘K` palette and the
//! Explorer context-menu capability flags. The actual Finder reveal and
//! Open With picker land in #322; this slice is resolution, registration
//! and applicability.

use std::path::{Path, PathBuf};

/// Everything target resolution may consider, already gathered from the
/// live workspace by the GPUI layer. Fields mirror the documented priority
/// order; resolution never looks anywhere else.
pub(crate) struct FileTargetInput<'a> {
    /// Selection of the focused Explorer surface (sidebar tree or focused
    /// directory tab), including the state captured when the palette opened.
    pub(crate) focused_selection: Option<&'a Path>,
    /// Selected rows of the active directory tab, in row order. A slice so
    /// multi-select plugs in unchanged.
    pub(crate) directory_selection: &'a [PathBuf],
    /// The active directory tab's current folder, used when that tab has no
    /// selected row.
    pub(crate) directory_folder: Option<&'a Path>,
    /// Filesystem path of the active tab, when it has one (terminal tabs
    /// are pathless even though their shell has a working directory).
    pub(crate) active_path: Option<&'a Path>,
    /// Selection of a visible Explorer, used only when nothing above
    /// resolved.
    pub(crate) explorer_selection: Option<&'a Path>,
}

/// One resolved handoff target with the filesystem metadata the commands
/// and their applicability scopes need. Probed once, with plain std, so
/// the resolver stays GPUI-free and trivially testable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileTarget {
    pub(crate) path: PathBuf,
    /// The target is a directory (or, when missing, no metadata said so).
    pub(crate) folder: bool,
    /// The target still exists on disk.
    pub(crate) exists: bool,
}

#[cfg(test)]
thread_local! {
    /// Selection paths statted for gating, so tests can see the cost.
    pub(crate) static STATTED: std::cell::Cell<usize> = Default::default();
}

impl FileTarget {
    fn probe(path: &Path) -> FileTarget {
        #[cfg(test)]
        STATTED.set(STATTED.get() + 1);
        let meta = path.metadata().ok();
        FileTarget {
            path: path.to_owned(),
            folder: meta.as_ref().is_some_and(|m| m.is_dir()),
            exists: meta.is_some(),
        }
    }
}

/// Resolve the ordered targets the external-handoff commands act on, in
/// fixed priority order: focused Explorer selection, active directory-tab
/// selection, active file-backed tab's path (or the directory tab's
/// current folder when no row is selected), visible-Explorer fallback.
/// Empty means the commands do not apply — a quiet no-op on dispatch.
pub(crate) fn resolve_file_targets(input: FileTargetInput<'_>) -> Vec<FileTarget> {
    let mut chosen: Vec<PathBuf> = Vec::new();
    if let Some(target) = input.focused_selection {
        chosen.push(target.to_owned());
    } else if !input.directory_selection.is_empty() {
        chosen = input.directory_selection.to_vec();
    } else if let Some(target) = input.active_path {
        chosen.push(target.to_owned());
    } else if let Some(target) = input.directory_folder {
        chosen.push(target.to_owned());
    } else if let Some(target) = input.explorer_selection {
        chosen.push(target.to_owned());
    }
    chosen.iter().map(|p| FileTarget::probe(p)).collect()
}

/// Probe explicit menu-target paths once: a context-menu dispatch hands its
/// own resolution to the unified `Show in Finder` arm, probed exactly like
/// resolver output (#321).
pub(crate) fn probe_paths(paths: &[PathBuf]) -> Vec<FileTarget> {
    paths.iter().map(|p| FileTarget::probe(p)).collect()
}

/// `Show in Finder` scope (`FileOrFolderTarget`): at least one resolved
/// target exists on disk — file or folder.
pub(crate) fn file_or_folder_target_applies(targets: &[FileTarget]) -> bool {
    targets.iter().any(|t| t.exists)
}

/// `Open With…` scope (`FileTarget`, #336): at least one target resolves
/// and every one of them is an existing regular file — a selection that
/// mixes files and folders or includes missing items keeps the command
/// disabled so no partial launch can happen.
pub(crate) fn file_target_applies(targets: &[FileTarget]) -> bool {
    !targets.is_empty() && targets.iter().all(|t| t.exists && !t.folder)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input<'a>(
        focused: Option<&'a Path>,
        directory: &'a [PathBuf],
        directory_folder: Option<&'a Path>,
        active: Option<&'a Path>,
        explorer: Option<&'a Path>,
    ) -> FileTargetInput<'a> {
        FileTargetInput {
            focused_selection: focused,
            directory_selection: directory,
            directory_folder,
            active_path: active,
            explorer_selection: explorer,
        }
    }

    fn paths(paths: &[&str]) -> Vec<PathBuf> {
        paths.iter().map(PathBuf::from).collect()
    }

    fn file(name: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("omni-file-target-{}-{name}", std::process::id()));
        std::fs::write(&path, b"x").unwrap();
        path
    }

    fn dir(name: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("omni-file-target-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn empty_resolution_is_a_quiet_no_op() {
        let dir = paths(&[]);
        let resolved = resolve_file_targets(input(None, &dir, None, None, None));
        assert!(resolved.is_empty());
        assert!(!file_or_folder_target_applies(&resolved));
        assert!(!file_target_applies(&resolved));
    }

    #[test]
    fn focused_selection_beats_directory_rows_and_tab_paths() {
        let dir = paths(&["/dir/row"]);
        let resolved = resolve_file_targets(input(
            Some(Path::new("/focused/explorer.txt")),
            &dir,
            Some(Path::new("/dir/folder")),
            Some(Path::new("/active/notes.md")),
            Some(Path::new("/explorer/other.txt")),
        ));
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].path, PathBuf::from("/focused/explorer.txt"));
    }

    #[test]
    fn active_directory_selection_beats_tab_path_and_explorer() {
        let dir = paths(&["/dir/row-a", "/dir/row-b"]);
        let resolved = resolve_file_targets(input(
            None,
            &dir,
            Some(Path::new("/dir/folder")),
            Some(Path::new("/active/dir")),
            Some(Path::new("/explorer")),
        ));
        let path: Vec<_> = resolved.iter().map(|t| t.path.clone()).collect();
        assert_eq!(path, dir);
    }

    #[test]
    fn active_tab_path_beats_directory_folder_and_explorer() {
        let dir = paths(&[]);
        let resolved = resolve_file_targets(input(
            None,
            &dir,
            Some(Path::new("/dir/folder")),
            Some(Path::new("/active/notes.md")),
            Some(Path::new("/explorer/other.txt")),
        ));
        assert_eq!(resolved[0].path, PathBuf::from("/active/notes.md"));
    }

    #[test]
    fn directory_folder_applies_when_no_row_is_selected() {
        let dir = paths(&[]);
        let resolved = resolve_file_targets(input(
            None,
            &dir,
            Some(Path::new("/dir/folder")),
            None,
            Some(Path::new("/explorer/other.txt")),
        ));
        assert_eq!(resolved[0].path, PathBuf::from("/dir/folder"));
    }

    #[test]
    fn visible_explorer_selection_is_the_last_fallback() {
        let dir = paths(&[]);
        let resolved = resolve_file_targets(input(
            None,
            &dir,
            None,
            None,
            Some(Path::new("/explorer/picked.txt")),
        ));
        assert_eq!(resolved[0].path, PathBuf::from("/explorer/picked.txt"));
    }

    #[test]
    fn missing_paths_resolve_with_exists_false() {
        let dir = paths(&[]);
        let resolved = resolve_file_targets(input(
            None,
            &dir,
            None,
            Some(Path::new("/definitely/missing")),
            None,
        ));
        assert!(!resolved[0].exists);
    }

    #[test]
    fn scope_predicates_classify_files_folders_and_multiplicity() {
        let f = file("probe.txt");
        let d = dir("probe.d");
        let targets = |ps: Vec<FileTarget>| ps;
        let single_file = resolve_file_targets(input(None, &[], None, Some(f.as_path()), None));
        assert!(file_or_folder_target_applies(&single_file));
        assert!(file_target_applies(&single_file));

        let single_folder = targets(vec![FileTarget::probe(d.as_path())]);
        assert!(file_or_folder_target_applies(&single_folder));
        assert!(!file_target_applies(&single_folder));

        let multi = targets(vec![
            FileTarget::probe(f.as_path()),
            FileTarget::probe(d.as_path()),
        ]);
        assert!(file_or_folder_target_applies(&multi));
        assert!(!file_target_applies(&multi));

        // #336: an all-existing-regular-file multi-selection enables
        // Open With; mixing in a missing item disables it end to end.
        let f2 = file("probe2.txt");
        let files_only = targets(vec![
            FileTarget::probe(f.as_path()),
            FileTarget::probe(f2.as_path()),
        ]);
        assert!(file_target_applies(&files_only));
        let with_missing = targets(vec![
            FileTarget::probe(f.as_path()),
            FileTarget {
                path: PathBuf::from("/gone"),
                folder: false,
                exists: false,
            },
        ]);
        assert!(!file_target_applies(&with_missing));

        let missing = targets(vec![FileTarget {
            path: PathBuf::from("/gone"),
            folder: false,
            exists: false,
        }]);
        assert!(!file_or_folder_target_applies(&missing));
        assert!(!file_target_applies(&missing));

        std::fs::remove_file(&f).unwrap();
        std::fs::remove_file(&f2).unwrap();
        std::fs::remove_dir(&d).unwrap();
    }
}
