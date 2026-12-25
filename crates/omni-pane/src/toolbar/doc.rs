//! Word, ODT and RTF documents.

use gpui_kit_assets::IconName;
use omni_core::document_text::ListKind;

use super::{Group, Place, Row, ToolbarDecl, ViewPlace, row, save_changes, toggle_row, tool};
use crate::commands::Command;
use crate::viewer_commands::{DocCommand, ViewerCommand};

const fn doc(command: DocCommand) -> Command {
    Command::Viewer(ViewerCommand::Doc(command))
}

const TOOLS: &[Place] = &[
    tool(doc(DocCommand::Bold), IconName::Bold)
        .edit_only()
        .toggle(),
    tool(doc(DocCommand::Italic), IconName::Italic)
        .edit_only()
        .toggle(),
    tool(doc(DocCommand::Underline), IconName::Underline)
        .edit_only()
        .toggle(),
    tool(doc(DocCommand::Strikethrough), IconName::Strikethrough)
        .edit_only()
        .toggle(),
    tool(doc(DocCommand::OpenFind), IconName::Search).edit_only(),
];

const GROUPS: &[Group] = &[
    Group {
        id: "heading",
        label: "Heading",
        icon: IconName::Heading,
        edit_only: true,
        rows: &[
            toggle_row(doc(DocCommand::SetHeading(0))),
            toggle_row(doc(DocCommand::SetHeading(1))),
            toggle_row(doc(DocCommand::SetHeading(2))),
            toggle_row(doc(DocCommand::SetHeading(3))),
            toggle_row(doc(DocCommand::SetHeading(4))),
            toggle_row(doc(DocCommand::SetHeading(5))),
            toggle_row(doc(DocCommand::SetHeading(6))),
            Row::Separator,
            toggle_row(doc(DocCommand::ClearHeading)),
        ],
    },
    Group {
        id: "list",
        label: "List",
        icon: IconName::List,
        edit_only: true,
        rows: &[
            toggle_row(doc(DocCommand::SetListKind(ListKind::Bullet))),
            toggle_row(doc(DocCommand::SetListKind(ListKind::Ordered))),
            Row::Separator,
            toggle_row(doc(DocCommand::ClearList)),
        ],
    },
    Group {
        id: "paragraph",
        label: "Paragraph",
        icon: IconName::Pilcrow,
        edit_only: true,
        rows: &[
            row(doc(DocCommand::AddParagraph)),
            row(doc(DocCommand::RemoveParagraph)),
        ],
    },
    Group {
        id: "table",
        label: "Table",
        icon: IconName::Table,
        edit_only: true,
        rows: &[
            row(doc(DocCommand::NextCell)),
            row(doc(DocCommand::PreviousCell)),
            Row::Separator,
            row(doc(DocCommand::ClearCell)),
        ],
    },
];

pub(crate) static DECL: ToolbarDecl = ToolbarDecl {
    history: Some([doc(DocCommand::Undo), doc(DocCommand::Redo)]),
    tools: TOOLS,
    groups: GROUPS,
    convert: Some(&[]),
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
};
