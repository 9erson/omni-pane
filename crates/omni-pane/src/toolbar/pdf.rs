//! PDF documents. They have no Edit mode: the tools work on the page.

use gpui_kit_assets::IconName;

use super::{ToolbarDecl, save_changes, save_copy, tool};
use crate::commands::Command;
use crate::viewer_commands::{PdfCommand, ViewerCommand};

const fn pdf(command: PdfCommand) -> Command {
    Command::Viewer(ViewerCommand::Pdf(command))
}

pub(crate) static DECL: ToolbarDecl = ToolbarDecl {
    history: Some([pdf(PdfCommand::Undo), pdf(PdfCommand::Redo)]),
    tools: &[
        tool(pdf(PdfCommand::HighlightSelection), IconName::Highlighter),
        tool(pdf(PdfCommand::AddStickyNote), IconName::StickyNote),
        tool(pdf(PdfCommand::DrawInk), IconName::Pen).toggle(),
        tool(pdf(PdfCommand::RedactRegion), IconName::EyeOff).toggle(),
    ],
    save: &[
        save_changes(pdf(PdfCommand::SaveDocument)),
        save_copy(pdf(PdfCommand::SaveCopy)),
        save_changes(pdf(PdfCommand::RevertToSaved)),
    ],
    ..ToolbarDecl::NONE
};
