//! GPUI-free Keyboard Shortcuts cheatsheet builder: categorizes the global
//! shortcut registry into fixed sections, applies valid Settings overrides
//! (falling back to defaults), consolidates viewer context-binding aliases,
//! formats canonical macOS glyphs, and live-filters entries. Rendering is a
//! thin overlay-host pass over these plain values.

use crate::command_registry::{
    KEY_CTX_FILES, KEY_CTX_FILES_NON_INPUT, UNBOUND_CHEATSHEET_COMMANDS, editor_keys,
    palette_label, unbound_shortcuts,
};
use crate::commands::Command;
use crate::files::{Command as FilesCommand, TableCommand};
use crate::viewer_commands::{
    AudioCommand, DocCommand, EpubCommand, EpubExportScope, ImageViewCommand, PdfCommand,
    SheetCommand, ViewerCommand,
};
use gpui_component::kbd::Kbd;
use std::collections::BTreeMap;

/// The five fixed cheatsheet categories, in display order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShortcutCategory {
    GeneralMenus,
    TabsPanes,
    ExplorerFiles,
    EditorFind,
    Viewers,
}

impl ShortcutCategory {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            ShortcutCategory::GeneralMenus => "General & Menus",
            ShortcutCategory::TabsPanes => "Tabs & Panes",
            ShortcutCategory::ExplorerFiles => "Explorer & Files",
            ShortcutCategory::EditorFind => "Editor & Find",
            ShortcutCategory::Viewers => "Viewers",
        }
    }

    pub(crate) const ALL: [ShortcutCategory; 5] = [
        ShortcutCategory::GeneralMenus,
        ShortcutCategory::TabsPanes,
        ShortcutCategory::ExplorerFiles,
        ShortcutCategory::EditorFind,
        ShortcutCategory::Viewers,
    ];
}

/// One declarative Explorer & directory-tab shortcut (#300): the key parts
/// the Explorer key handler matches, the cheatsheet action label, and — when
/// the binding routes through `Files::key` — the files command it dispatches.
/// GPUI-free: modifier flags plus a `Keystroke`-named key; `spec()` renders
/// the registry-style string the cheatsheet formats.
pub(crate) struct ExplorerShortcut {
    pub(crate) cmd: bool,
    pub(crate) shift: bool,
    pub(crate) alt: bool,
    pub(crate) key: &'static str,
    pub(crate) action: &'static str,
    /// `None` when the handler consuming this binding lives elsewhere
    /// (workspace action dispatch or the Files selection-navigation match).
    pub(crate) files_command: Option<crate::files::TableCommand>,
    /// The Explorer handler only consumes the binding when a row is selected.
    pub(crate) needs_selection: bool,
    /// Canonical glyph override when `Kbd::format` can't distinguish the key
    /// (it renders both `backspace` and `delete` as ⌫); `None` formats via
    /// `format_key`.
    pub(crate) display: Option<&'static str>,
}

impl ExplorerShortcut {
    /// Whether this platform has what the key does.
    fn offered(&self) -> bool {
        match self.files_command {
            Some(crate::files::TableCommand::Unified(command)) => crate::platform::offers(&command),
            _ => crate::platform::TRASH || self.action != "Delete",
        }
    }

    /// Registry-style keystroke spec ("shift-cmd-n") for glyph formatting
    /// and raw-key filtering.
    pub(crate) fn spec(&self) -> String {
        let mut parts: Vec<&str> = Vec::new();
        if self.alt {
            parts.push("alt");
        }
        if self.shift {
            parts.push("shift");
        }
        if self.cmd {
            parts.push(if cfg!(target_os = "macos") {
                "cmd"
            } else {
                "ctrl"
            });
        }
        parts.push(self.key);
        parts.join("-")
    }
}

const fn es(
    cmd: bool,
    shift: bool,
    alt: bool,
    key: &'static str,
    action: &'static str,
    files_command: Option<crate::files::TableCommand>,
    needs_selection: bool,
) -> ExplorerShortcut {
    ExplorerShortcut {
        cmd,
        shift,
        alt,
        key,
        action,
        files_command,
        needs_selection,
        display: None,
    }
}

/// Same as `es` but with a canonical glyph override (⌦ for forward delete).
const fn esd(
    cmd: bool,
    shift: bool,
    alt: bool,
    key: &'static str,
    action: &'static str,
    files_command: Option<crate::files::TableCommand>,
    needs_selection: bool,
    display: &'static str,
) -> ExplorerShortcut {
    ExplorerShortcut {
        cmd,
        shift,
        alt,
        key,
        action,
        files_command,
        needs_selection,
        display: Some(display),
    }
}

/// The shared Explorer & directory-tab shortcut table (#300): the single
/// source for the cheatsheet's `Explorer & Files` section (and, in a later
/// slice, Explorer toolbar tooltips). Entries whose `files_command` is
/// `Some` are consumed directly by `Files::key` via `lookup_explorer_shortcut`
/// so the table and the handlers cannot drift; the `None` entries are
/// consumed by the workspace action registry (Copy Path, Delete) or the
/// Files selection-navigation match (arrows, Enter).
pub(crate) const EXPLORER_SHORTCUTS: &[ExplorerShortcut] = &[
    es(
        true,
        false,
        false,
        "l",
        "Focus Location",
        Some(TableCommand::Private(FilesCommand::Location)),
        false,
    ),
    es(
        true,
        false,
        false,
        "[",
        "Go Back",
        Some(TableCommand::Private(FilesCommand::Back)),
        false,
    ),
    es(
        true,
        false,
        false,
        "]",
        "Go Forward",
        Some(TableCommand::Private(FilesCommand::Forward)),
        false,
    ),
    es(
        true,
        false,
        false,
        "up",
        "Open Enclosing Folder",
        Some(TableCommand::Private(FilesCommand::Up)),
        false,
    ),
    // Toggle Hidden Files (⌘.) retired from this table (#354): it is the
    // unified global workspace command, categorized under Explorer & Files
    // from the registry's GLOBAL_SHORTCUTS row with live override support.
    es(
        true,
        false,
        false,
        "r",
        "Refresh",
        Some(TableCommand::Private(FilesCommand::Refresh)),
        false,
    ),
    es(
        true,
        false,
        false,
        "z",
        "Undo",
        Some(TableCommand::Private(FilesCommand::Undo)),
        false,
    ),
    es(
        true,
        false,
        false,
        "v",
        "Paste",
        Some(TableCommand::Unified(Command::PasteFiles)),
        false,
    ),
    es(
        true,
        true,
        false,
        "n",
        "New Folder",
        Some(TableCommand::Unified(Command::NewFolder)),
        false,
    ),
    es(
        true,
        false,
        false,
        "c",
        "Copy",
        Some(TableCommand::Unified(Command::CopyFiles)),
        true,
    ),
    // Copy Path is dispatched by the workspace ⌘⌥C global action, not
    // Files::key, so it carries no files command.
    es(true, false, true, "c", "Copy Path", None, true),
    // #321: Show in Finder carries exactly one shortcut — the workspace
    // ⌥⌘R global — so the Explorer table no longer re-binds it; the row
    // comes from the registry section like Copy Path's ⌘⌥C.
    // Get Info (⌘I) is dispatched through the workspace unified registry
    // (cmd-i → GetInfo in the Files && !Input context, #309), mirroring
    // ⌘D, so it can never shadow text-editor shortcuts; no files command.
    es(true, false, false, "i", "Get Info", None, true),
    es(
        true,
        false,
        false,
        "x",
        "Cut",
        Some(TableCommand::Unified(Command::CutFiles)),
        true,
    ),
    // Duplicate (⌘D) is dispatched through the workspace unified registry
    // (cmd-d → Duplicate in the Files && !Input context, #294), so it can
    // never shadow text-editor shortcuts; no files command here.
    es(true, false, false, "d", "Duplicate", None, true),
    es(
        false,
        false,
        false,
        "space",
        "Quick Look",
        Some(TableCommand::Unified(Command::QuickLook)),
        true,
    ),
    // #374: F2 is retired — Enter (↩) starts the in-row rename on a single
    // selected file (#373), so the table only advertises the live binding.
    esd(false, false, false, "enter", "Rename", None, true, "↩"),
    // Delete is dispatched through the workspace context bindings
    // (backspace / delete → DeleteFile in the Files && !Input context).
    es(false, false, false, "backspace", "Delete", None, true),
    // Kbd formats both delete keys as ⌫, so the forward-delete row carries
    // a canonical ⌦ glyph override.
    esd(false, false, false, "delete", "Delete", None, true, "⌦"),
    // Selection navigation handled by Files::key's navigation match.
    es(false, false, false, "down", "Select Next Row", None, true),
    es(false, false, false, "up", "Select Previous Row", None, true),
    es(false, false, false, "left", "Collapse Folder", None, true),
    es(false, false, false, "right", "Expand Folder", None, true),
    // #374: ⌘↓ keeps opening the selected item (folder or file) through the
    // navigation match's CommandDown intent; the row documents it.
    esd(
        true,
        false,
        false,
        "down",
        "Open Selected",
        None,
        true,
        "⌘↓",
    ),
];

/// The Explorer key handler's dispatch lookup: the first table entry whose
/// key parts match and that routes through `Files::key`. Modifier flags must
/// match exactly, so ⌘⌥C (workspace Copy Path) never dispatches a files
/// command. ⌘↑ still requires the caller's own history guard.
pub(crate) fn lookup_explorer_shortcut(
    cmd: bool,
    shift: bool,
    alt: bool,
    key: &str,
) -> Option<&'static ExplorerShortcut> {
    EXPLORER_SHORTCUTS.iter().find(|s| {
        s.files_command.is_some()
            && s.offered()
            && s.cmd == cmd
            && s.shift == shift
            && s.alt == alt
            && s.key == key
    })
}

/// The unified registry command whose Settings override a shared-table row
/// displays: rows dispatched by the workspace global registry resolve their
/// hint live from the overrides (#321), exactly like the GLOBAL_SHORTCUTS
/// cheatsheet rows. `None` rows keep the declarative table's static hint.
fn explorer_row_override(entry: &ExplorerShortcut) -> Option<Command> {
    match (entry.action, entry.files_command) {
        ("Copy Path", None) => Some(Command::CopyPath),
        _ => None,
    }
}

/// Glyph string for a shared-table action (`Go Back` → `⌘[`), honoring the
/// canonical display override. `None` when the action is not in the table.
pub(crate) fn explorer_shortcut_glyph(action: &str) -> Option<String> {
    EXPLORER_SHORTCUTS
        .iter()
        .find(|e| e.action == action)
        .map(|e| {
            e.display
                .map(crate::platform::glyphs)
                .unwrap_or_else(|| format_key(&e.spec()))
        })
}

/// Toolbar tooltip for an Explorer control (#302): `"Action (glyph)"` via the
/// #299 formatter, with the shortcut glyph derived from the shared #300 table
/// so a tooltip and its cheatsheet row cannot drift. Controls without a
/// binding (`More Actions`, `New Folder`) render the bare label.
pub(crate) fn explorer_tooltip(label: &str, action: &str) -> String {
    crate::tooltip::format_tooltip(label, explorer_shortcut_glyph(action).as_deref())
}

/// One action-and-shortcut cheatsheet row. `raw_keys` keeps the registry
/// spelling so filtering can match both the formatted glyphs and the raw text.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ShortcutEntry {
    pub(crate) action: String,
    pub(crate) shortcut: String,
    pub(crate) raw_keys: Vec<String>,
}

/// A category section with its entries; empty sections are omitted at render.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ShortcutSection {
    pub(crate) category: ShortcutCategory,
    pub(crate) entries: Vec<ShortcutEntry>,
}

/// Canonical macOS glyph formatting of a registry shortcut key
/// (`cmd-alt-left` → `⌥⌘←`), multi-stroke sequences joined with spaces.
/// Unparseable parts pass through unchanged rather than dropping rows.
pub(crate) fn format_key(key: &str) -> String {
    key.split_whitespace()
        .map(|part| match crate::commands::parse_keystroke(part) {
            Ok(stroke) => Kbd::format(&stroke),
            Err(_) => part.to_owned(),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Every command lands in exactly one category. The Explorer & Files section
/// is populated separately from the declarative Explorer shortcut table
/// (#300), not from the global command registry.
pub(crate) const fn categorize(command: &Command) -> ShortcutCategory {
    match command {
        Command::Save | Command::SaveAs | Command::FindFile | Command::FindAcrossRoots => {
            ShortcutCategory::EditorFind
        }
        Command::NewTab
        | Command::NextTab
        | Command::PreviousTab
        | Command::Close
        | Command::JumpToTab(_)
        | Command::JumpToLastTab
        | Command::ReopenClosedTab
        | Command::DuplicateTab
        | Command::SplitRight
        | Command::SplitDown
        | Command::SplitLeft
        | Command::SplitUp
        | Command::FocusPaneLeft
        | Command::FocusPaneRight
        | Command::FocusPaneUp
        | Command::FocusPaneDown
        | Command::FocusNextPane
        | Command::FocusPreviousPane => ShortcutCategory::TabsPanes,
        Command::Viewer(_) => ShortcutCategory::Viewers,
        // #354: the unified Toggle Hidden Files global command lists exactly
        // once under Explorer & Files, straight from GLOBAL_SHORTCUTS.
        Command::ToggleHiddenFiles => ShortcutCategory::ExplorerFiles,
        _ => ShortcutCategory::GeneralMenus,
    }
}

/// Viewer commands surfaced in the cheatsheet without a default binding
/// (#398): the four EPUB text/Markdown exports list under Viewers with a
/// `—` shortcut column, so discovery never invents a keybinding.
const UNBOUND_EPUB_EXPORTS: [Command; 5] = [
    epub_export(EpubCommand::ExportRichPdf),
    epub_export(EpubCommand::ExportText(EpubExportScope::Book)),
    epub_export(EpubCommand::ExportMarkdown(EpubExportScope::Book)),
    epub_export(EpubCommand::ExportText(EpubExportScope::Chapter)),
    epub_export(EpubCommand::ExportMarkdown(EpubExportScope::Chapter)),
];

const fn epub_export(command: EpubCommand) -> Command {
    Command::Viewer(ViewerCommand::Epub(command))
}

/// The name a command goes by in lists of shortcuts.
pub(crate) fn command_name(command: &Command) -> String {
    match command {
        Command::Palette => "Command Palette".to_owned(),
        Command::SelectAll => "Select All".to_owned(),
        // Spec #775: a command without a ⌘K label gets a readable name,
        // never the internal Debug name.
        Command::Copy => "Copy".to_owned(),
        Command::Cut => "Cut".to_owned(),
        Command::Paste => "Paste".to_owned(),
        Command::ExportSelectionMetadata(json) => {
            if *json {
                "Export Selected Files as JSON".to_owned()
            } else {
                "Export Selected Files as CSV".to_owned()
            }
        }
        _ => palette_label(command).map_or_else(|| format!("{command:?}"), str::to_owned),
    }
}

/// Action label for a viewer context-binding command: the palette label when
/// one exists, otherwise a per-variant name for registry-only verbs.
fn viewer_action_label(command: &Command) -> Option<String> {
    if let Some(label) = palette_label(command) {
        return Some(label.to_owned());
    }
    let static_label = match command {
        Command::Viewer(ViewerCommand::Pdf(PdfCommand::CloseFind)) => "Close Find",
        Command::Viewer(ViewerCommand::Sheet(SheetCommand::MoveSelection(dy, dx))) => {
            return Some(
                match (*dy, *dx) {
                    (-1, 0) => "Move Selection Up",
                    (1, 0) => "Move Selection Down",
                    (0, -1) => "Move Selection Left",
                    _ => "Move Selection Right",
                }
                .to_owned(),
            );
        }
        Command::Viewer(ViewerCommand::Sheet(SheetCommand::ExtendSelection(dy, dx))) => {
            return Some(
                match (*dy, *dx) {
                    (-1, 0) => "Extend Selection Up",
                    (1, 0) => "Extend Selection Down",
                    (0, -1) => "Extend Selection Left",
                    _ => "Extend Selection Right",
                }
                .to_owned(),
            );
        }
        Command::Viewer(ViewerCommand::Sheet(SheetCommand::ClearSelection)) => "Clear Selection",
        Command::Viewer(ViewerCommand::Sheet(SheetCommand::CommitCellEditDown)) => {
            "Commit Cell Edit and Move Down"
        }
        Command::Viewer(ViewerCommand::Sheet(SheetCommand::CommitCellEditRight)) => {
            "Commit Cell Edit and Move Right"
        }
        Command::Viewer(ViewerCommand::Sheet(SheetCommand::CancelCellEdit)) => "Cancel Cell Edit",
        Command::Viewer(ViewerCommand::Image(ImageViewCommand::PanUp)) => "Pan Image Up",
        Command::Viewer(ViewerCommand::Image(ImageViewCommand::PanDown)) => "Pan Image Down",
        Command::Viewer(ViewerCommand::Image(ImageViewCommand::PanLeft)) => "Pan Image Left",
        Command::Viewer(ViewerCommand::Image(ImageViewCommand::PanRight)) => "Pan Image Right",
        Command::Viewer(ViewerCommand::Image(ImageViewCommand::NextImage)) => "Next Image",
        Command::Viewer(ViewerCommand::Image(ImageViewCommand::PreviousImage)) => "Previous Image",
        Command::Viewer(ViewerCommand::Image(ImageViewCommand::CopyImage)) => "Copy Image",
        Command::Viewer(ViewerCommand::Audio(AudioCommand::PlayPause)) => "Play/Pause Audio",
        Command::Viewer(ViewerCommand::Doc(DocCommand::CloseFind)) => "Close Document Find",
        _ => return None,
    };
    Some(static_label.to_owned())
}

/// Build the full cheatsheet: every global-shortcut-table entry appears
/// exactly once in its category with its Settings override applied (invalid
/// overrides fall back to the default), followed by viewer context bindings
/// consolidated per command with distinct aliases joined by " or ".
pub(crate) fn build_cheatsheet(overrides: &BTreeMap<String, String>) -> Vec<ShortcutSection> {
    let mut sections: Vec<ShortcutSection> = ShortcutCategory::ALL
        .map(|category| ShortcutSection {
            category,
            entries: Vec::new(),
        })
        .into_iter()
        .collect();
    for &(default, command, _) in crate::platform::global_shortcuts() {
        let name = format!("{command:?}");
        let key = overrides
            .get(&name)
            .filter(|key| crate::commands::valid_shortcut(key))
            .map_or(default, String::as_str);
        let action = command_name(&command);
        push_entry(&mut sections, categorize(&command), action, key);
    }
    for command in unbound_shortcuts() {
        let key = overrides
            .get(&format!("{command:?}"))
            .filter(|key| crate::commands::valid_shortcut(key));
        let (Some(action), Some(section)) = (
            palette_label(&command),
            sections
                .iter_mut()
                .find(|section| section.category == categorize(&command)),
        ) else {
            continue;
        };
        section.entries.push(ShortcutEntry {
            action: action.to_owned(),
            shortcut: key.map(|key| format_key(key)).unwrap_or_default(),
            raw_keys: key.cloned().into_iter().collect(),
        });
    }
    for (command, keys) in grouped_editor_keys(overrides) {
        let Some(action) = palette_label(&command) else {
            continue;
        };
        if let Some(section) = sections
            .iter_mut()
            .find(|section| section.category == ShortcutCategory::EditorFind)
        {
            section.entries.push(ShortcutEntry {
                action: action.to_owned(),
                shortcut: keys
                    .iter()
                    .filter(|key| !key.is_empty())
                    .map(|key| format_key(key))
                    .collect::<Vec<_>>()
                    .join(" or "),
                raw_keys: keys.into_iter().filter(|key| !key.is_empty()).collect(),
            });
        }
    }
    // Explorer & Files: the declarative Explorer shortcut table (#300).
    // An entry whose (action, shortcut) row already appears in another
    // section (e.g. Copy Path under General & Menus) is skipped to avoid
    // noisy duplicates.
    let existing: Vec<(String, String)> = sections
        .iter()
        .flat_map(|section| {
            section
                .entries
                .iter()
                .map(|entry| (entry.action.clone(), entry.shortcut.clone()))
        })
        .collect();
    let explorer = sections
        .iter_mut()
        .find(|section| section.category == ShortcutCategory::ExplorerFiles)
        .expect("explorer section exists");
    for entry in EXPLORER_SHORTCUTS.iter().filter(|entry| entry.offered()) {
        let spec = entry.spec();
        // The declarative table stays the source of the action rows (#300);
        // only the rendered hint resolves live: a row dispatched by a
        // unified registry command (Copy Path's ⌥⌘C, #321) shows its
        // Settings override exactly like the GLOBAL_SHORTCUTS rows above,
        // so the cross-section dedup below collapses on the active binding.
        let static_hint = entry
            .display
            .map(crate::platform::glyphs)
            .unwrap_or_else(|| format_key(&spec));
        let shortcut = explorer_row_override(entry)
            .and_then(|command| {
                let name = format!("{command:?}");
                overrides
                    .get(&name)
                    .filter(|key| crate::commands::valid_shortcut(key))
                    .map(|key| format_key(key))
            })
            .unwrap_or(static_hint);
        if existing
            .iter()
            .any(|(action, seen)| action == entry.action && seen == &shortcut)
        {
            continue;
        }
        explorer.entries.push(ShortcutEntry {
            action: entry.action.to_owned(),
            shortcut,
            raw_keys: vec![spec],
        });
    }
    // Viewer context bindings: group by command, merging alias keys across
    // contexts (e.g. Find Next via ↩ and ⌘G). The Files context is the
    // explorer slice's subject (#300), not a viewer row.
    let mut grouped: Vec<(Command, String, Vec<String>)> = Vec::new();
    for &(key, command, ctx) in crate::platform::context_bindings() {
        if ctx == KEY_CTX_FILES_NON_INPUT || ctx == KEY_CTX_FILES {
            continue;
        }
        match grouped.iter_mut().find(|(seen, _, _)| *seen == command) {
            Some((_, _, keys)) => {
                if !keys.iter().any(|seen| seen == key) {
                    keys.push(key.to_owned());
                }
            }
            None => grouped.push((command, key.to_owned(), vec![key.to_owned()])),
        }
    }
    for (command, _, keys) in grouped {
        let Some(action) = viewer_action_label(&command) else {
            continue;
        };
        let shortcut = keys
            .iter()
            .map(|key| format_key(key))
            .collect::<Vec<_>>()
            .join(" or ");
        if let Some(section) = sections
            .iter_mut()
            .find(|section| section.category == ShortcutCategory::Viewers)
        {
            section.entries.push(ShortcutEntry {
                action,
                shortcut,
                raw_keys: keys,
            });
        }
    }
    // Unbound registry rows (#395): palette commands with no default
    // keybinding still list under Viewers with an empty shortcut column.
    for &command in UNBOUND_CHEATSHEET_COMMANDS
        .iter()
        .filter(|command| crate::platform::offers(command))
    {
        let Some(action) = palette_label(&command) else {
            continue;
        };
        if let Some(section) = sections
            .iter_mut()
            .find(|section| section.category == ShortcutCategory::Viewers)
        {
            section.entries.push(ShortcutEntry {
                action: action.to_owned(),
                shortcut: String::new(),
                raw_keys: Vec::new(),
            });
        }
    }
    // The #398 EPUB text/Markdown exports: registered rows with no default
    // binding, listed so the cheatsheet stays in registry parity.
    if let Some(section) = sections
        .iter_mut()
        .find(|section| section.category == ShortcutCategory::Viewers)
    {
        for command in UNBOUND_EPUB_EXPORTS {
            let Some(action) = palette_label(&command) else {
                continue;
            };
            section.entries.push(ShortcutEntry {
                action: action.to_owned(),
                shortcut: "—".to_owned(),
                raw_keys: Vec::new(),
            });
        }
    }
    sections
}

/// Editor shortcuts with overrides applied, aliases merged per command.
fn grouped_editor_keys(overrides: &BTreeMap<String, String>) -> Vec<(Command, Vec<String>)> {
    let mut grouped: Vec<(Command, Vec<String>)> = Vec::new();
    for (key, command) in editor_keys(overrides) {
        match grouped.iter_mut().find(|(seen, _)| *seen == command) {
            Some((_, keys)) => keys.push(key),
            None => grouped.push((command, vec![key])),
        }
    }
    grouped
}

fn push_entry(
    sections: &mut [ShortcutSection],
    category: ShortcutCategory,
    action: String,
    key: &str,
) {
    if let Some(section) = sections
        .iter_mut()
        .find(|section| section.category == category)
    {
        section.entries.push(ShortcutEntry {
            action,
            shortcut: format_key(key),
            raw_keys: vec![key.to_owned()],
        });
    }
}

/// Case-insensitive live filter across action label, category label, and both
/// formatted and raw shortcut text. Empty sections disappear; an empty query
/// returns every non-empty section.
pub(crate) fn filter_cheatsheet(query: &str, sections: &[ShortcutSection]) -> Vec<ShortcutSection> {
    let needle = query.trim().to_lowercase();
    sections
        .iter()
        .filter(|section| !section.entries.is_empty())
        .filter_map(|section| {
            if needle.is_empty() {
                return Some(section.clone());
            }
            let entries = section
                .entries
                .iter()
                .filter(|entry| {
                    entry.action.to_lowercase().contains(&needle)
                        || section.category.label().to_lowercase().contains(&needle)
                        || entry.shortcut.to_lowercase().contains(&needle)
                        || entry
                            .raw_keys
                            .iter()
                            .any(|key| key.to_lowercase().contains(&needle))
                })
                .cloned()
                .collect::<Vec<_>>();
            (!entries.is_empty()).then_some(ShortcutSection {
                category: section.category,
                entries,
            })
        })
        .collect()
}

/// Render the cheatsheet through the existing overlay host: the focused
/// filter field above the categorized two-column rows. Read-only and
/// transient — closing (⎋ or the host's Close button) restores prior focus.
pub(crate) fn render_overlay_shortcuts(
    this: &crate::Workspace,
    overlay: &crate::commands::Overlay,
    _w: &gpui::Window,
    cx: &mut gpui::Context<crate::Workspace>,
) -> gpui::AnyElement {
    use gpui::prelude::{
        FluentBuilder as _, InteractiveElement as _, ParentElement as _,
        StatefulInteractiveElement as _,
    };
    use gpui::{IntoElement, KeyDownEvent, Styled, div, px};
    use gpui_component::{ActiveTheme, input::Input};

    let crate::commands::Overlay::Shortcuts { filter } = overlay else {
        return div().into_any_element();
    };
    let sections = build_cheatsheet(&this.settings().shortcuts);
    let query = filter.read(cx).value().to_string();
    let visible = filter_cheatsheet(&query, &sections);
    div()
        .w(px(520.))
        .flex()
        .flex_col()
        .gap_2()
        .on_key_down(cx.listener(|this, event: &KeyDownEvent, w, cx| {
            if event.keystroke.key == "escape" {
                this.dismiss_overlay();
                this.focus_after_overlay(w, cx);
                cx.stop_propagation();
            }
        }))
        .child(Input::new(filter))
        .when(visible.is_empty(), |el| {
            el.child(crate::ui::empty_state(cx, "No matching shortcuts"))
        })
        .children(visible.into_iter().map(|section| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    crate::settings_panel::heading(
                        section.category.label(),
                        section.category.label(),
                    )
                    .text_xs()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(cx.theme().muted_foreground),
                )
                .children(section.entries.into_iter().enumerate().map(|(i, entry)| {
                    div()
                        .id((section.category.label(), i))
                        .role(gpui::Role::Label)
                        .aria_value(format!("{}, {}", entry.action, entry.shortcut))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_4()
                        .child(div().flex_1().text_sm().child(entry.action))
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(entry.shortcut),
                        )
                }))
        }))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command_registry::CommandSpec;
    use crate::command_registry::{CONTEXT_BINDINGS, GLOBAL_SHORTCUTS};
    use std::collections::HashSet;

    fn overrides(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
        entries
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    /// Spec #775: every Settings shortcut row names its command as ⌘K does;
    /// a command without a ⌘K label gets a readable name, never the
    /// internal Debug name.
    #[test]
    fn every_rebindable_command_has_a_readable_name() {
        for (_, command) in crate::command_registry::rebindable_shortcuts() {
            let name = command_name(&command);
            assert!(
                !name.contains('(') && !name.contains("false") && !name.contains("true"),
                "{command:?} shows as {name:?}"
            );
        }
    }

    #[test]
    fn keyboard_shortcuts_command_registers_with_default_and_unique_label() {
        assert!(
            GLOBAL_SHORTCUTS
                .iter()
                .any(|&(key, command, _)| key == "cmd-/" && command == Command::Shortcuts),
            "cmd-/ must default-bind the Keyboard Shortcuts command"
        );
        assert!(crate::commands::valid_shortcut("cmd-/"), "cmd-/ must parse");
        // No collision: the default appears exactly once in the global table.
        assert_eq!(
            GLOBAL_SHORTCUTS
                .iter()
                .filter(|&&(key, _, _)| key == "cmd-/")
                .count(),
            1
        );
        let specs: &[CommandSpec] = crate::command_registry::PALETTE_COMMANDS;
        let labels: HashSet<_> = specs.iter().map(|spec| spec.label).collect();
        assert!(
            labels.contains(&"Keyboard Shortcuts"),
            "palette label present"
        );
        let shortcut_spec = specs
            .iter()
            .find(|spec| spec.command == Command::Shortcuts)
            .expect("Keyboard Shortcuts palette spec");
        assert_eq!(
            shortcut_spec.scope,
            crate::command_registry::CommandScope::Always
        );
        assert_eq!(
            specs
                .iter()
                .filter(|spec| spec.label == "Keyboard Shortcuts")
                .count(),
            1,
            "palette label must be unique"
        );
    }

    #[test]
    fn every_global_shortcut_maps_into_exactly_one_non_explorer_category() {
        let sheet = build_cheatsheet(&BTreeMap::new());
        // Defaults (no overrides): one row per global-table entry.
        let total: usize = sheet.iter().map(|s| s.entries.len()).sum();
        let global_rows: usize = GLOBAL_SHORTCUTS.len();
        assert!(
            total >= global_rows,
            "every global shortcut appears; got {total} rows for {global_rows} globals"
        );
        let explorer = sheet
            .iter()
            .find(|s| s.category == ShortcutCategory::ExplorerFiles)
            .expect("explorer section exists");
        assert!(
            !explorer.entries.is_empty(),
            "Explorer & Files populated from the declarative table"
        );
        // Every Explorer table entry lands exactly once: same action label
        // and shortcut glyph, except rows already shown in another section
        // (Copy Path) which are skipped as noisy duplicates. No two rows in
        // the section share the same (action, shortcut) pair.
        let mut pairs: HashSet<(String, String)> = HashSet::new();
        for entry in EXPLORER_SHORTCUTS {
            let shortcut = entry
                .display
                .map(str::to_owned)
                .unwrap_or_else(|| format_key(&entry.spec()));
            let shown_elsewhere = sheet.iter().any(|section| {
                section.category != ShortcutCategory::ExplorerFiles
                    && section
                        .entries
                        .iter()
                        .any(|e| e.action == entry.action && e.shortcut == shortcut)
            });
            let row = (entry.action.to_owned(), shortcut);
            let hits = explorer
                .entries
                .iter()
                .filter(|e| e.action == row.0 && e.shortcut == row.1)
                .count();
            if shown_elsewhere {
                assert_eq!(hits, 0, "{} duplicated across sections", entry.action);
            } else {
                assert_eq!(hits, 1, "{} must appear exactly once", entry.action);
            }
            assert!(
                pairs.insert(row),
                "no noisy duplicate (action, shortcut) rows"
            );
        }
        // Every global entry maps into exactly one row: its palette label and
        // default key co-occur exactly once (viewer context rows reuse bare
        // keys in their own scopes, so the pair is the identity).
        let mut rows: Vec<(String, &str)> = Vec::new();
        for section in &sheet {
            for entry in &section.entries {
                for key in &entry.raw_keys {
                    rows.push((entry.action.clone(), key.as_str()));
                }
            }
        }
        for &(default, command, _) in GLOBAL_SHORTCUTS {
            let action = command_name(&command);
            assert_eq!(
                rows.iter()
                    .filter(|(a, k)| *a == action && *k == default)
                    .count(),
                1,
                "{action} ({default}) must map into exactly one row"
            );
        }
    }

    #[test]
    fn valid_overrides_apply_and_invalid_ones_fall_back_to_defaults() {
        let default_sheet = build_cheatsheet(&BTreeMap::new());
        let new_window = |sheet: &[ShortcutSection]| {
            sheet
                .iter()
                .flat_map(|s| &s.entries)
                .find(|e| e.action == "New Window")
                .expect("New Window row")
                .shortcut
                .clone()
        };
        assert_eq!(new_window(&default_sheet), "⌘N");

        let custom = build_cheatsheet(&overrides(&[("NewWindow", "cmd-shift-n")]));
        assert_eq!(new_window(&custom), "⇧⌘N");

        let invalid = build_cheatsheet(&overrides(&[("NewWindow", "")]));
        assert_eq!(new_window(&invalid), "⌘N", "invalid override falls back");
    }

    /// Every "Copy Path" row with its section, across the whole sheet.
    fn copy_path_rows(sheet: &[ShortcutSection]) -> Vec<(ShortcutCategory, String)> {
        sheet
            .iter()
            .flat_map(|section| {
                section
                    .entries
                    .iter()
                    .filter(|entry| entry.action == "Copy Path")
                    .map(move |entry| (section.category, entry.shortcut.clone()))
            })
            .collect()
    }

    #[test]
    fn copy_path_override_shows_exactly_one_live_row() {
        // Defaults: Copy Path appears exactly once — the General & Menus row
        // from the global registry; the Explorer-table row dedups away.
        let default_sheet = build_cheatsheet(&BTreeMap::new());
        assert_eq!(
            copy_path_rows(&default_sheet),
            vec![(ShortcutCategory::GeneralMenus, "⌥⌘C".to_owned())],
            "default sheet shows one Copy Path row with the static binding"
        );

        // A Settings override collapses the dedup on the active binding:
        // exactly one Copy Path row remains, showing the override — never a
        // stale second row with the dead default.
        let custom = build_cheatsheet(&overrides(&[("CopyPath", "cmd-alt-p")]));
        assert_eq!(
            copy_path_rows(&custom),
            vec![(ShortcutCategory::GeneralMenus, "⌥⌘P".to_owned())],
            "overridden sheet shows one Copy Path row with the live binding"
        );

        // An invalid override falls back to the default binding everywhere.
        let invalid = build_cheatsheet(&overrides(&[("CopyPath", "")]));
        assert_eq!(
            copy_path_rows(&invalid),
            vec![(ShortcutCategory::GeneralMenus, "⌥⌘C".to_owned())],
            "invalid override falls back to one default Copy Path row"
        );
    }

    #[test]
    fn glyph_formatting_matches_canonical_macos_symbols() {
        assert_eq!(format_key("cmd-/"), "⌘/");
        assert_eq!(format_key("ctrl-alt-shift-right"), "⌃⌥⇧→");
        assert_eq!(format_key("cmd-alt-z"), "⌥⌘Z");
        assert_eq!(format_key("cmd-,"), "⌘,");
        assert_eq!(format_key("cmd-shift-="), "⇧⌘=");
        assert_eq!(format_key("shift-enter"), "⇧⏎");
        assert_eq!(format_key("space"), "Space");
        assert_eq!(format_key("escape"), "⎋");
        // Unparseable fragments pass through instead of vanishing.
        assert_eq!(format_key("bogus-key"), "bogus-key");
    }

    /// The Zen Mode row must show the true live binding: ⌥⌘Z per the
    /// `GLOBAL_SHORTCUTS` default (product.md), not a Ctrl/Option mix-up —
    /// and every Option-bearing row must keep the canonical ⌥⌘ order.
    #[test]
    fn cheatsheet_zen_row_renders_the_live_keymap_binding() {
        let sheet = build_cheatsheet(&BTreeMap::new());
        let zen = sheet
            .iter()
            .flat_map(|s| &s.entries)
            .find(|e| e.action == "Zen Mode")
            .expect("Zen Mode row in the cheatsheet");
        assert_eq!(zen.shortcut, "⌥⌘Z");
        // The hint cannot drift from the live keymap: the same default spec
        // feeds both the cheatsheet row and the installed binding.
        assert!(
            GLOBAL_SHORTCUTS
                .iter()
                .any(|&(key, command, _)| command == Command::Zen && key == "cmd-alt-z"),
            "Zen must stay bound to cmd-alt-z in the global table"
        );
        // Sample of other Option-bearing rows: ⌥ precedes ⌘ canonically.
        let shortcuts = |action: &str| {
            sheet
                .iter()
                .flat_map(|s| &s.entries)
                .find(|e| e.action == action)
                .expect(action)
                .shortcut
                .clone()
        };
        assert_eq!(shortcuts("Copy Path"), "⌥⌘C");
        // Canonical macOS modifier order is ⌃⌥⇧⌘.
        assert_eq!(shortcuts("Copy POSIX Path"), "⌥⇧⌘C");
        assert_eq!(shortcuts("Toggle Inspector"), "⌥⌘B");
    }

    #[test]
    fn viewer_context_shortcuts_consolidate_aliases_into_the_viewers_section() {
        let sheet = build_cheatsheet(&BTreeMap::new());
        let viewers = sheet
            .iter()
            .find(|s| s.category == ShortcutCategory::Viewers)
            .expect("viewers section");
        let find_next = viewers
            .entries
            .iter()
            .find(|e| e.action == "Find Next Match")
            .expect("PDF Find Next row");
        // enter (search input and page) and cmd-g consolidate into one row.
        assert!(
            find_next.shortcut.contains("⏎") && find_next.shortcut.contains("⌘G"),
            "aliases consolidated: {}",
            find_next.shortcut
        );
        // Zoom In exists with its three alias keys merged.
        let zoom_in = viewers
            .entries
            .iter()
            .filter(|e| e.action == "Zoom In")
            .count();
        assert!(zoom_in >= 1, "viewer zoom rows present");
    }

    #[test]
    fn filtering_is_case_insensitive_and_drops_empty_sections() {
        let sheet = build_cheatsheet(&BTreeMap::new());
        // Category label match, any case.
        let tabs = filter_cheatsheet("tabs & panes", &sheet);
        assert!(!tabs.is_empty());
        assert!(
            tabs.iter()
                .all(|s| s.category == ShortcutCategory::TabsPanes)
        );
        // Action match.
        let save = filter_cheatsheet("SAVE", &sheet);
        assert!(
            save.iter()
                .any(|s| s.entries.iter().any(|e| e.action == "Save"))
        );
        // Raw key text matches even when the formatted form differs.
        let raw = filter_cheatsheet("cmd-alt", &sheet);
        assert!(
            raw.iter().any(|s| s
                .entries
                .iter()
                .any(|e| e.raw_keys.iter().any(|k| k.contains("cmd-alt")))),
            "raw shortcut text is searchable"
        );
        // No matches → no sections at all (render shows the empty state).
        assert!(filter_cheatsheet("zzz-nothing", &sheet).is_empty());
        // Empty query keeps every non-empty section, including Explorer & Files.
        let all = filter_cheatsheet("", &sheet);
        assert!(
            all.iter()
                .any(|s| s.category == ShortcutCategory::ExplorerFiles)
        );
        assert_eq!(all.len(), 5);
        // Filtering by an Explorer action finds the Explorer section.
        let quick_look = filter_cheatsheet("quick look", &sheet);
        assert!(
            quick_look
                .iter()
                .any(|s| s.category == ShortcutCategory::ExplorerFiles)
        );
    }

    #[test]
    fn explorer_table_dispatch_lookup_matches_exactly_and_without_collisions() {
        // Every handler-dispatched entry is found by the lookup with its own
        // key parts, and its files command is unique across the table.
        let mut seen: std::collections::HashSet<(bool, bool, bool, &str)> = HashSet::new();
        for entry in EXPLORER_SHORTCUTS {
            if entry.files_command.is_none() {
                continue;
            }
            let found = lookup_explorer_shortcut(entry.cmd, entry.shift, entry.alt, entry.key)
                .expect("handler entry must be discoverable");
            assert_eq!(found.files_command, entry.files_command);
            assert_eq!(
                found.action, entry.action,
                "table action label matches what the handler dispatches"
            );
            assert!(
                seen.insert((entry.cmd, entry.shift, entry.alt, entry.key)),
                "duplicate key parts for {}",
                entry.action
            );
        }
        // No cross-matching: flipped modifiers never dispatch a files command
        // (⌘⌥C is the workspace Copy Path action, ⌘C the explorer Copy).
        assert!(
            lookup_explorer_shortcut(true, false, true, "c")
                .and_then(|entry| entry.files_command)
                .is_none()
        );
        assert_eq!(
            lookup_explorer_shortcut(true, false, false, "c").and_then(|entry| entry.files_command),
            Some(TableCommand::Unified(Command::CopyFiles))
        );
        // Selection-required entries carry the flag; navigation commands do not.
        let copy = lookup_explorer_shortcut(true, false, false, "c").unwrap();
        assert!(copy.needs_selection);
        let location = lookup_explorer_shortcut(true, false, false, "l").unwrap();
        assert!(!location.needs_selection);
    }

    #[test]
    fn explorer_entries_without_files_commands_are_consumed_by_their_declared_handlers() {
        // Copy Path: dispatched by the workspace global ⌘⌥C action.
        assert!(
            GLOBAL_SHORTCUTS
                .iter()
                .any(|&(key, command, _)| key == "cmd-alt-c" && command == Command::CopyPath),
            "⌘⌥C Copy Path must stay bound in the global table"
        );
        // Delete: dispatched through the Files && !Input context bindings.
        for key in ["backspace", "delete"] {
            assert!(
                CONTEXT_BINDINGS.iter().any(|&(bound, command, ctx)| {
                    bound == key && command == Command::DeleteFile && ctx == KEY_CTX_FILES_NON_INPUT
                }),
                "{key} must stay bound to DeleteFile in the Files context"
            );
        }
        // Duplicate: dispatched through the unified ⌘D context binding (#294),
        // so ⌘D never shadows text-editor shortcuts outside the Files context.
        assert!(
            CONTEXT_BINDINGS.iter().any(|&(bound, command, ctx)| {
                bound == "cmd-d" && command == Command::Duplicate && ctx == KEY_CTX_FILES_NON_INPUT
            }),
            "⌘D must stay bound to Duplicate in the Files context"
        );
        // Selection navigation (arrows, Enter) is handled by the Files
        // navigation match, which these raw key names name directly.
        for key in ["down", "up", "left", "right", "enter"] {
            assert!(
                EXPLORER_SHORTCUTS
                    .iter()
                    .any(|entry| entry.key == key && entry.files_command.is_none()),
                "nav key {key} declared in the table"
            );
        }
    }

    #[test]
    fn enter_renames_and_cmd_down_opens_selected_with_f2_retired() {
        // #374: the Enter row advertises the in-row rename; ⌘↓ advertises
        // opening the selection through the navigation match.
        let enter = EXPLORER_SHORTCUTS
            .iter()
            .find(|e| e.key == "enter")
            .expect("enter row");
        assert_eq!(enter.action, "Rename");
        assert_eq!(enter.display, Some("↩"));
        assert!(enter.needs_selection);
        assert_eq!(enter.files_command, None);
        let cmd_down = EXPLORER_SHORTCUTS
            .iter()
            .find(|e| e.cmd && e.key == "down")
            .expect("cmd-down row");
        assert_eq!(cmd_down.action, "Open Selected");
        assert_eq!(cmd_down.display, Some("⌘↓"));
        assert!(cmd_down.needs_selection);
        assert_eq!(cmd_down.files_command, None);
        assert!(
            !EXPLORER_SHORTCUTS
                .iter()
                .any(|e| e.key == "f2" || e.action == "F2"),
            "F2 must be retired from the Explorer table"
        );
    }

    #[test]
    fn explorer_cheatsheet_glyphs_match_canonical_macos_symbols() {
        let sheet = build_cheatsheet(&BTreeMap::new());
        let explorer = sheet
            .iter()
            .find(|s| s.category == ShortcutCategory::ExplorerFiles)
            .expect("explorer section");
        let find = |action: &str| {
            explorer
                .entries
                .iter()
                .find(|e| e.action == action)
                .unwrap_or_else(|| panic!("{action} row"))
                .shortcut
                .clone()
        };
        assert_eq!(find("Focus Location"), "⌘L");
        assert_eq!(find("New Folder"), "⇧⌘N");
        assert_eq!(find("Go Back"), "⌘[");
        assert_eq!(find("Open Enclosing Folder"), "⌘↑");
        assert_eq!(find("Toggle Hidden Files"), "⌘.");
        assert_eq!(find("Quick Look"), "Space");
        assert_eq!(find("Rename"), "↩");
        assert_eq!(find("Open Selected"), "⌘↓");
        // #374: F2 is retired everywhere in the sheet.
        assert!(
            !sheet
                .iter()
                .flat_map(|s| &s.entries)
                .any(|e| e.shortcut.contains("F2")),
            "F2 must not appear in the cheatsheet"
        );
        // Delete rows: one per physical key, both formatted as glyphs.
        let deletes: Vec<_> = explorer
            .entries
            .iter()
            .filter(|e| e.action == "Delete")
            .map(|e| e.shortcut.clone())
            .collect();
        assert_eq!(deletes, vec!["⌫", "⌦"]);
    }

    #[test]
    fn explorer_tooltip_glyphs_come_from_the_shared_table() {
        // #302: toolbar tooltips reuse the cheatsheet table's specs so the
        // two surfaces cannot drift.
        assert_eq!(
            explorer_tooltip("Back", "Go Back"),
            format!("Back ({})", explorer_shortcut_glyph("Go Back").unwrap())
        );
        assert_eq!(explorer_tooltip("Back", "Go Back"), "Back (⌘[)");
        assert_eq!(explorer_tooltip("Forward", "Go Forward"), "Forward (⌘])");
        assert_eq!(
            explorer_tooltip("Enclosing Folder", "Open Enclosing Folder"),
            "Enclosing Folder (⌘↑)"
        );
        assert_eq!(
            explorer_tooltip("Refresh", "Refresh"),
            format!("Refresh ({})", explorer_shortcut_glyph("Refresh").unwrap())
        );
        assert_eq!(explorer_tooltip("Refresh", "Refresh"), "Refresh (⌘R)");
        // Unbound controls render the bare label through the same formatter.
        assert_eq!(explorer_tooltip("More Actions", ""), "More Actions");
        assert_eq!(explorer_tooltip("New Folder", ""), "New Folder");
        assert_eq!(explorer_shortcut_glyph("Not In Table"), None);
    }
}
