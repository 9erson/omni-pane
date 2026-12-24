//! Runtime-only Inspector target state: current inspected-path override,
//! pin toggle, and a small deduplicated most-recent-first history (#519).
//!
//! Pure, GPUI-free state machine — never persisted across relaunches.

use std::path::{Path, PathBuf};

/// Maximum number of recently inspected targets kept in window-runtime
/// history (mirrors the closed-tab stack's scale).
pub const HISTORY_CAP: usize = 8;

/// Window-runtime state for the Inspector's inspected-target override.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InspectorTargetState {
    current: Option<PathBuf>,
    pinned: bool,
    history: Vec<PathBuf>,
}

impl InspectorTargetState {
    /// The currently bound override path, if any.
    pub fn current(&self) -> Option<&Path> {
        self.current.as_deref()
    }

    /// Whether the current target is pinned against explorer-selection and
    /// tab-activation clears.
    pub fn is_pinned(&self) -> bool {
        self.pinned
    }

    /// Recently inspected targets, most-recent-first, deduplicated, capped at
    /// [`HISTORY_CAP`].
    pub fn history(&self) -> &[PathBuf] {
        &self.history
    }

    /// True when the compact target strip should render above the Inspector
    /// sections. Plain follow-the-active-tab (no override and no history)
    /// returns `false` so it gains zero extra chrome.
    pub fn has_chrome(&self) -> bool {
        self.current.is_some() || !self.history.is_empty()
    }

    /// Bind the Inspector to `path`, recording it at the front of history
    /// (deduplicated and capped at [`HISTORY_CAP`]).
    pub fn bind(&mut self, path: PathBuf) {
        self.history.retain(|existing| existing != &path);
        self.history.insert(0, path.clone());
        self.history.truncate(HISTORY_CAP);
        self.current = Some(path);
    }

    /// Toggle pin state when an override is active; returns the new pinned
    /// flag. Pinning with no active override is a no-op (`false`).
    pub fn toggle_pin(&mut self) -> bool {
        if self.current.is_none() {
            self.pinned = false;
            return false;
        }
        self.pinned = !self.pinned;
        self.pinned
    }

    /// Explicitly set pin state (ignored if no override is active).
    pub fn set_pinned(&mut self, pinned: bool) {
        self.pinned = pinned && self.current.is_some();
    }

    /// Called when the Explorer selection changes. Clears the override unless
    /// pinned. Returns `true` if the override was cleared.
    pub fn on_explorer_selection_changed(&mut self) -> bool {
        if self.pinned || self.current.is_none() {
            return false;
        }
        self.current = None;
        true
    }

    /// Called when another tab activates. Clears the override unless pinned.
    /// Returns `true` if the override was cleared.
    pub fn on_tab_activated(&mut self) -> bool {
        if self.pinned || self.current.is_none() {
            return false;
        }
        self.current = None;
        true
    }

    /// Return to follow-the-active-tab mode, releasing any pin while keeping
    /// the runtime history intact so the user can flip back.
    pub fn clear(&mut self) {
        self.current = None;
        self.pinned = false;
    }

    /// Resolve the effective inspected path: override wins over the active
    /// tab's path.
    pub fn resolve<'a>(&'a self, active_tab_path: Option<&'a Path>) -> Option<&'a Path> {
        self.current.as_deref().or(active_tab_path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_has_no_chrome_and_follows_active_tab() {
        let state = InspectorTargetState::default();
        assert!(!state.has_chrome());
        assert_eq!(state.current(), None);
        assert!(!state.is_pinned());
        assert!(state.history().is_empty());
        assert_eq!(
            state.resolve(Some(Path::new("/a.txt"))),
            Some(Path::new("/a.txt"))
        );
    }

    #[test]
    fn pin_suspends_selection_and_tab_clears_and_unpin_restores_ephemeral_behavior() {
        let mut state = InspectorTargetState::default();
        let target = PathBuf::from("/tmp/spec.md");
        state.bind(target.clone());
        assert!(state.has_chrome());
        assert_eq!(state.current(), Some(target.as_path()));

        // Pin suspends both clearing paths.
        assert!(state.toggle_pin());
        assert!(!state.on_explorer_selection_changed());
        assert!(!state.on_tab_activated());
        assert_eq!(state.current(), Some(target.as_path()));

        // Unpin restores ephemeral behavior.
        assert!(!state.toggle_pin());
        assert!(state.on_explorer_selection_changed());
        assert_eq!(state.current(), None);

        // Re-binding without pin clears on tab activation too.
        state.bind(target.clone());
        assert!(state.on_tab_activated());
        assert_eq!(state.current(), None);
    }

    #[test]
    fn clear_releases_pin_and_returns_to_active_tab_keeping_history() {
        let mut state = InspectorTargetState::default();
        let target = PathBuf::from("/tmp/pinned.rs");
        state.bind(target.clone());
        state.set_pinned(true);
        state.clear();

        assert_eq!(state.current(), None);
        assert!(!state.is_pinned());
        assert_eq!(state.history(), &[target]);
        assert!(state.has_chrome(), "history keeps the target strip visible");
        assert_eq!(
            state.resolve(Some(Path::new("/tmp/active.rs"))),
            Some(Path::new("/tmp/active.rs"))
        );
    }

    #[test]
    fn history_is_most_recent_first_deduplicated_and_capped_at_eight() {
        let mut state = InspectorTargetState::default();
        for i in 0..10 {
            state.bind(PathBuf::from(format!("/tmp/file-{i}.txt")));
        }
        assert_eq!(state.history().len(), HISTORY_CAP);
        assert_eq!(state.history()[0], PathBuf::from("/tmp/file-9.txt"));
        assert_eq!(state.history()[7], PathBuf::from("/tmp/file-2.txt"));

        // Re-binding an older entry moves it to front without duplicating.
        state.bind(PathBuf::from("/tmp/file-4.txt"));
        assert_eq!(state.history().len(), HISTORY_CAP);
        assert_eq!(state.history()[0], PathBuf::from("/tmp/file-4.txt"));
        assert_eq!(
            state
                .history()
                .iter()
                .filter(|p| p.as_path() == Path::new("/tmp/file-4.txt"))
                .count(),
            1
        );
    }

    #[test]
    fn toggle_pin_with_no_current_target_is_noop() {
        let mut state = InspectorTargetState::default();
        assert!(!state.toggle_pin());
        assert!(!state.is_pinned());
    }
}
