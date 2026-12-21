use serde::{Deserialize, Serialize};

pub type Id = u64;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Pane {
    pub id: Id,
    pub tabs: Vec<Id>,
    pub active: Id,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub enum Layout {
    Leaf(Pane),
    Split {
        id: Id,
        vertical: bool,
        ratio: f32,
        first: Box<Layout>,
        second: Box<Layout>,
    },
}

impl Layout {
    pub fn single(id: Id, tab: Id) -> Self {
        Self::Leaf(Pane {
            id,
            tabs: vec![tab],
            active: tab,
        })
    }

    pub fn panes(&self) -> Vec<&Pane> {
        let mut result = Vec::new();
        self.collect(&mut result);
        result
    }

    fn collect<'a>(&'a self, panes: &mut Vec<&'a Pane>) {
        match self {
            Self::Leaf(pane) => panes.push(pane),
            Self::Split { first, second, .. } => {
                first.collect(panes);
                second.collect(panes);
            }
        }
    }

    pub fn pane(&self, id: Id) -> &Pane {
        self.panes()
            .into_iter()
            .find(|p| p.id == id)
            .expect("unknown pane")
    }

    fn node(&mut self, key: Id) -> Option<&mut Layout> {
        let id = match &*self {
            Self::Leaf(p) => p.id,
            Self::Split { id, .. } => *id,
        };
        if id == key {
            return Some(self);
        }
        match self {
            Self::Split { first, second, .. } => first.node(key).or_else(|| second.node(key)),
            _ => None,
        }
    }

    pub fn pane_mut(&mut self, id: Id) -> &mut Pane {
        let Some(Self::Leaf(p)) = self.node(id) else {
            panic!("unknown pane")
        };
        p
    }

    pub fn resize(&mut self, id: Id, fraction: f32) {
        if let Some(Self::Split { ratio, .. }) = self.node(id) {
            *ratio = fraction.clamp(0.1, 0.9);
        }
    }

    /// Snap one split's ratio back to the default exact 50/50, leaving all
    /// other splits untouched. `false` when the id is not a split or was
    /// already at one half.
    pub fn reset_ratio(&mut self, id: Id) -> bool {
        if let Some(Self::Split { ratio, .. }) = self.node(id) {
            let changed = (*ratio - 0.5).abs() > f32::EPSILON;
            *ratio = 0.5;
            changed
        } else {
            false
        }
    }

    pub fn split(&mut self, pane: Id, divider: Id, new: Layout, vertical: bool, before: bool) {
        let node = self.node(pane).expect("unknown pane");
        let old = std::mem::replace(node, Self::single(0, 0));
        let (a, b) = if before { (new, old) } else { (old, new) };
        *node = Self::Split {
            id: divider,
            vertical,
            ratio: 0.5,
            first: Box::new(a),
            second: Box::new(b),
        };
    }

    /// Remove one view. Empty subtrees collapse. Only the root can remain empty.
    pub fn remove(&mut self, tab: Id) -> bool {
        match self {
            Self::Leaf(p) => {
                if let Some(i) = p.tabs.iter().position(|t| *t == tab) {
                    p.tabs.remove(i);
                    if p.active == tab {
                        p.active = p.tabs.get(i).or(p.tabs.last()).copied().unwrap_or_default();
                    }
                }
                p.tabs.is_empty()
            }
            Self::Split { first, second, .. } => {
                let keep = if first.remove(tab) {
                    second
                } else if second.remove(tab) {
                    first
                } else {
                    return false;
                };
                *self = std::mem::replace(keep.as_mut(), Self::single(0, 0));
                false
            }
        }
    }

    pub fn move_tab(&mut self, tab: Id, dest: Id, before: Option<Id>) {
        if before == Some(tab) {
            return;
        }
        let dest_tabs = &self.pane(dest).tabs;
        let index = before
            .and_then(|id| dest_tabs.iter().position(|t| *t == id))
            .unwrap_or(dest_tabs.len());
        self.move_tab_clamped(tab, dest, index);
    }
}

impl Layout {
    /// Move `tab` into `dest` at the pre-clamped insertion index. Same-pane
    /// moves first strip the tab, then re-insert at the index (the index
    /// shifts down by one when the strip is before the tab's old slot).
    pub fn move_tab_clamped(&mut self, tab: Id, dest: Id, index: usize) {
        let old_pos = self.pane(dest).tabs.iter().position(|t| *t == tab);
        self.remove(tab);
        let p = self.pane_mut(dest);
        let mut i = index;
        if let Some(old) = old_pos
            && old < i
        {
            // The removed tab sat before the insertion slot in the same
            // pane: the slot shifts down by one.
            i = i.saturating_sub(1);
        }
        p.tabs.insert(i.min(p.tabs.len()), tab);
        p.active = tab;
    }
}

/// A screen direction for pane-neighbor lookup. `Left`/`Right` cross a
/// vertical split; `Up`/`Down` cross a horizontal one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

impl Layout {
    /// Every leaf of the tree, in reading order.
    fn leaf_count(&self) -> usize {
        match self {
            Self::Leaf(_) => 1,
            Self::Split { first, second, .. } => first.leaf_count() + second.leaf_count(),
        }
    }

    fn has_pane(&self, pane: Id) -> bool {
        self.panes().iter().any(|p| p.id == pane)
    }

    /// The first pane in reading order.
    fn entry(&self) -> Option<Id> {
        match self {
            Self::Leaf(p) => Some(p.id),
            Self::Split { first, .. } => first.entry(),
        }
    }

    /// The pane adjacent to `pane` in `direction`: climb to the nearest
    /// ancestor split oriented along the requested axis and take the
    /// adjacent subtree's entry pane. `None` when no such ancestor exists
    /// on that side — the layout's far edge — or the pane is unknown.
    pub fn neighbor(&self, pane: Id, direction: Direction) -> Option<Id> {
        match self {
            Self::Leaf(_) => None,
            Self::Split {
                vertical,
                first,
                second,
                ..
            } => {
                let axis_matches = match direction {
                    Direction::Left | Direction::Right => *vertical,
                    Direction::Up | Direction::Down => !*vertical,
                };
                let crosses_forward = matches!(direction, Direction::Right | Direction::Down);
                if first.has_pane(pane) {
                    first.neighbor(pane, direction).or_else(|| {
                        if axis_matches && crosses_forward {
                            second.entry()
                        } else {
                            None
                        }
                    })
                } else if second.has_pane(pane) {
                    second.neighbor(pane, direction).or_else(|| {
                        if axis_matches && !crosses_forward {
                            first.entry()
                        } else {
                            None
                        }
                    })
                } else {
                    None
                }
            }
        }
    }

    /// The next pane in reading order, wrapping past the last.
    pub fn cyclic_next(&self, pane: Id) -> Option<Id> {
        self.cyclic_step(pane, 1)
    }

    /// The previous pane in reading order, wrapping past the first.
    pub fn cyclic_previous(&self, pane: Id) -> Option<Id> {
        self.cyclic_step(pane, -1)
    }

    fn cyclic_step(&self, pane: Id, step: isize) -> Option<Id> {
        let panes = self.panes();
        let index = panes.iter().position(|p| p.id == pane)?;
        let count = panes.len() as isize;
        let next = ((index as isize + step).rem_euclid(count)) as usize;
        Some(panes[next].id)
    }

    /// Exchange the two child subtrees of `pane`'s parent split wholesale:
    /// each side keeps its internal splits, tabs, tab order and active tab.
    /// `false` when the pane has no parent split (single-pane window, or an
    /// unknown pane).
    pub fn swap_sibling(&mut self, pane: Id) -> bool {
        match self {
            Self::Leaf(_) => false,
            Self::Split { first, second, .. } => {
                let pane_leaf =
                    |layout: &Box<Layout>| matches!(**layout, Self::Leaf(ref p) if p.id == pane);
                if pane_leaf(first) || pane_leaf(second) {
                    std::mem::swap(first, second);
                    return true;
                }
                if first.has_pane(pane) {
                    first.swap_sibling(pane)
                } else if second.has_pane(pane) {
                    second.swap_sibling(pane)
                } else {
                    false
                }
            }
        }
    }

    /// Set every split's ratio to the share implied by its sides' leaf
    /// counts, so every pane ends with equal area. Idempotent.
    pub fn equalize(&mut self) {
        match self {
            Self::Leaf(_) => {}
            Self::Split {
                ratio,
                first,
                second,
                ..
            } => {
                let first_leaves = first.leaf_count() as f32;
                let second_leaves = second.leaf_count() as f32;
                *ratio = first_leaves / (first_leaves + second_leaves);
                first.equalize();
                second.equalize();
            }
        }
    }
}

/// Clamp a raw tab insertion slot (`0..=tab_count`) so pinned tabs stay in
/// `0..=pinned_count` and unpinned tabs stay in `pinned_count..=tab_count`.
pub fn clamp_tab_insertion_index(
    raw_index: usize,
    tab_count: usize,
    pinned_count: usize,
    dragged_pinned: bool,
) -> usize {
    let pinned_count = pinned_count.min(tab_count);
    if dragged_pinned {
        raw_index.min(pinned_count)
    } else {
        raw_index.clamp(pinned_count, tab_count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `(1, 2)` side by side, `2` split above `3`: reading order 1, 3, 2.
    ///
    /// ```text
    /// root(v): first=(1)      second=h(3,2)
    /// ```
    fn nested() -> Layout {
        let mut tree = Layout::single(1, 10);
        tree.split(1, 100, Layout::single(2, 20), true, false);
        tree.split(2, 101, Layout::single(3, 30), false, true);
        tree
    }

    #[test]
    fn directional_neighbor_crosses_both_orientations_at_the_nearest_ancestor() {
        let tree = nested();
        // Reading order [1, 3, 2]: pane 3 sits atop pane 2 in the right
        // column, which sits right of pane 1.
        // Right from 1 crosses the root vertical split into the column's
        // entry pane (3, top of the right column).
        assert_eq!(tree.neighbor(1, Direction::Right), Some(3));
        // Left from 3 climbs past its own horizontal split (wrong axis) to
        // the root vertical split and enters subtree 1.
        assert_eq!(tree.neighbor(3, Direction::Left), Some(1));
        // Left from 2 likewise reaches 1.
        assert_eq!(tree.neighbor(2, Direction::Left), Some(1));
        // Down from 3 crosses its own horizontal split; Up from 2 too.
        assert_eq!(tree.neighbor(3, Direction::Down), Some(2));
        assert_eq!(tree.neighbor(2, Direction::Up), Some(3));
        // 3 is already the column's top, 2 its bottom, and the column is
        // the rightmost subtree: those directions are far edges.
        assert_eq!(tree.neighbor(3, Direction::Up), None);
        assert_eq!(tree.neighbor(2, Direction::Down), None);
        assert_eq!(tree.neighbor(1, Direction::Left), None);
        assert_eq!(tree.neighbor(3, Direction::Right), None);
        assert_eq!(tree.neighbor(2, Direction::Right), None);
        // Single-pane layout: every direction is a far edge.
        let single = Layout::single(7, 70);
        assert_eq!(single.neighbor(7, Direction::Right), None);
        assert_eq!(single.neighbor(7, Direction::Up), None);
    }

    #[test]
    fn cyclic_order_wraps_both_ways_in_reading_order() {
        let tree = nested();
        assert_eq!(
            tree.panes().iter().map(|p| p.id).collect::<Vec<_>>(),
            [1, 3, 2]
        );
        assert_eq!(tree.cyclic_next(1), Some(3));
        assert_eq!(tree.cyclic_next(3), Some(2));
        assert_eq!(tree.cyclic_next(2), Some(1)); // wraps past the last
        assert_eq!(tree.cyclic_previous(1), Some(2)); // wraps past the first
        assert_eq!(tree.cyclic_previous(3), Some(1));
        assert_eq!(tree.cyclic_previous(2), Some(3));
        // A single pane cycles to itself.
        let single = Layout::single(7, 70);
        assert_eq!(single.cyclic_next(7), Some(7));
        assert_eq!(single.cyclic_previous(7), Some(7));
    }

    #[test]
    fn sibling_swap_exchanges_whole_subtrees_and_reports_no_sibling() {
        // Root: [1 | column(3 over 2)]; swapping 3 exchanges 3 and 2 inside
        // their own parent split, flipping the column to (2 over 3).
        let mut tree = nested();
        assert!(tree.swap_sibling(3));
        assert_eq!(
            tree.panes().iter().map(|p| p.id).collect::<Vec<_>>(),
            [1, 2, 3]
        );
        // Each side keeps its tabs and active tab.
        assert_eq!(tree.pane(2).tabs, [20]);
        assert_eq!(tree.pane(3).tabs, [30]);
        assert_eq!(tree.pane(2).active, 20);

        // Swapping 1 exchanges the leaf with the entire column at once —
        // the root split is 1's parent split.
        let mut tree = nested();
        assert!(tree.swap_sibling(1));
        assert_eq!(
            tree.panes().iter().map(|p| p.id).collect::<Vec<_>>(),
            [3, 2, 1]
        );
        // The column kept its internal shape through the swap.
        assert_eq!(tree.neighbor(2, Direction::Up), Some(3));

        // Single-pane and unknown panes have no sibling.
        let mut single = Layout::single(7, 70);
        assert!(!single.swap_sibling(7));
        let mut tree = nested();
        assert!(!tree.swap_sibling(99));
    }

    #[test]
    fn equalize_weights_by_leaf_counts_and_is_idempotent() {
        let mut tree = nested();
        tree.resize(100, 0.8);
        tree.resize(101, 0.7);
        tree.equalize();
        // Root: 1 leaf over 2 leaves -> one third.
        let root_ratio = match &tree {
            Layout::Split { id: 100, ratio, .. } => *ratio,
            _ => panic!("root split missing"),
        };
        assert!((root_ratio - 1.0 / 3.0).abs() < 1e-6);
        // The right column: 3 over 2 -> one half.
        let Some(Layout::Split { ratio, .. }) = tree.node(101) else {
            panic!("column split missing")
        };
        let column_ratio = *ratio;
        assert!((column_ratio - 0.5).abs() < 1e-6);
        // Idempotent: a second pass changes nothing.
        let before = tree.clone();
        tree.equalize();
        assert_eq!(tree, before);

        // A plain two-pane split lands at one half.
        let mut two = Layout::single(1, 10);
        two.split(1, 100, Layout::single(2, 20), true, false);
        two.resize(100, 0.9);
        two.equalize();
        assert!(matches!(&two, Layout::Split { ratio, .. } if (ratio - 0.5).abs() < 1e-6));

        // A single pane has nothing to equalize.
        let mut single = Layout::single(7, 70);
        single.equalize();
        assert!(matches!(single, Layout::Leaf(_)));
    }

    #[test]
    fn reset_ratio_snaps_only_the_target_split_to_exact_half() {
        // Double-clicking one divider snaps only that divider's split.
        let mut tree = nested();
        tree.resize(100, 0.8);
        tree.resize(101, 0.7);
        assert!(tree.reset_ratio(101));
        assert!(matches!(&tree, Layout::Split { id: 100, ratio, .. } if *ratio == 0.8));
        let Some(Layout::Split { id: 101, ratio, .. }) = tree.node(101) else {
            panic!("column split missing")
        };
        assert_eq!(*ratio, 0.5);

        // The leaf count weighting means the snapped split is exactly 0.5,
        // not a recomputed equalize share.
        let mut two = Layout::single(1, 10);
        two.split(1, 100, Layout::single(2, 20), true, false);
        two.resize(100, 0.9);
        assert!(two.reset_ratio(100));
        assert!(matches!(&two, Layout::Split { ratio, .. } if *ratio == 0.5));
        // Already at one half: no change reported.
        assert!(!two.reset_ratio(100));

        // Unknown id and leaf ids report nothing and change nothing.
        let mut tree = nested();
        tree.resize(100, 0.8);
        assert!(!tree.reset_ratio(99));
        assert!(!tree.reset_ratio(1));
        assert!(matches!(tree, Layout::Split { ratio, .. } if ratio == 0.8));
    }

    #[test]
    fn nested_reorder_and_collapse() {
        let mut tree = Layout::single(1, 10);
        tree.split(1, 4, Layout::single(2, 20), false, false);
        tree.split(2, 5, Layout::single(3, 30), true, true);
        assert_eq!(
            tree.panes().iter().map(|p| p.id).collect::<Vec<_>>(),
            [1, 3, 2]
        );
        tree.move_tab(10, 3, None);
        assert_eq!(tree.pane(3).tabs, [30, 10]);
        tree.move_tab(10, 3, Some(30));
        assert_eq!(tree.pane(3).tabs, [10, 30]);
        assert!(!tree.remove(10));
        assert_eq!(tree.pane(3).active, 30);
        assert!(!tree.remove(30));
        assert_eq!(tree, Layout::single(2, 20));
        assert!(tree.remove(20));
    }

    #[test]
    fn pinned_insertion_clamps_to_region_boundaries() {
        // Mixed pane: 2 pinned, 3 unpinned (total 5).
        assert_eq!(clamp_tab_insertion_index(0, 5, 2, true), 0);
        assert_eq!(clamp_tab_insertion_index(1, 5, 2, true), 1);
        assert_eq!(clamp_tab_insertion_index(2, 5, 2, true), 2);
        assert_eq!(clamp_tab_insertion_index(4, 5, 2, true), 2);

        assert_eq!(clamp_tab_insertion_index(0, 5, 2, false), 2);
        assert_eq!(clamp_tab_insertion_index(2, 5, 2, false), 2);
        assert_eq!(clamp_tab_insertion_index(3, 5, 2, false), 3);
        assert_eq!(clamp_tab_insertion_index(5, 5, 2, false), 5);
        assert_eq!(clamp_tab_insertion_index(9, 5, 2, false), 5);

        // Edge cases: all pinned, no pinned, empty.
        assert_eq!(clamp_tab_insertion_index(0, 3, 3, false), 3);
        assert_eq!(clamp_tab_insertion_index(2, 3, 0, true), 0);
        assert_eq!(clamp_tab_insertion_index(1, 0, 2, false), 0);
    }
}
