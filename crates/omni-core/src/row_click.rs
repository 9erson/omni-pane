//! Pure row-click decision seam for Finder-style file lists (#259).
//!
//! Maps the inputs a file-row mouse handler has at hand — surface mode
//! (directory tab vs Explorer sidebar tree), entry kind, event phase
//! (left mouse-down vs click completion), click count and modifier flags —
//! to a typed outcome. GPUI-free and I/O-free so the whole click matrix is
//! unit-testable in isolation; the GPUI layer only executes the outcome.

/// Which surface the clicked row belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowSurface {
    /// A directory tab: single pane listing one folder with Back/Forward.
    DirectoryTab,
    /// The Explorer sidebar tree over workspace roots.
    SidebarTree,
}

/// What kind of entry the row shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowKind {
    Folder,
    File,
}

/// Which phase of the gesture the handler is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClickPhase {
    /// Left mouse-down: runs even if the pointer moves or a drag starts.
    MouseDown,
    /// Click completion (mouse-down + mouse-up without drag interference).
    ClickComplete,
}

/// Modifier flags relevant to row clicks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RowModifiers {
    pub platform: bool,
    pub shift: bool,
}

impl RowModifiers {
    fn suppresses(&self) -> bool {
        self.platform || self.shift
    }
}

/// What the click should do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowClickOutcome {
    /// Nothing to do beyond the unconditional select+focus the row already
    /// performs on mouse-down.
    None,
    /// Select the row (and refresh focus/Inspector); no navigation or open.
    SelectOnly,
    /// Directory tab: drill into this folder through the same navigation
    /// transition keyboard Return uses (history, recents, selection reset).
    NavigateFolder,
    /// Sidebar tree: expand this folder and emit a navigate so the active
    /// pane's directory tab enters it.
    ExpandNavigateTree,
    /// File: preview (transient) on an unmodified single-click completion.
    PreviewFile,
    /// File: open/promote permanently (fired exactly once, on mouse-down).
    OpenPermanent,
}

/// Decide what a row click should do. See module docs for the input model.
pub fn row_click_outcome(
    surface: RowSurface,
    kind: RowKind,
    phase: ClickPhase,
    click_count: usize,
    mods: RowModifiers,
) -> RowClickOutcome {
    if click_count == 0 {
        return RowClickOutcome::None;
    }
    match (kind, phase) {
        // Files: the double-click open fires on mouse-down so drag tracking
        // or re-layout cannot swallow it; the completion of that multi-click
        // is a no-op. Single-click preview fires only on unmodified
        // completion — never on mouse-down (drag start) nor with modifiers.
        (RowKind::File, ClickPhase::MouseDown) => {
            if click_count >= 2 && !mods.suppresses() {
                RowClickOutcome::OpenPermanent
            } else {
                RowClickOutcome::None
            }
        }
        (RowKind::File, ClickPhase::ClickComplete) => {
            if click_count == 1 && !mods.suppresses() {
                RowClickOutcome::PreviewFile
            } else {
                RowClickOutcome::None
            }
        }
        // Folders: unmodified multi-click navigation fires on mouse-down;
        // single clicks only ever select (navigation happens on Return or a
        // later multi-click). The completion of a multi-click is a no-op so
        // triple-clicks resolve cleanly without duplicating state.
        (RowKind::Folder, ClickPhase::MouseDown) => {
            if click_count >= 2 && !mods.suppresses() {
                match surface {
                    RowSurface::DirectoryTab => RowClickOutcome::NavigateFolder,
                    RowSurface::SidebarTree => RowClickOutcome::ExpandNavigateTree,
                }
            } else {
                RowClickOutcome::SelectOnly
            }
        }
        (RowKind::Folder, ClickPhase::ClickComplete) => RowClickOutcome::None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use ClickPhase::*;
    use RowKind::*;
    use RowSurface::*;

    #[test]
    fn directory_tab_folder_multi_click_navigates_on_mouse_down() {
        assert_eq!(
            row_click_outcome(DirectoryTab, Folder, MouseDown, 2, RowModifiers::default()),
            RowClickOutcome::NavigateFolder
        );
        // Triple-clicks resolve cleanly: the completion of the swallowed
        // multi-click is a no-op, so state never duplicates.
        assert_eq!(
            row_click_outcome(DirectoryTab, Folder, MouseDown, 3, RowModifiers::default()),
            RowClickOutcome::NavigateFolder
        );
        assert_eq!(
            row_click_outcome(
                DirectoryTab,
                Folder,
                ClickComplete,
                2,
                RowModifiers::default()
            ),
            RowClickOutcome::None
        );
        assert_eq!(
            row_click_outcome(
                DirectoryTab,
                Folder,
                ClickComplete,
                3,
                RowModifiers::default()
            ),
            RowClickOutcome::None
        );
    }

    #[test]
    fn sidebar_tree_folder_multi_click_expands_and_navigates_on_mouse_down() {
        assert_eq!(
            row_click_outcome(SidebarTree, Folder, MouseDown, 2, RowModifiers::default()),
            RowClickOutcome::ExpandNavigateTree
        );
        assert_eq!(
            row_click_outcome(
                SidebarTree,
                Folder,
                ClickComplete,
                2,
                RowModifiers::default()
            ),
            RowClickOutcome::None
        );
    }

    #[test]
    fn folder_single_click_selects_only_and_never_navigates() {
        assert_eq!(
            row_click_outcome(DirectoryTab, Folder, MouseDown, 1, RowModifiers::default()),
            RowClickOutcome::SelectOnly
        );
        assert_eq!(
            row_click_outcome(
                DirectoryTab,
                Folder,
                ClickComplete,
                1,
                RowModifiers::default()
            ),
            RowClickOutcome::None
        );
        assert_eq!(
            row_click_outcome(SidebarTree, Folder, MouseDown, 1, RowModifiers::default()),
            RowClickOutcome::SelectOnly
        );
    }

    #[test]
    fn file_single_click_previews_only_on_unmodified_completion() {
        // Never on mouse-down: that is where a drag starts.
        assert_eq!(
            row_click_outcome(DirectoryTab, File, MouseDown, 1, RowModifiers::default()),
            RowClickOutcome::None
        );
        assert_eq!(
            row_click_outcome(SidebarTree, File, MouseDown, 1, RowModifiers::default()),
            RowClickOutcome::None
        );
        // Preview on completion.
        assert_eq!(
            row_click_outcome(
                DirectoryTab,
                File,
                ClickComplete,
                1,
                RowModifiers::default()
            ),
            RowClickOutcome::PreviewFile
        );
        assert_eq!(
            row_click_outcome(SidebarTree, File, ClickComplete, 1, RowModifiers::default()),
            RowClickOutcome::PreviewFile
        );
    }

    #[test]
    fn file_double_click_opens_permanently_exactly_once_on_mouse_down() {
        assert_eq!(
            row_click_outcome(DirectoryTab, File, MouseDown, 2, RowModifiers::default()),
            RowClickOutcome::OpenPermanent
        );
        assert_eq!(
            row_click_outcome(SidebarTree, File, MouseDown, 2, RowModifiers::default()),
            RowClickOutcome::OpenPermanent
        );
        // Completion of the multi-click must not re-open.
        assert_eq!(
            row_click_outcome(
                DirectoryTab,
                File,
                ClickComplete,
                2,
                RowModifiers::default()
            ),
            RowClickOutcome::None
        );
        // Triple-click on a file fires OpenPermanent on every mouse-down
        // with count >= 2; the events converge to one tab because each open
        // activates the already-open tab rather than duplicating it.
        assert_eq!(
            row_click_outcome(DirectoryTab, File, MouseDown, 3, RowModifiers::default()),
            RowClickOutcome::OpenPermanent
        );
        assert_eq!(
            row_click_outcome(
                DirectoryTab,
                File,
                ClickComplete,
                3,
                RowModifiers::default()
            ),
            RowClickOutcome::None
        );
    }

    #[test]
    fn command_and_shift_suppress_navigation_and_opening() {
        for mods in [
            RowModifiers {
                platform: true,
                shift: false,
            },
            RowModifiers {
                platform: false,
                shift: true,
            },
        ] {
            assert_eq!(
                row_click_outcome(DirectoryTab, Folder, MouseDown, 2, mods),
                RowClickOutcome::SelectOnly
            );
            assert_eq!(
                row_click_outcome(SidebarTree, Folder, MouseDown, 2, mods),
                RowClickOutcome::SelectOnly
            );
            assert_eq!(
                row_click_outcome(DirectoryTab, File, MouseDown, 2, mods),
                RowClickOutcome::None
            );
            assert_eq!(
                row_click_outcome(DirectoryTab, File, ClickComplete, 1, mods),
                RowClickOutcome::None
            );
        }
    }

    #[test]
    fn zero_click_count_is_inert() {
        assert_eq!(
            row_click_outcome(DirectoryTab, Folder, MouseDown, 0, RowModifiers::default()),
            RowClickOutcome::None
        );
        assert_eq!(
            row_click_outcome(
                DirectoryTab,
                File,
                ClickComplete,
                0,
                RowModifiers::default()
            ),
            RowClickOutcome::None
        );
    }
}
