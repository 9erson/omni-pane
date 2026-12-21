//! Sublime-style dirty-dot close slot state machine (#286).
//!
//! Pure and GPUI-free: maps a tab's dirty flag and hover state to what the
//! fixed close slot at the tab's right edge should show. The renderer in
//! omni-pane consumes [`CloseSlotState`] and stays declarative — hover is
//! expressed with GPUI group-hover visibility, not stored state.

/// What the fixed right-edge slot of a pane tab should currently show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseSlotState {
    /// Clean, unhovered tab: no indicator.
    Hidden,
    /// Clean, hovered tab (or dirty, hovered tab): close affordance.
    Close,
    /// Dirty, unhovered tab: muted dirty dot, persistent.
    DirtyDot,
}

/// Resolve the close slot for a tab with the given dirty and hover state.
pub fn close_slot_state(dirty: bool, hovered: bool) -> CloseSlotState {
    match (dirty, hovered) {
        (false, false) => CloseSlotState::Hidden,
        (true, false) => CloseSlotState::DirtyDot,
        (_, true) => CloseSlotState::Close,
    }
}

#[cfg(test)]
mod tests {
    use super::{CloseSlotState, close_slot_state};

    #[test]
    fn clean_unhovered_hides_the_slot() {
        assert_eq!(close_slot_state(false, false), CloseSlotState::Hidden);
    }

    #[test]
    fn hovering_a_clean_tab_reveals_the_close_affordance() {
        assert_eq!(close_slot_state(false, true), CloseSlotState::Close);
    }

    #[test]
    fn dirty_unhovered_shows_the_persistent_muted_dot() {
        assert_eq!(close_slot_state(true, false), CloseSlotState::DirtyDot);
    }

    #[test]
    fn hovering_a_dirty_tab_morphs_the_dot_into_the_close_affordance() {
        assert_eq!(close_slot_state(true, true), CloseSlotState::Close);
    }
}
