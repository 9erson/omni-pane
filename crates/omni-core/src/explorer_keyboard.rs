//! Pure Explorer keyboard navigation transition model (#229).
//!
//! Maps what the Explorer key handler has at hand — surface mode (sidebar
//! tree vs directory tab), the visible rows' navigation metadata (path,
//! folder flag, depth, selectable flag), the current selection index, the
//! expansion state, and a resolved key intent — to a typed
//! [`NavDecision`]. GPUI-free and I/O-free so the whole key matrix is
//! unit-testable in isolation; the GPUI layer only executes the decision.
//!
//! Modifier discipline lives with the caller: plain Up/Down/Left/Right/
//! Home/End/Enter (and Command+Down) resolve to a [`NavKey`]; every other
//! modifier-bearing combination stays unresolved so window-level
//! pane-focus and pane-split arrow shortcuts propagate while the Explorer
//! holds focus.

use std::path::{Path, PathBuf};

use crate::row_click::RowSurface;

/// A resolved navigation key intent. `CommandDown` is the sole
/// modifier-bearing navigation key (⌘Down opens folders in a directory
/// tab / files permanently).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavKey {
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    Enter,
    CommandDown,
}

/// The navigation metadata of one visible row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NavRow {
    pub path: PathBuf,
    pub folder: bool,
    /// Tree depth; drives Left's jump-to-parent.
    pub depth: usize,
    /// `false` for section headers: never selected, never previewed.
    pub selectable: bool,
}

/// What the key should do. See the field docs for the shell's duties.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NavDecision {
    /// The key does not navigate on this surface; the window shortcut
    /// table may still handle it.
    Unhandled,
    /// Move/jump selection to `index` (always a selectable row). When
    /// `preview` carries a path — sidebar tree only, the row is a file,
    /// and the step actually changed the selected row (including from an
    /// empty selection) — the shell emits a sidebar preview for it.
    /// Stepping onto a folder selects it without expanding it or altering
    /// the active tab.
    Select {
        index: usize,
        preview: Option<PathBuf>,
    },
    /// Right on a collapsed folder: expand it in place. The shell reads
    /// only that folder through the per-directory listing cache.
    Expand(PathBuf),
    /// Left on an expanded folder: collapse it in place. The shell prunes
    /// its listing-cache entry with zero reads.
    Collapse(PathBuf),
    /// Enter on a file: start the in-row rename edit for it (#373).
    RenameFile(PathBuf),
    /// Command+Down on a file: permanent open-and-focus.
    OpenFile(PathBuf),
    /// Enter on a sidebar-tree folder: toggle its expansion state.
    ToggleFolder(PathBuf),
    /// Enter on a directory-tab folder, or Command+Down on a folder on
    /// either surface: open it in a directory tab.
    OpenFolder(PathBuf),
}

/// Decide what a navigation key should do. See the module docs.
pub fn nav_decision(
    surface: RowSurface,
    key: NavKey,
    rows: &[NavRow],
    selected: Option<usize>,
    is_expanded: &dyn Fn(&Path) -> bool,
) -> NavDecision {
    let in_bounds = selected.is_some_and(|i| i < rows.len());
    let selectable = |i: usize| rows[i].selectable;
    let first = (0..rows.len()).find(|&i| selectable(i));
    let last = (0..rows.len()).rev().find(|&i| selectable(i));
    // A step only moves when a selectable row lies in the direction; the
    // boundary clamps in place without wrapping.
    let step = |from: usize, backward: bool| -> Option<usize> {
        let mut range: Box<dyn Iterator<Item = usize>> = if backward {
            Box::new((0..from).rev())
        } else {
            Box::new((from + 1)..rows.len())
        };
        range.find(|&i| selectable(i))
    };
    // The core of Up/Down/Home/End: resolve the target index, then wrap it
    // in a Select that previews only in the sidebar tree, only on files,
    // and only when the row actually changed.
    let move_to = |target: Option<usize>| -> NavDecision {
        let Some(index) = target else {
            // Nothing selectable in that direction (or at all): clamp or
            // stay put. A no-op still selects nothing new.
            return match selected {
                Some(i) if in_bounds && selectable(i) => NavDecision::Select {
                    index: i,
                    preview: None,
                },
                _ => NavDecision::Unhandled,
            };
        };
        let changed = selected != Some(index);
        let row = &rows[index];
        let preview = match (surface, changed, row.folder) {
            (RowSurface::SidebarTree, true, false) => Some(row.path.clone()),
            _ => None,
        };
        NavDecision::Select { index, preview }
    };
    match key {
        NavKey::Down => move_to(match selected.filter(|_| in_bounds) {
            None => first,
            Some(i) => step(i, false),
        }),
        NavKey::Up => move_to(match selected.filter(|_| in_bounds) {
            None => last,
            Some(i) => step(i, true),
        }),
        NavKey::Home => move_to(first),
        NavKey::End => move_to(last),
        // Left/Right are sidebar-tree keys; directory tabs pass them
        // through unhandled.
        NavKey::Left | NavKey::Right if surface == RowSurface::DirectoryTab => {
            NavDecision::Unhandled
        }
        NavKey::Left => {
            let Some(i) = selected.filter(|&i| in_bounds && selectable(i)) else {
                return NavDecision::Unhandled;
            };
            let row = &rows[i];
            if row.folder && is_expanded(&row.path) {
                NavDecision::Collapse(row.path.clone())
            } else {
                // Ascend to the nearest visible parent folder; at root
                // depth, stay put. The parent is a folder, so no preview.
                let parent = (0..i).rev().find(|&j| rows[j].depth < row.depth);
                move_to(parent.or(Some(i)))
            }
        }
        NavKey::Right => {
            let Some(i) = selected.filter(|&i| in_bounds && selectable(i)) else {
                return NavDecision::Unhandled;
            };
            let row = &rows[i];
            if !row.folder {
                // Safe no-op on files.
                return NavDecision::Select {
                    index: i,
                    preview: None,
                };
            }
            if !is_expanded(&row.path) {
                return NavDecision::Expand(row.path.clone());
            }
            // Expanded: descend to the first child when one is visible
            // (previewing a file child, select-only on a folder child);
            // an expanded empty folder is a safe no-op.
            let child = (i + 1..rows.len())
                .take_while(|&j| rows[j].depth > row.depth)
                .find(|&j| rows[j].depth == row.depth + 1 && selectable(j));
            move_to(child.or(Some(i)))
        }
        NavKey::Enter => {
            let Some(i) = selected.filter(|&i| in_bounds && selectable(i)) else {
                return NavDecision::Unhandled;
            };
            let row = &rows[i];
            match (surface, row.folder) {
                (RowSurface::DirectoryTab, true) => NavDecision::OpenFolder(row.path.clone()),
                (_, true) => NavDecision::ToggleFolder(row.path.clone()),
                // #373: Enter on a file starts in-row rename; ⌘Down keeps
                // opening it (see CommandDown below).
                (_, false) => NavDecision::RenameFile(row.path.clone()),
            }
        }
        NavKey::CommandDown => {
            let Some(i) = selected.filter(|&i| in_bounds && selectable(i)) else {
                return NavDecision::Unhandled;
            };
            let row = &rows[i];
            if row.folder {
                NavDecision::OpenFolder(row.path.clone())
            } else {
                NavDecision::OpenFile(row.path.clone())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use NavDecision::*;
    use RowSurface::*;
    use std::collections::HashSet;

    /// Mixed text and media tree:
    /// 0 header · 1 /ws (folder) · 2 /ws/notes.txt (file)
    /// 3 /ws/photo.png (file) · 4 /ws/sub (folder, empty) · 5 /ws/clip.mp4
    fn rows() -> Vec<NavRow> {
        let r = |p: &str, folder: bool, depth: usize, selectable: bool| NavRow {
            path: PathBuf::from(p),
            folder,
            depth,
            selectable,
        };
        vec![
            r("", false, 0, false),
            r("/ws", true, 0, true),
            r("/ws/notes.txt", false, 1, true),
            r("/ws/photo.png", false, 1, true),
            r("/ws/sub", true, 1, true),
            r("/ws/clip.mp4", false, 1, true),
        ]
    }

    fn expanded() -> HashSet<PathBuf> {
        HashSet::from([PathBuf::from("/ws"), PathBuf::from("/ws/sub")])
    }

    fn decide(surface: RowSurface, key: NavKey, selected: Option<usize>) -> NavDecision {
        let ex = expanded();
        nav_decision(surface, key, &rows(), selected, &|p| ex.contains(p))
    }

    #[test]
    fn down_steps_and_clamps_without_wrapping() {
        assert_eq!(
            decide(SidebarTree, NavKey::Down, Some(2)),
            Select {
                index: 3,
                preview: Some("/ws/photo.png".into())
            }
        );
        assert_eq!(
            decide(SidebarTree, NavKey::Down, Some(5)),
            Select {
                index: 5,
                preview: None
            },
            "clamps at the end"
        );
    }

    #[test]
    fn up_steps_and_clamps_without_wrapping() {
        assert_eq!(
            decide(SidebarTree, NavKey::Up, Some(3)),
            Select {
                index: 2,
                preview: Some("/ws/notes.txt".into())
            }
        );
        assert_eq!(
            decide(SidebarTree, NavKey::Up, Some(1)),
            Select {
                index: 1,
                preview: None
            },
            "clamps at the top"
        );
    }

    #[test]
    fn empty_selection_down_picks_first_up_picks_last() {
        assert_eq!(
            decide(SidebarTree, NavKey::Down, None),
            Select {
                index: 1,
                preview: None
            }
        );
        assert_eq!(
            decide(SidebarTree, NavKey::Up, None),
            Select {
                index: 5,
                preview: Some("/ws/clip.mp4".into())
            }
        );
    }

    #[test]
    fn home_and_end_jump() {
        assert_eq!(
            decide(SidebarTree, NavKey::Home, Some(5)),
            Select {
                index: 1,
                preview: None
            }
        );
        assert_eq!(
            decide(SidebarTree, NavKey::End, None),
            Select {
                index: 5,
                preview: Some("/ws/clip.mp4".into())
            }
        );
    }

    #[test]
    fn edge_clamps_never_repreview() {
        // Selecting the same row again (clamp, Home at first) emits no
        // redundant preview even on a file.
        assert_eq!(
            decide(SidebarTree, NavKey::Down, Some(3)),
            Select {
                index: 4,
                preview: None
            },
            "folder child is select-only"
        );
        let stuck = decide(SidebarTree, NavKey::Up, Some(1));
        assert_eq!(
            stuck,
            Select {
                index: 1,
                preview: None
            }
        );
    }

    #[test]
    fn right_expands_collapsed_folder() {
        let mut ex = expanded();
        ex.remove(&PathBuf::from("/ws"));
        let d = nav_decision(SidebarTree, NavKey::Right, &rows(), Some(1), &|p| {
            ex.contains(p)
        });
        assert_eq!(d, Expand("/ws".into()));
    }

    #[test]
    fn right_descends_into_expanded_folder() {
        // /ws expanded, first child is a file → descend + preview.
        assert_eq!(
            decide(SidebarTree, NavKey::Right, Some(1)),
            Select {
                index: 2,
                preview: Some("/ws/notes.txt".into())
            }
        );
        // A folder child is select-only: Right on /ws/photo.png (a file,
        // index 3) is a plain no-op and keeps it selected without a
        // preview.
        assert_eq!(
            decide(SidebarTree, NavKey::Right, Some(3)),
            Select {
                index: 3,
                preview: None
            }
        );
        // Expanded empty folder: safe no-op.
        assert_eq!(
            decide(SidebarTree, NavKey::Right, Some(4)),
            Select {
                index: 4,
                preview: None
            }
        );
        // Files are a safe no-op.
        assert_eq!(
            decide(SidebarTree, NavKey::Right, Some(2)),
            Select {
                index: 2,
                preview: None
            }
        );
    }

    #[test]
    fn left_collapses_then_jumps_to_parent() {
        assert_eq!(
            decide(SidebarTree, NavKey::Left, Some(4)),
            Collapse("/ws/sub".into())
        );
        // A collapsed folder (or a file) ascends to the nearest parent.
        assert_eq!(
            decide(SidebarTree, NavKey::Left, Some(3)),
            Select {
                index: 1,
                preview: None
            }
        );
        // Root depth stays put: with /ws collapsed, Left on it is a
        // stay-put select (no visible parent above).
        let mut collapsed_root = expanded();
        collapsed_root.remove(&PathBuf::from("/ws"));
        assert_eq!(
            nav_decision(SidebarTree, NavKey::Left, &rows(), Some(1), &|p: &Path| {
                collapsed_root.contains(p)
            }),
            Select {
                index: 1,
                preview: None
            }
        );
    }

    #[test]
    /// #373: Enter on a file starts in-row rename on both surfaces; Enter
    /// on folders keeps its per-surface behavior.
    fn enter_rename_file_vs_toggle_folder_vs_drill() {
        assert_eq!(
            decide(SidebarTree, NavKey::Enter, Some(2)),
            RenameFile("/ws/notes.txt".into())
        );
        assert_eq!(
            decide(SidebarTree, NavKey::Enter, Some(1)),
            ToggleFolder("/ws".into())
        );
        assert_eq!(
            decide(DirectoryTab, NavKey::Enter, Some(1)),
            OpenFolder("/ws".into())
        );
        assert_eq!(
            decide(DirectoryTab, NavKey::Enter, Some(2)),
            RenameFile("/ws/notes.txt".into())
        );
    }

    #[test]
    fn command_down_preserves_directory_tab_opening() {
        assert_eq!(
            decide(SidebarTree, NavKey::CommandDown, Some(1)),
            OpenFolder("/ws".into())
        );
        // ⌘Down on a file still opens it; only plain Enter renames (#373).
        assert_eq!(
            decide(SidebarTree, NavKey::CommandDown, Some(2)),
            OpenFile("/ws/notes.txt".into())
        );
        assert_eq!(
            decide(DirectoryTab, NavKey::CommandDown, Some(1)),
            OpenFolder("/ws".into())
        );
    }

    #[test]
    fn directory_tab_up_down_home_end_are_select_only() {
        for key in [NavKey::Down, NavKey::Up, NavKey::Home, NavKey::End] {
            let d = decide(DirectoryTab, key, Some(1));
            let NavDecision::Select { preview, .. } = &d else {
                panic!("{key:?} must select");
            };
            assert_eq!(
                preview, &None,
                "{key:?} never auto-previews in a directory tab"
            );
        }
        // Left/Right pass through unhandled on a directory tab.
        assert_eq!(decide(DirectoryTab, NavKey::Left, Some(4)), Unhandled);
        assert_eq!(decide(DirectoryTab, NavKey::Right, Some(1)), Unhandled);
    }

    #[test]
    fn out_of_bounds_or_missing_selection_is_safe() {
        assert_eq!(decide(SidebarTree, NavKey::Enter, None), Unhandled);
        assert_eq!(decide(SidebarTree, NavKey::Enter, Some(99)), Unhandled);
        assert_eq!(decide(SidebarTree, NavKey::Left, None), Unhandled);
        assert_eq!(decide(SidebarTree, NavKey::CommandDown, None), Unhandled);
    }

    /// #265: `Empty` placeholder rows arrive as `selectable: false` rows and
    /// are skipped by every navigation key.
    #[test]
    fn placeholder_rows_are_skipped_by_navigation() {
        // 0 header · 1 /ws (expanded, empty) · 2 placeholder · 3 /ws/b.txt
        let r = |p: &str, folder: bool, depth: usize, selectable: bool| NavRow {
            path: PathBuf::from(p),
            folder,
            depth,
            selectable,
        };
        let rows = vec![
            r("", false, 0, false),
            r("/ws", true, 0, true),
            r("/ws-empty-placeholder", false, 1, false),
            r("/b.txt", false, 0, true),
        ];
        let ex = expanded();
        let decide = |key, sel: Option<usize>| {
            nav_decision(SidebarTree, key, &rows, sel, &|p| ex.contains(p))
        };
        // Down from the folder skips the placeholder onto the file.
        assert_eq!(
            decide(NavKey::Down, Some(1)),
            Select {
                index: 3,
                preview: Some("/b.txt".into())
            }
        );
        // Up from the file skips back onto the folder.
        assert_eq!(
            decide(NavKey::Up, Some(3)),
            Select {
                index: 1,
                preview: None
            }
        );
        // Right on the already-expanded empty folder: safe no-op select.
        assert_eq!(
            decide(NavKey::Right, Some(1)),
            Select {
                index: 1,
                preview: None
            }
        );
        // Home/End land on real entries, never the placeholder.
        assert_eq!(
            decide(NavKey::Home, None),
            Select {
                index: 1,
                preview: None
            }
        );
        assert_eq!(
            decide(NavKey::End, None),
            Select {
                index: 3,
                preview: Some("/b.txt".into())
            }
        );
        // A trailing placeholder (last row) never steals End: empty folder
        // expanded last in the tree.
        let rows_trailing = vec![
            r("", false, 0, false),
            r("/ws", true, 0, true),
            r("/ws-placeholder", false, 1, false),
        ];
        assert_eq!(
            nav_decision(SidebarTree, NavKey::End, &rows_trailing, None, &|p| ex
                .contains(p)),
            Select {
                index: 1,
                preview: None
            }
        );
    }

    #[test]
    fn trashing_an_expanded_folder_skips_its_children_to_the_next_row_outside() {
        let r = |p: &str, folder: bool, depth: usize, selectable: bool| NavRow {
            path: PathBuf::from(p),
            folder,
            depth,
            selectable,
        };
        // An expanded folder renders its children beneath it; they go to
        // the Trash with the folder, so the selection must land outside it.
        let rows = vec![
            r("", false, 0, false),
            r("/d", true, 0, true),
            r("/d/x.png", false, 1, true),
            r("/d/y.png", false, 1, true),
            r("/e.png", false, 0, true),
        ];
        assert_eq!(
            next_selection_after_trash(&rows, &[PathBuf::from("/d")]),
            Some((PathBuf::from("/e.png"), false))
        );
        // The folder is last: the nearest surviving selectable row above it.
        assert_eq!(
            next_selection_after_trash(&rows, &[PathBuf::from("/e.png")]),
            Some((PathBuf::from("/d/y.png"), false))
        );
    }

    #[test]
    fn trash_candidates_follow_the_anchor_occurrence_of_a_repeated_path() {
        let r = |p: &str, folder: bool, selectable: bool| NavRow {
            path: PathBuf::from(p),
            folder,
            depth: 0,
            selectable,
        };
        // A path favorited and rooted in the workspace renders twice; the
        // anchor is the occurrence the selection lived in, so the favourite
        // copy's neighbourhood and the workspace copy's differ.
        let rows = vec![
            r("", false, false),
            r("/f", true, true),
            r("/g", true, true),
            r("", false, false),
            r("/f", true, true),
            r("/h", false, true),
        ];
        // The workspace occurrence advances within the workspace band, with
        // the favourite band's /g behind it as the fallback.
        assert_eq!(
            trash_advance_candidates(&rows, 4, &[PathBuf::from("/f")]),
            vec![5, 2]
        );
        // The favourite occurrence advances within the favourite band; the
        // other /f (trashed) and the header never receive the selection.
        assert_eq!(
            trash_advance_candidates(&rows, 1, &[PathBuf::from("/f")]),
            vec![2, 5]
        );
    }

    #[test]
    fn next_selection_after_trash_advances_forward_then_backward() {
        let r = |p: &str, folder: bool, selectable: bool| NavRow {
            path: PathBuf::from(p),
            folder,
            depth: 0,
            selectable,
        };
        let rows = vec![
            r("", false, false),
            r("/a.png", false, true),
            r("/b.png", false, true),
            r("/c.png", false, true),
        ];
        // Trashing the middle row advances to the next selectable row.
        assert_eq!(
            next_selection_after_trash(&rows, &[PathBuf::from("/b.png")]),
            Some((PathBuf::from("/c.png"), false))
        );
        // Trashing the last row falls back to the previous selectable row.
        assert_eq!(
            next_selection_after_trash(&rows, &[PathBuf::from("/c.png")]),
            Some((PathBuf::from("/b.png"), false))
        );
        // Trashing multiple rows picks the first surviving row after the first trashed index.
        assert_eq!(
            next_selection_after_trash(&rows, &[PathBuf::from("/a.png"), PathBuf::from("/b.png")]),
            Some((PathBuf::from("/c.png"), false))
        );
        // Trashing every selectable row yields None.
        assert_eq!(
            next_selection_after_trash(
                &rows,
                &[
                    PathBuf::from("/a.png"),
                    PathBuf::from("/b.png"),
                    PathBuf::from("/c.png")
                ]
            ),
            None
        );
    }
}

/// Choose the next row to select after one or more paths are trashed so
/// keyboard triage keeps advancing through the listing: prefers the next
/// surviving selectable row after the first trashed row, falling back to
/// the nearest surviving selectable row before it. Returns `(path, is_folder)`.
///
/// The anchor is the first selectable row carrying a trashed path; when a
/// path renders in more than one sidebar section (a favorite and a workspace
/// root), pass the occurrence the selection lived in to
/// [`trash_advance_candidates`] instead.
pub fn next_selection_after_trash(rows: &[NavRow], trashed: &[PathBuf]) -> Option<(PathBuf, bool)> {
    let anchor = trash_anchor(rows, trashed)?;
    let index = *trash_advance_candidates(rows, anchor, trashed).first()?;
    let row = &rows[index];
    Some((row.path.clone(), row.folder))
}

/// The row index the trash advance anchors on: the first selectable row
/// carrying a trashed path. `None` when the listing no longer shows any of
/// them — callers that captured the anchor when the deletion was requested
/// do not need this.
fn trash_anchor(rows: &[NavRow], trashed: &[PathBuf]) -> Option<usize> {
    if trashed.is_empty() {
        return None;
    }
    rows.iter()
        .position(|r| r.selectable && trashed.contains(&r.path))
}

/// The ordered row indices to advance the selection to once the deletion of
/// `trashed` succeeds, anchored at row `anchor`: the selectable rows after
/// it, then the selectable rows before it, nearest first. Rows whose path is
/// a trashed path, or lies beneath one — the expanded children a trashed
/// folder carries to the Trash with it — are excluded. Worked out when the
/// deletion is requested and resolved against the listing that first
/// renders after it succeeds, so the answer does not depend on whether a
/// watcher refresh lands first.
pub fn trash_advance_candidates(rows: &[NavRow], anchor: usize, trashed: &[PathBuf]) -> Vec<usize> {
    if trashed.is_empty() {
        return Vec::new();
    }
    let under_trashed = |p: &Path| trashed.iter().any(|t| p == t || p.starts_with(t));
    (anchor + 1..rows.len())
        .chain((0..anchor).rev())
        .filter(|&i| rows[i].selectable && !under_trashed(&rows[i].path))
        .collect()
}
