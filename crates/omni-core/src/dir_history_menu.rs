//! Pure history popup-menu entry builder (#280).
//!
//! Turns a [`DirHistory`] stack into ordered menu entries for the Back and
//! Forward popups. GPUI-free; colocated unit tests cover ordering, offsets,
//! basename labels, root naming and collision disambiguation.

use crate::dir_history::DirHistory;
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

/// One history popup-menu entry: a zero-based jump offset, the target
/// directory and its display label.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryMenuEntry {
    /// Jump depth; `0` matches a single Back/Forward click.
    pub offset: usize,
    /// Directory this entry navigates to.
    pub path: PathBuf,
    /// Display label: the basename, parent-disambiguated when it collides.
    pub label: String,
}

/// Back menu entries, most-recent-first. Entry `i` jumps back `i` steps.
pub fn back_menu(history: &DirHistory) -> Vec<HistoryMenuEntry> {
    build_menu(history.back_entries())
}

/// Forward menu entries with the next immediate step first, so entry `i`
/// matches `i + 1` Forward clicks.
pub fn forward_menu(history: &DirHistory) -> Vec<HistoryMenuEntry> {
    build_menu(history.forward_entries())
}

fn build_menu(paths: Vec<PathBuf>) -> Vec<HistoryMenuEntry> {
    let labels = disambiguated_labels(&paths);
    paths
        .into_iter()
        .zip(labels)
        .enumerate()
        .map(|(offset, (path, label))| HistoryMenuEntry {
            offset,
            path,
            label,
        })
        .collect()
}

/// Default label is the basename (with a readable name for filesystem
/// roots); every entry sharing a basename gains parent segments until the
/// menu's labels are distinct.
fn disambiguated_labels(paths: &[PathBuf]) -> Vec<String> {
    let mut depths = vec![0usize; paths.len()];
    loop {
        let labels: Vec<String> = paths
            .iter()
            .zip(&depths)
            .map(|(p, &d)| labeled(p, d))
            .collect();
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for l in &labels {
            *counts.entry(l.as_str()).or_default() += 1;
        }
        if labels.iter().all(|l| counts[l.as_str()] <= 1) {
            return labels;
        }
        // Expand every colliding entry one parent segment. Depths beyond the
        // segment count stop growing, so duplicate paths (identical strings)
        // can't loop forever; a numbered suffix then breaks the tie.
        let mut grew = false;
        for (i, d) in depths.iter_mut().enumerate() {
            if counts[labels[i].as_str()] > 1 && *d + 1 < segment_count(&paths[i]) {
                *d += 1;
                grew = true;
            }
        }
        if !grew {
            let mut seen: HashMap<String, usize> = HashMap::new();
            return labels
                .into_iter()
                .map(|l| match seen.get_mut(&l) {
                    Some(n) => {
                        *n += 1;
                        format!("{l} ({n})")
                    }
                    None => {
                        seen.insert(l.clone(), 1);
                        l
                    }
                })
                .collect();
        }
    }
}

/// Number of display segments (root plus normal components).
fn segment_count(path: &Path) -> usize {
    path.components()
        .filter(|c| {
            matches!(
                c,
                Component::Normal(_) | Component::RootDir | Component::Prefix(_)
            )
        })
        .count()
}

/// Label for `path` using the last `depth + 1` display segments (basename
/// plus `depth` parent segments), joined with " / ".
fn labeled(path: &Path, depth: usize) -> String {
    let mut segments: Vec<String> = path
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            Component::RootDir => Some("/".to_string()),
            Component::Prefix(p) => Some(format!("{p:?}")),
            _ => None,
        })
        .collect();
    if segments.is_empty() {
        return path.to_string_lossy().into_owned();
    }
    let take = (depth + 1).min(segments.len());
    let start = segments.len() - take;
    segments[start..].join(" / ")
}

#[cfg(test)]
mod tests {
    use crate::dir_history::DirHistory;
    use std::path::{Path, PathBuf};

    fn hist(visits: &[&str]) -> DirHistory {
        let mut h = DirHistory::new(None);
        for v in visits {
            h.visit(PathBuf::from(v));
        }
        h
    }

    #[test]
    fn back_menu_is_most_recent_first_with_zero_based_offsets() {
        let h = hist(&["/a", "/b", "/c", "/d"]);
        let menu = super::back_menu(&h);
        assert_eq!(menu.len(), 3);
        assert_eq!(menu[0].path, PathBuf::from("/c"));
        assert_eq!(menu[0].offset, 0);
        assert_eq!(menu[1].path, PathBuf::from("/b"));
        assert_eq!(menu[1].offset, 1);
        assert_eq!(menu[2].path, PathBuf::from("/a"));
        assert_eq!(menu[2].offset, 2);
    }

    #[test]
    fn forward_menu_puts_next_immediate_step_first() {
        let mut h = hist(&["/a", "/b", "/c", "/d"]);
        h.jump_back(1); // current /b, forward = [/c, /d]
        let menu = super::forward_menu(&h);
        assert_eq!(menu.len(), 2);
        assert_eq!(menu[0].path, PathBuf::from("/c"));
        assert_eq!(menu[0].offset, 0);
        assert_eq!(menu[1].path, PathBuf::from("/d"));
        assert_eq!(menu[1].offset, 1);
    }

    #[test]
    fn offset_zero_matches_single_step_targets() {
        let mut h = hist(&["/a", "/b", "/c"]);
        let back = super::back_menu(&h);
        assert_eq!(back[0].path.as_path(), h.peek_back().unwrap());
        h.go_back();
        let fwd = super::forward_menu(&h);
        assert_eq!(fwd[0].path.as_path(), h.peek_forward().unwrap());
    }

    #[test]
    fn empty_stacks_build_empty_menus() {
        let h = hist(&["/a"]);
        assert!(super::back_menu(&h).is_empty());
        assert!(super::forward_menu(&h).is_empty());
    }

    #[test]
    fn unique_basenames_label_cleanly() {
        let h = hist(&["/home/projects", "/home/docs"]);
        let labels: Vec<_> = super::back_menu(&h).into_iter().map(|e| e.label).collect();
        assert_eq!(labels, ["projects"]);
    }

    #[test]
    fn colliding_basenames_append_parent_folder_name() {
        let h = hist(&["/work/a/src", "/work/b/src", "/tmp"]);
        let labels: Vec<_> = super::back_menu(&h).into_iter().map(|e| e.label).collect();
        assert_eq!(labels, ["b / src", "a / src"]);
    }

    #[test]
    fn residual_collisions_expand_to_further_parent_segments() {
        let h = hist(&["/a/team/x/src", "/b/team/x/src", "/c/x/src"]);
        let labels: Vec<_> = super::back_menu(&h).into_iter().map(|e| e.label).collect();
        assert_eq!(labels, ["b / team / x / src", "a / team / x / src"]);
    }

    #[test]
    fn filesystem_root_gets_a_readable_name() {
        let h = hist(&["/"]);
        let menu = super::back_menu(&h);
        assert_eq!(menu.len(), 0);
        let h = hist(&["/", "/tmp"]);
        let menu = super::back_menu(&h);
        assert_eq!(menu[0].path, PathBuf::from("/"));
        assert!(!menu[0].label.trim().is_empty());
        assert_eq!(menu[0].label, "/");
    }
}
