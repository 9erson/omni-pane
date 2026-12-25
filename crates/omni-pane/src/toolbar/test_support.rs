//! What a test asks of a tab's toolbar.

use gpui::TestAppContext;
use omni_core::Id;

use super::Toolbar;
use crate::command_offer_test::Harness;
use crate::commands::Command;
use crate::viewer_commands::{PlaybackCommand, ScoreCommand, ViewerCommand};

/// Score commands flagged as exports in the registry because they write a copy,
/// yet required in the score toolbar's Transpose & Voices menu (#728). They
/// remain in File > Export as well.
pub(super) fn allowed_export(command: &Command) -> bool {
    matches!(
        command,
        Command::TransposeScore
            | Command::ExtractScorePart
            | Command::ExplodeScore
            | Command::ImplodeScore
    )
}

impl Harness {
    pub(crate) fn toolbar_of(&self, cx: &mut TestAppContext, tab: Id) -> Option<Toolbar> {
        self.window
            .update(cx, |_, window, cx| {
                self.workspace.read(cx).tab_toolbar(tab, window, cx)
            })
            .unwrap()
    }

    /// The active tab's toolbar.
    pub(crate) fn toolbar(&self, cx: &mut TestAppContext) -> Option<Toolbar> {
        let tab = self.current(cx);
        self.toolbar_of(cx, tab)
    }

    /// Press the tool on `tab`'s toolbar, as its button or menu row does.
    #[track_caller]
    pub(crate) fn press_tool(&self, cx: &mut TestAppContext, tab: Id, command: Command) {
        let toolbar = self.toolbar_of(cx, tab).expect("a toolbar");
        assert!(
            toolbar.available().contains(&command),
            "{command:?} is not available on the toolbar"
        );
        self.window
            .update(cx, |_, window, cx| {
                self.workspace.update(cx, |workspace, cx| {
                    workspace.press_tool(tab, command, window, cx)
                })
            })
            .unwrap();
        cx.run_until_parked();
    }

    /// Every toolbar command is registered and no export, each available one
    /// is offered by the palette and accepted by the runner, and each
    /// unavailable one says why.
    #[track_caller]
    pub(crate) fn assert_toolbar_agrees(&self, cx: &mut TestAppContext) {
        let Some(toolbar) = self.toolbar(cx) else {
            return;
        };
        let tab = self.current(cx);
        let offered = self.offered(cx, tab);
        let available: Vec<_> = toolbar
            .available()
            .into_iter()
            .filter(|c| {
                !matches!(
                    c,
                    Command::RunPreset(_)
                        | Command::RunPipeline(_)
                        | Command::Viewer(ViewerCommand::Score(ScoreCommand::Playback(
                            PlaybackCommand::ToggleMute(_) | PlaybackCommand::ToggleSolo(_)
                        )))
                )
            })
            .collect();
        for command in &available {
            assert!(offered.contains(command), "⌘K does not offer {command:?}");
        }
        self.assert_runner_accepts(cx, &available);
        for tool in toolbar.tools() {
            assert!(!tool.label.is_empty(), "{:?} has no name", tool.command);
            assert!(
                !crate::command_registry::is_export(&tool.command) || allowed_export(&tool.command),
                "{:?} is an export",
                tool.command
            );
            assert_ne!(tool.unavailable.as_deref(), Some(""), "{:?}", tool.command);
        }
    }
}

/// Shorthands over the descriptor.
pub(crate) trait ToolbarExt {
    fn commands(&self) -> Vec<Command>;
    fn available(&self) -> Vec<Command>;
    /// Why `command` is unavailable; panics when it is not on the bar.
    fn reason(&self, command: Command) -> Option<String>;
    /// Whether the toggle `command` is on.
    fn is_on(&self, command: Command) -> bool;
}

impl ToolbarExt for Toolbar {
    fn commands(&self) -> Vec<Command> {
        self.tools().iter().map(|tool| tool.command).collect()
    }

    fn available(&self) -> Vec<Command> {
        self.tools()
            .iter()
            .filter(|tool| tool.is_available())
            .map(|tool| tool.command)
            .collect()
    }

    #[track_caller]
    fn reason(&self, command: Command) -> Option<String> {
        self.tools()
            .into_iter()
            .find(|tool| tool.command == command)
            .unwrap_or_else(|| panic!("{command:?} is not on the toolbar"))
            .unavailable
            .clone()
    }

    fn is_on(&self, command: Command) -> bool {
        self.tools()
            .iter()
            .any(|tool| tool.command == command && tool.active == Some(true))
    }
}
