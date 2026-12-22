//! Per-viewer command sub-enums behind one [`crate::commands::Command::Viewer`]
//! wrapper. Applicability and dispatch live in [`crate::command_registry`].

/// Image viewer verbs. Zoom verbs are owned copies — zoom never shares a
/// variant across viewers.
#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize)]
pub(crate) enum ImageViewCommand {
    ZoomIn,
    ZoomOut,
    ZoomBy(f64),
    ZoomFit,
    ZoomActual,
    PanUp,
    PanDown,
    PanLeft,
    PanRight,
    /// One-click convert presets. Each is refused (clear pill, nothing
    /// written) when the source exceeds the 50-megapixel input cap, and a
    /// source already in the target format never offers the command.
    ConvertToPng,
    ConvertToJpeg,
    ConvertToWebP,
    /// Same-format sibling at half the original dimensions.
    Resize50,
    /// Same-format sibling at a quarter of the original dimensions.
    Resize25,
    /// Safe sibling rotated 90 degrees clockwise.
    Rotate90Cw,
    /// Safe sibling rotated 90 degrees counter-clockwise.
    Rotate90Ccw,
    /// Safe sibling rotated 180 degrees.
    Rotate180,
    /// Safe sibling cropped to the largest centered 1:1 square.
    CropSquare,
    /// Privacy-clean sibling with EXIF/XMP/IPTC/comments stripped.
    StripMetadata,
    /// Re-encode JPEG/WebP at fixed quality 75 into a `-compressed` sibling.
    Compress,
    /// Toggle XML source + live safe preview split for SVG tabs.
    ToggleSvgSource,
}

/// PDF viewer verbs.
#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize)]
pub(crate) enum PdfCommand {
    ZoomIn,
    ZoomOut,
    ZoomBy(f64),
    ZoomFit,
    /// Fit Page: persisted zoom mode fitting the whole page inside the
    /// viewport (width and height), re-fitting live on pane resize.
    ZoomFitPage,
    ZoomActual,
    NextPage,
    PreviousPage,
    OpenFind,
    FindNext,
    FindPrevious,
    CloseFind,
    ToggleThumbnails,
    ToggleBookmarks,
    ToggleNotes,
    ToggleTwoPage,
    ExportPdf,
    ExportRotated,
    MergePdf,
    ExportPng,
    ExportJpeg,
    ExportText,
    ExportNotes,
    RecognizeText,
    /// Rasterize the page being viewed to a sibling PNG at 2x page scale.
    ExportCurrentPageAsPng,
    /// Rasterize every page to sibling PNGs at 2x page scale, capped at
    /// `omni_core::media_transforms::PDF_EXPORT_PAGE_CAP` pages.
    ExportAllPagesAsPng,
    /// Hand the file to macOS Preview via `open -a Preview`. Surfaced from the
    /// HUD pill, ⌘K palette, and the PDF context menu — never from a ⌘-click
    /// on the canvas.
    OpenInPreview,
    /// Cancel the active HUD pill inline edit (zoom % or page jump): revert the
    /// draft value and return focus to the PDF surface. Bound to Esc while an
    /// edit input is focused.
    CancelHudEdit,
    /// Copy the drag text selection (#349) to the clipboard in reading order
    /// (issue #350). Silent no-op with no selection; mirrors the spreadsheet's
    /// copy path.
    CopySelection,
}

/// Spreadsheet viewer verbs. Move and extend carry their row/column deltas.
/// `ZoomBy` carries a continuous pinch factor (issue #217), so this enum is
/// not `Eq`.
#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize)]
pub(crate) enum SheetCommand {
    CopySelection,
    MoveSelection(i32, i32),
    ExtendSelection(i32, i32),
    ClearSelection,
    ToggleEdit,
    SaveEdits,
    ZoomIn,
    ZoomOut,
    /// Continuous multiplicative pinch zoom from the current effective scale.
    ZoomBy(f64),
    ZoomActual,
}

/// Word document viewer verbs. `ZoomBy` carries a continuous pinch factor
/// (issue #217), so this enum is not `Eq`.
#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize)]
pub(crate) enum DocCommand {
    ZoomIn,
    ZoomOut,
    /// Continuous multiplicative pinch zoom from the current effective scale.
    ZoomBy(f64),
    ZoomActual,
    /// Toggle between the rendered preview and the plain-text edit surface.
    ToggleEdit,
    Review(crate::docx::DocPanel),
    Export(crate::docx::DocExport),
    /// Save edit-buffer changes back to the .docx file atomically.
    SaveEdits,
}

/// Audio player verbs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
pub(crate) enum AudioCommand {
    PlayPause,
    SeekBackward,
    SeekForward,
    GoToStart,
    GoToEnd,
    ToggleEdit,
    EditWavCopy,
    ExportWav,
    ExportFlac,
    ExportAac,
    ExportMp3,
    ExportOpus,
    ExtractAac,
    RemuxM4a,
    ExportTags,
    EditTags,
    ExportTaggedFlac,
    ExportArtwork,
    CopyDetails,
    NextTrack,
    NextChannel,
    SetLoop,
    AddMarker,
    NextMarker,
    LoopChapter,
    ToggleSpectrum,
    CancelExport,
}

/// The wrapped viewer command: the payload names its owning viewer by type.
#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize)]
pub(crate) enum ViewerCommand {
    Image(ImageViewCommand),
    Pdf(PdfCommand),
    Sheet(SheetCommand),
    Audio(AudioCommand),
    Doc(DocCommand),
}

impl ViewerCommand {
    /// Typed owning viewer kind from `omni-core`.
    pub(crate) const fn kind(&self) -> omni_core::ViewerKind {
        match self {
            Self::Image(_) => omni_core::ViewerKind::Image,
            Self::Pdf(_) => omni_core::ViewerKind::Pdf,
            Self::Sheet(_) => omni_core::ViewerKind::Sheet,
            Self::Audio(_) => omni_core::ViewerKind::Audio,
            Self::Doc(_) => omni_core::ViewerKind::Doc,
        }
    }
}
