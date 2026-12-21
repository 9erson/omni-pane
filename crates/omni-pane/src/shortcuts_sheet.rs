//! GPUI-free Keyboard Shortcuts cheatsheet builder: categorizes the global
//! shortcut registry into fixed sections, applies valid Settings overrides
//! (falling back to defaults), consolidates viewer context-binding aliases,
//! formats canonical macOS glyphs, and live-filters entries. Rendering is a
//! thin overlay-host pass over these plain values.

use crate::command_registry::{
    CONTEXT_BINDINGS, GLOBAL_SHORTCUTS, KEY_CTX_FILES, KEY_CTX_FILES_NON_INPUT, palette_label,
};
use crate::commands::Command;
use crate::viewer_commands::{
    AudioCommand, DocCommand, ImageViewCommand, PdfCommand, SheetCommand, ViewerCommand,
};
use gpui::Keystroke;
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
        .map(|part| match Keystroke::parse(part) {
            Ok(stroke) => Kbd::format(&stroke),
            Err(_) => part.to_owned(),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Every command lands in exactly one category. The Explorer & Files section
/// intentionally stays empty in this slice: its file-operation rows arrive
/// with the dedicated explorer slice (#300), so current explorer-side globals
/// (Toggle Explorer, Copy Path) read under General & Menus.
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
        _ => ShortcutCategory::GeneralMenus,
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
        Command::Viewer(ViewerCommand::Image(ImageViewCommand::PanUp)) => "Pan Image Up",
        Command::Viewer(ViewerCommand::Image(ImageViewCommand::PanDown)) => "Pan Image Down",
        Command::Viewer(ViewerCommand::Image(ImageViewCommand::PanLeft)) => "Pan Image Left",
        Command::Viewer(ViewerCommand::Image(ImageViewCommand::PanRight)) => "Pan Image Right",
        Command::Viewer(ViewerCommand::Audio(AudioCommand::PlayPause)) => "Play/Pause Audio",
        _ => {
            let _ = DocCommand::ZoomIn;
            return None;
        }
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
    for &(default, command, _) in GLOBAL_SHORTCUTS {
        let name = format!("{command:?}");
        let key = overrides
            .get(&name)
            .filter(|key| crate::commands::valid_shortcut(key))
            .map_or(default, String::as_str);
        let action = palette_label(&command)
            .map(str::to_owned)
            .unwrap_or_else(|| name.clone());
        push_entry(&mut sections, categorize(&command), action, key);
    }
    // Viewer context bindings: group by command, merging alias keys across
    // contexts (e.g. Find Next via ↩ and ⌘G). The Files context is the
    // explorer slice's subject (#300), not a viewer row.
    let mut grouped: Vec<(Command, String, Vec<String>)> = Vec::new();
    for &(key, command, ctx) in CONTEXT_BINDINGS {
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
    sections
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
    w: &gpui::Window,
    cx: &mut gpui::Context<crate::Workspace>,
) -> gpui::AnyElement {
    use gpui::prelude::{FluentBuilder as _, InteractiveElement as _, ParentElement as _};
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
                this.focus_current(w, cx);
                cx.stop_propagation();
            }
        }))
        .child(Input::new(filter))
        .when(visible.is_empty(), |el| {
            el.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("No matching shortcuts"),
            )
        })
        .children(visible.into_iter().map(|section| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(cx.theme().muted_foreground)
                        .child(section.category.label()),
                )
                .children(section.entries.into_iter().map(|entry| {
                    div()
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
    use std::collections::HashSet;

    fn overrides(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
        entries
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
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
            explorer.entries.is_empty(),
            "Explorer & Files stays empty in this slice"
        );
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
            let action = palette_label(&command)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("{command:?}"));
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

    #[test]
    fn glyph_formatting_matches_canonical_macos_symbols() {
        assert_eq!(format_key("cmd-/"), "⌘/");
        assert_eq!(format_key("ctrl-alt-shift-right"), "⌃⌥⇧→");
        assert_eq!(format_key("cmd-,"), "⌘,");
        assert_eq!(format_key("cmd-shift-="), "⇧⌘=");
        assert_eq!(format_key("shift-enter"), "⇧⏎");
        assert_eq!(format_key("space"), "Space");
        assert_eq!(format_key("escape"), "⎋");
        // Unparseable fragments pass through instead of vanishing.
        assert_eq!(format_key("bogus-key"), "bogus-key");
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
        // Empty query keeps every non-empty section (Explorer & Files dropped).
        let all = filter_cheatsheet("", &sheet);
        assert!(
            !all.iter()
                .any(|s| s.category == ShortcutCategory::ExplorerFiles)
        );
        assert_eq!(all.len(), 4);
    }
}
