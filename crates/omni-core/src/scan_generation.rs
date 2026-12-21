//! Scan-generation coordinator for flicker-free navigation (#276).
//!
//! Pure and GPUI-free: navigation stamps a monotonic scan generation and
//! marks a pending scroll intent instead of clearing rows; completions are
//! gated so out-of-order results from superseded generations are discarded
//! without mutating rows, selection, or scroll state, and the latest
//! generation's completion swaps rows atomically and consumes the pending
//! intent exactly once.

/// What a completed latest-generation scan does to scroll state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollIntent {
    /// A navigation completed: reset scroll to the top of the new listing.
    Top,
    /// A reveal completed: center on the revealed selection.
    CenterSelection,
    /// An ordinary refresh (watcher, operation, toggle): keep the current
    /// scroll position unless a selected row needs centering.
    Keep,
}

/// Decides which scan completions mutate visible state and which scroll
/// reset the navigation is owed. Rows themselves stay untouched here —
/// the caller swaps them only on [`ScanDecision::Apply`].
#[derive(Default)]
pub struct ScanCoordinator {
    next: u64,
    latest: u64,
    pending: Option<ScrollIntent>,
}

/// Outcome of reporting a scan completion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanDecision {
    /// A newer navigation superseded this scan: discard the result without
    /// touching rows, selection, or scroll state.
    Discard,
    /// This is the latest generation: swap rows and apply the returned
    /// scroll intent (the pending navigation reset, consumed exactly once).
    Apply(ScrollIntent),
}

impl ScanCoordinator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Stamp a new scan generation. `intent` becomes the pending scroll
    /// reset this navigation is owed (`Keep` for ordinary refreshes, which
    /// leave any prior pending reset in place).
    pub fn begin(&mut self, intent: ScrollIntent) -> u64 {
        self.next += 1;
        self.latest = self.next;
        if intent != ScrollIntent::Keep {
            self.pending = Some(intent);
        }
        self.latest
    }

    /// The generation of the most recent scan.
    pub fn generation(&self) -> u64 {
        self.latest
    }

    /// The reset still owed to a navigation that has not completed yet.
    pub fn pending(&self) -> Option<ScrollIntent> {
        self.pending
    }

    /// Report a completed scan. Only the latest generation applies; the
    /// pending intent is consumed exactly once, on that application.
    pub fn complete(&mut self, generation: u64) -> ScanDecision {
        if generation != self.latest {
            return ScanDecision::Discard;
        }
        match self.pending.take() {
            Some(intent) => ScanDecision::Apply(intent),
            None => ScanDecision::Apply(ScrollIntent::Keep),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn navigation_begin_keeps_pending_reset_until_completion() {
        let mut coord = ScanCoordinator::new();
        let g = coord.begin(ScrollIntent::Top);
        assert_eq!(g, 1);
        assert_eq!(coord.pending(), Some(ScrollIntent::Top));
        // Completing it applies and consumes the reset exactly once.
        assert_eq!(coord.complete(g), ScanDecision::Apply(ScrollIntent::Top));
        assert_eq!(coord.pending(), None);
        assert_eq!(
            coord.complete(g),
            ScanDecision::Apply(ScrollIntent::Keep),
            "the reset is consumed once, not replayed"
        );
    }

    #[test]
    fn generations_are_monotonic() {
        let mut coord = ScanCoordinator::new();
        assert_eq!(coord.begin(ScrollIntent::Top), 1);
        assert_eq!(coord.begin(ScrollIntent::Top), 2);
        assert_eq!(coord.begin(ScrollIntent::Keep), 3);
        assert_eq!(coord.generation(), 3);
    }

    #[test]
    fn out_of_order_completions_from_older_generations_are_discarded() {
        let mut coord = ScanCoordinator::new();
        let old = coord.begin(ScrollIntent::Top);
        let new = coord.begin(ScrollIntent::Top);
        assert_eq!(
            coord.complete(old),
            ScanDecision::Discard,
            "a superseded completion must not mutate rows or scroll state"
        );
        // The reset stays pending for the newer scan.
        assert_eq!(coord.pending(), Some(ScrollIntent::Top));
        assert_eq!(coord.complete(new), ScanDecision::Apply(ScrollIntent::Top));
    }

    #[test]
    fn pending_reset_rides_the_first_latest_generation_completion() {
        let mut coord = ScanCoordinator::new();
        let nav = coord.begin(ScrollIntent::Top);
        // An ordinary refresh of the (already-updated) current directory
        // supersedes the navigation scan and lands first: it carries the
        // still-owed reset, because it loaded the same directory.
        let watch = coord.begin(ScrollIntent::Keep);
        assert_eq!(coord.pending(), Some(ScrollIntent::Top));
        assert_eq!(coord.complete(nav), ScanDecision::Discard);
        assert_eq!(
            coord.complete(watch),
            ScanDecision::Apply(ScrollIntent::Top)
        );
        assert_eq!(coord.pending(), None);
        assert_eq!(
            coord.complete(watch),
            ScanDecision::Apply(ScrollIntent::Keep)
        );
    }

    #[test]
    fn reveal_navigation_pends_center_selection() {
        let mut coord = ScanCoordinator::new();
        let g = coord.begin(ScrollIntent::CenterSelection);
        assert_eq!(
            coord.complete(g),
            ScanDecision::Apply(ScrollIntent::CenterSelection)
        );
    }

    #[test]
    fn newer_navigation_overwrites_an_older_pending_reset() {
        let mut coord = ScanCoordinator::new();
        coord.begin(ScrollIntent::Top);
        let reveal = coord.begin(ScrollIntent::CenterSelection);
        assert_eq!(coord.pending(), Some(ScrollIntent::CenterSelection));
        assert_eq!(
            coord.complete(reveal),
            ScanDecision::Apply(ScrollIntent::CenterSelection)
        );
        assert_eq!(coord.pending(), None);
    }
}
