//! Pure pane-header menu builders (#252): turns the pane's active tab and
//! the command registry's labels into GPUI-free [`MenuDescriptor`]s for the
//! two categorized pane-header menus. GPUI-free and colocated-tested; the
//! UI surface (native popup or popover fallback) renders these single
//! sources of truth and dispatches through the unified command runner.
//!
//! - Tab-lifecycle `⋯` overflow: Pin/Unpin (dynamic), Close Tab, Reopen
//!   Closed Tab, Move Tab to Pane — nothing else. Split/arrangement
//!   commands live only in `⌘K` and keyboard shortcuts; Explorer/Inspector
//!   toggles live only on the window title strip; New Terminal/Browser and
//!   the Markdown view toggles moved to the `+ ▾` dropdown or the tab
//!   toolbar.
//! - `+ ▾` New Tab dropdown: New Scratch Tab, New Terminal, New Browser.

use crate::command_registry;
use crate::commands::Command;
use omni_core::Tab;
use omni_core::pane_menu::{MenuDescriptor, MenuEntry, MenuItem};

/// The pane `⋯` overflow menu's fixed tab-lifecycle command order.
pub const PANE_MENU_ORDER: &[Command] = &[
    Command::Pin,
    Command::Close,
    Command::ReopenClosedTab,
    Command::MoveTab,
];

/// The `+ ▾` New Tab dropdown's fixed command order.
pub const NEW_TAB_MENU_ORDER: &[Command] = &[Command::NewTab, Command::Terminal, Command::Browser];

/// Ordered `⋯` overflow-menu commands for the pane's active tab: the fixed
/// tab-lifecycle order, unchanged across tab kinds. Split, arrangement,
/// sidebar-toggle, new-terminal/browser and Markdown entries are all
/// excluded (they remain reachable via `⌘K`, shortcuts, the title strip or
/// the `+ ▾` dropdown).
pub fn pane_menu_commands(_tab: Option<&Tab>) -> Vec<Command> {
    PANE_MENU_ORDER.to_vec()
}

/// Ordered New Tab dropdown commands.
pub fn new_tab_menu_commands() -> Vec<Command> {
    NEW_TAB_MENU_ORDER.to_vec()
}

/// Every pane-header menu command is pane-scoped, so presenting a menu
/// activates the triggering pane's active tab before dispatch.
pub fn pane_menu_activates(command: &Command) -> bool {
    // The #288 per-tab payload commands act on their baked-in target tab
    // and must never change pane or tab selection.
    !matches!(
        command,
        Command::PinTab(_)
            | Command::RenameTab(_)
            | Command::CloseTab(_)
            | Command::CloseOthers(_)
            | Command::CloseTabsToRight(_)
    ) && omni_core::pane_menu::activates_target(omni_core::pane_menu::MenuCommandScope::Pane)
}

/// Label override for the dynamic Pin entry: pinned tabs offer Unpin.
/// Shared by the `⋯` overflow and the tab-strip pin button's tooltip (#253).
pub(crate) fn lifecycle_label(command: &Command, tab: Option<&Tab>) -> Option<&'static str> {
    if *command == Command::Pin && tab.is_some_and(|tab| tab.pinned) {
        return Some("Unpin Tab");
    }
    command_registry::palette_label(command)
}

/// Build the `⋯` descriptor: one item per lifecycle command (dynamic
/// Pin/Unpin label, shortcut hints resolved by the injected GPUI-free
/// callback), in display order.
pub fn build_pane_menu(
    tab: Option<&Tab>,
    resolve_shortcut: &mut dyn FnMut(&Command, &str) -> Option<String>,
) -> MenuDescriptor<Command> {
    let mut entries = Vec::with_capacity(PANE_MENU_ORDER.len());
    for command in pane_menu_commands(tab) {
        let Some(label) = lifecycle_label(&command, tab) else {
            continue;
        };
        let shortcut = resolve_shortcut(&command, label);
        entries.push(MenuEntry::Item(MenuItem::pane(
            label.to_owned(),
            shortcut,
            command,
        )));
    }
    MenuDescriptor::new(entries)
}

/// Build the `+ ▾` New Tab dropdown descriptor with resolved shortcut
/// hints.
pub fn build_new_tab_menu(
    resolve_shortcut: &mut dyn FnMut(&Command, &str) -> Option<String>,
) -> MenuDescriptor<Command> {
    let mut entries = Vec::with_capacity(NEW_TAB_MENU_ORDER.len());
    for command in new_tab_menu_commands() {
        // Menu-specific override: the palette keeps "New Tab", but the `+ ▾`
        // dropdown spells out "New Scratch Tab" per the spec.
        let label = if command == Command::NewTab {
            "New Scratch Tab"
        } else {
            let Some(label) = command_registry::palette_label(&command) else {
                continue;
            };
            label
        };
        let shortcut = resolve_shortcut(&command, label);
        entries.push(MenuEntry::Item(MenuItem::pane(
            label.to_owned(),
            shortcut,
            command,
        )));
    }
    MenuDescriptor::new(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use omni_core::ViewerKind;
    use omni_core::{MediaState, Resource};
    use std::path::PathBuf;

    fn editor(id: u64) -> Tab {
        Tab {
            resource: Resource::Editor(id),
            pinned: false,
            preview: false,
        }
    }

    fn media(path: &str, kind: ViewerKind) -> Tab {
        Tab {
            resource: Resource::Media {
                path: PathBuf::from(path),
                state: MediaState::for_kind(kind),
            },
            pinned: false,
            preview: false,
        }
    }

    fn no_shortcut(_: &Command, _: &str) -> Option<String> {
        None
    }

    fn labels(tab: Option<&Tab>) -> Vec<String> {
        build_pane_menu(tab, &mut no_shortcut)
            .items()
            .map(|item| item.label.clone())
            .collect()
    }

    #[test]
    fn overflow_shows_exact_lifecycle_entries_for_unpinned_tabs() {
        for tab in [
            editor(1),
            media("/tmp/a.png", ViewerKind::Image),
            media("/tmp/a.pdf", ViewerKind::Pdf),
            media("/tmp/a.wav", ViewerKind::Audio),
            Tab {
                resource: Resource::Directory(PathBuf::from("/tmp/src")),
                pinned: false,
                preview: false,
            },
            Tab {
                resource: Resource::Browser(String::new()),
                pinned: false,
                preview: false,
            },
            Tab {
                resource: Resource::Terminal(PathBuf::from("/tmp")),
                pinned: false,
                preview: false,
            },
        ] {
            assert_eq!(
                labels(Some(&tab)),
                vec![
                    "Pin Tab",
                    "Close Tab",
                    "Reopen Closed Tab",
                    "Move Tab to Pane",
                ],
                "unexpected order for {:?}",
                tab.resource
            );
        }
        // No tab at all: same fixed list.
        assert_eq!(
            labels(None),
            vec![
                "Pin Tab",
                "Close Tab",
                "Reopen Closed Tab",
                "Move Tab to Pane"
            ]
        );
    }

    #[test]
    fn pinned_tab_flips_pin_entry_to_unpin() {
        let mut tab = editor(1);
        assert_eq!(labels(Some(&tab))[0], "Pin Tab");
        tab.pinned = true;
        let found = labels(Some(&tab));
        assert_eq!(found[0], "Unpin Tab");
        assert!(!found.iter().any(|l| l == "Pin Tab"));
        assert_eq!(found.len(), PANE_MENU_ORDER.len());
    }

    #[test]
    fn overflow_excludes_removed_categories() {
        let tab = media("/tmp/readme.md", ViewerKind::Markdown);
        let found = labels(Some(&tab));
        for removed in [
            "Split Right",
            "Split Down",
            "Split Left",
            "Split Up",
            "Swap Panes",
            "Equalize Splits",
            "Toggle Explorer",
            "Toggle Inspector",
            "New Terminal",
            "New Browser",
            "Edit Markdown Source",
            "Preview Markdown",
        ] {
            assert!(
                !found.iter().any(|l| *l == removed),
                "{removed} must not appear in the tab-lifecycle overflow"
            );
        }
    }

    #[test]
    fn new_tab_menu_lists_scratch_terminal_browser_in_order() {
        let descriptor = build_new_tab_menu(&mut no_shortcut);
        let found: Vec<_> = descriptor.items().map(|item| item.label.clone()).collect();
        assert_eq!(
            found,
            vec!["New Scratch Tab", "New Terminal", "New Browser"]
        );
    }

    #[test]
    fn new_tab_menu_resolves_shortcut_hints() {
        let descriptor = build_new_tab_menu(&mut |_, _| Some("⌘T".into()));
        assert!(
            descriptor
                .items()
                .all(|item| item.shortcut.as_deref() == Some("⌘T"))
        );
    }

    #[test]
    fn all_items_enabled_and_activate_their_pane() {
        let overflow = build_pane_menu(Some(&editor(1)), &mut no_shortcut);
        let new_tab = build_new_tab_menu(&mut no_shortcut);
        for descriptor in [&overflow, &new_tab] {
            assert!(descriptor.items().all(|item| item.enabled));
            assert!(descriptor.items().all(|item| item.activates_target));
            assert!(
                descriptor
                    .entries
                    .iter()
                    .all(|entry| matches!(entry, MenuEntry::Item(_)))
            );
        }
        assert!(pane_menu_activates(&Command::Pin));
        assert!(pane_menu_activates(&Command::NewTab));
    }
}
