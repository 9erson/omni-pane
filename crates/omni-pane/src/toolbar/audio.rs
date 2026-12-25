//! Audio.

use gpui_kit_assets::IconName;

use super::{Group, Place, Row, ToolbarDecl, ViewPlace, row, save_changes, tool};
use crate::commands::Command;
use crate::viewer_commands::{AudioCommand, ViewerCommand};

const fn audio(command: AudioCommand) -> Command {
    Command::Viewer(ViewerCommand::Audio(command))
}

const TOOLS: &[Place] = &[
    tool(audio(AudioCommand::Cut), IconName::Scissors).edit_only(),
    tool(audio(AudioCommand::Copy), IconName::Copy).edit_only(),
    tool(audio(AudioCommand::Paste), IconName::ClipboardPaste).edit_only(),
    tool(audio(AudioCommand::Trim), IconName::Crop).edit_only(),
];

const GROUPS: &[Group] = &[
    Group {
        id: "effects",
        label: "Effects",
        icon: IconName::SlidersHorizontal,
        edit_only: true,
        rows: &[
            row(audio(AudioCommand::Normalize)),
            Row::Separator,
            row(audio(AudioCommand::FadeIn)),
            row(audio(AudioCommand::FadeOut)),
        ],
    },
    Group {
        id: "tags",
        label: "Tags",
        icon: IconName::Tags,
        edit_only: false,
        rows: &[
            row(Command::EditAudioMetadata),
            Row::Separator,
            row(audio(AudioCommand::CopyDetails)),
        ],
    },
];

pub(crate) static DECL: ToolbarDecl = ToolbarDecl {
    history: Some([audio(AudioCommand::Undo), audio(AudioCommand::Redo)]),
    tools: TOOLS,
    groups: GROUPS,
    convert: Some(&[
        row(audio(AudioCommand::EditWavCopy)),
        row(audio(AudioCommand::ConvertWithOptions)),
        row(audio(AudioCommand::SplitByMarkers)),
    ]),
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
};
