//! Pure, GPUI-free rules governing when embedded native browser views may
//! stay visible, plus a balanced counter for workspace-registered controlled
//! popovers. Shared by every platform: macOS hides browsers beneath native
//! AppKit popups the same way non-macOS hides them beneath controlled
//! popovers, so both consult the same predicate.

/// A balanced open/close counter for controlled popovers. Opening
/// increments; closing decrements toward zero and saturates there — repeated
/// closes can never underflow, so a stray dismissal can never strand the
/// counter negative (which would permanently hide browsers).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PopoverCounter {
    open: usize,
}

impl PopoverCounter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a popover opening; returns the new open count.
    pub fn open(&mut self) -> usize {
        self.open += 1;
        self.open
    }

    /// Register a popover closing; saturates at zero. Returns the new count.
    pub fn close(&mut self) -> usize {
        self.open = self.open.saturating_sub(1);
        self.open
    }

    pub fn open_count(&self) -> usize {
        self.open
    }

    pub fn has_open(&self) -> bool {
        self.open > 0
    }
}

/// Whether an embedded browser view occupying the pane body may stay visible
/// right now: no workspace overlay is open, no tab/pane drag is in flight,
/// and no controlled popover is registered open. Any of those renders
/// GPU-drawn chrome above the native view, which would otherwise cover it.
pub fn browser_visible(overlay_open: bool, drag_active: bool, open_popovers: usize) -> bool {
    !overlay_open && !drag_active && open_popovers == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_visible_without_obstructions() {
        assert!(browser_visible(false, false, 0));
    }

    #[test]
    fn overlay_hides_browser() {
        assert!(!browser_visible(true, false, 0));
    }

    #[test]
    fn drag_hides_browser() {
        assert!(!browser_visible(false, true, 0));
    }

    #[test]
    fn open_popover_hides_browser() {
        assert!(!browser_visible(false, false, 1));
    }

    #[test]
    fn any_combination_of_obstructions_hides_browser() {
        assert!(!browser_visible(true, true, 2));
    }

    #[test]
    fn counter_opens_and_closes_in_balance() {
        let mut counter = PopoverCounter::new();
        assert_eq!(counter.open(), 1);
        assert!(counter.has_open());
        assert_eq!(counter.open(), 2);
        assert_eq!(counter.close(), 1);
        assert_eq!(counter.close(), 0);
        assert!(!counter.has_open());
    }

    #[test]
    fn counter_does_not_underflow_on_repeated_closes() {
        let mut counter = PopoverCounter::new();
        for _ in 0..5 {
            counter.close();
        }
        assert_eq!(counter.open_count(), 0);
    }

    #[test]
    fn counter_survives_nested_and_stray_cycles() {
        // Nested opens (popover spawning a sub-popover) then an extra stray
        // close must still land back at zero, keeping browsers visible.
        let mut counter = PopoverCounter::new();
        counter.open();
        counter.open();
        counter.close();
        counter.close();
        counter.close(); // stray
        assert_eq!(counter.open_count(), 0);
        assert!(browser_visible(false, false, counter.open_count()));
    }

    #[test]
    fn counter_starts_empty() {
        let counter = PopoverCounter::new();
        assert_eq!(counter.open_count(), 0);
        assert!(!counter.has_open());
    }
}
