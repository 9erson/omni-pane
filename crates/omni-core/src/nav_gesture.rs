//! GPUI-free press-and-hold / secondary-click gesture state machine for the
//! directory-tab navigation arrows (#281, parent spec #243).
//!
//! A press on an enabled Back/Forward arrow starts a hold with a
//! generation token. Holding past [`HOLD_THRESHOLD_MS`] expires the hold:
//! the host opens the arrow's history menu and the hold becomes
//! *menu-consumed*, so the eventual release must not navigate. Releasing
//! before the threshold is a single step. Pointer leave, window blur, a
//! drop outside the arrow and a secondary click (right button or
//! Control-left) all cancel an in-flight hold. Opening one arrow's history
//! menu cancels the opposite arrow's hold, and presses on disabled arrows
//! are inert. No GPUI or window types here; the host layer only executes
//! the returned [`NavGestureAction`]s.

/// Which navigation arrow the gesture targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavArrow {
    Back,
    Forward,
}

/// Press-and-hold threshold before a press becomes a history-menu hold.
pub const HOLD_THRESHOLD_MS: u64 = 350;

/// What the host should do in response to one gesture event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavGestureAction {
    /// Nothing observable: stay put.
    None,
    /// Early release inside the threshold: single-step that arrow.
    Step { arrow: NavArrow, generation: u64 },
    /// Hold expired: open the arrow's history menu. The hold is now
    /// menu-consumed; its release must not navigate.
    OpenHistoryMenu { arrow: NavArrow, generation: u64 },
}

#[derive(Debug)]
struct ActiveHold {
    arrow: NavArrow,
    generation: u64,
    pressed_at_ms: u64,
    /// Set once the hold expired and the menu was handed off; the release
    /// is then menu-consumed and must not navigate.
    expired: bool,
}

/// The gesture state machine. Monotonic milliseconds come from the host.
#[derive(Debug, Default)]
pub struct NavGestureState {
    active: Option<ActiveHold>,
    next_generation: u64,
}

impl NavGestureState {
    /// A fresh, idle machine.
    pub fn new() -> Self {
        Self::default()
    }

    /// A press on an enabled `arrow`. A press while another hold is
    /// active cancels it first (mutual exclusion) — one pointer, one hold.
    pub fn press(&mut self, arrow: NavArrow, now_ms: u64) {
        // Mutual exclusion: one pointer, one hold. The displaced hold is
        // dropped silently — the caller already sees the new press.
        self.active.take();
        let generation = self.next_generation;
        self.next_generation += 1;
        self.active = Some(ActiveHold {
            arrow,
            generation,
            pressed_at_ms: now_ms,
            expired: false,
        });
    }

    /// A release of the pressed button. Early release steps once; a
    /// release after expiry is menu-consumed and does nothing.
    pub fn release(&mut self, now_ms: u64) -> NavGestureAction {
        let Some(hold) = self.active.take() else {
            return NavGestureAction::None;
        };
        if hold.expired {
            return NavGestureAction::None;
        }
        if now_ms.saturating_sub(hold.pressed_at_ms) >= HOLD_THRESHOLD_MS {
            // Crossed the threshold between the expiry timer firing and
            // the release: treat exactly like an expired hold.
            return NavGestureAction::None;
        }
        NavGestureAction::Step {
            arrow: hold.arrow,
            generation: hold.generation,
        }
    }

    /// The hold timer fired. Past the threshold the hold expires: the host
    /// must open the arrow's history menu and the hold becomes
    /// menu-consumed. Before the threshold nothing happens yet.
    pub fn expire(&mut self, now_ms: u64) -> NavGestureAction {
        let Some(hold) = self.active.as_mut() else {
            return NavGestureAction::None;
        };
        if hold.expired || now_ms.saturating_sub(hold.pressed_at_ms) < HOLD_THRESHOLD_MS {
            return NavGestureAction::None;
        }
        hold.expired = true;
        NavGestureAction::OpenHistoryMenu {
            arrow: hold.arrow,
            generation: hold.generation,
        }
    }

    /// Pointer left the arrow, the window lost focus, or the press dropped
    /// elsewhere: cancel any in-flight hold.
    pub fn cancel(&mut self) {
        self.active = None;
    }

    /// A secondary click (right button or Control-left) landed: cancels an
    /// in-flight hold exactly like [`Self::cancel`].
    pub fn secondary_click(&mut self) {
        self.cancel();
    }

    /// The host opened one arrow's history menu. Cancels any in-flight
    /// hold on the *opposite* arrow and clears a same-arrow expired hold
    /// so its late release is inert.
    pub fn menu_opened(&mut self, arrow: NavArrow) {
        if self
            .active
            .as_ref()
            .is_some_and(|hold| hold.arrow != arrow || hold.expired)
        {
            self.active = None;
        }
    }

    /// Whether a hold is currently in flight (test/inspection aid).
    pub fn is_holding(&self) -> bool {
        self.active.is_some()
    }

    /// The active hold's generation token, if any. The host matches its
    /// expiry timer against this so a stale timer cannot open a menu for a
    /// hold that has since been replaced or cancelled.
    pub fn active_generation(&self) -> Option<u64> {
        self.active.as_ref().map(|hold| hold.generation)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press_back(s: &mut NavGestureState, now: u64) {
        s.press(NavArrow::Back, now);
    }

    #[test]
    fn early_release_is_a_single_step() {
        let mut s = NavGestureState::new();
        press_back(&mut s, 100);
        assert_eq!(
            s.release(100 + HOLD_THRESHOLD_MS - 1),
            NavGestureAction::Step {
                arrow: NavArrow::Back,
                generation: 0
            }
        );
        assert!(!s.is_holding());
    }

    #[test]
    fn release_exactly_at_threshold_after_missed_expiry_is_not_a_step() {
        // The expiry timer was dropped; the release lands exactly on the
        // threshold, which counts as expired, so no navigation happens.
        let mut s = NavGestureState::new();
        press_back(&mut s, 0);
        assert_eq!(s.release(HOLD_THRESHOLD_MS), NavGestureAction::None);
    }

    #[test]
    fn hold_expiry_opens_history_menu_and_release_is_menu_consumed() {
        let mut s = NavGestureState::new();
        press_back(&mut s, 500);
        let expiry = s.expire(500 + HOLD_THRESHOLD_MS);
        assert_eq!(
            expiry,
            NavGestureAction::OpenHistoryMenu {
                arrow: NavArrow::Back,
                generation: 0
            }
        );
        // The release after the menu opened must not navigate.
        assert_eq!(
            s.release(500 + HOLD_THRESHOLD_MS + 50),
            NavGestureAction::None
        );
        assert!(!s.is_holding(), "expired hold clears on release");
    }

    #[test]
    fn expiry_before_threshold_does_not_open_the_menu() {
        let mut s = NavGestureState::new();
        press_back(&mut s, 0);
        assert_eq!(s.expire(HOLD_THRESHOLD_MS - 1), NavGestureAction::None);
        // And the release still steps, because nothing consumed the hold.
        assert!(matches!(
            s.release(HOLD_THRESHOLD_MS - 1),
            NavGestureAction::Step { .. }
        ));
    }

    #[test]
    fn release_without_an_active_hold_is_a_noop() {
        let mut s = NavGestureState::new();
        assert_eq!(s.release(0), NavGestureAction::None);
    }

    #[test]
    fn pointer_leave_cancels_the_hold_and_the_release_is_inert() {
        let mut s = NavGestureState::new();
        press_back(&mut s, 0);
        s.cancel();
        assert!(!s.is_holding());
        assert_eq!(s.release(500), NavGestureAction::None);
        assert_eq!(s.expire(5000), NavGestureAction::None);
    }

    #[test]
    fn secondary_click_cancels_the_hold() {
        let mut s = NavGestureState::new();
        press_back(&mut s, 0);
        s.secondary_click();
        assert_eq!(s.release(100), NavGestureAction::None);
    }

    #[test]
    fn cancel_with_no_hold_is_a_noop() {
        let mut s = NavGestureState::new();
        s.cancel();
        press_back(&mut s, 0);
        s.cancel();
        s.cancel();
    }

    #[test]
    fn pressing_the_opposite_arrow_cancels_the_first_hold() {
        let mut s = NavGestureState::new();
        press_back(&mut s, 0);
        s.press(NavArrow::Forward, 50);
        // The Back hold is gone; the only live hold is the Forward one
        // with a fresh generation, so its release steps Forward.
        assert_eq!(
            s.release(60),
            NavGestureAction::Step {
                arrow: NavArrow::Forward,
                generation: 1
            }
        );
    }

    #[test]
    fn generations_advance_per_press_so_stale_timers_can_be_rejected() {
        let mut s = NavGestureState::new();
        press_back(&mut s, 0);
        s.cancel();
        press_back(&mut s, 10);
        s.cancel();
        press_back(&mut s, 20);
        assert_eq!(
            s.release(30),
            NavGestureAction::Step {
                arrow: NavArrow::Back,
                generation: 2
            }
        );
    }

    #[test]
    fn opening_a_menu_cancels_the_opposite_arrows_hold() {
        let mut s = NavGestureState::new();
        press_back(&mut s, 0);
        s.menu_opened(NavArrow::Forward);
        assert!(!s.is_holding());
        assert_eq!(s.release(5000), NavGestureAction::None);
    }

    #[test]
    fn opening_the_same_arrows_menu_leaves_an_unexpired_hold_alone() {
        let mut s = NavGestureState::new();
        press_back(&mut s, 0);
        s.menu_opened(NavArrow::Back);
        // The hold is still live: an early release still steps.
        assert!(matches!(s.release(100), NavGestureAction::Step { .. }));
    }

    #[test]
    fn opening_the_same_arrows_menu_clears_an_expired_hold() {
        let mut s = NavGestureState::new();
        press_back(&mut s, 0);
        assert!(matches!(
            s.expire(HOLD_THRESHOLD_MS),
            NavGestureAction::OpenHistoryMenu { .. }
        ));
        s.menu_opened(NavArrow::Back);
        assert!(!s.is_holding(), "the late release must be inert");
        assert_eq!(s.release(HOLD_THRESHOLD_MS + 10), NavGestureAction::None);
    }

    #[test]
    fn forward_arrow_symmetry() {
        let mut s = NavGestureState::new();
        s.press(NavArrow::Forward, 0);
        assert_eq!(
            s.expire(HOLD_THRESHOLD_MS),
            NavGestureAction::OpenHistoryMenu {
                arrow: NavArrow::Forward,
                generation: 0
            }
        );
        assert_eq!(s.release(HOLD_THRESHOLD_MS + 1), NavGestureAction::None);
    }
}
