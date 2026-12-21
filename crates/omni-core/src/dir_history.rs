//! Pure directory-navigation history state machine for directory tabs (#278).
//!
//! Owns the active directory alongside the back and forward stacks. Every
//! navigation entry point — toolbar arrows, ⌘[ / ⌘], the Back/Forward
//! commands — reads and mutates this one model. GPUI-free so the whole
//! state machine is unit-testable in isolation.

use std::path::{Path, PathBuf};

/// Maximum entries kept per stack; pushing past the cap drops the oldest.
pub const HISTORY_CAP: usize = 50;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DirHistory {
    current: Option<PathBuf>,
    /// Most-recent-first: the last element is the single-step back target.
    back: Vec<PathBuf>,
    /// Next-first: the last element is the single-step forward target.
    forward: Vec<PathBuf>,
}

/// Outcome of a guarded single-step traversal (#282): a move to an existing
/// folder, an all-stale stack (carrying the last pruned path for error
/// reporting), or nothing to traverse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardedStep {
    Moved(PathBuf),
    Stale(PathBuf),
    Empty,
}

impl DirHistory {
    pub fn new(current: Option<PathBuf>) -> Self {
        Self {
            current,
            back: Vec::new(),
            forward: Vec::new(),
        }
    }

    pub fn current(&self) -> Option<&Path> {
        self.current.as_deref()
    }

    pub fn set_current(&mut self, current: Option<PathBuf>) {
        self.current = current;
    }

    pub fn can_go_back(&self) -> bool {
        !self.back.is_empty()
    }

    pub fn can_go_forward(&self) -> bool {
        !self.forward.is_empty()
    }

    /// Back entries, most-recent-first (as the spec orders them).
    pub fn back_entries(&self) -> Vec<PathBuf> {
        self.back.iter().rev().cloned().collect()
    }

    /// Forward entries, nearest-first.
    pub fn forward_entries(&self) -> Vec<PathBuf> {
        self.forward.iter().rev().cloned().collect()
    }

    pub fn peek_back(&self) -> Option<&Path> {
        self.back.last().map(|p| p.as_path())
    }

    pub fn peek_forward(&self) -> Option<&Path> {
        self.forward.last().map(|p| p.as_path())
    }

    /// Record a visit to `path`. Same-path navigation is a no-op returning
    /// `false`; otherwise the prior current lands on the back stack and any
    /// forward history is cleared. Returns `true` when navigation happened.
    pub fn visit(&mut self, path: PathBuf) -> bool {
        if self.current.as_deref() == Some(path.as_path()) {
            return false;
        }
        Self::push_capped(&mut self.back, self.current.replace(path));
        self.forward.clear();
        true
    }

    /// Single-step back; `None` on an empty stack.
    pub fn go_back(&mut self) -> Option<PathBuf> {
        self.jump_back(0)
    }

    /// Single-step forward; `None` on an empty stack.
    pub fn go_forward(&mut self) -> Option<PathBuf> {
        self.jump_forward(0)
    }

    /// Jump back `offset` steps (0 = single-step). Pops `offset + 1` entries
    /// from back: the last popped becomes current, the prior current plus each
    /// skipped intermediate land on forward in chronological order. Out-of-
    /// bounds offsets are safe no-ops returning `None`.
    pub fn jump_back(&mut self, offset: usize) -> Option<PathBuf> {
        if offset >= self.back.len() {
            return None;
        }
        let prior = self.current.take();
        let mut skipped = Vec::new();
        let mut target = None;
        for _ in 0..=offset {
            if let Some(t) = target.take() {
                skipped.push(t);
            }
            target = self.back.pop();
        }
        let target = target?;
        Self::push_capped(&mut self.forward, prior);
        for p in skipped {
            Self::push_capped(&mut self.forward, Some(p));
        }
        self.current = Some(target.clone());
        Some(target)
    }

    /// Jump forward `offset` steps (0 = single-step); symmetric to
    /// [`DirHistory::jump_back`].
    pub fn jump_forward(&mut self, offset: usize) -> Option<PathBuf> {
        if offset >= self.forward.len() {
            return None;
        }
        let prior = self.current.take();
        let mut skipped = Vec::new();
        let mut target = None;
        for _ in 0..=offset {
            if let Some(t) = target.take() {
                skipped.push(t);
            }
            target = self.forward.pop();
        }
        let target = target?;
        Self::push_capped(&mut self.back, prior);
        for p in skipped {
            Self::push_capped(&mut self.back, Some(p));
        }
        self.current = Some(target.clone());
        Some(target)
    }

    /// Prefix-rewrite matching paths in `current`, back and forward after an
    /// in-app folder rename/move from `from` to `to`.
    pub fn rename_prefix(&mut self, from: &Path, to: &Path) {
        if let Some(cur) = &mut self.current
            && let Ok(suffix) = cur.strip_prefix(from)
        {
            *cur = to.join(suffix);
        }
        for p in self.back.iter_mut().chain(&mut self.forward) {
            if let Ok(suffix) = p.strip_prefix(from) {
                *p = to.join(suffix);
            }
        }
    }

    /// Single-step back, skipping (pruning) entries `exists` rejects (#282).
    /// The current folder is never touched by skipped entries; surviving
    /// stack entries keep their order.
    pub fn guarded_back(&mut self, exists: impl Fn(&Path) -> bool) -> GuardedStep {
        self.guarded_step(false, exists)
    }

    /// Single-step forward, symmetric to [`DirHistory::guarded_back`].
    pub fn guarded_forward(&mut self, exists: impl Fn(&Path) -> bool) -> GuardedStep {
        self.guarded_step(true, exists)
    }

    fn guarded_step(&mut self, forward: bool, exists: impl Fn(&Path) -> bool) -> GuardedStep {
        let mut last_stale = None;
        loop {
            let next = if forward {
                self.peek_forward()
            } else {
                self.peek_back()
            }
            .map(Path::to_path_buf);
            let Some(next) = next else { break };
            if exists(&next) {
                let landed = if forward {
                    self.go_forward()
                } else {
                    self.go_back()
                };
                return landed.map_or(GuardedStep::Empty, GuardedStep::Moved);
            }
            self.prune(&next);
            last_stale = Some(next);
        }
        match last_stale {
            Some(p) => GuardedStep::Stale(p),
            None => GuardedStep::Empty,
        }
    }

    /// Remove a stale entry (e.g. a deleted folder) from wherever it appears,
    /// leaving remaining entries and current untouched. Returns `true` when
    /// something was removed.
    pub fn prune(&mut self, path: &Path) -> bool {
        let mut removed = false;
        self.back.retain(|p| {
            if p == path {
                removed = true;
                false
            } else {
                true
            }
        });
        self.forward.retain(|p| {
            if p == path {
                removed = true;
                false
            } else {
                true
            }
        });
        if self.current.as_deref() == Some(path) {
            self.current = None;
            removed = true;
        }
        removed
    }

    fn push_capped(stack: &mut Vec<PathBuf>, path: Option<PathBuf>) {
        let Some(path) = path else { return };
        stack.push(path);
        if stack.len() > HISTORY_CAP {
            stack.remove(0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hist(visits: &[&str]) -> DirHistory {
        let mut h = DirHistory::new(None);
        for v in visits {
            h.visit(PathBuf::from(v));
        }
        h
    }

    #[test]
    fn empty_stacks_report_no_back_or_forward() {
        let mut h = DirHistory::new(Some(PathBuf::from("/a")));
        assert!(!h.can_go_back());
        assert!(!h.can_go_forward());
        assert_eq!(h.go_back(), None);
        assert_eq!(h.go_forward(), None);
        assert_eq!(h.jump_back(3), None);
        assert_eq!(h.jump_forward(3), None);
    }

    #[test]
    fn linear_navigation_builds_most_recent_first_back_stack() {
        let h = hist(&["/a", "/b", "/c", "/d"]);
        assert_eq!(h.back_entries(), ["/c", "/b", "/a"].map(PathBuf::from));
        assert!(h.forward.is_empty());
        assert_eq!(h.current(), Some(Path::new("/d")));
    }

    #[test]
    fn duplicate_visit_is_a_no_op() {
        let mut h = hist(&["/a", "/b"]);
        assert!(!h.visit(PathBuf::from("/b")));
        assert_eq!(h.back_entries().len(), 1);
    }

    #[test]
    fn visiting_new_folder_after_back_clears_forward() {
        let mut h = hist(&["/a", "/b", "/c"]);
        h.go_back();
        assert!(h.can_go_forward());
        assert!(h.visit(PathBuf::from("/x")));
        assert!(!h.can_go_forward());
        assert_eq!(h.back_entries(), ["/b", "/a"].map(PathBuf::from));
    }

    #[test]
    fn single_step_back_then_forward_round_trips() {
        let mut h = hist(&["/a", "/b"]);
        assert_eq!(h.go_back(), Some(PathBuf::from("/a")));
        assert_eq!(h.current(), Some(Path::new("/a")));
        assert_eq!(h.forward_entries(), ["/b"].map(PathBuf::from));
        assert_eq!(h.go_forward(), Some(PathBuf::from("/b")));
        assert_eq!(h.current(), Some(Path::new("/b")));
        assert_eq!(h.back_entries(), ["/a"].map(PathBuf::from));
    }

    #[test]
    fn jump_back_pushes_prior_current_and_skipped_intermediates_in_order() {
        let mut h = hist(&["/a", "/b", "/c", "/d"]);
        // offset 1 pops two entries: the skipped intermediate (/c) and the
        // target (/b), which becomes current.
        assert_eq!(h.jump_back(1), Some(PathBuf::from("/b")));
        assert_eq!(h.current(), Some(Path::new("/b")));
        // Prior current first, then the skipped intermediate.
        assert_eq!(h.forward_entries(), ["/c", "/d"].map(PathBuf::from));
        assert_eq!(h.back_entries(), ["/a"].map(PathBuf::from));
    }

    #[test]
    fn jump_forward_is_symmetric_to_jump_back() {
        let mut h = hist(&["/a", "/b", "/c", "/d"]);
        h.jump_back(1);
        assert_eq!(h.jump_forward(1), Some(PathBuf::from("/d")));
        assert_eq!(h.current(), Some(Path::new("/d")));
        // Prior current (/b) then the skipped intermediate (/c).
        assert_eq!(h.back_entries(), ["/c", "/b", "/a"].map(PathBuf::from));
    }

    #[test]
    fn jump_offset_zero_matches_single_step() {
        let mut a = hist(&["/a", "/b"]);
        let mut b = a.clone();
        assert_eq!(a.go_back(), b.jump_back(0));
        assert_eq!(a.forward, b.forward);
    }

    #[test]
    fn out_of_bounds_jumps_are_safe_no_ops() {
        let mut h = hist(&["/a", "/b", "/c"]);
        assert_eq!(h.jump_back(3), None);
        assert_eq!(h.jump_forward(1), None);
        assert_eq!(h.current(), Some(Path::new("/c")));
        assert_eq!(h.back_entries(), ["/b", "/a"].map(PathBuf::from));
    }

    #[test]
    fn stacks_cap_at_fifty_entries_dropping_the_oldest() {
        let mut h = DirHistory::new(Some(PathBuf::from("/root")));
        for i in 0..60 {
            h.visit(PathBuf::from(format!("/root/d{i}")));
        }
        assert_eq!(h.back.len(), HISTORY_CAP);
        assert_eq!(h.back_entries()[0], PathBuf::from("/root/d58"));
        assert_eq!(h.back_entries()[HISTORY_CAP - 1], PathBuf::from("/root/d9"));

        // Forward side keeps the newest 50 in relative order after rewinds.
        for _ in 0..55 {
            h.go_back();
        }
        assert_eq!(h.forward_entries().len(), HISTORY_CAP);
        assert_eq!(h.forward_entries()[0], PathBuf::from("/root/d10"));
        assert_eq!(
            h.forward_entries()[HISTORY_CAP - 1],
            PathBuf::from("/root/d59")
        );
    }

    #[test]
    fn rename_prefix_rewrites_current_and_stacks() {
        let mut h = hist(&["/old/a", "/old/a/sub", "/other"]);
        h.go_back();
        h.rename_prefix(Path::new("/old"), Path::new("/new"));
        assert_eq!(h.current(), Some(Path::new("/new/a/sub")));
        assert_eq!(h.forward_entries(), ["/other"].map(PathBuf::from));
        assert_eq!(h.back_entries(), ["/new/a"].map(PathBuf::from));
    }

    #[test]
    fn rename_prefix_leaves_unrelated_paths_alone() {
        let mut h = hist(&["/old/a", "/x/y"]);
        h.go_back();
        h.rename_prefix(Path::new("/nomatch"), Path::new("/z"));
        assert_eq!(h.current(), Some(Path::new("/old/a")));
        assert_eq!(h.forward_entries(), ["/x/y"].map(PathBuf::from));
    }

    #[test]
    fn prune_removes_only_the_missing_entry() {
        let mut h = hist(&["/a", "/gone", "/b"]);
        h.go_back();
        h.go_back();
        // current = /a, forward = [/b, /gone], back = [].
        assert!(h.prune(Path::new("/gone")));
        assert_eq!(h.current(), Some(Path::new("/a")));
        assert_eq!(h.forward_entries(), ["/b"].map(PathBuf::from));
        assert!(h.back.is_empty());
        assert!(!h.prune(Path::new("/never-there")));
    }

    fn exists_in<'s>(set: &'s [&'s str]) -> impl Fn(&Path) -> bool + 's {
        move |p: &Path| set.iter().any(|s| Path::new(s) == p)
    }

    #[test]
    fn guarded_back_lands_on_existing_target() {
        let mut h = hist(&["/a", "/b"]);
        assert_eq!(
            h.guarded_back(exists_in(&["/a"])),
            GuardedStep::Moved(PathBuf::from("/a"))
        );
        assert_eq!(h.current(), Some(Path::new("/a")));
        assert_eq!(h.forward_entries(), ["/b"].map(PathBuf::from));
    }

    #[test]
    fn guarded_forward_reports_empty_without_history() {
        let mut h = DirHistory::new(Some(PathBuf::from("/a")));
        assert_eq!(h.guarded_back(exists_in(&[])), GuardedStep::Empty);
        assert_eq!(h.guarded_forward(exists_in(&[])), GuardedStep::Empty);
        assert_eq!(h.current(), Some(Path::new("/a")));
    }

    #[test]
    fn guarded_back_skips_stale_entries_and_preserves_order() {
        // current /d, back (most-recent-first) [/a, /b, /gone1, /gone2].
        let mut h = hist(&["/a", "/b", "/gone1", "/gone2", "/d"]);
        assert_eq!(
            h.guarded_back(exists_in(&["/a", "/b"])),
            GuardedStep::Moved(PathBuf::from("/b"))
        );
        assert_eq!(h.current(), Some(Path::new("/b")));
        assert_eq!(h.forward_entries(), ["/d"].map(PathBuf::from));
        assert_eq!(
            h.back_entries(),
            ["/a"].map(PathBuf::from),
            "survivors keep their order"
        );
        assert_eq!(
            h.guarded_back(exists_in(&["/a"])),
            GuardedStep::Moved(PathBuf::from("/a"))
        );
    }

    #[test]
    fn guarded_step_reports_last_stale_path_when_all_entries_are_gone() {
        let mut h = hist(&["/a", "/gone1", "/gone2"]);
        h.go_back();
        // current /gone1, forward (nearest-first) [/gone2].
        assert_eq!(
            h.guarded_forward(exists_in(&["/a"])),
            GuardedStep::Stale(PathBuf::from("/gone2"))
        );
        // Current untouched, stale entries pruned, nothing left to traverse.
        assert_eq!(h.current(), Some(Path::new("/gone1")));
        assert!(h.forward.is_empty());
        assert_eq!(h.guarded_forward(exists_in(&["/a"])), GuardedStep::Empty);
    }

    #[test]
    fn guarded_forward_lands_on_existing_target_after_stale_head() {
        let mut h = hist(&["/a", "/gone", "/b"]);
        h.go_back();
        assert_eq!(
            h.guarded_forward(exists_in(&["/b"])),
            GuardedStep::Moved(PathBuf::from("/b"))
        );
        assert_eq!(h.current(), Some(Path::new("/b")));
    }
}
