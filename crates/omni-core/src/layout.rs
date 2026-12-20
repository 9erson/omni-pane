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
        let p = self.pane_mut(dest);
        if p.tabs.contains(&tab) {
            p.tabs.retain(|id| *id != tab);
        } else {
            self.remove(tab);
        }
        let p = self.pane_mut(dest);
        let i = before
            .and_then(|id| p.tabs.iter().position(|t| *t == id))
            .unwrap_or(p.tabs.len());
        p.tabs.insert(i, tab);
        p.active = tab;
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
