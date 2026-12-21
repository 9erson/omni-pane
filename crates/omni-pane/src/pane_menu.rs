//! Pure pane overflow-menu builder: turns the pane's active tab, optional
//! file path and the command registry's applicability rules into one ordered
//! [`MenuDescriptor`] of `Command` entries. GPUI-free and colocated-tested;
//! the UI surface (native popup or popover fallback) renders this single
//! source of truth and dispatches through the unified command runner.

use crate::command_registry;
use crate::commands::Command;
use omni_core::Tab;
use omni_core::pane_menu::{MenuDescriptor, MenuEntry, MenuItem};
use std::path::Path;

/// The pane overflow menu's fixed command order (before conditional
/// Markdown entries are appended).
pub const PANE_MENU_ORDER: &[Command] = &[
    Command::SplitRight,
    Command::SplitDown,
    Command::SplitLeft,
    Command::SplitUp,
    Command::Terminal,
    Command::Browser,
    Command::Explorer,
    Command::Inspector,
    Command::Close,
    Command::ReopenClosedTab,
    Command::Pin,
    Command::SwapPanes,
    Command::EqualizeSplits,
];

/// Ordered pane-menu commands for the pane's active tab: the fixed order
/// plus `Edit Markdown Source` only on Markdown preview tabs and
/// `Preview Markdown` only on Markdown editor tabs.
pub fn pane_menu_commands(tab: Option<&Tab>, active_path: Option<&Path>) -> Vec<Command> {
    pane_menu_commands_with_flags(markdown_flags(tab, active_path))
}

/// Conditional Markdown toggles for the active tab, per the registry's
/// applicability rules.
pub fn markdown_flags(tab: Option<&Tab>, active_path: Option<&Path>) -> (bool, bool) {
    let edit_source = tab.is_some_and(|tab| {
        command_registry::command_applies(
            Some(tab),
            None,
            None,
            None,
            false,
            &[],
            &Command::EditMarkdownSource,
        )
    });
    let preview_md = tab.is_some_and(|tab| {
        command_registry::command_applies(
            Some(tab),
            None,
            None,
            active_path,
            false,
            &[],
            &Command::PreviewMarkdown,
        )
    });
    (edit_source, preview_md)
}

fn pane_menu_commands_with_flags((edit_source, preview_md): (bool, bool)) -> Vec<Command> {
    let mut entries = PANE_MENU_ORDER.to_vec();
    if edit_source {
        entries.push(Command::EditMarkdownSource);
    }
    if preview_md {
        entries.push(Command::PreviewMarkdown);
    }
    entries
}

/// Target-activation rule for a pane-menu command: window-scoped sidebar
/// toggles preserve focus, every pane-scoped command activates the
/// triggering pane's active tab first.
pub fn pane_menu_activates(command: &Command) -> bool {
    let scope = match command {
        Command::Explorer | Command::Inspector => {
            omni_core::pane_menu::MenuCommandScope::WindowSidebar
        }
        _ => omni_core::pane_menu::MenuCommandScope::Pane,
    };
    omni_core::pane_menu::activates_target(scope)
}

/// Build the descriptor: one item per command (labels from the registry,
/// shortcut hints resolved by the injected GPUI-free callback), in display
/// order. `resolve_shortcut` receives a label and its command and returns
/// the resolved hint, if any.
pub fn build_pane_menu(
    tab: Option<&Tab>,
    active_path: Option<&Path>,
    resolve_shortcut: &mut dyn FnMut(&Command, &str) -> Option<String>,
) -> MenuDescriptor<Command> {
    build_pane_menu_with_flags(markdown_flags(tab, active_path), resolve_shortcut)
}

/// Descriptor from precomputed Markdown flags — lets a UI surface compute
/// the tab-dependent booleans before entering a `'static` closure.
pub fn build_pane_menu_with_flags(
    markdown_flags: (bool, bool),
    resolve_shortcut: &mut dyn FnMut(&Command, &str) -> Option<String>,
) -> MenuDescriptor<Command> {
    let mut entries = Vec::with_capacity(PANE_MENU_ORDER.len() + 2);
    for command in pane_menu_commands_with_flags(markdown_flags) {
        let Some(label) = command_registry::palette_label(&command) else {
            continue;
        };
        let shortcut = resolve_shortcut(&command, label);
        let item = if pane_menu_activates(&command) {
            MenuItem::pane(label, shortcut, command)
        } else {
            MenuItem::window_sidebar(label, shortcut, command)
        };
        entries.push(MenuEntry::Item(item));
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
        build_pane_menu(tab, None, &mut no_shortcut)
            .items()
            .map(|item| item.label.clone())
            .collect()
    }

    #[test]
    fn standard_tab_shows_exact_existing_order_without_markdown_toggles() {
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
                    "Split Right",
                    "Split Down",
                    "Split Left",
                    "Split Up",
                    "New Terminal",
                    "New Browser",
                    "Toggle Explorer",
                    "Toggle Inspector",
                    "Close Tab",
                    "Reopen Closed Tab",
                    "Pin Tab",
                    "Swap Panes",
                    "Equalize Splits",
                ],
                "unexpected order for {:?}",
                tab.resource
            );
        }
        // No tab at all: same fixed list.
        assert_eq!(labels(None).len(), PANE_MENU_ORDER.len());
        assert!(!labels(None).iter().any(|l| l.contains("Markdown")));
    }

    #[test]
    fn markdown_preview_tab_includes_edit_source_only() {
        let preview = media("/tmp/readme.md", ViewerKind::Markdown);
        let found = labels(Some(&preview));
        assert!(found.iter().any(|l| l == "Edit Markdown Source"));
        assert!(!found.iter().any(|l| l == "Preview Markdown"));
        // Edit Source sits last, after the fixed actions.
        assert_eq!(
            found.last().map(String::as_str),
            Some("Edit Markdown Source")
        );
    }

    #[test]
    fn markdown_editor_tab_includes_preview_only() {
        let found = build_pane_menu(
            Some(&editor(1)),
            Some(Path::new("/tmp/notes.md")),
            &mut no_shortcut,
        )
        .items()
        .map(|item| item.label.to_owned())
        .collect::<Vec<_>>();
        assert!(found.iter().any(|l| l == "Preview Markdown"));
        assert!(!found.iter().any(|l| l == "Edit Markdown Source"));
        assert_eq!(found.last().unwrap(), "Preview Markdown");
        // Non-Markdown editor: neither toggle.
        let plain = build_pane_menu(
            Some(&editor(1)),
            Some(Path::new("/tmp/main.rs")),
            &mut no_shortcut,
        )
        .items()
        .count();
        assert_eq!(plain, PANE_MENU_ORDER.len());
    }

    #[test]
    fn all_items_enabled_and_shortcuts_flow_through() {
        let descriptor = build_pane_menu(Some(&editor(1)), None, &mut |_, _| Some("⌘X".into()));
        assert!(descriptor.items().all(|item| item.enabled));
        assert!(
            descriptor
                .items()
                .all(|item| item.shortcut.as_deref() == Some("⌘X"))
        );
    }

    #[test]
    fn activation_rule_spares_only_sidebar_toggles() {
        assert!(pane_menu_activates(&Command::SplitRight));
        assert!(pane_menu_activates(&Command::Close));
        assert!(pane_menu_activates(&Command::Pin));
        assert!(!pane_menu_activates(&Command::Explorer));
        assert!(!pane_menu_activates(&Command::Inspector));
    }

    #[test]
    fn descriptor_carries_sidebar_flags_and_item_commands() {
        let descriptor = build_pane_menu(Some(&editor(1)), None, &mut no_shortcut);
        let items: Vec<_> = descriptor.items().collect();
        let explorer = items
            .iter()
            .find(|item| item.command == Command::Explorer)
            .expect("explorer entry");
        assert!(!explorer.activates_target);
        let split = items
            .iter()
            .find(|item| item.command == Command::SplitRight)
            .expect("split entry");
        assert!(split.activates_target);
        // Every entry is an actionable item: no separators in the pane menu.
        assert!(
            descriptor
                .entries
                .iter()
                .all(|entry| matches!(entry, MenuEntry::Item(_)))
        );
    }
}
