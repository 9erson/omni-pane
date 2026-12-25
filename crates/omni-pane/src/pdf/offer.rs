//! What the PDF view says about its own commands, and the menu built from
//! that answer (#692).

use std::path::PathBuf;

use crate::commands::Command;
use crate::offer::SharedFacts;
use crate::viewer_commands::{PdfCommand, ViewerCommand};
use crate::viewer_shell::ViewerMenuEntry;

#[derive(Clone, Copy, Debug)]
pub(super) struct PdfOffer {
    pub(super) loaded: bool,
    /// A drag text selection in a readable document.
    pub(super) selection: bool,
    pub(super) page_editable: bool,
    pub(super) form_editable: bool,
}

impl PdfOffer {
    /// Edits refused here still explain themselves when a shortcut reaches
    /// them; this only decides what is offered.
    pub(super) fn offers(self, command: &Command) -> bool {
        use PdfCommand as P;
        if !self.loaded && crate::command_registry::is_export(command) {
            return false;
        }
        let Command::Viewer(ViewerCommand::Pdf(command)) = command else {
            return true;
        };
        match command {
            P::CopySelection => self.selection,
            P::HighlightSelection
            | P::UnderlineSelection
            | P::StrikeoutSelection
            | P::RedactSelection => self.selection && self.page_editable,
            P::DetectFormFields => self.form_editable,
            P::Undo
            | P::Redo
            | P::DeletePages
            | P::RotatePagesLeft
            | P::RotatePagesRight
            | P::Crop
            | P::CropPage
            | P::CropPages
            | P::CancelCrop
            | P::InsertBlankPage
            | P::InsertPagesFromFile
            | P::InsertPagesFromScanner
            | P::AddWatermark
            | P::EditPageLabels
            | P::AddPageNumbers
            | P::SplitPdf
            | P::MergePdfs
            | P::NormalizePageSizes
            | P::AutoCropMargins
            | P::DuplicatePages
            | P::ReversePages
            | P::RotatePages180
            | P::InterleavePages
            | P::ExtractPages
            | P::SelectAllPages
            | P::SaveDocument
            | P::RevertToSaved
            | P::SaveCopy
            | P::SaveFlattenedCopy
            | P::EditMetadata
            | P::StripMetadata
            | P::CompressPdf
            | P::ExportBookmarksToOutlines
            | P::AddStickyNote
            | P::DrawRectangle
            | P::DrawSquare
            | P::DrawOval
            | P::DrawCircle
            | P::DrawLine
            | P::DrawArrow
            | P::DrawInk
            | P::DrawPolygon
            | P::DrawStar
            | P::DrawBubble
            | P::DrawText
            | P::DrawLoupe
            | P::CaptureSignature
            | P::CaptureSignatureFromDevice
            | P::CaptureSignatureFromCamera
            | P::RedactRegion
            | P::SearchAndRedact
            | P::SignWithCertificate
            | P::ApplyRedactions
            | P::SaveRedactedCopy => self.page_editable,
            _ => true,
        }
    }
}

/// A snapshot the context menu is built from: the view's answer and the
/// file facts it was given.
pub(crate) struct PdfMenu {
    pub(super) path: PathBuf,
    pub(super) facts: SharedFacts,
    pub(super) view: PdfOffer,
}

impl PdfMenu {
    /// The palette's rows for this PDF in registry order, the zoom verbs that
    /// live only in the key bindings ahead of them, then the #326 tail.
    pub(crate) fn entries(&self) -> Vec<ViewerMenuEntry> {
        let zoom = |c| Command::Viewer(ViewerCommand::Pdf(c));
        crate::offer::menu(
            &self.path,
            omni_core::ViewerKind::Pdf,
            Default::default(),
            &self.facts,
            |c| {
                matches!(
                    c,
                    Command::Convert
                        | Command::GenerateThumbnail
                        | Command::CreateContactSheet
                        // #459: the unified Print row, as in the image menu.
                        | Command::Print
                        | Command::Viewer(ViewerCommand::Pdf(_))
                )
            },
            |c| self.view.offers(c),
        )
        .row("Zoom In", zoom(PdfCommand::ZoomIn))
        .row("Zoom Out", zoom(PdfCommand::ZoomOut))
        .row("Fit Width", zoom(PdfCommand::ZoomFit))
        .row("Actual Size (100%)", zoom(PdfCommand::ZoomActual))
        .separator()
        .build()
    }
}
