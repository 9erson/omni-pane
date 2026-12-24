//! The capability-query interface between the shell and the tab views (#474).
//!
//! Callers ask a tab a question; the view that owns the answer implements it
//! next to its own state. `TabView` holds the single variant-to-view
//! delegation point. Capability methods have no defaults on purpose: a new
//! viewer kind that forgets one fails to compile instead of silently reading
//! as clean, idle or not applicable.

use gpui::{App, Task};

/// What every tab view answers about itself.
pub(crate) trait TabCapabilities {
    /// The view's own unsaved-edit session, or `None` when the view never
    /// owns edits. Text editors answer `None`: their drafts live in the
    /// shared document buffers, which `Workspace::dirty` consults first.
    fn edits(&self) -> Option<&dyn TabEdits>;

    /// What the view is doing right now.
    fn activity(&self, cx: &App) -> Activity;

    /// True for the read-only paged fallback that stands in when a file has
    /// no richer view or is too large for one.
    fn is_oversized(&self) -> bool;
}

/// A view's live activity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Activity {
    Idle,
    /// A running process that closing would interrupt; close and quit prompt.
    Busy,
    /// Audible playback; the tab strip shows the playing indicator.
    Playing,
}

/// Unsaved edits owned by a view. Dirty state and saving are one capability,
/// so a view cannot report unsaved content without also being able to save it.
pub(crate) trait TabEdits {
    /// Drives the tab-strip dot, close prompts and preview replacement.
    fn is_dirty(&self, cx: &App) -> bool;
    /// ⌘S and the close prompt's Save.
    fn save_edits(&self, cx: &mut App) -> Task<Result<(), String>>;
}
