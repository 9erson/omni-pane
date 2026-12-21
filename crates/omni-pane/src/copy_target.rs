//! GPUI-free Copy Path target resolution and applicability (#319).
//!
//! One deterministic helper decides which paths a Copy Path / Copy POSIX
//! Path command copies, and one decides whether the commands apply at all.
//! Both are shared verbatim by shortcut dispatch, the `⌘K` palette and the
//! Explorer context menu.

use std::path::{Path, PathBuf};

/// Everything target resolution may consider, already gathered from the
/// live workspace by the GPUI layer. Fields mirror the documented priority
/// order; resolution never looks anywhere else.
pub(crate) struct CopyTargetInput<'a> {
    /// Explicit context-menu target, when the menu dispatched the command.
    pub(crate) explicit: Option<&'a Path>,
    /// Selection of the focused Explorer surface (sidebar tree or focused
    /// directory tab), including the state captured when the palette opened.
    pub(crate) focused_selection: Option<&'a Path>,
    /// Selected rows of the active directory tab, in row order. A slice so a
    /// future multi-select plugs in unchanged.
    pub(crate) directory_selection: &'a [PathBuf],
    /// Filesystem path of the active tab, when it has one.
    pub(crate) active_path: Option<&'a Path>,
    /// Selection of a visible Explorer, used only when the active tab has no
    /// filesystem path.
    pub(crate) explorer_selection: Option<&'a Path>,
}

/// True when a copyable path target exists, i.e. the active tab exposes a
/// filesystem path or a visible Explorer holds a selection. This is the
/// single applicability guard for shortcuts, palette rows and menus.
pub(crate) fn copy_target_applies(active_path: Option<&Path>, explorer_selection: bool) -> bool {
    explorer_selection || active_path.is_some()
}

/// Resolve the paths a Copy Path / Copy POSIX Path command copies, in
/// priority order: explicit context-menu target, focused surface selection,
/// active directory-tab selection, active tab path, visible Explorer
/// selection. Empty means a quiet no-op.
pub(crate) fn resolve_copy_targets(input: CopyTargetInput<'_>) -> Vec<PathBuf> {
    if let Some(target) = input.explicit {
        return vec![target.to_owned()];
    }
    if let Some(target) = input.focused_selection {
        return vec![target.to_owned()];
    }
    if !input.directory_selection.is_empty() {
        return input.directory_selection.to_vec();
    }
    if let Some(target) = input.active_path {
        return vec![target.to_owned()];
    }
    if let Some(target) = input.explorer_selection {
        return vec![target.to_owned()];
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input<'a>(
        explicit: Option<&'a Path>,
        focused: Option<&'a Path>,
        directory: &'a [PathBuf],
        active: Option<&'a Path>,
        explorer: Option<&'a Path>,
    ) -> CopyTargetInput<'a> {
        CopyTargetInput {
            explicit,
            focused_selection: focused,
            directory_selection: directory,
            active_path: active,
            explorer_selection: explorer,
        }
    }

    fn paths(paths: &[&str]) -> Vec<PathBuf> {
        paths.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn applies_when_active_tab_has_a_path_or_explorer_selection() {
        assert!(copy_target_applies(Some(Path::new("/tmp/a.txt")), false));
        assert!(copy_target_applies(None, true));
        assert!(!copy_target_applies(None, false));
    }

    #[test]
    fn empty_resolution_is_a_quiet_no_op() {
        let dir = paths(&[]);
        let resolved = resolve_copy_targets(input(None, None, &dir, None, None));
        assert!(resolved.is_empty());
    }

    #[test]
    fn explicit_context_menu_target_wins_over_everything() {
        let dir = paths(&["/dir/row"]);
        let resolved = resolve_copy_targets(input(
            Some(Path::new("/menu/target")),
            Some(Path::new("/focused")),
            &dir,
            Some(Path::new("/active")),
            Some(Path::new("/explorer")),
        ));
        assert_eq!(resolved, paths(&["/menu/target"]));
    }

    #[test]
    fn focused_selection_beats_background_editor_path_and_directory_rows() {
        let dir = paths(&["/dir/row"]);
        let resolved = resolve_copy_targets(input(
            None,
            Some(Path::new("/focused/explorer.txt")),
            &dir,
            Some(Path::new("/background/editor.rs")),
            Some(Path::new("/explorer")),
        ));
        assert_eq!(resolved, paths(&["/focused/explorer.txt"]));
    }

    #[test]
    fn active_directory_selection_beats_active_tab_path_and_explorer() {
        let dir = paths(&["/dir/row-a", "/dir/row-b"]);
        let resolved = resolve_copy_targets(input(
            None,
            None,
            &dir,
            Some(Path::new("/active/dir")),
            Some(Path::new("/explorer")),
        ));
        assert_eq!(resolved, dir);
    }

    #[test]
    fn active_tab_path_beats_visible_explorer_selection() {
        let dir = paths(&[]);
        let resolved = resolve_copy_targets(input(
            None,
            None,
            &dir,
            Some(Path::new("/active/notes.md")),
            Some(Path::new("/explorer/other.txt")),
        ));
        assert_eq!(resolved, paths(&["/active/notes.md"]));
    }

    #[test]
    fn visible_explorer_selection_falls_back_on_a_pathless_tab() {
        let dir = paths(&[]);
        let resolved = resolve_copy_targets(input(
            None,
            None,
            &dir,
            None,
            Some(Path::new("/explorer/picked.txt")),
        ));
        assert_eq!(resolved, paths(&["/explorer/picked.txt"]));
    }

    #[test]
    fn directory_selection_yields_a_slice_for_future_multi_select() {
        let dir = paths(&["/d/a", "/d/b", "/d/c"]);
        let resolved = resolve_copy_targets(input(None, None, &dir, None, None));
        assert_eq!(resolved, dir);
    }
}
