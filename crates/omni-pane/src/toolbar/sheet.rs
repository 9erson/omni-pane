//! Spreadsheets.

use gpui_kit_assets::IconName;

use super::{ToolbarDecl, ViewPlace, save_changes};
use crate::commands::Command;
use crate::viewer_commands::{SheetCommand, ViewerCommand};

const fn sheet(command: SheetCommand) -> Command {
    Command::Viewer(ViewerCommand::Sheet(command))
}

pub(crate) static DECL: ToolbarDecl = ToolbarDecl {
    save: &[save_changes(sheet(SheetCommand::SaveEdits))],
    views: &[
        ViewPlace {
            label: "View",
            icon: IconName::Table,
            command: sheet(SheetCommand::ToggleEdit),
        },
        ViewPlace {
            label: "Edit",
            icon: IconName::Pencil,
            command: sheet(SheetCommand::ToggleEdit),
        },
    ],
    ..ToolbarDecl::NONE
};
