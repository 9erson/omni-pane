//! What the PDF view says about its own commands, and the menu built from
//! that answer (#692).

use std::path::PathBuf;

use crate::commands::Command;
use crate::offer::SharedFacts;
use crate::viewer_commands::{PdfCommand, ViewerCommand};
use crate::viewer_shell::ViewerMenuEntry;

#[derive(Clone, Debug)]
pub(super) struct PdfOffer {
    pub(super) loaded: bool,
    /// A drag text selection in a readable document.
    pub(super) selection: bool,
    pub(super) dirty: bool,
    /// Why pages cannot be edited right now.
    pub(super) page_blocker: Option<&'static str>,
    pub(super) form_blocker: Option<String>,
}

const NO_SELECTION: &str = "Select text first";
const LOADING: &str = "The PDF is still loading";

impl PdfOffer {
    /// Edits refused here still explain themselves when a shortcut reaches
    /// them; this only decides what is offered.
    pub(super) fn offers(&self, command: &Command) -> bool {
        (self.loaded || !crate::command_registry::is_export(command))
            && self.reason(command).is_none()
    }

    /// Why `command` cannot run right now.
    pub(super) fn reason(&self, command: &Command) -> Option<String> {
        use PdfCommand as P;
        let Command::Viewer(ViewerCommand::Pdf(command)) = command else {
            return None;
        };
        let selection = (!self.selection).then_some(NO_SELECTION);
        let reason = match command {
            P::CopySelection => selection,
            P::HighlightSelection
            | P::UnderlineSelection
            | P::StrikeoutSelection
            | P::RedactSelection => self.page_blocker.or(selection),
            P::DetectFormFields => {
                return if self.loaded {
                    self.form_blocker.clone()
                } else {
                    Some(LOADING.to_owned())
                };
            }
            P::RevertToSaved => self
                .page_blocker
                .or((!self.dirty).then_some("No unsaved changes")),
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
            | P::SetMarkupColor(_)
            | P::SetShapeFill(_)
            | P::SetShapeWidth(_)
            | P::SetShapeTextSize(_)
            | P::CaptureSignature
            | P::CaptureSignatureFromDevice
            | P::CaptureSignatureFromCamera
            | P::RedactRegion
            | P::SearchAndRedact
            | P::SignWithCertificate
            | P::ApplyRedactions
            | P::SaveRedactedCopy => self.page_blocker,
            _ => None,
        }?;
        Some(if self.loaded { reason } else { LOADING }.to_owned())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_form_fields_reports_loading_before_form_blocker() {
        let command = Command::Viewer(ViewerCommand::Pdf(PdfCommand::DetectFormFields));
        let loading = PdfOffer {
            loaded: false,
            selection: false,
            dirty: false,
            page_blocker: None,
            form_blocker: None,
        };
        assert_eq!(loading.reason(&command).as_deref(), Some(LOADING));
        assert!(!loading.offers(&command));

        let ready = PdfOffer {
            loaded: true,
            ..loading.clone()
        };
        assert_eq!(ready.reason(&command), None);
        assert!(ready.offers(&command));

        let blocked = PdfOffer {
            form_blocker: Some("Already has fields".to_owned()),
            ..ready
        };
        assert_eq!(
            blocked.reason(&command).as_deref(),
            Some("Already has fields")
        );
    }
}
