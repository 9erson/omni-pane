//! PDF documents. They have no Edit mode: the tools work on the page.

use gpui_kit_assets::IconName;

use super::{Group, Row, ToolbarDecl, row, save_changes, save_copy, toggle_row, tool};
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

const MARKUP: Group = Group {
    id: "markup",
    label: "Markup",
    icon: IconName::Shapes,
    edit_only: false,
    rows: &[
        row(pdf(PdfCommand::UnderlineSelection)),
        row(pdf(PdfCommand::StrikeoutSelection)),
        Row::Separator,
        toggle_row(pdf(PdfCommand::DrawRectangle)),
        toggle_row(pdf(PdfCommand::DrawSquare)),
        toggle_row(pdf(PdfCommand::DrawOval)),
        toggle_row(pdf(PdfCommand::DrawCircle)),
        toggle_row(pdf(PdfCommand::DrawLine)),
        toggle_row(pdf(PdfCommand::DrawArrow)),
        toggle_row(pdf(PdfCommand::DrawPolygon)),
        toggle_row(pdf(PdfCommand::DrawStar)),
        toggle_row(pdf(PdfCommand::DrawBubble)),
        toggle_row(pdf(PdfCommand::DrawText)),
        toggle_row(pdf(PdfCommand::DrawLoupe)),
        Row::Separator,
        toggle_row(pdf(PdfCommand::ToggleSmartShapes)),
        row(pdf(PdfCommand::EditShapeText)),
        row(pdf(PdfCommand::DeleteMarkupSelection)),
        row(pdf(PdfCommand::CancelDrawTool)),
    ],
};

const FORMS_AND_SIGN: Group = Group {
    id: "forms_and_sign",
    label: "Forms & Sign",
    icon: IconName::Signature,
    edit_only: false,
    rows: &[
        row(pdf(PdfCommand::DetectFormFields)),
        Row::Separator,
        row(pdf(PdfCommand::CaptureSignature)),
        row(pdf(PdfCommand::CaptureSignatureFromDevice)),
        row(pdf(PdfCommand::CaptureSignatureFromCamera)),
        row(pdf(PdfCommand::SignWithCertificate)),
        Row::Separator,
        // Writes a copy, kept apart from edits to the open PDF.
        row(pdf(PdfCommand::SaveFlattenedCopy)),
    ],
};

const PROTECT: Group = Group {
    id: "protect",
    label: "Protect",
    icon: IconName::Shield,
    edit_only: false,
    rows: &[
        row(pdf(PdfCommand::ProtectPdf)),
        row(pdf(PdfCommand::UnlockPdf)),
        row(pdf(PdfCommand::EditPermissions)),
        Row::Separator,
        row(pdf(PdfCommand::SearchAndRedact)),
        row(pdf(PdfCommand::ApplyRedactions)),
        Row::Separator,
        // Writes a copy, kept apart from edits to the open PDF.
        row(pdf(PdfCommand::SaveRedactedCopy)),
    ],
};

const DOCUMENT: Group = Group {
    id: "document",
    label: "Document",
    icon: IconName::FileText,
    edit_only: false,
    rows: &[
        row(pdf(PdfCommand::AddWatermark)),
        row(pdf(PdfCommand::AddPageNumbers)),
        row(pdf(PdfCommand::EditPageLabels)),
        Row::Separator,
        row(pdf(PdfCommand::EditMetadata)),
        row(pdf(PdfCommand::ExportBookmarksToOutlines)),
        Row::Separator,
        row(pdf(PdfCommand::RecognizeText)),
        Row::Separator,
        // Commands that write new files, kept apart from edits to the open PDF.
        row(pdf(PdfCommand::MergePdfs)),
        row(pdf(PdfCommand::MergePdf)),
        row(pdf(PdfCommand::SplitPdf)),
        row(pdf(PdfCommand::CompressPdf)),
        row(pdf(PdfCommand::RepairPdf)),
        row(pdf(PdfCommand::StripMetadata)),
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
    groups: &[PAGES, MARKUP, FORMS_AND_SIGN, PROTECT, DOCUMENT],
    convert: Some(&[row(pdf(PdfCommand::RunPipeline))]),
    save: &[
        save_changes(pdf(PdfCommand::SaveDocument)),
        save_copy(pdf(PdfCommand::SaveCopy)),
        save_changes(pdf(PdfCommand::RevertToSaved)),
    ],
    ..ToolbarDecl::NONE
};
