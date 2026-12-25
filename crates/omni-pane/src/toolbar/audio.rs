//! Audio.

use gpui_kit_assets::IconName;

use super::{ToolbarDecl, ViewPlace, save_changes};
use crate::commands::Command;
use crate::viewer_commands::{AudioCommand, ViewerCommand};

const fn audio(command: AudioCommand) -> Command {
    Command::Viewer(ViewerCommand::Audio(command))
}

pub(crate) static DECL: ToolbarDecl = ToolbarDecl {
    save: &[save_changes(Command::Save)],
    views: &[
        ViewPlace {
            label: "Play",
            icon: IconName::Play,
            command: audio(AudioCommand::ToggleEdit),
        },
        ViewPlace {
            label: "Edit",
            icon: IconName::Pencil,
            command: audio(AudioCommand::ToggleEdit),
        },
    ],
    ..ToolbarDecl::NONE
};
