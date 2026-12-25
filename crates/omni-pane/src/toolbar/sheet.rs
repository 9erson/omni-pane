//! Spreadsheets.

use gpui_kit_assets::IconName;

use super::{Group, Place, Row, ToolbarDecl, ViewPlace, row, save_changes, tool};
use crate::commands::Command;
use crate::viewer_commands::{SheetCommand, ViewerCommand};

const fn sheet(command: SheetCommand) -> Command {
    Command::Viewer(ViewerCommand::Sheet(command))
}

const TOOLS: &[Place] = &[
    tool(sheet(SheetCommand::FindAndSort), IconName::Search),
    tool(sheet(SheetCommand::PasteTsv), IconName::ClipboardPaste).edit_only(),
];

const GROUPS: &[Group] = &[Group {
    id: "rows-columns",
    label: "Rows & Columns",
    icon: IconName::Table,
    edit_only: true,
    rows: &[
        row(sheet(SheetCommand::InsertRow)),
        row(sheet(SheetCommand::DeleteRow)),
        Row::Separator,
        row(sheet(SheetCommand::InsertColumn)),
        row(sheet(SheetCommand::DeleteColumn)),
    ],
}];

pub(crate) static DECL: ToolbarDecl = ToolbarDecl {
    history: Some([sheet(SheetCommand::Undo), sheet(SheetCommand::Redo)]),
    tools: TOOLS,
    groups: GROUPS,
    convert: Some(&[]),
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
};
