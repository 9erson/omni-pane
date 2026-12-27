//! Native File menu refresh for the `Open With` section (#325).
//!
//! The submenu's discovered applications depend on the resolved target
//! files (one or several, #336), so the bar is re-installed only when
//! that resolution changes. The
//! dedup key, the pure update planner and the row cache are GPUI-free and
//! unit-tested; the GPUI layer ([`crate::commands::build_menus`]) expands
//! the cached rows, and the render loop calls [`refresh`] each frame with
//! the live resolution — typing or unrelated updates leave the cached key
//! untouched and never rebuild the bar. Empty cached rows render an empty
//! submenu, which AppKit grays out: a clean disabled state when no
//! applicable target resolves.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::file_target::{FileTarget, file_target_applies};
use crate::open_with::{self, SubmenuItem};

/// The resolved-file key the submenu dedupes on: `Some` when every
/// resolved target is an existing regular file (the `Open With` scope
/// applies, #332/#336), `None` otherwise. Purely path-identity based —
/// typing, buffer edits and unrelated selection changes never alter it.
pub(crate) fn resolved_target_key(targets: &[FileTarget]) -> Option<String> {
    if !file_target_applies(targets) {
        return None;
    }
    let joined = targets
        .iter()
        .map(|t| t.path.display().to_string())
        .collect::<Vec<_>>()
        .join("\n");
    Some(joined)
}

/// The cached submenu state: the key it was built for and the discovered
/// rows (empty when no applicable target).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MenuState {
    key: Option<String>,
    rows: Vec<SubmenuItem>,
}

/// Pure update planner: `None` when the bar must stay as-is (the key is
/// unchanged), or the next state — discovery runs only for an applicable
/// target, and an inapplicable target clears the rows so the submenu
/// renders disabled.
pub(crate) fn plan_update(prev: &Option<MenuState>, targets: &[FileTarget]) -> Option<MenuState> {
    let key = resolved_target_key(targets);
    if let Some(state) = prev
        && state.key == key
    {
        return None;
    }
    let rows = match &key {
        Some(_) => {
            // #336: discover across every selected file so the submenu
            // lists only handlers that can open all of them.
            let files: Vec<_> = targets.iter().map(|t| t.path.clone()).collect();
            open_with::discover_apps(&files)
        }
        None => Vec::new(),
    };
    Some(MenuState { key, rows })
}

static MENU_STATE: Mutex<Option<MenuState>> = Mutex::new(None);

/// Refresh the cached submenu state from the live target resolution.
/// Returns `true` only when the resolved target changed and the native
/// menu bar must be re-installed.
pub(crate) fn refresh(targets: &[FileTarget]) -> bool {
    let mut guard = MENU_STATE.lock().expect("menu state mutex");
    if let Some(next) = plan_update(&guard, targets) {
        *guard = Some(next);
        true
    } else {
        false
    }
}

/// A snapshot of the cached `Open With` rows for menu rendering. Empty
/// when no applicable target is cached, so the OS disables the submenu.
#[cfg(target_os = "macos")]
pub(crate) fn cached_rows() -> Vec<SubmenuItem> {
    MENU_STATE
        .lock()
        .expect("menu state mutex")
        .as_ref()
        .map(|state| state.rows.clone())
        .unwrap_or_default()
}

/// Whether the active tab can print (#459), as last rendered.
static PRINTABLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static CRASH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Returns `true` when File > Print changed state and the native menu bar
/// must be re-installed.
pub(crate) fn refresh_printable(printable: bool) -> bool {
    PRINTABLE.swap(printable, std::sync::atomic::Ordering::Relaxed) != printable
}

/// Help > Report Last Crash… follows whether a crash is on record.
pub(crate) fn refresh_crash(recorded: bool) -> bool {
    CRASH.swap(recorded, std::sync::atomic::Ordering::Relaxed) != recorded
}

/// Whether the active tab is a text editor, as last rendered.
static FINDABLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Returns `true` when the Edit menu's find rows changed state and the native
/// menu bar must be re-installed.
pub(crate) fn refresh_findable(findable: bool) -> bool {
    FINDABLE.swap(findable, std::sync::atomic::Ordering::Relaxed) != findable
}

/// Whether a menu bar item applies right now. Print and the editor's find
/// rows are gated; every other verb refuses at dispatch.
pub(crate) fn enabled(command: &crate::commands::Command) -> bool {
    use crate::commands::Command;
    match command {
        Command::ReportLastCrash => CRASH.load(std::sync::atomic::Ordering::Relaxed),
        Command::Print => PRINTABLE.load(std::sync::atomic::Ordering::Relaxed),
        Command::EditorFind(_) => FINDABLE.load(std::sync::atomic::Ordering::Relaxed),
        _ => true,
    }
}

/// A File > Export row: registry label and command.
pub(crate) type ExportRow = (&'static str, crate::commands::Command);

/// `None` while the export list is unchanged, so the bar stays as installed.
pub(crate) fn plan_exports(prev: &[ExportRow], next: &[ExportRow]) -> Option<Vec<ExportRow>> {
    (prev != next).then(|| next.to_vec())
}

static EXPORT_ROWS: Mutex<Vec<ExportRow>> = Mutex::new(Vec::new());

/// Returns `true` when the File > Export list changed and the native menu bar
/// must be re-installed.
pub(crate) fn refresh_exports(rows: &[ExportRow]) -> bool {
    let mut guard = EXPORT_ROWS.lock().expect("export rows mutex");
    let Some(next) = plan_exports(&guard, rows) else {
        return false;
    };
    *guard = next;
    true
}

pub(crate) fn export_rows() -> Vec<ExportRow> {
    EXPORT_ROWS.lock().expect("export rows mutex").clone()
}

/// Most rows the File > Open Recent submenu shows (#508).
pub(crate) const RECENT_ROWS: usize = 10;

/// The Open Recent rows and the recents snapshot they were built from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RecentState {
    key: Vec<PathBuf>,
    rows: Vec<PathBuf>,
}

/// `None` while the recents list is unchanged, so no file is checked per
/// frame; otherwise the newest entries that are still files on disk.
pub(crate) fn plan_recents(prev: &Option<RecentState>, recents: &[PathBuf]) -> Option<RecentState> {
    if prev.as_ref().is_some_and(|state| state.key == recents) {
        return None;
    }
    Some(RecentState {
        key: recents.to_vec(),
        rows: recents
            .iter()
            .filter(|path| path.is_file())
            .take(RECENT_ROWS)
            .cloned()
            .collect(),
    })
}

static RECENT_STATE: Mutex<Option<RecentState>> = Mutex::new(None);

/// Returns `true` when the native menu bar must be re-installed.
pub(crate) fn refresh_recents(recents: &[PathBuf]) -> bool {
    let mut guard = RECENT_STATE.lock().expect("recent state mutex");
    let Some(next) = plan_recents(&guard, recents) else {
        return false;
    };
    *guard = Some(next);
    true
}

/// Menu rows as `(label, path)`: the file name, with its folder added when
/// two rows share a name.
pub(crate) fn recent_rows() -> Vec<(String, PathBuf)> {
    let guard = RECENT_STATE.lock().expect("recent state mutex");
    guard
        .as_ref()
        .map(|state| labelled(&state.rows))
        .unwrap_or_default()
}

fn labelled(paths: &[PathBuf]) -> Vec<(String, PathBuf)> {
    let name = |path: &Path| crate::name(path);
    paths
        .iter()
        .map(|path| {
            let shared = paths.iter().filter(|p| name(p) == name(path)).count() > 1;
            let label = match path.parent().filter(|_| shared) {
                Some(parent) => format!("{} — {}", name(path), parent.display()),
                None => name(path),
            };
            (label, path.clone())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::open_with::{OTHER_LABEL, SubmenuItem};
    use std::path::PathBuf;

    fn file(name: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("omni-menu-refresh-{}-{name}", std::process::id()));
        std::fs::write(&path, b"x").unwrap();
        path
    }

    fn dir(name: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("omni-menu-refresh-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    fn one(path: PathBuf) -> Vec<FileTarget> {
        vec![FileTarget {
            folder: path.is_dir(),
            exists: path.exists(),
            path,
        }]
    }

    fn is_other_only(rows: &[SubmenuItem]) -> bool {
        matches!(rows, [SubmenuItem::Separator, SubmenuItem::Other])
            || matches!(rows, [.., SubmenuItem::Separator, SubmenuItem::Other])
    }

    #[test]
    fn key_resolves_only_for_all_existing_regular_file_targets() {
        let existing = file("key.txt");
        assert!(resolved_target_key(&one(existing.clone())).is_some());

        // Folders, mixed selections and missing targets are not Open With
        // targets.
        let folder = dir("key.d");
        assert_eq!(resolved_target_key(&one(folder.clone())), None);
        assert_eq!(resolved_target_key(&[]), None);
        let missing = vec![FileTarget {
            folder: false,
            exists: false,
            path: PathBuf::from("/definitely/missing"),
        }];
        assert_eq!(resolved_target_key(&missing), None);

        std::fs::remove_file(&existing).unwrap();
        std::fs::remove_dir(&folder).unwrap();
    }

    #[test]
    fn multi_file_selections_get_a_key_and_change_it_together() {
        // #336: an all-files multi-selection applies as one unit; the key
        // covers every path so adding or removing a file rebuilds.
        let a = file("multi-a.txt");
        let b = file("multi-b.txt");
        let mut targets = one(a.clone());
        targets.push(FileTarget {
            folder: false,
            exists: true,
            path: b.clone(),
        });
        let first = plan_update(&None, &targets).expect("multi-selection plans a rebuild");
        assert!(first.key.is_some());
        assert_eq!(first.rows.last(), Some(&SubmenuItem::Other));

        let swapped = one(b.clone());
        assert_ne!(
            resolved_target_key(&targets),
            resolved_target_key(&swapped),
            "the key spans every selected path"
        );

        // Mixing in a folder clears the key — no partial launch.
        let folder = dir("multi.d");
        let mut mixed = targets.clone();
        mixed.push(FileTarget {
            folder: true,
            exists: true,
            path: folder.clone(),
        });
        assert_eq!(resolved_target_key(&mixed), None);

        std::fs::remove_file(&a).unwrap();
        std::fs::remove_file(&b).unwrap();
        std::fs::remove_dir(&folder).unwrap();
    }

    #[test]
    fn plan_builds_rows_on_first_refresh_and_dedups_unchanged_keys() {
        let existing = file("dedup.txt");
        let targets = one(existing.clone());

        let first = plan_update(&None, &targets).expect("first refresh plans a rebuild");
        assert_eq!(
            first.key,
            Some(existing.display().to_string()),
            "the key is the resolved file path"
        );
        assert!(!first.rows.is_empty(), "discovery always ends with Other…");
        assert!(is_other_only(&first.rows) || first.rows.len() >= 2);
        assert_eq!(first.rows.last(), Some(&SubmenuItem::Other));

        // Identical resolution again: no rebuild. Typing or unrelated
        // updates re-plan with the same key and plan nothing.
        assert_eq!(plan_update(&Some(first.clone()), &targets), None);
        assert_eq!(plan_update(&Some(first), &targets), None);

        std::fs::remove_file(&existing).unwrap();
    }

    #[test]
    fn plan_rebuilds_when_the_resolved_target_changes() {
        let a = file("switch-a.txt");
        let b = file("switch-b.txt");
        let state = plan_update(&None, &one(a.clone())).expect("first");
        let next = plan_update(&Some(state), &one(b.clone())).expect("target change rebuilds");
        assert_eq!(next.key, Some(b.display().to_string()));

        std::fs::remove_file(&a).unwrap();
        std::fs::remove_file(&b).unwrap();
    }

    #[test]
    fn plan_clears_rows_when_no_target_applies_so_the_menu_disables() {
        let existing = file("disable.txt");
        let state = plan_update(&None, &one(existing.clone())).expect("first");

        let folder = one(dir("disable.d"));
        let cleared = plan_update(&Some(state.clone()), &folder).expect("inapplicable rebuilds");
        assert_eq!(cleared.key, None);
        assert!(cleared.rows.is_empty(), "empty rows gray the submenu out");

        // And back to a file: the submenu is rebuilt again.
        let restored = plan_update(&Some(cleared), &one(existing.clone())).expect("restores");
        assert_eq!(restored.rows.last(), Some(&SubmenuItem::Other));

        std::fs::remove_file(&existing).unwrap();
        std::fs::remove_dir_all(folder[0].path.clone()).unwrap();
    }

    #[test]
    fn other_label_is_stable_for_the_menu_row() {
        assert_eq!(OTHER_LABEL, "Other…");
    }

    #[test]
    fn recent_rows_are_newest_first_capped_and_skip_missing_files() {
        let mut recents: Vec<_> = (0..14).map(|i| file(&format!("recent-{i}.txt"))).collect();
        recents.insert(1, PathBuf::from("/definitely/missing"));
        recents.insert(2, dir("recent.d"));
        let state = plan_recents(&None, &recents).expect("first plan");
        assert_eq!(state.rows.len(), RECENT_ROWS);
        assert_eq!(state.rows[..2], [recents[0].clone(), recents[3].clone()]);
        assert_eq!(plan_recents(&Some(state.clone()), &recents), None);
        recents.swap(0, 3);
        assert!(plan_recents(&Some(state), &recents).is_some());
    }

    #[test]
    fn export_list_rebuilds_only_when_it_changes() {
        use crate::commands::Command;
        let rows = [("Export…", Command::Save)];
        assert_eq!(plan_exports(&[], &[]), None);
        assert_eq!(plan_exports(&[], &rows), Some(rows.to_vec()));
        assert_eq!(plan_exports(&rows, &rows), None);
        assert_eq!(plan_exports(&rows, &[]), Some(Vec::new()));
    }

    #[test]
    fn shared_file_names_carry_their_folder() {
        let paths = ["/a/x.txt", "/b/x.txt", "/b/y.txt"].map(PathBuf::from);
        let labels: Vec<_> = labelled(&paths).into_iter().map(|row| row.0).collect();
        assert_eq!(labels, ["x.txt — /a", "x.txt — /b", "y.txt"]);
    }
}
