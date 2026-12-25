//! Video.

use gpui_kit_assets::IconName;

use super::{Group, Place, ToolbarDecl, row, tool};
use crate::commands::Command;
use crate::viewer_commands::{VideoCommand, ViewerCommand};

const fn video(command: VideoCommand) -> Command {
    Command::Viewer(ViewerCommand::Video(command))
}

const TOOLS: &[Place] = &[
    tool(video(VideoCommand::Trim), IconName::Scissors),
    tool(
        video(VideoCommand::SetTrimStart),
        IconName::ArrowLeftFromLine,
    ),
    tool(video(VideoCommand::SetTrimEnd), IconName::ArrowRightToLine),
    tool(video(VideoCommand::ClearTrim), IconName::CircleX),
];

const GROUPS: &[Group] = &[
    Group {
        id: "audio-subtitles",
        label: "Audio & Subtitles",
        icon: IconName::Captions,
        edit_only: false,
        rows: &[
            row(video(VideoCommand::ExtractAudio)),
            row(video(VideoCommand::AddSubtitles)),
        ],
    },
    Group {
        id: "capture",
        label: "Capture",
        icon: IconName::Camera,
        edit_only: false,
        rows: &[
            row(video(VideoCommand::CaptureFrame)),
            row(video(VideoCommand::ExportGif)),
        ],
    },
];

pub(crate) static DECL: ToolbarDecl = ToolbarDecl {
    tools: TOOLS,
    groups: GROUPS,
    convert: Some(&[
        row(video(VideoCommand::ConvertToMp4)),
        row(video(VideoCommand::Watermark)),
    ]),
    ..ToolbarDecl::NONE
};
