// Targeted imports (replacing the crate-root glob).
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use super::{Preferences, View, Workspace, open_window, settings_file};
use gpui::prelude::{
    FluentBuilder as _, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _,
};
use gpui::{
    Action, App, AppContext as _, AsKeystroke as _, Context, Entity, KeyBinding, KeyContext,
    KeyDownEvent, Keystroke, PathPromptOptions, Window, div, px, relative,
};
use gpui_component::{
    ActiveTheme, Root,
    input::{Input, InputEvent, InputState},
    kbd::Kbd,
};
use omni_core::{Direction, Document, Id, Layout, MediaState, Pane, Resource, Settings, Tab};
use serde::Deserialize;

use crate::viewer_commands::viewer_command_applies;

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
    /// Window-scoped Zen focus toggle (render-time collapse).
    Zen,
    Explorer,
    Inspector,
    Palette,
    FindFile,
    Settings,
    FindAcrossRoots,
    OpenFile,
    OpenFolder,
    Save,
    Activate(Id),
    Line(u32),
    File(usize),
    MoveTab,
    MoveTo(Id),
    FormatJson,
    MinifyJson,
    ValidateJson,
    ShowJsonTree,
    EditMarkdownSource,
    PreviewMarkdown,
    CloseFindRoots,
    Viewer(crate::viewer_commands::ViewerCommand),
}

impl Workspace {
    /// Rewrite a JSON buffer through `transform`, reporting the outcome on the
    /// transient message surface. A parse failure leaves the buffer untouched.
    fn rewrite_json(
        &mut self,
        doc: Id,
        text: &str,
        transform: fn(&str) -> Result<String, (usize, usize)>,
        done: &'static str,
        w: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        match transform(text) {
            Ok(rewritten) => {
                self.rewrite_editor_buffer(doc, rewritten, w, cx);
                self.report_toast(done, cx);
            }
            Err((line, column)) => {
                self.report_toast(
                    format!("Invalid JSON at line {line}, column {column}; buffer unchanged"),
                    cx,
                );
            }
        }
    }
}

/// Whether buffer content sniffs as JSON: the first non-whitespace
/// character is `{` or `[`. The scratchpad admission path of the JSON
/// gate — content alone, no path required.
pub(crate) fn json_content_sniffs(content: &str) -> bool {
    content.trim_start().starts_with(['{', '['])
}

/// Whether a JSON command applies to the tab: only when the tab resolves to
/// an editor whose gate language is JSON. Oversized (paged read-only) and
/// binary files never open as editors, so they never qualify either.
fn json_command_applies(tab: Option<&Tab>, language: &str) -> bool {
    // The language arrives through the accessor; JSON qualifies because
    // its table entry says so — no string special case here.
    let json = omni_core::languages::language_by_id("json").map(|l| l.id);
    matches!(
        tab,
        Some(Tab {
            resource: Resource::Editor(_),
            ..
        })
    ) && json.is_some_and(|id| id == language)
}
#[derive(Clone, Debug, Deserialize, PartialEq, Action)]
#[action(namespace = omni, no_json)]
pub(super) struct Run {
    pub command: Command,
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
    FindRoots {
        search: Entity<InputState>,
        replace: Entity<InputState>,
        case_sensitive: bool,
        searching: bool,
        results: Option<crate::find_roots::ScanOutcome>,
        /// The query the current results belong to; Enter re-scans when the
        /// query has changed since, and jumps to the selected match when not.
        results_for: Option<String>,
        /// Index into the results' flat match list for keyboard activation.
        selected: usize,
        /// Per-file Replace All outcomes from the last staging run.
        summary: Option<Vec<(PathBuf, crate::find_roots::ReplaceDecision)>>,
    },
}
pub(super) fn parse_settings(s: &str) -> anyhow::Result<Settings> {
    Settings::parse(s)
}
/// Build the Find & Replace Across Roots overlay: search and replace fields
/// with the cursor (and focus) in the search field. Nothing about this
/// panel persists into session restore — the overlay dies with the window.
/// Group a flat match stream into consecutive per-file buckets, preserving
/// order. Shared by the results render and Replace All's staging loop.
fn group_matches<T: Clone>(matches: impl Iterator<Item = (PathBuf, T)>) -> Vec<(PathBuf, Vec<T>)> {
    let mut groups: Vec<(PathBuf, Vec<T>)> = Vec::new();
    for (path, item) in matches {
        match groups.last_mut() {
            Some((group_path, items)) if *group_path == path => items.push(item),
            _ => groups.push((path, vec![item])),
        }
    }
    groups
}
pub(super) fn find_roots_overlay(w: &mut Window, cx: &mut App) -> Overlay {
    let search = cx.new(|cx| InputState::new(w, cx).placeholder("Find across all roots"));
    let replace = cx.new(|cx| InputState::new(w, cx).placeholder("Replace with"));
    let overlay = Overlay::FindRoots {
        search: search.clone(),
        replace,
        case_sensitive: false,
        searching: false,
        results: None,
        results_for: None,
        selected: 0,
        summary: None,
    };
    search.update(cx, |input, cx| input.focus(w, cx));
    overlay
}
pub(super) fn shortcut_defaults() -> [(&'static str, Command); 38] {
    [
        ("ctrl-tab", Command::NextTab),
        ("ctrl-shift-tab", Command::PreviousTab),
        ("cmd-n", Command::NewWindow),
        ("cmd-q", Command::Quit),
        ("cmd-shift-s", Command::SaveAs),
        ("cmd-alt-shift-right", Command::SplitRight),
        ("cmd-alt-shift-down", Command::SplitDown),
        ("cmd-alt-shift-left", Command::SplitLeft),
        ("cmd-alt-shift-up", Command::SplitUp),
        ("ctrl-1", Command::JumpToTab(1)),
        ("ctrl-2", Command::JumpToTab(2)),
        ("ctrl-3", Command::JumpToTab(3)),
        ("ctrl-4", Command::JumpToTab(4)),
        ("ctrl-5", Command::JumpToTab(5)),
        ("ctrl-6", Command::JumpToTab(6)),
        ("ctrl-7", Command::JumpToTab(7)),
        ("ctrl-8", Command::JumpToTab(8)),
        ("ctrl-9", Command::JumpToLastTab),
        ("cmd-shift-t", Command::ReopenClosedTab),
        ("cmd-alt-z", Command::Zen),
        ("cmd-alt-left", Command::FocusPaneLeft),
        ("cmd-alt-right", Command::FocusPaneRight),
        ("cmd-alt-up", Command::FocusPaneUp),
        ("cmd-alt-down", Command::FocusPaneDown),
        ("ctrl-alt-right", Command::FocusNextPane),
        ("ctrl-alt-left", Command::FocusPreviousPane),
        ("cmd-b", Command::Explorer),
        ("cmd-alt-b", Command::Inspector),
        ("cmd-j", Command::Terminal),
        ("cmd-shift-b", Command::Browser),
        ("cmd-k", Command::Palette),
        ("cmd-p", Command::FindFile),
        ("cmd-shift-f", Command::FindAcrossRoots),
        ("cmd-t", Command::NewTab),
        ("cmd-w", Command::Close),
        ("cmd-s", Command::Save),
        ("cmd-o", Command::OpenFile),
        ("cmd-,", Command::Settings),
    ]
}
/// Edit Source applies only to a Markdown preview tab: a media tab whose
/// state is the Markdown reading view.
pub(super) fn edit_markdown_applies(tab: Option<&Tab>) -> bool {
    matches!(
        tab,
        Some(Tab {
            resource: Resource::Media {
                state: MediaState::Markdown {},
                ..
            },
            ..
        })
    )
}

/// Preview applies only to an editor tab whose document path has a
/// Markdown extension — classification and highlighting agree through the
/// same extension vocabulary.
pub(super) fn preview_markdown_applies(tab: Option<&Tab>, path: Option<&Path>) -> bool {
    matches!(
        tab,
        Some(Tab {
            resource: Resource::Editor(_),
            ..
        })
    ) && path.is_some_and(|p| omni_core::viewer::markdown_format_from_extension(p).is_some())
}

fn image_viewer_bindings() -> [(&'static str, Command); 10] {
    use crate::viewer_commands::{ImageViewCommand, ViewerCommand};
    let image = |c| Command::Viewer(ViewerCommand::Image(c));
    [
        ("shift-=", image(ImageViewCommand::ZoomIn)),
        ("=", image(ImageViewCommand::ZoomIn)),
        ("+", image(ImageViewCommand::ZoomIn)),
        ("-", image(ImageViewCommand::ZoomOut)),
        ("cmd-0", image(ImageViewCommand::ZoomFit)),
        ("cmd-1", image(ImageViewCommand::ZoomActual)),
        ("up", image(ImageViewCommand::PanUp)),
        ("down", image(ImageViewCommand::PanDown)),
        ("left", image(ImageViewCommand::PanLeft)),
        ("right", image(ImageViewCommand::PanRight)),
    ]
}
fn pdf_viewer_bindings() -> [(&'static str, Command, &'static str); 23] {
    use crate::viewer_commands::{PdfCommand, ViewerCommand};
    let pdf = |c| Command::Viewer(ViewerCommand::Pdf(c));
    [
        (
            "pageup",
            pdf(PdfCommand::PreviousPage),
            "PdfViewer && !Input",
        ),
        ("left", pdf(PdfCommand::PreviousPage), "PdfViewer && !Input"),
        ("pagedown", pdf(PdfCommand::NextPage), "PdfViewer && !Input"),
        ("right", pdf(PdfCommand::NextPage), "PdfViewer && !Input"),
        ("cmd-shift-=", pdf(PdfCommand::ZoomIn), "PdfViewer"),
        ("cmd-=", pdf(PdfCommand::ZoomIn), "PdfViewer"),
        ("cmd-+", pdf(PdfCommand::ZoomIn), "PdfViewer"),
        ("shift-=", pdf(PdfCommand::ZoomIn), "PdfViewer && !Input"),
        ("=", pdf(PdfCommand::ZoomIn), "PdfViewer && !Input"),
        ("+", pdf(PdfCommand::ZoomIn), "PdfViewer && !Input"),
        ("cmd--", pdf(PdfCommand::ZoomOut), "PdfViewer"),
        ("-", pdf(PdfCommand::ZoomOut), "PdfViewer && !Input"),
        ("cmd-0", pdf(PdfCommand::ZoomFit), "PdfViewer"),
        ("cmd-1", pdf(PdfCommand::ZoomActual), "PdfViewer"),
        ("cmd-f", pdf(PdfCommand::OpenFind), "PdfViewer"),
        ("enter", pdf(PdfCommand::FindNext), "PdfViewer && !Input"),
        ("cmd-g", pdf(PdfCommand::FindNext), "PdfViewer"),
        (
            "shift-enter",
            pdf(PdfCommand::FindPrevious),
            "PdfViewer && !Input",
        ),
        ("cmd-shift-g", pdf(PdfCommand::FindPrevious), "PdfViewer"),
        ("escape", pdf(PdfCommand::CloseFind), "PdfViewer"),
        ("enter", pdf(PdfCommand::FindNext), "PdfSearch > Input"),
        (
            "shift-enter",
            pdf(PdfCommand::FindPrevious),
            "PdfSearch > Input",
        ),
        ("escape", pdf(PdfCommand::CloseFind), "PdfSearch > Input"),
    ]
}
fn sheet_viewer_bindings() -> [(&'static str, Command, &'static str); 10] {
    use crate::viewer_commands::{SheetCommand, ViewerCommand};
    let sheet = |c| Command::Viewer(ViewerCommand::Sheet(c));
    [
        (
            "cmd-c",
            sheet(SheetCommand::CopySelection),
            "SheetViewer && !Input",
        ),
        // Deltas are (row, col) matching the selection's absolute cell coords.
        (
            "up",
            sheet(SheetCommand::MoveSelection(-1, 0)),
            "SheetViewer && !Input",
        ),
        (
            "down",
            sheet(SheetCommand::MoveSelection(1, 0)),
            "SheetViewer && !Input",
        ),
        (
            "left",
            sheet(SheetCommand::MoveSelection(0, -1)),
            "SheetViewer && !Input",
        ),
        (
            "right",
            sheet(SheetCommand::MoveSelection(0, 1)),
            "SheetViewer && !Input",
        ),
        (
            "shift-up",
            sheet(SheetCommand::ExtendSelection(-1, 0)),
            "SheetViewer && !Input",
        ),
        (
            "shift-down",
            sheet(SheetCommand::ExtendSelection(1, 0)),
            "SheetViewer && !Input",
        ),
        (
            "shift-left",
            sheet(SheetCommand::ExtendSelection(0, -1)),
            "SheetViewer && !Input",
        ),
        (
            "shift-right",
            sheet(SheetCommand::ExtendSelection(0, 1)),
            "SheetViewer && !Input",
        ),
        (
            "escape",
            sheet(SheetCommand::ClearSelection),
            "SheetViewer && !Input",
        ),
    ]
}
fn audio_viewer_bindings() -> [(&'static str, Command, &'static str); 5] {
    use crate::viewer_commands::{AudioCommand, ViewerCommand};
    let audio = |c| Command::Viewer(ViewerCommand::Audio(c));
    [
        (
            "space",
            audio(AudioCommand::PlayPause),
            "AudioViewer && !Input",
        ),
        (
            "left",
            audio(AudioCommand::SeekBackward),
            "AudioViewer && !Input",
        ),
        (
            "right",
            audio(AudioCommand::SeekForward),
            "AudioViewer && !Input",
        ),
        (
            "cmd-left",
            audio(AudioCommand::GoToStart),
            "AudioViewer && !Input",
        ),
        (
            "cmd-right",
            audio(AudioCommand::GoToEnd),
            "AudioViewer && !Input",
        ),
    ]
}
pub(super) fn install(cx: &mut App) {
    let shortcuts = &cx.global::<Preferences>().0.shortcuts;
    let mut new_defaults = Vec::new();
    let mut bindings = Vec::new();
    for (default, command) in shortcut_defaults() {
        let name = format!("{command:?}");
        let custom = shortcuts.get(&name).filter(|key| valid_shortcut(key));
        let key = custom.map_or(default, String::as_str);
        let binding = KeyBinding::new(key, Run { command }, None);
        // GPUI prefers later bindings. New defaults must not shadow existing overrides.
        if custom.is_none()
            && matches!(
                command,
                Command::NextTab
                    | Command::PreviousTab
                    | Command::SplitRight
                    | Command::SplitDown
                    | Command::SplitLeft
                    | Command::SplitUp
                    | Command::FocusPaneLeft
                    | Command::FocusPaneRight
                    | Command::FocusPaneUp
                    | Command::FocusPaneDown
                    | Command::FocusNextPane
                    | Command::FocusPreviousPane
            )
        {
            new_defaults.push(binding);
        } else {
            bindings.push(binding);
        }
    }
    let viewer_bindings = image_viewer_bindings()
        .into_iter()
        .map(|(key, command)| KeyBinding::new(key, Run { command }, Some("ImageViewer")));
    let pdf_bindings = pdf_viewer_bindings()
        .into_iter()
        .map(|(key, command, ctx)| KeyBinding::new(key, Run { command }, Some(ctx)));
    let sheet_bindings = sheet_viewer_bindings()
        .into_iter()
        .map(|(key, command, ctx)| KeyBinding::new(key, Run { command }, Some(ctx)));
    let audio_bindings = audio_viewer_bindings()
        .into_iter()
        .map(|(key, command, ctx)| KeyBinding::new(key, Run { command }, Some(ctx)));
    let find_roots_bindings = [KeyBinding::new(
        "escape",
        Run {
            command: Command::CloseFindRoots,
        },
        Some("FindRoots"),
    )];
    cx.bind_keys(
        new_defaults
            .into_iter()
            .chain(bindings)
            .chain(viewer_bindings)
            .chain(pdf_bindings)
            .chain(sheet_bindings)
            .chain(audio_bindings)
            .chain(find_roots_bindings),
    );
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
}

pub(super) fn valid_shortcut(key: &str) -> bool {
    !key.trim().is_empty()
        && key
            .split_whitespace()
            .all(|part| Keystroke::parse(part).is_ok())
}

/// The key context a command's shortcut label resolves through: viewer
/// commands select their OWN viewer's context (no foreign binding can be
/// picked, and the probe cascade is gone); everything else resolves
/// through the global-binding path.
fn label_context(command: &Command) -> Option<&'static str> {
    match command {
        Command::Viewer(crate::viewer_commands::ViewerCommand::Image(_)) => Some("ImageViewer"),
        Command::Viewer(crate::viewer_commands::ViewerCommand::Pdf(_)) => Some("PdfViewer"),
        Command::Viewer(crate::viewer_commands::ViewerCommand::Sheet(_)) => Some("SheetViewer"),
        Command::Viewer(crate::viewer_commands::ViewerCommand::Audio(_)) => Some("AudioViewer"),
        _ => None,
    }
}

pub(super) fn shortcut_label(label: &str, command: Command, w: &Window) -> String {
    let action = Run { command };
    let context = label_context(&command)
        .and_then(|name| KeyContext::parse(name).ok())
        .map(|ctx| w.highest_precedence_binding_for_action_in_context(&action, ctx));
    let Some(binding) = context.unwrap_or_else(|| w.highest_precedence_binding_for_action(&action))
    else {
        return label.to_owned();
    };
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
    format!("{label} {shortcut}")
}
impl Workspace {
    pub(super) fn on_run(&mut self, action: &Run, w: &mut Window, cx: &mut Context<Self>) {
        self.run(action.command, w, cx);
    }
    pub(super) fn run(&mut self, cmd: Command, w: &mut Window, cx: &mut Context<Self>) {
        // The palette MRU records exactly the commands that are palette
        // rows, at dispatch time, regardless of invocation source.
        if let Some(name) = crate::palette::palette_row_name(&crate::palette::palette_table(), &cmd)
        {
            self.command_mru.record(name);
        }
        match cmd {
            Command::Activate(id) => self.activate(id, w, cx),
            Command::Line(line) => {
                if let Some(View::Editor(input)) = self.views.get(&self.state.current()) {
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
                if self.state.layout.panes().iter().any(|p| p.id == pane)
                    && pane != self.state.active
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
            Command::NewTab => {
                let resource = self.scratch();
                self.add(resource, false, w, cx);
            }
            Command::NextTab | Command::PreviousTab => {
                let pane = self.state.layout.pane(self.state.active);
                if pane.tabs.len() > 1
                    && let Some(index) = pane.tabs.iter().position(|&id| id == pane.active)
                {
                    let count = pane.tabs.len();
                    let offset = if cmd == Command::NextTab {
                        1
                    } else {
                        count - 1
                    };
                    self.activate(pane.tabs[(index + offset) % count], w, cx);
                }
            }
            Command::Terminal => self.add(Resource::Terminal(self.cwd(cx)), false, w, cx),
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
                let pane = self.state.layout.pane(self.state.active);
                if let Some(tab) = tab_at_position(pane, position) {
                    self.activate(tab, w, cx);
                }
            }
            Command::JumpToLastTab => {
                let pane = self.state.layout.pane(self.state.active);
                if let Some(tab) = pane.tabs.last() {
                    self.activate(*tab, w, cx);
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
                if self.state.layout.swap_sibling(self.state.active) {
                    self.exit_zen();
                    self.changed(cx);
                }
            }
            Command::EqualizeSplits => {
                // Leaf-count-weighted ratios; nothing to balance in a
                // single-pane window. An already-tidy layout persists
                // nothing.
                if matches!(self.state.layout, Layout::Split { .. }) {
                    let mut equalized = self.state.layout.clone();
                    equalized.equalize();
                    if equalized != self.state.layout {
                        self.state.layout = equalized;
                        self.changed(cx);
                    }
                }
            }
            Command::Close => self.close(self.state.current(), w, cx),
            Command::Save => self.save(self.state.current(), false, false, w, cx),
            Command::Pin => {
                self.state.toggle_pin(self.state.current());
                self.sort_pins();
                self.changed(cx);
            }
            Command::Zen => {
                if self.zen.is_on() {
                    self.exit_zen();
                } else {
                    self.zen.enter(self.state.explorer, self.state.inspector);
                    self.state.explorer = false;
                    self.state.inspector = false;
                }
                self.ensure_visible(w, cx);
                self.changed(cx);
            }
            Command::Explorer => {
                self.state.explorer = !self.state.explorer;
                self.changed(cx);
            }
            Command::Inspector => {
                self.state.inspector = !self.state.inspector;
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
            Command::EditMarkdownSource => {
                let tab = self.state.tabs.get(&self.state.current());
                if edit_markdown_applies(tab) {
                    self.convert_markdown_tab(false, w, cx);
                }
            }
            Command::PreviewMarkdown => {
                let id = self.state.current();
                let tab = self.state.tabs.get(&id);
                if preview_markdown_applies(tab, self.path(id).map(|p| p.as_path())) {
                    self.convert_markdown_tab(true, w, cx);
                }
            }
            Command::FindAcrossRoots => {
                let overlay = find_roots_overlay(w, cx);
                if let Overlay::FindRoots { search, .. } = &overlay {
                    cx.subscribe_in(search, w, |this, _, event, w, cx| {
                        if matches!(event, InputEvent::PressEnter { .. }) {
                            this.enter_find_roots(w, cx);
                        } else {
                            cx.notify();
                        }
                    })
                    .detach();
                }
                self.overlay = Some(overlay);
            }
            Command::Palette | Command::FindFile | Command::Settings => {
                self.overlay = Some(if !matches!(cmd, Command::Settings) {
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
                        palette.sync_from_input("/");
                    }
                    cx.subscribe_in(&input, w, |this, _, event, w, cx| {
                        if matches!(event, InputEvent::PressEnter { .. }) {
                            this.execute_palette(w, cx);
                        } else {
                            if let Some(Overlay::Palette { palette, .. }) = &mut this.overlay {
                                palette.selected = 0;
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
                            if let Some(Overlay::Palette { files: current, .. }) = &mut this.overlay
                            {
                                // The walk merges in behind the recents
                                // that already led since open.
                                *current =
                                    crate::palette::files_candidates(&this.state.recents, &files);
                                cx.notify();
                            }
                        });
                    })
                    .detach();
                    Overlay::Palette {
                        input,
                        palette,
                        // Recents list immediately, before and independent
                        // of the Explorer-root walk.
                        files: crate::palette::files_candidates(&self.state.recents, &[]),
                    }
                } else {
                    let search = cx.new(|cx| InputState::new(w, cx).placeholder("Search settings"));
                    cx.subscribe_in(&search, w, |_, _, _: &InputEvent, _, cx| cx.notify())
                        .detach();
                    let bindings = shortcut_defaults()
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
            Command::FormatJson | Command::MinifyJson | Command::ValidateJson => {
                let tab = self.state.current();
                let Some(active) = self.state.tabs.get(&tab) else {
                    return;
                };
                let doc = match active.resource {
                    Resource::Editor(doc) => doc,
                    _ => return,
                };
                let (gate_language, _) = self.json_gate_languages(doc);
                if !json_command_applies(Some(active), &gate_language) {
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
                                Err((line, column)) => {
                                    format!("Invalid JSON at line {line}, column {column}")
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
            Command::ShowJsonTree => {
                let tab = self.state.current();
                let Some(active) = self.state.tabs.get(&tab) else {
                    return;
                };
                let doc = match active.resource {
                    Resource::Editor(doc) => doc,
                    _ => return,
                };
                if !json_command_applies(Some(active), &self.editor_language(doc)) {
                    return;
                }
                // The tree always shows the ON-DISK file: a dirty buffer reads
                // as stale until saved. Opening a .json file still classifies
                // as an editor; only this command opens the tree.
                let Some(path) = self.state.docs[&doc].path.clone() else {
                    return;
                };
                // An existing JSON tree tab for the same file is reactivated
                // instead of stacked; otherwise open as a preview tab, which
                // the next preview replaces until pinned.
                if let Some(id) = self.state.tabs.keys().copied().find(|&i| {
                    matches!(
                        &self.state.tabs[&i].resource,
                        Resource::Media { path: p, state: MediaState::Json {} }
                            if *p == path
                    )
                }) {
                    self.state.tabs.get_mut(&id).unwrap().preview = false;
                    self.activate(id, w, cx);
                } else {
                    self.add(
                        Resource::Media {
                            path,
                            state: MediaState::Json {},
                        },
                        true,
                        w,
                        cx,
                    );
                }
                cx.notify();
            }
            // Prefactor placeholder: migrate slices replace this with
            // owner-based dispatch; the contract slice deletes it.
            Command::Viewer(viewer_command) => {
                let current = self.state.current();
                let active = self.state.tabs.get(&current);
                if !viewer_command_applies(active, &viewer_command) {
                    return;
                }
                match viewer_command {
                    crate::viewer_commands::ViewerCommand::Image(image) => {
                        if let Some(View::Image(view)) = self.views.get(&current) {
                            let view = view.clone();
                            view.update(cx, |view, cx| view.apply_image_command(image, cx));
                        }
                    }
                    crate::viewer_commands::ViewerCommand::Pdf(pdf) => {
                        if let Some(View::Pdf(view)) = self.views.get(&current) {
                            let view = view.clone();
                            view.update(cx, |view, cx| view.apply_pdf_command(pdf, w, cx));
                        }
                    }
                    crate::viewer_commands::ViewerCommand::Sheet(sheet) => {
                        if let Some(View::Sheet(view)) = self.views.get(&current) {
                            let view = view.clone();
                            view.update(cx, |view, cx| view.apply_sheet_command(sheet, cx));
                        }
                    }
                    crate::viewer_commands::ViewerCommand::Audio(audio) => {
                        if let Some(View::Audio(view)) = self.views.get(&current) {
                            let view = view.clone();
                            view.update(cx, |view, cx| view.apply_audio_command(audio, w, cx));
                        }
                    }
                }
            }
        }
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
            eprintln!("Could not save settings: {error:#}");
            return;
        }
        cx.set_global(Preferences(settings));
        cx.notify();
    }
    /// Launch the cross-root scan in the background from the panel's
    /// current query and match-case toggle. Documents with live buffers are
    /// searched by their buffer text rather than their disk text. An empty
    /// query starts nothing; the interface never blocks.
    fn start_find_roots_scan(&mut self, cx: &mut Context<Self>) {
        let Some(Overlay::FindRoots {
            search,
            case_sensitive,
            ..
        }) = &self.overlay
        else {
            return;
        };
        let text = search.read(cx).value().to_string();
        if text.is_empty() {
            return;
        }
        let query = crate::find_roots::FindQuery {
            text,
            exact_case: *case_sensitive,
        };
        let roots = self.explorer.read(cx).roots();
        let mut live = HashMap::new();
        for (id, buffer) in &self.buffers {
            if let Some(path) = self.state.docs.get(id).and_then(|d| d.path.clone()) {
                live.insert(path, buffer.text().to_string());
            }
        }
        if let Some(Overlay::FindRoots {
            searching,
            results,
            results_for,
            selected,
            ..
        }) = &mut self.overlay
        {
            *searching = true;
            *results = None;
            *results_for = Some(query.text.clone());
            *selected = 0;
            // The per-file Replace All summary survives refreshes: the user
            // should still see it after the list updates.
        }
        cx.notify();
        let work = cx.background_executor().spawn(async move {
            crate::find_roots::scan_roots(
                &roots,
                &live,
                &query,
                &crate::find_roots::ScanLimits::default(),
            )
        });
        cx.spawn(async move |weak, cx| {
            let outcome = work.await;
            let _ = weak.update(cx, |this, cx| {
                if let Some(Overlay::FindRoots {
                    searching, results, ..
                }) = &mut this.overlay
                {
                    *searching = false;
                    *results = Some(outcome);
                    cx.notify();
                }
            });
        })
        .detach();
    }
    /// Enter in the panel's search field: jump to the selected match when
    /// the results already answer the current query, otherwise launch a
    /// fresh scan.
    fn enter_find_roots(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(Overlay::FindRoots {
            search,
            results,
            results_for,
            selected,
            ..
        }) = &self.overlay
        else {
            return;
        };
        let query = search.read(cx).value().to_string();
        let answers_query = matches!(&results, Some(outcome) if !outcome.matches.is_empty())
            && results_for.as_deref() == Some(query.as_str());
        if !answers_query {
            self.start_find_roots_scan(cx);
            return;
        }
        let matches = results.as_ref().unwrap().matches.clone();
        if let Some(m) = matches.get(*selected) {
            let m = m.clone();
            self.jump_to_find_match(&m, w, cx);
        }
    }
    /// Open a result's document in the active pane with finder preview
    /// semantics (consecutive jumps reuse one preview tab; pinned tabs
    /// elsewhere stay put) and place the cursor on the match, scrolled
    /// into view. gpui-component 0.5.1 exposes no public selection-range
    /// setter, so the jump lands the collapsed cursor exactly on the match
    /// instead of highlighting it.
    fn jump_to_find_match(
        &mut self,
        m: &crate::find_roots::RootMatch,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_path(m.path.clone(), true, w, cx);
        if let Some(View::Editor(input)) = self.views.get(&self.state.current()) {
            let input = input.clone();
            input.update(cx, |input, cx| {
                input.set_cursor_position(
                    gpui_component::input::Position::new(m.line as u32 - 1, m.column as u32),
                    w,
                    cx,
                );
            });
        }
    }
    /// Replace All over the current results, staged per file into editor
    /// buffers and never written to disk: open clean buffers go through
    /// the single-undo rewrite path, unopened files get a lazily created
    /// buffer over the disk baseline (dirty until saved explicitly), dirty
    /// buffers and drifted files are skipped and reported. Afterwards the
    /// panel records the per-file summary and re-scans so replaced files
    /// drop out of the list.
    fn replace_all_across_roots(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(Overlay::FindRoots {
            search,
            replace,
            case_sensitive,
            results,
            ..
        }) = &self.overlay
        else {
            return;
        };
        let Some(outcome) = results else {
            return;
        };
        let query = crate::find_roots::FindQuery {
            text: search.read(cx).value().to_string(),
            exact_case: *case_sensitive,
        };
        if query.text.is_empty() {
            return;
        }
        let replacement = replace.read(cx).value().to_string();
        // Own the scan-time stamps so the overlay borrow ends before the
        // staging loop mutates the workspace.
        let stamps: Vec<(PathBuf, u64, Option<std::time::SystemTime>)> = outcome
            .stamps
            .iter()
            .map(|s| (s.path.clone(), s.len, s.modified))
            .collect();
        // Group the flat match list by file, preserving order.
        let files = group_matches(
            outcome
                .matches
                .iter()
                .map(|m| (m.path.clone(), (m.line, m.column))),
        );
        let mut summary: Vec<(PathBuf, crate::find_roots::ReplaceDecision)> = Vec::new();
        let mut staged_any = false;
        for (path, scanned) in files {
            let doc = self
                .state
                .docs
                .iter()
                .find(|(_, d)| d.path.as_deref() == Some(path.as_path()))
                .map(|(id, _)| *id);
            let decision = match doc {
                Some(doc) if self.buffers.contains_key(&doc) => {
                    // Buffer-backed: the scan searched this buffer's text.
                    // Dirty edits skip; a clean buffer is its own snapshot.
                    if self.buffer_is_dirty(doc) {
                        crate::find_roots::ReplaceDecision::Skipped(
                            crate::find_roots::SkipReason::Dirty,
                        )
                    } else {
                        let text = self.buffers[&doc].text().to_string();
                        let offsets = crate::find_roots::match_offsets(&text, &query);
                        let decision = crate::find_roots::plan_replace(
                            &text,
                            &text,
                            false,
                            &offsets,
                            query.text.len(),
                            &replacement,
                        );
                        if let crate::find_roots::ReplaceDecision::Replaced { text, .. } = &decision
                        {
                            // One undo entry per file; every view syncs and
                            // recovery captures through the change path.
                            self.rewrite_editor_buffer(doc, text.clone(), w, cx);
                        }
                        staged_any |= matches!(
                            decision,
                            crate::find_roots::ReplaceDecision::Replaced { .. }
                        );
                        decision
                    }
                }
                other => {
                    // Disk-backed (unopened or staged-only): the file must
                    // still carry its scan-time stamp, then re-check the
                    // current text against the scanned matches.
                    let decision = match omni_core::read_text(&path) {
                        Ok(current) => {
                            let unchanged = stamps
                                .iter()
                                .find(|(stamp_path, len, modified)| {
                                    *stamp_path == path
                                        && crate::find_roots::stamp_matches_len_modified(
                                            *len,
                                            *modified,
                                            fs::metadata(&path)
                                                .map(|meta| (meta.len(), meta.modified().ok()))
                                                .ok(),
                                        )
                                })
                                .is_some();
                            let decision = if unchanged {
                                crate::find_roots::plan_replace_matches(
                                    &current,
                                    &scanned,
                                    &query,
                                    query.text.len(),
                                    &replacement,
                                )
                            } else {
                                crate::find_roots::ReplaceDecision::Skipped(
                                    crate::find_roots::SkipReason::Stale,
                                )
                            };
                            if let crate::find_roots::ReplaceDecision::Replaced { text, .. } =
                                &decision
                            {
                                let doc = match other {
                                    Some(doc) => doc,
                                    None => {
                                        let d = self.state.alloc();
                                        self.state.docs.insert(
                                            d,
                                            Document {
                                                path: Some(path.clone()),
                                                number: 0,
                                                recovery: None,
                                            },
                                        );
                                        d
                                    }
                                };
                                // The disk text is the staged buffer's saved
                                // baseline, so it stays dirty until saved.
                                self.stage_replacement(doc, text.clone(), current);
                            }
                            staged_any |= matches!(
                                decision,
                                crate::find_roots::ReplaceDecision::Replaced { .. }
                            );
                            decision
                        }
                        Err(_) => crate::find_roots::ReplaceDecision::Skipped(
                            crate::find_roots::SkipReason::Stale,
                        ),
                    };
                    decision
                }
            };
            summary.push((path, decision));
        }
        if let Some(Overlay::FindRoots { summary: slot, .. }) = &mut self.overlay {
            *slot = Some(summary);
        }
        if staged_any {
            // Capture staged recovery drafts on the debounced persist path.
            self.changed(cx);
        }
        // Refresh from the same sources so replaced files drop out.
        self.start_find_roots_scan(cx);
        cx.notify();
    }
    /// Convert the active tab in place between a Markdown reading preview
    /// and the ordinary shared editor, without closing or reopening
    /// anything. `to_preview` picks the direction; the other side must
    /// apply (the gating functions refuse before dispatch). Tab identity,
    /// document and buffer survive: the preview renders saved file content
    /// while unsaved edits, drafts and undo history stay in the buffer, and
    /// toggling back resumes the buffer exactly as it was.
    fn convert_markdown_tab(&mut self, to_preview: bool, w: &mut Window, cx: &mut Context<Self>) {
        let id = self.state.current();
        if to_preview {
            // Park the editor cursor so the round trip resumes where the
            // reader left off; the view rebuild resets it otherwise.
            if let Some(View::Editor(input)) = self.views.get(&id) {
                let position = input.read(cx).cursor_position();
                self.pending_cursor = Some((id, position));
            }
            let Some(path) = self.path(id).cloned() else {
                return;
            };
            let tab = self.state.tabs.get_mut(&id).unwrap();
            tab.resource = Resource::Media {
                path,
                state: MediaState::Markdown {},
            };
        } else {
            let path = match &self.state.tabs.get(&id).unwrap().resource {
                Resource::Media { path, .. } => path.clone(),
                _ => return,
            };
            // Reuse the document when one exists for this path (it holds
            // the buffer with unsaved edits); else allocate one.
            let doc = self
                .state
                .docs
                .iter()
                .find(|(_, d)| d.path.as_deref() == Some(path.as_path()))
                .map(|(doc, _)| *doc)
                .unwrap_or_else(|| {
                    let doc = self.state.alloc();
                    self.state.docs.insert(
                        doc,
                        Document {
                            path: Some(path.clone()),
                            number: 0,
                            recovery: None,
                        },
                    );
                    doc
                });
            let tab = self.state.tabs.get_mut(&id).unwrap();
            tab.resource = Resource::Editor(doc);
        }
        // The old view is stale: drop it so the tab re-materializes as the
        // converted kind.
        self.views.remove(&id);
        self.changed(cx);
        self.ensure_visible(w, cx);
        if let (Some((doc, position)), Some(View::Editor(input))) =
            (self.pending_cursor, self.views.get(&id))
            && matches!(self.state.tabs[&id].resource, Resource::Editor(d) if d == doc)
        {
            let input = input.clone();
            input.update(cx, |input, cx| {
                input.set_cursor_position(position, w, cx);
            });
            self.pending_cursor = None;
        }
    }
    fn execute_palette(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(Overlay::Palette { input, palette, .. }) = &self.overlay else {
            return;
        };
        let commands = self.palette_matches(&input.read(cx).value().to_string(), cx);
        if let Some((_, cmd)) = commands.get(palette.selected).cloned() {
            if matches!(cmd, Command::File(_)) {
                self.run(cmd, w, cx);
                self.overlay = None;
            } else {
                self.overlay = None;
                self.run(cmd, w, cx);
            }
            if self.overlay.is_none() && !matches!(cmd, Command::Quit) {
                self.focus_current(w, cx);
            }
        }
    }
    pub(super) fn render_overlay(&self, w: &Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let Some(overlay) = &self.overlay else {
            return div().into_any_element();
        };
        let label = match overlay {
            Overlay::Palette { .. } => "Commands",
            Overlay::Settings { .. } => "Settings",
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
                    .when(matches!(overlay, Overlay::FindRoots { .. }), |el| {
                        let Overlay::FindRoots {
                            search,
                            replace,
                            case_sensitive,
                            searching,
                            results,
                            selected,
                            summary,
                            ..
                        } = overlay
                        else {
                            unreachable!()
                        };
                        el.w(px(560.))
                            .key_context("FindRoots")
                            .on_key_down(cx.listener(|this, event: &KeyDownEvent, w, cx| {
                                match event.keystroke.key.as_str() {
                                    "escape" => {
                                        this.overlay = None;
                                        this.focus_current(w, cx);
                                        cx.stop_propagation();
                                    }
                                    "up" | "down" => {
                                        let count = match &this.overlay {
                                            Some(Overlay::FindRoots { results, .. }) => {
                                                results.as_ref().map_or(0, |o| o.matches.len())
                                            }
                                            _ => 0,
                                        };
                                        if let Some(Overlay::FindRoots {
                                            selected, ..
                                        }) = &mut this.overlay
                                            && count > 0
                                        {
                                            *selected = if event.keystroke.key == "up" {
                                                (*selected + count - 1) % count
                                            } else {
                                                (*selected + 1) % count
                                            };
                                        }
                                        cx.stop_propagation();
                                        cx.notify();
                                    }
                                    _ => {}
                                }
                            }))
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(Input::new(search))
                            .child(Input::new(replace))
                            .child(
                                div()
                                    .id("find-roots-replace-all")
                                    .when(*searching, |el| el.opacity(0.5))
                                    .child("Replace All")
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        this.replace_all_across_roots(w, cx);
                                    })),
                            )
                            .child(
                                div()
                                    .id("find-roots-case")
                                    .child(format!(
                                        "Match case: {}",
                                        if *case_sensitive { "On" } else { "Off" }
                                    ))
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        let search = if let Some(Overlay::FindRoots {
                                            case_sensitive,
                                            search,
                                            ..
                                        }) = &mut this.overlay
                                        {
                                            *case_sensitive = !*case_sensitive;
                                            search.clone()
                                        } else {
                                            return;
                                        };
                                        search.update(cx, |input, cx| input.focus(w, cx));
                                        this.start_find_roots_scan(cx);
                                        cx.notify();
                                    })),
                            )
                            .child(if *searching {
                                div().child("Searching…").into_any_element()
                            } else if let Some(outcome) = results {
                                if outcome.matches.is_empty() {
                                    div().child("No results").into_any_element()
                                } else {
                                    let groups = group_matches(
                                        outcome.matches.iter().enumerate().map(|(index, m)| {
                                            (m.path.clone(), (index, m))
                                        }),
                                    );
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .when(outcome.truncated, |el| {
                                            el.child(format!(
                                                "Showing the first {} matches",
                                                crate::find_roots::ScanLimits::default().max_matches
                                            ))
                                        })
                                        .when(outcome.walk_capped, |el| {
                                            el.child(
                                                "The walk stopped early at a cap; results may be incomplete",
                                            )
                                        })
                                        .children(groups.into_iter().map(|(path, items)| {
                                            div()
                                                .flex()
                                                .flex_col()
                                                .gap_0p5()
                                                .child(
                                                    div().child(path.to_string_lossy().into_owned()),
                                                )
                                                .children(items.into_iter().map(|(index, m)| {
                                                    let m = m.clone();
                                                    div()
                                                        .id(("find-roots-match", index))
                                                        .child(format!("{}  {}", m.line, m.preview))
                                                        .when(index == *selected, |el| {
                                                            el.bg(cx.theme().accent)
                                                        })
                                                        .on_click(cx.listener(
                                                            move |this, _, w, cx| {
                                                                this.jump_to_find_match(&m, w, cx);
                                                                if let Some(
                                                                    Overlay::FindRoots {
                                                                        selected, ..
                                                                    },
                                                                ) = &mut this.overlay
                                                                {
                                                                    *selected = index;
                                                                }
                                                                cx.notify();
                                                            },
                                                        ))
                                                }))
                                        }))
                                        .into_any_element()
                                }
                            } else {
                                div()
                                    .child("Type a query and press Enter to search")
                                    .into_any_element()
                            })
                            .when_some(summary.as_ref(), |el, summary| {
                                el.flex()
                                    .flex_col()
                                    .gap_0p5()
                                    .child("Replace All")
                                    .children(summary.iter().map(|(path, decision)| {
                                        div().child(format!(
                                            "{}  {}",
                                            path.to_string_lossy(),
                                            match decision {
                                                crate::find_roots::ReplaceDecision::Replaced {
                                                    count,
                                                    ..
                                                } => format!("replaced {count}"),
                                                crate::find_roots::ReplaceDecision::Skipped(
                                                    crate::find_roots::SkipReason::Dirty,
                                                ) => "skipped — unsaved edits".to_string(),
                                                crate::find_roots::ReplaceDecision::Skipped(
                                                    crate::find_roots::SkipReason::Stale,
                                                ) => "skipped — changed since scan".to_string(),
                                            }
                                        ))
                                    }))
                            })
                    })
                    .when(matches!(overlay, Overlay::Settings { .. }), |el| {
                        el.child(crate::settings_panel::render_overlay_settings(
                            self, overlay, w, cx,
                        ))
                    })
                    .when_some(
                        match overlay {
                            Overlay::Palette { .. } => Some(()),
                            _ => None,
                        },
                        |el, ()| {
                            el.child(crate::palette::render_overlay_palette(
                                self, overlay, w, cx,
                            ))
                        },
                    )
                    .child(
                        div()
                            .id("dismiss-overlay")
                            .child("Close")
                            .on_click(cx.listener(|this, _, w, cx| {
                                this.overlay = None;
                                this.focus_current(w, cx);
                            })),
                    ),
            )
            .into_any_element()
    }
    pub(super) fn palette_matches(&self, query: &str, cx: &App) -> Vec<(String, Command)> {
        use crate::palette::{PaletteMode, fuzzy_matches as fuzzy};
        // The active tab's ownership gate, shared by every Commands-mode
        // path: viewer verbs defer to the owner-applicability function and
        // editor verbs to the tab-kind checks below.
        let active = self.state.tabs.get(&self.state.current());
        let (sniffed_json_language, pathed_json_language) = active
            .and_then(|tab| match &tab.resource {
                Resource::Editor(doc) => Some(self.json_gate_languages(*doc)),
                _ => None,
            })
            .unwrap_or_default();
        let gate = |command: &Command| {
            palette_command_applies(
                active,
                Some(sniffed_json_language.as_str()),
                Some(pathed_json_language.as_str()),
                self.path(self.state.current()).map(|p| p.as_path()),
                command,
            )
        };
        if let Some(Overlay::Palette { palette, files, .. }) = &self.overlay {
            let query = palette.match_query();
            return match palette.mode {
                PaletteMode::MoveToPane => self
                    .state
                    .layout
                    .panes()
                    .into_iter()
                    .enumerate()
                    .filter(|(_, pane)| pane.id != self.state.active)
                    .filter_map(|(index, pane)| {
                        let label = format!("Pane {} — {}", index + 1, self.title(pane.active, cx));
                        fuzzy(&label, query).then_some((label, Command::MoveTo(pane.id)))
                    })
                    .collect(),
                PaletteMode::Tabs => self
                    .state
                    .tabs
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
                            .recents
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
        palette_matches(query, &self.command_mru)
            .into_iter()
            .filter(|(_, c)| gate(c))
            .collect()
    }
}

fn palette_matches(query: &str, mru: &crate::palette::CommandMru) -> Vec<(String, Command)> {
    use crate::palette::{palette_table, rank_matched};
    rank_matched(query, palette_table().into_iter(), &|name: &str| {
        mru.rank(name)
    })
}

/// Convert a UTF-16 offset in `text` to a byte offset (the input state's
/// selection is reported in UTF-16 code units).
pub(super) fn utf16_offset_to_byte(text: &str, utf16: usize) -> usize {
    let mut units = 0;
    for (byte_index, c) in text.char_indices() {
        if units >= utf16 {
            return byte_index;
        }
        units += c.len_utf16();
    }
    text.len()
}

#[::core::prelude::v1::test]
fn utf16_offsets_map_to_char_boundaries() {
    // ASCII: identity.
    assert_eq!(utf16_offset_to_byte("abc", 1), 1);
    // Astral char (surrogate pair = 2 UTF-16 units) lands after it.
    assert_eq!(utf16_offset_to_byte("𐐷x", 2), 4);
    assert_eq!(utf16_offset_to_byte("𐐷x", 3), 5);
    // BMP char counts as one unit.
    assert_eq!(utf16_offset_to_byte("é", 1), 2);
    // Past-end clamps to len.
    assert_eq!(utf16_offset_to_byte("abc", 99), 3);
}

/// The tab a ctrl-number jump lands on: `position` is 1-based into the
/// strip's visual order (pinned region first, exactly as displayed);
/// position 9 means the last tab whatever the count; out of range → None.
fn tab_at_position(pane: &Pane, position: usize) -> Option<Id> {
    match position {
        0 => None,
        9 => pane.tabs.last().copied(),
        n => pane.tabs.get(n - 1).copied(),
    }
}

/// The palette's one ownership gate, answering whether a command can run
/// against the active tab: viewer verbs defer to #21's owner-applicability
/// function; Save / Save As need an editor tab; the JSON verbs reuse the
/// active-JSON-editor gate on top; the Markdown toggles apply per their
/// own tab-kind guards; window, tab, split, sidebar and settings verbs
/// apply on every tab kind. Shortcut labels and the palette share this
/// single source of ownership truth.
fn palette_command_applies(
    active: Option<&Tab>,
    sniffed_json_language: Option<&str>,
    pathed_json_language: Option<&str>,
    active_path: Option<&Path>,
    command: &Command,
) -> bool {
    match command {
        Command::Viewer(viewer_command) => viewer_command_applies(active, viewer_command),
        Command::Save | Command::SaveAs => {
            matches!(
                active,
                Some(Tab {
                    resource: Resource::Editor(_),
                    ..
                })
            )
        }
        // The rewrite verbs admit a JSON-sniffing scratchpad; Show JSON
        // Tree stays file-backed — pathed language only, no sniff.
        Command::FormatJson | Command::MinifyJson | Command::ValidateJson => {
            json_command_applies(active, sniffed_json_language.unwrap_or("text"))
        }
        Command::ShowJsonTree => {
            json_command_applies(active, pathed_json_language.unwrap_or("text"))
        }
        Command::SortLines
        | Command::DeduplicateLines
        | Command::TrimTrailingWhitespace
        | Command::Base64Encode
        | Command::Base64Decode
        | Command::UrlEncode
        | Command::UrlDecode
        | Command::ConvertTimestamp => {
            matches!(
                active,
                Some(Tab {
                    resource: Resource::Editor(_),
                    ..
                })
            )
        }
        Command::EditMarkdownSource => edit_markdown_applies(active),
        Command::PreviewMarkdown => preview_markdown_applies(active, active_path),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::palette::CommandMru;
    use gpui::Keymap;

    #[::core::prelude::v1::test]
    fn label_context_resolves_only_the_owning_viewer_context() {
        use crate::viewer_commands::{ImageViewCommand, PdfCommand, ViewerCommand};
        // The zoom verbs exist in two viewers: each resolves to its own
        // context, never the other's.
        assert_eq!(
            label_context(&Command::Viewer(ViewerCommand::Image(
                ImageViewCommand::ZoomIn
            ))),
            Some("ImageViewer")
        );
        assert_eq!(
            label_context(&Command::Viewer(ViewerCommand::Pdf(PdfCommand::ZoomIn))),
            Some("PdfViewer")
        );
        assert_eq!(
            label_context(&Command::Viewer(ViewerCommand::Audio(
                crate::viewer_commands::AudioCommand::PlayPause
            ))),
            Some("AudioViewer")
        );
        assert_eq!(
            label_context(&Command::Viewer(ViewerCommand::Sheet(
                crate::viewer_commands::SheetCommand::CopySelection
            ))),
            Some("SheetViewer")
        );
        // Non-viewer commands take the global-binding path.
        assert_eq!(label_context(&Command::Quit), None);
        assert_eq!(label_context(&Command::Save), None);
    }

    #[::core::prelude::v1::test]
    fn image_viewer_keybindings_and_palette_parse_cleanly() {
        use crate::viewer_commands::{ImageViewCommand, ViewerCommand};
        assert!(KeyContext::parse("ImageViewer").is_ok());
        for (key, command) in image_viewer_bindings() {
            assert!(valid_shortcut(key), "invalid viewer shortcut: {key}");
            let _ = KeyBinding::new(key, Run { command }, Some("ImageViewer"));
            assert!(
                matches!(command, Command::Viewer(ViewerCommand::Image(_))),
                "image bindings must be wrapped entries"
            );
        }
        let zoom_fit = Command::Viewer(ViewerCommand::Image(ImageViewCommand::ZoomFit));
        assert!(
            palette_matches("zoomfit", &CommandMru::default())
                .iter()
                .any(|(_, cmd)| *cmd == zoom_fit)
        );
        let zoom_actual = Command::Viewer(ViewerCommand::Image(ImageViewCommand::ZoomActual));
        assert!(
            palette_matches("actual", &CommandMru::default())
                .iter()
                .any(|(_, cmd)| *cmd == zoom_actual)
        );
    }

    #[::core::prelude::v1::test]
    fn pdf_viewer_keybindings_and_search_input_precedence_work() {
        #[derive(Clone, Debug, PartialEq, Action)]
        #[action(namespace = test_input, no_json)]
        struct DummyInputAction(&'static str);

        let mut keymap = Keymap::default();
        // Simulate gpui-component's Input bindings installed before app commands.
        keymap.add_bindings([
            KeyBinding::new("left", DummyInputAction("left"), Some("Input")),
            KeyBinding::new("right", DummyInputAction("right"), Some("Input")),
            KeyBinding::new("enter", DummyInputAction("enter"), Some("Input")),
            KeyBinding::new("escape", DummyInputAction("escape"), Some("Input")),
        ]);
        for (key, command, ctx) in pdf_viewer_bindings() {
            assert!(valid_shortcut(key), "invalid pdf shortcut: {key}");
            keymap.add_bindings([KeyBinding::new(key, Run { command }, Some(ctx))]);
        }

        use crate::viewer_commands::{PdfCommand, ViewerCommand};
        let pdf = |c| Command::Viewer(ViewerCommand::Pdf(c));
        let pdf_ctx = vec![KeyContext::parse("PdfViewer").unwrap()];
        let (left_b, _) = keymap.bindings_for_input(&[Keystroke::parse("left").unwrap()], &pdf_ctx);
        assert!(left_b[0].action().partial_eq(&Run {
            command: pdf(PdfCommand::PreviousPage)
        }));
        let (right_b, _) =
            keymap.bindings_for_input(&[Keystroke::parse("right").unwrap()], &pdf_ctx);
        assert!(right_b[0].action().partial_eq(&Run {
            command: pdf(PdfCommand::NextPage)
        }));
        let (find_b, _) =
            keymap.bindings_for_input(&[Keystroke::parse("cmd-f").unwrap()], &pdf_ctx);
        assert!(find_b[0].action().partial_eq(&Run {
            command: pdf(PdfCommand::OpenFind)
        }));

        // Inside the PDF search Input: +/- and left/right stay with Input, while Enter,
        // Shift-Enter, and Escape route to FindNext, FindPrevious, and CloseFind.
        let search_ctx = vec![
            KeyContext::parse("PdfViewer").unwrap(),
            KeyContext::parse("PdfSearch").unwrap(),
            KeyContext::parse("Input").unwrap(),
        ];
        let (minus_in_search, _) =
            keymap.bindings_for_input(&[Keystroke::parse("-").unwrap()], &search_ctx);
        assert!(minus_in_search.is_empty());

        let (left_in_search, _) =
            keymap.bindings_for_input(&[Keystroke::parse("left").unwrap()], &search_ctx);
        assert!(
            left_in_search[0]
                .action()
                .partial_eq(&DummyInputAction("left"))
        );

        let (enter_in_search, _) =
            keymap.bindings_for_input(&[Keystroke::parse("enter").unwrap()], &search_ctx);
        assert!(enter_in_search[0].action().partial_eq(&Run {
            command: pdf(PdfCommand::FindNext)
        }));

        let (shift_enter_in_search, _) =
            keymap.bindings_for_input(&[Keystroke::parse("shift-enter").unwrap()], &search_ctx);
        assert!(shift_enter_in_search[0].action().partial_eq(&Run {
            command: pdf(PdfCommand::FindPrevious)
        }));

        let (esc_in_search, _) =
            keymap.bindings_for_input(&[Keystroke::parse("escape").unwrap()], &search_ctx);
        assert!(esc_in_search[0].action().partial_eq(&Run {
            command: pdf(PdfCommand::CloseFind)
        }));

        let next_page = pdf(PdfCommand::NextPage);
        let open_find = pdf(PdfCommand::OpenFind);
        assert!(
            palette_matches("nextpage", &CommandMru::default())
                .iter()
                .any(|(_, cmd)| *cmd == next_page)
        );
        assert!(
            palette_matches("findpdf", &CommandMru::default())
                .iter()
                .any(|(_, cmd)| *cmd == open_find)
        );
    }

    #[::core::prelude::v1::test]
    fn sheet_viewer_keybindings_respect_input_precedence() {
        #[derive(Clone, Debug, PartialEq, Action)]
        #[action(namespace = test_sheet, no_json)]
        struct DummyInputAction(&'static str);

        let mut keymap = Keymap::default();
        // Simulate gpui-component's Input bindings installed before app commands.
        keymap.add_bindings([
            KeyBinding::new("up", DummyInputAction("up"), Some("Input")),
            KeyBinding::new("down", DummyInputAction("down"), Some("Input")),
            KeyBinding::new("left", DummyInputAction("left"), Some("Input")),
            KeyBinding::new("right", DummyInputAction("right"), Some("Input")),
            KeyBinding::new("escape", DummyInputAction("escape"), Some("Input")),
            KeyBinding::new("cmd-c", DummyInputAction("copy"), Some("Input")),
        ]);
        use crate::viewer_commands::{SheetCommand, ViewerCommand};
        let sheet = |c| Command::Viewer(ViewerCommand::Sheet(c));
        for (key, command, ctx) in sheet_viewer_bindings() {
            assert!(valid_shortcut(key), "invalid sheet shortcut: {key}");
            keymap.add_bindings([KeyBinding::new(key, Run { command }, Some(ctx))]);
        }

        // Focused sheet grid: arrows move/extend, cmd-c copies, escape clears.
        let sheet_ctx = vec![KeyContext::parse("SheetViewer").unwrap()];
        let (up_b, _) = keymap.bindings_for_input(&[Keystroke::parse("up").unwrap()], &sheet_ctx);
        assert!(up_b[0].action().partial_eq(&Run {
            command: sheet(SheetCommand::MoveSelection(-1, 0))
        }));
        let (shift_b, _) =
            keymap.bindings_for_input(&[Keystroke::parse("shift-down").unwrap()], &sheet_ctx);
        assert!(shift_b[0].action().partial_eq(&Run {
            command: sheet(SheetCommand::ExtendSelection(1, 0))
        }));
        let (copy_b, _) =
            keymap.bindings_for_input(&[Keystroke::parse("cmd-c").unwrap()], &sheet_ctx);
        assert!(copy_b[0].action().partial_eq(&Run {
            command: sheet(SheetCommand::CopySelection)
        }));
        let (esc_b, _) =
            keymap.bindings_for_input(&[Keystroke::parse("escape").unwrap()], &sheet_ctx);
        assert!(esc_b[0].action().partial_eq(&Run {
            command: sheet(SheetCommand::ClearSelection)
        }));

        // Inside a text input layered on the sheet: everything stays with Input.
        let input_ctx = vec![
            KeyContext::parse("SheetViewer").unwrap(),
            KeyContext::parse("Input").unwrap(),
        ];
        for key in ["up", "left", "escape", "cmd-c"] {
            let (b, _) = keymap.bindings_for_input(&[Keystroke::parse(key).unwrap()], &input_ctx);
            assert!(
                b.iter().any(
                    |binding| binding.action().partial_eq(&DummyInputAction(match key {
                        "cmd-c" => "copy",
                        other => other,
                    }))
                ),
                "{key} should stay with Input inside the editor"
            );
        }

        let copy_sel = sheet(SheetCommand::CopySelection);
        assert!(
            palette_matches("copyselection", &CommandMru::default())
                .iter()
                .any(|(_, cmd)| *cmd == copy_sel)
        );
    }

    #[::core::prelude::v1::test]
    fn audio_viewer_keybindings_respect_input_precedence() {
        #[derive(Clone, Debug, PartialEq, Action)]
        #[action(namespace = test_audio, no_json)]
        struct DummyInputAction(&'static str);

        let mut keymap = Keymap::default();
        // Simulate gpui-component's Input bindings installed before app commands.
        keymap.add_bindings([
            KeyBinding::new("left", DummyInputAction("left"), Some("Input")),
            KeyBinding::new("right", DummyInputAction("right"), Some("Input")),
            KeyBinding::new("space", DummyInputAction("space"), Some("Input")),
        ]);
        for (key, command, ctx) in audio_viewer_bindings() {
            assert!(valid_shortcut(key), "invalid audio shortcut: {key}");
            keymap.add_bindings([KeyBinding::new(key, Run { command }, Some(ctx))]);
        }

        // Focused audio viewer: space toggles, arrows seek ±5s, cmd-arrows jump
        // to start/end.
        use crate::viewer_commands::{AudioCommand, ViewerCommand};
        let audio = |c| Command::Viewer(ViewerCommand::Audio(c));
        let audio_ctx = vec![KeyContext::parse("AudioViewer").unwrap()];
        let (space_b, _) =
            keymap.bindings_for_input(&[Keystroke::parse("space").unwrap()], &audio_ctx);
        assert!(space_b[0].action().partial_eq(&Run {
            command: audio(AudioCommand::PlayPause)
        }));
        let (left_b, _) =
            keymap.bindings_for_input(&[Keystroke::parse("left").unwrap()], &audio_ctx);
        assert!(left_b[0].action().partial_eq(&Run {
            command: audio(AudioCommand::SeekBackward)
        }));
        let (right_b, _) =
            keymap.bindings_for_input(&[Keystroke::parse("right").unwrap()], &audio_ctx);
        assert!(right_b[0].action().partial_eq(&Run {
            command: audio(AudioCommand::SeekForward)
        }));
        let (start_b, _) =
            keymap.bindings_for_input(&[Keystroke::parse("cmd-left").unwrap()], &audio_ctx);
        assert!(start_b[0].action().partial_eq(&Run {
            command: audio(AudioCommand::GoToStart)
        }));
        let (end_b, _) =
            keymap.bindings_for_input(&[Keystroke::parse("cmd-right").unwrap()], &audio_ctx);
        assert!(end_b[0].action().partial_eq(&Run {
            command: audio(AudioCommand::GoToEnd)
        }));

        // Inside a text input layered on the viewer: keys stay with Input.
        let input_ctx = vec![
            KeyContext::parse("AudioViewer").unwrap(),
            KeyContext::parse("Input").unwrap(),
        ];
        for key in ["left", "right", "space"] {
            let (b, _) = keymap.bindings_for_input(&[Keystroke::parse(key).unwrap()], &input_ctx);
            assert!(
                b.iter()
                    .any(|binding| binding.action().partial_eq(&DummyInputAction(key))),
                "{key} should stay with Input inside the editor"
            );
        }

        let audio = |c| Command::Viewer(ViewerCommand::Audio(c));
        for (query, command) in [
            ("playpause", audio(AudioCommand::PlayPause)),
            ("seekaudio", audio(AudioCommand::SeekBackward)),
            ("audiostart", audio(AudioCommand::GoToStart)),
        ] {
            assert!(
                palette_matches(query, &CommandMru::default())
                    .iter()
                    .any(|(_, cmd)| *cmd == command),
                "palette should match {query}"
            );
        }
    }

    fn tab(resource: Resource) -> Tab {
        Tab {
            resource,
            pinned: false,
            preview: false,
        }
    }

    #[::core::prelude::v1::test]
    fn remaining_transforms_are_palette_only_and_editor_gated() {
        let editor = Tab {
            resource: Resource::Editor(7),
            pinned: false,
            preview: false,
        };
        let terminal = Tab {
            resource: Resource::Terminal(PathBuf::from("/tmp")),
            pinned: false,
            preview: false,
        };
        let transforms = [
            ("deduplicatelines", Command::DeduplicateLines),
            ("trimtrailing", Command::TrimTrailingWhitespace),
            ("base64encode", Command::Base64Encode),
            ("base64decode", Command::Base64Decode),
            ("urlencode", Command::UrlEncode),
            ("urldecode", Command::UrlDecode),
            ("converttimestamp", Command::ConvertTimestamp),
        ];
        // Palette fuzz-findable and admitted in editors.
        for (query, command) in &transforms {
            assert!(
                palette_matches(query, &CommandMru::default())
                    .iter()
                    .any(|(_, cmd)| *cmd == *command),
                "palette should match {query}"
            );
            assert!(palette_command_applies(
                Some(&editor),
                Some("text"),
                Some("text"),
                None,
                command
            ));
            // Palette-only: no keybinding invokes them.
            assert!(!shortcut_defaults().iter().any(|(_, cmd)| *cmd == *command));
        }
        // Inert on non-editor surfaces.
        for (query, command) in &transforms {
            assert!(!palette_command_applies(
                Some(&terminal),
                None,
                None,
                None,
                command
            ));
            let _ = query;
        }
    }

    #[::core::prelude::v1::test]
    fn sort_lines_is_admitted_in_editors_and_inert_elsewhere() {
        let editor = Tab {
            resource: Resource::Editor(7),
            pinned: false,
            preview: false,
        };
        let python = Tab {
            resource: Resource::Editor(8),
            pinned: false,
            preview: false,
        };
        let scratchpad = Tab {
            resource: Resource::Editor(9),
            pinned: false,
            preview: false,
        };
        let terminal = Tab {
            resource: Resource::Terminal(PathBuf::from("/tmp")),
            pinned: false,
            preview: false,
        };
        let image = Tab {
            resource: Resource::Media {
                path: PathBuf::from("/tmp/pic.png"),
                state: MediaState::Image {
                    zoom: omni_core::ZoomState::default(),
                },
            },
            pinned: false,
            preview: false,
        };
        // Admitted in editors of any language and in scratchpads.
        for active in [&editor, &python, &scratchpad] {
            assert!(palette_command_applies(
                Some(active),
                Some("text"),
                Some("text"),
                None,
                &Command::SortLines
            ));
        }
        // Inert (hidden) on non-editor surfaces.
        for active in [&terminal, &image] {
            assert!(!palette_command_applies(
                Some(active),
                None,
                None,
                None,
                &Command::SortLines
            ));
        }
        // Palette fuzzy-findable.
        assert!(
            palette_matches("sortlines", &CommandMru::default())
                .iter()
                .any(|(_, cmd)| *cmd == Command::SortLines)
        );
        // No keybinding, no editor context-menu entry: not in defaults.
        assert!(
            !shortcut_defaults()
                .iter()
                .any(|(_, cmd)| *cmd == Command::SortLines)
        );
    }

    #[::core::prelude::v1::test]
    fn json_sniff_admits_only_json_shaped_scratchpads() {
        // Sniff positives: `{` and `[` after leading whitespace.
        assert!(json_content_sniffs("{\n  \"a\": 1\n}"));
        assert!(json_content_sniffs("   \t [1, 2]"));
        assert!(json_content_sniffs("[\n]"));
        // Sniff negatives: not JSON-shaped at all.
        assert!(!json_content_sniffs("print('hello')"));
        assert!(!json_content_sniffs(""));
        assert!(!json_content_sniffs("   "));
        assert!(!json_content_sniffs("def f(): pass"));
        // The gate composition: the sniffed language admits the rewrite
        // verbs for a scratchpad; the pathed language (Show JSON Tree)
        // does not.
        let scratchpad = Tab {
            resource: Resource::Editor(7),
            pinned: false,
            preview: false,
        };
        assert!(json_command_applies(Some(&scratchpad), "json"));
        assert!(!json_command_applies(Some(&scratchpad), "text"));
        // The sniffed language admits Format even while the pathed one
        // (Show JSON Tree) stays out.
        assert!(palette_command_applies(
            Some(&scratchpad),
            Some("json"),
            Some("text"),
            None,
            &Command::FormatJson
        ));
        // (Show JSON Tree stays file-backed: pathed "text" keeps it out.)
        assert!(!palette_command_applies(
            Some(&scratchpad),
            Some("json"),
            Some("text"),
            None,
            &Command::ShowJsonTree
        ));
        // A sniffed scratchpad with the sniffed language shows Format.
        assert!(palette_command_applies(
            Some(&scratchpad),
            Some("json"),
            Some("json"),
            None,
            &Command::FormatJson
        ));
    }

    #[::core::prelude::v1::test]
    fn zen_binds_to_cmd_alt_z_and_leaves_redo_alone() {
        #[derive(Clone, Debug, PartialEq, Action)]
        #[action(namespace = test_redo, no_json)]
        struct DummyRedo(&'static str);

        // Palette row + valid shortcut.
        assert!(
            palette_matches("zenmode", &CommandMru::default())
                .iter()
                .any(|(_, cmd)| *cmd == Command::Zen)
        );
        assert!(valid_shortcut("cmd-alt-z"));
        // ⌘⌥Z resolves to Zen in a plain window context.
        let mut keymap = Keymap::default();
        for (key, command) in shortcut_defaults() {
            keymap.add_bindings([KeyBinding::new(key, Run { command }, None)]);
        }
        let no_ctx: Vec<KeyContext> = Vec::new();
        let (bindings, _) =
            keymap.bindings_for_input(&[Keystroke::parse("cmd-alt-z").unwrap()], &no_ctx);
        assert!(
            bindings
                .iter()
                .any(|binding| binding.action().partial_eq(&Run {
                    command: Command::Zen
                })),
            "cmd-alt-z must resolve to Zen"
        );
        // ⌘⇧Z is not ours: no default binds it, so the editor input
        // context keeps owning Redo. With an Input-context Redo binding
        // present (gpui-component's own), it resolves there and Zen does
        // not shadow it.
        let mut input_keymap = Keymap::default();
        for (key, command) in shortcut_defaults() {
            input_keymap.add_bindings([KeyBinding::new(key, Run { command }, None)]);
        }
        input_keymap.add_bindings([KeyBinding::new(
            "cmd-shift-z",
            DummyRedo("redo"),
            Some("Input"),
        )]);
        let input_ctx = vec![KeyContext::parse("Input").unwrap()];
        let (redo, _) = input_keymap
            .bindings_for_input(&[Keystroke::parse("cmd-shift-z").unwrap()], &input_ctx);
        assert!(
            redo.iter()
                .any(|binding| binding.action().partial_eq(&DummyRedo("redo"))),
            "cmd-shift-z must stay the editor's Redo"
        );
        let mut zen_shadowed = false;
        for binding in &redo {
            if binding.action().partial_eq(&Run {
                command: Command::Zen,
            }) {
                zen_shadowed = true;
            }
        }
        assert!(!zen_shadowed, "Zen must not shadow the editor's Redo");
        // And no default binding claims cmd-shift-z anywhere.
        assert!(
            !shortcut_defaults()
                .iter()
                .any(|(key, _)| *key == "cmd-shift-z")
        );
    }

    #[::core::prelude::v1::test]
    fn reopen_closed_tab_binds_and_matches() {
        for query in ["reopenclosedtab", "reopen", "reopen closed tab"] {
            assert!(
                palette_matches(query, &CommandMru::default())
                    .iter()
                    .any(|(_, cmd)| *cmd == Command::ReopenClosedTab),
                "palette should match {query}"
            );
        }
        // cmd-shift-t was verified free; it parses and binds globally.
        assert!(valid_shortcut("cmd-shift-t"));
        let mut keymap = Keymap::default();
        for (key, command) in shortcut_defaults() {
            keymap.add_bindings([KeyBinding::new(key, Run { command }, None)]);
        }
        let no_ctx: Vec<KeyContext> = Vec::new();
        let (bindings, _) =
            keymap.bindings_for_input(&[Keystroke::parse("cmd-shift-t").unwrap()], &no_ctx);
        assert!(
            bindings
                .iter()
                .any(|binding| binding.action().partial_eq(&Run {
                    command: Command::ReopenClosedTab
                })),
            "cmd-shift-t must resolve to Reopen Closed Tab"
        );
    }

    #[::core::prelude::v1::test]
    fn ctrl_number_jumps_resolve_visual_positions_and_no_op_out_of_range() {
        // Visual strip order: pinned region first — what the user sees.
        let pane = Pane {
            id: 1,
            tabs: vec![10, 11, 20, 21, 12],
            active: 10,
        };
        assert_eq!(tab_at_position(&pane, 1), Some(10));
        assert_eq!(tab_at_position(&pane, 2), Some(11));
        assert_eq!(tab_at_position(&pane, 5), Some(12));
        // Out of range: no-op.
        assert_eq!(tab_at_position(&pane, 6), None);
        assert_eq!(tab_at_position(&pane, 0), None);
        // ⌃9 is the last tab whatever the count.
        assert_eq!(tab_at_position(&pane, 9), Some(12));
        let lone = Pane {
            id: 2,
            tabs: vec![30],
            active: 30,
        };
        assert_eq!(tab_at_position(&lone, 9), Some(30));
        assert_eq!(tab_at_position(&lone, 2), None);
    }

    #[::core::prelude::v1::test]
    fn ctrl_number_defaults_bind_without_touching_cycle_or_zoom() {
        // Palette: every jump variant is fuzzily findable.
        for (query, command) in [
            ("gototab1", Command::JumpToTab(1)),
            ("go to tab 5", Command::JumpToTab(5)),
            ("gototab8", Command::JumpToTab(8)),
            ("gotolasttab", Command::JumpToLastTab),
        ] {
            assert!(
                palette_matches(query, &CommandMru::default())
                    .iter()
                    .any(|(_, cmd)| *cmd == command),
                "palette should match {query}"
            );
        }
        // Keymap: ⌃1–⌃9 bind globally and resolve to their jumps; the
        // Ctrl-Tab cycle is unchanged; the viewer zoom ⌘0/⌘1 bindings are
        // untouched under their viewer context.
        let mut keymap = Keymap::default();
        for (key, command) in shortcut_defaults() {
            keymap.add_bindings([KeyBinding::new(key, Run { command }, None)]);
        }
        for (image_key, image_command) in image_viewer_bindings() {
            keymap.add_bindings([KeyBinding::new(
                image_key,
                Run {
                    command: image_command,
                },
                Some("ImageViewer"),
            )]);
        }
        let no_ctx: Vec<KeyContext> = Vec::new();
        for position in 1..=8 {
            let key = format!("ctrl-{position}");
            let (bindings, _) =
                keymap.bindings_for_input(&[Keystroke::parse(&key).unwrap()], &no_ctx);
            assert!(
                bindings
                    .iter()
                    .any(|binding| binding.action().partial_eq(&Run {
                        command: Command::JumpToTab(position)
                    })),
                "{key} must resolve to its jump"
            );
        }
        let (nine, _) = keymap.bindings_for_input(&[Keystroke::parse("ctrl-9").unwrap()], &no_ctx);
        assert!(nine.iter().any(|binding| binding.action().partial_eq(&Run {
            command: Command::JumpToLastTab
        })));
        // The cycle is unchanged.
        for (key, command) in [
            ("ctrl-tab", Command::NextTab),
            ("ctrl-shift-tab", Command::PreviousTab),
        ] {
            let (bindings, _) =
                keymap.bindings_for_input(&[Keystroke::parse(key).unwrap()], &no_ctx);
            assert!(
                bindings
                    .iter()
                    .any(|binding| binding.action().partial_eq(&Run { command })),
                "{key} cycling must be unchanged"
            );
        }
        // ⌘1 stays Actual Size under ImageViewer; ⌃1 is a different stroke
        // and must not grab it.
        let image_ctx = vec![KeyContext::parse("ImageViewer").unwrap()];
        let (zoom, _) =
            keymap.bindings_for_input(&[Keystroke::parse("cmd-1").unwrap()], &image_ctx);
        assert!(zoom.iter().any(|binding| {
            binding.action().partial_eq(&Run {
                command: image_viewer_bindings()
                    .into_iter()
                    .find(|(key, _)| *key == "cmd-1")
                    .map(|(_, command)| command)
                    .unwrap(),
            })
        }));
        // The jump keys are Settings-editable: they are defaults.
        assert!(
            shortcut_defaults().iter().any(|(key, _)| *key == "ctrl-1")
                && shortcut_defaults().iter().any(|(key, _)| *key == "ctrl-9")
        );
    }

    #[::core::prelude::v1::test]
    fn palette_gate_admits_commands_by_active_tab_kind() {
        let editor = Tab {
            resource: Resource::Editor(7),
            pinned: false,
            preview: false,
        };
        let python = Tab {
            resource: Resource::Editor(8),
            pinned: false,
            preview: false,
        };
        let json_editor = Tab {
            resource: Resource::Editor(9),
            pinned: false,
            preview: false,
        };
        let image = Tab {
            resource: Resource::Media {
                path: PathBuf::from("x.png"),
                state: MediaState::Image {
                    zoom: omni_core::ZoomState::default(),
                },
            },
            pinned: false,
            preview: false,
        };
        let terminal = Tab {
            resource: Resource::Terminal(PathBuf::from("/tmp")),
            pinned: false,
            preview: false,
        };
        let directory = Tab {
            resource: Resource::Directory(PathBuf::from("/tmp")),
            pinned: false,
            preview: false,
        };
        let browser = Tab {
            resource: Resource::Browser(String::new()),
            pinned: false,
            preview: false,
        };
        let md_preview = Tab {
            resource: Resource::Media {
                path: PathBuf::from("/tmp/note.md"),
                state: MediaState::Markdown {},
            },
            pinned: false,
            preview: false,
        };
        let md_editor_path = Path::new("/tmp/note.md");

        // The required regression pin: Pan Image Up is absent while a
        // Python editor tab is active — through the same gate the palette
        // uses at query time.
        let pan_up = || {
            Command::Viewer(crate::viewer_commands::ViewerCommand::Image(
                crate::viewer_commands::ImageViewCommand::PanUp,
            ))
        };
        let zoom_in = || {
            Command::Viewer(crate::viewer_commands::ViewerCommand::Image(
                crate::viewer_commands::ImageViewCommand::ZoomIn,
            ))
        };
        assert!(!palette_command_applies(
            Some(&python),
            None,
            None,
            None,
            &pan_up()
        ));
        assert!(palette_command_applies(
            Some(&image),
            None,
            None,
            None,
            &pan_up()
        ));
        for active in [&terminal, &directory, &browser, &editor, &python] {
            assert!(!palette_command_applies(
                Some(active),
                None,
                None,
                None,
                &zoom_in()
            ));
        }
        // Editor-only verbs need an editor tab; JSON verbs additionally a
        // JSON editor (pathed language here — no sniff in this gate).
        assert!(palette_command_applies(
            Some(&editor),
            None,
            None,
            None,
            &Command::Save
        ));
        assert!(palette_command_applies(
            Some(&editor),
            None,
            None,
            None,
            &Command::SaveAs
        ));
        for active in [&image, &terminal, &directory, &browser] {
            assert!(!palette_command_applies(
                Some(active),
                None,
                None,
                None,
                &Command::Save
            ));
        }
        assert!(!palette_command_applies(
            Some(&python),
            Some("python"),
            Some("python"),
            None,
            &Command::FormatJson
        ));
        assert!(palette_command_applies(
            Some(&json_editor),
            Some("json"),
            Some("json"),
            None,
            &Command::FormatJson
        ));
        for verb in [
            Command::ValidateJson,
            Command::MinifyJson,
            Command::ShowJsonTree,
        ] {
            assert!(!palette_command_applies(
                Some(&python),
                Some("python"),
                Some("python"),
                None,
                &verb
            ));
            assert!(palette_command_applies(
                Some(&json_editor),
                Some("json"),
                Some("json"),
                None,
                &verb
            ));
        }
        // Markdown toggles gate per their own tab-kind guards: Edit Source
        // only under a Markdown preview, Preview only under an editor of a
        // Markdown path.
        assert!(palette_command_applies(
            Some(&md_preview),
            None,
            None,
            None,
            &Command::EditMarkdownSource
        ));
        assert!(!palette_command_applies(
            Some(&terminal),
            None,
            None,
            None,
            &Command::EditMarkdownSource
        ));
        assert!(palette_command_applies(
            Some(&python),
            Some("python"),
            Some("python"),
            Some(md_editor_path),
            &Command::PreviewMarkdown
        ));
        assert!(!palette_command_applies(
            Some(&python),
            Some("python"),
            Some("python"),
            Some(Path::new("/tmp/note.py")),
            &Command::PreviewMarkdown
        ));
        assert!(!palette_command_applies(
            Some(&md_preview),
            None,
            None,
            Some(md_editor_path),
            &Command::PreviewMarkdown
        ));
        // Window, tab, split, sidebar and settings verbs apply everywhere.
        let everywhere = [
            Command::NewTab,
            Command::Close,
            Command::SplitRight,
            Command::SplitLeft,
            Command::Explorer,
            Command::Inspector,
            Command::Settings,
            Command::FindFile,
            Command::SwapPanes,
            Command::EqualizeSplits,
        ];
        for active in [&editor, &python, &image, &terminal, &directory, &browser] {
            for verb in &everywhere {
                assert!(
                    palette_command_applies(Some(active), None, None, None, verb),
                    "{verb:?} must apply on every tab kind"
                );
            }
        }
        // No active tab at all: only the everywhere verbs apply.
        assert!(palette_command_applies(
            None,
            None,
            None,
            None,
            &Command::NewTab
        ));
        assert!(!palette_command_applies(
            None,
            None,
            None,
            None,
            &Command::Save
        ));
    }

    #[::core::prelude::v1::test]
    fn json_commands_are_palette_entries_only() {
        for (query, command) in [
            ("formatjson", Command::FormatJson),
            ("minifyjson", Command::MinifyJson),
            ("validatejson", Command::ValidateJson),
            ("showjsontree", Command::ShowJsonTree),
            ("json tree", Command::ShowJsonTree),
        ] {
            assert!(
                palette_matches(query, &CommandMru::default())
                    .iter()
                    .any(|(_, cmd)| *cmd == command),
                "palette should match {query}"
            );
        }

        // Palette-only: no keybinding anywhere — global defaults or any
        // viewer context — resolves to a JSON command.
        let json = [
            Command::FormatJson,
            Command::MinifyJson,
            Command::ValidateJson,
            Command::ShowJsonTree,
        ];
        let mut keymap = Keymap::default();
        for (key, command) in shortcut_defaults() {
            keymap.add_bindings([KeyBinding::new(key, Run { command }, None)]);
            assert!(!json.contains(&command), "JSON commands take no keybinding");
        }
        let viewer_groups = image_viewer_bindings()
            .into_iter()
            .map(|(k, c)| (k, c, "ImageViewer"))
            .chain(pdf_viewer_bindings())
            .chain(sheet_viewer_bindings())
            .chain(audio_viewer_bindings());
        for (key, command, ctx) in viewer_groups {
            assert!(!json.contains(&command), "JSON commands take no keybinding");
            keymap.add_bindings([KeyBinding::new(key, Run { command }, Some(ctx))]);
        }
        for context in ["ImageViewer", "PdfViewer", "SheetViewer", "AudioViewer"] {
            let ctx = vec![KeyContext::parse(context).unwrap()];
            for (key, _) in shortcut_defaults() {
                let (bindings, _) =
                    keymap.bindings_for_input(&[Keystroke::parse(key).unwrap()], &ctx);
                for binding in bindings {
                    let run_matches_json = json
                        .iter()
                        .any(|cmd| binding.action().partial_eq(&Run { command: *cmd }));
                    assert!(
                        !run_matches_json,
                        "{context} resolved a JSON command for {key}"
                    );
                }
            }
        }
    }

    #[::core::prelude::v1::test]
    fn json_commands_qualify_only_on_json_editor_tabs() {
        let editor = Tab {
            resource: Resource::Editor(7),
            pinned: false,
            preview: false,
        };
        assert!(json_command_applies(Some(&editor), "json"));
        assert!(!json_command_applies(Some(&editor), "python"));
        assert!(!json_command_applies(Some(&editor), "text"));

        let non_editors = [
            tab(Resource::Media {
                path: PathBuf::from("/tmp/photo.png"),
                state: Default::default(),
            }),
            tab(Resource::File(PathBuf::from("/tmp/huge.json"))),
            tab(Resource::Directory(PathBuf::from("/tmp"))),
            tab(Resource::Terminal(PathBuf::from("/tmp"))),
            tab(Resource::Browser(String::new())),
        ];
        for non_editor in &non_editors {
            assert!(
                !json_command_applies(Some(non_editor), "json"),
                "{:?} must never qualify",
                non_editor.resource
            );
        }
        assert!(!json_command_applies(None, "json"));
    }

    #[::core::prelude::v1::test]
    fn markdown_conversion_commands_gate_exactly_and_take_no_keybindings() {
        // Palette: both commands are fuzzy-findable.
        for (query, command) in [
            ("editsource", Command::EditMarkdownSource),
            ("editmarkdown", Command::EditMarkdownSource),
            ("previewmarkdown", Command::PreviewMarkdown),
            ("previewmd", Command::PreviewMarkdown),
        ] {
            assert!(
                palette_matches(query, &CommandMru::default())
                    .iter()
                    .any(|(_, cmd)| *cmd == command),
                "palette should match {query}"
            );
        }

        // Gating: Edit Source only on a Markdown preview tab; Preview only
        // on an editor tab whose document path is Markdown.
        let markdown_path = PathBuf::from("/tmp/notes.md");
        let other_path = PathBuf::from("/tmp/notes.txt");
        let preview_tab = tab(Resource::Media {
            path: markdown_path.clone(),
            state: MediaState::Markdown {},
        });
        let image_tab = tab(Resource::Media {
            path: PathBuf::from("/tmp/photo.png"),
            state: Default::default(),
        });
        let editor_tab = tab(Resource::Editor(7));

        assert!(edit_markdown_applies(Some(&preview_tab)));
        assert!(!edit_markdown_applies(Some(&editor_tab)));
        assert!(!edit_markdown_applies(Some(&image_tab)));
        assert!(!edit_markdown_applies(None));

        assert!(preview_markdown_applies(
            Some(&editor_tab),
            Some(markdown_path.as_path())
        ));
        assert!(
            !preview_markdown_applies(Some(&editor_tab), Some(other_path.as_path())),
            "non-markdown editors never qualify"
        );
        assert!(
            !preview_markdown_applies(Some(&editor_tab), None),
            "scratch editors have no path and never qualify"
        );
        assert!(!preview_markdown_applies(
            Some(&preview_tab),
            Some(markdown_path.as_path())
        ));
        assert!(!preview_markdown_applies(
            None,
            Some(markdown_path.as_path())
        ));

        // Palette-only in v1: no default keybinding anywhere — global
        // defaults or any viewer context resolves neither command.
        let conversions = [Command::EditMarkdownSource, Command::PreviewMarkdown];
        let mut keymap = Keymap::default();
        for (key, command) in shortcut_defaults() {
            keymap.add_bindings([KeyBinding::new(key, Run { command }, None)]);
            assert!(
                !conversions.contains(&command),
                "conversion commands take no default keybinding"
            );
        }
        let viewer_groups = image_viewer_bindings()
            .into_iter()
            .map(|(k, c)| (k, c, "ImageViewer"))
            .chain(pdf_viewer_bindings())
            .chain(sheet_viewer_bindings())
            .chain(audio_viewer_bindings());
        for (key, command, ctx) in viewer_groups {
            assert!(!conversions.contains(&command));
            keymap.add_bindings([KeyBinding::new(key, Run { command }, Some(ctx))]);
        }
        for context in ["ImageViewer", "PdfViewer", "SheetViewer", "AudioViewer"] {
            let ctx = vec![KeyContext::parse(context).unwrap()];
            for key in shortcut_defaults().map(|(key, _)| key) {
                let (bindings, _) =
                    keymap.bindings_for_input(&[Keystroke::parse(key).unwrap()], &ctx);
                for binding in bindings {
                    let is_conversion = conversions
                        .iter()
                        .any(|cmd| binding.action().partial_eq(&Run { command: *cmd }));
                    assert!(
                        !is_conversion,
                        "{context} resolved a conversion command for {key}"
                    );
                }
            }
        }
    }

    #[::core::prelude::v1::test]
    fn focus_navigation_binds_and_splits_rebind_to_shift_arrows() {
        // The six focus commands are palette rows, findable by fragments.
        for (query, command) in [
            ("focuspaneleft", Command::FocusPaneLeft),
            ("focus pane right", Command::FocusPaneRight),
            ("focuspaneup", Command::FocusPaneUp),
            ("focuspanedown", Command::FocusPaneDown),
            ("focusnextpane", Command::FocusNextPane),
            ("focusprevious", Command::FocusPreviousPane),
            ("splitleft", Command::SplitLeft),
            ("splitup", Command::SplitUp),
        ] {
            assert!(
                palette_matches(query, &CommandMru::default())
                    .iter()
                    .any(|(_, cmd)| *cmd == command),
                "palette should match {query}"
            );
        }

        // Post-rebind defaults: splits moved to the ⇧ arrows, the plain
        // arrows focus, ctrl-alt cycles.
        let mut keymap = Keymap::default();
        for (key, command) in shortcut_defaults() {
            keymap.add_bindings([KeyBinding::new(key, Run { command }, None)]);
        }
        let expected = [
            ("cmd-alt-shift-right", Command::SplitRight),
            ("cmd-alt-shift-down", Command::SplitDown),
            ("cmd-alt-shift-left", Command::SplitLeft),
            ("cmd-alt-shift-up", Command::SplitUp),
            ("cmd-alt-left", Command::FocusPaneLeft),
            ("cmd-alt-right", Command::FocusPaneRight),
            ("cmd-alt-up", Command::FocusPaneUp),
            ("cmd-alt-down", Command::FocusPaneDown),
            ("ctrl-alt-right", Command::FocusNextPane),
            ("ctrl-alt-left", Command::FocusPreviousPane),
        ];
        let no_ctx: Vec<KeyContext> = Vec::new();
        for (key, command) in expected {
            assert!(valid_shortcut(key), "invalid focus/split shortcut: {key}");
            let stroke = Keystroke::parse(key).unwrap();
            let (bindings, _) = keymap.bindings_for_input(&[stroke], &no_ctx);
            assert!(
                bindings
                    .iter()
                    .any(|binding| binding.action().partial_eq(&Run { command })),
                "{key} must resolve to its focus/split command"
            );
        }
        // The old split keys now resolve to the focus commands, never the
        // splits.
        for (key, command) in [
            ("cmd-alt-right", Command::FocusPaneRight),
            ("cmd-alt-down", Command::FocusPaneDown),
        ] {
            let (bindings, _) =
                keymap.bindings_for_input(&[Keystroke::parse(key).unwrap()], &no_ctx);
            assert!(
                bindings
                    .iter()
                    .any(|binding| binding.action().partial_eq(&Run { command })),
                "{key} must resolve to the focus command after the rebind"
            );
            assert!(
                !bindings
                    .iter()
                    .any(|binding| binding.action().partial_eq(&Run {
                        command: Command::SplitRight
                    }))
                    && !bindings
                        .iter()
                        .any(|binding| binding.action().partial_eq(&Run {
                            command: Command::SplitDown
                        })),
                "{key} must not split after the rebind"
            );
        }
    }

    #[::core::prelude::v1::test]
    fn swap_and_equalize_are_palette_only_arrangement_commands() {
        // Palette: findable by full name and fragments.
        for (query, command) in [
            ("swappanes", Command::SwapPanes),
            ("swap panes", Command::SwapPanes),
            ("equalizesplits", Command::EqualizeSplits),
            ("equalize", Command::EqualizeSplits),
        ] {
            assert!(
                palette_matches(query, &CommandMru::default())
                    .iter()
                    .any(|(_, cmd)| *cmd == command),
                "palette should match {query}"
            );
        }

        // Palette-only: no default binding anywhere resolves to them.
        let arrangement = [Command::SwapPanes, Command::EqualizeSplits];
        let mut keymap = Keymap::default();
        for (key, command) in shortcut_defaults() {
            keymap.add_bindings([KeyBinding::new(key, Run { command }, None)]);
            assert!(
                !arrangement.contains(&command),
                "arrangement commands take no keybinding"
            );
        }
        let no_ctx: Vec<KeyContext> = Vec::new();
        for (key, _) in shortcut_defaults() {
            let (bindings, _) =
                keymap.bindings_for_input(&[Keystroke::parse(key).unwrap()], &no_ctx);
            for binding in bindings {
                let run_matches = arrangement
                    .iter()
                    .any(|cmd| binding.action().partial_eq(&Run { command: *cmd }));
                assert!(
                    !run_matches,
                    "a default binding resolved an arrangement command"
                );
            }
        }
    }

    #[::core::prelude::v1::test]
    fn find_across_roots_routes_and_binds_like_a_window_command() {
        // The ⌘K palette lists it, by full name and fuzzy fragments.
        assert!(
            palette_matches("findroots", &CommandMru::default())
                .iter()
                .any(|(_, cmd)| *cmd == Command::FindAcrossRoots)
        );
        assert!(
            palette_matches("across", &CommandMru::default())
                .iter()
                .any(|(_, cmd)| *cmd == Command::FindAcrossRoots)
        );

        // A global default binding exists, parses, and is the only way the
        // command is bound (no viewer context takes it).
        let entry = shortcut_defaults()
            .into_iter()
            .find(|(key, _)| *key == "cmd-shift-f")
            .expect("cmd-shift-f must be a shortcut default");
        assert_eq!(entry.1, Command::FindAcrossRoots);
        assert!(valid_shortcut("cmd-shift-f"));

        let mut keymap = Keymap::default();
        for (key, command) in shortcut_defaults() {
            keymap.add_bindings([KeyBinding::new(key, Run { command }, None)]);
        }
        let viewer_groups = image_viewer_bindings()
            .into_iter()
            .map(|(k, c)| (k, c, "ImageViewer"))
            .chain(pdf_viewer_bindings())
            .chain(sheet_viewer_bindings())
            .chain(audio_viewer_bindings());
        for (key, command, ctx) in viewer_groups {
            keymap.add_bindings([KeyBinding::new(key, Run { command }, Some(ctx))]);
        }
        keymap.add_bindings([KeyBinding::new(
            "escape",
            Run {
                command: Command::CloseFindRoots,
            },
            Some("FindRoots"),
        )]);
        let find_ctx = vec![KeyContext::parse("FindRoots").unwrap()];
        let (esc_b, _) =
            keymap.bindings_for_input(&[Keystroke::parse("escape").unwrap()], &find_ctx);
        assert!(
            esc_b
                .iter()
                .any(|binding| binding.action().partial_eq(&Run {
                    command: Command::CloseFindRoots
                }))
        );
        let stroke = Keystroke::parse("cmd-shift-f").expect("parse cmd-shift-f");
        let no_ctx: Vec<KeyContext> = Vec::new();
        let (bindings, _) = keymap.bindings_for_input(&[stroke.clone()], &no_ctx);
        assert!(
            bindings
                .iter()
                .any(|binding| binding.action().partial_eq(&Run {
                    command: Command::FindAcrossRoots
                }))
        );
        for context in ["ImageViewer", "PdfViewer", "SheetViewer", "AudioViewer"] {
            let ctx = vec![KeyContext::parse(context).unwrap()];
            let (bindings, _) = keymap.bindings_for_input(&[stroke.clone()], &ctx);
            assert!(
                bindings
                    .iter()
                    .any(|binding| binding.action().partial_eq(&Run {
                        command: Command::FindAcrossRoots
                    })),
                "{context} must not take cmd-shift-f"
            );
        }
    }
}
