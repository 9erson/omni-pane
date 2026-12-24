//! Pure multi-selection state machine for directory tabs (#327).
//!
//! GPUI-free: every transition accepts the ordered slice of selectable
//! entry paths (placeholders, headers and inline inputs never appear in
//! it, so they can never be selected). The model holds the selected set,
//! a fixed range anchor and a primary path — the row keyboard movement
//! and preview/open act on.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SelectionModel {
    selected: HashSet<PathBuf>,
    /// Fixed start of shift-extended ranges; set by plain and ⌘ clicks,
    /// never moved by extend transitions.
    anchor: Option<PathBuf>,
    /// The row keyboard movement, previews and opens act on.
    primary: Option<PathBuf>,
}

impl SelectionModel {
    /// Replace the selection with the single row `path`, re-anchoring both
    /// the anchor and the primary to it.
    pub fn select_single(&mut self, path: &Path, selectable: &[PathBuf]) {
        if !selectable.iter().any(|s| s == path) {
            return;
        }
        self.selected = HashSet::from([path.to_owned()]);
        self.anchor = Some(path.to_owned());
        self.primary = Some(path.to_owned());
    }

    /// ⌘-click: flip `path` in or out of the selection without previews or
    /// navigation. The anchor stays fixed; the primary moves to the clicked
    /// row when it becomes selected.
    pub fn toggle(&mut self, path: &Path, selectable: &[PathBuf]) {
        if !selectable.iter().any(|s| s == path) {
            return;
        }
        if self.selected.remove(path) {
            // Deselecting the primary moves it to the last remaining row so
            // keyboard movement keeps a sensible base.
            if self.primary.as_deref() == Some(path) {
                self.primary = self
                    .ordered_selected(selectable)
                    .last()
                    .cloned()
                    .or(self.anchor.clone());
            }
            if self.selected.is_empty() {
                self.anchor = None;
            }
            return;
        }
        self.selected.insert(path.to_owned());
        self.primary = Some(path.to_owned());
        if self.anchor.is_none() {
            self.anchor = Some(path.to_owned());
        }
    }

    /// ⇧-click (and ⇧Home/⇧End): select the inclusive range from the fixed
    /// anchor through `path`, recomputing from the original anchor on
    /// shrinking or reversing clicks. With no anchor yet, falls back to a
    /// plain single select.
    pub fn extend_to(&mut self, path: &Path, selectable: &[PathBuf]) {
        let Some(anchor) = self.anchor.clone() else {
            self.select_single(path, selectable);
            return;
        };
        let Some(a) = selectable.iter().position(|s| s == &anchor) else {
            // The anchor row vanished from the listing: re-anchor here.
            self.anchor = Some(path.to_owned());
            self.select_single(path, selectable);
            return;
        };
        let Some(b) = selectable.iter().position(|s| s == path) else {
            return;
        };
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        self.selected = selectable[lo..=hi].iter().cloned().collect();
        self.primary = Some(path.to_owned());
    }

    /// ⇧Up/⇧Down: move the primary `delta` rows in `selectable` and extend
    /// the anchored range to the new primary. Scrolling the moving edge into
    /// view is the caller's job (it owns the scroll handle).
    pub fn extend_step(&mut self, delta: isize, selectable: &[PathBuf]) {
        let Some(primary) = self.primary.clone() else {
            // No primary yet: start the range at the first row regardless of
            // direction, matching Finder's Shift+arrow behavior.
            let fallback = selectable.first();
            if let Some(p) = fallback {
                self.select_single(p, selectable);
            }
            return;
        };
        let i = selectable
            .iter()
            .position(|s| s == &primary)
            .map(|i| i as isize)
            .unwrap_or(0);
        let next = (i + delta).clamp(0, selectable.len() as isize - 1) as usize;
        if let Some(p) = selectable.get(next) {
            self.extend_to(p, selectable);
        }
    }

    /// ⌘A: select every visible selectable entry.
    pub fn select_all(&mut self, selectable: &[PathBuf]) {
        if selectable.is_empty() {
            return;
        }
        self.selected = selectable.iter().cloned().collect();
        self.anchor = selectable.first().cloned();
        self.primary = self
            .primary
            .clone()
            .filter(|p| self.selected.contains(p))
            // ⌘A keeps the old primary when possible; a fresh selection
            // anchors the primary at the FIRST entry, not the last.
            .or_else(|| selectable.first().cloned());
    }

    /// Collapse the selection back to one row (plain Up/Down/Home/End).
    pub fn collapse_to(&mut self, path: &Path, selectable: &[PathBuf]) {
        self.select_single(path, selectable);
    }

    /// Clear everything (navigation into another folder).
    pub fn clear(&mut self) {
        self.selected.clear();
        self.anchor = None;
        self.primary = None;
    }

    /// Prune vanished paths after a refresh, keeping still-present
    /// selections. The anchor falls back to the primary (or vanishes with
    /// the selection) when its row is gone, and the primary falls back to
    /// the last surviving row.
    pub fn retain_present(&mut self, present: &[PathBuf]) {
        self.selected.retain(|p| present.iter().any(|q| q == p));
        if let Some(primary) = &self.primary
            && !self.selected.contains(primary)
        {
            // Repair the primary deterministically from `present` order (the
            // last surviving row) — HashSet iteration order is arbitrary.
            self.primary = present
                .iter()
                .rev()
                .find(|q| self.selected.contains(*q))
                .cloned();
        }
        if let Some(anchor) = &self.anchor
            && !self.selected.contains(anchor)
        {
            self.anchor = self.primary.clone();
        }
    }

    /// Rewrite every selected, anchor and primary path from `from` to `to`
    /// after an internal rename or move, mirroring `history.rename_prefix`.
    /// Paths outside the moved subtree keep pointing where they did.
    pub fn rename_prefix(&mut self, from: &Path, to: &Path) {
        let rewrite = |p: &Path| -> PathBuf {
            match p.strip_prefix(from) {
                Ok(suffix) if suffix.as_os_str().is_empty() => to.to_path_buf(),
                Ok(suffix) => to.join(suffix),
                Err(_) => p.to_path_buf(),
            }
        };
        self.selected = self.selected.iter().map(|p| rewrite(p)).collect();
        self.anchor = self.anchor.as_ref().map(|p| rewrite(p));
        self.primary = self.primary.as_ref().map(|p| rewrite(p));
    }

    pub fn contains(&self, path: &Path) -> bool {
        self.selected.contains(path)
    }

    pub fn is_empty(&self) -> bool {
        self.selected.is_empty()
    }

    pub fn len(&self) -> usize {
        self.selected.len()
    }

    /// The row previews, opens and keyboard movement act on.
    pub fn primary(&self) -> Option<&Path> {
        self.primary.as_deref()
    }

    /// Selection in visual order along `selectable`, duplicates (Favorites
    /// vs workspace root render the same path twice) deduplicated.
    pub fn ordered_selected(&self, selectable: &[PathBuf]) -> Vec<PathBuf> {
        let mut seen = HashSet::new();
        selectable
            .iter()
            .filter(|s| self.selected.contains(*s))
            .filter(|s| seen.insert((*s).clone()))
            .cloned()
            .collect()
    }

    /// The whole selected set, sorted for determinism. Consumers that act
    /// on the selection beyond the visible listing — archive extraction
    /// over paginated listings (#414) — need the raw set, which
    /// [`Self::ordered_selected`] would filter down to the current rows.
    pub fn all_selected(&self) -> Vec<PathBuf> {
        let mut paths: Vec<PathBuf> = self.selected.iter().cloned().collect();
        paths.sort();
        paths
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths<const N: usize>(p: [&str; N]) -> Vec<PathBuf> {
        p.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn select_single_replaces_and_anchors() {
        let s = paths(["/d/a", "/d/b", "/d/c"]);
        let mut m = SelectionModel::default();
        m.select_single(&s[0], &s);
        assert!(m.contains(&s[0]));
        m.select_single(&s[2], &s);
        assert_eq!(m.ordered_selected(&s), vec![s[2].clone()]);
        assert_eq!(m.primary(), Some(s[2].as_path()));
        // Off-list rows are never selected.
        m.select_single(Path::new("/d/nope"), &s);
        assert_eq!(m.ordered_selected(&s), vec![s[2].clone()]);
    }

    #[test]
    fn toggle_adds_and_removes_without_moving_the_anchor() {
        let s = paths(["/d/a", "/d/b", "/d/c"]);
        let mut m = SelectionModel::default();
        m.select_single(&s[0], &s);
        m.toggle(&s[2], &s);
        assert_eq!(m.ordered_selected(&s), vec![s[0].clone(), s[2].clone()]);
        assert_eq!(m.primary(), Some(s[2].as_path()));
        // Toggle it back off: the primary falls to the last remaining row,
        // and the original anchor survives.
        m.toggle(&s[2], &s);
        assert_eq!(m.ordered_selected(&s), vec![s[0].clone()]);
        assert_eq!(m.primary(), Some(s[0].as_path()));
        // Deselect the last row: the selection empties and the anchor clears.
        m.toggle(&s[0], &s);
        assert!(m.is_empty());
        m.extend_to(&s[1], &s); // empty-anchor fallback, not a stale range
        assert_eq!(m.ordered_selected(&s), vec![s[1].clone()]);
    }

    #[test]
    fn extend_to_covers_forward_backward_and_reanchors_from_the_original() {
        let s = paths(["/d/a", "/d/b", "/d/c", "/d/d"]);
        let mut m = SelectionModel::default();
        m.select_single(&s[1], &s);
        // Forward.
        m.extend_to(&s[3], &s);
        assert_eq!(
            m.ordered_selected(&s),
            vec![s[1].clone(), s[2].clone(), s[3].clone()]
        );
        // Reverse below the original anchor: the range recomputes, not grows.
        m.extend_to(&s[0], &s);
        assert_eq!(m.ordered_selected(&s), vec![s[0].clone(), s[1].clone()]);
        // Shrink back onto the anchor.
        m.extend_to(&s[1], &s);
        assert_eq!(m.ordered_selected(&s), vec![s[1].clone()]);
    }

    #[test]
    fn extend_to_with_no_anchor_falls_back_to_single_select() {
        let s = paths(["/d/a", "/d/b"]);
        let mut m = SelectionModel::default();
        m.extend_to(&s[1], &s);
        assert_eq!(m.ordered_selected(&s), vec![s[1].clone()]);
        assert_eq!(m.primary(), Some(s[1].as_path()));
    }

    #[test]
    fn extend_step_walks_both_directions_and_clamps() {
        let s = paths(["/d/a", "/d/b", "/d/c"]);
        let mut m = SelectionModel::default();
        m.select_single(&s[0], &s);
        m.extend_step(1, &s);
        assert_eq!(m.ordered_selected(&s), vec![s[0].clone(), s[1].clone()]);
        m.extend_step(1, &s);
        assert_eq!(
            m.ordered_selected(&s),
            vec![s[0].clone(), s[1].clone(), s[2].clone()]
        );
        // Contract upward.
        m.extend_step(-2, &s);
        assert_eq!(m.ordered_selected(&s), vec![s[0].clone()]);
        // Clamp at the top edge.
        m.extend_step(-5, &s);
        assert_eq!(m.ordered_selected(&s), vec![s[0].clone()]);
        // Clamp at the bottom edge.
        m.extend_step(9, &s);
        assert_eq!(m.ordered_selected(&s), s.clone());
    }

    #[test]
    fn extend_step_with_no_primary_starts_at_the_first_row() {
        let s = paths(["/d/a", "/d/b", "/d/c"]);
        let mut m = SelectionModel::default();
        m.extend_step(1, &s);
        assert_eq!(m.ordered_selected(&s), vec![s[0].clone()]);
        let mut m = SelectionModel::default();
        m.extend_step(-1, &s);
        assert_eq!(m.ordered_selected(&s), vec![s[0].clone()]);
    }

    #[test]
    fn select_all_selects_every_selectable_entry() {
        let s = paths(["/d/a", "/d/b"]);
        let mut m = SelectionModel::default();
        m.select_all(&s);
        assert_eq!(m.ordered_selected(&s), s.clone());
        m.select_all(&[]);
        assert_eq!(m.ordered_selected(&s), s.clone());
    }

    #[test]
    fn clear_empties_everything() {
        let s = paths(["/d/a"]);
        let mut m = SelectionModel::default();
        m.select_single(&s[0], &s);
        m.clear();
        assert!(m.is_empty());
        assert_eq!(m.primary(), None);
    }

    #[test]
    fn retain_present_prunes_vanished_paths_and_keeps_survivors() {
        let s = paths(["/d/a", "/d/b", "/d/c"]);
        let mut m = SelectionModel::default();
        m.select_single(&s[0], &s);
        m.extend_to(&s[2], &s);
        let after = paths(["/d/a", "/d/c"]);
        m.retain_present(&after);
        assert_eq!(m.ordered_selected(&s), vec![s[0].clone(), s[2].clone()]);
        // All gone: nothing survives.
        m.retain_present(&[]);
        assert!(m.is_empty() && m.primary().is_none());
    }

    #[test]
    fn retain_present_reanchors_when_the_anchor_row_vanishes() {
        let s = paths(["/d/a", "/d/b", "/d/c", "/d/d"]);
        let mut m = SelectionModel::default();
        m.select_single(&s[0], &s);
        m.extend_to(&s[2], &s);
        // The anchor (/d/a) vanishes; /d/b survives.
        let after = paths(["/d/b", "/d/c", "/d/d"]);
        m.retain_present(&after);
        // A fresh extend still forms a sane range from the new anchor.
        m.extend_to(&s[3], &after);
        assert_eq!(m.ordered_selected(&after), vec![s[2].clone(), s[3].clone()]);
    }

    #[test]
    fn rename_prefix_remaps_selection_anchor_and_primary() {
        let s = paths(["/d/old/a", "/d/old/b", "/d/keep", "/d/newdir/a"]);
        let mut m = SelectionModel::default();
        m.select_single(&s[0], &s);
        m.toggle(&s[1], &s);
        m.toggle(&s[2], &s);
        m.rename_prefix(Path::new("/d/old"), Path::new("/d/new"));
        let after = paths(["/d/new/a", "/d/new/b", "/d/keep"]);
        assert_eq!(m.ordered_selected(&after), after.clone());
        assert_eq!(m.primary(), Some(after[2].as_path()));
        // The remapped anchor still works: extending to it collapses to it.
        m.extend_to(&after[0], &after);
        assert_eq!(m.ordered_selected(&after), vec![after[0].clone()]);
    }

    #[test]
    fn ordered_selected_dedups_duplicate_rows_in_visual_order() {
        // The same path rendered twice (Favorites vs workspace root) counts
        // once, in the position of its first appearance.
        let s = paths(["/d/dup", "/d/x", "/d/y"]);
        let mut m = SelectionModel::default();
        m.select_single(&s[2], &s);
        m.toggle(&s[0], &s);
        assert_eq!(m.ordered_selected(&s), vec![s[0].clone(), s[2].clone()]);
    }

    #[test]
    fn all_selected_survives_rows_outside_the_visible_listing() {
        // #414: archive listings paginate, so a selection built across
        // pages spans names the current page does not show; the raw set
        // (sorted for determinism) must survive where ordered_selected
        // would filter it away.
        let page1 = paths(["/d/a", "/d/b"]);
        let page2 = paths(["/d/off-page", "/d/other"]);
        let mut m = SelectionModel::default();
        m.select_single(&page1[0], &page1);
        // The user moved to the next page and ⌘-clicked there.
        m.toggle(&page2[0], &page2);
        assert_eq!(m.ordered_selected(&page2), vec![page2[0].clone()]);
        assert_eq!(
            m.all_selected(),
            vec![PathBuf::from("/d/a"), PathBuf::from("/d/off-page")]
        );
        m.clear();
        assert!(m.all_selected().is_empty());
    }
}
