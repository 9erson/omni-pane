//! Single declarative command registry: palette rows, applicability scopes
//! (typed with [`omni_core::ViewerKind`]), shared key-context constants,
//! global default shortcuts, and viewer context bindings.

use crate::browser::BrowserCommand;
use crate::commands::Command;
use crate::editor_find::FindVerb;
use crate::viewer_commands::Model3dCommand;
use crate::viewer_commands::{
    AudioCommand, CompareCommand, DocCommand, EpubCommand, EpubExportScope, ImageViewCommand,
    PdfCommand, PlaybackCommand, ScoreCommand, SheetCommand, SlidesCommand, VideoCommand,
    ViewerCommand,
};
#[cfg(test)]
use omni_core::MediaState;
use omni_core::model3d::CameraPreset;
use omni_core::pdf_reading::PdfLayoutMode;
use omni_core::{Resource, Tab, ViewerKind};
use std::path::Path;

/// #218: browser tab surface. Attached only by the Browser view, so its
/// bindings never shadow editors, directory tabs or other viewers.
pub(crate) const KEY_CTX_BROWSER: &str = "Browser";
pub(crate) const KEY_CTX_IMAGE: &str = "ImageViewer";
/// The image canvas with no text field (Adjust Size) focused, for bare keys
/// that fields need to type.
const KEY_CTX_IMAGE_CANVAS: &str = "ImageViewer && !Input";
/// The full-screen slideshow overlay (#462); it owns focus while showing,
/// so its bindings never collide with the hidden tab's own keys.
pub(crate) const KEY_CTX_SLIDESHOW: &str = "Slideshow";
pub(crate) const KEY_CTX_PDF: &str = "PdfViewer";
pub(crate) const KEY_CTX_PDF_SEARCH: &str = "PdfSearch";
pub(crate) const KEY_CTX_SHEET: &str = "SheetViewer";
pub(crate) const KEY_CTX_AUDIO: &str = "AudioViewer";
pub(crate) const KEY_CTX_DOC: &str = "DocViewer";
/// Wrapper of the document editor's text field (#534), so the document's
/// other inputs keep their own keys. Bindings use the descendant form: it
/// matches at the field's depth, where context-free globals also rank.
pub(crate) const KEY_CTX_DOC_EDIT: &str = "DocEdit";
pub(crate) const KEY_CTX_DOC_EDIT_INPUT: &str = "DocEdit > Input";
/// The document's find bar (#549), isolated from the editor's bindings.
pub(crate) const KEY_CTX_DOC_FIND: &str = "DocFind";
pub(crate) const KEY_CTX_DOC_FIND_INPUT: &str = "DocFind > Input";
pub(crate) const KEY_CTX_MODEL3D: &str = "Model3dViewer";
pub(crate) const KEY_CTX_FONT: &str = "FontViewer";
pub(crate) const KEY_CTX_SLIDES: &str = "SlidesViewer";
pub(crate) const KEY_CTX_SCORE: &str = "ScoreViewer";
pub(crate) const KEY_CTX_SCORE_NON_INPUT: &str = "ScoreViewer && !Input";
/// The Go to Page / Go to Measure field (#668).
pub(crate) const KEY_CTX_SCORE_GOTO: &str = "ScoreGoTo";
pub(crate) const KEY_CTX_SCORE_GOTO_INPUT: &str = "ScoreGoTo > Input";
/// The Compare PDF tab (#599).
pub(crate) const KEY_CTX_COMPARE: &str = "CompareViewer";
/// #407: the video viewer surface; its palette rows carry no bindings.
pub(crate) const KEY_CTX_VIDEO: &str = "VideoViewer";
/// EPUB viewer surface (#383, #475).
pub(crate) const KEY_CTX_EPUB: &str = "EpubReader";
/// #394: ⌘C under the reader's own non-input context, so a focused edit
/// input (chapter search fields etc.) keeps its own copy.
pub(crate) const KEY_CTX_EPUB_NON_INPUT: &str = "EpubReader && !Input";
pub(crate) const KEY_CTX_FIND_ROOTS: &str = "FindRoots";
pub(crate) const KEY_CTX_FILES: &str = "Files";
/// Wrapper of every text editor pane; editor shortcuts scope to its input.
pub(crate) const KEY_CTX_EDITOR: &str = "TextEditor";
pub(crate) const KEY_CTX_EDITOR_INPUT: &str = "TextEditor > Input";
/// Wrapper of the editor find bar (#502).
pub(crate) const KEY_CTX_EDITOR_FIND: &str = "EditorFind";
pub(crate) const KEY_CTX_EDITOR_FIND_INPUT: &str = "EditorFind > Input";
pub(crate) const KEY_CTX_EDITOR_REPLACE: &str = "EditorReplace";
pub(crate) const KEY_CTX_EDITOR_REPLACE_INPUT: &str = "EditorReplace > Input";

pub(crate) const KEY_CTX_PDF_NON_INPUT: &str = "PdfViewer && !Input";
/// Inline HUD-pill edit inputs (zoom % / page jump) inside the PDF viewer.
pub(crate) const KEY_CTX_PDF_EDIT_INPUT: &str = "PdfHudEdit";
/// #446: the inline form-field editor hosted inside a page card. Its
/// Tab / Enter / Escape rows outrank the plain `PdfViewer && !Input`
/// bindings because the deeper context wins, mirroring the sheet's
/// cell-edit contexts.
pub(crate) const KEY_CTX_PDF_FORM_FOCUS: &str = "PdfViewer && PdfFormFocus";
/// The viewer surface's context while a form field holds keyboard focus.
pub(crate) const KEY_CTX_PDF_FORM_SURFACE: &str = "PdfViewer PdfFormFocus";
pub(crate) const KEY_CTX_PDF_FORM_EDIT: &str = "PdfFormEdit";
pub(crate) const KEY_CTX_PDF_FORM_EDIT_INPUT: &str = "PdfFormEdit > Input";
pub(crate) const KEY_CTX_PDF_SEARCH_INPUT: &str = "PdfSearch > Input";
pub(crate) const KEY_CTX_SHEET_NON_INPUT: &str = "SheetViewer && !Input";
/// Wrapper context of the sheet find field (#530); its binding rows use
/// [`KEY_CTX_SHEET_FIND_INPUT`] to outrank the input's own Enter.
pub(crate) const KEY_CTX_SHEET_FIND: &str = "SheetFind";
pub(crate) const KEY_CTX_SHEET_FIND_INPUT: &str = "SheetFind > Input";
/// The go-to-address field, isolated the same way (#531).
pub(crate) const KEY_CTX_SHEET_GOTO: &str = "SheetGoTo";
pub(crate) const KEY_CTX_SHEET_GOTO_INPUT: &str = "SheetGoTo > Input";
/// The inline cell-edit input wrapper inside the sheet viewer (#417). The
/// descendant form matches at the input node's depth, equal to the input's
/// own bindings, so the later-registered commit/cancel rows win the
/// same-keystroke race (Enter, Tab, Escape would otherwise newline,
/// indent or clear the draft first).
pub(crate) const KEY_CTX_SHEET_EDIT_INPUT: &str = "SheetCellEdit > Input";
/// The key context the cell-edit input's wrapper element carries; the
/// binding rows use [`KEY_CTX_SHEET_EDIT_INPUT`] so the predicate's depth
/// matches the input's own bindings and the later registration wins.
pub(crate) const KEY_CTX_SHEET_EDIT_PRIMARY: &str = "SheetCellEdit";
pub(crate) const KEY_CTX_VIDEO_NON_INPUT: &str = "VideoViewer && !Input";
pub(crate) const KEY_CTX_AUDIO_NON_INPUT: &str = "AudioViewer && !Input";
pub(crate) const KEY_CTX_FILES_NON_INPUT: &str = "Files && !Input";

/// Where a registered command is applicable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum CommandScope {
    ArchiveListing,
    Always,
    Directory,
    Terminal,
    Editor,
    /// Editor documents that are neither HTML nor Markdown.
    PlainEditor,
    /// Editor documents, and audio, which has no save row of its own.
    SaveShared,
    /// Browser tabs and HTML and Markdown documents: what has a page to shoot.
    Capturable,
    /// JSON rewrite/validate verbs: accept JSON-sniffing scratchpads.
    JsonEditor,
    /// Run Python Script: file-backed `.py` documents only (`.pyi` stubs
    /// and unsaved scratchpads excluded).
    PythonEditor,
    Markdown,
    MarkdownSource,
    /// HTML mode and source verbs: editor documents whose path-derived
    /// language is HTML.
    HtmlEditor,
    /// Preview, Edit and Split of a score whose MusicXML is plain text.
    ScoreSource,
    /// A score inside an `.mxl` package.
    PackedScore,
    /// Any score that was read: plain or packed.
    Score,
    /// Explorer commands gated on explorer visibility and a current selection.
    ExplorerSelection,
    /// Creation and Paste verbs (#494): a Files surface is present (visible
    /// Explorer sidebar or active directory tab), no selection required.
    FilesSurface,
    /// Copy Path / Copy POSIX Path: a copyable path target exists — the
    /// active tab exposes a filesystem path, or a visible Explorer holds a
    /// selection. Target resolution decides what actually copies.
    CopyPathTarget,
    /// Unified external handoffs (#321): a resolved handoff target exists
    /// on disk — file or folder. Evaluated from `resolve_file_targets`.
    FileOrFolderTarget,
    /// `Open With…` only (#332/#336): at least one resolved target exists
    /// and every one is an existing regular file — never a folder or a
    /// missing item, so no partial launch.
    FileTarget,
    /// Browser navigation verbs (#218): the active tab is a browser tab.
    Browser,
    /// Unified Print (#459): the active tab is printable — a Browser tab,
    /// or a media viewer of the Image or Pdf kind. Terminal, Directory and
    /// the other viewer kinds never show the row.
    Printable,
    /// New from Clipboard (#460): the macOS pasteboard offers importable
    /// image or PDF data (a PNG, TIFF, JPEG or PDF flavor whose bytes pass
    /// the magic-number probe), so the command is honestly absent — not
    /// merely failing at dispatch — on any other clipboard. Independent of
    /// the active tab: the command creates a tab, it does not act on one.
    ClipboardMedia,
    Viewer(ViewerKind),
    /// DOCX-only viewer verbs (#402): the active tab is a doc tab whose file
    /// carries the `.docx` extension, so review panels and Word exports stay
    /// off ODT tabs while shared doc rows remain.
    DocxDocument,
    /// Title-capable doc verbs (#405): the active tab is a doc tab whose
    /// format can store a title heading (DOCX and RTF; ODT refuses a title
    /// at save), so the explicit Title row stays off ODT tabs.
    TitledDocument,
    /// Edit and save verbs (#542): the active tab is a doc tab. Every doc
    /// format is editable (#402/#404); per-format refusals surface at save.
    EditableDocument,
    /// Local speech verbs (#464): the active tab carries readable text —
    /// an editor buffer, or the Doc / Markdown / Pdf / Epub viewers. The
    /// media viewers without readable text, terminals, directories,
    /// browsers and legacy paged-file tabs never show the rows.
    Speakable,
}

/// What the Files surfaces and score documents offer the applicability gate.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct FilesGate {
    pub(crate) archive_listing: bool,
    pub(crate) selection: bool,
    pub(crate) surface: bool,
    pub(crate) score: crate::score_source::ScoreGate,
}

/// A selection implies a surface to hold it.
impl From<bool> for FilesGate {
    fn from(selection: bool) -> Self {
        Self {
            selection,
            surface: selection,
            archive_listing: false,
            score: Default::default(),
        }
    }
}

/// One declarative palette command entry.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CommandSpec {
    pub(crate) label: &'static str,
    pub(crate) command: Command,
    pub(crate) scope: CommandScope,
    /// A separate-output export (#657): listed under File > Export and kept
    /// out of the toolbar (except the #728 score commands). The only record of that fact.
    pub(crate) export: bool,
}

const fn model3d(c: Model3dCommand) -> Command {
    Command::Viewer(ViewerCommand::Model3d(c))
}
const fn img(c: ImageViewCommand) -> Command {
    Command::Viewer(ViewerCommand::Image(c))
}
const fn pdf(c: PdfCommand) -> Command {
    Command::Viewer(ViewerCommand::Pdf(c))
}
const fn sheet(c: SheetCommand) -> Command {
    Command::Viewer(ViewerCommand::Sheet(c))
}
const fn audio(c: AudioCommand) -> Command {
    Command::Viewer(ViewerCommand::Audio(c))
}
const fn video(c: VideoCommand) -> Command {
    Command::Viewer(ViewerCommand::Video(c))
}
const fn doc(c: DocCommand) -> Command {
    Command::Viewer(ViewerCommand::Doc(c))
}
const fn epub(c: EpubCommand) -> Command {
    Command::Viewer(ViewerCommand::Epub(c))
}
const fn compare(c: CompareCommand) -> Command {
    Command::Viewer(ViewerCommand::Compare(c))
}
const fn slides(c: SlidesCommand) -> Command {
    Command::Viewer(ViewerCommand::Slides(c))
}
const fn score(c: ScoreCommand) -> Command {
    Command::Viewer(ViewerCommand::Score(c))
}
const fn playback(c: PlaybackCommand) -> Command {
    score(ScoreCommand::Playback(c))
}
const fn find(v: FindVerb) -> Command {
    Command::EditorFind(v)
}
const fn bnav(c: BrowserCommand) -> Command {
    Command::BrowserNav(c)
}

const fn spec(label: &'static str, command: Command, scope: CommandScope) -> CommandSpec {
    CommandSpec {
        label,
        command,
        scope,
        export: false,
    }
}

/// A [`spec`] row marked as a separate-output export.
const fn export(label: &'static str, command: Command, scope: CommandScope) -> CommandSpec {
    CommandSpec {
        export: true,
        ..spec(label, command, scope)
    }
}

/// The registry's scope for a palette row.
fn row_scope(command: &Command) -> Option<CommandScope> {
    PALETTE_COMMANDS
        .iter()
        .find(|spec| spec.command == *command)
        .map(|spec| spec.scope)
}

/// Whether the row's scope is decided by resolved file targets.
pub(crate) fn is_target_scoped(command: &Command) -> bool {
    matches!(
        row_scope(command),
        Some(CommandScope::FileTarget | CommandScope::FileOrFolderTarget)
    )
}

/// Judge `command` against explicit targets: only a target scope can refuse.
pub(crate) fn target_scope_applies(
    command: &Command,
    targets: &[crate::file_target::FileTarget],
) -> bool {
    match row_scope(command) {
        Some(CommandScope::FileTarget) => crate::file_target::file_target_applies(targets),
        Some(CommandScope::FileOrFolderTarget) => {
            crate::file_target::file_or_folder_target_applies(targets)
        }
        _ => true,
    }
}

/// Whether `command` is a marked separate-output export.
pub(crate) fn is_export(command: &Command) -> bool {
    PALETTE_COMMANDS
        .iter()
        .any(|spec| spec.export && spec.command == *command)
}

/// The File > Export rows: every marked row `allows` passes, in registry
/// order with registry labels.
pub(crate) fn export_rows(allows: impl Fn(&Command) -> bool) -> Vec<(&'static str, Command)> {
    PALETTE_COMMANDS
        .iter()
        .filter(|spec| spec.export && allows(&spec.command))
        .map(|spec| (spec.label, spec.command))
        .collect()
}

/// Static palette command table (zero heap allocation to iterate or search).
pub(crate) const PALETTE_COMMANDS: &[CommandSpec] = &[
    spec("Move Tab to Pane", Command::MoveTab, CommandScope::Always),
    spec("New Tab", Command::NewTab, CommandScope::Always),
    spec("Next Tab", Command::NextTab, CommandScope::Always),
    spec("Previous Tab", Command::PreviousTab, CommandScope::Always),
    spec("New Window", Command::NewWindow, CommandScope::Always),
    spec("Quit", Command::Quit, CommandScope::Always),
    spec(
        "Show Reading Snapshot Beside Source",
        Command::ReadingView,
        CommandScope::Editor,
    ),
    spec(
        "Compare Draft with Saved Version",
        Command::CompareSaved,
        CommandScope::Editor,
    ),
    spec(
        "Close Reading Snapshot",
        Command::CloseReading,
        CommandScope::Editor,
    ),
    spec("Save As", Command::SaveAs, CommandScope::Editor),
    spec("Go Back", Command::DirectoryBack, CommandScope::Directory),
    spec(
        "Go Forward",
        Command::DirectoryForward,
        CommandScope::Directory,
    ),
    spec(
        "Open Enclosing Folder",
        Command::DirectoryUp,
        CommandScope::Directory,
    ),
    export(
        "Export Folder Listing as CSV…",
        Command::FolderManifest(false),
        CommandScope::Directory,
    ),
    export(
        "Export Folder Listing as JSON…",
        Command::FolderManifest(true),
        CommandScope::Directory,
    ),
    export(
        "Export Terminal Selection as Text…",
        Command::TerminalExport(false),
        CommandScope::Terminal,
    ),
    export(
        "Export Terminal Selection as Markdown…",
        Command::TerminalExport(true),
        CommandScope::Terminal,
    ),
    spec("New Terminal", Command::Terminal, CommandScope::Always),
    spec("New Browser", Command::Browser, CommandScope::Always),
    spec(
        "Browser Back",
        bnav(BrowserCommand::Back),
        CommandScope::Browser,
    ),
    spec(
        "Browser Forward",
        bnav(BrowserCommand::Forward),
        CommandScope::Browser,
    ),
    spec(
        "Browser Reload",
        bnav(BrowserCommand::Reload),
        CommandScope::Browser,
    ),
    spec(
        "Focus Address Bar",
        bnav(BrowserCommand::FocusAddressBar),
        CommandScope::Browser,
    ),
    spec("Split Right", Command::SplitRight, CommandScope::Always),
    spec("Split Down", Command::SplitDown, CommandScope::Always),
    spec("Split Left", Command::SplitLeft, CommandScope::Always),
    spec("Split Up", Command::SplitUp, CommandScope::Always),
    spec(
        "Focus Pane Left",
        Command::FocusPaneLeft,
        CommandScope::Always,
    ),
    spec(
        "Focus Pane Right",
        Command::FocusPaneRight,
        CommandScope::Always,
    ),
    spec("Focus Pane Up", Command::FocusPaneUp, CommandScope::Always),
    spec(
        "Focus Pane Down",
        Command::FocusPaneDown,
        CommandScope::Always,
    ),
    spec(
        "Focus Next Pane",
        Command::FocusNextPane,
        CommandScope::Always,
    ),
    spec(
        "Focus Previous Pane",
        Command::FocusPreviousPane,
        CommandScope::Always,
    ),
    spec("Swap Panes", Command::SwapPanes, CommandScope::Always),
    spec(
        "Equalize Splits",
        Command::EqualizeSplits,
        CommandScope::Always,
    ),
    spec("Go to Tab 1", Command::JumpToTab(1), CommandScope::Always),
    spec("Go to Tab 2", Command::JumpToTab(2), CommandScope::Always),
    spec("Go to Tab 3", Command::JumpToTab(3), CommandScope::Always),
    spec("Go to Tab 4", Command::JumpToTab(4), CommandScope::Always),
    spec("Go to Tab 5", Command::JumpToTab(5), CommandScope::Always),
    spec("Go to Tab 6", Command::JumpToTab(6), CommandScope::Always),
    spec("Go to Tab 7", Command::JumpToTab(7), CommandScope::Always),
    spec("Go to Tab 8", Command::JumpToTab(8), CommandScope::Always),
    spec(
        "Go to Last Tab",
        Command::JumpToLastTab,
        CommandScope::Always,
    ),
    spec(
        "Reopen Closed Tab",
        Command::ReopenClosedTab,
        CommandScope::Always,
    ),
    spec("Sort Lines", Command::SortLines, CommandScope::Editor),
    spec(
        "Deduplicate Lines",
        Command::DeduplicateLines,
        CommandScope::Editor,
    ),
    spec(
        "Trim Trailing Whitespace",
        Command::TrimTrailingWhitespace,
        CommandScope::Editor,
    ),
    spec("Undo", Command::Undo, CommandScope::Editor),
    spec("Redo", Command::Redo, CommandScope::Editor),
    spec(
        "Toggle Word Wrap",
        Command::ToggleWordWrap,
        CommandScope::Editor,
    ),
    spec("Base64 Encode", Command::Base64Encode, CommandScope::Editor),
    spec("Base64 Decode", Command::Base64Decode, CommandScope::Editor),
    spec("URL Encode", Command::UrlEncode, CommandScope::Editor),
    spec("URL Decode", Command::UrlDecode, CommandScope::Editor),
    spec(
        "Convert Timestamp",
        Command::ConvertTimestamp,
        CommandScope::Editor,
    ),
    spec("Duplicate Tab", Command::DuplicateTab, CommandScope::Always),
    spec("Close Tab", Command::Close, CommandScope::Always),
    spec("Pin Tab", Command::Pin, CommandScope::Always),
    spec(
        "Close Other Tabs",
        Command::CloseOtherTabs,
        CommandScope::Always,
    ),
    spec(
        "Close Tabs to the Right",
        Command::CloseTabsRight,
        CommandScope::Always,
    ),
    spec("Zen Mode", Command::Zen, CommandScope::Always),
    spec(
        "Start Slideshow",
        Command::Slideshow(crate::slideshow::SlideshowCommand::Start),
        CommandScope::Always,
    ),
    spec(
        "Stop Slideshow",
        Command::Slideshow(crate::slideshow::SlideshowCommand::Stop),
        CommandScope::Always,
    ),
    spec(
        "Pause or Resume Slideshow",
        Command::Slideshow(crate::slideshow::SlideshowCommand::TogglePlayPause),
        CommandScope::Always,
    ),
    spec(
        "Next Slide",
        Command::Slideshow(crate::slideshow::SlideshowCommand::Next),
        CommandScope::Always,
    ),
    spec(
        "Previous Slide",
        Command::Slideshow(crate::slideshow::SlideshowCommand::Previous),
        CommandScope::Always,
    ),
    spec(
        "Slideshow Fit or Actual Size",
        Command::Slideshow(crate::slideshow::SlideshowCommand::ToggleFitActual),
        CommandScope::Always,
    ),
    spec(
        "Cycle Slideshow Interval",
        Command::Slideshow(crate::slideshow::SlideshowCommand::CycleInterval),
        CommandScope::Always,
    ),
    // #618: `Workspace::palette_matches` hides these while no job is active.
    spec(
        "Cancel Current Job",
        Command::CancelCurrentJob,
        CommandScope::Always,
    ),
    spec(
        "Cancel All Jobs",
        Command::CancelAllJobs,
        CommandScope::Always,
    ),
    // #620: Job Activity Popover & queue history commands.
    spec("Show Active Jobs", Command::ShowJobs, CommandScope::Always),
    spec(
        "Retry Last Failed Job",
        Command::RetryLastFailedJob,
        CommandScope::Always,
    ),
    spec(
        "Clear Completed Jobs",
        Command::ClearCompletedJobs,
        CommandScope::Always,
    ),
    // #622: `Workspace::palette_matches` gates these through `omni_core::convert`.
    spec("Convert…", Command::Convert, CommandScope::Always),
    spec(
        "Optimize / Compress…",
        Command::Optimize,
        CommandScope::Always,
    ),
    spec(
        "Batch Convert…",
        Command::BatchConvert,
        CommandScope::Always,
    ),
    spec(
        "Next Change",
        compare(CompareCommand::NextChange),
        CommandScope::Viewer(ViewerKind::Compare),
    ),
    spec(
        "Previous Change",
        compare(CompareCommand::PreviousChange),
        CommandScope::Viewer(ViewerKind::Compare),
    ),
    spec(
        "Toggle Changes Sidebar",
        compare(CompareCommand::ToggleChanges),
        CommandScope::Viewer(ViewerKind::Compare),
    ),
    spec(
        "Export Comparison Report…",
        compare(CompareCommand::ExportReport),
        CommandScope::Viewer(ViewerKind::Compare),
    ),
    spec(
        "Zoom In Comparison",
        compare(CompareCommand::ZoomIn),
        CommandScope::Viewer(ViewerKind::Compare),
    ),
    spec(
        "Zoom Out Comparison",
        compare(CompareCommand::ZoomOut),
        CommandScope::Viewer(ViewerKind::Compare),
    ),
    spec(
        "Fit Comparison Width",
        compare(CompareCommand::ZoomFit),
        CommandScope::Viewer(ViewerKind::Compare),
    ),
    spec(
        "Reload Comparison",
        compare(CompareCommand::Reload),
        CommandScope::Viewer(ViewerKind::Compare),
    ),
    spec(
        "Compare: Text Diff",
        compare(CompareCommand::ShowTextDiff),
        CommandScope::Viewer(ViewerKind::Compare),
    ),
    spec(
        "Compare: Visual Overlay",
        compare(CompareCommand::ShowOverlay),
        CommandScope::Viewer(ViewerKind::Compare),
    ),
    spec(
        "Compare: Side-by-Side",
        compare(CompareCommand::ShowSideBySide),
        CommandScope::Viewer(ViewerKind::Compare),
    ),
    spec(
        "Highlight Differences Only",
        compare(CompareCommand::ToggleDiffsOnly),
        CommandScope::Viewer(ViewerKind::Compare),
    ),
    spec(
        "Lock or Unlock Comparison Scrolling",
        compare(CompareCommand::ToggleScrollLock),
        CommandScope::Viewer(ViewerKind::Compare),
    ),
    spec(
        "Shift Document B Earlier",
        compare(CompareCommand::OffsetEarlier),
        CommandScope::Viewer(ViewerKind::Compare),
    ),
    spec(
        "Shift Document B Later",
        compare(CompareCommand::OffsetLater),
        CommandScope::Viewer(ViewerKind::Compare),
    ),
    spec(
        "Next Page Pair",
        compare(CompareCommand::NextPage),
        CommandScope::Viewer(ViewerKind::Compare),
    ),
    spec(
        "Previous Page Pair",
        compare(CompareCommand::PreviousPage),
        CommandScope::Viewer(ViewerKind::Compare),
    ),
    spec(
        "Run Pipeline on Selected PDFs…",
        Command::RunPdfPipeline,
        CommandScope::Always,
    ),
    spec(
        "Compare Selected PDFs",
        Command::ComparePdfs,
        CommandScope::Always,
    ),
    spec(
        "Merge Selected PDFs…",
        Command::MergeSelectedPdfs,
        CommandScope::Always,
    ),
    spec(
        "Bates Number Selected PDFs…",
        Command::BatesNumberPdfs,
        CommandScope::Always,
    ),
    spec(
        "Combine Selected Images to PDF…",
        Command::CombineImagesToPdf,
        CommandScope::Always,
    ),
    spec(
        "Merge CSVs / Sheets into Workbook…",
        Command::MergeSheets,
        CommandScope::Always,
    ),
    // #640: gated on an audio tab or an audio multi-selection.
    spec(
        "Merge Audio Files…",
        Command::MergeAudio,
        CommandScope::Always,
    ),
    // #632: gated on a taggable audio tab or selection.
    spec(
        "Edit Audio Metadata…",
        Command::EditAudioMetadata,
        CommandScope::Always,
    ),
    // #641: the selection, or the active tab's file.
    spec(
        "Create Archive…",
        Command::CreateArchive,
        CommandScope::CopyPathTarget,
    ),
    spec(
        "Batch Optimize…",
        Command::BatchOptimize,
        CommandScope::Always,
    ),
    spec(
        "Compress Selected PDFs…",
        Command::CompressSelectedPdfs,
        CommandScope::Always,
    ),
    spec(
        "Zoom All In",
        Command::ZoomAll(crate::slideshow::ZoomAll::In),
        CommandScope::Always,
    ),
    spec(
        "Zoom All Out",
        Command::ZoomAll(crate::slideshow::ZoomAll::Out),
        CommandScope::Always,
    ),
    spec(
        "Zoom All to Fit",
        Command::ZoomAll(crate::slideshow::ZoomAll::Fit),
        CommandScope::Always,
    ),
    spec(
        "Actual Size on All",
        Command::ZoomAll(crate::slideshow::ZoomAll::Actual),
        CommandScope::Always,
    ),
    spec("Toggle Explorer", Command::Explorer, CommandScope::Always),
    spec(
        "Toggle Hidden Files",
        Command::ToggleHiddenFiles,
        CommandScope::Always,
    ),
    spec(
        "Focus Explorer",
        Command::FocusExplorer,
        CommandScope::Always,
    ),
    spec("Focus Toolbar", Command::FocusToolbar, CommandScope::Always),
    spec(
        "Toggle Toolbar",
        Command::ToggleToolbar,
        CommandScope::Always,
    ),
    spec(
        "Extract Archive…",
        Command::ExtractArchive,
        CommandScope::ArchiveListing,
    ),
    spec(
        "Extract Here",
        Command::ExtractHere,
        CommandScope::ArchiveListing,
    ),
    spec(
        "Extract Selected…",
        Command::ExtractSelected,
        CommandScope::ArchiveListing,
    ),
    spec(
        "Extract Selected Here",
        Command::ExtractSelectedHere,
        CommandScope::ArchiveListing,
    ),
    spec(
        "Convert Archive…",
        Command::ConvertArchive,
        CommandScope::ArchiveListing,
    ),
    spec(
        "Unlock with Password…",
        Command::UnlockArchive,
        CommandScope::ArchiveListing,
    ),
    spec("New File…", Command::NewFile, CommandScope::FilesSurface),
    spec(
        "New Folder…",
        Command::NewFolder,
        CommandScope::FilesSurface,
    ),
    spec("Paste", Command::PasteFiles, CommandScope::FilesSurface),
    spec(
        "Quick Look",
        Command::QuickLook,
        CommandScope::ExplorerSelection,
    ),
    spec(
        "Rename…",
        Command::RenameFile,
        CommandScope::ExplorerSelection,
    ),
    spec(
        "Move to Folder…",
        Command::MoveToFolder,
        CommandScope::ExplorerSelection,
    ),
    spec(
        "Copy Name",
        Command::CopyName,
        CommandScope::ExplorerSelection,
    ),
    spec("Copy", Command::CopyFiles, CommandScope::ExplorerSelection),
    spec("Cut", Command::CutFiles, CommandScope::ExplorerSelection),
    spec(
        "Terminal Here",
        Command::TerminalHere,
        CommandScope::ExplorerSelection,
    ),
    spec(
        "Delete File",
        Command::DeleteFile,
        CommandScope::ExplorerSelection,
    ),
    spec(
        "Duplicate",
        Command::Duplicate,
        CommandScope::ExplorerSelection,
    ),
    spec(
        "Get Info",
        Command::GetInfo,
        CommandScope::ExplorerSelection,
    ),
    spec("Copy Path", Command::CopyPath, CommandScope::CopyPathTarget),
    spec(
        "Copy POSIX Path",
        Command::CopyPosixPath,
        CommandScope::CopyPathTarget,
    ),
    spec(
        "Show in Finder",
        Command::ShowInFinder,
        CommandScope::FileOrFolderTarget,
    ),
    spec("Open With…", Command::OpenWith, CommandScope::FileTarget),
    spec(
        "Open in Default Browser",
        Command::OpenInDefaultBrowser,
        CommandScope::FileTarget,
    ),
    spec("Toggle Inspector", Command::Inspector, CommandScope::Always),
    spec("Settings", Command::Settings, CommandScope::Always),
    spec(
        "Keyboard Shortcuts",
        Command::Shortcuts,
        CommandScope::Always,
    ),
    spec("Open File", Command::OpenFile, CommandScope::Always),
    spec(
        "Find Workspace File",
        Command::FindFile,
        CommandScope::Always,
    ),
    spec(
        "Find & Replace Across Roots",
        Command::FindAcrossRoots,
        CommandScope::Always,
    ),
    spec("Open Folder", Command::OpenFolder, CommandScope::Always),
    spec("Save", Command::Save, CommandScope::SaveShared),
    spec(
        "Increase Editor Font Size",
        Command::IncreaseEditorFontSize,
        CommandScope::Editor,
    ),
    spec(
        "Decrease Editor Font Size",
        Command::DecreaseEditorFontSize,
        CommandScope::Editor,
    ),
    spec(
        "Reset Editor Font Size",
        Command::ResetEditorFontSize,
        CommandScope::Editor,
    ),
    spec("Find in Editor", find(FindVerb::Open), CommandScope::Editor),
    spec(
        "Find Next in Editor",
        find(FindVerb::Next),
        CommandScope::Editor,
    ),
    spec(
        "Find Previous in Editor",
        find(FindVerb::Previous),
        CommandScope::Editor,
    ),
    spec(
        "Toggle Find Case Sensitivity",
        find(FindVerb::ToggleCase),
        CommandScope::Editor,
    ),
    spec(
        "Replace Current Match",
        find(FindVerb::Replace),
        CommandScope::Editor,
    ),
    spec(
        "Replace All Matches",
        find(FindVerb::ReplaceAll),
        CommandScope::Editor,
    ),
    spec(
        "Close Editor Find",
        find(FindVerb::Close),
        CommandScope::Editor,
    ),
    spec(
        "Zoom In",
        img(ImageViewCommand::ZoomIn),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Zoom Out",
        img(ImageViewCommand::ZoomOut),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Zoom to Fit",
        img(ImageViewCommand::ZoomFit),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Actual Size (100%)",
        img(ImageViewCommand::ZoomActual),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Pan Image Up",
        img(ImageViewCommand::PanUp),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Pan Image Down",
        img(ImageViewCommand::PanDown),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Pan Image Left",
        img(ImageViewCommand::PanLeft),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Pan Image Right",
        img(ImageViewCommand::PanRight),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Next Image",
        img(ImageViewCommand::NextImage),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Previous Image",
        img(ImageViewCommand::PreviousImage),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Toggle Loupe",
        img(ImageViewCommand::ToggleLoupe),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Copy Image",
        img(ImageViewCommand::CopyImage),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Play/Pause Animation",
        img(ImageViewCommand::TogglePlayback),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Next Page",
        img(ImageViewCommand::NextPage),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Previous Page",
        img(ImageViewCommand::PreviousPage),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Toggle TIFF Thumbnails",
        img(ImageViewCommand::ToggleTiffThumbnails),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    export(
        "Export Current Page",
        img(ImageViewCommand::ExportCurrentPage),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    export(
        "Export All Pages",
        img(ImageViewCommand::ExportAllPages),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Next Frame",
        img(ImageViewCommand::NextFrame),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Previous Frame",
        img(ImageViewCommand::PreviousFrame),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Toggle Frame Strip",
        img(ImageViewCommand::ToggleFrameStrip),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    export(
        "Export Current Frame as PNG",
        img(ImageViewCommand::ExportCurrentFrame),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    export(
        "Export All Frames as PNG…",
        img(ImageViewCommand::ExportAllFrames),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Convert Animated GIF ↔ Animated WebP…",
        img(ImageViewCommand::ConvertAnimation),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    export(
        "Export…",
        img(ImageViewCommand::Export),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    export(
        "Export as PDF…",
        img(ImageViewCommand::ExportAsPdf),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Rotate View CW",
        img(ImageViewCommand::RotateViewCw),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Rotate View CCW",
        img(ImageViewCommand::RotateViewCcw),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Flip View Horizontal",
        img(ImageViewCommand::FlipViewHorizontal),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Flip View Vertical",
        img(ImageViewCommand::FlipViewVertical),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Rotate View 180",
        img(ImageViewCommand::RotateView180),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Edit Image",
        img(ImageViewCommand::ToggleEdit),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Cycle Image Background",
        img(ImageViewCommand::CycleImageBackground),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Undo Image Edit",
        img(ImageViewCommand::Undo),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Redo Image Edit",
        img(ImageViewCommand::Redo),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Save Image",
        img(ImageViewCommand::SaveEdits),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Revert Image to Saved",
        img(ImageViewCommand::RevertToSaved),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Show Location in Maps",
        img(ImageViewCommand::ShowLocationInMaps),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Remove Location Info…",
        img(ImageViewCommand::RemoveLocationInfo),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Save Image Copy",
        img(ImageViewCommand::SaveCopy),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    export(
        "Convert to PNG",
        img(ImageViewCommand::ConvertToPng),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    export(
        "Convert to JPEG",
        img(ImageViewCommand::ConvertToJpeg),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    export(
        "Convert to WebP",
        img(ImageViewCommand::ConvertToWebP),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Resized Copy 50%",
        img(ImageViewCommand::Resize50),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Resized Copy 25%",
        img(ImageViewCommand::Resize25),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Adjust Size…",
        img(ImageViewCommand::OpenResize),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Adjust Color…",
        img(ImageViewCommand::OpenAdjustColor),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Auto Levels",
        img(ImageViewCommand::AutoLevels),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Reset Color Adjustments",
        img(ImageViewCommand::ResetAdjustColor),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Assign ColorSync Profile…",
        img(ImageViewCommand::AssignProfile),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Convert to Profile…",
        img(ImageViewCommand::ConvertProfile),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Soft Proof with Profile…",
        img(ImageViewCommand::SoftProofProfile),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Toggle Soft Proof",
        img(ImageViewCommand::ToggleSoftProof),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Crop Aspect Lock",
        img(ImageViewCommand::CycleCropAspect),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Rotated Copy 90° CW",
        img(ImageViewCommand::Rotate90Cw),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Rotated Copy 90° CCW",
        img(ImageViewCommand::Rotate90Ccw),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Rotated Copy 180°",
        img(ImageViewCommand::Rotate180),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Crop",
        img(ImageViewCommand::Crop),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Rectangular Selection",
        img(ImageViewCommand::SelectRectangle),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Elliptical Selection",
        img(ImageViewCommand::SelectEllipse),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Lasso Selection",
        img(ImageViewCommand::SelectLasso),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Smart Lasso Selection",
        img(ImageViewCommand::SelectSmartLasso),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Instant Alpha",
        img(ImageViewCommand::SelectInstantAlpha),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Invert Selection",
        img(ImageViewCommand::InvertSelection),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Copy Selection",
        img(ImageViewCommand::CopySelection),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Cut Selection",
        img(ImageViewCommand::CutSelection),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Delete Selection",
        img(ImageViewCommand::DeleteSelection),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Crop to Selection",
        img(ImageViewCommand::CropToSelection),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Zoom to Selection",
        img(ImageViewCommand::ZoomToSelection),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Deselect",
        img(ImageViewCommand::DeselectSelection),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    // Image markup (#454): the shared markup primitive model — the seven
    // canvas shapes reuse the PDF viewer's own algebra, the image-only
    // kinds (polygon, star, bubble, callout, loupe) live beside them, and
    // signatures place from the same encrypted library. Every placement
    // rides the image edit session as one undoable op.
    spec(
        "Markup Select",
        img(ImageViewCommand::MarkupSelect),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Markup Rectangle",
        img(ImageViewCommand::MarkupRectangle),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Markup Oval",
        img(ImageViewCommand::MarkupOval),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Markup Line",
        img(ImageViewCommand::MarkupLine),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Markup Arrow",
        img(ImageViewCommand::MarkupArrow),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Markup Sketch",
        img(ImageViewCommand::MarkupInk),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Markup Polygon",
        img(ImageViewCommand::MarkupPolygon),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Markup Star",
        img(ImageViewCommand::MarkupStar),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Speech Bubble",
        img(ImageViewCommand::MarkupBubble),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Text Callout",
        img(ImageViewCommand::MarkupText),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Loupe Magnifier",
        img(ImageViewCommand::MarkupLoupe),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Add Signature…",
        img(ImageViewCommand::AddSignature),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Cycle Markup Color",
        img(ImageViewCommand::CycleMarkupColor),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Cycle Markup Fill",
        img(ImageViewCommand::CycleMarkupFill),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Cycle Markup Line Width",
        img(ImageViewCommand::CycleMarkupWidth),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Cycle Markup Text Size",
        img(ImageViewCommand::CycleMarkupTextSize),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Edit Markup Text",
        img(ImageViewCommand::EditMarkupText),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Delete Markup",
        img(ImageViewCommand::DeleteMarkupSelection),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Cancel Markup Tool",
        img(ImageViewCommand::CancelMarkupTool),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Remove Background",
        img(ImageViewCommand::RemoveBackground),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Live Text",
        img(ImageViewCommand::ToggleLiveText),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Select All Image Text",
        img(ImageViewCommand::SelectAllText),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Copy Image Text",
        img(ImageViewCommand::CopyText),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Cropped Copy (Center Square)",
        img(ImageViewCommand::CropSquare),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Strip Metadata Copy",
        img(ImageViewCommand::StripMetadata),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Compressed Copy",
        img(ImageViewCommand::Compress),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    export(
        "Export Drawing as SVG…",
        Command::ExportDrawingSvg,
        CommandScope::Always,
    ),
    export(
        "Export Drawing as PDF…",
        Command::ExportDrawingPdf,
        CommandScope::Always,
    ),
    export(
        "Export Drawing as PNG…",
        Command::ExportDrawingPng,
        CommandScope::Always,
    ),
    export("Export Mesh As…", Command::ExportMesh, CommandScope::Always),
    export("Export Font As…", Command::ExportFont, CommandScope::Always),
    export("Subset Font…", Command::SubsetFont, CommandScope::Always),
    export("Export as EPUB…", Command::ExportEpub, CommandScope::Always),
    export(
        "Export Slide Text as Markdown…",
        Command::ExportSlidesMarkdown,
        CommandScope::Always,
    ),
    export(
        "Export Slide Text as Plain Text…",
        Command::ExportSlidesText,
        CommandScope::Always,
    ),
    export(
        "Export Slide Media as ZIP…",
        Command::ExportSlidesMedia,
        CommandScope::Always,
    ),
    export(
        "Export Slides as PDF…",
        Command::ExportSlidesPdf,
        CommandScope::Always,
    ),
    export(
        "Export Slides as Images…",
        Command::ExportSlidesImages,
        CommandScope::Always,
    ),
    export(
        "Export SVG as Vector PDF…",
        Command::ExportSvgPdf,
        CommandScope::Always,
    ),
    spec(
        "Optimize SVG Copy…",
        Command::OptimizeSvg,
        CommandScope::Always,
    ),
    spec(
        "Trace Image to SVG…",
        Command::TraceImage,
        CommandScope::Always,
    ),
    spec(
        "Watermark Image…",
        Command::WatermarkImage,
        CommandScope::Always,
    ),
    spec(
        "Generate Thumbnail…",
        Command::GenerateThumbnail,
        CommandScope::Always,
    ),
    spec(
        "Create Contact Sheet…",
        Command::CreateContactSheet,
        CommandScope::Always,
    ),
    spec(
        "Toggle SVG Source Split",
        img(ImageViewCommand::ToggleSvgSource),
        CommandScope::Viewer(ViewerKind::Image),
    ),
    spec(
        "Next Page",
        pdf(PdfCommand::NextPage),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Previous Page",
        pdf(PdfCommand::PreviousPage),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "PDF Go Back",
        pdf(PdfCommand::GoBack),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "PDF Go Forward",
        pdf(PdfCommand::GoForward),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Fit Page",
        pdf(PdfCommand::ZoomFitPage),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Toggle Loupe",
        pdf(PdfCommand::ToggleLoupe),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Find in PDF",
        pdf(PdfCommand::OpenFind),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Find Next Match",
        pdf(PdfCommand::FindNext),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Find Previous Match",
        pdf(PdfCommand::FindPrevious),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    export(
        "Export Current Page as PNG",
        pdf(PdfCommand::ExportCurrentPageAsPng),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    export(
        "Export All Pages as PNG",
        pdf(PdfCommand::ExportAllPagesAsPng),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Toggle PDF Thumbnails",
        pdf(PdfCommand::ToggleThumbnails),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Toggle PDF Table of Contents",
        pdf(PdfCommand::ToggleBookmarks),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Toggle PDF Annotations and Forms",
        pdf(PdfCommand::ToggleNotes),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Toggle PDF Bookmarks",
        pdf(PdfCommand::ToggleBookmarksRail),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Add or Remove Bookmark on Current Page",
        pdf(PdfCommand::ToggleBookmark),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Rename Bookmark on Current Page…",
        pdf(PdfCommand::RenameBookmark),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Use Logical Page Numbers",
        pdf(PdfCommand::ToggleLogicalPages),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Continuous Scroll Layout",
        pdf(PdfCommand::SetLayout(
            omni_core::pdf_reading::PdfLayoutMode::Continuous,
        )),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Single Page Layout",
        pdf(PdfCommand::SetLayout(
            omni_core::pdf_reading::PdfLayoutMode::SinglePage,
        )),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Two Pages Layout",
        pdf(PdfCommand::SetLayout(
            omni_core::pdf_reading::PdfLayoutMode::TwoPages,
        )),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Contact Sheet Layout",
        pdf(PdfCommand::SetLayout(
            omni_core::pdf_reading::PdfLayoutMode::ContactSheet,
        )),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Use Dark Appearance for PDF",
        pdf(PdfCommand::ToggleDarkAppearance),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Cycle PDF Metrics Unit",
        pdf(PdfCommand::CycleMetricsUnit),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Toggle Two-Page Reading",
        pdf(PdfCommand::ToggleTwoPage),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    export(
        "Export Page Range as PDF…",
        pdf(PdfCommand::ExportPdf),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    export(
        "Export Rotated PDF Copy…",
        pdf(PdfCommand::ExportRotated),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Split PDF…",
        pdf(PdfCommand::SplitPdf),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Duplicate Selected Pages",
        pdf(PdfCommand::DuplicatePages),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Reverse Page Order",
        pdf(PdfCommand::ReversePages),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Rotate Pages 180°",
        pdf(PdfCommand::RotatePages180),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Interleave / Collate Pages…",
        pdf(PdfCommand::InterleavePages),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Extract Selected Pages…",
        pdf(PdfCommand::ExtractPages),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Normalize Page Sizes…",
        pdf(PdfCommand::NormalizePageSizes),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Auto-Crop Whitespace Margins…",
        pdf(PdfCommand::AutoCropMargins),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Merge PDFs…",
        pdf(PdfCommand::MergePdfs),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Merge PDF Copies…",
        pdf(PdfCommand::MergePdf),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    export(
        "Export Page Range as PNG…",
        pdf(PdfCommand::ExportPng),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    export(
        "Export Page Range as JPEG…",
        pdf(PdfCommand::ExportJpeg),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    export(
        "Export Page Range as WebP…",
        pdf(PdfCommand::ExportWebp),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    export(
        "Export Pages as Multi-Page TIFF…",
        pdf(PdfCommand::ExportTiff),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    export(
        "Extract Embedded Images…",
        pdf(PdfCommand::ExtractEmbeddedImages),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    export(
        "Export PDF as Markdown…",
        pdf(PdfCommand::ExportMarkdown),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    export(
        "Export as PDF/A-2b…",
        pdf(PdfCommand::ExportPdfA),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    export(
        "Export PDF as DOCX…",
        pdf(PdfCommand::ExportDocx),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    export(
        "Export PDF Tables as XLSX…",
        pdf(PdfCommand::ExportTablesXlsx),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    export(
        "Export PDF Tables as CSV…",
        pdf(PdfCommand::ExportTablesCsv),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    export(
        "Export PDF Text as TXT…",
        pdf(PdfCommand::ExportText),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    export(
        "Export PDF Annotations as Markdown…",
        pdf(PdfCommand::ExportNotes),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Review PDF OCR…",
        pdf(PdfCommand::RecognizeText),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Open in Preview",
        pdf(PdfCommand::OpenInPreview),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Copy Selection",
        pdf(PdfCommand::CopySelection),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    // #438: the page-edit session. Same rows for palette, shortcuts sheet
    // and the generated context menu; destructive rows refuse cleanly on
    // permission-restricted documents.
    spec(
        "Undo PDF Page Edit",
        pdf(PdfCommand::Undo),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Redo PDF Page Edit",
        pdf(PdfCommand::Redo),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Delete Pages",
        pdf(PdfCommand::DeletePages),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Rotate Pages Left",
        pdf(PdfCommand::RotatePagesLeft),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Rotate Pages Right",
        pdf(PdfCommand::RotatePagesRight),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Crop PDF",
        pdf(PdfCommand::Crop),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Crop Current Page",
        pdf(PdfCommand::CropPage),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Crop Pages — Entire Document",
        pdf(PdfCommand::CropPages),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Cancel PDF Crop",
        pdf(PdfCommand::CancelCrop),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Insert Blank Page",
        pdf(PdfCommand::InsertBlankPage),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Insert Pages from File…",
        pdf(PdfCommand::InsertPagesFromFile),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Insert Pages from Scanner…",
        pdf(PdfCommand::InsertPagesFromScanner),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Select All Pages",
        pdf(PdfCommand::SelectAllPages),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Add Watermark…",
        pdf(PdfCommand::AddWatermark),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Add Page Numbers / Headers & Footers…",
        pdf(PdfCommand::AddPageNumbers),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Edit Page Labels…",
        pdf(PdfCommand::EditPageLabels),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Protect PDF…",
        pdf(PdfCommand::ProtectPdf),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Sign PDF with Certificate…",
        pdf(PdfCommand::SignWithCertificate),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Unlock PDF…",
        pdf(PdfCommand::UnlockPdf),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Edit Permissions…",
        pdf(PdfCommand::EditPermissions),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Edit PDF Metadata…",
        pdf(PdfCommand::EditMetadata),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Strip PDF Metadata Copy",
        pdf(PdfCommand::StripMetadata),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Write Personal Bookmarks to PDF Outlines…",
        pdf(PdfCommand::ExportBookmarksToOutlines),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Repair PDF…",
        pdf(PdfCommand::RepairPdf),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Compare with Another PDF…",
        pdf(PdfCommand::CompareWithPdf),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Run PDF Pipeline…",
        pdf(PdfCommand::RunPipeline),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Compress PDF…",
        pdf(PdfCommand::CompressPdf),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Save PDF",
        pdf(PdfCommand::SaveDocument),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Revert to Saved",
        pdf(PdfCommand::RevertToSaved),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Save PDF Copy",
        pdf(PdfCommand::SaveCopy),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    // Text markup & the Highlights & Notes sidebar (#442).
    spec(
        "Highlight Selection",
        pdf(PdfCommand::HighlightSelection),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Underline Selection",
        pdf(PdfCommand::UnderlineSelection),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Strikethrough Selection",
        pdf(PdfCommand::StrikeoutSelection),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Add Sticky Note",
        pdf(PdfCommand::AddStickyNote),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Cycle Markup Color",
        pdf(PdfCommand::CycleMarkupColor),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Cycle Highlights & Notes Filter",
        pdf(PdfCommand::CycleMarkupFilter),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Flatten PDF Copy…",
        pdf(PdfCommand::SaveFlattenedCopy),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    // Interactive form filling (#446): detection for flat PDFs, tab-order
    // navigation for keyboard-first form entry.
    spec(
        "Detect Form Fields",
        pdf(PdfCommand::DetectFormFields),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Next Form Field",
        pdf(PdfCommand::NextFormField),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Previous Form Field",
        pdf(PdfCommand::PreviousFormField),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Delete Detected Form Field",
        pdf(PdfCommand::DeleteFormOverlay),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    // Canvas drawing tools (#443): each verb toggles its tool; drawing
    // happens by dragging on the page. Default read-only tabs stay
    // toolbar-free until a tool is picked.
    spec(
        "Draw Rectangle",
        pdf(PdfCommand::DrawRectangle),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Draw Square",
        pdf(PdfCommand::DrawSquare),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Draw Oval",
        pdf(PdfCommand::DrawOval),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Draw Circle",
        pdf(PdfCommand::DrawCircle),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Draw Line",
        pdf(PdfCommand::DrawLine),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Draw Arrow",
        pdf(PdfCommand::DrawArrow),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Draw Ink Sketch",
        pdf(PdfCommand::DrawInk),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Draw Polygon",
        pdf(PdfCommand::DrawPolygon),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Draw Star",
        pdf(PdfCommand::DrawStar),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Draw Speech Bubble",
        pdf(PdfCommand::DrawBubble),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Add Text Box",
        pdf(PdfCommand::DrawText),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Add Loupe Callout",
        pdf(PdfCommand::DrawLoupe),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Toggle Smart Shapes",
        pdf(PdfCommand::ToggleSmartShapes),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Cycle Shape Fill",
        pdf(PdfCommand::CycleShapeFill),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Cycle Shape Line Width",
        pdf(PdfCommand::CycleShapeWidth),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Cycle Text Box Size",
        pdf(PdfCommand::CycleShapeTextSize),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Edit Text Box",
        pdf(PdfCommand::EditShapeText),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Delete Selected Shape or Signature",
        pdf(PdfCommand::DeleteMarkupSelection),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Cancel Draw Tool",
        pdf(PdfCommand::CancelDrawTool),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    // Permanent redaction (#445): mark regions, confirm explicitly, and
    // only then destroy the covered text and pixels on save. The confirm
    // and redacted-copy rows sit beside the save rows for palette and
    // menu parity.
    spec(
        "Redact Region",
        pdf(PdfCommand::RedactRegion),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Redact Selection",
        pdf(PdfCommand::RedactSelection),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Search & Redact…",
        pdf(PdfCommand::SearchAndRedact),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Apply Redactions…",
        pdf(PdfCommand::ApplyRedactions),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Save Redacted Copy…",
        pdf(PdfCommand::SaveRedactedCopy),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    // Signatures (#444): capture, manage and place through the encrypted
    // local library. The capture panel doubles as the manager (it lists,
    // places and deletes saved signatures), so one registry row covers
    // all of it.
    spec(
        "Capture Signature",
        pdf(PdfCommand::CaptureSignature),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Capture Signature from iPhone or iPad…",
        pdf(PdfCommand::CaptureSignatureFromDevice),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Capture Signature from Camera…",
        pdf(PdfCommand::CaptureSignatureFromCamera),
        CommandScope::Viewer(ViewerKind::Pdf),
    ),
    spec(
        "Copy Selection",
        sheet(SheetCommand::CopySelection),
        CommandScope::Viewer(ViewerKind::Sheet),
    ),
    spec(
        "Edit / View Spreadsheet",
        sheet(SheetCommand::ToggleEdit),
        CommandScope::Viewer(ViewerKind::Sheet),
    ),
    spec(
        "Save Spreadsheet",
        sheet(SheetCommand::SaveEdits),
        CommandScope::Viewer(ViewerKind::Sheet),
    ),
    export(
        "Export Spreadsheet Copy…",
        sheet(SheetCommand::ExportCopy),
        CommandScope::Viewer(ViewerKind::Sheet),
    ),
    spec(
        "Undo Sheet Edit",
        sheet(SheetCommand::Undo),
        CommandScope::Viewer(ViewerKind::Sheet),
    ),
    spec(
        "Redo Sheet Edit",
        sheet(SheetCommand::Redo),
        CommandScope::Viewer(ViewerKind::Sheet),
    ),
    spec(
        "Find & Sort",
        sheet(SheetCommand::FindAndSort),
        CommandScope::Viewer(ViewerKind::Sheet),
    ),
    spec(
        "Paste TSV…",
        sheet(SheetCommand::PasteTsv),
        CommandScope::Viewer(ViewerKind::Sheet),
    ),
    // #419: the shared cell/formula-bar session's focus verbs. Registry
    // rows so palette, shortcut and the generated context menu share one
    // applicability truth; dispatch no-ops gracefully in View mode.
    spec(
        "Focus Formula Bar",
        sheet(SheetCommand::FocusFormulaBar),
        CommandScope::Viewer(ViewerKind::Sheet),
    ),
    spec(
        "Focus Grid",
        sheet(SheetCommand::FocusGrid),
        CommandScope::Viewer(ViewerKind::Sheet),
    ),
    // #529: structural verbs. Registry rows so palette, shortcuts sheet
    // and the generated context menu share one truth (ADR-0001); no
    // default keybindings anywhere.
    spec(
        "Insert Row",
        sheet(SheetCommand::InsertRow),
        CommandScope::Viewer(ViewerKind::Sheet),
    ),
    spec(
        "Delete Row",
        sheet(SheetCommand::DeleteRow),
        CommandScope::Viewer(ViewerKind::Sheet),
    ),
    spec(
        "Insert Column",
        sheet(SheetCommand::InsertColumn),
        CommandScope::Viewer(ViewerKind::Sheet),
    ),
    spec(
        "Delete Column",
        sheet(SheetCommand::DeleteColumn),
        CommandScope::Viewer(ViewerKind::Sheet),
    ),
    spec(
        "Find Next Match",
        sheet(SheetCommand::FindNext),
        CommandScope::Viewer(ViewerKind::Sheet),
    ),
    spec(
        "Find Previous Match",
        sheet(SheetCommand::FindPrevious),
        CommandScope::Viewer(ViewerKind::Sheet),
    ),
    spec(
        "Go to Cell…",
        sheet(SheetCommand::GoToCell),
        CommandScope::Viewer(ViewerKind::Sheet),
    ),
    spec(
        "Jump to First Row",
        sheet(SheetCommand::JumpEdge(-1, 0)),
        CommandScope::Viewer(ViewerKind::Sheet),
    ),
    spec(
        "Jump to Last Row",
        sheet(SheetCommand::JumpEdge(1, 0)),
        CommandScope::Viewer(ViewerKind::Sheet),
    ),
    spec(
        "Jump to First Column",
        sheet(SheetCommand::JumpEdge(0, -1)),
        CommandScope::Viewer(ViewerKind::Sheet),
    ),
    spec(
        "Jump to Last Column",
        sheet(SheetCommand::JumpEdge(0, 1)),
        CommandScope::Viewer(ViewerKind::Sheet),
    ),
    spec(
        "Zoom In",
        sheet(SheetCommand::ZoomIn),
        CommandScope::Viewer(ViewerKind::Sheet),
    ),
    spec(
        "Zoom Out",
        sheet(SheetCommand::ZoomOut),
        CommandScope::Viewer(ViewerKind::Sheet),
    ),
    spec(
        "Actual Size (100%)",
        sheet(SheetCommand::ZoomActual),
        CommandScope::Viewer(ViewerKind::Sheet),
    ),
    spec(
        "Zoom In",
        doc(DocCommand::ZoomIn),
        CommandScope::Viewer(ViewerKind::Doc),
    ),
    spec(
        "Zoom Out",
        doc(DocCommand::ZoomOut),
        CommandScope::Viewer(ViewerKind::Doc),
    ),
    spec(
        "Actual Size (100%)",
        doc(DocCommand::ZoomActual),
        CommandScope::Viewer(ViewerKind::Doc),
    ),
    spec(
        "Edit / Preview Document",
        doc(DocCommand::ToggleEdit),
        CommandScope::EditableDocument,
    ),
    spec(
        "Save Document",
        doc(DocCommand::SaveEdits),
        CommandScope::EditableDocument,
    ),
    // #534: draft verbs, live in Edit mode only.
    spec(
        "Undo Document Edit",
        doc(DocCommand::Undo),
        CommandScope::EditableDocument,
    ),
    spec(
        "Redo Document Edit",
        doc(DocCommand::Redo),
        CommandScope::EditableDocument,
    ),
    spec(
        "Bold",
        doc(DocCommand::Bold),
        CommandScope::EditableDocument,
    ),
    spec(
        "Italic",
        doc(DocCommand::Italic),
        CommandScope::EditableDocument,
    ),
    spec(
        "Underline",
        doc(DocCommand::Underline),
        CommandScope::EditableDocument,
    ),
    spec(
        "Strikethrough",
        doc(DocCommand::Strikethrough),
        CommandScope::EditableDocument,
    ),
    spec(
        "Cycle Heading Level",
        doc(DocCommand::CycleHeading),
        CommandScope::EditableDocument,
    ),
    spec(
        "Toggle List",
        doc(DocCommand::ToggleList),
        CommandScope::EditableDocument,
    ),
    // #405: explicit heading and list setters — the same controls the
    // Edit-mode control row dispatches, with an explicit none each. No
    // default keybindings. The title row rides the `TitledDocument` scope
    // because ODT cannot store a title heading.
    spec(
        "Title",
        doc(DocCommand::SetHeading(0)),
        CommandScope::TitledDocument,
    ),
    spec(
        "Heading 1",
        doc(DocCommand::SetHeading(1)),
        CommandScope::EditableDocument,
    ),
    spec(
        "Heading 2",
        doc(DocCommand::SetHeading(2)),
        CommandScope::EditableDocument,
    ),
    spec(
        "Heading 3",
        doc(DocCommand::SetHeading(3)),
        CommandScope::EditableDocument,
    ),
    spec(
        "Heading 4",
        doc(DocCommand::SetHeading(4)),
        CommandScope::EditableDocument,
    ),
    spec(
        "Heading 5",
        doc(DocCommand::SetHeading(5)),
        CommandScope::EditableDocument,
    ),
    spec(
        "Heading 6",
        doc(DocCommand::SetHeading(6)),
        CommandScope::EditableDocument,
    ),
    spec(
        "Body Text",
        doc(DocCommand::ClearHeading),
        CommandScope::EditableDocument,
    ),
    spec(
        "Bulleted List",
        doc(DocCommand::SetListKind(
            omni_core::document_text::ListKind::Bullet,
        )),
        CommandScope::EditableDocument,
    ),
    spec(
        "Numbered List",
        doc(DocCommand::SetListKind(
            omni_core::document_text::ListKind::Ordered,
        )),
        CommandScope::EditableDocument,
    ),
    spec(
        "No List",
        doc(DocCommand::ClearList),
        CommandScope::EditableDocument,
    ),
    spec(
        "Add Paragraph",
        doc(DocCommand::AddParagraph),
        CommandScope::EditableDocument,
    ),
    spec(
        "Remove Paragraph",
        doc(DocCommand::RemoveParagraph),
        CommandScope::EditableDocument,
    ),
    spec(
        "Next Table Cell",
        doc(DocCommand::NextCell),
        CommandScope::EditableDocument,
    ),
    spec(
        "Previous Table Cell",
        doc(DocCommand::PreviousCell),
        CommandScope::EditableDocument,
    ),
    spec(
        "Clear Table Cell",
        doc(DocCommand::ClearCell),
        CommandScope::EditableDocument,
    ),
    spec(
        "Find and Replace in Document…",
        doc(DocCommand::OpenFind),
        CommandScope::EditableDocument,
    ),
    spec(
        "Find Next in Document",
        doc(DocCommand::FindNext),
        CommandScope::EditableDocument,
    ),
    spec(
        "Find Previous in Document",
        doc(DocCommand::FindPrevious),
        CommandScope::EditableDocument,
    ),
    spec(
        "Match Case in Document Find",
        doc(DocCommand::ToggleMatchCase),
        CommandScope::EditableDocument,
    ),
    spec(
        "Replace Match in Document",
        doc(DocCommand::ReplaceMatch),
        CommandScope::EditableDocument,
    ),
    spec(
        "Replace All in Document",
        doc(DocCommand::ReplaceAll),
        CommandScope::EditableDocument,
    ),
    spec(
        "Document Outline",
        doc(DocCommand::Review(crate::docx::DocPanel::Outline)),
        CommandScope::Viewer(ViewerKind::Doc),
    ),
    // #402: the other review panels, the simplified copy and the media ZIP are
    // DOCX-only verbs; `DocxDocument` keeps them off ODT tabs while the
    // shared rows and text exports (#645) stay format-neutral.
    spec(
        "Word Comments",
        doc(DocCommand::Review(crate::docx::DocPanel::Comments)),
        CommandScope::DocxDocument,
    ),
    spec(
        "Word Revisions",
        doc(DocCommand::Review(crate::docx::DocPanel::Revisions)),
        CommandScope::DocxDocument,
    ),
    spec(
        "Word Embedded Media",
        doc(DocCommand::Review(crate::docx::DocPanel::Assets)),
        CommandScope::DocxDocument,
    ),
    spec(
        "Compare Word Draft with Loaded Text",
        doc(DocCommand::Review(crate::docx::DocPanel::Compare)),
        CommandScope::DocxDocument,
    ),
    export(
        "Extract Document Text…",
        doc(DocCommand::Export(crate::docx::DocExport::Text)),
        CommandScope::Viewer(ViewerKind::Doc),
    ),
    export(
        "Save Simplified Copy of Word Document…",
        doc(DocCommand::Export(crate::docx::DocExport::Simplified)),
        CommandScope::DocxDocument,
    ),
    export(
        "Export Document as PDF…",
        doc(DocCommand::Export(crate::docx::DocExport::Pdf)),
        CommandScope::Viewer(ViewerKind::Doc),
    ),
    export(
        "Export Document as Markdown…",
        doc(DocCommand::Export(crate::docx::DocExport::Markdown)),
        CommandScope::Viewer(ViewerKind::Doc),
    ),
    export(
        "Export Document as HTML…",
        doc(DocCommand::Export(crate::docx::DocExport::Html)),
        CommandScope::Viewer(ViewerKind::Doc),
    ),
    export(
        "Export Document Tables as CSV…",
        doc(DocCommand::Export(crate::docx::DocExport::Csv)),
        CommandScope::Viewer(ViewerKind::Doc),
    ),
    export(
        "Export Word Media as ZIP…",
        doc(DocCommand::Export(crate::docx::DocExport::Media)),
        CommandScope::DocxDocument,
    ),
    spec(
        "Play/Pause Audio",
        audio(AudioCommand::PlayPause),
        CommandScope::Viewer(ViewerKind::Audio),
    ),
    spec(
        "Edit / Play Audio",
        audio(AudioCommand::ToggleEdit),
        CommandScope::Viewer(ViewerKind::Audio),
    ),
    // #371: Edit-buffer verbs — one registry truth shared by the Edit
    // toolbar, palette, shortcuts, Inspector and context menus.
    spec(
        "Cut Audio Selection",
        audio(AudioCommand::Cut),
        CommandScope::Viewer(ViewerKind::Audio),
    ),
    spec(
        "Copy Audio Selection",
        audio(AudioCommand::Copy),
        CommandScope::Viewer(ViewerKind::Audio),
    ),
    spec(
        "Paste into Audio Selection",
        audio(AudioCommand::Paste),
        CommandScope::Viewer(ViewerKind::Audio),
    ),
    spec(
        "Trim Audio to Selection",
        audio(AudioCommand::Trim),
        CommandScope::Viewer(ViewerKind::Audio),
    ),
    spec(
        "Normalize Audio Selection",
        audio(AudioCommand::Normalize),
        CommandScope::Viewer(ViewerKind::Audio),
    ),
    spec(
        "Fade Audio Selection In",
        audio(AudioCommand::FadeIn),
        CommandScope::Viewer(ViewerKind::Audio),
    ),
    spec(
        "Fade Audio Selection Out",
        audio(AudioCommand::FadeOut),
        CommandScope::Viewer(ViewerKind::Audio),
    ),
    spec(
        "Undo Audio Edit",
        audio(AudioCommand::Undo),
        CommandScope::Viewer(ViewerKind::Audio),
    ),
    spec(
        "Redo Audio Edit",
        audio(AudioCommand::Redo),
        CommandScope::Viewer(ViewerKind::Audio),
    ),
    spec(
        "Select All Audio",
        audio(AudioCommand::SelectAll),
        CommandScope::Viewer(ViewerKind::Audio),
    ),
    spec(
        "Pin Audio Selection Start",
        audio(AudioCommand::SetSelectionStart),
        CommandScope::Viewer(ViewerKind::Audio),
    ),
    spec(
        "Pin Audio Selection End",
        audio(AudioCommand::SetSelectionEnd),
        CommandScope::Viewer(ViewerKind::Audio),
    ),
    spec(
        "Clear Audio Selection",
        audio(AudioCommand::ClearSelection),
        CommandScope::Viewer(ViewerKind::Audio),
    ),
    spec(
        "Edit a WAV Copy",
        audio(AudioCommand::EditWavCopy),
        CommandScope::Viewer(ViewerKind::Audio),
    ),
    export(
        "Export Audio to WAV",
        audio(AudioCommand::ExportWav),
        CommandScope::Viewer(ViewerKind::Audio),
    ),
    export(
        "Export Audio to FLAC",
        audio(AudioCommand::ExportFlac),
        CommandScope::Viewer(ViewerKind::Audio),
    ),
    export(
        "Export Audio to AAC in M4A",
        audio(AudioCommand::ExportAac),
        CommandScope::Viewer(ViewerKind::Audio),
    ),
    export(
        "Export Audio to MP3",
        audio(AudioCommand::ExportMp3),
        CommandScope::Viewer(ViewerKind::Audio),
    ),
    export(
        "Export Audio to Opus",
        audio(AudioCommand::ExportOpus),
        CommandScope::Viewer(ViewerKind::Audio),
    ),
    spec(
        "Convert Audio…",
        audio(AudioCommand::ConvertWithOptions),
        CommandScope::Viewer(ViewerKind::Audio),
    ),
    spec(
        "Split Audio by Markers / Chapters…",
        audio(AudioCommand::SplitByMarkers),
        CommandScope::Viewer(ViewerKind::Audio),
    ),
    export(
        "Extract AAC Stream",
        audio(AudioCommand::ExtractAac),
        CommandScope::Viewer(ViewerKind::Audio),
    ),
    export(
        "Remux AAC to M4A",
        audio(AudioCommand::RemuxM4a),
        CommandScope::Viewer(ViewerKind::Audio),
    ),
    export(
        "Export Audio Tags as JSON",
        audio(AudioCommand::ExportTags),
        CommandScope::Viewer(ViewerKind::Audio),
    ),
    export(
        "Export Cover as PNG",
        audio(AudioCommand::ExportArtwork),
        CommandScope::Viewer(ViewerKind::Audio),
    ),
    spec(
        "Copy Audio Technical Details",
        audio(AudioCommand::CopyDetails),
        CommandScope::Viewer(ViewerKind::Audio),
    ),
    spec(
        "Next Audio Stream",
        audio(AudioCommand::NextTrack),
        CommandScope::Viewer(ViewerKind::Audio),
    ),
    spec(
        "Solo Next Audio Channel",
        audio(AudioCommand::NextChannel),
        CommandScope::Viewer(ViewerKind::Audio),
    ),
    spec(
        "Set A/B Loop or Clear",
        audio(AudioCommand::SetLoop),
        CommandScope::Viewer(ViewerKind::Audio),
    ),
    spec(
        "Add Audio Marker",
        audio(AudioCommand::AddMarker),
        CommandScope::Viewer(ViewerKind::Audio),
    ),
    spec(
        "Loop Current Chapter or Cue",
        audio(AudioCommand::LoopChapter),
        CommandScope::Viewer(ViewerKind::Audio),
    ),
    spec(
        "Next Audio Marker or Chapter",
        audio(AudioCommand::NextMarker),
        CommandScope::Viewer(ViewerKind::Audio),
    ),
    spec(
        "Toggle Audio Spectrogram",
        audio(AudioCommand::ToggleSpectrum),
        CommandScope::Viewer(ViewerKind::Audio),
    ),
    spec(
        "Cancel Audio Export",
        audio(AudioCommand::CancelExport),
        CommandScope::Viewer(ViewerKind::Audio),
    ),
    spec(
        "Play/Pause Video",
        video(VideoCommand::PlayPause),
        CommandScope::Viewer(ViewerKind::Video),
    ),
    spec(
        "Seek Backward",
        video(VideoCommand::SeekBackward),
        CommandScope::Viewer(ViewerKind::Video),
    ),
    spec(
        "Seek Forward",
        video(VideoCommand::SeekForward),
        CommandScope::Viewer(ViewerKind::Video),
    ),
    spec(
        "Seek to Start",
        video(VideoCommand::SeekTo(0)),
        CommandScope::Viewer(ViewerKind::Video),
    ),
    spec(
        "Set Trim Start",
        video(VideoCommand::SetTrimStart),
        CommandScope::Viewer(ViewerKind::Video),
    ),
    spec(
        "Set Trim End",
        video(VideoCommand::SetTrimEnd),
        CommandScope::Viewer(ViewerKind::Video),
    ),
    spec(
        "Clear Trim Range",
        video(VideoCommand::ClearTrim),
        CommandScope::Viewer(ViewerKind::Video),
    ),
    spec(
        "Trim Video…",
        video(VideoCommand::Trim),
        CommandScope::Viewer(ViewerKind::Video),
    ),
    spec(
        "Extract Audio from Video…",
        video(VideoCommand::ExtractAudio),
        CommandScope::Viewer(ViewerKind::Video),
    ),
    spec(
        "Capture Video Frame…",
        video(VideoCommand::CaptureFrame),
        CommandScope::Viewer(ViewerKind::Video),
    ),
    spec(
        "Convert to MP4…",
        video(VideoCommand::ConvertToMp4),
        CommandScope::Viewer(ViewerKind::Video),
    ),
    spec(
        "Export Video as GIF / WebP…",
        video(VideoCommand::ExportGif),
        CommandScope::Viewer(ViewerKind::Video),
    ),
    spec(
        "Add Subtitles to Video…",
        video(VideoCommand::AddSubtitles),
        CommandScope::Viewer(ViewerKind::Video),
    ),
    spec(
        "Watermark Video…",
        video(VideoCommand::Watermark),
        CommandScope::Viewer(ViewerKind::Video),
    ),
    spec(
        "Seek Audio Backward",
        audio(AudioCommand::SeekBackward),
        CommandScope::Viewer(ViewerKind::Audio),
    ),
    spec(
        "Seek Audio Forward",
        audio(AudioCommand::SeekForward),
        CommandScope::Viewer(ViewerKind::Audio),
    ),
    spec(
        "Go to Audio Start",
        audio(AudioCommand::GoToStart),
        CommandScope::Viewer(ViewerKind::Audio),
    ),
    spec(
        "Go to Audio End",
        audio(AudioCommand::GoToEnd),
        CommandScope::Viewer(ViewerKind::Audio),
    ),
    export(
        "Export Markdown as HTML…",
        Command::Export(omni_core::export::Export::Html),
        CommandScope::Editor,
    ),
    export(
        "Export Markdown as Plain Text…",
        Command::Export(omni_core::export::Export::Plain),
        CommandScope::Editor,
    ),
    export(
        "Export HTML as Plain Text…",
        Command::Export(omni_core::export::Export::HtmlPlain),
        CommandScope::Editor,
    ),
    export(
        "Export HTML as Markdown…",
        Command::Export(omni_core::export::Export::HtmlMarkdown),
        CommandScope::Editor,
    ),
    export(
        "Export Source as Markdown Code Block…",
        Command::Export(omni_core::export::Export::Markdown),
        CommandScope::Editor,
    ),
    export(
        "Export Python as Jupyter Notebook…",
        Command::Export(omni_core::export::Export::Notebook),
        CommandScope::Editor,
    ),
    export(
        "Export JSON Array as JSON Lines…",
        Command::Export(omni_core::export::Export::JsonLines),
        CommandScope::Editor,
    ),
    export(
        "Export Records or Config as JSON…",
        Command::Export(omni_core::export::Export::Json),
        CommandScope::Editor,
    ),
    export(
        "Export Records as CSV…",
        Command::Export(omni_core::export::Export::Csv),
        CommandScope::Editor,
    ),
    export(
        "Export Records as TSV…",
        Command::Export(omni_core::export::Export::Tsv),
        CommandScope::Editor,
    ),
    export(
        "Export JSON as YAML…",
        Command::Export(omni_core::export::Export::Yaml),
        CommandScope::Editor,
    ),
    export(
        "Export JSON as TOML…",
        Command::Export(omni_core::export::Export::Toml),
        CommandScope::Editor,
    ),
    export(
        "Export Text with LF…",
        Command::Export(omni_core::export::Export::Lf),
        CommandScope::Editor,
    ),
    export(
        "Export Text with CRLF…",
        Command::Export(omni_core::export::Export::Crlf),
        CommandScope::Editor,
    ),
    export(
        "Export Text as UTF-16 LE…",
        Command::Export(omni_core::export::Export::Utf16),
        CommandScope::Editor,
    ),
    export(
        "Export Binary Property List…",
        Command::Export(omni_core::export::Export::BinaryPlist),
        CommandScope::Editor,
    ),
    spec(
        "Validate Against Local JSON Schema…",
        Command::CheckSchema,
        CommandScope::JsonEditor,
    ),
    spec("Format JSON", Command::FormatJson, CommandScope::JsonEditor),
    spec("Minify JSON", Command::MinifyJson, CommandScope::JsonEditor),
    spec(
        "Validate JSON",
        Command::ValidateJson,
        CommandScope::JsonEditor,
    ),
    spec(
        "Show JSON Tree",
        Command::ShowJsonTree,
        CommandScope::JsonEditor,
    ),
    spec(
        "Edit Markdown Source",
        Command::EditMarkdownSource,
        CommandScope::Markdown,
    ),
    spec(
        "Split Markdown Source and Preview",
        Command::SplitMarkdown,
        CommandScope::Markdown,
    ),
    spec(
        "Show JSON Source",
        Command::EditJsonSource,
        CommandScope::JsonEditor,
    ),
    spec(
        "Preview Markdown",
        Command::PreviewMarkdown,
        CommandScope::MarkdownSource,
    ),
    spec(
        "Toggle Markdown Outline",
        Command::ToggleMarkdownOutline,
        CommandScope::MarkdownSource,
    ),
    spec(
        "Toggle Markdown Heading Follow",
        Command::ToggleMarkdownFollow,
        CommandScope::MarkdownSource,
    ),
    spec("Format HTML", Command::FormatHtml, CommandScope::HtmlEditor),
    spec(
        "Encode HTML Entities",
        Command::HtmlEntityEncode,
        CommandScope::HtmlEditor,
    ),
    spec(
        "Decode HTML Entities",
        Command::HtmlEntityDecode,
        CommandScope::HtmlEditor,
    ),
    spec(
        "Toggle HTML Outline",
        Command::ToggleHtmlOutline,
        CommandScope::HtmlEditor,
    ),
    spec(
        "Preview HTML",
        Command::PreviewHtml,
        CommandScope::HtmlEditor,
    ),
    spec(
        "Edit HTML Source",
        Command::EditHtmlSource,
        CommandScope::HtmlEditor,
    ),
    spec(
        "Split HTML Source and Preview",
        Command::SplitHtml,
        CommandScope::HtmlEditor,
    ),
    spec(
        "Preview Score",
        Command::PreviewScore,
        CommandScope::ScoreSource,
    ),
    spec(
        "Edit Score Source",
        Command::EditScoreSource,
        CommandScope::ScoreSource,
    ),
    spec(
        "Split Score Source and Preview",
        Command::SplitScore,
        CommandScope::ScoreSource,
    ),
    export(
        "Extract to .musicxml",
        Command::ExtractScore,
        CommandScope::PackedScore,
    ),
    export(
        "Export Score as PDF",
        Command::ExportScorePdf,
        CommandScope::Score,
    ),
    export(
        "Export Score as MIDI",
        Command::ExportScoreMidi,
        CommandScope::Score,
    ),
    export(
        "Export Score as .mxl",
        Command::ExportScoreMxl,
        CommandScope::ScoreSource,
    ),
    export(
        "Transpose Score…",
        Command::TransposeScore,
        CommandScope::Score,
    ),
    export(
        "Extract Part…",
        Command::ExtractScorePart,
        CommandScope::Score,
    ),
    export(
        "Explode SATB to Four Staves",
        Command::ExplodeScore,
        CommandScope::Score,
    ),
    export(
        "Implode SATB to Two Staves",
        Command::ImplodeScore,
        CommandScope::Score,
    ),
    spec(
        "Run Python Script",
        Command::RunPythonScript,
        CommandScope::PythonEditor,
    ),
    spec(
        "3D Reset View (Isometric)",
        model3d(Model3dCommand::View(CameraPreset::Default)),
        CommandScope::Viewer(ViewerKind::Model3d),
    ),
    spec(
        "3D Front View",
        model3d(Model3dCommand::View(CameraPreset::Front)),
        CommandScope::Viewer(ViewerKind::Model3d),
    ),
    spec(
        "3D Back View",
        model3d(Model3dCommand::View(CameraPreset::Back)),
        CommandScope::Viewer(ViewerKind::Model3d),
    ),
    spec(
        "3D Left View",
        model3d(Model3dCommand::View(CameraPreset::Left)),
        CommandScope::Viewer(ViewerKind::Model3d),
    ),
    spec(
        "3D Right View",
        model3d(Model3dCommand::View(CameraPreset::Right)),
        CommandScope::Viewer(ViewerKind::Model3d),
    ),
    spec(
        "3D Top View",
        model3d(Model3dCommand::View(CameraPreset::Top)),
        CommandScope::Viewer(ViewerKind::Model3d),
    ),
    spec(
        "3D Bottom View",
        model3d(Model3dCommand::View(CameraPreset::Bottom)),
        CommandScope::Viewer(ViewerKind::Model3d),
    ),
    spec(
        "Render Double-Sided",
        model3d(Model3dCommand::ToggleDoubleSided),
        CommandScope::Viewer(ViewerKind::Model3d),
    ),
    spec(
        "3D Shaded Renderer",
        model3d(Model3dCommand::Shaded),
        CommandScope::Viewer(ViewerKind::Model3d),
    ),
    spec(
        "3D Wireframe Renderer",
        model3d(Model3dCommand::Wireframe),
        CommandScope::Viewer(ViewerKind::Model3d),
    ),
    spec(
        "3D Software Renderer",
        model3d(Model3dCommand::Software),
        CommandScope::Viewer(ViewerKind::Model3d),
    ),
    spec(
        "3D RealityKit Renderer",
        model3d(Model3dCommand::RealityKit),
        CommandScope::Viewer(ViewerKind::Model3d),
    ),
    spec(
        "3D OpenUSD Storm Renderer",
        model3d(Model3dCommand::Storm),
        CommandScope::Viewer(ViewerKind::Model3d),
    ),
    spec(
        "3D Ray Traced Renderer",
        model3d(Model3dCommand::RayTraced),
        CommandScope::Viewer(ViewerKind::Model3d),
    ),
    spec(
        "Toggle 3D Source Split",
        model3d(Model3dCommand::ToggleSourceSplit),
        CommandScope::Viewer(ViewerKind::Model3d),
    ),
    export(
        "Export Snapshot as PNG",
        model3d(Model3dCommand::ExportSnapshotPng),
        CommandScope::Viewer(ViewerKind::Model3d),
    ),
    spec(
        "Preview on Apple Vision Pro",
        model3d(Model3dCommand::PreviewOnVisionPro),
        CommandScope::Viewer(ViewerKind::Model3d),
    ),
    spec(
        "Add 3D Annotation",
        model3d(Model3dCommand::ToggleAnnotationTool),
        CommandScope::Viewer(ViewerKind::Model3d),
    ),
    spec(
        "Orbit Around Picked Point",
        model3d(Model3dCommand::ToggleOrbitTarget),
        CommandScope::Viewer(ViewerKind::Model3d),
    ),
    spec(
        "Delete Selected Annotation",
        model3d(Model3dCommand::DeleteSelectedAnnotation),
        CommandScope::Viewer(ViewerKind::Model3d),
    ),
    spec(
        "Save Annotations Copy",
        model3d(Model3dCommand::SaveAnnotationsCopy),
        CommandScope::Viewer(ViewerKind::Model3d),
    ),
    spec(
        "Add to Scene (Compare 3D File)…",
        model3d(Model3dCommand::CompareWithFile),
        CommandScope::Viewer(ViewerKind::Model3d),
    ),
    spec(
        "Clear Scene Comparison",
        model3d(Model3dCommand::ClearComparison),
        CommandScope::Viewer(ViewerKind::Model3d),
    ),
    spec(
        "Previous Chapter",
        epub(EpubCommand::PreviousChapter),
        CommandScope::Viewer(ViewerKind::Epub),
    ),
    spec(
        "Next Chapter",
        epub(EpubCommand::NextChapter),
        CommandScope::Viewer(ViewerKind::Epub),
    ),
    export(
        "Export Book as PDF…",
        epub(EpubCommand::ExportPdf),
        CommandScope::Viewer(ViewerKind::Epub),
    ),
    export(
        "Export as Rich Formatted PDF…",
        epub(EpubCommand::ExportRichPdf),
        CommandScope::Viewer(ViewerKind::Epub),
    ),
    // #394: palette row gated additionally on a live chapter selection
    // (the workspace's palette gate), mirroring the PDF viewer's Copy
    // Selection row.
    spec(
        "Copy Selection",
        epub(EpubCommand::CopySelection),
        CommandScope::Viewer(ViewerKind::Epub),
    ),
    // #395: the opt-in focused reading view. Deliberately no default
    // keybinding anywhere — global or reader-context.
    spec(
        "Toggle Focused Reading",
        epub(EpubCommand::ToggleFocusedReading),
        CommandScope::Viewer(ViewerKind::Epub),
    ),
    export(
        "Export Book as Text…",
        epub(EpubCommand::ExportText(EpubExportScope::Book)),
        CommandScope::Viewer(ViewerKind::Epub),
    ),
    export(
        "Export Book as Markdown…",
        epub(EpubCommand::ExportMarkdown(EpubExportScope::Book)),
        CommandScope::Viewer(ViewerKind::Epub),
    ),
    export(
        "Export Chapter as Text…",
        epub(EpubCommand::ExportText(EpubExportScope::Chapter)),
        CommandScope::Viewer(ViewerKind::Epub),
    ),
    export(
        "Export Chapter as Markdown…",
        epub(EpubCommand::ExportMarkdown(EpubExportScope::Chapter)),
        CommandScope::Viewer(ViewerKind::Epub),
    ),
    // #396: per-book reader preferences. No default
    // keybindings; the toolbar's preference controls dispatch these same
    // rows.
    spec(
        "Increase Reader Font Size",
        epub(EpubCommand::IncreaseFontSize),
        CommandScope::Viewer(ViewerKind::Epub),
    ),
    spec(
        "Decrease Reader Font Size",
        epub(EpubCommand::DecreaseFontSize),
        CommandScope::Viewer(ViewerKind::Epub),
    ),
    spec(
        "Next Reader Font",
        epub(EpubCommand::CycleFontFamily),
        CommandScope::Viewer(ViewerKind::Epub),
    ),
    spec(
        "Cycle Reader Appearance",
        epub(EpubCommand::CycleAppearance),
        CommandScope::Viewer(ViewerKind::Epub),
    ),
    spec(
        "Next Slide",
        slides(SlidesCommand::NextSlide),
        CommandScope::Viewer(ViewerKind::Slides),
    ),
    spec(
        "Previous Slide",
        slides(SlidesCommand::PreviousSlide),
        CommandScope::Viewer(ViewerKind::Slides),
    ),
    spec(
        "Toggle Speaker Notes",
        slides(SlidesCommand::ToggleNotes),
        CommandScope::Viewer(ViewerKind::Slides),
    ),
    spec(
        "Next Page",
        score(ScoreCommand::NextPage),
        CommandScope::Viewer(ViewerKind::Score),
    ),
    spec(
        "Previous Page",
        score(ScoreCommand::PreviousPage),
        CommandScope::Viewer(ViewerKind::Score),
    ),
    spec(
        "Go to Page…",
        score(ScoreCommand::GoToPage),
        CommandScope::Viewer(ViewerKind::Score),
    ),
    spec(
        "Go to Measure…",
        score(ScoreCommand::GoToMeasure),
        CommandScope::Viewer(ViewerKind::Score),
    ),
    spec(
        "Zoom In",
        score(ScoreCommand::ZoomIn),
        CommandScope::Viewer(ViewerKind::Score),
    ),
    spec(
        "Zoom Out",
        score(ScoreCommand::ZoomOut),
        CommandScope::Viewer(ViewerKind::Score),
    ),
    spec(
        "Fit Width",
        score(ScoreCommand::ZoomFit),
        CommandScope::Viewer(ViewerKind::Score),
    ),
    spec(
        "Fit Page",
        score(ScoreCommand::ZoomFitPage),
        CommandScope::Viewer(ViewerKind::Score),
    ),
    spec(
        "Actual Size (100%)",
        score(ScoreCommand::ZoomActual),
        CommandScope::Viewer(ViewerKind::Score),
    ),
    spec(
        "Continuous Scroll Layout",
        score(ScoreCommand::SetLayout(PdfLayoutMode::Continuous)),
        CommandScope::Viewer(ViewerKind::Score),
    ),
    spec(
        "Single Page Layout",
        score(ScoreCommand::SetLayout(PdfLayoutMode::SinglePage)),
        CommandScope::Viewer(ViewerKind::Score),
    ),
    spec(
        "Two Pages Layout",
        score(ScoreCommand::SetLayout(PdfLayoutMode::TwoPages)),
        CommandScope::Viewer(ViewerKind::Score),
    ),
    spec(
        "Toggle Score Problems",
        score(ScoreCommand::ToggleProblems),
        CommandScope::Viewer(ViewerKind::Score),
    ),
    spec(
        "Play/Pause Score",
        playback(PlaybackCommand::PlayPause),
        CommandScope::Viewer(ViewerKind::Score),
    ),
    spec(
        "Return to Start",
        playback(PlaybackCommand::ReturnToStart),
        CommandScope::Viewer(ViewerKind::Score),
    ),
    spec(
        "Slow Down Playback",
        playback(PlaybackCommand::Slower),
        CommandScope::Viewer(ViewerKind::Score),
    ),
    spec(
        "Speed Up Playback",
        playback(PlaybackCommand::Faster),
        CommandScope::Viewer(ViewerKind::Score),
    ),
    spec(
        "Original Tempo",
        playback(PlaybackCommand::OriginalTempo),
        CommandScope::Viewer(ViewerKind::Score),
    ),
    spec(
        "Loop from This Measure",
        playback(PlaybackCommand::LoopStart),
        CommandScope::Viewer(ViewerKind::Score),
    ),
    spec(
        "Loop to This Measure",
        playback(PlaybackCommand::LoopEnd),
        CommandScope::Viewer(ViewerKind::Score),
    ),
    spec(
        "Clear Loop",
        playback(PlaybackCommand::ClearLoop),
        CommandScope::Viewer(ViewerKind::Score),
    ),
    spec(
        "Toggle Count-In",
        playback(PlaybackCommand::ToggleCountIn),
        CommandScope::Viewer(ViewerKind::Score),
    ),
    spec(
        "Next Character Page",
        Command::Viewer(ViewerCommand::Font(
            crate::viewer_commands::FontCommand::NextCharacters,
        )),
        CommandScope::Viewer(ViewerKind::Font),
    ),
    spec(
        "Previous Character Page",
        Command::Viewer(ViewerCommand::Font(
            crate::viewer_commands::FontCommand::PreviousCharacters,
        )),
        CommandScope::Viewer(ViewerKind::Font),
    ),
    spec(
        "Next Font Face",
        Command::Viewer(ViewerCommand::Font(
            crate::viewer_commands::FontCommand::NextFace,
        )),
        CommandScope::Viewer(ViewerKind::Font),
    ),
    spec(
        "Previous Font Face",
        Command::Viewer(ViewerCommand::Font(
            crate::viewer_commands::FontCommand::PreviousFace,
        )),
        CommandScope::Viewer(ViewerKind::Font),
    ),
    spec(
        "Reset Preview Text",
        Command::Viewer(ViewerCommand::Font(
            crate::viewer_commands::FontCommand::ResetPreview,
        )),
        CommandScope::Viewer(ViewerKind::Font),
    ),
    // Utilities — unified printing (#459). One Print row for the printable
    // surfaces (Image, PDF, Browser); palette, File menu, ⌘P and the
    // generated context menus share it. Deliberately away from the
    // viewer-specific sections above.
    export(
        "Export Page as PDF…",
        Command::ExportWebPdf(crate::web_pdf::Surface::Page),
        CommandScope::Browser,
    ),
    export(
        "Export HTML as PDF…",
        Command::ExportWebPdf(crate::web_pdf::Surface::Html),
        CommandScope::HtmlEditor,
    ),
    export(
        "Export Markdown as PDF…",
        Command::ExportWebPdf(crate::web_pdf::Surface::Markdown),
        CommandScope::Markdown,
    ),
    export(
        "Export as PDF…",
        Command::ExportWebPdf(crate::web_pdf::Surface::Text),
        CommandScope::PlainEditor,
    ),
    export(
        "Capture Page Screenshot…",
        Command::CapturePage,
        CommandScope::Capturable,
    ),
    spec(
        "Capture Website URL…",
        Command::CaptureWebsite,
        CommandScope::Always,
    ),
    spec("Print…", Command::Print, CommandScope::Printable),
    // Utilities — New from Clipboard (#460). One row for the pasteboard
    // import, shared by palette and File menu; `ClipboardMedia` hides it
    // entirely when the clipboard holds no compatible image or PDF.
    spec(
        "New from Clipboard",
        Command::NewFromClipboard,
        CommandScope::ClipboardMedia,
    ),
    // Utilities — capture and device import (#461). The three Take
    // Screenshot targets and the scanner / iPhone-iPad imports share the
    // #460 staged-dirty-tab lifecycle. Always offered: permission and
    // hardware honesty happen at dispatch (a denied Screen Recording
    // permission raises a transient pill rather than hiding the row, so
    // invoking can still prompt once).
    spec(
        "Take Screenshot from Selection",
        Command::TakeScreenshot(omni_core::device_import::CaptureTarget::Selection),
        CommandScope::Always,
    ),
    spec(
        "Take Screenshot from Window",
        Command::TakeScreenshot(omni_core::device_import::CaptureTarget::Window),
        CommandScope::Always,
    ),
    spec(
        "Take Screenshot from Entire Screen",
        Command::TakeScreenshot(omni_core::device_import::CaptureTarget::EntireScreen),
        CommandScope::Always,
    ),
    spec(
        "Import from Scanner…",
        Command::ImportFromScanner,
        CommandScope::Always,
    ),
    spec(
        "Import from iPhone or iPad…",
        Command::ImportFromDevice,
        CommandScope::Always,
    ),
    spec(
        "Import from Camera…",
        Command::ImportFromCamera,
        CommandScope::Always,
    ),
    // Utilities — native Share Sheet (#464). The system
    // NSSharingServicePicker owns the actual sharing; the row gates on the
    // resolved file targets (the #321 `FileTarget` scope), so pathless
    // unsaved tabs honestly lack it and the File menu, Explorer context
    // menu, palette and media viewer context menus all share the row.
    spec("Share…", Command::Share, CommandScope::FileTarget),
    // Utilities — local speech (#464). Start/Stop Speaking plus the two
    // session-only rate steps ride the `Speakable` text-bearing surfaces;
    // nothing is persisted and the system voices are never downloaded.
    spec("Start Speaking", Command::Speak, CommandScope::Speakable),
    spec(
        "Stop Speaking",
        Command::StopSpeaking,
        CommandScope::Speakable,
    ),
    spec(
        "Speak Faster",
        Command::SpeakFaster,
        CommandScope::Speakable,
    ),
    spec(
        "Speak Slower",
        Command::SpeakSlower,
        CommandScope::Speakable,
    ),
    spec(
        "Edit Metadata…",
        Command::EditMetadata,
        CommandScope::Always,
    ),
    export(
        "Export Metadata as JSON…",
        Command::ExportMetadata,
        CommandScope::Always,
    ),
    export(
        "Export Selection Metadata as CSV…",
        Command::ExportSelectionMetadata(false),
        CommandScope::Always,
    ),
    export(
        "Export Selection Metadata as JSON…",
        Command::ExportSelectionMetadata(true),
        CommandScope::Always,
    ),
];

/// #395: commands that belong on the Shortcuts cheatsheet despite carrying
/// no default keybinding. They render under Viewers with an empty shortcut
/// column; Settings overrides do not apply (there is nothing to override).
pub(crate) const UNBOUND_CHEATSHEET_COMMANDS: &[Command] = &[
    Command::ToggleToolbar,
    Command::FocusToolbar,
    video(VideoCommand::SetTrimStart),
    video(VideoCommand::SetTrimEnd),
    video(VideoCommand::ClearTrim),
    video(VideoCommand::Trim),
    video(VideoCommand::ExtractAudio),
    video(VideoCommand::CaptureFrame),
    video(VideoCommand::ConvertToMp4),
    video(VideoCommand::ExportGif),
    video(VideoCommand::AddSubtitles),
    video(VideoCommand::Watermark),
    epub(EpubCommand::ToggleFocusedReading),
    // #396: per-book reader preferences ride the cheatsheet unbound too.
    epub(EpubCommand::IncreaseFontSize),
    epub(EpubCommand::DecreaseFontSize),
    epub(EpubCommand::CycleFontFamily),
    epub(EpubCommand::CycleAppearance),
    // #534: the document formatting verbs without a default key.
    doc(DocCommand::Strikethrough),
    doc(DocCommand::CycleHeading),
    doc(DocCommand::ToggleList),
    // #405: the explicit heading and list setters ride unbound too.
    doc(DocCommand::SetHeading(0)),
    doc(DocCommand::SetHeading(1)),
    doc(DocCommand::SetHeading(2)),
    doc(DocCommand::SetHeading(3)),
    doc(DocCommand::SetHeading(4)),
    doc(DocCommand::SetHeading(5)),
    doc(DocCommand::SetHeading(6)),
    doc(DocCommand::ClearHeading),
    doc(DocCommand::SetListKind(
        omni_core::document_text::ListKind::Bullet,
    )),
    doc(DocCommand::SetListKind(
        omni_core::document_text::ListKind::Ordered,
    )),
    doc(DocCommand::ClearList),
    doc(DocCommand::ToggleMatchCase),
    doc(DocCommand::ReplaceMatch),
    doc(DocCommand::ReplaceAll),
    doc(DocCommand::AddParagraph),
    doc(DocCommand::RemoveParagraph),
    doc(DocCommand::NextCell),
    doc(DocCommand::PreviousCell),
    doc(DocCommand::ClearCell),
];

/// Global default shortcut entry: `(default_key, command, low_precedence)`.
/// `low_precedence` entries install before custom overrides so GPUI's
/// later-wins precedence preserves existing user shortcuts.
pub(crate) const GLOBAL_SHORTCUTS: &[(&'static str, Command, bool)] = &[
    ("ctrl-tab", Command::NextTab, true),
    ("ctrl-shift-tab", Command::PreviousTab, true),
    ("cmd-n", Command::NewWindow, false),
    ("cmd-q", Command::Quit, false),
    ("cmd-shift-s", Command::SaveAs, false),
    ("cmd-alt-shift-right", Command::SplitRight, true),
    ("cmd-alt-shift-down", Command::SplitDown, true),
    ("cmd-alt-shift-left", Command::SplitLeft, true),
    ("cmd-alt-shift-up", Command::SplitUp, true),
    ("ctrl-1", Command::JumpToTab(1), false),
    ("ctrl-2", Command::JumpToTab(2), false),
    ("ctrl-3", Command::JumpToTab(3), false),
    ("ctrl-4", Command::JumpToTab(4), false),
    ("ctrl-5", Command::JumpToTab(5), false),
    ("ctrl-6", Command::JumpToTab(6), false),
    ("ctrl-7", Command::JumpToTab(7), false),
    ("ctrl-8", Command::JumpToTab(8), false),
    ("ctrl-9", Command::JumpToLastTab, false),
    ("cmd-shift-t", Command::ReopenClosedTab, false),
    ("cmd-alt-z", Command::Zen, false),
    ("cmd-alt-left", Command::FocusPaneLeft, true),
    ("cmd-alt-right", Command::FocusPaneRight, true),
    ("cmd-alt-up", Command::FocusPaneUp, true),
    ("cmd-alt-down", Command::FocusPaneDown, true),
    ("ctrl-alt-right", Command::FocusNextPane, true),
    ("ctrl-alt-left", Command::FocusPreviousPane, true),
    ("cmd-b", Command::Explorer, false),
    // #354: Toggle Hidden Files is global (⌘.) regardless of focused pane;
    // the legacy Explorer-only ⌘. table row was retired for it.
    ("cmd-.", Command::ToggleHiddenFiles, false),
    ("cmd-alt-c", Command::CopyPath, false),
    ("cmd-alt-shift-c", Command::CopyPosixPath, false),
    ("cmd-alt-b", Command::Inspector, false),
    // #321: Show in Finder's single binding — global only, never in a
    // context table or Explorer key handler; ⌘R (Refresh) stays untouched.
    ("cmd-alt-r", Command::ShowInFinder, false),
    ("cmd-j", Command::Terminal, false),
    ("cmd-shift-b", Command::Browser, false),
    ("cmd-k", Command::Palette, false),
    ("cmd-p", Command::FindFile, false),
    ("cmd-shift-f", Command::FindAcrossRoots, false),
    ("cmd-t", Command::NewTab, false),
    ("cmd-w", Command::Close, false),
    ("cmd-s", Command::Save, false),
    // OS-integrated Edit verbs: defaults so the native Edit menu shows key
    // equivalents; the editor's own input-context bindings for the same keys
    // still win while an input is focused.
    ("cmd-z", Command::Undo, false),
    ("cmd-shift-z", Command::Redo, false),
    ("cmd-x", Command::Cut, false),
    ("cmd-c", Command::Copy, false),
    ("cmd-v", Command::Paste, false),
    ("cmd-a", Command::SelectAll, false),
    ("cmd-o", Command::OpenFile, false),
    ("cmd-,", Command::Settings, false),
    ("cmd-/", Command::Shortcuts, false),
];

/// Global commands with no default binding that Settings can still bind.
pub(crate) const UNBOUND_SHORTCUTS: &[Command] = &[
    Command::DuplicateTab,
    Command::FocusToolbar,
    Command::ToggleToolbar,
    // #642
    Command::CaptureWebsite,
    // #460: the ticket names ⌘N, but New Window owns that global key
    // already, so New from Clipboard ships unbound and rebindable.
    Command::NewFromClipboard,
    // #461: capture and device imports ship unbound and rebindable.
    Command::TakeScreenshot(omni_core::device_import::CaptureTarget::Selection),
    Command::TakeScreenshot(omni_core::device_import::CaptureTarget::Window),
    Command::TakeScreenshot(omni_core::device_import::CaptureTarget::EntireScreen),
    Command::ImportFromScanner,
    Command::ImportFromDevice,
    Command::ImportFromCamera,
    // #464: Share and the speech verbs ship unbound and rebindable.
    Command::Share,
    Command::Speak,
    Command::StopSpeaking,
    Command::SpeakFaster,
    Command::SpeakSlower,
    Command::CancelCurrentJob,
    Command::CancelAllJobs,
    Command::ShowJobs,
    Command::RetryLastFailedJob,
    Command::ClearCompletedJobs,
    Command::Convert,
    Command::Optimize,
    Command::ExportEpub,
    Command::ExportSvgPdf,
    Command::OptimizeSvg,
    Command::TraceImage,
    Command::ExportDrawingSvg,
    Command::ExportDrawingPdf,
    Command::ExportDrawingPng,
    Command::ExportMesh,
    Command::ExportFont,
    Command::SubsetFont,
    Command::ExportSlidesMarkdown,
    Command::ExportSlidesText,
    Command::ExportSlidesMedia,
    Command::ExportSlidesPdf,
    Command::ExportSlidesImages,
    Command::BatchConvert,
    Command::BatchOptimize,
    Command::CompressSelectedPdfs,
    Command::WatermarkImage,
    Command::GenerateThumbnail,
    Command::CreateContactSheet,
    Command::MergeAudio,
    Command::EditAudioMetadata,
    Command::CreateArchive,
    Command::EditMetadata,
    Command::ExportMetadata,
    Command::ExportSelectionMetadata(false),
    Command::ExportSelectionMetadata(true),
    Command::MergeSheets,
    Command::MergeSelectedPdfs,
    Command::ComparePdfs,
    Command::RunPdfPipeline,
    Command::BatesNumberPdfs,
    Command::CombineImagesToPdf,
];

/// Editor shortcuts: `(default_key, command)`. Rebindable in Settings like
/// global shortcuts, but live only while an editor or its find bar holds
/// focus. A command's first row is its rebindable default; later rows are
/// aliases that an override replaces. An empty default is unbound.
pub(crate) const EDITOR_SHORTCUTS: &[(&str, Command)] = &[
    ("cmd-f", find(FindVerb::Open)),
    ("cmd-=", Command::IncreaseEditorFontSize),
    ("cmd-+", Command::IncreaseEditorFontSize),
    ("cmd-shift-=", Command::IncreaseEditorFontSize),
    ("cmd--", Command::DecreaseEditorFontSize),
    ("cmd-0", Command::ResetEditorFontSize),
    // No default binding: listed so Settings can bind them.
    ("", find(FindVerb::Next)),
    ("", find(FindVerb::Previous)),
    ("", find(FindVerb::Replace)),
    ("", find(FindVerb::ReplaceAll)),
];

/// The editor table with valid Settings overrides applied.
pub(crate) fn editor_keys(
    overrides: &std::collections::BTreeMap<String, String>,
) -> Vec<(String, Command)> {
    let mut keys: Vec<(String, Command)> = Vec::new();
    for &(default, command) in EDITOR_SHORTCUTS {
        let custom = overrides
            .get(&format!("{command:?}"))
            .filter(|key| crate::commands::valid_shortcut(key));
        match custom {
            Some(_) if keys.iter().any(|(_, seen)| *seen == command) => {}
            Some(key) => keys.push((key.clone(), command)),
            None => keys.push((default.to_owned(), command)),
        }
    }
    keys
}

/// Every row the Settings shortcut editor offers: `(default_key, command)`.
pub(crate) fn rebindable_shortcuts() -> Vec<(&'static str, Command)> {
    let mut rows: Vec<(&'static str, Command)> = GLOBAL_SHORTCUTS
        .iter()
        .map(|&(key, command, _)| (key, command))
        .collect();
    rows.extend(UNBOUND_SHORTCUTS.iter().map(|&command| ("", command)));
    for &(key, command) in EDITOR_SHORTCUTS {
        if !rows.iter().any(|(_, seen)| *seen == command) {
            rows.push((key, command));
        }
    }
    rows
}

/// Viewer key-context bindings: `(key, command, context)`.
pub(crate) const CONTEXT_BINDINGS: &[(&'static str, Command, &'static str)] = &[
    // #462: the slideshow overlay's own keys, bound in its key context.
    (
        "escape",
        Command::Slideshow(crate::slideshow::SlideshowCommand::Stop),
        KEY_CTX_SLIDESHOW,
    ),
    (
        "right",
        Command::Slideshow(crate::slideshow::SlideshowCommand::Next),
        KEY_CTX_SLIDESHOW,
    ),
    (
        "left",
        Command::Slideshow(crate::slideshow::SlideshowCommand::Previous),
        KEY_CTX_SLIDESHOW,
    ),
    (
        "space",
        Command::Slideshow(crate::slideshow::SlideshowCommand::TogglePlayPause),
        KEY_CTX_SLIDESHOW,
    ),
    (
        "f",
        Command::Slideshow(crate::slideshow::SlideshowCommand::ToggleFitActual),
        KEY_CTX_SLIDESHOW,
    ),
    (
        "i",
        Command::Slideshow(crate::slideshow::SlideshowCommand::CycleInterval),
        KEY_CTX_SLIDESHOW,
    ),
    // Editor find field (#502)
    ("enter", find(FindVerb::Next), KEY_CTX_EDITOR_FIND_INPUT),
    (
        "shift-enter",
        find(FindVerb::Previous),
        KEY_CTX_EDITOR_FIND_INPUT,
    ),
    ("escape", find(FindVerb::Close), KEY_CTX_EDITOR_FIND_INPUT),
    (
        "enter",
        find(FindVerb::Replace),
        KEY_CTX_EDITOR_REPLACE_INPUT,
    ),
    (
        "escape",
        find(FindVerb::Close),
        KEY_CTX_EDITOR_REPLACE_INPUT,
    ),
    // Image viewer (13)
    ("shift-=", img(ImageViewCommand::ZoomIn), KEY_CTX_IMAGE),
    ("=", img(ImageViewCommand::ZoomIn), KEY_CTX_IMAGE),
    ("+", img(ImageViewCommand::ZoomIn), KEY_CTX_IMAGE),
    ("-", img(ImageViewCommand::ZoomOut), KEY_CTX_IMAGE),
    ("cmd-0", img(ImageViewCommand::ZoomFit), KEY_CTX_IMAGE),
    ("cmd-1", img(ImageViewCommand::ZoomActual), KEY_CTX_IMAGE),
    ("up", img(ImageViewCommand::PanUp), KEY_CTX_IMAGE),
    ("down", img(ImageViewCommand::PanDown), KEY_CTX_IMAGE),
    ("alt-left", img(ImageViewCommand::PanLeft), KEY_CTX_IMAGE),
    ("alt-right", img(ImageViewCommand::PanRight), KEY_CTX_IMAGE),
    ("left", img(ImageViewCommand::PreviousImage), KEY_CTX_IMAGE),
    ("right", img(ImageViewCommand::NextImage), KEY_CTX_IMAGE),
    // #462: the loupe lens. The canvas-only context keeps the backtick
    // typing a backtick inside text inputs (the SVG source editor).
    (
        "`",
        img(ImageViewCommand::ToggleLoupe),
        KEY_CTX_IMAGE_CANVAS,
    ),
    ("pagedown", img(ImageViewCommand::NextPage), KEY_CTX_IMAGE),
    ("pageup", img(ImageViewCommand::PreviousPage), KEY_CTX_IMAGE),
    (
        "cmd-alt-2",
        img(ImageViewCommand::ToggleTiffThumbnails),
        KEY_CTX_IMAGE,
    ),
    (
        "space",
        img(ImageViewCommand::TogglePlayback),
        KEY_CTX_IMAGE_CANVAS,
    ),
    (".", img(ImageViewCommand::NextFrame), KEY_CTX_IMAGE_CANVAS),
    (
        ",",
        img(ImageViewCommand::PreviousFrame),
        KEY_CTX_IMAGE_CANVAS,
    ),
    (
        "cmd-alt-t",
        img(ImageViewCommand::ToggleFrameStrip),
        KEY_CTX_IMAGE,
    ),
    (
        "cmd-alt-f",
        img(ImageViewCommand::ExportCurrentFrame),
        KEY_CTX_IMAGE,
    ),
    (
        "cmd-alt-shift-f",
        img(ImageViewCommand::ExportAllFrames),
        KEY_CTX_IMAGE,
    ),
    (
        "cmd-alt-shift-g",
        img(ImageViewCommand::ConvertAnimation),
        KEY_CTX_IMAGE,
    ),
    (
        "cmd-alt-e",
        img(ImageViewCommand::ExportCurrentPage),
        KEY_CTX_IMAGE,
    ),
    (
        "cmd-alt-shift-e",
        img(ImageViewCommand::ExportAllPages),
        KEY_CTX_IMAGE,
    ),
    ("cmd-c", img(ImageViewCommand::CopyImage), KEY_CTX_IMAGE),
    // #459: ⌘P prints through the unified command while a printable
    // surface is focused; outside them the global ⌘P (Find Workspace File)
    // stays untouched.
    ("cmd-p", Command::Print, KEY_CTX_IMAGE),
    // PDF viewer (26)
    // #436: ⌘[ / ⌘] mirror the browser's Go Back / Go Forward glyphs over the
    // PDF's internal jump history; the PDF key context keeps them from
    // clobbering browser and directory navigation bindings.
    ("cmd-[", pdf(PdfCommand::GoBack), KEY_CTX_PDF),
    ("cmd-]", pdf(PdfCommand::GoForward), KEY_CTX_PDF),
    // #350: ⌘C copies the drag text selection; the non-input context keeps
    // HUD input fields' own ⌘C (their text copy) untouched.
    (
        "cmd-c",
        pdf(PdfCommand::CopySelection),
        KEY_CTX_PDF_NON_INPUT,
    ),
    (
        "pageup",
        pdf(PdfCommand::PreviousPage),
        KEY_CTX_PDF_NON_INPUT,
    ),
    ("left", pdf(PdfCommand::PreviousPage), KEY_CTX_PDF_NON_INPUT),
    ("pagedown", pdf(PdfCommand::NextPage), KEY_CTX_PDF_NON_INPUT),
    ("right", pdf(PdfCommand::NextPage), KEY_CTX_PDF_NON_INPUT),
    ("cmd-shift-=", pdf(PdfCommand::ZoomIn), KEY_CTX_PDF),
    ("cmd-=", pdf(PdfCommand::ZoomIn), KEY_CTX_PDF),
    ("cmd-+", pdf(PdfCommand::ZoomIn), KEY_CTX_PDF),
    ("shift-=", pdf(PdfCommand::ZoomIn), KEY_CTX_PDF_NON_INPUT),
    ("=", pdf(PdfCommand::ZoomIn), KEY_CTX_PDF_NON_INPUT),
    ("+", pdf(PdfCommand::ZoomIn), KEY_CTX_PDF_NON_INPUT),
    ("cmd--", pdf(PdfCommand::ZoomOut), KEY_CTX_PDF),
    ("-", pdf(PdfCommand::ZoomOut), KEY_CTX_PDF_NON_INPUT),
    ("cmd-0", pdf(PdfCommand::ZoomFit), KEY_CTX_PDF),
    ("cmd-1", pdf(PdfCommand::ZoomActual), KEY_CTX_PDF),
    ("cmd-2", pdf(PdfCommand::ZoomFitPage), KEY_CTX_PDF),
    // #437 reading ergonomics: layout modes on ⌥⌘1-4 mirroring the palette
    // order, dark appearance and metrics unit on ⌥⌘D / ⌥⌘M, personal
    // bookmarks on ⌘B (shadowing the global Explorer toggle inside the PDF
    // viewer) and their rail on ⌥⌘B.
    (
        "cmd-alt-1",
        pdf(PdfCommand::SetLayout(
            omni_core::pdf_reading::PdfLayoutMode::Continuous,
        )),
        KEY_CTX_PDF,
    ),
    (
        "cmd-alt-2",
        pdf(PdfCommand::SetLayout(
            omni_core::pdf_reading::PdfLayoutMode::SinglePage,
        )),
        KEY_CTX_PDF,
    ),
    (
        "cmd-alt-3",
        pdf(PdfCommand::SetLayout(
            omni_core::pdf_reading::PdfLayoutMode::TwoPages,
        )),
        KEY_CTX_PDF,
    ),
    (
        "cmd-alt-4",
        pdf(PdfCommand::SetLayout(
            omni_core::pdf_reading::PdfLayoutMode::ContactSheet,
        )),
        KEY_CTX_PDF,
    ),
    (
        "cmd-alt-d",
        pdf(PdfCommand::ToggleDarkAppearance),
        KEY_CTX_PDF,
    ),
    ("cmd-alt-m", pdf(PdfCommand::CycleMetricsUnit), KEY_CTX_PDF),
    ("cmd-b", pdf(PdfCommand::ToggleBookmark), KEY_CTX_PDF),
    (
        "cmd-alt-b",
        pdf(PdfCommand::ToggleBookmarksRail),
        KEY_CTX_PDF,
    ),
    ("cmd-f", pdf(PdfCommand::OpenFind), KEY_CTX_PDF),
    ("enter", pdf(PdfCommand::FindNext), KEY_CTX_PDF_NON_INPUT),
    ("cmd-g", pdf(PdfCommand::FindNext), KEY_CTX_PDF),
    (
        "shift-enter",
        pdf(PdfCommand::FindPrevious),
        KEY_CTX_PDF_NON_INPUT,
    ),
    ("cmd-shift-g", pdf(PdfCommand::FindPrevious), KEY_CTX_PDF),
    ("escape", pdf(PdfCommand::CloseFind), KEY_CTX_PDF),
    // #462: the loupe lens over PDF pages; outside inputs so the backtick
    // still types in the HUD fields.
    ("`", pdf(PdfCommand::ToggleLoupe), KEY_CTX_PDF_NON_INPUT),
    // #459: unified Print on ⌘P; the non-input form keeps HUD inputs' own
    // keystrokes untouched.
    ("cmd-p", Command::Print, KEY_CTX_PDF_NON_INPUT),
    // #438 page-edit session: Delete/Backspace delete the rail selection
    // (or the current page), ⌘A selects all thumbnails, ⌘⇧R/⌘⇧L rotate.
    // Undo/Redo stay global (⌘Z/⌘⇧Z) and map through the same pdf_edit_verb
    // routing the audio viewer uses.
    (
        "backspace",
        pdf(PdfCommand::DeletePages),
        KEY_CTX_PDF_NON_INPUT,
    ),
    (
        "delete",
        pdf(PdfCommand::DeletePages),
        KEY_CTX_PDF_NON_INPUT,
    ),
    (
        "cmd-a",
        pdf(PdfCommand::SelectAllPages),
        KEY_CTX_PDF_NON_INPUT,
    ),
    (
        "cmd-shift-r",
        pdf(PdfCommand::RotatePagesRight),
        KEY_CTX_PDF,
    ),
    ("cmd-shift-l", pdf(PdfCommand::RotatePagesLeft), KEY_CTX_PDF),
    ("enter", pdf(PdfCommand::FindNext), KEY_CTX_PDF_SEARCH_INPUT),
    (
        "shift-enter",
        pdf(PdfCommand::FindPrevious),
        KEY_CTX_PDF_SEARCH_INPUT,
    ),
    (
        "escape",
        pdf(PdfCommand::CloseFind),
        KEY_CTX_PDF_SEARCH_INPUT,
    ),
    // HUD pill inline edit inputs: Esc cancels the draft and refocuses the PDF.
    (
        "escape",
        pdf(PdfCommand::CancelHudEdit),
        KEY_CTX_PDF_EDIT_INPUT,
    ),
    // #446 interactive form filling: Tab / Shift-Tab walk the fields in
    // document tab order; Space toggles the focused checkbox while the
    // canvas context (PdfFormFocus) holds it — both stay outside inputs,
    // whose own rows below outrank them.
    ("tab", pdf(PdfCommand::NextFormField), KEY_CTX_PDF_NON_INPUT),
    (
        "shift-tab",
        pdf(PdfCommand::PreviousFormField),
        KEY_CTX_PDF_NON_INPUT,
    ),
    (
        "space",
        pdf(PdfCommand::ToggleFocusedFormField),
        KEY_CTX_PDF_FORM_FOCUS,
    ),
    (
        "enter",
        pdf(PdfCommand::ToggleFocusedFormField),
        KEY_CTX_PDF_FORM_FOCUS,
    ),
    (
        "escape",
        pdf(PdfCommand::CancelFormField),
        KEY_CTX_PDF_FORM_FOCUS,
    ),
    (
        "up",
        pdf(PdfCommand::StepFormChoice(-1)),
        KEY_CTX_PDF_FORM_FOCUS,
    ),
    (
        "down",
        pdf(PdfCommand::StepFormChoice(1)),
        KEY_CTX_PDF_FORM_FOCUS,
    ),
    (
        "left",
        pdf(PdfCommand::StepFormChoice(-1)),
        KEY_CTX_PDF_FORM_FOCUS,
    ),
    (
        "right",
        pdf(PdfCommand::StepFormChoice(1)),
        KEY_CTX_PDF_FORM_FOCUS,
    ),
    (
        "backspace",
        pdf(PdfCommand::IgnoreFormKey),
        KEY_CTX_PDF_FORM_FOCUS,
    ),
    (
        "delete",
        pdf(PdfCommand::IgnoreFormKey),
        KEY_CTX_PDF_FORM_FOCUS,
    ),
    (
        "cmd-a",
        pdf(PdfCommand::IgnoreFormKey),
        KEY_CTX_PDF_FORM_FOCUS,
    ),
    (
        "cmd-c",
        pdf(PdfCommand::IgnoreFormKey),
        KEY_CTX_PDF_FORM_FOCUS,
    ),
    (
        "cmd-x",
        pdf(PdfCommand::IgnoreFormKey),
        KEY_CTX_PDF_FORM_FOCUS,
    ),
    (
        "cmd-v",
        pdf(PdfCommand::IgnoreFormKey),
        KEY_CTX_PDF_FORM_FOCUS,
    ),
    // The inline form-field editor keeps text-editing keys to itself:
    // Enter commits, Tab / Shift-Tab commit and advance, Escape cancels.
    // The deeper PdfFormEdit > Input context outranks every plain viewer
    // row (mirroring SheetCellEdit > Input).
    (
        "enter",
        pdf(PdfCommand::CommitFormField),
        KEY_CTX_PDF_FORM_EDIT_INPUT,
    ),
    (
        "tab",
        pdf(PdfCommand::NextFormField),
        KEY_CTX_PDF_FORM_EDIT_INPUT,
    ),
    (
        "shift-tab",
        pdf(PdfCommand::PreviousFormField),
        KEY_CTX_PDF_FORM_EDIT_INPUT,
    ),
    (
        "escape",
        pdf(PdfCommand::CancelFormField),
        KEY_CTX_PDF_FORM_EDIT_INPUT,
    ),
    // Sheet viewer (10)
    (
        "cmd-c",
        sheet(SheetCommand::CopySelection),
        KEY_CTX_SHEET_NON_INPUT,
    ),
    (
        "up",
        sheet(SheetCommand::MoveSelection(-1, 0)),
        KEY_CTX_SHEET_NON_INPUT,
    ),
    (
        "down",
        sheet(SheetCommand::MoveSelection(1, 0)),
        KEY_CTX_SHEET_NON_INPUT,
    ),
    (
        "left",
        sheet(SheetCommand::MoveSelection(0, -1)),
        KEY_CTX_SHEET_NON_INPUT,
    ),
    (
        "right",
        sheet(SheetCommand::MoveSelection(0, 1)),
        KEY_CTX_SHEET_NON_INPUT,
    ),
    (
        "shift-up",
        sheet(SheetCommand::ExtendSelection(-1, 0)),
        KEY_CTX_SHEET_NON_INPUT,
    ),
    (
        "shift-down",
        sheet(SheetCommand::ExtendSelection(1, 0)),
        KEY_CTX_SHEET_NON_INPUT,
    ),
    (
        "shift-left",
        sheet(SheetCommand::ExtendSelection(0, -1)),
        KEY_CTX_SHEET_NON_INPUT,
    ),
    (
        "shift-right",
        sheet(SheetCommand::ExtendSelection(0, 1)),
        KEY_CTX_SHEET_NON_INPUT,
    ),
    (
        "escape",
        sheet(SheetCommand::ClearSelection),
        KEY_CTX_SHEET_NON_INPUT,
    ),
    (
        "shift-enter",
        sheet(SheetCommand::FindPrevious),
        KEY_CTX_SHEET_NON_INPUT,
    ),
    (
        "cmd-shift-g",
        sheet(SheetCommand::FindPrevious),
        KEY_CTX_SHEET,
    ),
    (
        "enter",
        sheet(SheetCommand::FindNext),
        KEY_CTX_SHEET_FIND_INPUT,
    ),
    (
        "shift-enter",
        sheet(SheetCommand::FindPrevious),
        KEY_CTX_SHEET_FIND_INPUT,
    ),
    (
        "home",
        sheet(SheetCommand::JumpEdge(0, -1)),
        KEY_CTX_SHEET_NON_INPUT,
    ),
    (
        "end",
        sheet(SheetCommand::JumpEdge(0, 1)),
        KEY_CTX_SHEET_NON_INPUT,
    ),
    (
        "cmd-up",
        sheet(SheetCommand::JumpEdge(-1, 0)),
        KEY_CTX_SHEET_NON_INPUT,
    ),
    (
        "cmd-down",
        sheet(SheetCommand::JumpEdge(1, 0)),
        KEY_CTX_SHEET_NON_INPUT,
    ),
    (
        "cmd-left",
        sheet(SheetCommand::JumpEdge(0, -1)),
        KEY_CTX_SHEET_NON_INPUT,
    ),
    (
        "cmd-right",
        sheet(SheetCommand::JumpEdge(0, 1)),
        KEY_CTX_SHEET_NON_INPUT,
    ),
    ("cmd-g", sheet(SheetCommand::GoToCell), KEY_CTX_SHEET),
    // #419: ⌘E moves the shared edit session between grid and formula bar.
    // The SheetViewer context stays in scope while the shared input holds
    // focus, so the verb works from both hosts.
    ("cmd-e", sheet(SheetCommand::FocusFormulaBar), KEY_CTX_SHEET),
    (
        "enter",
        sheet(SheetCommand::CommitGoTo),
        KEY_CTX_SHEET_GOTO_INPUT,
    ),
    ("cmd-shift-=", sheet(SheetCommand::ZoomIn), KEY_CTX_SHEET),
    ("cmd-=", sheet(SheetCommand::ZoomIn), KEY_CTX_SHEET),
    ("cmd-+", sheet(SheetCommand::ZoomIn), KEY_CTX_SHEET),
    ("cmd--", sheet(SheetCommand::ZoomOut), KEY_CTX_SHEET),
    ("cmd-0", sheet(SheetCommand::ZoomActual), KEY_CTX_SHEET),
    // Inline cell-edit input (#417): Enter/Tab commit-and-move, Escape
    // cancels. These must sit after `gpui_component::init` in install
    // order so they win the same-depth keymap race against the input's own
    // enter/tab/escape bindings.
    (
        "enter",
        sheet(SheetCommand::CommitCellEditDown),
        KEY_CTX_SHEET_EDIT_INPUT,
    ),
    (
        "tab",
        sheet(SheetCommand::CommitCellEditRight),
        KEY_CTX_SHEET_EDIT_INPUT,
    ),
    (
        "escape",
        sheet(SheetCommand::CancelCellEdit),
        KEY_CTX_SHEET_EDIT_INPUT,
    ),
    // #419: Enter commits from either surface. After Focus Grid the grid
    // holds focus while the shared session stays open, so the grid's own
    // Enter routes the commit; it no-ops without a session, and a focused
    // input keeps its own binding via the deeper !Input exclusion.
    (
        "enter",
        sheet(SheetCommand::CommitCellEditDown),
        KEY_CTX_SHEET_NON_INPUT,
    ),
    // Word document viewer (5)
    ("cmd-shift-=", doc(DocCommand::ZoomIn), KEY_CTX_DOC),
    ("cmd-=", doc(DocCommand::ZoomIn), KEY_CTX_DOC),
    ("cmd-+", doc(DocCommand::ZoomIn), KEY_CTX_DOC),
    ("cmd--", doc(DocCommand::ZoomOut), KEY_CTX_DOC),
    ("cmd-0", doc(DocCommand::ZoomActual), KEY_CTX_DOC),
    // #534: the input form outranks the global ⌘B/⌘I; the wrapper form
    // resolves the shortcut hints in menus and tooltips.
    ("cmd-b", doc(DocCommand::Bold), KEY_CTX_DOC_EDIT),
    ("cmd-b", doc(DocCommand::Bold), KEY_CTX_DOC_EDIT_INPUT),
    ("cmd-i", doc(DocCommand::Italic), KEY_CTX_DOC_EDIT),
    ("cmd-i", doc(DocCommand::Italic), KEY_CTX_DOC_EDIT_INPUT),
    ("cmd-u", doc(DocCommand::Underline), KEY_CTX_DOC_EDIT),
    ("cmd-u", doc(DocCommand::Underline), KEY_CTX_DOC_EDIT_INPUT),
    ("cmd-f", doc(DocCommand::OpenFind), KEY_CTX_DOC_EDIT),
    ("cmd-f", doc(DocCommand::OpenFind), KEY_CTX_DOC_EDIT_INPUT),
    ("cmd-g", doc(DocCommand::FindNext), KEY_CTX_DOC_EDIT),
    ("cmd-g", doc(DocCommand::FindNext), KEY_CTX_DOC_EDIT_INPUT),
    ("cmd-g", doc(DocCommand::FindNext), KEY_CTX_DOC_FIND_INPUT),
    (
        "cmd-shift-g",
        doc(DocCommand::FindPrevious),
        KEY_CTX_DOC_EDIT,
    ),
    (
        "cmd-shift-g",
        doc(DocCommand::FindPrevious),
        KEY_CTX_DOC_EDIT_INPUT,
    ),
    (
        "cmd-shift-g",
        doc(DocCommand::FindPrevious),
        KEY_CTX_DOC_FIND_INPUT,
    ),
    ("enter", doc(DocCommand::FindNext), KEY_CTX_DOC_FIND_INPUT),
    (
        "shift-enter",
        doc(DocCommand::FindPrevious),
        KEY_CTX_DOC_FIND_INPUT,
    ),
    ("escape", doc(DocCommand::CloseFind), KEY_CTX_DOC_FIND_INPUT),
    // AVKit owns the seek keys.
    (
        "space",
        video(VideoCommand::PlayPause),
        KEY_CTX_VIDEO_NON_INPUT,
    ),
    // Audio viewer (5)
    (
        "space",
        audio(AudioCommand::PlayPause),
        KEY_CTX_AUDIO_NON_INPUT,
    ),
    (
        "left",
        audio(AudioCommand::SeekBackward),
        KEY_CTX_AUDIO_NON_INPUT,
    ),
    (
        "right",
        audio(AudioCommand::SeekForward),
        KEY_CTX_AUDIO_NON_INPUT,
    ),
    (
        "cmd-left",
        audio(AudioCommand::GoToStart),
        KEY_CTX_AUDIO_NON_INPUT,
    ),
    (
        "cmd-right",
        audio(AudioCommand::GoToEnd),
        KEY_CTX_AUDIO_NON_INPUT,
    ),
    // #367: bracket selection pins and escape clear, shared by Play and Edit.
    (
        "[",
        audio(AudioCommand::SetSelectionStart),
        KEY_CTX_AUDIO_NON_INPUT,
    ),
    (
        "]",
        audio(AudioCommand::SetSelectionEnd),
        KEY_CTX_AUDIO_NON_INPUT,
    ),
    (
        "escape",
        audio(AudioCommand::ClearSelection),
        KEY_CTX_AUDIO_NON_INPUT,
    ),
    // File explorer & directory tabs (3)
    ("backspace", Command::DeleteFile, KEY_CTX_FILES_NON_INPUT),
    ("delete", Command::DeleteFile, KEY_CTX_FILES_NON_INPUT),
    (
        "cmd-backspace",
        Command::DeleteFile,
        KEY_CTX_FILES_NON_INPUT,
    ),
    // #335: ⌘A select-all is routed through the registry too, so palette
    // and shortcut plumbing see it uniformly; the Explorer's own key
    // handler still claims the keystroke first (stop_propagation).
    ("cmd-a", Command::SelectAll, KEY_CTX_FILES_NON_INPUT),
    // Browser tab surface (#218): strictly context-scoped to the Browser
    // view's key context, so ⌘R (Reload) and ⌘[ / ⌘] / ⌘L never shadow
    // editors, directory tabs or other viewers. ⌘L stays live inside the
    // address input itself (re-focus + select-the-URL is idempotent there).
    ("cmd-[", bnav(BrowserCommand::Back), KEY_CTX_BROWSER),
    ("cmd-]", bnav(BrowserCommand::Forward), KEY_CTX_BROWSER),
    ("cmd-r", bnav(BrowserCommand::Reload), KEY_CTX_BROWSER),
    (
        "cmd-l",
        bnav(BrowserCommand::FocusAddressBar),
        KEY_CTX_BROWSER,
    ),
    // #459: ⌘P prints the page through the unified command (replacing the
    // browser-only palette row's routing).
    ("cmd-p", Command::Print, KEY_CTX_BROWSER),
    // #294: ⌘D duplicates the selection through the unified dispatcher so it
    // can never shadow text-editor shortcuts (context-gated like Delete).
    ("cmd-d", Command::Duplicate, KEY_CTX_FILES_NON_INPUT),
    // #309: Get Info (⌘I) mirrors ⌘D: Files && !Input so it never shadows
    // text-editor shortcuts.
    ("cmd-i", Command::GetInfo, KEY_CTX_FILES_NON_INPUT),
    (
        "0",
        model3d(Model3dCommand::View(CameraPreset::Default)),
        KEY_CTX_MODEL3D,
    ),
    (
        "1",
        model3d(Model3dCommand::View(CameraPreset::Front)),
        KEY_CTX_MODEL3D,
    ),
    (
        "2",
        model3d(Model3dCommand::View(CameraPreset::Back)),
        KEY_CTX_MODEL3D,
    ),
    (
        "3",
        model3d(Model3dCommand::View(CameraPreset::Left)),
        KEY_CTX_MODEL3D,
    ),
    (
        "4",
        model3d(Model3dCommand::View(CameraPreset::Right)),
        KEY_CTX_MODEL3D,
    ),
    (
        "5",
        model3d(Model3dCommand::View(CameraPreset::Top)),
        KEY_CTX_MODEL3D,
    ),
    (
        "6",
        model3d(Model3dCommand::View(CameraPreset::Bottom)),
        KEY_CTX_MODEL3D,
    ),
    (
        "d",
        model3d(Model3dCommand::ToggleDoubleSided),
        KEY_CTX_MODEL3D,
    ),
    ("s", model3d(Model3dCommand::Shaded), KEY_CTX_MODEL3D),
    ("w", model3d(Model3dCommand::Wireframe), KEY_CTX_MODEL3D),
    ("c", model3d(Model3dCommand::Software), KEY_CTX_MODEL3D),
    ("r", model3d(Model3dCommand::RealityKit), KEY_CTX_MODEL3D),
    ("o", model3d(Model3dCommand::Storm), KEY_CTX_MODEL3D),
    ("t", model3d(Model3dCommand::RayTraced), KEY_CTX_MODEL3D),
    ("n", compare(CompareCommand::NextChange), KEY_CTX_COMPARE),
    (
        "p",
        compare(CompareCommand::PreviousChange),
        KEY_CTX_COMPARE,
    ),
    ("cmd-=", compare(CompareCommand::ZoomIn), KEY_CTX_COMPARE),
    ("cmd--", compare(CompareCommand::ZoomOut), KEY_CTX_COMPARE),
    ("cmd-0", compare(CompareCommand::ZoomFit), KEY_CTX_COMPARE),
    ("right", compare(CompareCommand::NextPage), KEY_CTX_COMPARE),
    (
        "left",
        compare(CompareCommand::PreviousPage),
        KEY_CTX_COMPARE,
    ),
    ("left", slides(SlidesCommand::PreviousSlide), KEY_CTX_SLIDES),
    ("up", slides(SlidesCommand::PreviousSlide), KEY_CTX_SLIDES),
    (
        "pageup",
        slides(SlidesCommand::PreviousSlide),
        KEY_CTX_SLIDES,
    ),
    ("right", slides(SlidesCommand::NextSlide), KEY_CTX_SLIDES),
    ("down", slides(SlidesCommand::NextSlide), KEY_CTX_SLIDES),
    ("pagedown", slides(SlidesCommand::NextSlide), KEY_CTX_SLIDES),
    // Score viewer (#668): the PDF viewer's page, zoom and layout keys, with
    // ⌘G for measures and Preview's ⌥⌘G for pages.
    (
        "pageup",
        score(ScoreCommand::PreviousPage),
        KEY_CTX_SCORE_NON_INPUT,
    ),
    (
        "left",
        score(ScoreCommand::PreviousPage),
        KEY_CTX_SCORE_NON_INPUT,
    ),
    (
        "pagedown",
        score(ScoreCommand::NextPage),
        KEY_CTX_SCORE_NON_INPUT,
    ),
    (
        "right",
        score(ScoreCommand::NextPage),
        KEY_CTX_SCORE_NON_INPUT,
    ),
    ("cmd-shift-=", score(ScoreCommand::ZoomIn), KEY_CTX_SCORE),
    ("cmd-=", score(ScoreCommand::ZoomIn), KEY_CTX_SCORE),
    ("cmd-+", score(ScoreCommand::ZoomIn), KEY_CTX_SCORE),
    (
        "shift-=",
        score(ScoreCommand::ZoomIn),
        KEY_CTX_SCORE_NON_INPUT,
    ),
    ("=", score(ScoreCommand::ZoomIn), KEY_CTX_SCORE_NON_INPUT),
    ("+", score(ScoreCommand::ZoomIn), KEY_CTX_SCORE_NON_INPUT),
    ("cmd--", score(ScoreCommand::ZoomOut), KEY_CTX_SCORE),
    ("-", score(ScoreCommand::ZoomOut), KEY_CTX_SCORE_NON_INPUT),
    ("cmd-0", score(ScoreCommand::ZoomFit), KEY_CTX_SCORE),
    ("cmd-1", score(ScoreCommand::ZoomActual), KEY_CTX_SCORE),
    ("cmd-2", score(ScoreCommand::ZoomFitPage), KEY_CTX_SCORE),
    (
        "cmd-alt-1",
        score(ScoreCommand::SetLayout(PdfLayoutMode::Continuous)),
        KEY_CTX_SCORE,
    ),
    (
        "cmd-alt-2",
        score(ScoreCommand::SetLayout(PdfLayoutMode::SinglePage)),
        KEY_CTX_SCORE,
    ),
    (
        "cmd-alt-3",
        score(ScoreCommand::SetLayout(PdfLayoutMode::TwoPages)),
        KEY_CTX_SCORE,
    ),
    ("cmd-g", score(ScoreCommand::GoToMeasure), KEY_CTX_SCORE),
    ("cmd-alt-g", score(ScoreCommand::GoToPage), KEY_CTX_SCORE),
    ("escape", score(ScoreCommand::Dismiss), KEY_CTX_SCORE),
    (
        "enter",
        score(ScoreCommand::CommitGoTo),
        KEY_CTX_SCORE_GOTO_INPUT,
    ),
    (
        "escape",
        score(ScoreCommand::Dismiss),
        KEY_CTX_SCORE_GOTO_INPUT,
    ),
    // Score playback (#669), with the audio viewer's keys.
    (
        "space",
        playback(PlaybackCommand::PlayPause),
        KEY_CTX_SCORE_NON_INPUT,
    ),
    (
        "cmd-left",
        playback(PlaybackCommand::ReturnToStart),
        KEY_CTX_SCORE_NON_INPUT,
    ),
    (
        "[",
        playback(PlaybackCommand::LoopStart),
        KEY_CTX_SCORE_NON_INPUT,
    ),
    (
        "]",
        playback(PlaybackCommand::LoopEnd),
        KEY_CTX_SCORE_NON_INPUT,
    ),
    // EPUB reading surface (#383): prev/next chapter under the reader's own
    // key context, so ←/→ and PageUp/PageDown never shadow the pager or
    // editor — they only bind while an EPUB reading surface is focused.
    ("left", epub(EpubCommand::PreviousChapter), KEY_CTX_EPUB),
    ("pageup", epub(EpubCommand::PreviousChapter), KEY_CTX_EPUB),
    ("right", epub(EpubCommand::NextChapter), KEY_CTX_EPUB),
    ("pagedown", epub(EpubCommand::NextChapter), KEY_CTX_EPUB),
    // #384: Export Book as PDF under the reader's own key context so it
    // never shadows editor shortcuts.
    ("cmd-shift-e", epub(EpubCommand::ExportPdf), KEY_CTX_EPUB),
    // #394: ⌘C copies the chapter text selection; the non-input context
    // keeps a focused edit input's own ⌘C, mirroring the PDF viewer.
    (
        "cmd-c",
        epub(EpubCommand::CopySelection),
        KEY_CTX_EPUB_NON_INPUT,
    ),
];

pub(crate) fn requires_loaded_view(command: &Command) -> bool {
    // Undo / Redo forward to whatever input holds focus, including one on a
    // read-only large-file view.
    if matches!(command, Command::Undo | Command::Redo) {
        return false;
    }
    PALETTE_COMMANDS.iter().any(|s| {
        s.command == *command
            && matches!(
                s.scope,
                CommandScope::Editor
                    | CommandScope::SaveShared
                    | CommandScope::JsonEditor
                    | CommandScope::PythonEditor
                    | CommandScope::MarkdownSource
                    | CommandScope::Markdown
                    | CommandScope::HtmlEditor
                    | CommandScope::Viewer(_)
                    | CommandScope::EditableDocument
            )
    })
}

/// Zero-allocation MRU label lookup for a dispatched command.
pub(crate) fn palette_label(cmd: &Command) -> Option<&'static str> {
    PALETTE_COMMANDS
        .iter()
        .find(|spec| spec.command == *cmd)
        .map(|spec| spec.label)
}

/// Zero-allocation iterator over all registered palette `(label, command)` rows.
pub(crate) fn palette_iter() -> impl Iterator<Item = (&'static str, Command)> {
    PALETTE_COMMANDS
        .iter()
        .map(|spec| (spec.label, spec.command))
}

/// Key context used when resolving a command's shortcut label.
pub(crate) const fn label_context(command: &Command) -> Option<&'static str> {
    match command {
        Command::Viewer(viewer) => Some(viewer.key_context()),
        Command::DeleteFile => Some(KEY_CTX_FILES),
        Command::Duplicate => Some(KEY_CTX_FILES),
        Command::GetInfo => Some(KEY_CTX_FILES),
        Command::BrowserNav(_) => Some(KEY_CTX_BROWSER),
        // #459: every printable key context binds ⌘P, so any one of them
        // resolves the row's shortcut hint for menus and tooltips.
        Command::Print => Some(KEY_CTX_BROWSER),
        _ => None,
    }
}

/// True when `scope` applies to `tab` under the active language/path context.
pub(crate) fn scope_applies(
    tab: Option<&Tab>,
    scope: CommandScope,
    sniffed_json_language: Option<&str>,
    _pathed_json_language: Option<&str>,
    active_path: Option<&Path>,
    files: impl Into<FilesGate>,
    file_targets: &[crate::file_target::FileTarget],
) -> bool {
    let files = files.into();
    let explorer_selection = files.selection;
    let is_editor = matches!(
        tab,
        Some(Tab {
            resource: Resource::Editor(_),
            ..
        })
    );
    let viewer = tab.and_then(Tab::viewer);
    match scope {
        CommandScope::ArchiveListing => files.archive_listing,
        CommandScope::Always => true,
        CommandScope::Directory => matches!(tab.map(|t| &t.resource), Some(Resource::Directory(_))),
        CommandScope::Terminal => matches!(tab.map(|t| &t.resource), Some(Resource::Terminal(_))),
        CommandScope::Editor => is_editor,
        CommandScope::SaveShared => {
            is_editor || viewer.is_some_and(|(kind, _)| kind == ViewerKind::Audio)
        }
        CommandScope::Capturable => {
            matches!(tab.map(|t| &t.resource), Some(Resource::Browser(_)))
                || is_editor
                    && active_path.is_some_and(|p| {
                        omni_core::viewer::is_html_path(p)
                            || omni_core::viewer::markdown_format_from_extension(p).is_some()
                    })
                || viewer.is_some_and(|(kind, _)| kind == ViewerKind::Markdown)
        }
        CommandScope::PlainEditor => {
            is_editor
                && !active_path.is_some_and(|p| {
                    omni_core::viewer::is_html_path(p)
                        || omni_core::viewer::markdown_format_from_extension(p).is_some()
                })
        }
        CommandScope::JsonEditor => {
            let json = omni_core::languages::language_by_id("json").map(|l| l.id);
            is_editor && sniffed_json_language.is_some_and(|lang| json == Some(lang))
        }
        CommandScope::Markdown => {
            (is_editor
                && active_path.is_some_and(|p| {
                    omni_core::viewer::markdown_format_from_extension(p).is_some()
                }))
                || viewer.is_some_and(|(kind, _)| kind == ViewerKind::Markdown)
        }
        CommandScope::MarkdownSource => {
            is_editor
                && active_path
                    .is_some_and(|p| omni_core::viewer::markdown_format_from_extension(p).is_some())
        }
        CommandScope::HtmlEditor => {
            is_editor && active_path.is_some_and(omni_core::viewer::is_html_path)
        }
        CommandScope::PythonEditor => {
            is_editor
                && active_path.is_some_and(|p| {
                    p.extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("py"))
                })
        }
        CommandScope::ExplorerSelection => explorer_selection,
        CommandScope::FilesSurface => files.surface,
        CommandScope::CopyPathTarget => {
            crate::copy_target::copy_target_applies(active_path, explorer_selection)
        }
        CommandScope::FileOrFolderTarget => {
            crate::file_target::file_or_folder_target_applies(file_targets)
        }
        CommandScope::FileTarget => crate::file_target::file_target_applies(file_targets),
        CommandScope::Browser => matches!(
            tab,
            Some(Tab {
                resource: Resource::Browser(_),
                ..
            })
        ),
        // #459: one Print row across the printable surfaces — browser tabs
        // (WebKit's own pipeline) and the Image/PDF media viewers (native
        // NSPrintOperation bridges).
        // #460: New from Clipboard applies wherever the pasteboard offers
        // importable media, whatever tab (or none) is active.
        CommandScope::ClipboardMedia => crate::clipboard_import::clipboard_has_media(),
        CommandScope::Printable => match tab {
            Some(Tab {
                resource: Resource::Browser(_),
                ..
            }) => true,
            Some(Tab {
                resource: Resource::Media { .. },
                ..
            }) => {
                viewer.is_some_and(|(kind, _)| matches!(kind, ViewerKind::Image | ViewerKind::Pdf))
            }
            _ => false,
        },
        CommandScope::ScoreSource => files.score.source,
        CommandScope::PackedScore => files.score.packed,
        CommandScope::Score => files.score.source || files.score.packed,
        CommandScope::Viewer(kind) => {
            viewer.is_some_and(|(owner, _)| owner == kind)
                || kind == ViewerKind::Score && files.score.hosted
        }
        CommandScope::EditableDocument => viewer.is_some_and(|(kind, _)| kind == ViewerKind::Doc),
        // #464: speech rides the text-bearing surfaces — the omni-core
        // `speech_applies` model is the documented gate; this arm mirrors
        // it over the same answers `scope_applies` already holds.
        CommandScope::Speakable => {
            omni_core::speech::speech_applies(is_editor, viewer.map(|(kind, _)| kind))
        }
        // #402: a doc tab whose file is a `.docx`. Gate on the tab's own
        // extension — the format the viewer loaded — not on the active path.
        CommandScope::DocxDocument => viewer.is_some_and(|(kind, path)| {
            kind == ViewerKind::Doc
                && path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("docx"))
        }),
        // #405: same gate shape as `DocxDocument`, inverted for the one
        // format that cannot store a title heading.
        CommandScope::TitledDocument => viewer.is_some_and(|(kind, path)| {
            kind == ViewerKind::Doc
                && !path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("odt"))
        }),
    }
}

/// Cached, metadata-keyed file classifications for the active tab's path,
/// so evaluating every row of [`PALETTE_COMMANDS`] avoids repeated magic-byte
/// reads, animation parses and STL/PLY probes per frame (#655).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct GatePathFacts {
    pub(crate) image_source_format: Option<omni_core::media_transforms::SourceImageFormat>,
    pub(crate) is_svg: bool,
    pub(crate) model3d_source_split: bool,
}

type PathStamp = Option<(Option<std::time::SystemTime>, u64)>;

#[derive(Clone, Debug, PartialEq, Eq)]
struct PathFactKey {
    kind: ViewerKind,
    path: std::path::PathBuf,
    stamp: PathStamp,
}

/// Comfortably more files than panes can show at once, so that visible tabs
/// never evict each other.
const PATH_FACTS_CAPACITY: usize = 32;

/// Per-window memoization cache for expensive inputs to
/// `Workspace::command_gate` (#655). Keyed strictly on cheap metadata
/// `(kind, path, modified, len)` and `(doc, buffer_revision)` so repeated
/// evaluations do zero file reads and zero content sniffing.
#[derive(Default)]
pub(crate) struct CommandGateCache {
    /// Most recently used last, at most [`PATH_FACTS_CAPACITY`].
    path_facts: Vec<(PathFactKey, GatePathFacts)>,
    json_sniff: Option<(omni_core::Id, u64, bool)>,
}

impl CommandGateCache {
    pub(crate) fn json_sniffs(
        &mut self,
        doc: omni_core::Id,
        revision: u64,
        compute: impl FnOnce() -> bool,
    ) -> bool {
        if let Some((cached_doc, cached_rev, sniffs)) = self.json_sniff
            && cached_doc == doc
            && cached_rev == revision
        {
            return sniffs;
        }
        let sniffs = compute();
        self.json_sniff = Some((doc, revision, sniffs));
        sniffs
    }

    pub(crate) fn path_facts(&mut self, tab: Option<&Tab>) -> GatePathFacts {
        let Some((kind @ (ViewerKind::Image | ViewerKind::Model3d), path)) =
            tab.and_then(Tab::viewer)
        else {
            return GatePathFacts::default();
        };
        let stamp = std::fs::metadata(path)
            .ok()
            .map(|meta| (meta.modified().ok(), meta.len()));
        self.path_facts_with(kind, path, stamp, || probe_path_facts(kind, path))
    }

    fn path_facts_with(
        &mut self,
        kind: ViewerKind,
        path: &Path,
        stamp: PathStamp,
        compute: impl FnOnce() -> GatePathFacts,
    ) -> GatePathFacts {
        let cached = self
            .path_facts
            .iter()
            .position(|(key, _)| key.kind == kind && key.path == path)
            .map(|index| self.path_facts.remove(index));
        let (key, facts) = match cached {
            Some((key, facts)) if key.stamp == stamp => (key, facts),
            _ => (
                PathFactKey {
                    kind,
                    path: path.to_path_buf(),
                    stamp,
                },
                compute(),
            ),
        };
        if self.path_facts.len() >= PATH_FACTS_CAPACITY {
            self.path_facts.remove(0);
        }
        self.path_facts.push((key, facts.clone()));
        facts
    }
}

fn probe_path_facts(kind: ViewerKind, path: &Path) -> GatePathFacts {
    match kind {
        ViewerKind::Image => {
            let label = omni_core::viewer::detect_image_format(path);
            let is_svg = label == Some("SVG");
            let image_source_format = label
                .filter(|&l| l != "SVG")
                .and_then(|l| omni_core::media_transforms::source_format_for_label(path, l));
            GatePathFacts {
                image_source_format,
                is_svg,
                model3d_source_split: false,
            }
        }
        ViewerKind::Model3d => GatePathFacts {
            image_source_format: None,
            is_svg: false,
            model3d_source_split: omni_core::model3d::source_split_applies(path),
        },
        _ => GatePathFacts::default(),
    }
}

/// One value describing a tab and the facts the registry judges it by
/// (#692). Facts left out read as absent.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct TabQuery<'a> {
    pub(crate) tab: Option<&'a Tab>,
    pub(crate) sniffed_json_language: Option<&'a str>,
    pub(crate) pathed_json_language: Option<&'a str>,
    pub(crate) active_path: Option<&'a Path>,
    pub(crate) files: FilesGate,
    pub(crate) file_targets: &'a [crate::file_target::FileTarget],
    /// Precomputed [`GatePathFacts`]; without them the file is read.
    pub(crate) path_facts: Option<&'a GatePathFacts>,
}

impl<'a> TabQuery<'a> {
    #[cfg(test)]
    pub(crate) fn tab(tab: Option<&'a Tab>) -> Self {
        Self {
            tab,
            ..Self::default()
        }
    }
}

/// Whether the registry and the file's facts admit `command`. The view's own
/// answer is separate: [`crate::offer::offered`] combines the two.
pub(crate) fn command_applies(query: &TabQuery<'_>, command: &Command) -> bool {
    let TabQuery {
        tab,
        sniffed_json_language,
        pathed_json_language,
        active_path,
        files,
        file_targets,
        path_facts,
    } = *query;
    if let Command::Export(target) = command {
        let ext = active_path
            .and_then(Path::extension)
            .and_then(|v| v.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let json = sniffed_json_language == Some("json") || ext == "json";
        return matches!(tab.map(|t| &t.resource), Some(Resource::Editor(_)))
            && target.applies(&ext, json);
    }
    // #644: only a multi-selection offers a manifest, checked by the gate.
    if matches!(command, Command::ExportSelectionMetadata(_)) {
        return false;
    }
    // #650: editing follows the tab's own file, by format.
    if matches!(command, Command::EditMetadata) {
        // A PDF tab has its own `Edit PDF Metadata…` row (#585).
        return active_path.is_some_and(|path| {
            matches!(
                tab.map(|t| &t.resource),
                Some(Resource::Media { .. } | Resource::Editor(_))
            ) && omni_core::metadata_io::EditTarget::of(path)
                .is_some_and(|target| target != omni_core::metadata_io::EditTarget::Pdf)
        });
    }
    // #644: a metadata report follows the tab's own file.
    if matches!(command, Command::ExportMetadata) {
        return match tab.map(|t| &t.resource) {
            Some(Resource::Media { .. }) => true,
            Some(Resource::Editor(_)) => active_path.is_some(),
            _ => false,
        };
    }
    // #643: thumbnails follow the tab's own file.
    if matches!(
        command,
        Command::GenerateThumbnail | Command::CreateContactSheet
    ) {
        return tab
            .and_then(Tab::viewer)
            .is_some_and(|(_, path)| omni_core::thumbnail::MediaKind::of(path).is_some());
    }
    // #639: watermarking follows the tab's own file.
    if matches!(command, Command::WatermarkImage) {
        return tab
            .and_then(Tab::viewer)
            .and_then(|(_, path)| omni_core::convert::SourceInfo::from_path_hint(path))
            .is_some_and(|info| omni_core::convert::supports_watermark(&info));
    }
    // #630: the named vector verbs follow the tab's own file.
    if matches!(
        command,
        Command::ExportEpub
            | Command::ExportSvgPdf
            | Command::OptimizeSvg
            | Command::TraceImage
            | Command::ExportDrawingSvg
            | Command::ExportDrawingPdf
            | Command::ExportDrawingPng
            | Command::ExportMesh
            | Command::ExportFont
            | Command::SubsetFont
            | Command::ExportSlidesMarkdown
            | Command::ExportSlidesText
            | Command::ExportSlidesMedia
            | Command::ExportSlidesPdf
            | Command::ExportSlidesImages
    ) {
        let path = match tab.map(|t| &t.resource) {
            Some(Resource::Media { path, .. }) => Some(path.as_path()),
            Some(Resource::Editor(_)) => active_path,
            _ => None,
        };
        return path
            .and_then(omni_core::convert::SourceInfo::from_path_hint)
            .is_some_and(|info| {
                crate::convert_sheet::vector_command_offers(info.format, *command)
            });
    }
    if let Command::Viewer(viewer) = command {
        // #627: markers and frame capture need AVFoundation, which cannot
        // read MKV or WebM; FFmpeg (#638) converts, trims and extracts them.
        if let ViewerCommand::Video(verb) = viewer
            && verb.edits_file()
        {
            let format = match tab.map(|t| &t.resource) {
                Some(Resource::Media { path, .. }) => omni_core::convert::FormatId::from_path(path),
                _ => None,
            };
            let supported = if verb.needs_native() {
                format.is_some_and(|f| omni_core::video_convert::SOURCES.contains(&f))
            } else {
                format.is_some_and(|f| omni_core::video_convert::ffmpeg::CONTAINERS.contains(&f))
            };
            if !supported {
                return false;
            }
        }
        if !scope_applies(
            tab,
            CommandScope::Viewer(viewer.kind()),
            sniffed_json_language,
            pathed_json_language,
            active_path,
            files,
            file_targets,
        ) {
            return false;
        }
        // Viewer commands honor their palette row's own scope too, so
        // per-format gating (e.g. #402's DOCX-only review/export rows on
        // `DocxDocument`) applies wherever `command_applies` drives menus.
        if let Some(spec) = PALETTE_COMMANDS
            .iter()
            .find(|spec| spec.command == *command)
            && !scope_applies(
                tab,
                spec.scope,
                sniffed_json_language,
                pathed_json_language,
                active_path,
                files,
                file_targets,
            )
        {
            return false;
        }
        // Transform presets additionally require a static raster source for
        // which the preset applies (convert-to-self and Compress on lossless
        // sources are excluded); the tab's own path is the truth. The
        // command↔preset bijection lives once in `ImageViewCommand::preset`.
        if let crate::viewer_commands::ViewerCommand::Image(image_cmd) = viewer
            && let Some(preset) = image_cmd.preset()
        {
            if let Some(facts) = path_facts {
                return facts.image_source_format.is_some_and(|format| {
                    omni_core::media_transforms::presets_for(
                        &omni_core::media_transforms::MediaSource::StaticRaster { format },
                    )
                    .contains(&preset)
                });
            }
            let Some((_, path)) = tab.and_then(Tab::viewer) else {
                return false;
            };
            return omni_core::media_transforms::convert_preset_applies(path, preset);
        }
        if matches!(
            viewer,
            crate::viewer_commands::ViewerCommand::Image(ImageViewCommand::ToggleSvgSource)
        ) {
            if let Some(facts) = path_facts {
                return facts.is_svg;
            }
            let Some((_, path)) = tab.and_then(Tab::viewer) else {
                return false;
            };
            return omni_core::viewer::detect_image_format(path) == Some("SVG");
        }
        if let crate::viewer_commands::ViewerCommand::Model3d(model_cmd) = viewer {
            return match model_cmd {
                // #457: the source split admits only UTF-8 text 3D formats,
                // judged from the tab's own file (extension, plus a magic
                // head probe for ASCII-vs-binary STL/PLY).
                Model3dCommand::ToggleSourceSplit => match path_facts {
                    Some(facts) => facts.model3d_source_split,
                    None => tab
                        .and_then(Tab::viewer)
                        .is_some_and(|(_, path)| omni_core::model3d::source_split_applies(path)),
                },
                // #457: the spatial handoff exists only when the host macOS
                // reports Vision Pro preview availability.
                Model3dCommand::PreviewOnVisionPro => omni_core::model3d::vision_handoff_available(
                    crate::model3d::macos_major_version(),
                ),
                // Renderers appear only where this Mac can run them.
                _ => model_cmd.renderer().is_none_or(|r| r.available()),
            };
        }
        return true;
    }
    PALETTE_COMMANDS
        .iter()
        .find(|spec| spec.command == *command)
        .is_none_or(|spec| {
            scope_applies(
                tab,
                spec.scope,
                sniffed_json_language,
                pathed_json_language,
                active_path,
                files,
                file_targets,
            )
        })
}

#[cfg(test)]
mod toggle_hidden_files_tests {
    use super::*;
    use crate::commands::Command;
    use std::collections::BTreeMap;

    /// #354: Toggle Hidden Files is the single unified global command —
    /// exactly one palette row (always applicable), exactly one global
    /// ⌘. default, no Files-context binding, and exactly one Explorer &
    /// Files cheatsheet row with canonical ⌘. glyph and live override
    /// support.
    /// #657: the export list is the marked rows that pass the gate, in
    /// registry order with registry labels.
    #[test]
    fn export_rows_list_the_applicable_marked_image_rows_in_registry_order() {
        let labels = |path: &str, kind: ViewerKind| {
            let tab = Tab {
                resource: Resource::Media {
                    path: path.into(),
                    state: MediaState::for_kind(kind),
                },
                pinned: false,
                preview: false,
            };
            export_rows(|command| {
                command_applies(&crate::command_registry::TabQuery::tab(Some(&tab)), command)
            })
            .into_iter()
            .map(|(label, _)| label)
            .collect::<Vec<_>>()
        };
        // Page and frame rows need a loaded view's answer on top of this
        // scope-only gate, which is what the windowed tests cover.
        const FRAMES: [&str; 4] = [
            "Export Current Page",
            "Export All Pages",
            "Export Current Frame as PNG",
            "Export All Frames as PNG…",
        ];
        assert_eq!(
            labels("/tmp/a.png", ViewerKind::Image),
            [
                &FRAMES[..],
                &[
                    "Export…",
                    "Export as PDF…",
                    "Convert to JPEG",
                    "Convert to WebP",
                    "Export Metadata as JSON…"
                ]
            ]
            .concat()
        );
        assert!(export_rows(|_| false).is_empty());
        // Saves, copies and in-place transforms are never listed.
        let marked: Vec<_> = export_rows(|_| true).into_iter().map(|r| r.0).collect();
        for excluded in [
            "Save As",
            "Save Image Copy",
            "Resized Copy 50%",
            "Rotated Copy 90° CW",
            "Cropped Copy (Center Square)",
            "Compressed Copy",
            "Strip Metadata Copy",
            "Remove Location Info…",
        ] {
            assert!(
                palette_iter().any(|(label, _)| label == excluded),
                "{excluded}"
            );
            assert!(!marked.contains(&excluded), "{excluded}");
        }
    }

    #[test]
    fn toggle_hidden_files_registers_once_and_globally() {
        // Palette: exactly one row, always applicable.
        let rows: Vec<_> = PALETTE_COMMANDS
            .iter()
            .filter(|spec| spec.command == Command::ToggleHiddenFiles)
            .collect();
        assert_eq!(rows.len(), 1, "exactly one palette row");
        assert_eq!(rows[0].label, "Toggle Hidden Files");
        assert_eq!(rows[0].scope, CommandScope::Always);
        assert!(command_applies(
            &crate::command_registry::TabQuery::tab(None),
            &Command::ToggleHiddenFiles
        ));

        // Global shortcuts: exactly one binding, cmd-., standard precedence.
        let globals: Vec<_> = GLOBAL_SHORTCUTS
            .iter()
            .filter(|(_, c, _)| *c == Command::ToggleHiddenFiles)
            .collect();
        assert_eq!(globals.len(), 1, "exactly one global shortcut");
        assert_eq!(globals[0].0, "cmd-.");
        assert!(!globals[0].2, "cmd-. installs at standard precedence");
        // No legacy Files-context binding remains.
        assert!(
            !CONTEXT_BINDINGS
                .iter()
                .any(|(_, c, _)| *c == Command::ToggleHiddenFiles)
        );
        // The legacy Explorer table row (a Files-private Hidden command) is
        // retired: no table entry dispatches it.
        for entry in crate::shortcuts_sheet::EXPLORER_SHORTCUTS {
            assert!(
                !(entry.action == "Toggle Hidden Files" && entry.files_command.is_some()),
                "the legacy Explorer-only Toggle Hidden Files row must be retired"
            );
        }
    }

    #[test]
    fn cheatsheet_lists_toggle_hidden_files_once_with_canonical_glyph_and_overrides() {
        // Default: exactly one row, under Explorer & Files, rendered ⌘.
        let sheet = crate::shortcuts_sheet::build_cheatsheet(&BTreeMap::new());
        let mut rows = sheet
            .iter()
            .flat_map(|section| section.entries.iter())
            .filter(|entry| entry.action == "Toggle Hidden Files")
            .collect::<Vec<_>>();
        assert_eq!(rows.len(), 1, "exactly one cheatsheet row");
        let row = rows.pop().expect("row");
        let section = sheet
            .iter()
            .find(|section| {
                section
                    .entries
                    .iter()
                    .any(|entry| entry.action == "Toggle Hidden Files")
            })
            .expect("section");
        assert_eq!(
            section.category,
            crate::shortcuts_sheet::ShortcutCategory::ExplorerFiles,
            "Toggle Hidden Files lists under Explorer & Files"
        );
        assert_eq!(row.shortcut, "⌘.");
        assert_eq!(row.raw_keys, vec!["cmd-."]);

        // A Settings shortcut override flows into the cheatsheet.
        let mut overrides = BTreeMap::new();
        overrides.insert("ToggleHiddenFiles".to_string(), "cmd-shift-h".to_string());
        let sheet = crate::shortcuts_sheet::build_cheatsheet(&overrides);
        let rows: Vec<_> = sheet
            .iter()
            .flat_map(|section| section.entries.iter())
            .filter(|entry| entry.action == "Toggle Hidden Files")
            .collect();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].shortcut, "⇧⌘H");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::KeyContext;
    use std::collections::HashSet;

    /// #367: the shared selection pins live in the non-input audio context so
    /// they work in Play and Edit without ever landing in an inline input.
    #[test]
    fn audio_selection_shortcuts_bind_in_the_non_input_context() {
        for (key, cmd) in [
            ("[", AudioCommand::SetSelectionStart),
            ("]", AudioCommand::SetSelectionEnd),
            ("escape", AudioCommand::ClearSelection),
        ] {
            let command = Command::Viewer(ViewerCommand::Audio(cmd));
            assert!(
                CONTEXT_BINDINGS
                    .iter()
                    .any(|&(k, c, ctx)| k == key && c == command && ctx == KEY_CTX_AUDIO_NON_INPUT),
                "missing binding for {key}"
            );
        }
    }

    #[test]
    fn global_shortcuts_are_unique_and_parse() {
        let mut keys = HashSet::new();
        for &(key, _, _) in GLOBAL_SHORTCUTS {
            assert!(
                crate::commands::valid_shortcut(key),
                "invalid global shortcut {key}"
            );
            assert!(keys.insert(key), "duplicate global shortcut {key}");
        }
        assert!(!GLOBAL_SHORTCUTS.is_empty());
    }

    #[test]
    fn context_bindings_parse_and_have_no_duplicates_per_context() {
        for base in [
            KEY_CTX_IMAGE,
            KEY_CTX_PDF,
            KEY_CTX_PDF_SEARCH,
            KEY_CTX_PDF_EDIT_INPUT,
            KEY_CTX_SHEET,
            KEY_CTX_AUDIO,
            KEY_CTX_VIDEO,
            KEY_CTX_DOC,
            KEY_CTX_BROWSER,
            KEY_CTX_FIND_ROOTS,
            KEY_CTX_FILES,
        ] {
            assert!(KeyContext::parse(base).is_ok(), "invalid context {base}");
        }
        let mut seen = HashSet::new();
        for &(key, command, ctx) in CONTEXT_BINDINGS {
            assert!(
                crate::commands::valid_shortcut(key),
                "invalid binding {key} in {ctx}"
            );
            let _ = gpui::KeyBinding::new(key, crate::commands::Run { command }, Some(ctx));
            assert!(seen.insert((ctx, key)), "duplicate binding ({ctx}, {key})");
        }
        assert!(!CONTEXT_BINDINGS.is_empty());
    }

    #[test]
    fn mru_label_lookup_is_accurate_and_palette_scopes_align() {
        assert_eq!(palette_label(&Command::Save), Some("Save"));
        assert_eq!(
            palette_label(&Command::Viewer(ViewerCommand::Image(
                ImageViewCommand::ZoomIn
            ))),
            Some("Zoom In")
        );
        assert_eq!(palette_label(&Command::CloseFindRoots), None);

        assert_eq!(
            label_context(&Command::Viewer(ViewerCommand::Image(
                ImageViewCommand::ZoomIn
            ))),
            Some(KEY_CTX_IMAGE)
        );
        assert_eq!(
            label_context(&Command::Viewer(ViewerCommand::Pdf(PdfCommand::ZoomIn))),
            Some(KEY_CTX_PDF)
        );
        assert_eq!(
            label_context(&Command::Viewer(ViewerCommand::Sheet(
                SheetCommand::CopySelection
            ))),
            Some(KEY_CTX_SHEET)
        );
        assert_eq!(
            label_context(&Command::Viewer(ViewerCommand::Audio(
                AudioCommand::PlayPause
            ))),
            Some(KEY_CTX_AUDIO)
        );
        assert_eq!(label_context(&Command::Save), None);
        assert_eq!(label_context(&Command::DeleteFile), Some(KEY_CTX_FILES));
        assert_eq!(label_context(&Command::Duplicate), Some(KEY_CTX_FILES));
        assert_eq!(label_context(&Command::GetInfo), Some(KEY_CTX_FILES));

        // No duplicate palette label within the same exact scope (including ViewerKind).
        let mut seen = HashSet::new();
        for spec in PALETTE_COMMANDS {
            assert!(
                seen.insert((spec.label, spec.scope)),
                "duplicate palette label {:?} in scope {:?}",
                spec.label,
                spec.scope
            );
        }

        // Low-precedence defaults must not shadow custom user overrides in GPUI Keymap.
        let mut keymap = gpui::Keymap::default();
        for &(key, command, low_precedence) in GLOBAL_SHORTCUTS {
            if low_precedence {
                keymap.add_bindings([gpui::KeyBinding::new(
                    key,
                    crate::commands::Run { command },
                    None,
                )]);
            }
        }
        let override_binding = gpui::KeyBinding::new(
            "ctrl-tab",
            crate::commands::Run {
                command: Command::NewTab,
            },
            None,
        );
        keymap.add_bindings([override_binding]);
        let stroke = [gpui::Keystroke::parse("ctrl-tab").expect("stroke")];
        let matched = keymap.bindings_for_input(&stroke, &[]).0;
        assert_eq!(
            matched
                .first()
                .and_then(|b| b.action().as_any().downcast_ref::<crate::commands::Run>())
                .map(|r| r.command),
            Some(Command::NewTab),
            "custom override must win over low-precedence default"
        );

        // Files context resolves DeleteFile for Backspace/Delete, while a focused
        // inline Input does not match Files && !Input.
        let mut files_keymap = gpui::Keymap::default();
        for &(key, command, ctx) in CONTEXT_BINDINGS {
            if ctx == KEY_CTX_FILES_NON_INPUT {
                files_keymap.add_bindings([gpui::KeyBinding::new(
                    key,
                    crate::commands::Run { command },
                    Some(ctx),
                )]);
            }
        }
        let files_ctx = [KeyContext::parse(KEY_CTX_FILES).expect("files ctx")];
        let input_ctx = [
            KeyContext::parse(KEY_CTX_FILES).expect("files ctx"),
            KeyContext::parse("Input").expect("input ctx"),
        ];
        for key in ["backspace", "delete"] {
            let stroke = [gpui::Keystroke::parse(key).expect("stroke")];
            let matched = files_keymap.bindings_for_input(&stroke, &files_ctx).0;
            assert_eq!(
                matched
                    .first()
                    .and_then(|b| b.action().as_any().downcast_ref::<crate::commands::Run>())
                    .map(|r| r.command),
                Some(Command::DeleteFile),
                "{key} in Files context must resolve DeleteFile"
            );
            let in_input = files_keymap.bindings_for_input(&stroke, &input_ctx).0;
            assert!(
                in_input.is_empty(),
                "{key} inside inline Input must not trigger DeleteFile"
            );
        }
    }

    #[test]
    fn pdf_copy_selection_binds_cmd_c_only_outside_inputs() {
        // #350: ⌘C in the PDF non-input context resolves CopySelection; HUD
        // input fields (PdfHudEdit) keep their own ⌘C.
        let mut keymap = gpui::Keymap::default();
        for &(key, command, ctx) in CONTEXT_BINDINGS {
            if ctx == KEY_CTX_PDF_NON_INPUT {
                keymap.add_bindings([gpui::KeyBinding::new(
                    key,
                    crate::commands::Run { command },
                    Some(ctx),
                )]);
            }
        }
        let pdf_ctx = [KeyContext::parse(KEY_CTX_PDF).expect("pdf ctx")];
        let input_ctx = [
            KeyContext::parse(KEY_CTX_PDF).expect("pdf ctx"),
            // gpui-component inputs carry the generic "Input" context that
            // the non-input binding expression excludes.
            KeyContext::parse("Input").expect("input ctx"),
        ];
        let stroke = [gpui::Keystroke::parse("cmd-c").expect("stroke")];
        let matched = keymap.bindings_for_input(&stroke, &pdf_ctx).0;
        assert_eq!(
            matched
                .first()
                .and_then(|b| b.action().as_any().downcast_ref::<crate::commands::Run>())
                .map(|r| r.command),
            Some(pdf(PdfCommand::CopySelection)),
            "cmd-c in PdfViewer && !Input must resolve CopySelection"
        );
        assert!(
            keymap.bindings_for_input(&stroke, &input_ctx).0.is_empty(),
            "cmd-c inside a HUD edit input must not trigger CopySelection"
        );
        // Palette registration under the PDF viewer scope.
        let pdf_tab = Tab {
            resource: Resource::Media {
                path: Path::new("/tmp/a.pdf").to_path_buf(),
                state: MediaState::for_kind(ViewerKind::Pdf),
            },
            pinned: false,
            preview: false,
        };
        assert!(command_applies(
            &crate::command_registry::TabQuery::tab(Some(&pdf_tab)),
            &pdf(PdfCommand::CopySelection)
        ));
        assert_eq!(
            palette_label(&pdf(PdfCommand::CopySelection)),
            Some("Copy Selection")
        );
    }

    #[test]
    fn run_python_script_scope_gates_on_file_backed_py_documents() {
        let editor = Tab {
            resource: Resource::Editor(1),
            pinned: false,
            preview: false,
        };
        let image = Tab {
            resource: Resource::Media {
                path: Path::new("/tmp/a.png").to_path_buf(),
                state: MediaState::for_kind(ViewerKind::Image),
            },
            pinned: false,
            preview: false,
        };
        // File-backed .py editor: yes.
        assert!(command_applies(
            &crate::command_registry::TabQuery {
                tab: Some(&editor),
                active_path: Some(Path::new("/tmp/tools/main.py")),
                ..Default::default()
            },
            &Command::RunPythonScript
        ));
        // .pyi stub: no.
        assert!(!command_applies(
            &crate::command_registry::TabQuery {
                tab: Some(&editor),
                active_path: Some(Path::new("/tmp/tools/main.pyi")),
                ..Default::default()
            },
            &Command::RunPythonScript
        ));
        // Unsaved scratchpad (no path): no until Save As gives it a .py name.
        assert!(!command_applies(
            &crate::command_registry::TabQuery::tab(Some(&editor)),
            &Command::RunPythonScript
        ));
        // Non-editor tabs and no tab at all: no.
        assert!(!command_applies(
            &crate::command_registry::TabQuery::tab(Some(&image)),
            &Command::RunPythonScript
        ));
        assert!(!command_applies(
            &crate::command_registry::TabQuery::tab(None),
            &Command::RunPythonScript
        ));
    }

    #[test]
    fn word_edit_and_save_commands_apply_only_on_doc_tabs() {
        let dir = std::env::temp_dir().join(format!("omni-word-cmds-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let docx_path = dir.join("doc.docx");
        std::fs::write(&docx_path, b"stub").unwrap();
        let doc_tab = Tab {
            resource: Resource::Media {
                path: docx_path,
                state: MediaState::for_kind(ViewerKind::Doc),
            },
            pinned: false,
            preview: false,
        };
        let editor = Tab {
            resource: Resource::Editor(1),
            pinned: false,
            preview: false,
        };
        let image_tab = Tab {
            resource: Resource::Media {
                path: Path::new("/tmp/a.png").to_path_buf(),
                state: MediaState::for_kind(ViewerKind::Image),
            },
            pinned: false,
            preview: false,
        };
        for cmd in [doc(DocCommand::ToggleEdit), doc(DocCommand::SaveEdits)] {
            assert!(command_applies(
                &crate::command_registry::TabQuery::tab(Some(&doc_tab)),
                &cmd
            ));
            assert!(!command_applies(
                &crate::command_registry::TabQuery::tab(Some(&editor)),
                &cmd
            ));
            assert!(!command_applies(
                &crate::command_registry::TabQuery::tab(Some(&image_tab)),
                &cmd
            ));
            assert!(!command_applies(
                &crate::command_registry::TabQuery::tab(None),
                &cmd
            ));
            assert_eq!(palette_label(&cmd).is_some(), true);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// #402: shared doc rows (edit/preview, save, zoom) apply on every doc
    /// tab; DOCX-only review/export rows apply on `.docx` tabs only and
    /// stay off `.odt` tabs.
    #[test]
    fn docx_only_rows_apply_on_docx_tabs_and_stay_off_odt_tabs() {
        let dir = std::env::temp_dir().join(format!("omni-odt-cmds-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let docx_path = dir.join("report.docx");
        std::fs::write(&docx_path, b"stub").unwrap();
        let odt_path = dir.join("notes.odt");
        std::fs::write(&odt_path, b"stub").unwrap();
        let tab = |path: std::path::PathBuf| Tab {
            resource: Resource::Media {
                path,
                state: MediaState::for_kind(ViewerKind::Doc),
            },
            pinned: false,
            preview: false,
        };
        let docx_tab = tab(docx_path);
        let odt_tab = tab(odt_path);
        let applies = |tab: Option<&Tab>, cmd| {
            command_applies(&crate::command_registry::TabQuery::tab(tab), &cmd)
        };
        for cmd in [
            doc(DocCommand::ToggleEdit),
            doc(DocCommand::SaveEdits),
            doc(DocCommand::ZoomIn),
            doc(DocCommand::Review(crate::docx::DocPanel::Outline)),
        ] {
            assert!(applies(Some(&docx_tab), cmd), "{cmd:?} on docx");
            assert!(applies(Some(&odt_tab), cmd), "{cmd:?} on odt");
        }
        for cmd in [
            doc(DocCommand::Review(crate::docx::DocPanel::Comments)),
            doc(DocCommand::Export(crate::docx::DocExport::Media)),
        ] {
            assert!(applies(Some(&docx_tab), cmd), "{cmd:?} on docx");
            assert!(!applies(Some(&odt_tab), cmd), "{cmd:?} on odt");
            assert!(!applies(None, cmd));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn scope_gating_respects_viewer_kind_json_and_markdown() {
        let editor = Tab {
            resource: Resource::Editor(1),
            pinned: false,
            preview: false,
        };
        let image = Tab {
            resource: Resource::Media {
                path: Path::new("/tmp/a.png").to_path_buf(),
                state: MediaState::for_kind(ViewerKind::Image),
            },
            pinned: false,
            preview: false,
        };
        let md_preview = Tab {
            resource: Resource::Media {
                path: Path::new("/tmp/readme.md").to_path_buf(),
                state: MediaState::Markdown {},
            },
            pinned: false,
            preview: false,
        };
        assert!(command_applies(
            &crate::command_registry::TabQuery {
                tab: Some(&editor),
                sniffed_json_language: Some("json"),
                ..Default::default()
            },
            &Command::FormatJson
        ));
        assert!(command_applies(
            &crate::command_registry::TabQuery {
                tab: Some(&editor),
                sniffed_json_language: Some("json"),
                pathed_json_language: Some("text"),
                ..Default::default()
            },
            &Command::ShowJsonTree
        ));
        assert!(command_applies(
            &crate::command_registry::TabQuery {
                tab: Some(&editor),
                sniffed_json_language: Some("text"),
                pathed_json_language: Some("text"),
                active_path: Some(Path::new("/tmp/notes.md")),
                ..Default::default()
            },
            &Command::PreviewMarkdown
        ));
        assert!(command_applies(
            &crate::command_registry::TabQuery {
                tab: Some(&editor),
                sniffed_json_language: Some("text"),
                pathed_json_language: Some("text"),
                active_path: Some(Path::new("/tmp/notes.md")),
                ..Default::default()
            },
            &Command::ToggleMarkdownOutline
        ));
        assert!(command_applies(
            &crate::command_registry::TabQuery {
                tab: Some(&editor),
                sniffed_json_language: Some("text"),
                pathed_json_language: Some("text"),
                active_path: Some(Path::new("/tmp/notes.md")),
                ..Default::default()
            },
            &Command::ToggleMarkdownFollow
        ));
        assert!(command_applies(
            &crate::command_registry::TabQuery::tab(Some(&md_preview)),
            &Command::EditMarkdownSource
        ));
        assert!(command_applies(
            &crate::command_registry::TabQuery::tab(Some(&image)),
            &Command::Viewer(ViewerCommand::Image(ImageViewCommand::ZoomFit))
        ));
        assert!(!command_applies(
            &crate::command_registry::TabQuery::tab(Some(&image)),
            &Command::Viewer(ViewerCommand::Pdf(PdfCommand::NextPage))
        ));
        // PDF page-export verbs are owned by the Pdf viewer kind alone.
        let pdf = Tab {
            resource: Resource::Media {
                path: Path::new("/tmp/a.pdf").to_path_buf(),
                state: MediaState::for_kind(ViewerKind::Pdf),
            },
            pinned: false,
            preview: false,
        };
        for cmd in [
            Command::Viewer(ViewerCommand::Pdf(PdfCommand::ExportCurrentPageAsPng)),
            Command::Viewer(ViewerCommand::Pdf(PdfCommand::ExportAllPagesAsPng)),
            Command::Viewer(ViewerCommand::Pdf(PdfCommand::ToggleThumbnails)),
            Command::Viewer(ViewerCommand::Pdf(PdfCommand::ToggleBookmarks)),
            Command::Viewer(ViewerCommand::Pdf(PdfCommand::ToggleNotes)),
            Command::Viewer(ViewerCommand::Pdf(PdfCommand::ToggleBookmarksRail)),
            Command::Viewer(ViewerCommand::Pdf(PdfCommand::ToggleBookmark)),
            Command::Viewer(ViewerCommand::Pdf(PdfCommand::ToggleTwoPage)),
            Command::Viewer(ViewerCommand::Pdf(PdfCommand::SetLayout(
                omni_core::pdf_reading::PdfLayoutMode::SinglePage,
            ))),
            Command::Viewer(ViewerCommand::Pdf(PdfCommand::SetLayout(
                omni_core::pdf_reading::PdfLayoutMode::ContactSheet,
            ))),
            Command::Viewer(ViewerCommand::Pdf(PdfCommand::ToggleDarkAppearance)),
            Command::Viewer(ViewerCommand::Pdf(PdfCommand::CycleMetricsUnit)),
            Command::Viewer(ViewerCommand::Pdf(PdfCommand::ExportPdf)),
            Command::Viewer(ViewerCommand::Pdf(PdfCommand::ExportRotated)),
            Command::Viewer(ViewerCommand::Pdf(PdfCommand::SplitPdf)),
            Command::Viewer(ViewerCommand::Pdf(PdfCommand::DuplicatePages)),
            Command::Viewer(ViewerCommand::Pdf(PdfCommand::ReversePages)),
            Command::Viewer(ViewerCommand::Pdf(PdfCommand::RotatePages180)),
            Command::Viewer(ViewerCommand::Pdf(PdfCommand::InterleavePages)),
            Command::Viewer(ViewerCommand::Pdf(PdfCommand::ExtractPages)),
            Command::Viewer(ViewerCommand::Pdf(PdfCommand::NormalizePageSizes)),
            Command::Viewer(ViewerCommand::Pdf(PdfCommand::AutoCropMargins)),
            Command::Viewer(ViewerCommand::Pdf(PdfCommand::MergePdfs)),
            Command::Viewer(ViewerCommand::Pdf(PdfCommand::MergePdf)),
            Command::Viewer(ViewerCommand::Pdf(PdfCommand::ExportPng)),
            Command::Viewer(ViewerCommand::Pdf(PdfCommand::ExportJpeg)),
            Command::Viewer(ViewerCommand::Pdf(PdfCommand::ExportWebp)),
            Command::Viewer(ViewerCommand::Pdf(PdfCommand::ExportTiff)),
            Command::Viewer(ViewerCommand::Pdf(PdfCommand::ExtractEmbeddedImages)),
            Command::Viewer(ViewerCommand::Pdf(PdfCommand::ExportMarkdown)),
            Command::Viewer(ViewerCommand::Pdf(PdfCommand::ExportPdfA)),
            Command::Viewer(ViewerCommand::Pdf(PdfCommand::ExportDocx)),
            Command::Viewer(ViewerCommand::Pdf(PdfCommand::ExportTablesXlsx)),
            Command::Viewer(ViewerCommand::Pdf(PdfCommand::ExportTablesCsv)),
            Command::Viewer(ViewerCommand::Pdf(PdfCommand::ExportText)),
            Command::Viewer(ViewerCommand::Pdf(PdfCommand::ExportNotes)),
            Command::Viewer(ViewerCommand::Pdf(PdfCommand::RecognizeText)),
        ] {
            assert!(command_applies(
                &crate::command_registry::TabQuery::tab(Some(&pdf)),
                &cmd
            ));
            assert!(!command_applies(
                &crate::command_registry::TabQuery::tab(Some(&image)),
                &cmd
            ));
            assert!(!command_applies(
                &crate::command_registry::TabQuery::tab(Some(&editor)),
                &cmd
            ));
        }
        assert!(!command_applies(
            &crate::command_registry::TabQuery::tab(Some(&image)),
            &Command::Save
        ));
        // ExplorerSelection gates DeleteFile strictly on explorer visibility + selection.
        assert!(command_applies(
            &crate::command_registry::TabQuery {
                tab: Some(&image),
                files: (true).into(),
                ..Default::default()
            },
            &Command::DeleteFile
        ));
        assert!(!command_applies(
            &crate::command_registry::TabQuery::tab(Some(&image)),
            &Command::DeleteFile
        ));
        let json_tree = Tab {
            resource: Resource::Media {
                path: Path::new("/tmp/tree.json").to_path_buf(),
                state: MediaState::Json {},
            },
            pinned: false,
            preview: false,
        };
        for cmd in [
            Command::Viewer(ViewerCommand::Image(ImageViewCommand::ZoomIn)),
            Command::Viewer(ViewerCommand::Pdf(PdfCommand::NextPage)),
            Command::Viewer(ViewerCommand::Sheet(SheetCommand::ZoomIn)),
            Command::Viewer(ViewerCommand::Audio(AudioCommand::PlayPause)),
            Command::Viewer(ViewerCommand::Doc(DocCommand::ZoomIn)),
        ] {
            assert!(!command_applies(
                &crate::command_registry::TabQuery::tab(Some(&md_preview)),
                &cmd
            ));
            assert!(!command_applies(
                &crate::command_registry::TabQuery::tab(Some(&json_tree)),
                &cmd
            ));
            assert!(!command_applies(
                &crate::command_registry::TabQuery::tab(None),
                &cmd
            ));
        }
    }
    #[test]
    fn image_convert_commands_apply_only_on_image_tabs_and_exclude_self_format() {
        let dir =
            std::env::temp_dir().join(format!("omni-pane-convert-gate-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("shot.png");
        image::RgbaImage::new(1, 1)
            .save_with_format(&png, image::ImageFormat::Png)
            .unwrap();

        let png_tab = Tab {
            resource: Resource::Media {
                path: png.clone(),
                state: MediaState::for_kind(ViewerKind::Image),
            },
            pinned: false,
            preview: false,
        };
        let convert = |target| {
            use crate::viewer_commands::ImageViewCommand as I;
            Command::Viewer(ViewerCommand::Image(match target {
                "png" => I::ConvertToPng,
                "jpeg" => I::ConvertToJpeg,
                _ => I::ConvertToWebP,
            }))
        };
        // PNG tab: convert-to-PNG absent, other presets offered.
        assert!(!command_applies(
            &crate::command_registry::TabQuery::tab(Some(&png_tab)),
            &convert("png")
        ));
        assert!(command_applies(
            &crate::command_registry::TabQuery::tab(Some(&png_tab)),
            &convert("jpeg")
        ));
        assert!(command_applies(
            &crate::command_registry::TabQuery::tab(Some(&png_tab)),
            &convert("webp")
        ));

        // Other viewer kinds never see any convert command.
        let pdf_tab = Tab {
            resource: Resource::Media {
                path: png.clone(),
                state: MediaState::for_kind(ViewerKind::Pdf),
            },
            pinned: false,
            preview: false,
        };
        let editor = Tab {
            resource: Resource::Editor(1),
            pinned: false,
            preview: false,
        };
        for target in ["png", "jpeg", "webp"] {
            assert!(!command_applies(
                &crate::command_registry::TabQuery::tab(Some(&pdf_tab)),
                &convert(target)
            ));
            assert!(!command_applies(
                &crate::command_registry::TabQuery::tab(Some(&editor)),
                &convert(target)
            ));
            assert!(!command_applies(
                &crate::command_registry::TabQuery::tab(None),
                &convert(target)
            ));
        }

        // Non-raster media (SVG bytes) never offers converts, but does offer SVG source split.
        let svg = dir.join("shape.svg");
        std::fs::write(&svg, b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>").unwrap();
        let svg_tab = Tab {
            resource: Resource::Media {
                path: svg,
                state: MediaState::for_kind(ViewerKind::Image),
            },
            pinned: false,
            preview: false,
        };
        for target in ["png", "jpeg", "webp"] {
            assert!(!command_applies(
                &crate::command_registry::TabQuery::tab(Some(&svg_tab)),
                &convert(target)
            ));
        }
        assert!(command_applies(
            &crate::command_registry::TabQuery::tab(Some(&svg_tab)),
            &img(ImageViewCommand::ToggleSvgSource)
        ));
        assert!(!command_applies(
            &crate::command_registry::TabQuery::tab(Some(&png_tab)),
            &img(ImageViewCommand::ToggleSvgSource)
        ));

        // HEIC/AVIF tabs offer cross-format exports only (no same-format rotate/crop/strip/compress).
        let heic = dir.join("phone.heic");
        std::fs::write(&heic, b"\x00\x00\x00\x18ftypheic\x00\x00\x00\x00heicmif1").unwrap();
        let heic_tab = Tab {
            resource: Resource::Media {
                path: heic,
                state: MediaState::for_kind(ViewerKind::Image),
            },
            pinned: false,
            preview: false,
        };
        for target in ["png", "jpeg", "webp"] {
            assert!(command_applies(
                &crate::command_registry::TabQuery::tab(Some(&heic_tab)),
                &convert(target)
            ));
        }
        for cmd in [
            ImageViewCommand::Rotate90Cw,
            ImageViewCommand::CropSquare,
            ImageViewCommand::StripMetadata,
            ImageViewCommand::Compress,
        ] {
            assert!(!command_applies(
                &crate::command_registry::TabQuery::tab(Some(&heic_tab)),
                &img(cmd)
            ));
        }
        // Static PNG offers rotate/crop/strip presets.
        for cmd in [
            ImageViewCommand::Rotate90Cw,
            ImageViewCommand::Rotate90Ccw,
            ImageViewCommand::Rotate180,
            ImageViewCommand::CropSquare,
            ImageViewCommand::StripMetadata,
        ] {
            assert!(command_applies(
                &crate::command_registry::TabQuery::tab(Some(&png_tab)),
                &img(cmd)
            ));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn resize_and_compress_commands_apply_by_source_format() {
        let dir =
            std::env::temp_dir().join(format!("omni-pane-resize-gate-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let tab_for = |path: &std::path::Path| Tab {
            resource: Resource::Media {
                path: path.to_path_buf(),
                state: MediaState::for_kind(ViewerKind::Image),
            },
            pinned: false,
            preview: false,
        };
        let resize_or_compress = |cmd| {
            Command::Viewer(ViewerCommand::Image(match cmd {
                "r50" => ImageViewCommand::Resize50,
                "r25" => ImageViewCommand::Resize25,
                _ => ImageViewCommand::Compress,
            }))
        };

        // PNG: resizes offered, and Compress (oxipng, #629).
        let png = dir.join("p.png");
        image::RgbaImage::new(1, 1)
            .save_with_format(&png, image::ImageFormat::Png)
            .unwrap();
        let png_tab = tab_for(&png);
        assert!(command_applies(
            &crate::command_registry::TabQuery::tab(Some(&png_tab)),
            &resize_or_compress("r50")
        ));
        assert!(command_applies(
            &crate::command_registry::TabQuery::tab(Some(&png_tab)),
            &resize_or_compress("r25")
        ));
        assert!(command_applies(
            &crate::command_registry::TabQuery::tab(Some(&png_tab)),
            &resize_or_compress("compress")
        ));

        // JPEG: all three offered.
        let jpeg = dir.join("p.jpg");
        image::DynamicImage::new_rgb8(1, 1)
            .save_with_format(&jpeg, image::ImageFormat::Jpeg)
            .unwrap();
        let jpeg_tab = tab_for(&jpeg);
        for cmd in ["r50", "r25", "compress"] {
            assert!(command_applies(
                &crate::command_registry::TabQuery::tab(Some(&jpeg_tab)),
                &resize_or_compress(cmd)
            ));
        }

        // BMP and TIFF: no Compress.
        for (ext, fmt) in [
            ("bmp", image::ImageFormat::Bmp),
            ("tiff", image::ImageFormat::Tiff),
        ] {
            let path = dir.join(format!("p.{ext}"));
            image::RgbaImage::new(1, 1)
                .save_with_format(&path, fmt)
                .unwrap();
            let tab = tab_for(&path);
            assert!(!command_applies(
                &crate::command_registry::TabQuery::tab(Some(&tab)),
                &resize_or_compress("compress")
            ));
            assert!(command_applies(
                &crate::command_registry::TabQuery::tab(Some(&tab)),
                &resize_or_compress("r50")
            ));
        }

        // Non-Image viewer kinds and non-media tabs never see the commands.
        let pdf_tab = Tab {
            resource: Resource::Media {
                path: png.clone(),
                state: MediaState::for_kind(ViewerKind::Pdf),
            },
            pinned: false,
            preview: false,
        };
        let editor = Tab {
            resource: Resource::Editor(1),
            pinned: false,
            preview: false,
        };
        for cmd in ["r50", "r25", "compress"] {
            assert!(!command_applies(
                &crate::command_registry::TabQuery::tab(Some(&pdf_tab)),
                &resize_or_compress(cmd)
            ));
            assert!(!command_applies(
                &crate::command_registry::TabQuery::tab(Some(&editor)),
                &resize_or_compress(cmd)
            ));
            assert!(!command_applies(
                &crate::command_registry::TabQuery::tab(None),
                &resize_or_compress(cmd)
            ));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[cfg(test)]
mod palette_parity_tests {
    use super::*;

    fn applies(command: &Command, files: FilesGate) -> bool {
        command_applies(
            &crate::command_registry::TabQuery {
                tab: None,
                files,
                ..Default::default()
            },
            command,
        )
    }

    /// #494: creation and Paste need a Files surface, never a selection.
    #[test]
    fn creation_and_paste_gate_on_a_files_surface() {
        let surface = FilesGate {
            surface: true,
            ..Default::default()
        };
        for (label, command) in [
            ("New File…", Command::NewFile),
            ("New Folder…", Command::NewFolder),
            ("Paste", Command::PasteFiles),
        ] {
            assert_eq!(palette_label(&command), Some(label));
            assert!(applies(&command, surface));
            assert!(!applies(&command, FilesGate::default()));
        }
        assert!(!applies(&Command::DeleteFile, surface));
    }

    /// #497: history rows exist only on a directory tab.
    #[test]
    fn directory_navigation_rows_are_directory_scoped() {
        for (label, command) in [
            ("Go Back", Command::DirectoryBack),
            ("Go Forward", Command::DirectoryForward),
            ("Open Enclosing Folder", Command::DirectoryUp),
        ] {
            assert_eq!(palette_label(&command), Some(label));
            assert!(!applies(&command, true.into()));
        }
    }

    /// #498: the batch closes are always offered; the baked-in-target
    /// forms stay menu-only.
    #[test]
    fn batch_close_rows_are_always_offered() {
        for (label, command) in [
            ("Close Other Tabs", Command::CloseOtherTabs),
            ("Close Tabs to the Right", Command::CloseTabsRight),
        ] {
            assert_eq!(palette_label(&command), Some(label));
            assert!(applies(&command, false.into()));
        }
        assert!(palette_iter().all(|(_, command)| !matches!(
            command,
            Command::CloseOthers(_) | Command::CloseTabsToRight(_)
        )));
    }

    #[test]
    fn video_rows_gate_on_a_video_tab_and_only_play_pause_binds_space() {
        let video_tab = Tab {
            resource: Resource::Media {
                path: "/a.mp4".into(),
                state: MediaState::Video {},
            },
            pinned: false,
            preview: false,
        };
        for (label, verb) in [
            ("Play/Pause Video", VideoCommand::PlayPause),
            ("Seek Backward", VideoCommand::SeekBackward),
            ("Seek Forward", VideoCommand::SeekForward),
            ("Seek to Start", VideoCommand::SeekTo(0)),
        ] {
            let command = video(verb);
            assert_eq!(palette_label(&command), Some(label));
            let on = |tab| command_applies(&crate::command_registry::TabQuery::tab(tab), &command);
            assert!(on(Some(&video_tab)));
            assert!(!on(None));
            assert!(GLOBAL_SHORTCUTS.iter().all(|(_, c, _)| *c != command));
            let bindings: Vec<_> = CONTEXT_BINDINGS
                .iter()
                .filter(|(_, c, _)| *c == command)
                .map(|&(key, _, context)| (key, context))
                .collect();
            match verb {
                VideoCommand::PlayPause => {
                    assert_eq!(bindings, [("space", "VideoViewer && !Input")])
                }
                VideoCommand::SeekBackward
                | VideoCommand::SeekForward
                | VideoCommand::SeekTo(_)
                | VideoCommand::SetTrimStart
                | VideoCommand::SetTrimEnd
                | VideoCommand::ClearTrim
                | VideoCommand::Trim
                | VideoCommand::ExtractAudio
                | VideoCommand::CaptureFrame
                | VideoCommand::ConvertToMp4
                | VideoCommand::ExportGif
                | VideoCommand::AddSubtitles
                | VideoCommand::Watermark => assert!(bindings.is_empty()),
            }
        }
    }

    /// #500: editor rows on the existing edit verbs and bindings.
    #[test]
    fn undo_and_redo_rows_are_editor_scoped_on_the_unified_verbs() {
        for (label, command, key) in [
            ("Undo", Command::Undo, "cmd-z"),
            ("Redo", Command::Redo, "cmd-shift-z"),
        ] {
            assert_eq!(palette_label(&command), Some(label));
            assert!(!applies(&command, true.into()));
            assert!(!requires_loaded_view(&command));
            assert!(
                GLOBAL_SHORTCUTS
                    .iter()
                    .any(|(k, c, _)| *k == key && *c == command)
            );
        }
    }

    /// #501: an unbound editor row.
    #[test]
    fn toggle_word_wrap_is_an_unbound_editor_row() {
        let command = Command::ToggleWordWrap;
        assert_eq!(palette_label(&command), Some("Toggle Word Wrap"));
        assert!(!applies(&command, true.into()));
        assert!(requires_loaded_view(&command));
        assert!(GLOBAL_SHORTCUTS.iter().all(|(_, c, _)| *c != command));
    }

    /// #495: the selection verbs gate on an Explorer selection.
    #[test]
    fn selection_verbs_gate_on_an_explorer_selection() {
        for (label, command) in [
            ("Quick Look", Command::QuickLook),
            ("Rename…", Command::RenameFile),
            ("Move to Folder…", Command::MoveToFolder),
            ("Copy Name", Command::CopyName),
            ("Copy", Command::CopyFiles),
            ("Cut", Command::CutFiles),
            ("Terminal Here", Command::TerminalHere),
        ] {
            assert_eq!(palette_label(&command), Some(label));
            assert!(applies(&command, true.into()));
            assert!(!applies(&command, false.into()));
        }
    }
}

#[cfg(test)]
mod copy_path_tests {
    use super::*;
    use crate::commands::Command;
    use std::collections::HashSet;
    use std::path::PathBuf;

    fn tab(resource: Resource) -> Tab {
        Tab {
            resource,
            pinned: false,
            preview: false,
        }
    }

    #[test]
    fn copy_path_shortcuts_are_registered_parse_and_are_unique() {
        let mut globals = HashSet::new();
        for &(key, _, _) in GLOBAL_SHORTCUTS {
            assert!(globals.insert(key), "duplicate global shortcut {key}");
        }
        for (key, command, _) in [
            ("cmd-alt-c", Command::CopyPath, false),
            ("cmd-alt-shift-c", Command::CopyPosixPath, false),
        ] {
            assert!(crate::commands::valid_shortcut(key), "invalid {key}");
            assert!(globals.contains(key), "{key} missing from GLOBAL_SHORTCUTS");
            assert_eq!(palette_label(&command).is_some(), true);
        }
        assert_eq!(palette_label(&Command::CopyPath), Some("Copy Path"));
        assert_eq!(
            palette_label(&Command::CopyPosixPath),
            Some("Copy POSIX Path")
        );
    }

    #[test]
    fn copy_path_commands_gate_on_a_copyable_target() {
        let pathed = |p: &str| {
            tab(Resource::Media {
                path: PathBuf::from(p),
                state: MediaState::for_kind(ViewerKind::Image),
            })
        };
        // Directory tab, saved editor (pathed), media viewer, legacy paged file.
        let directory = tab(Resource::Directory(PathBuf::from("/tmp/src")));
        let saved_editor = tab(Resource::Editor(1));
        let paged = tab(Resource::File(PathBuf::from("/tmp/legacy.log")));
        for t in [pathed("/tmp/a.png"), directory, saved_editor, paged] {
            assert!(
                command_applies(
                    &crate::command_registry::TabQuery {
                        tab: Some(&t),
                        active_path: Some(Path::new("/tmp/x")),
                        ..Default::default()
                    },
                    &Command::CopyPath
                ),
                "{:?} must apply with a path",
                t.resource
            );
        }
        // Pathless tabs: untitled scratchpad, browser, terminal — omitted
        // unless a visible Explorer holds a selection.
        let scratch = tab(Resource::Editor(2));
        let browser = tab(Resource::Browser(String::new()));
        let terminal = tab(Resource::Terminal(PathBuf::from("/tmp")));
        for t in [scratch, browser, terminal] {
            for cmd in [Command::CopyPath, Command::CopyPosixPath] {
                assert!(!command_applies(
                    &crate::command_registry::TabQuery::tab(Some(&t)),
                    &cmd
                ));
                assert!(command_applies(
                    &crate::command_registry::TabQuery {
                        tab: Some(&t),
                        files: (true).into(),
                        ..Default::default()
                    },
                    &cmd
                ));
            }
        }
        // Media viewer with no path passed and no explorer selection: omitted.
        for cmd in [Command::CopyPath, Command::CopyPosixPath] {
            assert!(!command_applies(
                &crate::command_registry::TabQuery::tab(None),
                &cmd
            ));
        }
    }
}

#[cfg(test)]
mod file_target_tests {
    use super::*;
    use crate::commands::Command;
    use std::collections::HashSet;
    use std::path::PathBuf;

    fn tab(resource: Resource) -> Tab {
        Tab {
            resource,
            pinned: false,
            preview: false,
        }
    }

    fn file_target(path: &str, folder: bool, exists: bool) -> crate::file_target::FileTarget {
        crate::file_target::FileTarget {
            path: PathBuf::from(path),
            folder,
            exists,
        }
    }

    #[test]
    fn show_in_finder_has_exactly_one_global_shortcut_cmd_alt_r() {
        let globals: Vec<_> = GLOBAL_SHORTCUTS
            .iter()
            .filter(|(_, c, _)| *c == Command::ShowInFinder)
            .collect();
        assert_eq!(globals.len(), 1, "exactly one global shortcut");
        assert_eq!(globals[0].0, "cmd-alt-r");
        // Zero duplicates in any context table or Explorer key handler.
        for &(key, command, _) in CONTEXT_BINDINGS {
            assert!(
                !(command == Command::ShowInFinder),
                "ShowInFinder must not appear in CONTEXT_BINDINGS"
            );
            assert_ne!(key, "cmd-alt-r", "cmd-alt-r duplicated in a context table");
        }
        for entry in crate::shortcuts_sheet::EXPLORER_SHORTCUTS {
            assert!(
                entry.action != "Show in Finder",
                "ShowInFinder must not be re-bound in the Explorer key handler"
            );
        }
        // ⌘R (Refresh) stays untouched: no global or context binding is
        // plain cmd-r or r-for-Refresh beyond the Files surface's own row.
        assert!(!GLOBAL_SHORTCUTS.iter().any(|&(key, _, _)| key == "cmd-r"));
    }

    #[test]
    fn open_with_has_no_default_shortcut() {
        assert!(
            !GLOBAL_SHORTCUTS
                .iter()
                .any(|(_, c, _)| matches!(c, Command::OpenWith)),
            "Open With must carry no default shortcut"
        );
        assert!(
            !CONTEXT_BINDINGS
                .iter()
                .any(|(_, c, _)| matches!(c, Command::OpenWith))
        );
    }

    #[test]
    fn palette_labels_are_unique_and_registered() {
        assert_eq!(
            palette_label(&Command::ShowInFinder),
            Some("Show in Finder")
        );
        assert_eq!(palette_label(&Command::OpenWith), Some("Open With…"));
        let mut seen = HashSet::new();
        for spec in PALETTE_COMMANDS {
            assert!(seen.insert((spec.label, spec.scope)));
        }
    }

    #[test]
    fn file_or_folder_scope_gates_on_an_existing_resolved_target() {
        let directory = tab(Resource::Directory(PathBuf::from("/tmp/src")));
        let existing_file = [file_target("/tmp/a.txt", false, true)];
        let existing_folder = [file_target("/tmp/d", true, true)];
        let missing = [file_target("/tmp/gone", false, false)];
        for targets in [&existing_file, &existing_folder] {
            assert!(command_applies(
                &crate::command_registry::TabQuery {
                    tab: Some(&directory),
                    file_targets: targets,
                    ..Default::default()
                },
                &Command::ShowInFinder
            ));
        }
        assert!(!command_applies(
            &crate::command_registry::TabQuery {
                tab: Some(&directory),
                file_targets: &missing,
                ..Default::default()
            },
            &Command::ShowInFinder
        ));
        // No resolvable target: omitted everywhere.
        assert!(!command_applies(
            &crate::command_registry::TabQuery::tab(Some(&directory)),
            &Command::ShowInFinder
        ));
    }

    #[test]
    fn file_scope_gates_on_all_existing_regular_file_targets() {
        // #332/#336: the gate drives batch execution — every selected
        // item must be an existing regular file, otherwise disabled.
        let single_file = [file_target("/tmp/a.txt", false, true)];
        let single_folder = [file_target("/tmp/d", true, true)];
        let multi_files = [
            file_target("/tmp/a.txt", false, true),
            file_target("/tmp/b.txt", false, true),
        ];
        let mixed = [
            file_target("/tmp/a.txt", false, true),
            file_target("/tmp/d", true, true),
        ];
        let with_missing = [
            file_target("/tmp/a.txt", false, true),
            file_target("/tmp/gone.txt", false, false),
        ];
        let editor = tab(Resource::Editor(1));
        assert!(command_applies(
            &crate::command_registry::TabQuery {
                tab: Some(&editor),
                file_targets: &single_file,
                ..Default::default()
            },
            &Command::OpenWith
        ));
        assert!(command_applies(
            &crate::command_registry::TabQuery {
                tab: Some(&editor),
                file_targets: &multi_files,
                ..Default::default()
            },
            &Command::OpenWith
        ));
        for targets in [
            &single_folder as &[_],
            &mixed as &[_],
            &with_missing as &[_],
        ] {
            assert!(!command_applies(
                &crate::command_registry::TabQuery {
                    tab: Some(&editor),
                    file_targets: targets,
                    ..Default::default()
                },
                &Command::OpenWith
            ));
        }
        assert!(!command_applies(
            &crate::command_registry::TabQuery::tab(Some(&editor)),
            &Command::OpenWith
        ));
    }
}

#[cfg(test)]
mod browser_nav_tests {
    use super::*;
    use crate::commands::Command;
    use gpui::KeyContext;
    use std::collections::HashSet;
    use std::path::PathBuf;

    fn browser_tab() -> Tab {
        Tab {
            resource: Resource::Browser(String::new()),
            pinned: false,
            preview: false,
        }
    }

    fn nav(cmd: BrowserCommand) -> Command {
        Command::BrowserNav(cmd)
    }

    #[test]
    fn browser_nav_commands_apply_only_on_browser_tabs() {
        // #218: every unified browser verb is scoped to browser tabs so the
        // palette and dispatcher can never route it to an editor, directory
        // tab or another viewer.
        let editor = Tab {
            resource: Resource::Editor(1),
            pinned: false,
            preview: false,
        };
        let directory = Tab {
            resource: Resource::Directory(PathBuf::from("/tmp/src")),
            pinned: false,
            preview: false,
        };
        let image = Tab {
            resource: Resource::Media {
                path: PathBuf::from("/tmp/a.png"),
                state: MediaState::for_kind(ViewerKind::Image),
            },
            pinned: false,
            preview: false,
        };
        for cmd in [
            nav(BrowserCommand::Back),
            nav(BrowserCommand::Forward),
            nav(BrowserCommand::Reload),
            nav(BrowserCommand::FocusAddressBar),
        ] {
            assert!(command_applies(
                &crate::command_registry::TabQuery::tab(Some(&browser_tab())),
                &cmd
            ));
            for tab in [&editor, &directory, &image] {
                assert!(!command_applies(
                    &crate::command_registry::TabQuery::tab(Some(tab)),
                    &cmd
                ));
            }
            assert!(!command_applies(
                &crate::command_registry::TabQuery::tab(None),
                &cmd
            ));
            assert_eq!(palette_label(&cmd).is_some(), true);
            assert_eq!(label_context(&cmd), Some(KEY_CTX_BROWSER));
        }
    }

    #[test]
    fn browser_shortcuts_resolve_only_inside_the_browser_context() {
        // ⌘[ ⌘] ⌘R ⌘L must resolve only when the Browser key context is on
        // the focus path — never for editors, directory tabs or other viewers
        // (and ⌘R stays untouched globally per #321).
        let mut keymap = gpui::Keymap::default();
        for &(key, command, ctx) in CONTEXT_BINDINGS {
            if ctx == KEY_CTX_BROWSER {
                keymap.add_bindings([gpui::KeyBinding::new(
                    key,
                    crate::commands::Run { command },
                    Some(ctx),
                )]);
            }
        }
        let browser_ctx = [KeyContext::parse(KEY_CTX_BROWSER).expect("browser ctx")];
        let expected = [
            ("cmd-[", BrowserCommand::Back),
            ("cmd-]", BrowserCommand::Forward),
            ("cmd-r", BrowserCommand::Reload),
            ("cmd-l", BrowserCommand::FocusAddressBar),
        ];
        for (key, cmd) in expected {
            let stroke = [gpui::Keystroke::parse(key).expect("stroke")];
            let matched = keymap.bindings_for_input(&stroke, &browser_ctx).0;
            assert_eq!(
                matched
                    .first()
                    .and_then(|b| b.action().as_any().downcast_ref::<crate::commands::Run>())
                    .map(|r| r.command),
                Some(nav(cmd)),
                "{key} must resolve in the Browser context"
            );
            // Without the Browser context (any other surface): no match.
            assert!(
                keymap.bindings_for_input(&stroke, &[]).0.is_empty(),
                "{key} must not resolve outside the Browser context"
            );
        }
        // No duplicate keys within the Browser context.
        let mut seen = HashSet::new();
        for &(key, _, ctx) in CONTEXT_BINDINGS {
            if ctx == KEY_CTX_BROWSER {
                assert!(seen.insert(key), "duplicate browser binding {key}");
            }
        }
        assert!(
            !GLOBAL_SHORTCUTS
                .iter()
                .any(|&(key, _, _)| matches!(key, "cmd-r" | "cmd-l" | "cmd-[" | "cmd-]")),
            "browser shortcuts stay out of the global table"
        );
    }

    #[test]
    fn command_gate_cache_reuses_path_facts_and_json_sniffs_until_key_changes() {
        let mut cache = CommandGateCache::default();
        let path = Path::new("/tmp/sample.png");
        let t1 = std::time::UNIX_EPOCH + std::time::Duration::from_secs(10);
        let t2 = std::time::UNIX_EPOCH + std::time::Duration::from_secs(11);
        let mut calls = 0;

        let first = cache.path_facts_with(ViewerKind::Image, path, Some((Some(t1), 42)), || {
            calls += 1;
            GatePathFacts {
                image_source_format: Some(omni_core::media_transforms::SourceImageFormat::Png),
                ..Default::default()
            }
        });
        let second = cache.path_facts_with(ViewerKind::Image, path, Some((Some(t1), 42)), || {
            calls += 1;
            GatePathFacts::default()
        });
        assert_eq!(calls, 1, "same metadata key must hit cache");
        assert_eq!(first, second);

        // Changing the stamp invalidates the cached facts.
        let third = cache.path_facts_with(ViewerKind::Image, path, Some((Some(t2), 42)), || {
            calls += 1;
            GatePathFacts {
                is_svg: true,
                ..Default::default()
            }
        });
        assert_eq!(calls, 2, "changed metadata key must recompute");
        assert!(third.is_svg);

        // A second file, as in another pane, does not evict the first.
        for _ in 0..2 {
            for other in [Path::new("/tmp/other.png"), path] {
                cache.path_facts_with(ViewerKind::Image, other, Some((Some(t2), 42)), || {
                    calls += 1;
                    GatePathFacts::default()
                });
            }
        }
        assert_eq!(calls, 3, "each path is computed once");

        // JSON content sniff memoizes on `(doc, revision)`.
        let mut sniff_calls = 0;
        assert!(cache.json_sniffs(1, 0, || {
            sniff_calls += 1;
            true
        }));
        assert!(cache.json_sniffs(1, 0, || {
            sniff_calls += 1;
            false
        }));
        assert_eq!(sniff_calls, 1, "same doc revision must reuse sniff");
        assert!(!cache.json_sniffs(1, 1, || {
            sniff_calls += 1;
            false
        }));
        assert_eq!(sniff_calls, 2, "new revision must re-sniff");
    }
}
