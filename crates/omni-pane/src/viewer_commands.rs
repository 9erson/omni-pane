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
    /// Step the tab to the next image in its folder, in place.
    NextImage,
    /// Step the tab to the previous image in its folder, in place.
    PreviousImage,
    /// Put the shown image's pixels on the clipboard as PNG.
    CopyImage,
    /// Animated GIF/WebP transport. Stepping pauses first.
    TogglePlayback,
    NextFrame,
    PreviousFrame,
    NextPage,
    PreviousPage,
    ToggleTiffThumbnails,
    ToggleFrameStrip,
    ExportCurrentFrame,
    ExportAllFrames,
    /// Re-encode an animated GIF as WebP or the reverse (#639).
    ConvertAnimation,
    /// Pause on this zero-based animation frame. No palette row; the frame
    /// strip dispatches it.
    SelectFrame(usize),
    ExportCurrentPage,
    ExportAllPages,
    /// Turn or mirror the displayed image; the file is never touched.
    /// Each records an undoable edit in the tab's image edit session (#447)
    /// on top of the plain view turn it has always been.
    RotateViewCw,
    RotateViewCcw,
    RotateView180,
    FlipViewHorizontal,
    FlipViewVertical,
    /// Save a copy to a destination and format chosen in the save panel.
    Export,
    /// Toggle the floating loupe magnifier (#462): a cursor-following lens
    /// that samples real pixels without changing the tab's zoom.
    ToggleLoupe,
    /// Enter in-canvas crop mode on a croppable source.
    Crop,
    /// Cycle the crop rectangle's aspect constraint between freeform and the
    /// original ratio (#448). Only offered while crop mode is open.
    CycleCropAspect,
    /// Arm a canvas selection tool (#449). While armed, canvas drags draw a
    /// selection instead of panning; the committed selection is transient
    /// viewer state — only the destructive verbs that consume it (Cut,
    /// Delete) record edit-session steps.
    SelectRectangle,
    SelectEllipse,
    SelectLasso,
    /// A lasso whose outline snaps to the image's edges on release (#449).
    SelectSmartLasso,
    /// Click-based contiguous color-similarity selection (#449): the click
    /// seeds a bounded-tolerance flood over the shown pixels.
    SelectInstantAlpha,
    /// Invert the active selection. Transient selection state; never an
    /// edit op.
    InvertSelection,
    /// Put the selected pixels on the clipboard as PNG and in the tab's
    /// session clipboard. No pixels change.
    CopySelection,
    /// Copy the selected pixels, then clear them to transparency as one
    /// undoable edit.
    CutSelection,
    /// Clear the selected pixels to transparency as one undoable edit.
    DeleteSelection,
    /// Commit the selection's bounding box as one undoable crop through
    /// the #448 `commit_crop` seam.
    CropToSelection,
    /// Zoom so the selection fills the viewport.
    ZoomToSelection,
    /// Clear the active selection, or disarm the armed tool when none.
    /// Bound to Escape while the canvas owns focus.
    DeselectSelection,
    /// Cut out the subject with local Vision foreground segmentation as one
    /// undoable transparency edit (#452). Runs in the shell.
    RemoveBackground,
    /// Recognize the shown image's text locally and overlay it for drag
    /// selection; again closes the overlay (#452). Runs in the shell.
    ToggleLiveText,
    /// Select every recognized line.
    SelectAllText,
    /// Copy the selected recognized text.
    CopyText,
    /// Commit the drawn rectangle (displayed image pixels) as one undoable
    /// crop edit (#448). Dispatched by the crop overlay; no palette row.
    ApplyCrop {
        x: u32,
        y: u32,
        width: u32,
        height: u32,
    },
    /// Open the Adjust Size sheet on a resizable source (#448).
    OpenResize,
    /// Open the Adjust Color panel (#450): live sliders over a non-destructive
    /// preview with a live histogram, committing as one undoable edit op.
    OpenAdjustColor,
    /// Balance the open panel's Levels endpoints from the live histogram's
    /// tails (#450). Offered only while the panel is open.
    AutoLevels,
    /// Restore the open panel's sliders to their neutral defaults (#450).
    /// Offered only while the panel is open.
    ResetAdjustColor,
    /// Commit the panel's draft as one undoable Adjust Color edit (#450).
    /// Dispatched by the panel's Apply button; no palette row.
    CommitAdjustColor(omni_core::image_adjust::ColorAdjustments),
    /// Commit one undoable size edit: resampled pixel dimensions, or (with
    /// `resample` off) a resolution-only change to `dpi`. Dispatched by the
    /// sheet; no palette row.
    ResizeTo {
        width: u32,
        height: u32,
        resample: bool,
        dpi: u32,
    },
    /// Image to PDF: the save panel for one image, the Export sheet when
    /// there are frames or pages to choose between (#453).
    ExportAsPdf,
    /// The Export sheet's commit: ask where, then encode as chosen.
    ExportWith(omni_core::image_export::ExportSettings),
    /// Open the ColorSync profile picker (#451) in Assign mode: choosing a
    /// local profile records one undoable tag the next save embeds.
    AssignProfile,
    /// Open the profile picker (#451) in Convert mode: choosing a local
    /// profile color-matches the pixels into it as one undoable op.
    ConvertProfile,
    /// Open the profile picker (#451) in Soft Proof mode: choosing a local
    /// output profile turns on the proof preview over the canvas.
    SoftProofProfile,
    /// Flip the Soft Proof preview on or off (#451). Offered only while a
    /// proof profile is chosen; the file is never touched.
    ToggleSoftProof,
    /// Commit the picker's chosen local profile (#451) in its mode: an
    /// undoable Assign tag, an undoable Convert color-match, or the Soft
    /// Proof preview source. The index names the picker's profile list, so
    /// the verb stays `Copy` — the bytes resolve at dispatch. No palette
    /// row.
    CommitProfile {
        mode: ProfileMode,
        index: usize,
    },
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
    /// Toggle the compact contextual Edit toolbar (#447); an edit recorded
    /// while it is hidden reveals it too.
    ToggleEdit,
    /// Undo one recorded image edit (⌘Z while the canvas owns focus).
    Undo,
    /// Redo one undone image edit (⌘⇧Z).
    Redo,
    /// Cycle the transparency backdrop: checkerboard → light → dark (#447
    /// story 13). Offered on images with an alpha channel.
    CycleImageBackground,
    /// Explicit ⌘S-style save (#447): write the oriented pixels back to the
    /// file atomically, conflict-checked against the on-disk stamp.
    /// Decode-only and animated sources are refused with a pointer to Save
    /// Copy. Routed to `Workspace::save`'s TabEdits path.
    SaveEdits,
    /// Write the oriented pixels to a never-overwriting `-edited` sibling
    /// in the source's own format; the original and the dirty state stay.
    SaveCopy,
    /// Discard every unsaved image edit (confirmed) and reload from disk.
    RevertToSaved,
    /// Open Maps at the photo's GPS position (#463); explicit only.
    ShowLocationInMaps,
    /// Remove GPS and place names, to a copy or (confirmed) the original.
    RemoveLocationInfo,
    /// Switch the image tab to the embedded representation at this position
    /// in the viewer's representation list (#434): an ICNS/ICO pixel size or
    /// a HEIC/AVIF auxiliary member (depth, mattes, gain maps). Out-of-range
    /// positions clamp onto the list; the primary photo frame is position 0.
    /// No palette row — the representation rail's buttons dispatch it.
    SelectRepresentation(usize),
    /// Show or hide one DXF layer (#646).
    ToggleDrawingLayer(usize),
    // Image markup (#454). Tools arm canvas drawing (drag to place), the
    // item verbs act on the selected item, and all placement edits ride
    // the shared image edit session as undoable ops — the same markup
    // primitive model and signature library the PDF viewer uses.
    /// Arm the markup selection tool: press selects the item under the
    /// cursor; drags move it, handle drags resize it.
    MarkupSelect,
    /// Toggle the rectangle markup tool (drag draws one).
    MarkupRectangle,
    /// Toggle the oval markup tool.
    MarkupOval,
    /// Toggle the straight-line markup tool.
    MarkupLine,
    /// Toggle the arrow markup tool.
    MarkupArrow,
    /// Toggle the freehand sketch tool (the shared ink primitive).
    MarkupInk,
    /// Toggle the polygon tool (a drag lays its vertices; release closes).
    MarkupPolygon,
    /// Toggle the star tool (a five-pointed star in the dragged box).
    MarkupStar,
    /// Toggle the speech-bubble tool.
    MarkupBubble,
    /// Toggle the free-text callout tool: drag a box, then type.
    MarkupText,
    /// Toggle the loupe magnifier tool.
    MarkupLoupe,
    /// Deactivate the markup tool and clear any draft or selection.
    /// Bound to Escape while the canvas owns focus.
    CancelMarkupTool,
    /// Delete the selected markup item as one undoable edit.
    DeleteMarkupSelection,
    /// Cycle the selected markup item (or the next placement's color) to
    /// the next local palette color.
    CycleMarkupColor,
    /// Give the selected item the next fill, line width or text size, as
    /// the PDF shape verbs do (#454).
    CycleMarkupFill,
    CycleMarkupWidth,
    CycleMarkupTextSize,
    /// Set markup style explicitly from the shared Style popover (#720).
    /// No palette rows; the popover's swatches and chips dispatch them.
    SetMarkupColor(usize),
    SetMarkupFill(Option<usize>),
    SetMarkupWidth(u8),
    SetMarkupTextSize(u8),
    /// Reopen the selected callout's text editor.
    EditMarkupText,
    /// Open the shared signature library picker (#454): the encrypted
    /// store the PDF viewer writes, listed for placement on this image.
    AddSignature,
    /// Place saved signature `index` from the shared library at the
    /// center of the image, as one undoable markup op. No palette row —
    /// the picker's rows dispatch it.
    PlaceSignature(usize),
}

impl ImageViewCommand {
    // These operations reopen the source as a single raster (page zero).
    pub(crate) fn requires_single_raster(&self) -> bool {
        self.preset().is_some()
            || matches!(
                self,
                Self::Crop
                    | Self::CycleCropAspect
                    | Self::SelectRectangle
                    | Self::SelectEllipse
                    | Self::SelectLasso
                    | Self::SelectSmartLasso
            | Self::SelectSmartLasso
                    | Self::SelectSmartLasso
                    | Self::SelectInstantAlpha
                    | Self::InvertSelection
                    | Self::CopySelection
                    | Self::CutSelection
                    | Self::DeleteSelection
                    | Self::CropToSelection
                    | Self::ZoomToSelection
                    | Self::DeselectSelection
                    | Self::RemoveBackground
                    | Self::ToggleLiveText
                    | Self::SelectAllText
                    | Self::CopyText
                    | Self::OpenResize
                    | Self::OpenAdjustColor
                    | Self::AutoLevels
                    | Self::ResetAdjustColor
                    | Self::CommitAdjustColor(_)
                    | Self::ApplyCrop { .. }
                    | Self::ResizeTo { .. }
                    | Self::AssignProfile
                    | Self::ConvertProfile
                    | Self::SoftProofProfile
                    | Self::ToggleSoftProof
                    | Self::CommitProfile { .. }
                    // Markup (#454): placement edits land on the shown
                    // raster, same as the selection tools.
                    | Self::MarkupSelect
                    | Self::MarkupRectangle
                    | Self::MarkupOval
                    | Self::MarkupLine
                    | Self::MarkupArrow
                    | Self::MarkupInk
                    | Self::MarkupPolygon
                    | Self::MarkupStar
                    | Self::MarkupBubble
                    | Self::MarkupText
                    | Self::MarkupLoupe
                    | Self::CancelMarkupTool
                    | Self::DeleteMarkupSelection
                    | Self::CycleMarkupColor
                    | Self::CycleMarkupFill
                    | Self::CycleMarkupWidth
                    | Self::CycleMarkupTextSize
                    | Self::SetMarkupColor(_)
                    | Self::SetMarkupFill(_)
                    | Self::SetMarkupWidth(_)
                    | Self::SetMarkupTextSize(_)
                    | Self::EditMarkupText
                    | Self::AddSignature
                    | Self::PlaceSignature(_) // Save Copy decodes upright pixels and writes one frame;
                                              // a multi-page container would silently flatten.
            )
    }

    pub(crate) fn is_animation_command(&self) -> bool {
        matches!(
            self,
            Self::TogglePlayback
                | Self::NextFrame
                | Self::PreviousFrame
                | Self::ToggleFrameStrip
                | Self::ExportCurrentFrame
                | Self::ExportAllFrames
                | Self::ConvertAnimation
                | Self::SelectFrame(_)
        )
    }

    /// The verbs a read-only comic keeps (#635).
    pub(crate) fn reads_comic(&self) -> bool {
        self.is_tiff_command()
            || matches!(
                self,
                Self::ZoomIn
                    | Self::ZoomOut
                    | Self::ZoomBy(_)
                    | Self::ZoomFit
                    | Self::ZoomActual
                    | Self::PanUp
                    | Self::PanDown
                    | Self::PanLeft
                    | Self::PanRight
                    | Self::NextImage
                    | Self::PreviousImage
                    | Self::CopyImage
                    | Self::SelectRepresentation(_)
                    | Self::ExportAsPdf
                    | Self::ToggleLoupe
                    | Self::CycleImageBackground
            )
    }

    pub(crate) fn is_tiff_command(&self) -> bool {
        matches!(
            self,
            Self::NextPage
                | Self::PreviousPage
                | Self::ToggleTiffThumbnails
                | Self::ExportCurrentPage
                | Self::ExportAllPages
        )
    }

    /// The media transform preset this verb executes, or `None` for the
    /// plain view verbs (zoom, pan, SVG toggle). The one home of the
    /// command↔preset bijection: applicability, dispatch routing, the
    /// Inspector transforms list and execution all read it instead of
    /// re-listing the transform variants.
    pub(crate) const fn preset(&self) -> Option<omni_core::media_transforms::MediaPreset> {
        use omni_core::media_transforms::MediaPreset;
        match self {
            Self::ConvertToPng => Some(MediaPreset::ConvertToPng),
            Self::ConvertToJpeg => Some(MediaPreset::ConvertToJpeg),
            Self::ConvertToWebP => Some(MediaPreset::ConvertToWebP),
            Self::Resize50 => Some(MediaPreset::Resize50),
            Self::Resize25 => Some(MediaPreset::Resize25),
            Self::Rotate90Cw => Some(MediaPreset::Rotate90Cw),
            Self::Rotate90Ccw => Some(MediaPreset::Rotate90Ccw),
            Self::Rotate180 => Some(MediaPreset::Rotate180),
            Self::CropSquare => Some(MediaPreset::CropSquare),
            Self::StripMetadata => Some(MediaPreset::StripMetadata),
            Self::Compress => Some(MediaPreset::Compress),
            Self::ZoomIn
            | Self::ZoomOut
            | Self::ZoomBy(_)
            | Self::ZoomFit
            | Self::ZoomActual
            | Self::PanUp
            | Self::PanDown
            | Self::PanLeft
            | Self::PanRight
            | Self::NextImage
            | Self::PreviousImage
            | Self::CopyImage
            | Self::TogglePlayback
            | Self::ToggleFrameStrip
            | Self::ExportCurrentFrame
            | Self::ExportAllFrames
            | Self::ConvertAnimation
            | Self::SelectFrame(_)
            | Self::NextFrame
            | Self::PreviousFrame
            | Self::NextPage
            | Self::PreviousPage
            | Self::ToggleTiffThumbnails
            | Self::ExportCurrentPage
            | Self::ExportAllPages
            | Self::RotateViewCw
            | Self::RotateViewCcw
            | Self::RotateView180
            | Self::FlipViewHorizontal
            | Self::FlipViewVertical
            | Self::Export
            | Self::ExportAsPdf
            | Self::ExportWith(_)
            | Self::ToggleLoupe
            | Self::Crop
            | Self::CycleCropAspect
            | Self::ApplyCrop { .. }
            | Self::SelectRectangle
            | Self::SelectEllipse
            | Self::SelectLasso
            | Self::SelectSmartLasso
            | Self::SelectInstantAlpha
            | Self::InvertSelection
            | Self::CopySelection
            | Self::CutSelection
            | Self::DeleteSelection
            | Self::CropToSelection
            | Self::ZoomToSelection
            | Self::DeselectSelection
            | Self::RemoveBackground
            | Self::ToggleLiveText
            | Self::SelectAllText
            | Self::CopyText
            | Self::OpenResize
            | Self::OpenAdjustColor
            | Self::AutoLevels
            | Self::ResetAdjustColor
            | Self::CommitAdjustColor(_)
            | Self::ResizeTo { .. }
            | Self::AssignProfile
            | Self::ConvertProfile
            | Self::SoftProofProfile
            | Self::ToggleSoftProof
            | Self::CommitProfile { .. }
            | Self::ToggleSvgSource
            | Self::ToggleEdit
            | Self::Undo
            | Self::Redo
            | Self::CycleImageBackground
            | Self::SaveEdits
            | Self::SaveCopy
            | Self::RevertToSaved
            | Self::ShowLocationInMaps
            | Self::RemoveLocationInfo
            | Self::SelectRepresentation(_)
            | Self::ToggleDrawingLayer(_)
            | Self::MarkupSelect
            | Self::MarkupRectangle
            | Self::MarkupOval
            | Self::MarkupLine
            | Self::MarkupArrow
            | Self::MarkupInk
            | Self::MarkupPolygon
            | Self::MarkupStar
            | Self::MarkupBubble
            | Self::MarkupText
            | Self::MarkupLoupe
            | Self::CancelMarkupTool
            | Self::DeleteMarkupSelection
            | Self::CycleMarkupColor
            | Self::CycleMarkupFill
            | Self::CycleMarkupWidth
            | Self::CycleMarkupTextSize
            | Self::SetMarkupColor(_)
            | Self::SetMarkupFill(_)
            | Self::SetMarkupWidth(_)
            | Self::SetMarkupTextSize(_)
            | Self::EditMarkupText
            | Self::AddSignature
            | Self::PlaceSignature(_) => None,
        }
    }
}

/// What the ColorSync profile picker (#451) commits: the verb names the
/// mode; the profile itself rides the picker's list by index.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
pub(crate) enum ProfileMode {
    Assign,
    Convert,
    SoftProof,
}

/// PDF viewer verbs.
#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize)]
pub(crate) enum PdfCommand {
    /// Pick a second PDF and open the Compare tab (#599).
    CompareWithPdf,
    /// Open the step builder over this PDF (#605).
    RunPipeline,
    ZoomIn,
    ZoomOut,
    ZoomBy(f64),
    ZoomFit,
    /// Fit Page: persisted zoom mode fitting the whole page inside the
    /// viewport (width and height), re-fitting live on pane resize.
    ZoomFitPage,
    ZoomActual,
    /// Toggle the floating loupe magnifier (#462) over the current page.
    /// Dismissed by the same verb or by Escape (via CloseFind, which the
    /// `!Input` context already binds).
    ToggleLoupe,
    NextPage,
    PreviousPage,
    /// Go Back over the PDF's internal jump history (#436): the prior page
    /// recorded by internal link clicks and TOC bookmark jumps. Scoped to the
    /// PDF viewer so browser and directory history stay untouched; a silent
    /// no-op on an empty history.
    GoBack,
    /// Go Forward, symmetric to [`PdfCommand::GoBack`].
    GoForward,
    OpenFind,
    FindNext,
    FindPrevious,
    CloseFind,
    ToggleThumbnails,
    /// Toggle the document's read-only Table of Contents outline rail.
    ToggleBookmarks,
    ToggleNotes,
    /// Toggle the personal Bookmarks rail (#437): the user's own page marks,
    /// kept separately from the read-only Table of Contents outline.
    ToggleBookmarksRail,
    /// Legacy two-page spread toggle, kept for its existing shortcut: flips
    /// between Two Pages and Continuous Scroll (#437).
    ToggleTwoPage,
    /// Set the page layout mode (#437): Continuous Scroll, Single Page,
    /// Two Pages or Contact Sheet.
    SetLayout(omni_core::pdf_reading::PdfLayoutMode),
    /// Use Dark Appearance for PDF (#437): a live, non-destructive display
    /// transform over rastered pages; the file on disk is never modified.
    ToggleDarkAppearance,
    /// Add or remove the personal bookmark (#437) on the current page.
    ToggleBookmark,
    /// Name the personal bookmark on the current page.
    RenameBookmark,
    /// Switch page numbers between the document's logical labels and
    /// physical positions.
    ToggleLogicalPages,
    /// Cycle the PDF Metrics Inspector unit (#437):
    /// points → inches → centimeters → points.
    CycleMetricsUnit,
    EditPermissions,
    /// #590: direct password protection and removal.
    ProtectPdf,
    UnlockPdf,
    AddWatermark,
    EditPageLabels,
    AddPageNumbers,
    ExportPdf,
    ExportRotated,
    /// Split into several PDFs (#586).
    SplitPdf,
    /// Merge several PDFs (#592).
    MergePdfs,
    /// Resize pages to one paper size (#597).
    NormalizePageSizes,
    /// Tighten crop boxes to the ink (#597).
    AutoCropMargins,
    DuplicatePages,
    ReversePages,
    RotatePages180,
    /// Collate with a second PDF's pages (#600).
    InterleavePages,
    /// The thumbnail selection into new PDFs (#600).
    ExtractPages,
    MergePdf,
    ExportPng,
    ExportJpeg,
    /// `Convert From PDF` (#581), each opening the conversion sheet.
    ExportWebp,
    ExportTiff,
    ExtractEmbeddedImages,
    /// The document body as Markdown (#593), not its annotation notes.
    ExportMarkdown,
    /// An archival PDF/A-2b copy (#596).
    ExportPdfA,
    /// The body as Word, and its tables as a workbook or CSV (#608).
    ExportDocx,
    ExportTablesXlsx,
    ExportTablesCsv,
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
    /// Undo the most recent page edit (#438): restores exact page order,
    /// count and rotation from the worker's document snapshot. Bound to the
    /// global ⌘Z routing, which maps here only while page history exists.
    Undo,
    /// Redo the most recently undone page edit (#438).
    Redo,
    /// Delete the Thumbnail-rail selection (or the current page when nothing
    /// is selected). Refused on permission-restricted documents.
    DeletePages,
    /// Rotate the selection (or the current page) 90° counter-clockwise.
    RotatePagesLeft,
    /// Rotate the selection (or the current page) 90° clockwise.
    RotatePagesRight,
    Crop,
    CropPage,
    CropPages,
    CancelCrop,
    /// Insert a blank page after the selection's primary page (or after the
    /// current page).
    InsertBlankPage,
    /// Pick another PDF file and insert its pages after the selection's
    /// primary page (or after the current page).
    InsertPagesFromFile,
    /// Scan pages and insert them at the same place (#423).
    InsertPagesFromScanner,
    /// Select every page in the Thumbnail rail. No-op while the rail is
    /// closed.
    SelectAllPages,
    /// Atomic in-place save of the edited document (⌘S): the worker
    /// serializes the edited document and replaces the file only after
    /// re-verifying the on-disk stamp captured at open.
    SaveDocument,
    /// Discard every unsaved edit by reloading the document from disk.
    /// Confirmed with a prompt when the session is dirty.
    RevertToSaved,
    /// Serialize the current (edited) document into a never-overwrite
    /// sibling copy; the original file and the session's dirty state stay
    /// untouched.
    SaveCopy,
    /// Highlight the drag text selection (#442) in the chosen color,
    /// recording an undoable edit in the shared PDF edit session.
    HighlightSelection,
    /// Underline the drag text selection (#442).
    UnderlineSelection,
    /// Strikethrough the drag text selection (#442).
    StrikeoutSelection,
    /// Place a sticky note (#442) at the last canvas press point (or near
    /// the top left of the current page), then open its inline editor.
    AddStickyNote,
    /// Begin inline editing of the note at `(page, annotation index)`
    /// (#442) in the Highlights & Notes sidebar.
    BeginNoteEdit(u32, u32),
    /// Delete the annotation at `(page, annotation index)` (#442).
    DeleteMarkup(u32, u32),
    /// Move the annotation at `(page, annotation index)` (#442) to the
    /// next color in the local palette.
    RecolorMarkup(u32, u32),
    /// Cycle the color newly created markup uses (#442).
    CycleMarkupColor,
    /// Cycle the Highlights & Notes sidebar filter (#442):
    /// All → Notes → Highlights → All.
    CycleMarkupFilter,
    /// Serialize a flattened delivery copy (#442) — markup baked into page
    /// content — into a never-overwrite sibling PDF.
    SaveFlattenedCopy,
    /// #585: document properties, a stripped sibling, and personal
    /// bookmarks written into `/Outlines`.
    EditMetadata,
    StripMetadata,
    ExportBookmarksToOutlines,
    /// #582: the Compress PDF form of the conversion sheet.
    CompressPdf,
    /// #588: a repaired sibling copy of a damaged PDF.
    RepairPdf,
    // Canvas drawing tools (#443). Each verb toggles its tool; drawing
    // happens by dragging directly on the page. The shape joins the shared
    // PDF edit session as an undoable `AddShape` op.
    /// Toggle the rectangle tool.
    DrawRectangle,
    /// Toggle the square tool (drag stays equal-sized).
    DrawSquare,
    /// Toggle the oval tool.
    DrawOval,
    /// Toggle the circle tool (drag stays equal-sized).
    DrawCircle,
    /// Toggle the straight-line tool.
    DrawLine,
    /// Toggle the arrow tool (shaft plus a two-stroke head).
    DrawArrow,
    /// Toggle the freehand ink tool (a bounded point list).
    DrawInk,
    /// Place polygon vertices; Enter or a double-click closes it.
    DrawPolygon,
    DrawStar,
    DrawBubble,
    DrawText,
    DrawLoupe,
    /// Read freehand sketches as lines, rectangles, ovals and polygons.
    ToggleSmartShapes,
    /// Restyle the selected shape.
    CycleShapeFill,
    CycleShapeWidth,
    CycleShapeTextSize,
    /// Set markup style explicitly from the shared Style popover (#722).
    /// No palette rows; the popover's swatches and chips dispatch them.
    SetMarkupColor(usize),
    SetShapeFill(Option<usize>),
    SetShapeWidth(u8),
    SetShapeTextSize(u8),
    EditShapeText,
    /// Delete the selected shape or signature.
    DeleteMarkupSelection,
    /// Deactivate the drawing tool and clear any draft or shape selection.
    CancelDrawTool,
    /// Toggle the redact tool (#445): dragging a rectangle on the page
    /// marks a pending region for permanent redaction.
    RedactRegion,
    /// Mark the selected text for permanent redaction (#445), one region
    /// per selected line.
    RedactSelection,
    /// #594: find patterns on every page and mark the reviewed hits.
    SearchAndRedact,
    /// #598: a cryptographic signature from a certificate.
    SignWithCertificate,
    /// Open the explicit redaction confirmation (#445), naming the
    /// pending regions and pages and what a confirmed save destroys.
    /// Nothing is scrubbed until one of its save buttons runs.
    ApplyRedactions,
    /// Save a never-overwrite sibling whose marked regions hold no
    /// recoverable text (#445), via the same explicit confirmation. The
    /// original file stays untouched.
    SaveRedactedCopy,
    /// Remove the pending redaction mark at `(page, index)` (#445).
    DeleteRedaction(u32, usize),
    /// Delete the canvas shape at `(page, index)` (#443).
    DeleteShape(u32, usize),
    /// Cycle the canvas shape at `(page, index)` to the next palette
    /// color (#443).
    RecolorShape(u32, usize),
    /// Open the signature capture panel (#444): draw in the box or type a
    /// name, save into the encrypted local library, and list, place or
    /// delete saved signatures.
    CaptureSignature,
    /// Capture a signature from an iPhone or iPad photo (#444).
    CaptureSignatureFromDevice,
    /// Capture a signature with the Mac's camera (#444).
    CaptureSignatureFromCamera,
    /// Place saved signature `index` from the library at the center of the
    /// page being viewed (#444), as an undoable markup object.
    PlaceSavedSignature(usize),
    /// Permanently delete saved signature `index` from the encrypted
    /// library (#444). Already-placed copies on pages are unaffected.
    DeleteSavedSignature(usize),
    /// Delete the placed signature at `(page, index)` (#444).
    DeleteSignature(u32, usize),
    // --- Interactive form filling (#446) ---
    /// Move the form-layer focus to the next field in document tab order
    /// (Tab). Wraps; the first Tab focuses the first field.
    NextFormField,
    /// Move the form-layer focus to the previous field (Shift-Tab).
    PreviousFormField,
    /// Space / Enter on the focused form field: toggle a checkbox or
    /// radio, or open a choice menu. A no-op without a focused field.
    ToggleFocusedFormField,
    /// Commit the open form-field editor (Enter inside the input).
    CommitFormField,
    /// Cancel the open form-field or overlay editor without writing
    /// (Escape inside the input).
    CancelFormField,
    /// Arrow keys on a focused dropdown or list step its selection.
    StepFormChoice(i32),
    /// An editing key a focused form field keeps from the document.
    IgnoreFormKey,
    /// Detect Form Fields: scan the flat PDF for ruled blanks and place
    /// editable text overlays over them (#446).
    DetectFormFields,
    /// Delete the flat-form overlay currently being edited (#446).
    DeleteFormOverlay,
}

/// Spreadsheet viewer verbs. Move and extend carry their row/column deltas.
/// `ZoomBy` carries a continuous pinch factor (issue #217), so this enum is
/// not `Eq`.
#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize)]
pub(crate) enum SheetCommand {
    /// Open the in-viewer Export copy panel (#664); never closes it.
    ExportCopy,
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
    /// Commit the open inline cell edit and move the selection down (#417).
    /// Bound to Enter while the cell-edit input is focused; the movement
    /// decision comes from `omni_core::sheet_edit::commit_move`.
    CommitCellEditDown,
    /// Commit the open inline cell edit and move the selection right,
    /// wrapping to the next visual row's first cell (#417). Bound to Tab
    /// while the cell-edit input is focused.
    CommitCellEditRight,
    /// Cancel the open inline cell edit, restore the pre-edit value and
    /// refocus the grid (#417). Bound to Escape while the cell-edit input
    /// is focused.
    CancelCellEdit,
    /// Move the shared edit session into the formula-bar slot (#419). An
    /// open session re-hosts with its draft and text undo intact; without
    /// one, the bar opens a preserved session on the active cell seeded
    /// with the raw value (formula text when present). Bound to ⌘E on the
    /// sheet, with the same registry row driving palette and context menu.
    FocusFormulaBar,
    /// Move the shared edit session back into the cell overlay and refocus
    /// the grid without committing or losing the draft (#419). No default
    /// keybinding.
    FocusGrid,
    /// Undo one cell edit, paste or structural change (⌘Z on the grid).
    Undo,
    /// Redo it (⌘⇧Z on the grid).
    Redo,
    /// Insert a row above the selection head's row (#529). No default
    /// keybinding.
    InsertRow,
    /// Delete the selection head's row and shift the rest up (#529).
    DeleteRow,
    /// Insert a column left of the selection head's column (#529).
    InsertColumn,
    /// Delete the selection head's column and shift the rest left (#529).
    DeleteColumn,
    /// Step to the next find match, wrapping at the end (#530).
    FindNext,
    /// Step to the previous find match, wrapping at the start (#530).
    FindPrevious,
    /// Jump toward a used-range edge (#531): `(-1|0|1, -1|0|1)` moves to
    /// the first or last visible row or column, keeping the other axis.
    JumpEdge(i32, i32),
    /// Open the Tools panel with the go-to-address field focused (#531).
    GoToCell,
    /// Jump to the address typed into the go-to field (#531).
    CommitGoTo,
    /// Toggle the Find & Sort tools panel (#726).
    FindAndSort,
    /// Parse TSV from the clipboard for confirmation and paste (#726).
    PasteTsv,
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
    /// Save edit-buffer changes back to the document atomically.
    SaveEdits,
    /// Undo or redo one step of the draft: typing, formatting and structure
    /// share a history (#534).
    Undo,
    Redo,
    /// Toggle inline formatting over the selection (#534).
    Bold,
    Italic,
    Underline,
    Strikethrough,
    /// Step the touched paragraphs through title, headings and body text.
    CycleHeading,
    /// Step the touched paragraphs through bulleted, numbered and no list.
    ToggleList,
    /// Set the touched paragraphs to an explicit heading level: `0` is the
    /// title, `1..=6` the heading levels (#405).
    SetHeading(u8),
    /// Revert the touched paragraphs to body text (#405).
    ClearHeading,
    /// Put the touched body paragraphs into an explicit list kind (#405).
    SetListKind(omni_core::document_text::ListKind),
    /// Take the touched paragraphs out of any list (#405).
    ClearList,
    /// Open the find bar, seeded with the selection (#549).
    OpenFind,
    CloseFind,
    FindNext,
    FindPrevious,
    ToggleMatchCase,
    /// Replace the selected match and move on to the next.
    ReplaceMatch,
    /// Replace every match as one undo step.
    ReplaceAll,
    /// Add an empty paragraph after the current one (#552).
    AddParagraph,
    /// Remove the paragraphs the selection touches (#552).
    RemoveParagraph,
    /// Select the text of the next or previous table cell (#555).
    NextCell,
    PreviousCell,
    /// Empty the current table cell.
    ClearCell,
}

impl DocCommand {
    /// Structural verbs, offered only when the document can be saved.
    pub(crate) const fn is_structural(self) -> bool {
        matches!(self, Self::AddParagraph | Self::RemoveParagraph)
    }

    /// Table cell verbs, offered only when the document can be saved and has
    /// a table.
    pub(crate) const fn is_cell(self) -> bool {
        matches!(self, Self::NextCell | Self::PreviousCell | Self::ClearCell)
    }

    /// Inline formatting and paragraph-style verbs (#405): they only change
    /// the draft, so a copy-only document renders them disabled like the
    /// structural ones — only an exported copy can keep their effect.
    pub(crate) const fn is_formatting(self) -> bool {
        matches!(
            self,
            Self::Bold
                | Self::Italic
                | Self::Underline
                | Self::Strikethrough
                | Self::CycleHeading
                | Self::ToggleList
                | Self::SetHeading(_)
                | Self::ClearHeading
                | Self::SetListKind(_)
                | Self::ClearList
        )
    }

    /// Verbs that act on the draft and only exist in Edit mode.
    pub(crate) const fn needs_edit_mode(self) -> bool {
        match self {
            Self::Undo
            | Self::Redo
            | Self::Bold
            | Self::Italic
            | Self::Underline
            | Self::Strikethrough
            | Self::CycleHeading
            | Self::ToggleList
            | Self::SetHeading(_)
            | Self::ClearHeading
            | Self::SetListKind(_)
            | Self::ClearList
            | Self::OpenFind
            | Self::CloseFind
            | Self::FindNext
            | Self::FindPrevious
            | Self::ToggleMatchCase
            | Self::ReplaceMatch
            | Self::ReplaceAll
            | Self::AddParagraph
            | Self::RemoveParagraph
            | Self::NextCell
            | Self::PreviousCell
            | Self::ClearCell => true,
            Self::ZoomIn
            | Self::ZoomOut
            | Self::ZoomBy(_)
            | Self::ZoomActual
            | Self::ToggleEdit
            | Self::Review(_)
            | Self::Export(_)
            | Self::SaveEdits => false,
        }
    }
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
    ExportArtwork,
    /// `ConvertSheet` with every encoding option, trimmed to the selection.
    ConvertWithOptions,
    /// Export each marker, cue or chapter span as a numbered track (#640).
    SplitByMarkers,
    CopyDetails,
    NextTrack,
    NextChannel,
    SetLoop,
    AddMarker,
    NextMarker,
    LoopChapter,
    ToggleSpectrum,
    CancelExport,
    /// `[` — pin the selection start at the playhead.
    SetSelectionStart,
    /// `]` — pin the selection end at the playhead.
    SetSelectionEnd,
    /// `Escape` — clear the selection.
    ClearSelection,
    // #371: Edit-mode buffer verbs. One registry truth — the Edit toolbar
    // buttons, palette rows, Inspector transforms, ⌘X/⌘C/⌘V/⌘Z shortcuts and
    // context menus all dispatch through these variants.
    Cut,
    Copy,
    Paste,
    Trim,
    Normalize,
    FadeIn,
    FadeOut,
    Undo,
    Redo,
    SelectAll,
}

/// AVKit transport commands. The palette uses `SeekTo(0)` for Seek to Start.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
pub(crate) enum VideoCommand {
    PlayPause,
    /// Relative seek one step backwards.
    SeekBackward,
    /// Relative seek one step forwards.
    SeekForward,
    /// Absolute seek to a millisecond position from the start.
    SeekTo(u64),
    /// Runtime-only In/Out markers at the playhead (#627).
    SetTrimStart,
    SetTrimEnd,
    ClearTrim,
    /// Open `ConvertSheet` for a trimmed copy, the audio track or one frame.
    Trim,
    ExtractAudio,
    CaptureFrame,
    /// `ConvertSheet` pre-selected to MP4, remuxing when possible (#638).
    ConvertToMp4,
    /// Animated GIF or WebP, subtitles and watermark sheets (#648).
    ExportGif,
    AddSubtitles,
    Watermark,
}

impl VideoCommand {
    /// Verbs only AVFoundation can serve (MP4, MOV and M4V).
    pub(crate) const fn needs_native(self) -> bool {
        matches!(
            self,
            Self::SetTrimStart | Self::SetTrimEnd | Self::ClearTrim | Self::CaptureFrame
        )
    }

    /// Verbs that need a file AVFoundation can edit, unlike transport.
    pub(crate) const fn edits_file(self) -> bool {
        matches!(
            self,
            Self::SetTrimStart
                | Self::SetTrimEnd
                | Self::ClearTrim
                | Self::Trim
                | Self::ExtractAudio
                | Self::CaptureFrame
                | Self::ExportGif
                | Self::AddSubtitles
                | Self::Watermark
                | Self::ConvertToMp4
        )
    }
}

/// EPUB viewer verbs (#475).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
pub(crate) enum EpubCommand {
    /// Previous chapter in the picker's order, clamped at the start.
    PreviousChapter,
    /// Next chapter, clamped at the end.
    NextChapter,
    /// Copy the chapter text selection (#394) to the clipboard in reading
    /// order. Silent no-op with no selection; read-only.
    CopySelection,
    /// Export the whole book as a bounded PDF (#384) to a new path.
    ExportPdf,
    /// Export the whole book through WebKit, keeping headings, styles,
    /// Unicode and pictures (#635).
    ExportRichPdf,
    /// Export as plain text (#398) to a new path.
    ExportText(EpubExportScope),
    /// Export as Markdown (#398) to a new path.
    ExportMarkdown(EpubExportScope),
    /// Flip between the chapter-picker surface and focused reading (#395);
    /// runtime-only per tab.
    ToggleFocusedReading,
    /// Per-book reader preferences (#396), persisted in the book's sidecar.
    IncreaseFontSize,
    DecreaseFontSize,
    CycleFontFamily,
    CycleAppearance,
}

/// Scope of an EPUB text/Markdown export (#398): the whole book in reading
/// order, or the chapter the reading surface is currently showing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
pub(crate) enum EpubExportScope {
    Book,
    Chapter,
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize)]
pub(crate) enum Model3dCommand {
    View(omni_core::model3d::CameraPreset),
    ToggleDoubleSided,
    Shaded,
    Wireframe,
    /// The CPU rasterizer instead of SceneKit.
    Software,
    RealityKit,
    /// OpenUSD's Storm, as shipped in macOS.
    Storm,
    /// This app's Metal path tracer.
    RayTraced,
    ZoomBy(f64),
    /// #457: open or close the bounded text source view beside the live
    /// render (UTF-8 text 3D formats only; gated per tab in
    /// `command_applies` and per file at toggle time).
    ToggleSourceSplit,
    /// #457: export the current viewport render as a never-overwrite
    /// sibling PNG. Runs in the shell against the view's latest frame.
    ExportSnapshotPng,
    /// #457: hand the asset to the system's spatial preview when the host
    /// macOS environment reports Vision Pro availability (gated in
    /// `command_applies`).
    PreviewOnVisionPro,
    /// #458: arm or disarm click-to-annotate. While armed, a click that
    /// probes the surface pins an annotation at the hit.
    ToggleAnnotationTool,
    /// #458: toggle orbiting around the picked surface point instead of the
    /// pivot. While armed, a surface click re-aims the orbit target.
    ToggleOrbitTarget,
    /// #458: delete the annotation currently selected in the side list.
    DeleteSelectedAnnotation,
    /// #458: write the session annotations to a never-overwrite JSON
    /// sidecar beside the asset; reloads read it back.
    SaveAnnotationsCopy,
    /// #458: add a second local 3D file read-only into the viewport for
    /// scale/alignment comparison. Shell-level (file prompt + background
    /// load) in `Workspace::run`, like ExportSnapshotPng.
    CompareWithFile,
    /// #458: remove the comparison model from the viewport.
    ClearComparison,
}

impl Model3dCommand {
    /// The renderer this command switches to.
    pub(crate) fn renderer(&self) -> Option<omni_core::model3d::Renderer> {
        use omni_core::model3d::Renderer;
        Some(match self {
            Self::Shaded => Renderer::Automatic,
            Self::Wireframe => Renderer::Wireframe,
            Self::Software => Renderer::Software,
            Self::RealityKit => Renderer::RealityKit,
            Self::Storm => Renderer::Storm,
            Self::RayTraced => Renderer::RayTraced,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize)]
pub(crate) enum SlidesCommand {
    NextSlide,
    PreviousSlide,
    /// Show or hide the speaker notes.
    ToggleNotes,
}

/// Score viewer verbs (#668), named as the PDF viewer's where they match.
#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize)]
pub(crate) enum ScoreCommand {
    NextPage,
    PreviousPage,
    ZoomIn,
    ZoomOut,
    ZoomBy(f64),
    /// Fit Width.
    ZoomFit,
    ZoomFitPage,
    ZoomActual,
    /// Continuous, Single Page or Two Pages.
    SetLayout(omni_core::pdf_reading::PdfLayoutMode),
    /// Open the entry field for a page number, or for a measure number or
    /// rehearsal mark.
    GoToPage,
    GoToMeasure,
    CommitGoTo,
    /// Close the entry field, else the problem list.
    Dismiss,
    /// Jump to a measure by its index in the score. No palette row; the
    /// outline and the problem list dispatch it.
    ShowMeasure(usize),
    ToggleProblems,
    Playback(PlaybackCommand),
}

/// Practice playback of a score (#669). What is "this measure" is where the
/// playhead stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
pub(crate) enum PlaybackCommand {
    PlayPause,
    ReturnToStart,
    Slower,
    Faster,
    OriginalTempo,
    LoopStart,
    LoopEnd,
    ClearLoop,
    /// Click one bar before playing.
    ToggleCountIn,
    /// By the part's index. No palette rows; the Inspector dispatches them.
    ToggleMute(usize),
    ToggleSolo(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize)]
pub(crate) enum CompareCommand {
    NextChange,
    PreviousChange,
    ToggleChanges,
    ExportReport,
    ZoomIn,
    ZoomOut,
    ZoomFit,
    Reload,
    ShowTextDiff,
    ShowOverlay,
    ShowSideBySide,
    ToggleDiffsOnly,
    ToggleScrollLock,
    OffsetEarlier,
    OffsetLater,
    NextPage,
    PreviousPage,
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize)]
pub(crate) enum FontCommand {
    /// Page through the character set.
    NextCharacters,
    PreviousCharacters,
    /// Step through the faces of a collection.
    NextFace,
    PreviousFace,
    /// Back to the default preview sentence.
    ResetPreview,
}

/// The wrapped viewer command: the payload names its owning viewer by type.
#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize)]
pub(crate) enum ViewerCommand {
    Model3d(Model3dCommand),
    Image(ImageViewCommand),
    Pdf(PdfCommand),
    Sheet(SheetCommand),
    Audio(AudioCommand),
    Doc(DocCommand),
    Video(VideoCommand),
    Epub(EpubCommand),
    Font(FontCommand),
    Slides(SlidesCommand),
    Score(ScoreCommand),
    Compare(CompareCommand),
}

impl ViewerCommand {
    /// Typed owning viewer kind from `omni-core`.
    pub(crate) const fn kind(&self) -> omni_core::ViewerKind {
        match self {
            Self::Model3d(_) => omni_core::ViewerKind::Model3d,
            Self::Image(_) => omni_core::ViewerKind::Image,
            Self::Pdf(_) => omni_core::ViewerKind::Pdf,
            Self::Sheet(_) => omni_core::ViewerKind::Sheet,
            Self::Audio(_) => omni_core::ViewerKind::Audio,
            Self::Doc(_) => omni_core::ViewerKind::Doc,
            Self::Video(_) => omni_core::ViewerKind::Video,
            Self::Epub(_) => omni_core::ViewerKind::Epub,
            Self::Font(_) => omni_core::ViewerKind::Font,
            Self::Slides(_) => omni_core::ViewerKind::Slides,
            Self::Score(_) => omni_core::ViewerKind::Score,
            Self::Compare(_) => omni_core::ViewerKind::Compare,
        }
    }

    /// The key context the owning viewer's surface carries, used to resolve
    /// this command's shortcut label.
    pub(crate) const fn key_context(&self) -> &'static str {
        use crate::command_registry as keys;
        match self {
            Self::Model3d(_) => keys::KEY_CTX_MODEL3D,
            Self::Image(_) => keys::KEY_CTX_IMAGE,
            Self::Pdf(_) => keys::KEY_CTX_PDF,
            Self::Sheet(_) => keys::KEY_CTX_SHEET,
            Self::Audio(_) => keys::KEY_CTX_AUDIO,
            Self::Doc(command) if command.needs_edit_mode() => keys::KEY_CTX_DOC_EDIT,
            Self::Doc(_) => keys::KEY_CTX_DOC,
            Self::Video(_) => keys::KEY_CTX_VIDEO,
            Self::Epub(_) => keys::KEY_CTX_EPUB,
            Self::Font(_) => keys::KEY_CTX_FONT,
            Self::Slides(_) => keys::KEY_CTX_SLIDES,
            Self::Score(_) => keys::KEY_CTX_SCORE,
            Self::Compare(_) => keys::KEY_CTX_COMPARE,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ImageViewCommand, ProfileMode};
    use omni_core::media_transforms::MediaPreset;

    #[test]
    fn transform_variants_map_to_same_named_presets() {
        let pairs = [
            (ImageViewCommand::ConvertToPng, MediaPreset::ConvertToPng),
            (ImageViewCommand::ConvertToJpeg, MediaPreset::ConvertToJpeg),
            (ImageViewCommand::ConvertToWebP, MediaPreset::ConvertToWebP),
            (ImageViewCommand::Resize50, MediaPreset::Resize50),
            (ImageViewCommand::Resize25, MediaPreset::Resize25),
            (ImageViewCommand::Rotate90Cw, MediaPreset::Rotate90Cw),
            (ImageViewCommand::Rotate90Ccw, MediaPreset::Rotate90Ccw),
            (ImageViewCommand::Rotate180, MediaPreset::Rotate180),
            (ImageViewCommand::CropSquare, MediaPreset::CropSquare),
            (ImageViewCommand::StripMetadata, MediaPreset::StripMetadata),
            (ImageViewCommand::Compress, MediaPreset::Compress),
        ];
        for (command, expected) in pairs {
            assert_eq!(command.preset(), Some(expected), "{command:?}");
        }
    }

    #[test]
    fn view_verbs_have_no_preset() {
        let verbs = [
            ImageViewCommand::ZoomIn,
            ImageViewCommand::ZoomOut,
            ImageViewCommand::ZoomBy(1.25),
            ImageViewCommand::ZoomFit,
            ImageViewCommand::ZoomActual,
            ImageViewCommand::PanUp,
            ImageViewCommand::PanDown,
            ImageViewCommand::PanLeft,
            ImageViewCommand::PanRight,
            ImageViewCommand::NextImage,
            ImageViewCommand::PreviousImage,
            ImageViewCommand::CopyImage,
            ImageViewCommand::TogglePlayback,
            ImageViewCommand::ToggleFrameStrip,
            ImageViewCommand::ExportCurrentFrame,
            ImageViewCommand::ExportAllFrames,
            ImageViewCommand::ConvertAnimation,
            ImageViewCommand::SelectFrame(1),
            ImageViewCommand::NextFrame,
            ImageViewCommand::PreviousFrame,
            ImageViewCommand::RotateViewCw,
            ImageViewCommand::RotateViewCcw,
            ImageViewCommand::RotateView180,
            ImageViewCommand::FlipViewHorizontal,
            ImageViewCommand::FlipViewVertical,
            ImageViewCommand::ToggleEdit,
            ImageViewCommand::Undo,
            ImageViewCommand::Redo,
            ImageViewCommand::CycleImageBackground,
            ImageViewCommand::SaveEdits,
            ImageViewCommand::SaveCopy,
            ImageViewCommand::RevertToSaved,
            ImageViewCommand::Export,
            ImageViewCommand::ToggleLoupe,
            ImageViewCommand::Crop,
            ImageViewCommand::OpenResize,
            ImageViewCommand::OpenAdjustColor,
            ImageViewCommand::AutoLevels,
            ImageViewCommand::ResetAdjustColor,
            ImageViewCommand::ToggleSvgSource,
            ImageViewCommand::SelectRepresentation(1),
            ImageViewCommand::AssignProfile,
            ImageViewCommand::ConvertProfile,
            ImageViewCommand::SoftProofProfile,
            ImageViewCommand::ToggleSoftProof,
            ImageViewCommand::RemoveBackground,
            ImageViewCommand::ToggleLiveText,
            ImageViewCommand::SelectAllText,
            ImageViewCommand::CopyText,
            ImageViewCommand::CommitProfile {
                mode: ProfileMode::Assign,
                index: 0,
            },
        ];
        for verb in verbs {
            assert_eq!(verb.preset(), None, "{verb:?}");
        }
    }

    #[test]
    fn every_preset_row_in_the_registry_is_a_preset_command() {
        // Palette rows tagged as image transforms carry a command whose
        // `preset()` matches the transform set — the registry and the
        // bijection cannot drift apart.
        let transform_commands: Vec<_> = crate::command_registry::PALETTE_COMMANDS
            .iter()
            .filter_map(|spec| match spec.command {
                crate::commands::Command::Viewer(crate::viewer_commands::ViewerCommand::Image(
                    image_cmd,
                )) => image_cmd.preset().map(|_| spec.command),
                _ => None,
            })
            .collect();
        assert_eq!(transform_commands.len(), 11);
    }
}
