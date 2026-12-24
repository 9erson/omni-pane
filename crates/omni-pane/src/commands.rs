// Targeted imports (replacing the crate-root glob).
use std::path::PathBuf;

use super::{Preferences, Workspace, open_window, settings_file};
use gpui::prelude::{
    FluentBuilder as _, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _,
};
use gpui::{
    Action, App, AppContext as _, AsKeystroke as _, ClipboardItem, Context, Entity, KeyBinding,
    KeyContext, Keystroke, Menu, MenuItem, OsAction, PathPromptOptions, PromptLevel,
    SystemMenuType, Window, div, px, relative,
};
use gpui_component::{
    ActiveTheme, Root,
    input::{InputEvent, InputState},
    kbd::Kbd,
};
use omni_core::{Direction, Id, Resource, Settings};
use serde::Deserialize;

use crate::command_registry::{
    CONTEXT_BINDINGS, GLOBAL_SHORTCUTS, command_applies, label_context, palette_iter, palette_label,
};
use crate::viewer_commands::{AudioCommand, ViewerCommand};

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
    ReadingView,
    CompareSaved,
    CloseReading,
    Export(omni_core::export::Export),
    FormatJson,
    MinifyJson,
    ValidateJson,
    CheckSchema,
    ShowJsonTree,
    EditMarkdownSource,
    PreviewMarkdown,
    SplitMarkdown,
    ToggleMarkdownOutline,
    ToggleMarkdownFollow,
    EditJsonSource,
    /// Run the active file-backed `.py` document in a fresh terminal tab.
    RunPythonScript,
    CloseFindRoots,
    /// EPUB reading surface navigation (#383): previous chapter of the
    /// active tab's reader, clamped at the start. Registered under
    /// `EpubReader`; keyboard, palette and the reader context menu share it.
    PreviousChapter,
    /// EPUB reading surface navigation (#383): next chapter of the active
    /// tab's reader, clamped at the end.
    NextChapter,
    /// EPUB reading surface export (#384): write the whole book as a
    /// bounded PDF to a user-chosen new path. Registered under
    /// `EpubReader`; toolbar, keyboard, palette and the reader context menu
    /// share it.
    ExportEpubPdf,
    /// EPUB reading-surface copy (#394): copy the live chapter text
    /// selection to the clipboard in reading order. Registered under
    /// `EpubReader` with ⌘C outside focused inputs; a silent no-op without
    /// a selection, and the palette/context-menu row only shows while a
    /// selection exists. The surface stays read-only — this never dirties
    /// the tab or writes the book.
    CopyEpubSelection,
    /// EPUB focused reading view (#395): flip the active tab's per-tab
    /// reader between the default chapter-picker surface and the opt-in
    /// distraction-free reading column. Registered under `EpubReader` with
    /// no default keybinding; runtime-only, so the mode is never persisted
    /// and toggling never changes the chapter or clears a live selection.
    ToggleFocusedReading,
    /// EPUB reading-surface exports (#398): write the whole book or the
    /// current chapter as plain text or Markdown to a user-chosen new path,
    /// straight from the pager seam's per-chapter extraction. Registered
    /// under `EpubReader`; palette, the reader context menu and the
    /// shortcuts cheatsheet share it. No default keybinding.
    ExportEpubText(EpubExportScope),
    ExportEpubMarkdown(EpubExportScope),

    /// EPUB per-book reader preferences (#396): bounded font-size stepping,
    /// family cycling within the installed bounded list, and the
    /// Light/Dark/Sepia reader appearance. Registered under `EpubReader`
    /// with no default keybinding; changes apply to the chapter body in
    /// both modes and persist debounced in the book's atomic sidecar. The
    /// app-wide appearance setting never moves.
    IncreaseReaderFontSize,
    DecreaseReaderFontSize,
    CycleReaderFontFamily,
    CycleReaderAppearance,

    Viewer(crate::viewer_commands::ViewerCommand),
}

/// Scope of an EPUB text/Markdown export (#398): the whole book in reading
/// order, or the chapter the reading surface is currently showing.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
pub(super) enum EpubExportScope {
    Book,
    Chapter,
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

    /// Export the active EPUB book as a bounded PDF (#384). Same
    /// no-clobber flow as [`Self::export_snapshot`]: a user-chosen new
    /// path, pagination plus serialization on the background executor, and
    /// a completion toast carrying the page, skipped-chapter, replacement
    /// and truncation counts. A book with zero readable chapters refuses
    /// with a clear toast and writes no file.
    fn export_epub_pdf(
        &self,
        directory: PathBuf,
        suggested: &str,
        path: PathBuf,
        plan: Vec<(String, String)>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.export_epub_file(
            directory,
            suggested.to_owned(),
            move |dest| {
                let export = omni_core::pager::export_book_pdf(
                    &path,
                    &plan,
                    &std::sync::atomic::AtomicBool::new(false),
                )?;
                omni_core::export::write_copy(&dest, &export.bytes)?;
                Ok(omni_core::epub_pdf::export_summary(&export))
            },
            w,
            cx,
        );
    }

    /// Export the active EPUB book or its current chapter as plain text or
    /// Markdown (#398). Same no-clobber flow as the PDF export: a
    /// user-chosen new path, extraction plus the write on the background
    /// executor, and a completion toast carrying the exported and skipped
    /// chapter counts. A book with zero readable chapters refuses with a
    /// clear toast and writes no file.
    fn export_epub_text(
        &self,
        directory: PathBuf,
        suggested: String,
        path: PathBuf,
        plan: Vec<(String, String)>,
        chapter: Option<usize>,
        format: omni_core::pager::EpubTextFormat,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.export_epub_file(
            directory,
            suggested,
            move |dest| {
                let cancelled = std::sync::atomic::AtomicBool::new(false);
                let export = match chapter {
                    Some(index) => omni_core::pager::export_chapter_text(
                        &path, index, &plan, format, &cancelled,
                    )?,
                    None => omni_core::pager::export_book_text(&path, &plan, format, &cancelled)?,
                };
                omni_core::export::write_copy(&dest, &export.bytes)?;
                Ok(omni_core::pager::text_export_summary(&export))
            },
            w,
            cx,
        );
    }

    /// The save-dialog + no-clobber + background-write flow shared by every
    /// EPUB export (#384/#398): the native save panel opens first, then
    /// `convert` runs on the background executor with the chosen path and
    /// produces the completion-summary string; only a successful conversion
    /// writes anything, through the never-overwrite [`omni_core::export::write_copy`].
    fn export_epub_file(
        &self,
        directory: PathBuf,
        suggested: String,
        convert: impl FnOnce(PathBuf) -> anyhow::Result<String> + Send + 'static,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let answer = cx.prompt_for_new_path(&directory, Some(suggested.as_str()));
        cx.spawn_in(w, async move |weak, cx| {
            let Ok(Ok(Some(dest))) = answer.await else {
                return;
            };
            let result = cx
                .background_executor()
                .spawn(async move { convert(dest) })
                .await;
            let _ = weak.update(cx, |this, cx| {
                let message = match result {
                    Ok(summary) => summary,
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
                self.report_toast(format!("Invalid JSON at {err}; buffer unchanged"), cx);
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
    },
    /// Keyboard Shortcuts cheatsheet with its focused filter field. The sheet
    /// itself is rebuilt each render from the registry + Settings overrides.
    Shortcuts {
        filter: Entity<InputState>,
    },
    FindRoots(crate::find_roots::FindRootsPanel),
}
pub(super) fn parse_settings(s: &str) -> anyhow::Result<Settings> {
    Settings::parse(s)
}

pub(super) fn install(cx: &mut App) {
    let shortcuts = &cx.global::<Preferences>().0.shortcuts;
    let mut new_defaults = Vec::new();
    let mut bindings = Vec::new();
    for &(default, command, low_precedence) in GLOBAL_SHORTCUTS {
        let name = format!("{command:?}");
        let custom = shortcuts.get(&name).filter(|key| valid_shortcut(key));
        let key = custom.map_or(default, String::as_str);
        let binding = KeyBinding::new(key, Run { command }, None);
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
    cx.bind_keys(
        new_defaults
            .into_iter()
            .chain(bindings)
            .chain(context_bindings)
            .chain(find_roots_bindings),
    );
    // Install the native macOS menu bar immediately after the key bindings
    // register: GPUI resolves each item's right-aligned key equivalent from
    // the keymap at this moment, so a re-install (Settings refresh) re-syncs
    // the displayed shortcuts with the live overrides.
    refresh_native_menus(cx);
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

/// Translate the GPUI-free [`crate::menu_bar`] descriptor into GPUI menus.
/// Every item carries the shared `Run` action — the single dispatch path used
/// by shortcuts, the palette and context menus — and GPUI fills each item's
/// key equivalent from the live keymap. OS-integrated Edit verbs additionally
/// map to their AppKit selectors (`cut:`, `copy:`, `paste:`, `selectAll:`).
fn build_menus() -> Vec<Menu> {
    crate::menu_bar::menu_bar()
        .iter()
        .map(|menu| Menu {
            name: menu.label.into(),
            items: render_menu_entries(menu.items),
        })
        .collect()
}

fn render_menu_entries(entries: &'static [crate::menu_bar::MenuEntry]) -> Vec<MenuItem> {
    use crate::menu_bar::{MenuEntry, OsEdit};
    entries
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
                name: (*label).into(),
                items: render_menu_entries(items),
            }),
            MenuEntry::OpenWithMenu => open_with_menu_item(),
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
            .all(|part| Keystroke::parse(part).is_ok())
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
            Command::MoveTab => {
                self.run(Command::Palette, w, cx);
                if let Some(Overlay::Palette { input, palette, .. }) = &self.overlay {
                    input.update(cx, |input, cx| input.set_value("move to pane ", w, cx));
                    let mut p = palette.clone();
                    p.seed(crate::palette::PaletteMode::MoveToPane, "");
                    if let Some(Overlay::Palette { palette, .. }) = &mut self.overlay {
                        *palette = p;
                    }
                }
            }
            Command::MoveTo(pane) => {
                if self.state.layout().panes().iter().any(|p| p.id == pane)
                    && pane != self.state.active()
                {
                    self.state.move_tab_to_pane(self.state.current(), pane);
                    self.sort_pins();
                    self.changed(cx);
                }
            }
            Command::NewWindow => open_window(None, vec![], cx),
            // Closing the window deletes clean sessions. Quit instead lets each
            // workspace persist its layout through its on_app_quit callback.
            Command::Quit => cx.quit(),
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
                    false,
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
                    false,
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
                if let Some(audio_cmd) = self.audio_edit_verb(cmd, w, cx) {
                    self.run(Command::Viewer(ViewerCommand::Audio(audio_cmd)), w, cx);
                } else if let Some(pdf_cmd) = self.pdf_edit_verb(cmd, w, cx) {
                    self.run(Command::Viewer(ViewerCommand::Pdf(pdf_cmd)), w, cx);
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
                    w.focus(&self.explorer_focus(cx));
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
                w.focus(&self.explorer_focus(cx));
                self.changed(cx);
            }
            Command::Inspector => {
                self.state.toggle_inspector();
                self.changed(cx);
            }
            Command::CloseFindRoots => {
                if matches!(self.overlay, Some(Overlay::FindRoots { .. })) {
                    self.overlay = None;
                    self.focus_current(w, cx);
                    cx.stop_propagation();
                    cx.notify();
                }
            }
            Command::DeleteFile => {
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
                    self.inspected = None;
                    self.inspected_multi = Some(paths);
                } else {
                    self.inspected_multi = None;
                    self.inspected = paths.first().map(|p| p.to_path_buf());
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
                    self.report_toast(crate::finder_reveal::reveal_failure_message(existing), cx);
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
                            self.report_toast(crate::open_with::failure_message(&files), cx);
                        }
                    }
                }
                #[cfg(not(target_os = "macos"))]
                if let Err(err) = omni_core::external_open::open_with_default(&files[0]) {
                    self.report_toast(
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
                        self.report_toast(crate::open_with::failure_message(&files), cx);
                    }
                }
                #[cfg(not(target_os = "macos"))]
                let _ = index;
            }
            Command::EditMarkdownSource
            | Command::PreviewMarkdown
            | Command::SplitMarkdown
            | Command::EditJsonSource
            | Command::ShowJsonTree => self.switch_preview(cmd, w, cx),
            Command::ToggleMarkdownOutline => self.toggle_markdown_outline(cx),
            Command::ToggleMarkdownFollow => self.toggle_markdown_follow(cx),
            Command::FindAcrossRoots => crate::find_roots::FindRootsPanel::open_on(self, w, cx),
            Command::Palette | Command::FindFile | Command::Settings | Command::Shortcuts => {
                // Preserve which Explorer surface (sidebar or directory tab)
                // holds focus when the palette opens: palette execution moves
                // focus to the palette input, and Copy Path must still
                // resolve the Explorer-focused selection.
                if matches!(cmd, Command::Palette | Command::FindFile) {
                    self.palette_files_focus = self.focused_files(w, cx);
                    self.palette_prior_focus = w.focused(cx);
                }
                self.overlay = Some(if matches!(cmd, Command::Palette | Command::FindFile) {
                    let input = cx.new(|cx| {
                        let mut field =
                            InputState::new(w, cx).placeholder("Commands, @ tabs, / files, : line");
                        if matches!(cmd, Command::FindFile) {
                            field.set_value("/", w, cx);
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
                    let search = cx.new(|cx| InputState::new(w, cx).placeholder("Search settings"));
                    cx.subscribe_in(&search, w, |_, _, _: &InputEvent, _, cx| cx.notify())
                        .detach();
                    let bindings = GLOBAL_SHORTCUTS
                        .iter()
                        .map(|&(default, command, _)| {
                            let value = self
                                .settings
                                .shortcuts
                                .get(&format!("{command:?}"))
                                .cloned()
                                .unwrap_or_else(|| default.to_owned());
                            let input = cx.new(|cx| {
                                let mut input = InputState::new(w, cx);
                                input.set_value(value, w, cx);
                                input
                            });
                            cx.subscribe_in(&input, w, |_, _, _: &InputEvent, _, cx| cx.notify())
                                .detach();
                            input
                        })
                        .collect();
                    search.update(cx, |field, cx| field.focus(w, cx));
                    Overlay::Settings { search, bindings }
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
                            this.report_toast(result.unwrap_or_else(|e| e.to_string()), cx);
                        }
                    });
                })
                .detach();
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
                    false,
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
                    false,
                ) {
                    return;
                }
                if let Some(crate::tab_view::TabView::Browser(browser)) = self.views.get(&current) {
                    browser.update(cx, |browser, cx| browser.run_command(nav, w, cx));
                }
            }
            Command::NextChapter | Command::PreviousChapter => {
                // EPUB reading-surface navigation (#383): the applicability
                // guard scopes the commands to paged EPUB tabs, so the same
                // registry row is a no-op everywhere else.
                let current = self.state.current();
                let active = self.state.tab(current);
                if !command_applies(
                    active,
                    None,
                    None,
                    None,
                    false,
                    &[],
                    &cmd,
                    self.epub_reader_active(cx),
                ) {
                    return;
                }
                if let Some(crate::tab_view::TabView::Large(view)) = self.views.get(&current) {
                    view.update(cx, |large, cx| large.chapter_command(cmd, cx));
                }
            }
            Command::ExportEpubPdf => {
                // #384: same EPUB-tab gate as chapter navigation, then the
                // whole-book plan comes from the reading surface's reader
                // state; the prompt, background write and summary toast run
                // in the workspace like every other no-clobber export.
                let current = self.state.current();
                let active = self.state.tab(current);
                if !command_applies(
                    active,
                    None,
                    None,
                    None,
                    false,
                    &[],
                    &cmd,
                    self.epub_reader_active(cx),
                ) {
                    return;
                }
                let Some(crate::tab_view::TabView::Large(view)) = self.views.get(&current) else {
                    return;
                };
                let Some(plan) = view.read(cx).epub_export_plan() else {
                    return;
                };
                let Some(path) = self.path(current) else {
                    return;
                };
                let directory = path
                    .parent()
                    .map(|p| p.to_owned())
                    .unwrap_or_else(crate::home);
                let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("book");
                self.export_epub_pdf(directory, &format!("{stem}.pdf"), path.clone(), plan, w, cx);
            }
            Command::CopyEpubSelection => {
                // #394: same EPUB-tab gate as chapter navigation, plus the
                // reading surface's own live-selection gate (the registry
                // row only exists while a selection does). Empty or cleared
                // selection: silent no-op, no toast.
                let current = self.state.current();
                let active = self.state.tab(current);

                if !command_applies(
                    active,
                    None,
                    None,
                    None,
                    false,
                    &[],
                    &cmd,
                    self.epub_reader_active(cx),
                ) {
                    return;
                }
                if let Some(crate::tab_view::TabView::Large(view)) = self.views.get(&current) {
                    view.update(cx, |large, cx| large.copy_epub_selection(cx));
                }
            }
            Command::ToggleFocusedReading => {
                // #395: same EPUB-tab gate as chapter navigation (live
                // reader presence, never the extension). The flip is
                // runtime-only reader state — chapter and selection are
                // untouched — so the dispatch is a plain view update.
                let current = self.state.current();
                let active = self.state.tab(current);
                if !command_applies(
                    active,
                    None,
                    None,
                    None,
                    false,
                    &[],
                    &cmd,
                    self.epub_reader_active(cx),
                ) {
                    return;
                }
                if let Some(crate::tab_view::TabView::Large(view)) = self.views.get(&current) {
                    view.update(cx, |large, cx| large.toggle_epub_focused(cx));
                }
            }
            Command::ExportEpubText(scope) | Command::ExportEpubMarkdown(scope) => {
                // #398: same EPUB-tab gate as the PDF export; the plan comes
                // from the reading surface's reader state, and the
                // chapter-scoped rows take the surface's current chapter.
                // Text and Markdown come straight from the pager seam's
                // per-chapter extraction; the save dialog, no-clobber write,
                // background conversion and summary toast are shared with
                // the PDF flow.
                let current = self.state.current();
                let active = self.state.tab(current);
                let format = match cmd {
                    Command::ExportEpubText(_) => omni_core::pager::EpubTextFormat::Text,
                    _ => omni_core::pager::EpubTextFormat::Markdown,
                };
                if !command_applies(
                    active,
                    None,
                    None,
                    None,
                    false,
                    &[],
                    &cmd,
                    self.epub_reader_active(cx),
                ) {
                    return;
                }
                let Some(crate::tab_view::TabView::Large(view)) = self.views.get(&current) else {
                    return;
                };
                let Some(plan) = view.read(cx).epub_export_plan() else {
                    return;
                };
                let current_index = view.read(cx).reader().map(|reader| reader.current);
                let current_title = view.read(cx).reader().and_then(|reader| {
                    reader
                        .chapters
                        .get(reader.current)
                        .map(|ch| ch.title.clone())
                });
                let Some(path) = self.path(current) else {
                    return;
                };
                let directory = path
                    .parent()
                    .map(|p| p.to_owned())
                    .unwrap_or_else(crate::home);
                let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("book");
                let ext = format.extension();
                let suggested = match scope {
                    EpubExportScope::Book => format!("{stem}.{ext}"),
                    EpubExportScope::Chapter => {
                        let title = current_title
                            .unwrap_or_else(|| "chapter".to_owned())
                            .replace(['/', ':'], " ");
                        format!("{stem} - {title}.{ext}")
                    }
                };
                let chapter = match scope {
                    EpubExportScope::Book => None,
                    EpubExportScope::Chapter => current_index,
                };
                self.export_epub_text(
                    directory,
                    suggested,
                    path.clone(),
                    plan,
                    chapter,
                    format,
                    w,
                    cx,
                );
            }
            Command::IncreaseReaderFontSize
            | Command::DecreaseReaderFontSize
            | Command::CycleReaderFontFamily
            | Command::CycleReaderAppearance => {
                // #396: same EPUB-tab gate as chapter navigation (live
                // reader presence, never the extension). The omni-core
                // model owns the bounded stepping and validation; a real
                // change schedules the debounced atomic sidecar save.
                let current = self.state.current();
                let active = self.state.tab(current);
                if !command_applies(
                    active,
                    None,
                    None,
                    None,
                    false,
                    &[],
                    &cmd,
                    self.epub_reader_active(cx),
                ) {
                    return;
                }
                if let Some(crate::tab_view::TabView::Large(view)) = self.views.get(&current) {
                    view.update(cx, |large, cx| large.reader_pref_command(cmd, cx));
                }
            }
            Command::Viewer(viewer_command) => {
                // Image transform presets execute in the shell against the
                // tab's source path; every other viewer verb dispatches to
                // its owning view. The command↔preset bijection lives in
                // `ImageViewCommand::preset`.
                if let crate::viewer_commands::ViewerCommand::Image(image_cmd) = viewer_command
                    && let Some(preset) = image_cmd.preset()
                {
                    self.run_image_transform(preset, w, cx);
                    return;
                }
                let current = self.state.current();
                let active = self.state.tab(current);
                if !command_applies(
                    active,
                    None,
                    None,
                    None,
                    false,
                    &[],
                    &Command::Viewer(viewer_command),
                    false,
                ) {
                    return;
                }
                if let Some(view) = self.views.get(&current) {
                    view.dispatch_viewer_command(viewer_command, w, cx);
                }
            }
        }
    }
    /// Run an image transform preset end to end: gate on the source format,
    /// refuse over-cap sources with a clear pill, then decode/encode on the
    /// background executor and report the sibling output path. The source
    /// file is never modified; an occupied name picks the next numbered
    /// sibling via `output_path`. Execution dispatches through
    /// `media_transforms::apply_preset`.
    fn run_image_transform(
        &mut self,
        preset: omni_core::media_transforms::MediaPreset,
        w: &mut Window,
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
        let Some(output) = omni_core::media_transforms::output_path(&path, preset) else {
            return;
        };
        let op_label = preset.slug();
        let source = path.clone();
        let output_path = output.clone();
        let work = cx.background_executor().spawn(async move {
            omni_core::media_transforms::apply_preset(&source, &output, preset)
        });
        cx.spawn_in(w, async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(message) => this.report_toast(message, cx),
                Err(error) => {
                    omni_core::observability::error(
                        "omni_pane::commands",
                        "media_transform_failed",
                        format!("Media transform failed: {error}"),
                        Some(serde_json::json!({
                            "op": op_label,
                            "output": output_path.display().to_string(),
                            "error": &error,
                        })),
                    );
                    this.report_toast(format!("Transform failed: {error}"), cx)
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
        // The log level applies live through the global logger; the file and
        // stderr sinks only re-open at next launch.
        omni_core::observability::set_level(settings.log_level);
        cx.set_global(Preferences(settings));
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
                    Some(focus) => w.focus(&focus),
                    None => self.focus_current(w, cx),
                }
            }
            self.run_with_targets(cmd, targets, w, cx);
        }
        if self.overlay.is_none() {
            self.palette_files_focus = None;
            // An inline create/rename input opened by the command keeps
            // keyboard focus.
            if !matches!(cmd, Command::Quit) && !self.inline_edit_focused(w, cx) {
                self.focus_current(w, cx);
            }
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
    pub(super) fn render_overlay(&self, w: &Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let Some(overlay) = &self.overlay else {
            return div().into_any_element();
        };
        let label = match overlay {
            Overlay::Palette { .. } => "Commands",
            Overlay::Settings { .. } => "Settings",
            Overlay::Shortcuts { .. } => "Keyboard Shortcuts",
            Overlay::FindRoots { .. } => "Find & Replace Across Roots",
        };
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
                            .child("Close")
                            .on_click(cx.listener(|this, _, w, cx| {
                                this.overlay = None;
                                this.palette_files_focus = None;
                                this.focus_current(w, cx);
                            })),
                    ),
            )
            .into_any_element()
    }
    /// Whether the active tab currently hosts an EPUB reading surface.
    ///
    /// Mirrors the reading surface's own classification (the pager's
    /// mimetype detection), so the registry's `EpubReader` scope gate can
    /// never disagree with the live reader (#380).
    fn epub_reader_active(&self, cx: &App) -> bool {
        self.views
            .get(&self.state.current())
            .and_then(|v| v.as_large())
            .is_some_and(|large| large.read(cx).reader().is_some())
    }

    /// Whether the active tab's EPUB reading surface holds a live chapter
    /// text selection (#394) — the extra gate on top of `epub_reader_active`
    /// that keeps the Copy Selection registry row out of the palette and
    /// reader context menu until a selection exists.
    pub(crate) fn epub_selection_live(&self, cx: &App) -> bool {
        self.views
            .get(&self.state.current())
            .and_then(|v| v.as_large())
            .is_some_and(|large| large.read(cx).epub_selection_live())
    }

    pub(super) fn palette_matches(&self, w: &Window, cx: &App) -> Vec<(String, Command)> {
        use crate::palette::{PaletteMode, fuzzy_matches as fuzzy};
        // The active tab's ownership gate, shared by every Commands-mode
        // path: viewer verbs defer to the owner-applicability function and
        // editor verbs to the tab-kind checks below.
        let active = self.state.tab(self.state.current());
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
            selection: explorer_selection,
            surface: self.files_surface(w, cx).is_some(),
        };
        let file_targets = self.resolve_file_targets(w, cx);
        let paged = self
            .views
            .get(&self.state.current())
            .is_some_and(|v| v.is_large());
        let epub_reader_active = self.epub_reader_active(cx);
        let md_toolbar = self.markdown_toolbar_state(self.state.current());
        let gate = |command: &Command| {
            (*command != Command::CloseReading || self.readings.contains_key(&self.state.current()))
                // #394: Copy Selection only exists while a chapter selection
                // is live on the active reading surface.
                && (*command != Command::CopyEpubSelection || self.epub_selection_live(cx))
                && (*command != Command::ToggleMarkdownOutline || md_toolbar.has_outline)
                && (*command != Command::ToggleMarkdownFollow || md_toolbar.split)
                && (!matches!(
                    command,
                    Command::DirectoryBack | Command::DirectoryForward | Command::DirectoryUp
                ) || self
                    .views
                    .get(&self.state.current())
                    .and_then(|v| v.as_directory())
                    .is_some_and(|dir| dir.read(cx).history_step(command).is_some()))
                && selection_files
                    .as_ref()
                    .is_none_or(|files| files.read(cx).selection_allows(command))
                && !(paged
                    && (crate::command_registry::requires_loaded_view(command)
                        || matches!(command, Command::Undo | Command::Redo)))
                && command_applies(
                    active,
                    Some(sniffed_json_language.as_str()),
                    Some(pathed_json_language.as_str()),
                    self.copyable_active_path(self.state.current())
                        .map(|p| p.as_path()),
                    files_gate,
                    &file_targets,
                    command,
                    epub_reader_active,
                )
        };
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
                PaletteMode::Commands => palette_matches(query, &self.command_mru)
                    .into_iter()
                    .filter(|(_, c)| gate(c))
                    .collect(),
            };
        }
        palette_matches("", &self.command_mru)
            .into_iter()
            .filter(|(_, c)| gate(c))
            .collect()
    }
}

fn palette_matches(query: &str, mru: &crate::palette::CommandMru) -> Vec<(String, Command)> {
    crate::palette::rank_matched(query, palette_iter(), &|name: &str| mru.rank(name))
}
