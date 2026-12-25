//! PDF documents. They have no Edit mode: the tools work on the page.

use gpui_kit_assets::IconName;

use super::{Group, Row, ToolbarDecl, row, save_changes, save_copy, tool};
use crate::commands::Command;
use crate::viewer_commands::{PdfCommand, ViewerCommand};

const fn pdf(command: PdfCommand) -> Command {
    Command::Viewer(ViewerCommand::Pdf(command))
}

const PAGES: Group = Group {
    id: "pages",
    label: "Pages",
    icon: IconName::Files,
    edit_only: false,
    rows: &[
        row(pdf(PdfCommand::RotatePagesLeft)),
        row(pdf(PdfCommand::RotatePagesRight)),
        row(pdf(PdfCommand::RotatePages180)),
        Row::Separator,
        row(pdf(PdfCommand::InsertBlankPage)),
        row(pdf(PdfCommand::InsertPagesFromFile)),
        row(pdf(PdfCommand::InsertPagesFromScanner)),
        row(pdf(PdfCommand::InterleavePages)),
        Row::Separator,
        row(pdf(PdfCommand::DuplicatePages)),
        row(pdf(PdfCommand::ReversePages)),
        row(pdf(PdfCommand::DeletePages)),
        Row::Separator,
        row(pdf(PdfCommand::Crop)),
        row(pdf(PdfCommand::AutoCropMargins)),
        row(pdf(PdfCommand::NormalizePageSizes)),
        Row::Separator,
        // Writes a new file, kept apart from edits to the open PDF.
        row(pdf(PdfCommand::ExtractPages)),
    ],
};

pub(crate) static DECL: ToolbarDecl = ToolbarDecl {
    history: Some([pdf(PdfCommand::Undo), pdf(PdfCommand::Redo)]),
    tools: &[
        tool(pdf(PdfCommand::HighlightSelection), IconName::Highlighter),
        tool(pdf(PdfCommand::AddStickyNote), IconName::StickyNote),
        tool(pdf(PdfCommand::DrawInk), IconName::Pen).toggle(),
        tool(pdf(PdfCommand::RedactRegion), IconName::EyeOff).toggle(),
    ],
    groups: &[PAGES],
    save: &[
        save_changes(pdf(PdfCommand::SaveDocument)),
        save_copy(pdf(PdfCommand::SaveCopy)),
        save_changes(pdf(PdfCommand::RevertToSaved)),
    ],
    ..ToolbarDecl::NONE
};
