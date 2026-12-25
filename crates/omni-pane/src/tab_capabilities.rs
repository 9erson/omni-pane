//! The capability-query interface between the shell and the tab views (#474).
//!
//! Callers ask a tab a question; the view that owns the answer implements it
//! next to its own state. `TabView` holds the single variant-to-view
//! delegation point. Capability methods have no defaults on purpose: a new
//! viewer kind that forgets one fails to compile instead of silently reading
//! as clean, idle or not applicable.

use crate::tab_view::InspectorPreview;
use crate::viewer_commands::ViewerCommand;
use gpui::{AnyElement, App, FocusHandle, Task, Window};
use omni_core::Resource;
use omni_core::tab_footer::{TabFooterInfo, TabSummary};
use std::path::{Path, PathBuf};

/// What every tab view answers about itself.
pub(crate) trait TabCapabilities {
    /// The view's own unsaved-edit session, or `None` when the view never
    /// owns edits. Text editors answer `None`: their drafts live in the
    /// shared document buffers, which `Workspace::dirty` consults first.
    fn edits(&self) -> Option<&dyn TabEdits>;

    /// The viewer command surface, or `None` for kinds without viewer verbs.
    fn viewer(&self) -> Option<&dyn ViewerVerbs>;

    /// Whether the view can run `command` right now, judged from its own
    /// live state (#692). Registry scope and file facts are the gate's part,
    /// so a view answers `true` for anything it has no say in.
    fn offers(&self, command: &crate::commands::Command, cx: &App) -> bool;

    /// Why a command [`Self::offers`] refuses cannot run right now, for one
    /// that could once the tab's state changes: text gets selected, a
    /// document is unlocked. `None` when it is never for this file. Only the
    /// toolbar shows these; menus and ⌘K list what can run.
    fn unavailable(&self, _: &crate::commands::Command, _: &App) -> Option<String> {
        None
    }

    /// What the view is doing right now.
    fn activity(&self, cx: &App) -> Activity;

    /// True for the read-only paged fallback that stands in when a file has
    /// no richer view or is too large for one.
    fn is_oversized(&self) -> bool;

    /// The typed descriptor the footer and Inspector card render from.
    /// `path` is the tab's document path, for views that do not own one.
    fn summary(&self, path: Option<&Path>, cx: &App) -> TabSummary;

    /// Inspector metadata rows the view adds to the file-level ones.
    fn inspector_metadata(&self, cx: &App) -> Vec<(String, String)>;

    /// The Inspector preview: a card derived from the view's own summary
    /// unless the view already holds a safe decoded image to hand over.
    fn inspector_preview(&self, path: Option<&Path>, cx: &App) -> InspectorPreview {
        InspectorPreview::from_summary(path, &self.summary(path, cx))
    }

    /// Editable metadata and actions under the Inspector's rows.
    fn inspector_media(
        &self,
        _: &mut Window,
        _: &mut App,
    ) -> Option<crate::media_inspector::InspectorMedia> {
        None
    }

    /// Refine the summary-derived footer with live state (page, playback
    /// position, selection). A returned error replaces the left side.
    fn footer_detail(
        &self,
        summary: &TabSummary,
        info: &mut TabFooterInfo,
        cx: &App,
    ) -> Option<String>;

    /// A button in the footer: its label and the command it runs on this tab.
    fn footer_action(&self, _: &App) -> Option<(String, crate::commands::Command)> {
        None
    }

    /// The view's current resource with its unflushed state (terminal cwd,
    /// browser URL, viewer zoom, page or position); `None` when the tab's
    /// stored resource is already the truth.
    fn live_resource(&self, cx: &App) -> Option<Resource>;

    /// A title only the live view knows; `None` uses the resource's name.
    fn live_title(&self, cx: &App) -> Option<String>;

    /// Follow a rename of the file or folder behind the view.
    fn set_path(&self, path: PathBuf, window: &mut Window, cx: &mut App);

    /// The view's live state for its toolbar, naming the declaration in
    /// [`crate::toolbar`] that places its commands. `None` means the kind
    /// has no toolbar; text documents answer through the workspace, which
    /// owns their buffers.
    fn toolbar(&self, cx: &App) -> Option<crate::toolbar::ToolbarLive>;

    /// Where keyboard focus lands when the tab takes it.
    fn focus_target(&self, cx: &App) -> Option<FocusHandle>;

    /// The view's content for its pane.
    fn element(&self) -> AnyElement;
}

/// What a viewer with its own [`ViewerCommand`] family answers.
pub(crate) trait ViewerVerbs {
    /// The viewer's own zoom verb for a trackpad gesture, or `None` when it
    /// does not zoom and the gesture is a no-op.
    fn zoom_command(&self, gesture: ZoomGesture) -> Option<ViewerCommand>;
    /// Where the workspace puts the file facts the view's menu is built from.
    fn file_facts<'a>(&self, cx: &'a App) -> &'a crate::offer::SharedFacts;
    /// Run a verb of the viewer's own family; `false` for a foreign one.
    fn dispatch(&self, command: ViewerCommand, window: &mut Window, cx: &mut App) -> bool;
}

/// A trackpad magnification event (#217).
#[derive(Clone, Copy, Debug)]
pub(crate) enum ZoomGesture {
    /// Continuous pinch, as a scale factor.
    Magnify(f64),
    /// Two-finger double tap: back to the viewer's resting zoom.
    SmartMagnify,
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
