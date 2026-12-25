// Targeted imports (replacing the crate-root glob).
use crate::text_input::SetText as _;
use std::cell::OnceCell;
use std::path::PathBuf;

use super::{Preferences, Workspace, open_window, settings_file};
use gpui::prelude::{
    FluentBuilder as _, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _,
};
use gpui::{
    Action, App, AppContext as _, AsKeystroke as _, ClipboardItem, Context, Entity, KeyBinding,
    KeyContext, Keystroke, Menu, MenuItem, OsAction, PathPromptOptions, PromptLevel, Role,
    SystemMenuType, Window, div, px, relative,
};
use gpui_component::{
    ActiveTheme, FocusTrapElement as _, Root,
    input::{InputEvent, InputState},
    kbd::Kbd,
};
use omni_core::{Direction, Id, Resource, Settings, image_export::ExportSettings};
use serde::Deserialize;

use crate::command_registry::{
    CONTEXT_BINDINGS, GLOBAL_SHORTCUTS, KEY_CTX_EDITOR_FIND_INPUT, KEY_CTX_EDITOR_INPUT,
    KEY_CTX_EDITOR_REPLACE_INPUT, UNBOUND_SHORTCUTS, command_applies, command_applies_with_facts,
    editor_keys, label_context, palette_iter, palette_label, rebindable_shortcuts,
};
use crate::viewer_commands::{AudioCommand, EpubCommand, ViewerCommand};

#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
pub(super) enum Command {
    NewTab,
    NextTab,
    PreviousTab,
    NewWindow,
    Quit,
    SaveAs,
    Terminal,
    Browser,
    /// Unified browser navigation verbs (#218): bound in the Browser key
    /// context only, dispatched through the active tab's Browser view.
    BrowserNav(crate::browser::BrowserCommand),
    /// Unified native printing (#459): one command for Image, PDF and
    /// Browser tabs — ⌘P, the File menu, the palette and the generated
    /// context menus all dispatch this. Gated by `CommandScope::Printable`.
    Print,
    /// Open the conversion sheet on a `Convert From PDF` target (#581).
    PdfConvert(crate::pdf::PdfConvert),
    /// New from Clipboard (#460): read image (PNG, TIFF, JPEG) or PDF data
    /// off the macOS pasteboard and open it in a new untitled, unsaved,
    /// saveable tab. Palette, File menu and any Settings-bound shortcut
    /// dispatch this. Gated by `CommandScope::ClipboardMedia`.
    NewFromClipboard,
    /// Take Screenshot (#461): capture Selection, Window or Entire Screen
    /// via the system `screencapture` tool and open the PNG in a new
    /// untitled, saveable tab. Screen Recording permission is requested
    /// only on invocation; a denial raises a transient pill. No default
    /// keybinding — Settings may bind one.
    TakeScreenshot(omni_core::device_import::CaptureTarget),
    /// Import from Scanner (#461): pick scanned images or PDFs and land
    /// them in new untitled, saveable tabs like clipboard imports.
    ImportFromScanner,
    /// Import from iPhone or iPad (#461): pick camera-import photos or
    /// PDFs and land them in new untitled, saveable tabs like clipboard
    /// imports.
    ImportFromDevice,
    /// Take a photo with the Mac's camera into a new tab (#461).
    ImportFromCamera,
    /// Start Speaking (#464): read the active tab's text aloud through the
    /// local macOS `AVSpeechSynthesizer` — the editor selection or buffer,
    /// the active PDF page, the current document or EPUB chapter. Gated by
    /// `CommandScope::Speakable`; nothing is persisted and no text is
    /// ever logged.
    Speak,
    /// Stop Speaking (#464): halt the local synthesizer immediately. A
    /// no-op at dispatch when nothing is speaking; tab and window close
    /// stop playback through the same seam.
    StopSpeaking,
    /// Speak Faster (#464): step the session-only speaking rate up. Rate
    /// changes take effect on the next utterance (the current one is
    /// restarted from its stored text so the step is heard immediately).
    SpeakFaster,
    /// Speak Slower (#464): step the session-only speaking rate down.
    SpeakSlower,
    /// Share… (#464): open the native macOS `NSSharingServicePicker` over
    /// the resolved file targets (File menu, Explorer context menu,
    /// palette, media viewer context menus). The system picker owns the
    /// actual sharing — no network call of our own. Gated by the existing
    /// `CommandScope::FileTarget`, so pathless unsaved tabs honestly
    /// lack the row.
    Share,
    SplitRight,
    SplitDown,
    SplitLeft,
    SplitUp,
    FocusPaneLeft,
    FocusPaneRight,
    FocusPaneUp,
    FocusPaneDown,
    FocusNextPane,
    FocusPreviousPane,
    SwapPanes,
    EqualizeSplits,
    /// Focus the tab at this 1-based position in the active pane's visual
    /// strip order.
    JumpToTab(usize),
    /// Focus the last tab of the active pane whatever the count.
    JumpToLastTab,
    ReopenClosedTab,
    /// Palette-only text transform: sort the whole buffer or the selected
    /// whole lines ascending.
    SortLines,
    DeduplicateLines,
    TrimTrailingWhitespace,
    Base64Encode,
    Base64Decode,
    UrlEncode,
    UrlDecode,
    ConvertTimestamp,
    Close,
    Pin,
    /// #288 per-tab context menu: pin/unpin the baked-in target tab without
    /// changing pane or tab selection.
    PinTab(Id),
    /// #288: open the inline rename editor on the baked-in target tab.
    RenameTab(Id),
    /// #288: close the baked-in target tab (context-menu Close).
    CloseTab(Id),
    /// #215 tab-strip gesture: promote the baked-in preview tab to a
    /// permanent tab in place (double-click on a preview tab). A no-op on
    /// permanent and pinned tabs.
    PromoteTab(Id),
    /// #288: close every unpinned tab except the baked-in target tab.
    CloseOthers(Id),
    /// #288: close every unpinned tab to the right of the baked-in target.
    CloseTabsToRight(Id),
    /// Window-scoped Zen focus toggle (render-time collapse).
    Zen,
    /// Full-screen Slideshow verbs (#462): one per-window presentation over
    /// the open media tabs (images, multipage TIFF pages, PDF pages), with
    /// folder stepping for a lone image tab. Palette, View menu and the
    /// overlay's own keys all dispatch these. Ephemeral; leaving restores
    /// the prior layout, full-screen state and focus.
    Slideshow(crate::slideshow::SlideshowCommand),
    /// Zoom All (#462): apply one zoom verb to every open media tab
    /// (Image, PDF, Sheet, Doc) in this window at once, tabs behind splits
    /// and unmaterialized tabs included.
    ZoomAll(crate::slideshow::ZoomAll),
    /// Cancel the background job the Activity Pill shows (#618).
    CancelCurrentJob,
    /// Cancel every queued and running background job (#618).
    CancelAllJobs,
    /// Open the runtime-only Job Activity Popover (#620).
    ShowJobs,
    /// Re-queue strictly the failed items of the most recent retryable job (#620).
    RetryLastFailedJob,
    /// Clear finished jobs from the in-memory session history (#620).
    ClearCompletedJobs,
    /// Export as PDF through WebKit (#595): a browser page or editor text.
    ExportWebPdf(crate::web_pdf::Surface),
    /// Screenshot a browser page or an HTML or Markdown preview (#633).
    CapturePage,
    CaptureWebsite,
    /// Open the schema-driven Convert sheet for the active tab (#622).
    Convert,
    /// Open the schema-driven Optimize / Compress sheet for the active tab (#622).
    Optimize,
    /// #630: `ConvertSheet` preselected for one vector operation.
    ExportSvgPdf,
    /// `ConvertSheet` preselected for EPUB (#635).
    ExportEpub,
    OptimizeSvg,
    TraceImage,
    /// DXF to SVG, PDF or PNG (#646).
    ExportDrawingSvg,
    ExportDrawingPdf,
    ExportDrawingPng,
    /// 3D mesh transcoding (#646).
    ExportMesh,
    /// Web-font export and subsetting (#636).
    ExportFont,
    SubsetFont,
    /// Presentation exports (#634).
    ExportSlidesMarkdown,
    ExportSlidesText,
    ExportSlidesMedia,
    ExportSlidesPdf,
    ExportSlidesImages,
    /// Convert or optimize a multi-file selection (#624).
    BatchConvert,
    MergeAudio,
    /// #632: tags and cover art of the selection or the active audio file.
    EditAudioMetadata,
    /// #641: pack the selection into a new archive.
    CreateArchive,
    BatchOptimize,
    /// #607: the batch sheet over a PDF-only selection.
    CompressSelectedPdfs,
    /// #588: repair the Explorer target or the active PDF tab's file.
    RepairPdf,
    /// #645: merge a CSV / spreadsheet selection into one workbook.
    MergeSheets,
    BatesNumberPdfs,
    CombineImagesToPdf,
    MergeSelectedPdfs,
    /// The step builder over the selected PDFs (#605).
    RunPdfPipeline,
    /// Compare the two selected PDFs (#599).
    ComparePdfs,
    /// Text or logo watermark on the Image tab or the file selection (#639).
    WatermarkImage,
    /// A thumbnail per file of the tab or selection (#643).
    GenerateThumbnail,
    /// One grid image of the tab's pages or frames, or the selection (#643).
    CreateContactSheet,
    /// Run a saved or built-in conversion preset (#626), keyed by its id.
    RunPreset(u64),
    /// Run a saved or built-in pipeline recipe (#637), keyed by its id.
    RunPipeline(u64),
    /// Unified global Toggle Hidden Files (#354): flips the single saved
    /// `show_hidden_files` preference and live-syncs the Explorer sidebar
    /// and every directory tab across all open windows via the shared
    /// preferences observer. Bound globally to ⌘., always applicable.
    ToggleHiddenFiles,
    /// Flips the saved editor `wrap` preference (#501), the same one the
    /// Settings row writes. No default binding.
    ToggleWordWrap,
    Explorer,
    /// Reveal (if hidden) and focus the Explorer sidebar without collapsing.
    /// Always applicable; no default keybinding.
    FocusExplorer,
    DeleteFile,
    /// Promoted Explorer verbs (#494): run on the focused Files surface,
    /// else the visible sidebar, else the active directory tab.
    NewFile,
    NewFolder,
    PasteFiles,
    QuickLook,
    RenameFile,
    MoveToFolder,
    CopyFiles,
    CutFiles,
    TerminalHere,
    /// Directory-tab history steps (#497): toolbar arrows and ⌘[ / ⌘] / ⌘↑.
    DirectoryBack,
    DirectoryForward,
    DirectoryUp,
    /// Active-tab forms of the per-tab context menu's batch closes (#498).
    CloseOtherTabs,
    CloseTabsRight,
    /// Unified Duplicate (⌘D): duplicate the Explorer/directory-tab selection
    /// with copy-style naming through the shared Files operation runner.
    /// Dispatched from shortcuts, palette and the Explorer row menu.
    Duplicate,
    /// Unified Get Info (⌘I): open the window's Inspector if closed (never
    /// toggle it closed) and bind its metadata display to the Explorer /
    /// directory-tab selection through the ephemeral inspected-path
    /// override, without opening the item as a tab (#309).
    GetInfo,
    /// Unified Copy Path: copy the resolved target's raw path and raise a
    /// toast. Dispatched from shortcuts, palette and the Explorer menu.
    CopyPath,
    /// Unified Copy POSIX Path: same resolution, POSIX single-quoted output.
    CopyPosixPath,
    /// Unified external handoff (#321): reveal the resolved target in
    /// Finder. Registered under `FileOrFolderTarget` with the single
    /// global shortcut ⌥⌘R; the reveal itself lands in #322.
    ShowInFinder,
    /// Unified external handoff (#321): open the single resolved file
    /// target with a chosen application. Registered under `FileTarget`
    /// with no default shortcut; the picker lands in #322+.
    OpenWith,
    OpenInDefaultBrowser,
    /// #325: launch the single resolved file target with the application
    /// chosen from the native File menu's `Open With` submenu. The argument
    /// indexes the cached discovery rows (`crate::menu_refresh`), mirroring
    /// the Explorer menu's index-based app routing; the file itself is
    /// re-resolved at dispatch so selection rules stay shared.
    OpenWithApp(usize),
    /// Copy Name (#307): copy the resolved targets' final path components,
    /// newline-joined for a multi-selection, with a `Name copied` toast.
    /// Dispatched from the Explorer row menu.
    CopyName,
    Inspector,
    Palette,
    FindFile,
    Settings,
    /// Read-only Keyboard Shortcuts cheatsheet overlay (⌘/).
    Shortcuts,
    FindAcrossRoots,
    /// #510: clone the active tab, or a tab menu's own target, beside it.
    DuplicateTab,
    DuplicateTabAt(Id),
    /// #508: a File > Open Recent row; the path rides `RunExplicit`.
    OpenRecent,
    /// #505: editor font size zoom through the one persisted setting.
    IncreaseEditorFontSize,
    DecreaseEditorFontSize,
    ResetEditorFontSize,
    /// #502: the editor find bar's verbs.
    EditorFind(crate::editor_find::FindVerb),
    OpenFile,
    OpenFolder,
    Save,
    /// OS-integrated Edit menu verbs: forwarded to the focused input as the
    /// shared editor edit actions (`gpui_component::input`), so behavior and
    /// key equivalents match the native menu roles.
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    SelectAll,
    Activate(Id),
    Line(u32),
    File(usize),
    MoveTab,
    MoveTo(Id),
    FolderManifest(bool),
    TerminalExport(bool),
    /// #644: the full report of one file.
    ExportMetadata,
    /// #650: edit or strip one image's, document's or e-book's metadata.
    EditMetadata,
    /// #644: a manifest of the selection; `true` for JSON, else CSV.
    ExportSelectionMetadata(bool),
    ReadingView,
    CompareSaved,
    CloseReading,
    ExtractArchive,
    ExtractHere,
    ExtractSelected,
    ExtractSelectedHere,
    /// #649: `Convert…` on the active archive listing.
    ConvertArchive,
    /// #416: open the masked password recovery card on the active archive
    /// listing. A verified password lives only in that tab's session.
    UnlockArchive,
    Export(omni_core::export::Export),
    FormatJson,
    MinifyJson,
    ValidateJson,
    CheckSchema,
    ShowJsonTree,
    EditMarkdownSource,
    PreviewMarkdown,
    SplitMarkdown,
    PreviewHtml,
    FormatHtml,
    ToggleHtmlOutline,
    HtmlEntityEncode,
    HtmlEntityDecode,
    EditHtmlSource,
    SplitHtml,
    PreviewScore,
    EditScoreSource,
    SplitScore,
    /// Go to a one-based line of the active score's MusicXML. No palette
    /// row; the problem list dispatches it.
    ShowScoreSource(usize),
    /// Unpack the active `.mxl` beside itself.
    ExtractScore,
    ExportScorePdf,
    ExportScoreMidi,
    ExportScoreMxl,
    /// Ask for an interval in the palette, then `TransposeScoreBy` it.
    TransposeScore,
    /// Semitones, up when positive. No palette row of its own.
    TransposeScoreBy(i8),
    /// Ask for a part in the palette, then `ExtractPart` it.
    ExtractScorePart,
    /// By its place in the part list. No palette row of its own.
    ExtractPart(usize),
    ExplodeScore,
    ImplodeScore,
    ToggleMarkdownOutline,
    ToggleMarkdownFollow,
    EditJsonSource,
    /// Run the active file-backed `.py` document in a fresh terminal tab.
    RunPythonScript,
    CloseFindRoots,
    Viewer(crate::viewer_commands::ViewerCommand),
}

impl Workspace {
    fn export_snapshot(
        &self,
        directory: PathBuf,
        suggested: &str,
        convert: impl FnOnce() -> anyhow::Result<Vec<u8>> + Send + 'static,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let answer = cx.prompt_for_new_path(&directory, Some(suggested));
        cx.spawn_in(w, async move |weak, cx| {
            let Ok(Ok(Some(path))) = answer.await else {
                return;
            };
            let result = cx
                .background_executor()
                .spawn(async move {
                    convert()
                        .and_then(|bytes| omni_core::export::write_copy(&path, &bytes))
                        .map(|_| path)
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                let message = match result {
                    Ok(path) => format!("Exported {}", path.display()),
                    Err(e) => format!("Export failed — {e:#}"),
                };
                this.report_toast(message, cx);
            });
        })
        .detach();
    }

    /// Rewrite a JSON buffer through `transform`, reporting the outcome on the
    /// transient message surface. A parse failure leaves the buffer untouched.
    fn rewrite_json(
        &mut self,
        doc: Id,
        text: &str,
        transform: fn(&str) -> Result<String, omni_core::json::JsonError>,
        done: &'static str,
        w: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        match transform(text) {
            Ok(rewritten) if !omni_core::export::same_tokens(text, &rewritten) => {
                self.report_toast(
                    "JSON unchanged. Formatting would alter duplicate keys, numbers or escapes",
                    cx,
                );
            }
            Ok(rewritten) => {
                self.rewrite_editor_buffer(doc, rewritten, w, cx);
                self.report_toast(done, cx);
            }
            Err(err) => {
                self.report_failure(format!("Invalid JSON at {err}; buffer unchanged"), cx);
            }
        }
    }

    /// Run the on-disk file at `path` in a fresh terminal tab. Never writes:
    /// the dirty-buffer prompt saves first through `save`, explicitly.
    pub(super) fn run_python_now(&mut self, path: PathBuf, w: &mut Window, cx: &mut Context<Self>) {
        let resolved = omni_core::python_run::resolve_python(&path);
        let command = run_seed_command(&omni_core::python_run::build_python_command(
            &resolved.interpreter,
            &path.to_string_lossy(),
        ));
        // Fresh tab per Run: cwd is the script's folder; the seed is
        // runtime-only on the Terminal view and never persisted —
        // session restore and reopen-closed return plain shells.
        let dir = path
            .parent()
            .map(std::path::Path::to_path_buf)
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        self.add(Resource::Terminal(dir), false, w, cx);
        if let Some(crate::tab_view::TabView::Terminal(terminal)) =
            self.views.get(&self.state.current())
        {
            terminal.update(cx, |terminal, cx| terminal.seed(command, cx));
        }
    }
}

/// Compose the terminal seed for a Run: the run command with a status report
/// appended on the SAME line, so the tab shows the visible exit status
/// (including 130 after Ctrl+C) while the shell stays open at its prompt.
/// One line only: a second queued line would be consumed by an interactive
/// script's `input()` as the answer instead of reaching the shell.
fn run_seed_command(command: &str) -> String {
    format!(
        "{}; printf '[exit status: %s]\\n' \"$?\"\n",
        command.trim_end_matches('\n')
    )
}

/// What the dirty-run prompt's choice maps to. `None` (Cancel or a
/// dismissed prompt) blocks the run.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum RunAction {
    SaveAndRun,
    RunSaved,
}

/// Pure choice-index mapper for the three-option dirty-run prompt:
/// index 0 saves then runs, index 1 runs the saved version, anything
/// else cancels.
fn run_choice_action(choice: usize) -> Option<RunAction> {
    match choice {
        0 => Some(RunAction::SaveAndRun),
        1 => Some(RunAction::RunSaved),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{RunAction, run_choice_action, run_seed_command};

    #[test]
    fn run_choice_action_proceeds_only_for_save_and_run_saved() {
        assert_eq!(run_choice_action(0), Some(RunAction::SaveAndRun));
        assert_eq!(run_choice_action(1), Some(RunAction::RunSaved));
        assert_eq!(run_choice_action(2), None);
        assert_eq!(run_choice_action(3), None);
    }

    #[test]
    fn run_seed_command_appends_a_status_report_on_the_same_line() {
        let seed = run_seed_command("'python3' '/tmp/fail.py'\n");
        assert_eq!(
            seed,
            "'python3' '/tmp/fail.py'; printf '[exit status: %s]\\n' \"$?\"\n"
        );
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Action)]
#[action(namespace = omni, no_json)]
pub(super) struct Run {
    pub command: Command,
}

/// A context-menu dispatch carrying the menu's explicit targets: the same
/// [`Command`] runs through the identical unified path (gate, toast, MRU)
/// as the shortcuts and palette, with the menu's own resolution riding the
/// action instead of being re-derived from focus (#306/#321).
#[derive(Clone, Debug, Deserialize, PartialEq, Action)]
#[action(namespace = omni, no_json)]
pub(super) struct RunExplicit {
    pub command: Command,
    pub targets: Vec<PathBuf>,
}
pub(super) enum Overlay {
    Palette {
        input: Entity<InputState>,
        palette: crate::palette::Palette,
        files: Vec<PathBuf>,
    },
    Settings {
        search: Entity<InputState>,
        bindings: Vec<Entity<InputState>>,
        /// The PDF default annotation author (#442), saved live on change.
        pdf_author: Entity<InputState>,
    },
    /// Keyboard Shortcuts cheatsheet with its focused filter field. The sheet
    /// itself is rebuilt each render from the registry + Settings overrides.
    Shortcuts {
        filter: Entity<InputState>,
    },
    FindRoots(crate::find_roots::FindRootsPanel),
    /// #415: the extraction collision-resolution sheet, opened before any
    /// write when the destination scan finds colliding names.
    Conflict(crate::conflict_sheet::ConflictSheet),
    /// #416: the archive password recovery card over the active archive
    /// listing.
    Password(crate::password_sheet::PasswordSheet),
    /// #622: the runtime-only schema-driven Convert & Optimize sheet.
    Convert(crate::convert_sheet::ConvertSheet),
    /// #640: split by markers or merge audio files.
    AudioJoin(crate::audio_join::AudioJoinSheet),
    ImagesPdf(crate::images_pdf::ImagesPdfSheet),
    AudioTags(crate::audio_tag_sheet::AudioTagSheet),
    Metadata(crate::metadata_sheet::MetadataSheet),
    Archive(crate::archive_sheet::ArchiveSheet),
    /// #620: the runtime-only Job Activity Popover.
    Jobs(crate::jobs_popover::JobsPopover),
}
impl Overlay {
    /// The title the dialog shows and is named by.
    pub(crate) fn title(&self) -> &'static str {
        match self {
            Overlay::Palette { .. } => "Commands",
            Overlay::Settings { .. } => "Settings",
            Overlay::Shortcuts { .. } => "Keyboard Shortcuts",
            Overlay::FindRoots { .. } => "Find & Replace Across Roots",
            Overlay::Conflict { .. } => "Extraction Collisions",
            Overlay::Password { .. } => "Archive Password",
            Overlay::Convert(sheet) => sheet.operation.label(),
            Overlay::AudioJoin(sheet) => sheet.label(),
            Overlay::ImagesPdf(_) => "Combine Images to PDF",
            Overlay::Jobs(_) => "Background Jobs",
            Overlay::AudioTags(_) => "Edit Audio Metadata",
            Overlay::Metadata(sheet) => match sheet.target {
                omni_core::metadata_io::EditTarget::Pdf => "Edit PDF Metadata",
                _ => "Edit Metadata",
            },
            Overlay::Archive(_) => "Create Archive",
        }
    }
}
pub(super) fn parse_settings(s: &str) -> anyhow::Result<Settings> {
    Settings::parse(s)
}

/// The override-sensitive bindings of the last install: `(key, context,
/// command)`, with the overrides they were derived from.
struct InstalledShortcuts {
    bindings: Vec<InstalledBinding>,
    overrides: std::collections::BTreeMap<String, String>,
    /// What the keymap held before the first install: the component
    /// defaults. Those on a masked key are bound again after its mask.
    components: std::rc::Rc<Vec<KeyBinding>>,
}
impl gpui::Global for InstalledShortcuts {}

type InstalledBinding = (String, Option<&'static str>, Command);

/// Install every binding, defaults first and user overrides last so they
/// win. The keymap only grows, so this is repeatable: a binding the previous
/// install had and this one lacks is masked with a null action, then the
/// component defaults on that key are bound again, which is what makes
/// removing an override revert at once.
fn bind_shortcuts(cx: &mut App) {
    let shortcuts = cx.global::<Preferences>().0.shortcuts.clone();
    let mut installed: Vec<InstalledBinding> = Vec::new();
    let mut new_defaults = Vec::new();
    let mut bindings = Vec::new();
    for &(default, command, low_precedence) in GLOBAL_SHORTCUTS {
        let name = format!("{command:?}");
        let custom = shortcuts.get(&name).filter(|key| valid_shortcut(key));
        let key = custom.map_or(default, String::as_str);
        installed.push((key.to_owned(), None, command));
        let binding = key_binding(key, Run { command }, None, cx);
        // GPUI prefers later bindings. Low-precedence defaults must not shadow existing overrides.
        if custom.is_none() && low_precedence {
            new_defaults.push(binding);
        } else {
            bindings.push(binding);
        }
    }
    let context_bindings = CONTEXT_BINDINGS
        .iter()
        .map(|&(key, command, ctx)| KeyBinding::new(key, Run { command }, Some(ctx)));
    let find_roots_bindings = crate::find_roots::FindRootsPanel::key_bindings();
    // #502: the app find bar owns ⌘F in text editors. The null action
    // disables the component's own search binding for editor inputs only.
    // Default editor keys install before the global table, so a user's
    // global override on one of them still wins; editor overrides go last.
    let mut editor_defaults = vec![KeyBinding::new(
        "cmd-f",
        gpui::NoAction,
        Some(KEY_CTX_EDITOR_INPUT),
    )];
    // ⌘Return breaks the line like Return; the component only reports it.
    for ctx in [
        KEY_CTX_EDITOR_INPUT,
        crate::command_registry::KEY_CTX_DOC_EDIT_INPUT,
    ] {
        editor_defaults.push(KeyBinding::new(
            "cmd-enter",
            gpui_component::input::Enter {
                secondary: false,
                shift: false,
            },
            Some(ctx),
        ));
    }
    let mut editor_overrides = Vec::new();
    for (key, command) in editor_keys(&shortcuts) {
        if key.is_empty() {
            continue;
        }
        let custom = shortcuts
            .get(&format!("{command:?}"))
            .is_some_and(|key| valid_shortcut(key));
        let rows = if custom {
            &mut editor_overrides
        } else {
            &mut editor_defaults
        };
        for ctx in [
            KEY_CTX_EDITOR_INPUT,
            KEY_CTX_EDITOR_FIND_INPUT,
            KEY_CTX_EDITOR_REPLACE_INPUT,
        ] {
            installed.push((key.clone(), Some(ctx), command));
            rows.push(key_binding(&key, Run { command }, Some(ctx), cx));
        }
    }
    for &command in UNBOUND_SHORTCUTS {
        let custom = shortcuts.get(&format!("{command:?}"));
        if let Some(key) = custom.filter(|key| valid_shortcut(key)) {
            installed.push((key.clone(), None, command));
            bindings.push(key_binding(key, Run { command }, None, cx));
        }
    }
    // A key another command now holds needs no mask: the newer binding wins.
    let masks: Vec<KeyBinding> = cx
        .try_global::<InstalledShortcuts>()
        .into_iter()
        .flat_map(|previous| &previous.bindings)
        .filter(|(key, ctx, _)| !installed.iter().any(|(k, c, _)| k == key && c == ctx))
        .map(|(key, ctx, _)| key_binding(key, gpui::NoAction, *ctx, cx))
        .collect();
    let components = match cx.try_global::<InstalledShortcuts>() {
        Some(previous) => previous.components.clone(),
        None => std::rc::Rc::new(component_bindings(cx)),
    };
    let restored: Vec<KeyBinding> = components
        .iter()
        .filter(|binding| {
            masks
                .iter()
                .any(|mask| mask.keystrokes() == binding.keystrokes())
        })
        .cloned()
        .collect();
    cx.bind_keys(
        masks
            .into_iter()
            .chain(restored)
            .chain(editor_defaults)
            .chain(new_defaults)
            .chain(bindings)
            .chain(context_bindings)
            .chain(find_roots_bindings)
            .chain(editor_overrides),
    );
    cx.set_global(InstalledShortcuts {
        bindings: installed,
        overrides: shortcuts,
        components,
    });
    // Install the native macOS menu bar immediately after the key bindings
    // register: GPUI resolves each item's right-aligned key equivalent from
    // the keymap at this moment, so a re-install re-syncs the displayed
    // shortcuts with the live overrides.
    refresh_native_menus(cx);
}

/// The single publication path for settings, saved here or edited on disk.
fn publish_preferences(settings: Settings, cx: &mut App) {
    // The log level applies live through the global logger; the file and
    // stderr sinks only re-open at next launch.
    omni_core::observability::set_level(settings.log_level);
    cx.set_global(Preferences(settings));
}

/// Debounced view of the settings file (#509).
#[derive(Default)]
pub(crate) struct SettingsWatch {
    seen: String,
    pending: Option<String>,
}

impl SettingsWatch {
    pub(crate) fn new(content: String) -> Self {
        Self {
            seen: content,
            pending: None,
        }
    }

    /// Settings to publish once changed content has held for two polls.
    /// Invalid files are skipped, and the app's own writes parse to what is
    /// already published, so neither can loop.
    pub(crate) fn poll(&mut self, content: String, current: &Settings) -> Option<Settings> {
        if content == self.seen {
            self.pending = None;
            return None;
        }
        if self.pending.as_ref() != Some(&content) {
            self.pending = Some(content);
            return None;
        }
        self.seen = self.pending.take()?;
        parse_settings(&self.seen)
            .ok()
            .filter(|settings| settings != current)
    }
}

/// Apply a polled settings file when it changed. Returns false on no change.
pub(crate) fn reload_settings(watch: &mut SettingsWatch, cx: &mut App) -> bool {
    let Ok(content) = std::fs::read_to_string(settings_file()) else {
        return false;
    };
    let Some(settings) = watch.poll(content, &cx.global::<Preferences>().0) else {
        return false;
    };
    publish_preferences(settings, cx);
    true
}

/// Poll the settings file for external edits.
pub(super) fn watch_settings(cx: &mut App) {
    let mut watch =
        SettingsWatch::new(std::fs::read_to_string(settings_file()).unwrap_or_default());
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(500))
                .await;
            cx.update(|cx| reload_settings(&mut watch, cx));
        }
    })
    .detach();
}

pub(super) fn install(cx: &mut App) {
    bind_shortcuts(cx);
    crate::viewer::export::bind_keys(cx);
    cx.observe_global::<Preferences>(|cx| {
        if cx.global::<InstalledShortcuts>().overrides != cx.global::<Preferences>().0.shortcuts {
            bind_shortcuts(cx);
        }
    })
    .detach();
    // A hidden Explorer can leave focus on a node absent from the current frame.
    // GPUI then dispatches from the root and reaches only the global Run listener.
    cx.on_action(|action: &Run, cx| {
        let Some(window) = cx.active_window() else {
            cx.propagate();
            return;
        };
        let command = action.command;
        // GPUI still has the window borrowed for key dispatch.
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, w, cx| {
                if let Some(view) = w.root::<Root>().flatten()
                    && let Ok(workspace) = view.read(cx).view().clone().downcast::<Workspace>()
                {
                    workspace.update(cx, |this, cx| this.run(command, w, cx));
                }
            });
        });
    });
    // Menu-sourced dispatch lands in the same runner; the explicit targets
    // ride the action payload so the deferred execution resolves exactly
    // what the menu displayed.
    cx.on_action(|action: &RunExplicit, cx| {
        let Some(window) = cx.active_window() else {
            cx.propagate();
            return;
        };
        let command = action.command;
        let targets = action.targets.clone();
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, w, cx| {
                if let Some(view) = w.root::<Root>().flatten()
                    && let Ok(workspace) = view.read(cx).view().clone().downcast::<Workspace>()
                {
                    workspace.update(cx, |this, cx| {
                        this.run_with_targets(command, Some(targets), w, cx)
                    });
                }
            });
        });
    });
}

/// The action of a menu item that does not apply right now. Nothing ever
/// handles it, which is what makes AppKit gray the item out: GPUI enables a
/// menu item when its action type has a handler, and every live item shares
/// [`Run`]'s.
#[derive(Clone, PartialEq, Debug, gpui::Action)]
#[action(namespace = omni_pane, no_json)]
struct Unavailable;

/// A live and a disabled Print item's actions, for the validation test.
#[cfg(test)]
pub(crate) fn menu_probe_actions() -> (Box<dyn gpui::Action>, Box<dyn gpui::Action>) {
    let command = Command::Print;
    (Box::new(Run { command }), Box::new(Unavailable))
}

/// Translate the GPUI-free [`crate::menu_bar`] descriptor into GPUI menus.
/// Every item carries the shared `Run` action — the single dispatch path used
/// by shortcuts, the palette and context menus — and GPUI fills each item's
/// key equivalent from the live keymap. OS-integrated Edit verbs additionally
/// map to their AppKit selectors (`cut:`, `copy:`, `paste:`, `selectAll:`).
fn build_menus() -> Vec<Menu> {
    crate::menu_bar::menu_bar()
        .iter()
        .map(|menu| Menu {
            disabled: false,
            name: menu.label.into(),
            items: render_menu_entries(menu.items),
        })
        .collect()
}

fn render_menu_entries(entries: &'static [crate::menu_bar::MenuEntry]) -> Vec<MenuItem> {
    use crate::menu_bar::{MenuEntry, OsEdit};
    let exports = crate::menu_refresh::export_rows();
    crate::menu_bar::present(entries, !exports.is_empty())
        .iter()
        .map(|entry| match entry {
            MenuEntry::Item {
                label,
                command,
                os_edit,
            } => match os_edit {
                Some(os_edit) => MenuItem::os_action(
                    gpui::SharedString::from(*label),
                    Run { command: *command },
                    match os_edit {
                        OsEdit::Undo => OsAction::Undo,
                        OsEdit::Redo => OsAction::Redo,
                        OsEdit::Cut => OsAction::Cut,
                        OsEdit::Copy => OsAction::Copy,
                        OsEdit::Paste => OsAction::Paste,
                        OsEdit::SelectAll => OsAction::SelectAll,
                    },
                ),
                None if !crate::menu_refresh::enabled(command) => {
                    MenuItem::action(gpui::SharedString::from(*label), Unavailable)
                }
                None => {
                    MenuItem::action(gpui::SharedString::from(*label), Run { command: *command })
                }
            },
            MenuEntry::Separator => MenuItem::separator(),
            MenuEntry::Services => MenuItem::os_submenu(
                gpui::SharedString::from("Services"),
                SystemMenuType::Services,
            ),
            MenuEntry::Submenu { label, items } => MenuItem::submenu(Menu {
                disabled: false,
                name: (*label).into(),
                items: render_menu_entries(items),
            }),
            MenuEntry::OpenWithMenu => open_with_menu_item(),
            MenuEntry::ExportMenu => MenuItem::submenu(Menu {
                disabled: false,
                name: "Export".into(),
                items: exports
                    .iter()
                    .map(|&(label, command)| MenuItem::action(label, Run { command }))
                    .collect(),
            }),
            MenuEntry::OpenRecentMenu => MenuItem::submenu(Menu {
                disabled: false,
                name: "Open Recent".into(),
                items: crate::menu_refresh::recent_rows()
                    .into_iter()
                    .map(|(label, path)| {
                        MenuItem::action(
                            gpui::SharedString::from(label),
                            RunExplicit {
                                command: Command::OpenRecent,
                                targets: vec![path],
                            },
                        )
                    })
                    .collect(),
            }),
        })
        .collect()
}

/// #325: the native File menu's dynamic `Open With` entry. On macOS a
/// submenu expanded from [`crate::menu_refresh`]'s cached discovery rows —
/// every row carries the shared `Run` dispatch path (`OpenWithApp` for a
/// chosen bundle, `OpenWith` for the `Other…` picker) — and empty cached
/// rows leave AppKit to gray the submenu out when no applicable target
/// resolves. Elsewhere it is a direct picker item backed by the default
/// application handoff.
fn open_with_menu_item() -> MenuItem {
    #[cfg(target_os = "macos")]
    {
        MenuItem::submenu(Menu {
            disabled: false,
            name: "Open With".into(),
            items: crate::menu_refresh::cached_rows()
                .into_iter()
                .enumerate()
                .map(|(index, row)| match row {
                    crate::open_with::SubmenuItem::App { label, .. } => MenuItem::action(
                        gpui::SharedString::from(label),
                        Run {
                            command: Command::OpenWithApp(index),
                        },
                    ),
                    crate::open_with::SubmenuItem::Separator => MenuItem::separator(),
                    crate::open_with::SubmenuItem::Other => MenuItem::action(
                        gpui::SharedString::from(crate::open_with::OTHER_LABEL),
                        Run {
                            command: Command::OpenWith,
                        },
                    ),
                })
                .collect(),
        })
    }
    #[cfg(not(target_os = "macos"))]
    MenuItem::action(
        "Open With…",
        Run {
            command: Command::OpenWith,
        },
    )
}

/// Re-install the native menu bar: the only way the `Open With` section
/// reflects a newly resolved target. Called from the render loop only when
/// [`crate::menu_refresh::refresh`] reports the target changed, and from
/// [`install`] so Settings keymap overrides re-sync the displayed
/// equivalents.
pub(super) fn refresh_native_menus(cx: &App) {
    cx.set_menus(build_menus());
}

pub(super) fn valid_shortcut(key: &str) -> bool {
    !key.trim().is_empty()
        && key
            .split_whitespace()
            .all(|part| parse_keystroke(part).is_ok())
}

pub(super) fn parse_keystroke(part: &str) -> Result<Keystroke, gpui::InvalidKeystrokeError> {
    Keystroke::parse_with_os(part, gpui::OperatingSystem::Mac)
}

/// [`KeyBinding::new`] for a key that is not a literal, such as a user's
/// override. The key has already passed [`valid_shortcut`].
fn key_binding(key: &str, action: impl gpui::Action, ctx: Option<&str>, cx: &App) -> KeyBinding {
    let context = ctx.map(|ctx| {
        gpui::KeyBindingContextPredicate::parse(ctx)
            .expect("valid context")
            .into()
    });
    KeyBinding::load(key, Box::new(action), context, false, None, cx).expect("valid shortcut")
}

/// Keys the component library binds in every text field but the app does not
/// offer there. `⌘⇧F` and `⌘⌥↑`/`⌘⌥↓` would hide the app's own shortcuts, and
/// the rest edit or add carets in ways its editors do not support.
const DROPPED_INPUT_KEYS: &[&str] = &[
    "cmd-shift-f",
    "cmd-alt-up",
    "cmd-alt-down",
    "ctrl-alt-up",
    "ctrl-alt-down",
    "ctrl-b",
    "ctrl-f",
    "ctrl-h",
    "ctrl-k",
    "ctrl-backspace",
    "shift-backspace",
    "shift-delete",
];

/// The component library's bindings without [`DROPPED_INPUT_KEYS`], which
/// also leave the keymap. Runs before the app binds anything.
fn component_bindings(cx: &mut App) -> Vec<KeyBinding> {
    let input = gpui::KeyBindingContextPredicate::parse("Input").expect("valid context");
    let dropped: Vec<Keystroke> = DROPPED_INPUT_KEYS
        .iter()
        .map(|key| parse_keystroke(key).expect("valid key"))
        .collect();
    let kept: Vec<KeyBinding> = cx
        .key_bindings()
        .borrow()
        .bindings()
        .filter(|binding| {
            let in_input = binding.predicate().is_some_and(|ctx| *ctx == input);
            let [key] = binding.keystrokes() else {
                return true;
            };
            !(in_input && dropped.contains(key.inner()))
        })
        .cloned()
        .collect();
    cx.clear_key_bindings();
    cx.bind_keys(kept.iter().cloned());
    kept
}

/// The shared Explorer shortcut-table row that carries a promoted command's
/// binding.
fn explorer_table_action(command: &Command) -> Option<&'static str> {
    match command {
        Command::NewFolder => Some("New Folder"),
        Command::PasteFiles => Some("Paste"),
        Command::QuickLook => Some("Quick Look"),
        Command::RenameFile => Some("Rename"),
        Command::CopyFiles => Some("Copy"),
        Command::CutFiles => Some("Cut"),
        Command::DirectoryBack => Some("Go Back"),
        Command::DirectoryForward => Some("Go Forward"),
        Command::DirectoryUp => Some("Open Enclosing Folder"),
        _ => None,
    }
}

/// Resolve the command's live shortcut against the window's keymap (custom
/// Settings overrides included), formatted for display. Returns `None` when
/// the command has no binding.
pub(super) fn resolved_shortcut(command: Command, w: &Window) -> Option<String> {
    let action = Run { command };
    // Explorer-surface keys live in the shared table, not the keymap.
    if let Some(action) = explorer_table_action(&command) {
        return crate::shortcuts_sheet::explorer_shortcut_glyph(action);
    }
    let context = label_context(&command)
        .and_then(|name| KeyContext::parse(name).ok())
        .map(|ctx| w.highest_precedence_binding_for_action_in_context(&action, ctx));
    let binding = context.unwrap_or_else(|| w.highest_precedence_binding_for_action(&action))?;
    let shortcut = binding
        .keystrokes()
        .iter()
        .map(|key| {
            let stroke = key.as_keystroke();
            let formatted = Kbd::format(stroke);
            if stroke.modifiers.function {
                format!("Fn {formatted}")
            } else {
                formatted
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    Some(shortcut)
}

pub(super) fn shortcut_label(label: &str, command: Command, w: &Window) -> String {
    match resolved_shortcut(command, w) {
        Some(shortcut) => format!("{label} {shortcut}"),
        None => label.to_owned(),
    }
}

/// Tooltip text for a chrome control backed by `command`: the shared
/// `"Action (shortcut)"` format with the shortcut resolved live from the
/// window's keymap, so Settings overrides show automatically.
pub(super) fn tooltip_text(action: &str, command: Command, w: &Window) -> String {
    crate::tooltip::format_tooltip(action, resolved_shortcut(command, w).as_deref())
}
impl Workspace {
    pub(super) fn on_run(&mut self, action: &Run, w: &mut Window, cx: &mut Context<Self>) {
        self.run(action.command, w, cx);
    }
    pub(super) fn on_run_explicit(
        &mut self,
        action: &RunExplicit,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_with_targets(action.command, Some(action.targets.clone()), w, cx);
    }
    /// #414: ⌘A onto the active archive listing's multi-selection, mirroring
    /// [`Self::audio_edit_verb`]. True when the listing consumed the verb;
    /// a focused element elsewhere keeps its ordinary select-all dispatch,
    /// and non-listing tabs fall through to the editor verbs.
    fn archive_select_all_verb(&mut self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(view) = self.archive_listing_active(cx) else {
            return false;
        };
        // The listing surface itself owns ⌘A — it renders no inputs, so
        // only a stale focus on one of the view's own text inputs falls
        // back to the ordinary select-all dispatch.
        let inputs = view.read(cx).archive_input_focuses(cx);
        if w.focused(cx)
            .is_some_and(|focused| inputs.contains(&focused))
        {
            return false;
        }
        view.update(cx, |listing, _| listing.archive_select_all());
        cx.notify();
        true
    }

    /// #371: map a standard Edit verb onto the focused audio viewer's edit
    /// buffer. Some audio command when the active tab is an `AudioView` in
    /// Edit mode and focus does not live elsewhere — an inline tag input or
    /// any other surface keeps its standard text-editing dispatch
    /// (⌘Z/⌘⇧Z/⌘X/⌘C/⌘V/⌘A); otherwise `None`.
    fn audio_edit_verb(&self, cmd: Command, w: &Window, cx: &App) -> Option<AudioCommand> {
        let view = match self.views.get(&self.state.current()) {
            Some(crate::tab_view::TabView::Audio(audio)) => audio,
            _ => return None,
        };
        let audio = view.read(cx);
        if !audio.is_editing() {
            return None;
        }
        // The audio-viewer && !Input isolation: route only when the audio
        // surface owns focus or nothing does; a focused tag input (or any
        // other focused element) falls through to the ordinary editor verbs.
        if let Some(focused) = w.focused(cx)
            && focused != gpui::Focusable::focus_handle(audio, cx)
        {
            return None;
        }
        match cmd {
            Command::Undo => Some(AudioCommand::Undo),
            Command::Redo => Some(AudioCommand::Redo),
            Command::Cut => Some(AudioCommand::Cut),
            Command::Copy => Some(AudioCommand::Copy),
            Command::Paste => Some(AudioCommand::Paste),
            Command::SelectAll => Some(AudioCommand::SelectAll),
            _ => None,
        }
    }

    /// #438: map the global ⌘Z/⌘⇧Z onto the active PDF viewer's page-edit
    /// session, mirroring [`Self::audio_edit_verb`]. Only while page
    /// history exists in the mapped direction and the PDF surface owns
    /// focus — a focused HUD or find input keeps its ordinary text-editing
    /// dispatch, and a PDF without history falls through unchanged.
    fn pdf_edit_verb(
        &self,
        cmd: Command,
        w: &Window,
        cx: &App,
    ) -> Option<crate::viewer_commands::PdfCommand> {
        use crate::viewer_commands::PdfCommand;
        let view = match self.views.get(&self.state.current()) {
            Some(crate::tab_view::TabView::Pdf(pdf)) => pdf,
            _ => return None,
        };
        let pdf = view.read(cx);
        let mapped = match cmd {
            Command::Undo if pdf.can_undo() => Some(PdfCommand::Undo),
            Command::Redo if pdf.can_redo() => Some(PdfCommand::Redo),
            _ => None,
        }?;
        if let Some(focused) = w.focused(cx)
            && focused != gpui::Focusable::focus_handle(pdf, cx)
        {
            return None;
        }
        Some(mapped)
    }

    /// Map the global ⌘Z/⌘⇧Z onto the active sheet's edit history (#527,
    /// #529) while the grid owns focus; the cell editor and the find,
    /// filter and go-to fields keep their own text undo.
    fn sheet_edit_verb(
        &self,
        cmd: Command,
        w: &Window,
        cx: &App,
    ) -> Option<crate::viewer_commands::SheetCommand> {
        use crate::viewer_commands::SheetCommand;
        let sheet = self.views.get(&self.state.current())?.as_sheet()?.read(cx);
        let mapped = match cmd {
            Command::Undo if sheet.can_undo() => SheetCommand::Undo,
            Command::Redo if sheet.can_redo() => SheetCommand::Redo,
            _ => return None,
        };
        if let Some(focused) = w.focused(cx)
            && focused != gpui::Focusable::focus_handle(sheet, cx)
        {
            return None;
        }
        Some(mapped)
    }

    /// Map ⌘Z/⌘⇧Z from the menu and palette onto the document draft's own
    /// history (#534) while its editor holds focus or nothing does.
    fn doc_edit_verb(
        &self,
        cmd: Command,
        w: &Window,
        cx: &App,
    ) -> Option<crate::viewer_commands::DocCommand> {
        use crate::viewer_commands::DocCommand;
        let mapped = match cmd {
            Command::Undo => DocCommand::Undo,
            Command::Redo => DocCommand::Redo,
            _ => return None,
        };
        let crate::tab_view::TabView::Doc(view) = self.views.get(&self.state.current())? else {
            return None;
        };
        let editor = view.read(cx).edit_focus(cx)?;
        w.focused(cx)
            .is_none_or(|focused| focused == editor)
            .then_some(mapped)
    }

    /// #447: map the global ⌘Z/⌘⇧Z onto the active image tab's edit
    /// session, mirroring [`Self::pdf_edit_verb`]. Only while edit history
    /// exists in the mapped direction and the image surface owns focus — a
    /// focused resize or SVG input keeps its ordinary text-editing
    /// dispatch, and an image without history falls through unchanged.
    fn image_edit_verb(
        &self,
        cmd: Command,
        w: &Window,
        cx: &App,
    ) -> Option<crate::viewer_commands::ImageViewCommand> {
        use crate::viewer_commands::ImageViewCommand;
        let view = match self.views.get(&self.state.current()) {
            Some(crate::tab_view::TabView::Image(view)) => view,
            _ => return None,
        };
        let image = view.read(cx);
        let mapped = match cmd {
            Command::Undo if image.can_undo() => ImageViewCommand::Undo,
            Command::Redo if image.can_redo() => ImageViewCommand::Redo,
            // Live Text owns ⌘C and ⌘A while its overlay shows (#452).
            Command::Copy if image.live_text_selection().is_some() => ImageViewCommand::CopyText,
            Command::SelectAll if image.live_text_active() => ImageViewCommand::SelectAllText,
            _ => return None,
        };
        if let Some(focused) = w.focused(cx)
            && focused != gpui::Focusable::focus_handle(image, cx)
        {
            return None;
        }
        Some(mapped)
    }

    pub(super) fn run(&mut self, cmd: Command, w: &mut Window, cx: &mut Context<Self>) {
        self.run_with_targets(cmd, None, w, cx)
    }
    /// The single command funnel. `explicit` carries a context menu's own
    /// target resolution (`RunExplicit`): every arm still gates, formats,
    /// reports and records MRU identically to the shortcut and palette
    /// sources — only the target derivation is skipped (#306/#321).
    pub(super) fn run_with_targets(
        &mut self,
        cmd: Command,
        explicit: Option<Vec<PathBuf>>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .views
            .get(&self.state.current())
            .is_some_and(|v| v.is_large())
            && crate::command_registry::requires_loaded_view(&cmd)
        {
            self.report_toast("This file is open read-only", cx);
            return;
        }
        // Zero-allocation MRU lookup against the static command registry.
        if let Some(name) = palette_label(&cmd) {
            self.command_mru.record(name);
        }
        // #462: while the slideshow is up, any command that is not one of
        // its own verbs leaves it first — layout, full-screen state and
        // focus restore before the command runs against the real window.
        // The palette overlays the show instead of ending it.
        if self.slideshow.active()
            && !matches!(
                cmd,
                Command::Slideshow(_) | Command::Palette | Command::Quit
            )
        {
            self.stop_slideshow(w, cx);
        }
        match cmd {
            Command::Activate(id) => self.activate(id, w, cx),
            Command::Line(line) => {
                if let Some(input) = self
                    .views
                    .get(&self.state.current())
                    .and_then(|v| v.as_editor())
                {
                    input.update(cx, |input, cx| {
                        input.set_cursor_position(
                            gpui_component::input::Position::new(line - 1, 0),
                            w,
                            cx,
                        )
                    });
                }
            }
            Command::File(index) => {
                let picked = if let Some(Overlay::Palette { files, .. }) = &self.overlay {
                    files.get(index).cloned()
                } else {
                    None
                };
                if let Some(path) = picked {
                    // A folder pick opens the directory tab through the
                    // explorer's folder-open semantics — it must not grow
                    // the Explorer root list the way open_paths does.
                    if path.is_dir() {
                        self.navigate_explorer(path, w, cx);
                    } else {
                        self.open_paths(vec![path], w, cx);
                    }
                }
            }
            Command::MoveTab => self.open_palette_with("move to pane ", w, cx),
            Command::MoveTo(pane) => {
                if self.state.layout().panes().iter().any(|p| p.id == pane)
                    && pane != self.state.active()
                {
                    self.state.move_tab_to_pane(self.state.current(), pane);
                    self.sort_pins();
                    self.changed(cx);
                }
            }
            Command::NewWindow => open_window(None, vec![], cx).detach(),
            // Closing the window deletes clean sessions. Quit instead lets each
            // workspace persist its layout through its on_app_quit callback.
            // #620: guard against quitting silently while background jobs run.
            Command::Quit => self.request_quit(w, cx),
            Command::SaveAs => self.save(self.state.current(), true, false, w, cx),
            Command::FolderManifest(json) => {
                let Some(files) = self
                    .views
                    .get(&self.state.current())
                    .and_then(|v| v.as_directory())
                else {
                    return;
                };
                let files = files.read(cx);
                let Some(dir) = files.directory() else { return };
                let paths = files.selectable_snapshot();
                self.export_snapshot(
                    dir,
                    if json { "listing.json" } else { "listing.csv" },
                    move || omni_core::export::manifest(&paths, json),
                    w,
                    cx,
                );
            }
            Command::TerminalExport(markdown) => {
                let Some(view) = self
                    .views
                    .get(&self.state.current())
                    .and_then(|v| v.as_terminal())
                else {
                    return;
                };
                let Some(text) = view.read(cx).selected_output() else {
                    self.report_toast("Select terminal output first", cx);
                    return;
                };
                self.export_snapshot(
                    view.read(cx).cwd(),
                    if markdown { "output.md" } else { "output.txt" },
                    move || {
                        if markdown {
                            omni_core::export::Export::Markdown.convert("text", &text)
                        } else {
                            Ok(text.into_bytes())
                        }
                    },
                    w,
                    cx,
                );
            }
            Command::ReadingView | Command::CompareSaved => {
                self.show_reading(cmd == Command::CompareSaved, w, cx)
            }
            Command::ExtractArchive | Command::ExtractHere => {
                self.extract_archive(cmd == Command::ExtractHere, w, cx);
            }
            Command::ExtractSelected | Command::ExtractSelectedHere => {
                self.extract_selected_archive(cmd == Command::ExtractSelectedHere, w, cx);
            }
            Command::UnlockArchive => self.offer_password_sheet(w, cx),
            Command::ConvertArchive => {
                self.open_convert_sheet(omni_core::convert::OperationKind::Convert, w, cx);
            }
            Command::CloseReading => {
                self.readings.remove(&self.state.current());
                cx.notify();
            }
            Command::Export(target) => {
                let Some(active) = self.state.tab(self.state.current()) else {
                    return;
                };
                let Resource::Editor(doc) = active.resource else {
                    return;
                };
                let (language, pathed) = self.json_gate_languages(doc);
                let source = self.state.docs()[&doc].path.clone();
                if !command_applies(
                    Some(active),
                    Some(&language),
                    Some(&pathed),
                    source.as_deref(),
                    false,
                    &[],
                    &cmd,
                ) {
                    return;
                }
                let Some(snapshot) = self.editor_text(doc) else {
                    return;
                };
                let ext = source
                    .as_ref()
                    .and_then(|p| p.extension()?.to_str())
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                let name = source
                    .as_ref()
                    .and_then(|p| p.file_stem()?.to_str())
                    .unwrap_or("Untitled");
                let suggested = format!("{name}-export.{}", target.extension(&ext));
                let directory = source
                    .as_ref()
                    .and_then(|p| p.parent())
                    .map(|p| p.to_owned())
                    .unwrap_or_else(crate::home);
                self.export_snapshot(
                    directory,
                    &suggested,
                    move || target.convert(&ext, &snapshot),
                    w,
                    cx,
                );
            }
            Command::NewTab => {
                let resource = self.scratch();
                self.add(resource, false, w, cx);
            }
            Command::NextTab | Command::PreviousTab => {
                let forward = cmd == Command::NextTab;
                if self.state.cycle_tab(forward).is_some() {
                    self.focus_current(w, cx);
                    self.changed(cx);
                }
            }
            Command::Terminal => self.add(Resource::Terminal(self.cwd(cx)), false, w, cx),
            Command::RunPythonScript => {
                let current = self.state.current();
                let tab = self.state.tab(current);
                if !crate::command_registry::command_applies(
                    tab,
                    None,
                    None,
                    self.path(current).map(|p| p.as_path()),
                    false,
                    &[],
                    &cmd,
                ) {
                    return;
                }
                let Some(path) = self.path(current) else {
                    return;
                };
                let path = path.clone();
                if self.dirty(current, cx) {
                    // Dirty buffer: the on-disk file and the buffer may
                    // differ, so the run target is ambiguous until the user
                    // chooses. Nothing is written except by Save and Run.
                    let options = ["Save and Run", "Run Saved Version", "Cancel"];
                    let answer = w.prompt(
                        PromptLevel::Warning,
                        "Run with unsaved changes?",
                        Some(&path.to_string_lossy()),
                        &options,
                        cx,
                    );
                    cx.spawn_in(w, async move |weak, cx| {
                        let Ok(choice) = answer.await else { return };
                        let Some(action) = run_choice_action(choice) else {
                            return;
                        };
                        let _ = weak.update_in(cx, |this, w, cx| {
                            // The tab may have closed while the prompt was up.
                            if this.state.tab(current).is_none() {
                                return;
                            }
                            if action == RunAction::SaveAndRun {
                                this.save(current, false, false, w, cx);
                            }
                            this.run_python_now(path, w, cx);
                        });
                    })
                    .detach();
                } else {
                    self.run_python_now(path.clone(), w, cx);
                }
            }
            Command::Browser => self.add(Resource::Browser(String::new()), false, w, cx),
            Command::SplitRight => self.split(true, false, None, w, cx),
            Command::SplitDown => self.split(false, false, None, w, cx),
            Command::SplitLeft => self.split(true, true, None, w, cx),
            Command::SplitUp => self.split(false, true, None, w, cx),
            Command::FocusPaneLeft => self.focus_directional(Direction::Left, w, cx),
            Command::FocusPaneRight => self.focus_directional(Direction::Right, w, cx),
            Command::FocusPaneUp => self.focus_directional(Direction::Up, w, cx),
            Command::FocusPaneDown => self.focus_directional(Direction::Down, w, cx),
            Command::FocusNextPane => self.focus_cyclic(true, w, cx),
            Command::FocusPreviousPane => self.focus_cyclic(false, w, cx),
            Command::JumpToTab(position) => {
                if self.state.jump_to_tab(position).is_some() {
                    self.focus_current(w, cx);
                    self.changed(cx);
                }
            }
            Command::JumpToLastTab => {
                if self.state.jump_to_tab(9).is_some() {
                    self.focus_current(w, cx);
                    self.changed(cx);
                }
            }
            Command::ReopenClosedTab => self.reopen_closed(w, cx),
            Command::SortLines => self.apply_transform(
                "Lines sorted",
                |text, range| Ok(omni_core::transforms::sort_lines(text, range)),
                w,
                cx,
            ),
            Command::DeduplicateLines => self.apply_transform(
                "Duplicates removed",
                |text, range| Ok(omni_core::transforms::deduplicate_lines(text, range)),
                w,
                cx,
            ),
            Command::TrimTrailingWhitespace => self.apply_transform(
                "Trailing whitespace trimmed",
                |text, range| Ok(omni_core::transforms::trim_trailing_whitespace(text, range)),
                w,
                cx,
            ),
            Command::Base64Encode => self.apply_transform(
                "Base64 encoded",
                |text, range| Ok(omni_core::transforms::base64_encode(text, range)),
                w,
                cx,
            ),
            Command::Base64Decode => self.apply_transform(
                "Base64 decoded",
                omni_core::transforms::base64_decode,
                w,
                cx,
            ),
            Command::UrlEncode => self.apply_transform(
                "URL encoded",
                |text, range| Ok(omni_core::transforms::url_encode(text, range)),
                w,
                cx,
            ),
            Command::UrlDecode => {
                self.apply_transform("URL decoded", omni_core::transforms::url_decode, w, cx)
            }
            Command::ConvertTimestamp => self.apply_transform(
                "Timestamp converted",
                omni_core::transforms::convert_timestamp,
                w,
                cx,
            ),
            Command::SwapPanes => {
                // Whole sibling subtrees exchange; the pane keeps its
                // active tab, so focus rides along. No sibling → silent.
                // Zen releases to show the swapped layout,
                // mirroring how splitting behaves.
                if self.state.swap_active_sibling() {
                    self.exit_zen();
                    self.changed(cx);
                }
            }
            Command::EqualizeSplits => {
                // Leaf-count-weighted ratios; nothing to balance in a
                // single-pane window. An already-tidy layout persists
                // nothing.
                if self.state.equalize_splits() {
                    self.changed(cx);
                }
            }
            Command::Close => self.close(self.state.current(), w, cx),
            // #288 per-tab context-menu payloads: act on the baked-in target
            // tab, never on (and never changing) the pane's selection.
            Command::PinTab(id) => {
                if self.state.tab(id).is_some() {
                    self.state.toggle_pin(id);
                    self.sort_pins();
                    self.changed(cx);
                }
            }
            Command::RenameTab(id) => {
                if let Some(path) = self.path(id).cloned() {
                    self.start_inline_rename(crate::RenameTarget::Tab(id), path, w, cx);
                }
            }
            Command::CloseTab(id) => self.close(id, w, cx),
            Command::CloseOtherTabs => self.run(Command::CloseOthers(self.state.current()), w, cx),
            Command::CloseTabsRight => {
                self.run(Command::CloseTabsToRight(self.state.current()), w, cx)
            }
            // #215: promote a preview tab to permanent in place. The
            // GPUI-free `promote_preview` seam no-ops on permanent and
            // pinned tabs, so only a real promotion marks the session
            // changed and persists.
            Command::PromoteTab(id) => {
                if self.state.promote_preview(id) {
                    self.changed(cx);
                }
            }
            Command::CloseOthers(clicked) | Command::CloseTabsToRight(clicked) => {
                let pane_tabs: Vec<Id> = match self
                    .state
                    .layout()
                    .panes()
                    .iter()
                    .find(|pane| pane.tabs.contains(&clicked))
                {
                    Some(pane) => pane.tabs.clone(),
                    None => return,
                };
                let targets = match cmd {
                    Command::CloseOthers(_) => {
                        crate::tab_menu::close_others_targets(&pane_tabs, clicked, |id| {
                            self.state.tabs()[&id].pinned
                        })
                    }
                    _ => crate::tab_menu::close_right_targets(&pane_tabs, clicked, |id| {
                        self.state.tabs()[&id].pinned
                    }),
                };
                // Each close runs through the ordinary protected path, but
                // serially: clean targets close immediately and each
                // dirty/busy target waits for the previous prompt's answer
                // (`Workspace::close_many`), because two AppKit sheets on
                // one window back-to-back raise an exception or lose the
                // second prompt.
                self.close_many(targets, w, cx);
            }
            Command::Save => self.save(self.state.current(), false, false, w, cx),
            // OS-integrated Edit verbs: with an audio tab in Edit mode focused
            // (outside inline tag inputs), they act on the audio edit buffer
            // through the unified AudioCommand registry (#371); otherwise they
            // forward to the focused element so the standard editor edit
            // actions handle them exactly as their keyboard shortcuts do
            // (no-op when nothing editable is focused).
            Command::Undo
            | Command::Redo
            | Command::Cut
            | Command::Copy
            | Command::Paste
            | Command::SelectAll => {
                if cmd == Command::SelectAll && self.archive_select_all_verb(w, cx) {
                    // #414: an archive listing's multi-selection owns ⌘A.
                } else if let Some(audio_cmd) = self.audio_edit_verb(cmd, w, cx) {
                    self.run(Command::Viewer(ViewerCommand::Audio(audio_cmd)), w, cx);
                } else if let Some(pdf_cmd) = self.pdf_edit_verb(cmd, w, cx) {
                    self.run(Command::Viewer(ViewerCommand::Pdf(pdf_cmd)), w, cx);
                } else if let Some(sheet_cmd) = self.sheet_edit_verb(cmd, w, cx) {
                    self.run(Command::Viewer(ViewerCommand::Sheet(sheet_cmd)), w, cx);
                } else if let Some(doc_cmd) = self.doc_edit_verb(cmd, w, cx) {
                    self.run(Command::Viewer(ViewerCommand::Doc(doc_cmd)), w, cx);
                } else if let Some(image_cmd) = self.image_edit_verb(cmd, w, cx) {
                    self.run(Command::Viewer(ViewerCommand::Image(image_cmd)), w, cx);
                } else {
                    match cmd {
                        Command::Undo => {
                            w.dispatch_action(Box::new(gpui_component::input::Undo), cx)
                        }
                        Command::Redo => {
                            w.dispatch_action(Box::new(gpui_component::input::Redo), cx)
                        }
                        Command::Cut => w.dispatch_action(Box::new(gpui_component::input::Cut), cx),
                        Command::Copy => {
                            w.dispatch_action(Box::new(gpui_component::input::Copy), cx)
                        }
                        Command::Paste => {
                            w.dispatch_action(Box::new(gpui_component::input::Paste), cx)
                        }
                        _ => w.dispatch_action(Box::new(gpui_component::input::SelectAll), cx),
                    }
                }
            }
            Command::Pin => {
                self.state.toggle_pin(self.state.current());
                self.sort_pins();
                self.changed(cx);
            }
            Command::Slideshow(command) => {
                self.run_slideshow(command, w, cx);
            }
            Command::ZoomAll(kind) => self.zoom_all(kind, w, cx),
            Command::CancelCurrentJob => self.jobs.update(cx, |jobs, cx| jobs.cancel_current(cx)),
            Command::CancelAllJobs => self.jobs.update(cx, |jobs, cx| jobs.cancel_all(cx)),
            Command::ShowJobs => self.open_jobs_popover(w, cx),
            Command::RetryLastFailedJob => {
                self.jobs.update(cx, |jobs, cx| {
                    jobs.retry_last_failed(cx);
                });
            }
            Command::ClearCompletedJobs => {
                self.jobs.update(cx, |jobs, cx| jobs.clear_completed(cx));
            }
            Command::ExportWebPdf(_) => self.open_web_pdf_sheet(w, cx),
            Command::CapturePage => self.open_capture_sheet(w, cx),
            Command::CaptureWebsite => self.open_website_capture_sheet(w, cx),
            Command::Convert => {
                self.open_convert_sheet(omni_core::convert::OperationKind::Convert, w, cx);
            }
            Command::Optimize => {
                self.open_convert_sheet(omni_core::convert::OperationKind::Optimize, w, cx);
            }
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
            | Command::ExportSlidesImages => {
                self.open_vector_sheet(cmd, w, cx);
            }
            Command::BatchConvert | Command::BatchOptimize | Command::CompressSelectedPdfs => {
                let operation = if cmd == Command::BatchConvert {
                    omni_core::convert::OperationKind::Convert
                } else {
                    omni_core::convert::OperationKind::Optimize
                };
                let paths = explicit.unwrap_or_else(|| self.multi_selection(cx));
                self.open_batch_sheet(operation, paths, w, cx);
            }
            Command::WatermarkImage => {
                let operation = omni_core::convert::OperationKind::Watermark;
                let paths = explicit.unwrap_or_else(|| self.multi_selection(cx));
                if paths.is_empty() {
                    self.open_convert_sheet(operation, w, cx);
                } else {
                    self.open_batch_sheet(operation, paths, w, cx);
                }
            }
            Command::GenerateThumbnail | Command::CreateContactSheet => {
                let operation = if cmd == Command::GenerateThumbnail {
                    omni_core::convert::OperationKind::Thumbnail
                } else {
                    omni_core::convert::OperationKind::ContactSheet
                };
                self.open_still_sheet(operation, explicit, w, cx);
            }
            Command::MergeAudio => self.open_merge_sheet(explicit, w, cx),
            Command::CombineImagesToPdf => {
                let paths = explicit.unwrap_or_else(|| self.multi_selection(cx));
                self.open_images_pdf_sheet(paths, w, cx);
            }
            Command::BatesNumberPdfs => {
                let paths = explicit.unwrap_or_else(|| self.multi_selection(cx));
                self.number_pdfs(paths, w, cx);
            }
            Command::RunPdfPipeline => self.open_pdf_pipeline(explicit, w, cx),
            Command::ComparePdfs => {
                let paths = explicit.unwrap_or_else(|| self.multi_selection(cx));
                self.compare_pdfs(paths, w, cx);
            }
            Command::MergeSelectedPdfs => {
                let paths = explicit.unwrap_or_else(|| self.multi_selection(cx));
                self.merge_pdfs(paths, w, cx);
            }
            Command::MergeSheets => {
                let paths = explicit.unwrap_or_else(|| self.multi_selection(cx));
                self.merge_sheets(paths, w, cx);
            }
            Command::EditAudioMetadata => self.open_audio_tag_sheet(explicit, w, cx),
            Command::CreateArchive => self.open_archive_sheet(explicit, w, cx),
            Command::ExportMetadata => self.export_metadata(explicit, w, cx),
            Command::EditMetadata => self.open_metadata_sheet(explicit, w, cx),
            Command::RepairPdf => self.repair_pdf(explicit, w, cx),
            Command::PdfConvert(kind) => self.open_pdf_convert(kind, w, cx),
            Command::ExportSelectionMetadata(json) => {
                self.export_selection_metadata(json, explicit, w, cx)
            }
            Command::RunPreset(key) => self.run_preset(key, w, cx),
            Command::RunPipeline(key) => self.run_pipeline(key, w, cx),
            Command::Zen => {
                self.state.toggle_zen(&mut self.zen);
                self.ensure_visible(w, cx);
                self.changed(cx);
            }
            Command::ToggleHiddenFiles => {
                // #354: flip the single saved preference through the shared
                // write-before-publish path. `update_preferences` writes
                // settings.toml first and only publishes the global on
                // success, so a failed write leaves the in-memory preference
                // and every open file surface untouched; on success the
                // per-window preferences observers live-sync every Files
                // surface in every open window.
                let mut settings = cx.global::<Preferences>().0.clone();
                settings.show_hidden_files = !settings.show_hidden_files;
                self.update_preferences(settings, cx);
            }
            Command::ToggleWordWrap => {
                // Write-before-publish, as for Toggle Hidden Files: the
                // preferences observers re-wrap editors in every window.
                let mut settings = cx.global::<Preferences>().0.clone();
                settings.wrap = !settings.wrap;
                self.update_preferences(settings, cx);
            }
            Command::Explorer => {
                // #227: toggling is a focus hand-off, from every entry point
                // (shortcut, title-strip button, palette, pane context menu).
                let opening = !self.state.explorer();
                self.state.toggle_explorer();
                if opening {
                    w.focus(&self.explorer_focus(cx), cx);
                } else {
                    self.focus_current(w, cx);
                }
                self.changed(cx);
            }
            Command::FocusExplorer => {
                // #227: reveal when hidden, focus without collapsing when visible.
                if !self.state.explorer() {
                    self.state.set_explorer(true);
                }
                w.focus(&self.explorer_focus(cx), cx);
                self.changed(cx);
            }
            Command::Inspector => {
                self.state.toggle_inspector();
                self.changed(cx);
            }
            Command::CloseFindRoots => {
                if matches!(self.overlay, Some(Overlay::FindRoots { .. })) {
                    self.dismiss_overlay();
                    self.focus_current(w, cx);
                    cx.stop_propagation();
                    cx.notify();
                }
            }
            Command::DeleteFile => {
                // #513: Inspector quick-actions row dispatches with the
                // inspected target explicitly so it never falls back to the
                // Explorer selection or active tab. Keeps the confirmation
                // prompt and undo affordance; nothing is deleted without it.
                if let Some(paths) = explicit {
                    let Some(path) = paths
                        .into_iter()
                        .next()
                        .filter(|p| std::fs::symlink_metadata(p).is_ok())
                        .filter(|p| !self.explorer.read(cx).is_fixed(p))
                    else {
                        return;
                    };
                    let Some((title, body)) =
                        crate::files::delete_confirmation(std::slice::from_ref(&path))
                    else {
                        return;
                    };
                    let explorer = self.explorer.clone();
                    self.confirm(
                        title,
                        body,
                        "Move to Trash",
                        "Cancel",
                        move |_, _, cx| {
                            explorer.update(cx, |files, cx| files.trash(path.clone(), cx));
                        },
                        w,
                        cx,
                    );
                    return;
                }
                // If a directory tab's Files view holds focus, delete its selection;
                // otherwise fall back to the sidebar explorer (palette path).
                // The same resolution feeds the palette gate (#306).
                let target_files = self.selection_files(w, cx);
                let Some(files) = target_files.clone() else {
                    return;
                };
                let paths = files.read(cx).selected_paths();
                let Some(primary) = paths.first().cloned() else {
                    return;
                };
                // Fixed rows refuse before any confirmation is offered.
                if paths.iter().any(|p| files.read(cx).is_fixed(p)) {
                    return;
                }
                // Single-item policy: move to Trash immediately, no modal;
                // the Files surface emits `Trashed` and the shell pushes the
                // clickable Undo pill.
                if paths.len() == 1 {
                    files.update(cx, |files, cx| files.trash(primary, cx));
                    return;
                }
                // #333: N items show one confirmation naming the count, then
                // execute as one compound undoable Explorer operation. Open
                // tabs and unsaved editor drafts are untouched.
                let Some((title, body)) = crate::files::delete_confirmation(&paths) else {
                    return;
                };
                self.confirm(
                    title,
                    body,
                    "Move to Trash",
                    "Cancel",
                    move |_, _, cx| {
                        if let Some(files) = target_files.clone() {
                            files.update(cx, |files, cx| files.trash_many(paths.clone(), cx));
                        }
                    },
                    w,
                    cx,
                );
            }
            Command::NewFile | Command::NewFolder | Command::PasteFiles => {
                let Some(files) = self.files_surface(w, cx) else {
                    return;
                };
                files.update(cx, |files, cx| {
                    let folder = files.current_folder();
                    files.run_verb(cmd, folder, w, cx)
                });
            }
            Command::QuickLook if explicit.is_some() => {
                if let Some(path) = explicit
                    .unwrap_or_default()
                    .into_iter()
                    .next()
                    .filter(|p| std::fs::symlink_metadata(p).is_ok())
                {
                    crate::files::quick_look_path(path, cx);
                }
            }
            Command::QuickLook
            | Command::RenameFile
            | Command::MoveToFolder
            | Command::CopyFiles
            | Command::CutFiles
            | Command::TerminalHere => {
                let Some(files) = self.selection_files(w, cx) else {
                    return;
                };
                files.update(cx, |files, cx| {
                    let Some(path) = files.selected_paths().first().cloned() else {
                        return;
                    };
                    if files.selection_allows(&cmd) {
                        files.run_verb(cmd, path, w, cx)
                    }
                });
            }
            Command::DirectoryBack | Command::DirectoryForward | Command::DirectoryUp => {
                let Some(files) = self
                    .views
                    .get(&self.state.current())
                    .and_then(|v| v.as_directory())
                    .cloned()
                else {
                    return;
                };
                files.update(cx, |files, cx| {
                    if let Some((step, folder)) = files.history_step(&cmd).zip(files.directory()) {
                        files.command(step, folder, w, cx)
                    }
                });
            }
            Command::Duplicate => {
                // Mirrors DeleteFile: a focused directory tab's Files view
                // owns the command; otherwise the visible sidebar Explorer's
                // selection duplicates (#294). The same resolution feeds the
                // palette gate (#306).
                let target_files = self.selection_files(w, cx);
                let Some(files) = target_files else {
                    return;
                };
                let paths = files.read(cx).selected_paths();
                let Some(path) = paths.first().cloned() else {
                    return;
                };
                // #333: the whole selection duplicates as one compound
                // undoable operation; a single item keeps the #294 path.
                files.update(cx, |files, cx| {
                    if paths.len() > 1 {
                        files.duplicate_many(paths, cx)
                    } else {
                        files.duplicate(path, cx)
                    }
                });
            }
            Command::GetInfo => {
                // Mirrors Duplicate: a focused directory tab's Files view
                // owns the command; otherwise the visible sidebar Explorer's
                // selection (#309). The Inspector opens if closed and the
                // ephemeral inspected-path override binds its metadata to
                // the selection without opening a tab. The same resolution
                // feeds the palette gate (#306).
                let target_files = self.selection_files(w, cx);
                let Some(files) = target_files else {
                    return;
                };
                let paths = files.read(cx).selected_paths();
                if !self.state.inspector() {
                    self.state.set_inspector(true);
                }
                // #331: a multi-selection binds the whole set through the
                // multi-item summary override; a single item keeps the
                // #309 path override.
                if paths.len() >= 2 {
                    self.inspected.clear();
                    self.inspected_multi = Some(paths);
                } else {
                    self.inspected_multi = None;
                    if let Some(path) = paths.first() {
                        self.inspected.bind(path.to_path_buf());
                    } else {
                        self.inspected.clear();
                    }
                }
                self.changed(cx);
            }
            Command::CopyPath | Command::CopyPosixPath => {
                let posix = cmd == Command::CopyPosixPath;
                // An explicit menu dispatch resolves exactly what the menu
                // displayed; every other source resolves from live focus.
                let targets = explicit.unwrap_or_else(|| self.resolve_copy_targets(w, cx));
                if targets.is_empty() {
                    return;
                }
                let strs: Vec<String> = targets
                    .iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect();
                let refs: Vec<&str> = strs.iter().map(String::as_str).collect();
                let formatted = if posix {
                    omni_core::copy_path::format_posix_paths(&refs)
                } else {
                    omni_core::copy_path::format_paths(&refs)
                };
                let Some(text) = formatted else {
                    return;
                };
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                self.report_toast(omni_core::copy_path::copy_toast_message(targets.len()), cx);
            }
            Command::CopyName => {
                // #307: same target resolution as Copy Path, names only.
                let targets = explicit.unwrap_or_else(|| self.resolve_copy_targets(w, cx));
                let Some(text) = omni_core::copy_name::format_names(&targets) else {
                    return;
                };
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                // #335: the count toast reflects the whole selection.
                self.report_toast(omni_core::copy_name::name_toast_message(targets.len()), cx);
            }
            Command::ShowInFinder => {
                // #322: reveal the resolved targets in Finder with items
                // highlighted (one window for multi-selections). At least
                // one existing target must resolve; failure reports a
                // transient toast, never silent. An explicit menu dispatch
                // hands over the menu's own targets, probed once like
                // resolver output.
                let targets = match explicit {
                    Some(paths) => crate::file_target::probe_paths(&paths),
                    None => self.resolve_file_targets(w, cx),
                };
                if !crate::file_target::file_or_folder_target_applies(&targets) {
                    return;
                }
                if !crate::finder_reveal::reveal_in_finder(&targets) {
                    let existing = crate::finder_reveal::existing_reveal_paths(&targets).len();
                    self.report_failure(crate::finder_reveal::reveal_failure_message(existing), cx);
                }
            }
            Command::OpenInDefaultBrowser => {
                let targets = match explicit {
                    Some(paths) => crate::file_target::probe_paths(&paths),
                    None => self.resolve_file_targets(w, cx),
                };
                if !crate::file_target::file_target_applies(&targets) {
                    return;
                }
                for target in &targets {
                    if let Err(err) = omni_core::external_open::open_with_default(&target.path) {
                        let name = target.path.display();
                        self.report_failure(format!("Couldn't open {name}: {err}"), cx);
                    }
                }
            }
            Command::OpenWith => {
                // #323/#336: every resolved target must be an existing
                // regular file (the #332 gate); all of them open together
                // in the chosen application as one handoff. The command
                // opens the native macOS application picker directly.
                // Canceling is a silent no-op that restores workspace
                // focus; a failed launch reports a transient toast.
                // Launching goes through the workspace multi-URL API
                // (fallback `open -a`) and never alters default file
                // associations.
                let targets = self.resolve_file_targets(w, cx);
                if !crate::file_target::file_target_applies(&targets) {
                    return;
                }
                let files: Vec<_> = targets.iter().map(|t| t.path.clone()).collect();
                #[cfg(target_os = "macos")]
                {
                    match crate::open_with::pick_and_launch(&files) {
                        crate::open_with::PickerOutcome::Canceled
                        | crate::open_with::PickerOutcome::Launched => {}
                        crate::open_with::PickerOutcome::Failed => {
                            self.report_failure(crate::open_with::failure_message(&files), cx);
                        }
                    }
                }
                #[cfg(not(target_os = "macos"))]
                if let Err(err) = omni_core::external_open::open_with_default(&files[0]) {
                    self.report_failure(
                        format!("{}: {err}", crate::open_with::failure_message(&files)),
                        cx,
                    );
                }
            }
            Command::OpenWithApp(index) => {
                // #325/#336: launch every resolved target — each an
                // existing regular file per the #332 gate — with the
                // application chosen from the native File menu's Open With
                // submenu. The targets are re-resolved at dispatch (never
                // the stale ones captured at menu build) and the launch
                // goes through the same workspace multi-URL handoff as the
                // picker, never altering default file associations.
                // Failure is reported, never silent.
                let targets = self.resolve_file_targets(w, cx);
                if !crate::file_target::file_target_applies(&targets) {
                    return;
                }
                let files: Vec<_> = targets.iter().map(|t| t.path.clone()).collect();
                #[cfg(target_os = "macos")]
                {
                    // The bundle comes from the same cached rows the menu
                    // rendered, so the item the user clicked is the app that
                    // launches; a stale index (rebuilt rows) is a quiet no-op.
                    let app = crate::menu_refresh::cached_rows()
                        .into_iter()
                        .enumerate()
                        .find_map(|(i, row)| match row {
                            crate::open_with::SubmenuItem::App { app, .. } if i == index => {
                                Some(app.bundle_path)
                            }
                            _ => None,
                        });
                    let Some(app) = app else { return };
                    if !crate::open_with::launch_with_app(&app, &files) {
                        self.report_failure(crate::open_with::failure_message(&files), cx);
                    }
                }
                #[cfg(not(target_os = "macos"))]
                let _ = index;
            }
            Command::EditMarkdownSource
            | Command::PreviewMarkdown
            | Command::SplitMarkdown
            | Command::PreviewHtml
            | Command::EditHtmlSource
            | Command::SplitHtml
            | Command::EditJsonSource
            | Command::ShowJsonTree => self.switch_preview(cmd, w, cx),
            Command::PreviewScore | Command::EditScoreSource | Command::SplitScore => {
                self.switch_score(cmd, w, cx)
            }
            Command::ShowScoreSource(line) => self.show_score_source(line, w, cx),
            Command::ExtractScore => self.extract_score(cx),
            Command::ExportScorePdf | Command::ExportScoreMidi | Command::ExportScoreMxl => {
                self.export_score(cmd, cx)
            }
            Command::TransposeScore => {
                self.open_palette_with(crate::palette::TRANSPOSE_PROMPT, w, cx)
            }
            Command::ExtractScorePart => self.open_palette_with(crate::palette::PART_PROMPT, w, cx),
            Command::TransposeScoreBy(_)
            | Command::ExtractPart(_)
            | Command::ExplodeScore
            | Command::ImplodeScore => self.transform_score(cmd, cx),
            Command::ToggleMarkdownOutline => self.toggle_markdown_outline(cx),
            Command::ToggleMarkdownFollow => self.toggle_markdown_follow(cx),
            Command::FindAcrossRoots => crate::find_roots::FindRootsPanel::open_on(self, w, cx),
            Command::EditorFind(verb) => self.find_verb(verb, w, cx),
            Command::DuplicateTab => self.duplicate_tab(self.state.current(), w, cx),
            Command::DuplicateTabAt(id) => self.duplicate_tab(id, w, cx),
            Command::OpenRecent => {
                let Some(path) = explicit.and_then(|paths| paths.into_iter().next()) else {
                    return;
                };
                if !path.is_file() {
                    self.report_failure(format!("{} no longer exists", path.display()), cx);
                    return;
                }
                self.state.record_recent(&path);
                self.open_path(path, false, w, cx);
            }
            Command::IncreaseEditorFontSize
            | Command::DecreaseEditorFontSize
            | Command::ResetEditorFontSize => {
                let mut settings = cx.global::<Preferences>().0.clone();
                let size = match cmd {
                    Command::IncreaseEditorFontSize => settings.zoomed_font_size(1),
                    Command::DecreaseEditorFontSize => settings.zoomed_font_size(-1),
                    _ => Settings::default().font_size,
                };
                if size != settings.font_size {
                    settings.font_size = size;
                    self.update_preferences(settings, cx);
                }
            }
            Command::Palette | Command::FindFile | Command::Settings | Command::Shortcuts => {
                // Preserve which Explorer surface (sidebar or directory tab)
                // holds focus when the palette opens: palette execution moves
                // focus to the palette input, and Copy Path must still
                // resolve the Explorer-focused selection. Reopening over
                // another overlay keeps the surface remembered first: focus
                // sits in that overlay's own input by then.
                if self.overlay.is_none() && matches!(cmd, Command::Palette | Command::FindFile) {
                    self.palette_files_focus = self.focused_files(w, cx);
                    self.palette_prior_focus = w.focused(cx);
                }
                self.overlay = Some(if matches!(cmd, Command::Palette | Command::FindFile) {
                    let input = cx.new(|cx| {
                        let mut field =
                            InputState::new(w, cx).placeholder("Commands, @ tabs, / files, : line");
                        if matches!(cmd, Command::FindFile) {
                            field.set_text("/", w, cx);
                        }
                        field
                    });
                    // FindFile pre-seeds Files mode with the visible "/" in
                    // both the input and the palette model; Palette opens in
                    // Commands.
                    let mut palette =
                        crate::palette::Palette::open(if matches!(cmd, Command::FindFile) {
                            crate::palette::PaletteMode::Files
                        } else {
                            crate::palette::PaletteMode::Commands
                        });
                    if matches!(cmd, Command::FindFile) {
                        palette.set_query("/");
                    }
                    cx.subscribe_in(&input, w, |this, source, event, w, cx| {
                        if matches!(event, InputEvent::PressEnter { .. }) {
                            this.execute_palette(w, cx);
                        } else if matches!(event, InputEvent::Change) {
                            let value = source.read(cx).value().to_string();
                            if let Some(Overlay::Palette { palette, .. }) = &mut this.overlay {
                                palette.set_query(&value);
                            }
                            cx.notify();
                        }
                    })
                    .detach();
                    input.update(cx, |input, cx| input.focus(w, cx));
                    let roots = self.explorer.read(cx).roots();
                    let work = cx.background_executor().spawn(async move {
                        let (files, _capped) =
                            crate::find_roots::walk_files(&roots, &Default::default());
                        files
                    });
                    cx.spawn(async move |weak, cx| {
                        let files = work.await;
                        let _ = weak.update(cx, |this, cx| {
                            if let Some(Overlay::Palette {
                                palette,
                                files: current,
                                ..
                            }) = &mut this.overlay
                            {
                                // The walk merges in behind the recents
                                // that already led since open.
                                *current =
                                    crate::palette::files_candidates(this.state.recents(), &files);
                                // The walked list only renders in Files mode;
                                // repainting Commands mode would spend a full
                                // debug-build draw (~20 ms) on pixels that
                                // cannot change. The next keystroke repaints.
                                if palette.mode == crate::palette::PaletteMode::Files {
                                    cx.notify();
                                }
                            }
                        });
                    })
                    .detach();
                    Overlay::Palette {
                        input,
                        palette,
                        // Recents list immediately, before and independent
                        // of the Explorer-root walk.
                        files: crate::palette::files_candidates(self.state.recents(), &[]),
                    }
                } else if matches!(cmd, Command::Settings) {
                    crate::engines::scan_if_needed(cx);
                    let search = cx.new(|cx| InputState::new(w, cx).placeholder("Search settings"));
                    cx.subscribe_in(&search, w, |_, _, _: &InputEvent, _, cx| cx.notify())
                        .detach();
                    let bindings = rebindable_shortcuts()
                        .into_iter()
                        .map(|(default, command)| {
                            let value = self
                                .settings
                                .shortcuts
                                .get(&format!("{command:?}"))
                                .cloned()
                                .unwrap_or_else(|| default.to_owned());
                            let input = cx.new(|cx| {
                                let mut input = InputState::new(w, cx);
                                input.set_text(value, w, cx);
                                input
                            });
                            cx.subscribe_in(&input, w, |_, _, _: &InputEvent, _, cx| cx.notify())
                                .detach();
                            input
                        })
                        .collect();
                    search.update(cx, |field, cx| field.focus(w, cx));
                    // The PDF default annotation author (#442): edits land
                    // in Preferences live, so a markup created right after
                    // carries the new name.
                    let pdf_author = cx.new(|cx| {
                        let mut input = InputState::new(w, cx);
                        input.set_text(cx.global::<Preferences>().0.pdf_author.clone(), w, cx);
                        input
                    });
                    cx.subscribe_in(&pdf_author, w, |this, field, event, _w, cx| {
                        if matches!(event, InputEvent::Change) {
                            let mut settings = cx.global::<Preferences>().0.clone();
                            settings.pdf_author = field.read(cx).value().to_string();
                            this.update_preferences(settings, cx);
                        }
                    })
                    .detach();
                    Overlay::Settings {
                        search,
                        bindings,
                        pdf_author,
                    }
                } else {
                    let filter =
                        cx.new(|cx| InputState::new(w, cx).placeholder("Filter shortcuts"));
                    cx.subscribe_in(&filter, w, |_, _, _: &InputEvent, _, cx| cx.notify())
                        .detach();
                    filter.update(cx, |field, cx| field.focus(w, cx));
                    Overlay::Shortcuts { filter }
                });
                self.ensure_visible(w, cx);
                cx.notify();
            }
            Command::OpenFile | Command::OpenFolder => {
                let folder = matches!(cmd, Command::OpenFolder);
                let response = cx.prompt_for_paths(PathPromptOptions {
                    files: !folder,
                    directories: folder,
                    multiple: true,
                    prompt: None,
                });
                cx.spawn_in(w, async move |weak, cx| {
                    if let Ok(Ok(Some(paths))) = response.await {
                        let _ = weak.update_in(cx, |this, w, cx| this.open_paths(paths, w, cx));
                    }
                })
                .detach();
            }
            Command::CheckSchema => {
                let tab = self.state.current();
                let Some(active) = self.state.tab(tab) else {
                    return;
                };
                let Resource::Editor(doc) = active.resource else {
                    return;
                };
                let Some(buffer) = self.buffers.get(doc) else {
                    return;
                };
                let (language, _) = self.json_gate_languages(doc);
                if language != "json" {
                    return;
                }
                let revision = buffer.revision();
                let text = buffer.text().to_owned();
                let answer = cx.prompt_for_paths(PathPromptOptions {
                    files: true,
                    directories: false,
                    multiple: false,
                    prompt: Some("Choose JSON Schema".into()),
                });
                cx.spawn_in(w, async move |weak, cx| {
                    let Ok(Ok(Some(paths))) = answer.await else {
                        return;
                    };
                    let Some(schema) = paths.into_iter().next() else {
                        return;
                    };
                    let result = cx
                        .background_executor()
                        .spawn(async move {
                            let schema_text = omni_core::read_text(&schema)?;
                            omni_core::reading::validate_schema(&text, &schema_text)
                        })
                        .await;
                    let _ = weak.update(cx, |this, cx| {
                        if this.state.current() == tab
                            && this
                                .buffers
                                .get(doc)
                                .is_some_and(|b| b.revision() == revision)
                        {
                            match result {
                                Ok(passed) => this.report_toast(passed, cx),
                                Err(e) => this.report_failure(e.to_string(), cx),
                            }
                        }
                    });
                })
                .detach();
            }
            Command::ToggleHtmlOutline => self.toggle_html_outline(cx),
            Command::HtmlEntityEncode | Command::HtmlEntityDecode => {
                if !self
                    .path(self.state.current())
                    .is_some_and(|p| omni_core::viewer::is_html_path(p))
                {
                    return;
                }
                if cmd == Command::HtmlEntityEncode {
                    self.apply_transform(
                        "HTML entities encoded",
                        |text, range| Ok(omni_core::transforms::html_entity_encode(text, range)),
                        w,
                        cx,
                    );
                } else {
                    self.apply_transform(
                        "HTML entities decoded",
                        omni_core::transforms::html_entity_decode,
                        w,
                        cx,
                    );
                }
            }
            // Best effort by contract: it never fails and reports nothing.
            Command::FormatHtml => {
                let Some(Resource::Editor(doc)) = self
                    .state
                    .tab(self.state.current())
                    .map(|t| t.resource.clone())
                else {
                    return;
                };
                if !self
                    .path(self.state.current())
                    .is_some_and(|p| omni_core::viewer::is_html_path(p))
                {
                    return;
                }
                let Some(text) = self.editor_text(doc) else {
                    return;
                };
                let formatted = omni_core::html::format(&text);
                if formatted != text {
                    self.rewrite_editor_buffer(doc, formatted, w, cx);
                }
                cx.notify();
            }
            Command::FormatJson | Command::MinifyJson | Command::ValidateJson => {
                let tab = self.state.current();
                let Some(active) = self.state.tab(tab) else {
                    return;
                };
                let doc = match active.resource {
                    Resource::Editor(doc) => doc,
                    _ => return,
                };
                let (gate_language, _) = self.json_gate_languages(doc);
                if !crate::command_registry::command_applies(
                    Some(active),
                    Some(&gate_language),
                    None,
                    None,
                    false,
                    &[],
                    &cmd,
                ) {
                    return;
                }
                let Some(text) = self.editor_text(doc) else {
                    return;
                };
                match cmd {
                    Command::ValidateJson => {
                        self.report_toast(
                            match omni_core::json::validate(&text) {
                                Ok(()) => "JSON valid".to_owned(),
                                Err(err) => {
                                    format!("Invalid JSON at {err}")
                                }
                            },
                            cx,
                        );
                    }
                    Command::FormatJson => self.rewrite_json(
                        doc,
                        &text,
                        omni_core::json::format,
                        "JSON formatted",
                        w,
                        cx,
                    ),
                    _ => self.rewrite_json(
                        doc,
                        &text,
                        omni_core::json::minify,
                        "JSON minified",
                        w,
                        cx,
                    ),
                }
                cx.notify();
            }
            Command::BrowserNav(nav) => {
                let current = self.state.current();
                let active = self.state.tab(current);
                if !command_applies(
                    active,
                    None,
                    None,
                    None,
                    false,
                    &[],
                    &Command::BrowserNav(nav),
                ) {
                    return;
                }
                if let Some(crate::tab_view::TabView::Browser(browser)) = self.views.get(&current) {
                    browser.update(cx, |browser, cx| browser.run_command(nav, w, cx));
                }
            }
            Command::NewFromClipboard => self.new_from_clipboard(w, cx),
            Command::TakeScreenshot(target) => self.take_screenshot(target, w, cx),
            Command::ImportFromScanner => {
                self.import_from_device(omni_core::device_import::DeviceSource::Scanner, w, cx)
            }
            Command::ImportFromDevice => {
                self.import_from_device(omni_core::device_import::DeviceSource::Device, w, cx)
            }
            Command::ImportFromCamera => {
                self.import_from_device(omni_core::device_import::DeviceSource::Camera, w, cx)
            }
            // #464: local speech and the native Share Sheet. Every arm
            // gates the same way its registry scope does — the speakable
            // surfaces refuse quietly, Share resolves targets exactly like
            // Show in Finder and presents deferred.
            Command::Speak => {
                if !command_applies(
                    self.state.tab(self.state.current()),
                    None,
                    None,
                    None,
                    false,
                    &[],
                    &Command::Speak,
                ) {
                    return;
                }
                self.start_speaking(w, cx);
            }
            Command::StopSpeaking => crate::speech::stop_speaking(),
            Command::SpeakFaster => {
                crate::speech::step_rate(crate::speech::FASTER);
            }
            Command::SpeakSlower => {
                crate::speech::step_rate(crate::speech::SLOWER);
            }
            Command::Share => {
                if !command_applies(
                    self.state.tab(self.state.current()),
                    None,
                    None,
                    None,
                    false,
                    &self.resolve_file_targets(w, cx),
                    &Command::Share,
                ) {
                    return;
                }
                self.share(w, cx);
            }
            Command::Print => {
                // #459: one unified Print for Image, PDF and Browser tabs;
                // every other surface refuses here (the palette row, File
                // menu and ⌘P hide through `CommandScope::Printable`).
                let current = self.state.current();
                let active = self.state.tab(current);
                if !command_applies(active, None, None, None, false, &[], &Command::Print) {
                    return;
                }
                match crate::print::print_target(active) {
                    Some(crate::print::PrintTarget::Browser) => {
                        if let Some(crate::tab_view::TabView::Browser(browser)) =
                            self.views.get(&current)
                        {
                            browser.update(cx, |browser, cx| {
                                browser.run_command(crate::browser::BrowserCommand::Print, w, cx)
                            });
                        }
                    }
                    Some(crate::print::PrintTarget::Image) => {
                        if let Some(crate::tab_view::TabView::Image(view)) =
                            self.views.get(&current)
                        {
                            let view = view.read(cx);
                            let Some(job) = view.pixel_job() else {
                                self.report_toast("Cannot print: the image is not loaded", cx);
                                return;
                            };
                            let edits = view.session_edits();
                            let pixels = cx.background_executor().spawn(async move {
                                let pixels = (job.decode)()?;
                                Ok(crate::print::PrintContent::Image(
                                    edits.apply_to_pixels(pixels, 1.0),
                                ))
                            });
                            crate::print::print(w, cx, pixels);
                        }
                    }
                    Some(crate::print::PrintTarget::Pdf) => {
                        if let Some(crate::tab_view::TabView::Pdf(view)) = self.views.get(&current)
                        {
                            let source = view.update(cx, |view, cx| view.print_source(cx));
                            crate::print::print(w, cx, async move {
                                source.await.map(crate::print::PrintContent::Pdf)
                            });
                        }
                    }
                    None => {}
                }
            }
            Command::Viewer(crate::viewer_commands::ViewerCommand::Epub(
                crate::viewer_commands::EpubCommand::ExportRichPdf,
            )) => self.open_web_pdf_sheet(w, cx),
            Command::Viewer(viewer_command) => {
                // Image transform presets execute in the shell against the
                // tab's source path; every other viewer verb dispatches to
                // its owning view. The command↔preset bijection lives in
                // `ImageViewCommand::preset`.
                if let crate::viewer_commands::ViewerCommand::Image(image_cmd) = viewer_command {
                    use crate::viewer_commands::ImageViewCommand;
                    use omni_core::image_view::FolderStep;
                    if let Some(crate::tab_view::TabView::Image(view)) =
                        self.views.get(&self.state.current())
                    {
                        let view = view.read(cx);
                        if view.comic_refuses(image_cmd)
                            || view.is_multipage_tiff() && image_cmd.requires_single_raster()
                        {
                            return;
                        }
                        // A comic's PDF is the registry's comic route (#635).
                        if view.is_comic() && image_cmd == ImageViewCommand::ExportAsPdf {
                            self.open_convert_sheet(
                                omni_core::convert::OperationKind::Convert,
                                w,
                                cx,
                            );
                            if let Some(sheet) = self.convert_sheet_mut() {
                                sheet.select_target(omni_core::convert::FormatId::Pdf, w, cx);
                            }
                            return;
                        }
                    }
                    match image_cmd {
                        ImageViewCommand::NextImage => {
                            return self.step_image(FolderStep::Next, w, cx);
                        }
                        ImageViewCommand::PreviousImage => {
                            return self.step_image(FolderStep::Previous, w, cx);
                        }
                        ImageViewCommand::CopyImage => return self.copy_image(w, cx),
                        ImageViewCommand::ExportWith(settings) => {
                            return self.export_image(settings, w, cx);
                        }
                        ImageViewCommand::RemoveBackground => {
                            return self.run_image_vision(
                                crate::viewer::vision::VisionJob::RemoveBackground,
                                w,
                                cx,
                            );
                        }
                        ImageViewCommand::ToggleLiveText => {
                            return self.run_image_vision(
                                crate::viewer::vision::VisionJob::LiveText,
                                w,
                                cx,
                            );
                        }
                        ImageViewCommand::ExportCurrentPage | ImageViewCommand::ExportAllPages => {
                            let Some(crate::tab_view::TabView::Image(view)) =
                                self.views.get(&self.state.current())
                            else {
                                return;
                            };
                            let Some((path, page)) = view.read(cx).tiff_selection() else {
                                return;
                            };
                            // The page export shows the view's edits, matching
                            // the animation frame export.
                            let edits = view.read(cx).session_edits();
                            let current =
                                (image_cmd == ImageViewCommand::ExportCurrentPage).then_some(page);
                            let directory = path
                                .parent()
                                .unwrap_or(std::path::Path::new(""))
                                .to_path_buf();
                            return self.spawn_transform(
                                "Export pages".into(),
                                path,
                                directory,
                                w,
                                cx,
                                move |ctx, source| {
                                    ctx.check()?;
                                    let comic = omni_core::comics::comic_label(source).is_some();
                                    let paths = if comic {
                                        let folder = source.parent().unwrap_or(source);
                                        let stem = source.file_stem().unwrap_or_default();
                                        omni_core::comics::export_pngs(
                                            source,
                                            folder,
                                            &stem.to_string_lossy(),
                                            current,
                                            &mut |_, _| ctx.check().map_err(anyhow::Error::msg),
                                        )
                                        .map_err(|e| format!("{e:#}"))?
                                    } else {
                                        omni_core::media_transforms::export_tiff_pages(
                                            source, current, &edits,
                                        )?
                                    };
                                    for out in &paths {
                                        let bytes =
                                            std::fs::metadata(out).map(|m| m.len()).unwrap_or(0);
                                        ctx.record(omni_core::jobs::JobItemOutcome::Written {
                                            source: source.to_path_buf(),
                                            output: out.clone(),
                                            bytes,
                                        });
                                    }
                                    Ok(if paths.len() == 1 {
                                        format!("Wrote {}", paths[0].display())
                                    } else {
                                        format!("Exported {} pages as PNG", paths.len())
                                    })
                                },
                            );
                        }
                        ImageViewCommand::ConvertAnimation => {
                            return self.open_animation_sheet(w, cx);
                        }
                        ImageViewCommand::ExportAllFrames => {
                            let Some(crate::tab_view::TabView::Image(view)) =
                                self.views.get(&self.state.current())
                            else {
                                return;
                            };
                            let Some((path, _)) = view.read(cx).frame_selection() else {
                                return;
                            };
                            let edits = view.read(cx).session_edits();
                            let directory = path
                                .parent()
                                .unwrap_or(std::path::Path::new(""))
                                .to_path_buf();
                            return self.spawn_transform(
                                "Export all frames".into(),
                                path,
                                directory,
                                w,
                                cx,
                                move |ctx, source| {
                                    let cap = omni_core::animation::MAX_ANIMATION_FRAMES;
                                    let export = omni_core::animation::export_animation_frames(
                                        source,
                                        &edits,
                                        cap,
                                        &|| ctx.check(),
                                    )?;
                                    for out in &export.outputs {
                                        let bytes =
                                            std::fs::metadata(out).map(|m| m.len()).unwrap_or(0);
                                        ctx.record(omni_core::jobs::JobItemOutcome::Written {
                                            source: source.to_path_buf(),
                                            output: out.clone(),
                                            bytes,
                                        });
                                    }
                                    let count = export.outputs.len();
                                    Ok(if export.truncated {
                                        format!(
                                            "Exported the first {count} frames as PNG; \
                                             the {cap}-frame limit left the rest out"
                                        )
                                    } else {
                                        format!("Exported {count} frames as PNG")
                                    })
                                },
                            );
                        }
                        ImageViewCommand::ExportCurrentFrame => {
                            let Some(crate::tab_view::TabView::Image(view)) =
                                self.views.get(&self.state.current())
                            else {
                                return;
                            };
                            let Some((path, frame)) = view.read(cx).frame_selection() else {
                                return;
                            };
                            let edits = view.read(cx).session_edits();
                            let directory = path
                                .parent()
                                .unwrap_or(std::path::Path::new(""))
                                .to_path_buf();
                            return self.spawn_transform(
                                "Export frame".into(),
                                path,
                                directory,
                                w,
                                cx,
                                move |ctx, source| {
                                    ctx.check()?;
                                    let out = omni_core::animation::export_animation_frame(
                                        source, frame, &edits,
                                    )?;
                                    let bytes =
                                        std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
                                    ctx.record(omni_core::jobs::JobItemOutcome::Written {
                                        source: source.to_path_buf(),
                                        output: out.clone(),
                                        bytes,
                                    });
                                    Ok(format!("Wrote {}", out.display()))
                                },
                            );
                        }
                        // Crop and Adjust Size commits (#448) are edit-session
                        // ops now: they fall through to the view's dispatch,
                        // where they record undoable steps like the turns.
                        // The edit session's explicit save (#447) rides the
                        // shared save funnel: TabView::save_edits → the
                        // image session's conflict-checked in-place save.
                        ImageViewCommand::SaveEdits => {
                            return self.save(self.state.current(), false, false, w, cx);
                        }
                        _ => {}
                    }
                }
                if let crate::viewer_commands::ViewerCommand::Image(image_cmd) = viewer_command
                    && let Some(preset) = image_cmd.preset()
                {
                    self.run_image_transform(preset, cx);
                    return;
                }
                let current = self.state.current();
                let active = self.state.tab(current);
                if !command_applies(
                    active,
                    None,
                    None,
                    None,
                    crate::command_registry::FilesGate {
                        score: self.score_gate(current, cx),
                        ..Default::default()
                    },
                    &[],
                    &Command::Viewer(viewer_command),
                ) {
                    return;
                }
                if viewer_command
                    == crate::viewer_commands::ViewerCommand::Audio(
                        crate::viewer_commands::AudioCommand::ConvertWithOptions,
                    )
                {
                    self.open_convert_sheet(omni_core::convert::OperationKind::Convert, w, cx);
                    return;
                }
                if viewer_command
                    == crate::viewer_commands::ViewerCommand::Audio(
                        crate::viewer_commands::AudioCommand::SplitByMarkers,
                    )
                {
                    self.open_split_sheet(w, cx);
                    return;
                }
                if let crate::viewer_commands::ViewerCommand::Video(verb) = viewer_command
                    && self.run_video_edit(verb, w, cx)
                {
                    return;
                }
                // #457 Model3d shell-level verbs: snapshot export runs
                // against the view's on-screen frame through the shared
                // never-overwrite PNG writer; the Vision Pro handoff opens
                // the asset with the system's spatial-capable handler.
                if let crate::viewer_commands::ViewerCommand::Model3d(
                    crate::viewer_commands::Model3dCommand::ExportSnapshotPng,
                ) = viewer_command
                {
                    let Some(crate::tab_view::TabView::Model3d(view)) = self.views.get(&current)
                    else {
                        return;
                    };
                    let Some(rgba) = view.read(cx).snapshot_frame() else {
                        self.report_toast("Snapshot unavailable · no rendered frame yet", cx);
                        return;
                    };
                    let path = view.read(cx).watch_path().to_owned();
                    let out = omni_core::model3d::snapshot_export_path(&path);
                    let directory = path
                        .parent()
                        .unwrap_or(std::path::Path::new(""))
                        .to_path_buf();
                    return self.spawn_transform(
                        "Export 3D snapshot".into(),
                        path,
                        directory,
                        w,
                        cx,
                        move |ctx, source| {
                            ctx.check()?;
                            let stage = omni_core::jobs::JobStage::beside(&out)
                                .map_err(|e| e.to_string())?;
                            let staged = stage.file(
                                out.file_name()
                                    .and_then(|n| n.to_str())
                                    .unwrap_or("snapshot.png"),
                            );
                            omni_core::media_transforms::write_png_exclusive(
                                (*rgba).clone(),
                                &staged,
                            )?;
                            let written = ctx.publish(
                                &staged,
                                &out,
                                omni_core::jobs::Collision::NumberFrom(1),
                            )?;
                            let _ = source;
                            Ok(format!("Wrote {}", written.display()))
                        },
                    );
                }
                if let crate::viewer_commands::ViewerCommand::Model3d(
                    crate::viewer_commands::Model3dCommand::PreviewOnVisionPro,
                ) = viewer_command
                {
                    let Some(crate::tab_view::TabView::Model3d(view)) = self.views.get(&current)
                    else {
                        return;
                    };
                    let path = view.read(cx).watch_path().to_owned();
                    let opened = crate::model3d::vision_handoff_open(&path);
                    self.report_toast(crate::model3d::vision_handoff_message(opened), cx);
                    return;
                }
                // #458 comparison: the picked local file is parsed with the
                // same bounded loader as the tab itself, then attached
                // read-only in the shared camera with bounds deltas.
                if let crate::viewer_commands::ViewerCommand::Model3d(
                    crate::viewer_commands::Model3dCommand::CompareWithFile,
                ) = viewer_command
                {
                    let Some(crate::tab_view::TabView::Model3d(view)) = self.views.get(&current)
                    else {
                        return;
                    };
                    let view = view.clone();
                    let response = cx.prompt_for_paths(PathPromptOptions {
                        files: true,
                        directories: false,
                        multiple: false,
                        prompt: None,
                    });
                    cx.spawn_in(w, async move |weak, cx| {
                        let Ok(Ok(Some(paths))) = response.await else {
                            return;
                        };
                        let Some(path) = paths.into_iter().next() else {
                            return;
                        };
                        let name = crate::name(&path);
                        let loaded = cx
                            .background_executor()
                            .spawn(async move { crate::model3d::load_mesh(&path) })
                            .await;
                        let _ = weak.update_in(cx, |this, w, cx| match loaded {
                            Ok((mesh, format)) => {
                                view.update(cx, |view, cx| {
                                    view.set_compare(mesh, format!("{name} ({format})"), w, cx);
                                });
                            }
                            Err(message) => {
                                this.report_failure(format!("Compare failed: {message}"), cx);
                            }
                        });
                    })
                    .detach();
                    return;
                }
                if matches!(
                    viewer_command,
                    crate::viewer_commands::ViewerCommand::Score(_)
                ) {
                    if let Some(view) = self.score_view(current).cloned() {
                        crate::tab_capabilities::ViewerVerbs::dispatch(
                            &view,
                            viewer_command,
                            w,
                            cx,
                        );
                    }
                    return;
                }
                if let Some(view) = self.views.get(&current) {
                    view.dispatch_viewer_command(viewer_command, w, cx);
                }
            }
        }
    }
    /// Step the active image tab through its folder.
    fn step_image(
        &mut self,
        step: omni_core::image_view::FolderStep,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.state.current();
        // #460: an unsaved clipboard import has no folder to step through —
        // its staged file's directory is internal staging, not a source
        // folder, and the ordinary file-backed semantics do not apply.
        if self.is_import(id) {
            return;
        }
        let Some(crate::tab_view::TabView::Image(view)) = self.views.get(&id) else {
            return;
        };
        let view = view.clone();
        let stepped = view.update(cx, |view, cx| view.step_folder(step, w, cx));
        if let Err(reason) = stepped {
            self.report_toast(reason, cx);
        }
    }

    /// Put the active image tab's pixels on the clipboard as PNG. A tab
    /// that is still loading (or failed to) is a silent no-op.
    fn copy_image(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(crate::tab_view::TabView::Image(view)) = self.views.get(&self.state.current())
        else {
            return;
        };
        let Some(job) = view.read(cx).pixel_job() else {
            return;
        };
        let (width, height) = job.dimensions;
        if omni_core::media_transforms::exceeds_pixel_cap(u64::from(width), u64::from(height)) {
            self.report_toast("Image exceeds the 50-megapixel limit; not copied", cx);
            return;
        }
        let work = cx
            .background_executor()
            .spawn(async move { (job.decode)().and_then(omni_core::media_transforms::encode_png) });
        cx.spawn_in(w, async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(png) => cx.write_to_clipboard(gpui::ClipboardItem::new_image(
                    &gpui::Image::from_bytes(gpui::ImageFormat::Png, png),
                )),
                Err(error) => this.report_failure(format!("Copy failed: {error}"), cx),
            });
        })
        .detach();
    }

    /// The export encode for the active image tab, as `format` asks: the
    /// destination must name the format, and the pixels stay under the
    /// transform cap.
    fn active_image_job(
        &self,
        cx: &App,
        settings: ExportSettings,
        destination: &std::path::Path,
    ) -> Result<crate::viewer::export::ExportJob, String> {
        let format = settings.format;
        if omni_core::image_export::format_for_extension(destination).is_none() {
            omni_core::image_export::require_extension(destination, format)?;
        }
        let Some(crate::tab_view::TabView::Image(view)) = self.views.get(&self.state.current())
        else {
            return Err("The image tab is gone".into());
        };
        let view = view.read(cx);
        let Some(job) = view.pixel_job() else {
            return Err("The image is still loading".into());
        };
        let (width, height) = job.dimensions;
        if omni_core::media_transforms::exceeds_pixel_cap(u64::from(width), u64::from(height)) {
            return Err("Image exceeds the 50-megapixel limit; not exported".into());
        }
        view.export_job(settings)
            .ok_or_else(|| "The image is still loading".into())
    }

    /// Zoom All (#462): apply one zoom verb to every open media tab in
    /// this window — Image and PDF views dispatch their own verbs, Sheet
    /// and Doc views theirs, and tabs whose views are not materialized yet
    /// get their persisted zoom state rewritten so the change survives
    /// activation. Fit lands on 100% for viewers without a fit mode.
    fn zoom_all(
        &mut self,
        kind: crate::slideshow::ZoomAll,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::slideshow::ZoomAll;
        use crate::viewer_commands::{DocCommand, ImageViewCommand, PdfCommand, SheetCommand};
        let mut touched = false;
        let ids: Vec<_> = self.state.tabs().keys().copied().collect();
        for id in ids {
            if let Some(view) = self.score_view(id).cloned() {
                use crate::viewer_commands::ScoreCommand;
                let command = match kind {
                    ZoomAll::In => ScoreCommand::ZoomIn,
                    ZoomAll::Out => ScoreCommand::ZoomOut,
                    ZoomAll::Fit => ScoreCommand::ZoomFit,
                    ZoomAll::Actual => ScoreCommand::ZoomActual,
                };
                view.update(cx, |view, cx| view.apply(command, w, cx));
                touched = true;
                continue;
            }
            let Some(tab) = self.state.tab(id) else {
                continue;
            };
            let Resource::Media { state, .. } = &tab.resource else {
                continue;
            };
            let zoomed = match (&state, kind) {
                (omni_core::MediaState::Image { .. }, _) => {
                    let command = match kind {
                        ZoomAll::In => ImageViewCommand::ZoomIn,
                        ZoomAll::Out => ImageViewCommand::ZoomOut,
                        ZoomAll::Fit => ImageViewCommand::ZoomFit,
                        ZoomAll::Actual => ImageViewCommand::ZoomActual,
                    };
                    match self.views.get(&id) {
                        Some(crate::tab_view::TabView::Image(view)) => {
                            view.update(cx, |view, cx| view.apply_image_command(command, w, cx));
                            true
                        }
                        _ => self.stored_media_zoom(id, kind, cx),
                    }
                }
                (omni_core::MediaState::Pdf { .. }, _) => {
                    let command = match kind {
                        ZoomAll::In => PdfCommand::ZoomIn,
                        ZoomAll::Out => PdfCommand::ZoomOut,
                        ZoomAll::Fit => PdfCommand::ZoomFit,
                        ZoomAll::Actual => PdfCommand::ZoomActual,
                    };
                    match self.views.get(&id) {
                        Some(crate::tab_view::TabView::Pdf(view)) => {
                            view.update(cx, |view, cx| view.apply_pdf_command(command, w, cx));
                            true
                        }
                        _ => self.stored_media_zoom(id, kind, cx),
                    }
                }
                (omni_core::MediaState::Score { .. }, _) => self.stored_media_zoom(id, kind, cx),
                (omni_core::MediaState::Sheet { .. } | omni_core::MediaState::Doc { .. }, kind) => {
                    // These viewers have no fit mode: Fit lands on the
                    // resting 100%, same as Actual.
                    let applied = match (self.views.get(&id), kind) {
                        (Some(crate::tab_view::TabView::Sheet(sheet)), ZoomAll::In) => {
                            sheet.update(cx, |v, cx| {
                                v.apply_sheet_command(SheetCommand::ZoomIn, w, cx)
                            });
                            true
                        }
                        (Some(crate::tab_view::TabView::Sheet(sheet)), ZoomAll::Out) => {
                            sheet.update(cx, |v, cx| {
                                v.apply_sheet_command(SheetCommand::ZoomOut, w, cx)
                            });
                            true
                        }
                        (
                            Some(crate::tab_view::TabView::Sheet(sheet)),
                            ZoomAll::Fit | ZoomAll::Actual,
                        ) => {
                            sheet.update(cx, |v, cx| {
                                v.apply_sheet_command(SheetCommand::ZoomActual, w, cx)
                            });
                            true
                        }
                        (Some(crate::tab_view::TabView::Doc(doc)), ZoomAll::In) => {
                            doc.update(cx, |v, cx| v.apply_doc_command(DocCommand::ZoomIn, w, cx));
                            true
                        }
                        (Some(crate::tab_view::TabView::Doc(doc)), ZoomAll::Out) => {
                            doc.update(cx, |v, cx| v.apply_doc_command(DocCommand::ZoomOut, w, cx));
                            true
                        }
                        (
                            Some(crate::tab_view::TabView::Doc(doc)),
                            ZoomAll::Fit | ZoomAll::Actual,
                        ) => {
                            doc.update(cx, |v, cx| {
                                v.apply_doc_command(DocCommand::ZoomActual, w, cx)
                            });
                            true
                        }
                        _ => self.stored_media_zoom(id, kind, cx),
                    };
                    applied
                }
                _ => false,
            };
            touched |= zoomed;
        }
        if touched {
            self.changed(cx);
        }
    }

    fn stored_media_zoom(
        &mut self,
        id: Id,
        kind: crate::slideshow::ZoomAll,
        _cx: &mut Context<Self>,
    ) -> bool {
        use crate::slideshow::ZoomAll;
        let Some(tab) = self.state.tab(id) else {
            return false;
        };
        let Resource::Media { .. } = &tab.resource else {
            return false;
        };
        let mut resource = tab.resource.clone();
        if let Resource::Media { state, .. } = &mut resource {
            let (zoom, has_actual_size) = match state {
                omni_core::MediaState::Image { zoom, .. }
                | omni_core::MediaState::Pdf { zoom, .. }
                | omni_core::MediaState::Score { zoom, .. } => (zoom, true),
                omni_core::MediaState::Sheet { zoom, .. }
                | omni_core::MediaState::Doc { zoom, .. } => (zoom, false),
                _ => return false,
            };
            match kind {
                ZoomAll::Fit => zoom.reset_fit(),
                ZoomAll::Actual if has_actual_size => zoom.set_actual_size(),
                ZoomAll::Actual => zoom.reset_fit(),
                ZoomAll::In => crate::viewer::step_doc_zoom(zoom, true),
                ZoomAll::Out => crate::viewer::step_doc_zoom(zoom, false),
            }
        }
        self.state.set_tab_resource(id, resource);
        true
    }

    /// Write the shown image, as the Export sheet chose, where the save
    /// panel says. The panel only picks a name: an occupied destination is
    /// refused, the write is staged and published in one step, and the
    /// source is read only.
    fn export_image(
        &mut self,
        settings: omni_core::image_export::ExportSettings,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use omni_core::image_export;
        let id = self.state.current();
        let Some(source) = self.path(id).cloned() else {
            return;
        };
        let suggested = image_export::default_destination(&source, settings.format);
        // An unsaved import's own folder is internal staging (#460).
        let directory = if self.is_import(id) {
            crate::home()
        } else {
            source
                .parent()
                .unwrap_or(std::path::Path::new("/"))
                .to_path_buf()
        };
        let name = suggested.file_name().unwrap_or_default().to_string_lossy();
        let answer = cx.prompt_for_new_path(&directory, Some(&name));
        cx.spawn_in(w, async move |this, cx| {
            let Ok(Ok(Some(destination))) = answer.await else {
                return;
            };
            // A name ending in another offered format overrides the sheet's
            // choice, the way the plain save flow always did.
            let chosen =
                image_export::format_for_extension(&destination).unwrap_or(settings.format);
            let settings = ExportSettings {
                format: chosen,
                ..settings
            };
            let Ok(rx) = this.update(cx, |this, cx| {
                let job = match this.active_image_job(cx, settings, &destination) {
                    Ok(job) => job,
                    Err(reason) => {
                        this.report_failure(format!("Export failed: {reason}"), cx);
                        return None;
                    }
                };
                let encode = std::sync::Arc::new(std::sync::Mutex::new(Some(job)));
                let dest = destination.clone();
                let title = format!("Export as {}", settings.format.label());
                let managed = omni_core::jobs::Job::new(
                    omni_core::jobs::JobKind::Convert,
                    omni_core::jobs::ConcurrencyClass::CpuBounded,
                    title,
                    vec![source.clone()],
                    move |ctx, _| {
                        ctx.check()?;
                        let encoded = {
                            let mut slot = encode.lock().unwrap_or_else(|e| e.into_inner());
                            let Some(encode) = slot.take() else {
                                return Err("Export job already ran".into());
                            };
                            encode()?
                        };
                        ctx.check()?;
                        let occupied = || {
                            format!(
                                "Refusing to overwrite an existing output: {}",
                                dest.display()
                            )
                        };
                        if dest.symlink_metadata().is_ok() {
                            return Err(occupied());
                        }
                        let stage =
                            omni_core::jobs::JobStage::beside(&dest).map_err(|e| e.to_string())?;
                        let staged = stage.file("export");
                        std::fs::write(&staged, &encoded).map_err(|e| e.to_string())?;
                        ctx.publish(&staged, &dest, omni_core::jobs::Collision::Refuse)
                            .map_err(|e| {
                                if e.contains("already exists") {
                                    occupied()
                                } else {
                                    e
                                }
                            })?;
                        ctx.completion_message(format!("Wrote {}", dest.display()));
                        Ok(())
                    },
                );
                Some(
                    this.jobs
                        .update(cx, |jobs, cx| jobs.submit_observed(managed, cx).1),
                )
            }) else {
                return;
            };
            let Some(rx) = rx else {
                return;
            };
            let Ok(outcome) = rx.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| match outcome.state {
                omni_core::jobs::JobState::Succeeded => {
                    let message = outcome
                        .message
                        .unwrap_or_else(|| format!("Wrote {}", destination.display()));
                    this.report_toast(message, cx);
                }
                omni_core::jobs::JobState::Cancelled => {
                    this.report_toast("Export cancelled", cx);
                }
                _ => {
                    let error = outcome
                        .first_error
                        .unwrap_or_else(|| "Export failed".into());
                    this.report_failure(format!("Export failed: {error}"), cx);
                }
            });
        })
        .detach();
    }

    /// Whether the active image tab offers `command` right now.
    fn image_offers(&self, command: &Command, cx: &App) -> bool {
        let Command::Viewer(ViewerCommand::Image(command)) = command else {
            return true;
        };
        match self.views.get(&self.state.current()) {
            Some(crate::tab_view::TabView::Image(view)) => view.read(cx).offers(*command, cx),
            _ => true,
        }
    }

    /// Exports that depend on the active view's content: loaded pages, the
    /// probed audio source, a terminal selection or a rendered model.
    fn export_offered(&self, command: &Command, cx: &App) -> bool {
        use crate::tab_view::TabView;
        match (self.views.get(&self.state.current()), command) {
            (Some(TabView::Pdf(view)), _) if crate::command_registry::is_export(command) => {
                view.read(cx).is_loaded()
            }
            (Some(TabView::Epub(view)), _) if crate::command_registry::is_export(command) => {
                view.read(cx).is_loaded()
            }
            (Some(TabView::Doc(view)), _) if crate::command_registry::is_export(command) => {
                view.read(cx).is_loaded()
            }
            (Some(TabView::Sheet(view)), _) if crate::command_registry::is_export(command) => {
                view.read(cx).is_loaded()
            }
            // A paged file has no buffer; an empty browser tab has no page.
            (
                Some(TabView::Large(_)),
                Command::ExportWebPdf(_) | Command::CapturePage | Command::ExportEpub,
            ) => false,
            (Some(TabView::Browser(view)), Command::ExportWebPdf(_) | Command::CapturePage) => {
                view.read(cx).native_page(cx).is_some()
            }
            (Some(TabView::Audio(view)), Command::Viewer(ViewerCommand::Audio(command))) => {
                view.read(cx).offers(*command)
            }
            (Some(TabView::Terminal(view)), Command::TerminalExport(_)) => {
                view.read(cx).has_selection()
            }
            (
                Some(TabView::Model3d(view)),
                Command::Viewer(ViewerCommand::Model3d(
                    crate::viewer_commands::Model3dCommand::ExportSnapshotPng,
                )),
            ) => view.read(cx).snapshot_frame().is_some(),
            (Some(TabView::Model3d(view)), Command::ExportMesh) => view.read(cx).exportable_mesh(),
            _ => true,
        }
    }

    /// Run an image transform preset end to end: gate on the source format,
    /// refuse over-cap sources with a clear pill, then submit a managed job
    /// (#618) that outlives the tab and reports in the Activity Pill. The
    /// source file is never modified and an occupied name picks the next
    /// numbered sibling.
    fn run_image_transform(
        &mut self,
        preset: omni_core::media_transforms::MediaPreset,
        cx: &mut Context<Self>,
    ) {
        let id = self.state.current();
        let Some(path) = self.path(id) else {
            return;
        };
        if !omni_core::media_transforms::convert_preset_applies(&path, preset) {
            return;
        }
        if let Some((width, height)) = omni_core::media_transforms::source_dimensions(&path)
            && omni_core::media_transforms::exceeds_pixel_cap(u64::from(width), u64::from(height))
        {
            self.report_toast(
                "Image exceeds the 50-megapixel transform limit; not transformed",
                cx,
            );
            return;
        }
        let job = crate::jobs::image_transform(path.clone(), preset);
        self.jobs.update(cx, |jobs, cx| jobs.submit(job, cx));
    }

    /// Run a sibling-writing job through [`crate::jobs::JobManager`] and report it in a pill.
    fn spawn_transform(
        &mut self,
        op_label: String,
        source: PathBuf,
        output_path: PathBuf,
        w: &mut Window,
        cx: &mut Context<Self>,
        job: impl Fn(&omni_core::jobs::JobContext, &std::path::Path) -> Result<String, String>
        + Send
        + Sync
        + 'static,
    ) {
        // These jobs write beside the source, which for an unsaved import is
        // a hidden folder the user would never find.
        if self.is_import(self.state.current()) {
            self.report_toast("Save this tab first, then export beside it", cx);
            return;
        }
        let log_op = op_label.clone();
        let managed = omni_core::jobs::Job::new(
            omni_core::jobs::JobKind::Convert,
            omni_core::jobs::ConcurrencyClass::CpuBounded,
            op_label,
            vec![source],
            move |ctx, src| {
                let message = job(ctx, src)?;
                ctx.completion_message(message);
                Ok(())
            },
        );
        let (_, rx) = self
            .jobs
            .update(cx, |jobs, cx| jobs.submit_observed(managed, cx));
        cx.spawn_in(w, async move |this, cx| {
            let Ok(outcome) = rx.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| match outcome.state {
                omni_core::jobs::JobState::Succeeded => {
                    if let Some(message) = outcome.message {
                        this.report_toast(message, cx);
                    }
                }
                omni_core::jobs::JobState::Cancelled => {}
                _ => {
                    let error = outcome
                        .first_error
                        .unwrap_or_else(|| "Transform failed".into());
                    omni_core::observability::error(
                        "omni_pane::commands",
                        "media_transform_failed",
                        format!("Media transform failed: {error}"),
                        Some(serde_json::json!({
                            "op": log_op,
                            "output": output_path.display().to_string(),
                            "error": &error,
                        })),
                    );
                    this.report_failure(format!("Transform failed: {error}"), cx)
                }
            });
        })
        .detach();
    }
    pub(crate) fn update_preferences(&mut self, settings: Settings, cx: &mut Context<Self>) {
        let result = (|| -> anyhow::Result<()> {
            let path = settings_file();
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(path, toml::to_string_pretty(&settings)?)?;
            Ok(())
        })();
        if let Err(error) = result {
            omni_core::observability::error(
                "omni_pane::commands",
                "settings_save_error",
                format!("Could not save settings: {error:#}"),
                None,
            );
            return;
        }
        publish_preferences(settings, cx);
        cx.notify();
    }
    pub(super) fn run_palette_command(
        &mut self,
        cmd: Command,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(cmd, Command::File(_)) {
            self.run(cmd, w, cx);
            self.overlay = None;
        } else {
            self.overlay = None;
            // The row is gated on the Explorer selection, so it names that
            // selection rather than the active tab's file.
            let targets = (cmd == Command::CopyName)
                .then(|| self.selection_files(w, cx))
                .flatten()
                .map(|files| files.read(cx).selected_paths());
            // Edit verbs forward to the focused element, which must be the
            // one focused before the palette took over.
            if matches!(cmd, Command::Undo | Command::Redo) {
                match self.palette_prior_focus.take() {
                    Some(focus) => w.focus(&focus, cx),
                    None => self.focus_current(w, cx),
                }
            }
            self.run_with_targets(cmd, targets, w, cx);
        }
        if self.overlay.is_none() {
            self.palette_files_focus = None;
            self.palette_prior_focus = None;
            // An inline create/rename input opened by the command keeps
            // keyboard focus.
            if !matches!(cmd, Command::Quit) && !self.inline_edit_focused(w, cx) {
                self.focus_current(w, cx);
            }
        }
    }
    /// Open the palette on the list that `prompt`, as its first text, selects.
    fn open_palette_with(&mut self, prompt: &'static str, w: &mut Window, cx: &mut Context<Self>) {
        self.run(Command::Palette, w, cx);
        if let Some(Overlay::Palette { input, palette, .. }) = &mut self.overlay {
            palette.set_query(prompt);
            input.update(cx, |input, cx| input.set_text(prompt, w, cx));
        }
    }
    fn execute_palette(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(Overlay::Palette { palette, .. }) = &self.overlay else {
            return;
        };
        let selected = palette.selected;
        let commands = self.palette_matches(w, cx);
        if let Some((_, cmd)) = commands.get(selected).cloned() {
            self.run_palette_command(cmd, w, cx);
        }
    }
    /// The dialog's Close button.
    fn close_overlay(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        // #415: closing the conflict sheet is a cancellation, so it reports
        // like one.
        if matches!(self.overlay, Some(Overlay::Conflict { .. })) {
            self.conflict_cancelled(w, cx);
        } else if matches!(self.overlay, Some(Overlay::Password { .. })) {
            self.password_cancelled(w, cx);
        } else if matches!(self.overlay, Some(Overlay::Convert { .. })) {
            self.convert_sheet_cancel(w, cx);
        } else if matches!(self.overlay, Some(Overlay::Archive(_))) {
            self.archive_sheet_cancel(w, cx);
        } else if matches!(self.overlay, Some(Overlay::Jobs(_))) {
            self.close_jobs_popover(w, cx);
        } else {
            self.dismiss_overlay();
            self.focus_after_overlay(w, cx);
        }
    }

    pub(super) fn render_overlay(&self, w: &Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let Some(overlay) = &self.overlay else {
            return div().into_any_element();
        };
        let label = overlay.title();
        div()
            .absolute()
            .inset_0()
            .bg(gpui::black().opacity(0.14))
            .occlude()
            .flex()
            .justify_center()
            .items_start()
            .child(
                div()
                    .id("workspace-overlay")
                    .role(Role::Dialog)
                    .aria_label(label)
                    // GPUI has no setter for a modal node.
                    .a11y_synthetic_children(|builder| builder.parent_node().set_modal())
                    .mt(px(40.))
                    .max_h(relative(0.85))
                    .overflow_y_scroll()
                    .rounded_lg()
                    .shadow_lg()
                    .border_1()
                    .border_color(cx.theme().border)
                    .p_4()
                    .bg(cx.theme().background)
                    .child(label)
                    .when_some(
                        match overlay {
                            Overlay::FindRoots(panel) => Some(panel),
                            _ => None,
                        },
                        |el, panel| panel.render(el, cx),
                    )
                    .when(matches!(overlay, Overlay::Settings { .. }), |el| {
                        el.child(crate::settings_panel::render_overlay_settings(
                            self, overlay, w, cx,
                        ))
                    })
                    .when(matches!(overlay, Overlay::Shortcuts { .. }), |el| {
                        el.child(crate::shortcuts_sheet::render_overlay_shortcuts(
                            self, overlay, w, cx,
                        ))
                    })
                    .when(matches!(overlay, Overlay::Conflict { .. }), |el| {
                        el.child(crate::conflict_sheet::render_overlay_conflict(
                            self, overlay, w, cx,
                        ))
                    })
                    .when(matches!(overlay, Overlay::Password { .. }), |el| {
                        el.child(crate::password_sheet::render_overlay_password(
                            self, overlay, w, cx,
                        ))
                    })
                    .when(matches!(overlay, Overlay::Convert { .. }), |el| {
                        el.child(crate::convert_sheet::render_overlay_convert(
                            self, overlay, w, cx,
                        ))
                    })
                    .when(matches!(overlay, Overlay::ImagesPdf(_)), |el| {
                        el.child(crate::images_pdf::render_overlay_images_pdf(overlay, cx))
                    })
                    .when(matches!(overlay, Overlay::AudioJoin(_)), |el| {
                        el.child(crate::audio_join::render_overlay_audio_join(overlay, cx))
                    })
                    .when(matches!(overlay, Overlay::AudioTags(_)), |el| {
                        el.child(crate::audio_tag_sheet::render_overlay_audio_tags(
                            overlay, cx,
                        ))
                    })
                    .when(matches!(overlay, Overlay::Metadata(_)), |el| {
                        el.child(crate::metadata_sheet::render_overlay_metadata(overlay, cx))
                    })
                    .when(matches!(overlay, Overlay::Archive(_)), |el| {
                        el.child(crate::archive_sheet::render_overlay_archive(overlay, cx))
                    })
                    .when(matches!(overlay, Overlay::Jobs(_)), |el| {
                        el.child(crate::jobs_popover::render_overlay_jobs(
                            self, overlay, w, cx,
                        ))
                    })
                    .when_some(
                        match overlay {
                            Overlay::Palette { .. } => Some(()),
                            _ => None,
                        },
                        |el, ()| {
                            el.child(crate::palette::render_overlay_palette(self, overlay, w, cx))
                        },
                    )
                    .child(
                        div()
                            .id("dismiss-overlay")
                            .role(Role::Button)
                            .aria_label("Close")
                            .child("Close")
                            .map(|el| {
                                crate::ui::pressable(el, cx, move |this, w, cx| {
                                    this.close_overlay(w, cx)
                                })
                            }),
                    )
                    // A sheet handles its own Escape; this covers focus
                    // resting on the dialog itself.
                    .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, w, cx| {
                        if event.keystroke.key == "escape" && this.overlay_focus.is_focused(w) {
                            this.close_overlay(w, cx);
                            cx.stop_propagation();
                        }
                    }))
                    // A click on blank space leaves focus where it is.
                    .on_mouse_down(gpui::MouseButton::Left, |_, w, _| w.prevent_default())
                    .focus_trap("workspace-overlay", &self.overlay_focus),
            )
            .into_any_element()
    }
    /// Whether the active tab's EPUB reading surface holds a live chapter
    /// text selection (#394): the extra palette gate that keeps the Copy
    /// Selection row out until a selection exists.
    pub(crate) fn epub_selection_live(&self, cx: &App) -> bool {
        self.views
            .get(&self.state.current())
            .and_then(|v| v.as_epub())
            .is_some_and(|epub| epub.read(cx).epub_selection_live())
    }

    /// Build the shared applicability gate for the active tab (#655).
    /// Does not inspect `self.overlay`, so the menu bar can evaluate it
    /// while the palette is closed.
    pub(crate) fn command_gate<'a>(&'a self, w: &'a Window, cx: &'a App) -> CommandGate<'a> {
        let current = self.state.current();
        let active = self.state.tab(current);
        let (sniffed_json_language, pathed_json_language) = active
            .and_then(|tab| match &tab.resource {
                Resource::Editor(doc) => Some(self.json_gate_languages(*doc)),
                _ => None,
            })
            .unwrap_or_default();
        // The ExplorerSelection gate resolves exactly what the DeleteFile /
        // Duplicate / GetInfo dispatch arms act on — a focused directory
        // tab's selection first, else the visible sidebar's — so palette
        // rows and dispatch can never disagree about applicability (#306).
        let selection_files = self.selection_files(w, cx);
        let explorer_selection = selection_files
            .as_ref()
            .is_some_and(|files| !files.read(cx).selected_paths().is_empty());
        let files_gate = crate::command_registry::FilesGate {
            archive_listing: self.archive_listing_active(cx).is_some(),
            selection: explorer_selection,
            surface: self.files_surface(w, cx).is_some(),
            score: self.score_gate(current, cx),
        };
        let paged = self.views.get(&current).is_some_and(|v| v.is_large());
        let md_toolbar = self.markdown_toolbar_state(current);
        // #622: zero-I/O extension/language hint check, reusing the memoized
        // JSON gate languages resolved above.
        let convert_source = active.and_then(|tab| match &tab.resource {
            Resource::Editor(doc) => {
                let path = self.state.docs().get(doc).and_then(|d| d.path.as_deref());
                let is_json = sniffed_json_language == "json" || pathed_json_language == "json";
                Some(omni_core::convert::SourceInfo::for_editor_hint(
                    path, is_json,
                ))
            }
            Resource::Media { path, .. } => omni_core::convert::SourceInfo::from_path_hint(path),
            Resource::File(_) => self.convert_source_info(cx),
            _ => None,
        });
        let path_facts = self.command_gate_cache.borrow_mut().path_facts(active);
        let jobs = self.jobs.read(cx);
        CommandGate {
            workspace: self,
            cx,
            current,
            active,
            sniffed_json_language,
            pathed_json_language,
            active_path: self.copyable_active_path(current).map(|p| p.as_path()),
            files_gate,
            window: w,
            file_targets: Default::default(),
            selection_files: selection_files.filter(|_| explorer_selection),
            selection_gate: Default::default(),
            paged,
            md_toolbar,
            convert_source,
            slideshow_available: self.slideshow_available(cx),
            slideshow_active: self.slideshow.active(),
            has_media_tabs: self.has_media_tabs(),
            has_active_jobs: jobs.has_active(),
            has_retryable_failure: jobs.has_retryable_failure(),
            has_completed_jobs: jobs.has_completed(),
            has_reading: self.readings.contains_key(&current),
            epub_selection_live: self.epub_selection_live(cx),
            path_facts,
        }
    }

    /// The active tab's File > Export rows (#657).
    pub(crate) fn export_rows(&self, w: &Window, cx: &App) -> Vec<(&'static str, Command)> {
        let gate = self.command_gate(w, cx);
        crate::command_registry::export_rows(|command| gate.allows(command))
    }

    pub(super) fn palette_matches(&self, w: &Window, cx: &App) -> Vec<(String, Command)> {
        use crate::palette::{PaletteMode, fuzzy_matches as fuzzy};
        let gate = self.command_gate(w, cx);
        if let Some(Overlay::Palette { palette, files, .. }) = &self.overlay {
            let query = palette.match_query();
            return match palette.mode {
                PaletteMode::MoveToPane => self
                    .state
                    .layout()
                    .panes()
                    .into_iter()
                    .enumerate()
                    .filter(|(_, pane)| pane.id != self.state.active())
                    .filter_map(|(index, pane)| {
                        let label = format!("Pane {} — {}", index + 1, self.title(pane.active, cx));
                        fuzzy(&label, query).then_some((label, Command::MoveTo(pane.id)))
                    })
                    .collect(),
                PaletteMode::Tabs => self
                    .state
                    .tabs()
                    .keys()
                    .filter_map(|&id| {
                        let title = self.title(id, cx);
                        fuzzy(&title, query).then_some((title, Command::Activate(id)))
                    })
                    .collect(),
                PaletteMode::Lines => query
                    .parse::<u32>()
                    .ok()
                    .filter(|n| *n > 0)
                    .map(|n| vec![(format!("Go to line {n}"), Command::Line(n))])
                    .unwrap_or_default(),
                PaletteMode::Files => {
                    // The session recents position is the recency tier: a
                    // recent path leads an identically-matched walked one.
                    let recency = |name: &str| {
                        self.state
                            .recents()
                            .iter()
                            .position(|p| p.to_string_lossy() == name)
                    };
                    crate::palette::rank_matched(
                        query,
                        files.iter().enumerate().filter_map(|(i, path)| {
                            let name = path.to_string_lossy().into_owned();
                            fuzzy(&name, query).then_some((name, i))
                        }),
                        &recency,
                    )
                    .into_iter()
                    .take(100)
                    .map(|(name, i)| (name, Command::File(i)))
                    .collect()
                }
                PaletteMode::Intervals => self.score_intervals(query, cx),
                PaletteMode::Parts => self.score_parts(query, cx),
                PaletteMode::Commands => {
                    with_presets(query, &self.command_mru, &gate, self.preset_rows(cx))
                }
            };
        }
        with_presets("", &self.command_mru, &gate, self.preset_rows(cx))
    }
}

/// Precomputed command applicability gate for the active tab, shared by the
/// command palette and the native menu bar (#655) so both surfaces cannot
/// drift. Evaluable while the palette overlay is closed; expensive path facts
/// and untitled-buffer JSON sniffing are memoized on `Workspace`.
pub(crate) struct CommandGate<'a> {
    workspace: &'a Workspace,
    cx: &'a App,
    current: Id,
    active: Option<&'a omni_core::Tab>,
    sniffed_json_language: String,
    pathed_json_language: String,
    active_path: Option<&'a std::path::Path>,
    files_gate: crate::command_registry::FilesGate,
    window: &'a Window,
    /// Both stat every selected path, and the menu bar builds a gate on
    /// every render, so they are resolved only for rows that read them.
    file_targets: OnceCell<Vec<crate::file_target::FileTarget>>,
    selection_files: Option<gpui::Entity<crate::files::Files>>,
    selection_gate: OnceCell<crate::files::SelectionGate>,
    paged: bool,
    md_toolbar: omni_core::tab_toolbar::MarkdownToolbarState,
    convert_source: Option<omni_core::convert::SourceInfo>,
    slideshow_available: bool,
    slideshow_active: bool,
    has_media_tabs: bool,
    has_active_jobs: bool,
    has_retryable_failure: bool,
    has_completed_jobs: bool,
    has_reading: bool,
    epub_selection_live: bool,
    path_facts: crate::command_registry::GatePathFacts,
}

impl CommandGate<'_> {
    /// Whether `command` applies to the active tab right now.
    pub(crate) fn allows(&self, command: &Command) -> bool {
        (*command != Command::CloseReading || self.has_reading)
            // #394: Copy Selection only exists while a chapter selection
            // is live on the active reading surface.
            && (*command != Command::Viewer(ViewerCommand::Epub(EpubCommand::CopySelection))
                || self.epub_selection_live)
            // Document draft verbs only exist in Edit mode (#534).
            && !matches!(
                self.workspace.views.get(&self.current),
                Some(crate::tab_view::TabView::Doc(view)) if !view.read(self.cx).row_is_live(command)
            )
            && self.workspace.image_offers(command, self.cx)
            && self.workspace.export_offered(command, self.cx)
            // #462: slideshow and Zoom All rows only exist when they
            // can act — the show for its own verbs, media tabs for
            // Zoom All.
            && match command {
                Command::Slideshow(crate::slideshow::SlideshowCommand::Start) => {
                    self.slideshow_available
                }
                Command::Slideshow(_) => self.slideshow_active,
                Command::ZoomAll(_) => self.has_media_tabs,
                Command::MergeAudio => self.workspace.merge_audio_offered(self.cx),
                Command::EditAudioMetadata => self.workspace.audio_tags_offered(self.cx),
                Command::ExportSelectionMetadata(_) => {
                    self.workspace.selection_metadata_offered(self.cx)
                }
                Command::CancelCurrentJob | Command::CancelAllJobs => self.has_active_jobs,
                Command::ShowJobs => true,
                Command::RetryLastFailedJob => self.has_retryable_failure,
                Command::ClearCompletedJobs => self.has_completed_jobs,
                Command::Convert => self
                    .convert_source
                    .as_ref()
                    .is_some_and(omni_core::convert::supports_convert),
                Command::Optimize => self
                    .convert_source
                    .as_ref()
                    .is_some_and(omni_core::convert::supports_optimize),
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
            | Command::ExportSlidesImages => {
                    self.convert_source.as_ref().is_some_and(|info| {
                        crate::convert_sheet::vector_command_offers(info.format, *command)
                    })
                }
                Command::GenerateThumbnail | Command::CreateContactSheet => {
                    !self.workspace.still_sources(self.cx).is_empty()
                }
                Command::WatermarkImage => {
                    self.convert_source
                        .as_ref()
                        .is_some_and(omni_core::convert::supports_watermark)
                        || self
                            .workspace
                            .batch_transforms(self.cx)
                            .iter()
                            .any(|(_, offered)| offered == command)
                }
                Command::BatchConvert
                | Command::BatchOptimize
                | Command::CompressSelectedPdfs
                | Command::MergeSheets
                | Command::BatesNumberPdfs
                | Command::CombineImagesToPdf
                | Command::MergeSelectedPdfs
                | Command::ComparePdfs
                | Command::RunPdfPipeline => self
                    .workspace
                    .batch_transforms(self.cx)
                    .iter()
                    .any(|(_, offered)| offered == command),
                _ => true,
            }
            && (*command != Command::ToggleMarkdownOutline || self.md_toolbar.has_outline)
            && (*command != Command::ToggleMarkdownFollow || self.md_toolbar.split)
            && (!matches!(
                command,
                Command::DirectoryBack | Command::DirectoryForward | Command::DirectoryUp
            ) || self
                .workspace
                .views
                .get(&self.current)
                .and_then(|v| v.as_directory())
                .is_some_and(|dir| dir.read(self.cx).history_step(command).is_some()))
            && (!crate::files::SelectionGate::covers(command)
                || self.selection_files.as_ref().is_none_or(|files| {
                    self.selection_gate
                        .get_or_init(|| files.read(self.cx).selection_gate())
                        .allows(command)
                }))
            && !(self.paged
                && (crate::command_registry::requires_loaded_view(command)
                    || matches!(command, Command::Undo | Command::Redo)))
            // #643: these also follow a multi-selection, checked above.
            && (matches!(
                command,
                Command::GenerateThumbnail
                    | Command::CreateContactSheet
                    | Command::ExportSelectionMetadata(_)
            ) || (*command == Command::EditMetadata
                && self.workspace.batch_metadata_offered(self.cx))
                || command_applies_with_facts(
                self.active,
                Some(self.sniffed_json_language.as_str()),
                Some(self.pathed_json_language.as_str()),
                self.active_path,
                self.files_gate,
                // No export row is scoped to file targets.
                if crate::command_registry::is_export(command) {
                    &[]
                } else {
                    self.file_targets.get_or_init(|| {
                        self.workspace.resolve_file_targets(self.window, self.cx)
                    })
                },
                Some(&self.path_facts),
                command,
            ))
    }
}

/// The gated registry rows plus the applicable preset rows, ranked together.
fn with_presets(
    query: &str,
    mru: &crate::palette::CommandMru,
    gate: &CommandGate<'_>,
    presets: Vec<(String, Command)>,
) -> Vec<(String, Command)> {
    let rows = palette_iter()
        .filter(|(_, command)| gate.allows(command))
        .map(|(label, command)| (label.to_owned(), command))
        .chain(presets)
        .filter(|(label, _)| crate::palette::fuzzy_matches(label, query));
    crate::palette::rank_matched(query, rows, &|name: &str| mru.rank(name))
}
