//! Word, ODT and RTF documents.

use gpui_kit_assets::IconName;

use super::{Place, ToolbarDecl, ViewPlace, save_changes, tool};
use crate::commands::Command;
use crate::viewer_commands::{DocCommand, ViewerCommand};

const fn doc(command: DocCommand) -> Command {
    Command::Viewer(ViewerCommand::Doc(command))
}

const TOOLS: &[Place] = &[
    tool(doc(DocCommand::Bold), IconName::Bold).edit_only(),
    tool(doc(DocCommand::Italic), IconName::Italic).edit_only(),
    tool(doc(DocCommand::Underline), IconName::Underline).edit_only(),
    tool(doc(DocCommand::Strikethrough), IconName::Strikethrough).edit_only(),
    tool(doc(DocCommand::CycleHeading), IconName::Heading).edit_only(),
    tool(doc(DocCommand::ToggleList), IconName::List).edit_only(),
    tool(doc(DocCommand::OpenFind), IconName::Search).edit_only(),
    tool(doc(DocCommand::AddParagraph), IconName::ListPlus).edit_only(),
    tool(doc(DocCommand::RemoveParagraph), IconName::ListMinus).edit_only(),
    tool(doc(DocCommand::NextCell), IconName::ArrowRightToLine).edit_only(),
    tool(doc(DocCommand::PreviousCell), IconName::ArrowLeftToLine).edit_only(),
    tool(doc(DocCommand::ClearCell), IconName::Eraser).edit_only(),
];

pub(crate) static DECL: ToolbarDecl = ToolbarDecl {
    tools: TOOLS,
    save: &[save_changes(doc(DocCommand::SaveEdits))],
    views: &[
        ViewPlace {
            label: "Preview",
            icon: IconName::Eye,
            command: doc(DocCommand::ToggleEdit),
        },
        ViewPlace {
            label: "Edit",
            icon: IconName::Pencil,
            command: doc(DocCommand::ToggleEdit),
        },
    ],
    ..ToolbarDecl::NONE
};
