//! Images.

use gpui_kit_assets::IconName;

use super::{
    Group, Place, Row, ToolbarDecl, ViewPlace, row, save_changes, save_copy, toggle_row, tool,
};
use crate::commands::Command;
use crate::viewer_commands::{ImageViewCommand, ViewerCommand};

const fn img(command: ImageViewCommand) -> Command {
    Command::Viewer(ViewerCommand::Image(command))
}

const TOOLS: &[Place] = &[
    tool(img(ImageViewCommand::RotateViewCcw), IconName::RotateCcw).edit_only(),
    tool(img(ImageViewCommand::RotateViewCw), IconName::RotateCw).edit_only(),
    tool(img(ImageViewCommand::RotateView180), IconName::RefreshCw).edit_only(),
    tool(
        img(ImageViewCommand::FlipViewHorizontal),
        IconName::FlipHorizontal2,
    )
    .edit_only(),
    tool(
        img(ImageViewCommand::FlipViewVertical),
        IconName::FlipVertical2,
    )
    .edit_only(),
    tool(img(ImageViewCommand::Crop), IconName::Crop).edit_only(),
    tool(
        img(ImageViewCommand::CycleImageBackground),
        IconName::Grid2x2,
    )
    .edit_only(),
];

const SELECT: Group = Group {
    id: "select",
    label: "Select",
    icon: IconName::LassoSelect,
    edit_only: true,
    rows: &[
        toggle_row(img(ImageViewCommand::SelectRectangle)),
        toggle_row(img(ImageViewCommand::SelectEllipse)),
        toggle_row(img(ImageViewCommand::SelectLasso)),
        toggle_row(img(ImageViewCommand::SelectSmartLasso)),
        toggle_row(img(ImageViewCommand::SelectInstantAlpha)),
        Row::Separator,
        row(img(ImageViewCommand::InvertSelection)),
        row(img(ImageViewCommand::CopySelection)),
        row(img(ImageViewCommand::CutSelection)),
        row(img(ImageViewCommand::DeleteSelection)),
        row(img(ImageViewCommand::CropToSelection)),
        row(img(ImageViewCommand::ZoomToSelection)),
        row(img(ImageViewCommand::DeselectSelection)),
        Row::Separator,
        row(img(ImageViewCommand::RemoveBackground)),
        toggle_row(img(ImageViewCommand::ToggleLiveText)),
        row(img(ImageViewCommand::SelectAllText)),
        row(img(ImageViewCommand::CopyText)),
    ],
};

const MARKUP: Group = Group {
    id: "markup",
    label: "Markup",
    icon: IconName::Shapes,
    edit_only: true,
    rows: &[
        toggle_row(img(ImageViewCommand::MarkupSelect)),
        toggle_row(img(ImageViewCommand::MarkupRectangle)),
        toggle_row(img(ImageViewCommand::MarkupOval)),
        toggle_row(img(ImageViewCommand::MarkupLine)),
        toggle_row(img(ImageViewCommand::MarkupArrow)),
        toggle_row(img(ImageViewCommand::MarkupInk)),
        toggle_row(img(ImageViewCommand::MarkupPolygon)),
        toggle_row(img(ImageViewCommand::MarkupStar)),
        toggle_row(img(ImageViewCommand::MarkupBubble)),
        toggle_row(img(ImageViewCommand::MarkupText)),
        toggle_row(img(ImageViewCommand::MarkupLoupe)),
        Row::Separator,
        row(img(ImageViewCommand::AddSignature)),
        row(img(ImageViewCommand::EditMarkupText)),
        row(img(ImageViewCommand::DeleteMarkupSelection)),
        row(img(ImageViewCommand::CancelMarkupTool)),
    ],
};

pub(crate) static DECL: ToolbarDecl = ToolbarDecl {
    history: Some([img(ImageViewCommand::Undo), img(ImageViewCommand::Redo)]),
    tools: TOOLS,
    groups: &[SELECT, MARKUP],
    convert: None,
    save: &[
        save_changes(img(ImageViewCommand::SaveEdits)),
        save_copy(img(ImageViewCommand::SaveCopy)),
        save_changes(img(ImageViewCommand::RevertToSaved)),
    ],
    views: &[
        ViewPlace {
            label: "View",
            icon: IconName::Eye,
            command: img(ImageViewCommand::ToggleEdit),
        },
        ViewPlace {
            label: "Edit",
            icon: IconName::Pencil,
            command: img(ImageViewCommand::ToggleEdit),
        },
    ],
};
