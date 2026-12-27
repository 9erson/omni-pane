//! GPUI-free native macOS menu bar descriptor. Declares the complete menu
//! bar — Omni Pane, File, Edit, View, Window, Help — in standard HIG order as
//! a static table of [`MenuEntry`] leaves that all carry a
//! [`crate::commands::Command`]. Because every leaf routes through the single
//! shared `Run` dispatch action, menu items execute the exact commands as
//! their keyboard shortcuts (unsaved-draft protection and session behavior
//! identical) and GPUI populates right-aligned key equivalents live from the
//! keymap at install time, so Settings overrides are reflected automatically.
//! The GPUI-typed translation lives beside the key-binding installer in
//! [`crate::commands`]; this module stays render- and framework-free so the
//! bar's structure is testable without GPUI.

use crate::commands::Command;
use crate::editor_find::FindVerb;

/// OS-integrated edit role for an item: AppKit routes Cut/Copy/Paste/
/// SelectAll to the standard `cut:`/`copy:`/`paste:`/`selectAll:` selectors
/// of the first responder, and the item participates in menu validation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OsEdit {
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    SelectAll,
}

/// One menu bar entry. Every actionable leaf is a `Command`, guaranteeing the
/// single shared dispatch path used by shortcuts, the palette and context
/// menus. [`MenuEntry::OpenWithMenu`] is the one dynamic slot.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum MenuEntry {
    Item {
        label: &'static str,
        command: Command,
        os_edit: Option<OsEdit>,
    },
    Separator,
    /// The native AppKit Services submenu (lives inside the app menu).
    Services,
    /// Dynamic `Open With` slot in the File menu (#325). The descriptor is
    /// static, but the submenu's applications depend on the resolved target
    /// file, so [`crate::commands::build_menus`] expands this variant from
    /// the cached discovery rows (and renders a direct picker item on
    /// non-macOS). Empty rows leave the OS to gray the submenu out.
    OpenWithMenu,
    /// Dynamic `Open Recent` submenu (#508), expanded from the cached
    /// recents rows. No rows leave the OS to gray it out.
    OpenRecentMenu,
    /// Dynamic `Export` submenu (#657): the active tab's marked export rows.
    /// Omitted entirely when there are none; see [`present`].
    ExportMenu,
}

/// The entries to install: without exports the Export slot is dropped and the
/// separators that surrounded it collapse to one.
pub(crate) fn present(entries: &[MenuEntry], has_exports: bool) -> Vec<MenuEntry> {
    let mut kept: Vec<_> = entries
        .iter()
        .copied()
        .filter(|entry| has_exports || *entry != MenuEntry::ExportMenu)
        .collect();
    kept.dedup_by(|a, b| *a == MenuEntry::Separator && *b == MenuEntry::Separator);
    kept
}

/// One top-level menu of the bar.
#[derive(Clone, Copy, Debug)]
pub(crate) struct MenuBarMenu {
    pub(crate) label: &'static str,
    pub(crate) items: &'static [MenuEntry],
}

const fn cmd(label: &'static str, command: Command) -> MenuEntry {
    MenuEntry::Item {
        label,
        command,
        os_edit: None,
    }
}

const fn edit(label: &'static str, command: Command, os_edit: OsEdit) -> MenuEntry {
    MenuEntry::Item {
        label,
        command,
        os_edit: Some(os_edit),
    }
}

const SEP: MenuEntry = MenuEntry::Separator;

/// The complete menu bar in standard macOS order: app menu first, Help
/// rightmost per HIG. Titles use plain text with `…` where the item opens a
/// dialog/overlay; key equivalents are never baked into titles — GPUI reads
/// them from the live keymap.
pub(crate) static MENU_BAR: &[MenuBarMenu] = &[
    MenuBarMenu {
        label: "Omni Pane",
        items: &[
            cmd("About Omni Pane", Command::About),
            SEP,
            cmd("Settings…", Command::Settings),
            MenuEntry::Services,
            SEP,
            cmd("Hide Omni Pane", Command::HideApp),
            cmd("Hide Others", Command::HideOthers),
            cmd("Show All", Command::ShowAllApps),
            SEP,
            cmd("Quit Omni Pane", Command::Quit),
        ],
    },
    MenuBarMenu {
        label: "File",
        items: &[
            cmd("New Tab", Command::NewTab),
            cmd("New Window", Command::NewWindow),
            // #460: create an untitled, unsaved tab from clipboard image or
            // PDF data; hidden live when the clipboard holds no media.
            cmd("New from Clipboard", Command::NewFromClipboard),
            // #461: captures and scanner / device imports land in the same
            // staged, saveable-tab lifecycle as New from Clipboard.
            cmd(
                "Take Screenshot from Selection",
                Command::TakeScreenshot(omni_core::device_import::CaptureTarget::Selection),
            ),
            cmd(
                "Take Screenshot from Window",
                Command::TakeScreenshot(omni_core::device_import::CaptureTarget::Window),
            ),
            cmd(
                "Take Screenshot from Entire Screen",
                Command::TakeScreenshot(omni_core::device_import::CaptureTarget::EntireScreen),
            ),
            cmd("Import from Scanner…", Command::ImportFromScanner),
            cmd("Import from iPhone or iPad…", Command::ImportFromDevice),
            cmd("Import from Camera…", Command::ImportFromCamera),
            SEP,
            cmd("Open File…", Command::OpenFile),
            cmd("Open Folder…", Command::OpenFolder),
            MenuEntry::OpenRecentMenu,
            SEP,
            cmd("Save", Command::Save),
            cmd("Save As…", Command::SaveAs),
            SEP,
            // #657: every marked export the active tab offers.
            MenuEntry::ExportMenu,
            SEP,
            // #459: the unified Print — native macOS printing for Image,
            // PDF and Browser tabs.
            cmd("Print…", Command::Print),
            SEP,
            MenuEntry::OpenWithMenu,
            cmd("Show in Finder", Command::ShowInFinder),
            cmd("Open in Default Browser", Command::OpenInDefaultBrowser),
            // #464: the native Share Sheet over the resolved file targets.
            cmd("Share…", Command::Share),
            SEP,
            cmd("Close Tab", Command::Close),
            cmd("Close Window", Command::CloseWindow),
            cmd("Reopen Closed Tab", Command::ReopenClosedTab),
        ],
    },
    MenuBarMenu {
        label: "Edit",
        items: &[
            edit("Undo", Command::Undo, OsEdit::Undo),
            edit("Redo", Command::Redo, OsEdit::Redo),
            SEP,
            edit("Cut", Command::Cut, OsEdit::Cut),
            edit("Copy", Command::Copy, OsEdit::Copy),
            edit("Paste", Command::Paste, OsEdit::Paste),
            edit("Select All", Command::SelectAll, OsEdit::SelectAll),
            SEP,
            cmd("Find…", Command::EditorFind(FindVerb::Open)),
            cmd("Find Next", Command::EditorFind(FindVerb::Next)),
            cmd("Find Previous", Command::EditorFind(FindVerb::Previous)),
            cmd("Find & Replace Across Roots…", Command::FindAcrossRoots),
            // #464: local speech, in the standard macOS Edit > Speech spot.
            SEP,
            cmd("Start Speaking", Command::Speak),
            cmd("Stop Speaking", Command::StopSpeaking),
        ],
    },
    MenuBarMenu {
        label: "View",
        items: &[
            cmd("Command Palette…", Command::Palette),
            cmd("Find Workspace File…", Command::FindFile),
            SEP,
            cmd("Toggle Explorer", Command::Explorer),
            cmd("Toggle Inspector", Command::Inspector),
            cmd("Toggle Toolbar", Command::ToggleToolbar),
            SEP,
            cmd("Zen Mode", Command::Zen),
            SEP,
            cmd(
                "Start Slideshow",
                Command::Slideshow(crate::slideshow::SlideshowCommand::Start),
            ),
            cmd(
                "Zoom All In",
                Command::ZoomAll(crate::slideshow::ZoomAll::In),
            ),
            cmd(
                "Zoom All Out",
                Command::ZoomAll(crate::slideshow::ZoomAll::Out),
            ),
            cmd(
                "Zoom All to Fit",
                Command::ZoomAll(crate::slideshow::ZoomAll::Fit),
            ),
            cmd(
                "Actual Size on All",
                Command::ZoomAll(crate::slideshow::ZoomAll::Actual),
            ),
            SEP,
            cmd("Split Right", Command::SplitRight),
            cmd("Split Down", Command::SplitDown),
            cmd("Split Left", Command::SplitLeft),
            cmd("Split Up", Command::SplitUp),
        ],
    },
    MenuBarMenu {
        label: "Window",
        items: &[
            cmd("Minimize", Command::Minimize),
            SEP,
            cmd("Next Tab", Command::NextTab),
            cmd("Previous Tab", Command::PreviousTab),
            cmd("Swap Panes", Command::SwapPanes),
            cmd("Equalize Splits", Command::EqualizeSplits),
        ],
    },
    MenuBarMenu {
        label: "Help",
        items: &[
            cmd("Search…", Command::Palette),
            cmd("Keyboard Shortcuts", Command::Shortcuts),
            SEP,
            cmd("Check for Updates…", Command::CheckForUpdates),
            cmd("Report Last Crash…", Command::ReportLastCrash),
        ],
    },
];

/// The full bar in declared order.
pub(crate) const fn menu_bar() -> &'static [MenuBarMenu] {
    MENU_BAR
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command_registry::{GLOBAL_SHORTCUTS, palette_label};

    fn menus() -> &'static [MenuBarMenu] {
        menu_bar()
    }

    fn labels(menu: &MenuBarMenu) -> Vec<&'static str> {
        menu.items
            .iter()
            .filter_map(|entry| match entry {
                MenuEntry::Item { label, .. } => Some(*label),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn bar_declares_standard_menu_order_with_help_rightmost() {
        let names: Vec<_> = menus().iter().map(|m| m.label).collect();
        assert_eq!(
            names,
            vec!["Omni Pane", "File", "Edit", "View", "Window", "Help"]
        );
        assert_eq!(menus().last().expect("menus").label, "Help");
    }

    #[test]
    fn app_menu_holds_settings_services_and_quit() {
        let app = &menus()[0];
        assert_eq!(
            labels(app),
            vec![
                "About Omni Pane",
                "Settings…",
                "Hide Omni Pane",
                "Hide Others",
                "Show All",
                "Quit Omni Pane"
            ]
        );
        assert!(app.items.contains(&MenuEntry::Services));
        assert!(app.items.iter().any(|e| matches!(
            e,
            MenuEntry::Item {
                command: Command::Quit,
                ..
            }
        )));
    }

    #[test]
    fn file_menu_matches_ticket_structure() {
        let file = menus().iter().find(|m| m.label == "File").expect("File");
        // `Open With` is the dynamic slot (skipped by `labels`) and sits in
        // its own grouped section between Save and Close, beside
        // `Show in Finder`.
        assert_eq!(
            labels(file),
            vec![
                "New Tab",
                "New Window",
                "New from Clipboard",
                "Take Screenshot from Selection",
                "Take Screenshot from Window",
                "Take Screenshot from Entire Screen",
                "Import from Scanner…",
                "Import from iPhone or iPad…",
                "Import from Camera…",
                "Open File…",
                "Open Folder…",
                "Save",
                "Save As…",
                "Print…",
                "Show in Finder",
                "Open in Default Browser",
                "Share…",
                "Close Tab",
                "Close Window",
                "Reopen Closed Tab",
            ]
        );
        assert!(file.items.contains(&MenuEntry::OpenWithMenu));
        // Separators group the flat entries, including the Print and
        // Open With / Show in Finder sections (#459); New from Clipboard
        // joins the creation group at the top (#460) without a new one.
        assert_eq!(
            file.items
                .iter()
                .filter(|e| matches!(e, MenuEntry::Separator))
                .count(),
            6
        );
    }

    #[test]
    fn export_slot_is_omitted_with_its_extra_separator_when_empty() {
        let file = menus().iter().find(|m| m.label == "File").expect("File");
        let shown = present(file.items, true);
        assert_eq!(shown, file.items);
        let slot = shown
            .iter()
            .position(|e| *e == MenuEntry::ExportMenu)
            .expect("Export slot");
        assert_eq!(shown[slot - 1], MenuEntry::Separator);
        assert_eq!(shown[slot + 1], MenuEntry::Separator);
        let hidden = present(file.items, false);
        assert!(!hidden.contains(&MenuEntry::ExportMenu));
        assert_eq!(hidden.len(), file.items.len() - 2);
        assert!(
            !hidden
                .windows(2)
                .any(|pair| pair == [MenuEntry::Separator, MenuEntry::Separator])
        );
    }

    #[test]
    fn open_with_section_sits_between_save_and_close() {
        let file = menus().iter().find(|m| m.label == "File").expect("File");
        let pos = |pred: &dyn Fn(&MenuEntry) -> bool| {
            file.items
                .iter()
                .position(|e| pred(e))
                .unwrap_or_else(|| panic!("File menu entry missing"))
        };
        let save = pos(&|e| {
            matches!(
                e,
                MenuEntry::Item {
                    command: Command::Save,
                    ..
                }
            )
        });
        let save_as = pos(&|e| {
            matches!(
                e,
                MenuEntry::Item {
                    command: Command::SaveAs,
                    ..
                }
            )
        });
        let open_with = pos(&|e| matches!(e, MenuEntry::OpenWithMenu));
        let show = pos(&|e| {
            matches!(
                e,
                MenuEntry::Item {
                    command: Command::ShowInFinder,
                    ..
                }
            )
        });
        let close = pos(&|e| {
            matches!(
                e,
                MenuEntry::Item {
                    command: Command::Close,
                    ..
                }
            )
        });
        // The grouped section sits between Save and Close, in order.
        assert!(save < save_as && save_as < open_with && open_with < show && show < close);
        // The section is grouped off from Save and Close by separators.
        assert!(matches!(file.items[open_with - 1], MenuEntry::Separator));
        assert!(matches!(
            file.items[show + 1],
            MenuEntry::Item {
                command: Command::OpenInDefaultBrowser,
                ..
            }
        ));
        // #464: Share… joins the Show in Finder group before the closer.
        assert!(matches!(
            file.items[show + 2],
            MenuEntry::Item {
                command: Command::Share,
                ..
            }
        ));
        assert!(matches!(file.items[show + 3], MenuEntry::Separator));
    }

    #[test]
    fn show_in_finder_has_its_live_key_equivalent_default() {
        // ⌥⌘R is the default global binding for ShowInFinder, so GPUI
        // renders the right-aligned equivalent live and Settings overrides
        // replace it at re-install — no duplicate entry anywhere else.
        assert!(
            GLOBAL_SHORTCUTS
                .iter()
                .any(|&(k, c, _)| k == "cmd-alt-r" && c == Command::ShowInFinder),
            "⌥⌘R must default-bind ShowInFinder"
        );
    }

    #[test]
    fn edit_menu_lists_os_integrated_verbs_before_find_across_roots() {
        let edit_menu = menus().iter().find(|m| m.label == "Edit").expect("Edit");
        let expected = [
            ("Undo", Command::Undo, OsEdit::Undo),
            ("Redo", Command::Redo, OsEdit::Redo),
            ("Cut", Command::Cut, OsEdit::Cut),
            ("Copy", Command::Copy, OsEdit::Copy),
            ("Paste", Command::Paste, OsEdit::Paste),
            ("Select All", Command::SelectAll, OsEdit::SelectAll),
        ];
        let mut seen = edit_menu.items.iter().filter_map(|entry| match entry {
            MenuEntry::Item {
                label,
                command,
                os_edit,
            } => Some((*label, *command, *os_edit)),
            _ => None,
        });
        for (label, command, os) in expected {
            assert_eq!(seen.next(), Some((label, command, Some(os))));
        }
        // Everything else in the Edit menu: a separator, the editor find rows, the cross-root
        // search entry, then the #464 speech rows in the standard
        // Edit > Speech spot.
        assert!(matches!(
            edit_menu.items.last(),
            Some(MenuEntry::Item {
                command: Command::StopSpeaking,
                ..
            })
        ));
        assert!(matches!(
            edit_menu.items.get(edit_menu.items.len() - 2),
            Some(MenuEntry::Item {
                command: Command::Speak,
                ..
            })
        ));
    }

    #[test]
    fn view_and_window_menus_carry_the_declared_commands() {
        let view = menus().iter().find(|m| m.label == "View").expect("View");
        for command in [
            Command::Palette,
            Command::FindFile,
            Command::Explorer,
            Command::Inspector,
            Command::ToggleToolbar,
            Command::Zen,
            Command::SplitRight,
            Command::SplitDown,
            Command::SplitLeft,
            Command::SplitUp,
        ] {
            assert!(
                view.items
                    .iter()
                    .any(|e| matches!(e, MenuEntry::Item { command: c, .. } if *c == command))
            );
        }
        let window = menus()
            .iter()
            .find(|m| m.label == "Window")
            .expect("Window");
        assert_eq!(
            labels(window),
            vec![
                "Minimize",
                "Next Tab",
                "Previous Tab",
                "Swap Panes",
                "Equalize Splits"
            ]
        );
    }

    #[test]
    fn help_menu_is_rightmost_and_opens_palette_and_cheatsheet() {
        let help = menus().last().expect("Help");
        assert_eq!(
            labels(help),
            vec![
                "Search…",
                "Keyboard Shortcuts",
                "Check for Updates…",
                "Report Last Crash…"
            ]
        );
        for (label, command) in [
            ("Search…", Command::Palette),
            ("Keyboard Shortcuts", Command::Shortcuts),
            ("Check for Updates…", Command::CheckForUpdates),
            ("Report Last Crash…", Command::ReportLastCrash),
        ] {
            assert!(help.items.iter().any(
                |e| matches!(e, MenuEntry::Item { command: c, .. } if *c == command)
                    && matches!(e, MenuEntry::Item { label: l, .. } if *l == label)
            ));
        }
    }

    #[test]
    fn every_item_routes_through_the_shared_command_registry() {
        for menu in menus() {
            for entry in menu.items.iter() {
                let MenuEntry::Item {
                    command, os_edit, ..
                } = entry
                else {
                    continue;
                };
                // Non-edit commands must exist in the shared registry — the
                // palette table (or the palette itself, which is its own
                // command) or the shortcut table — so labels and
                // applicability stay shared; the six OS edit verbs are the
                // only direct dispatch additions.
                if os_edit.is_none() {
                    let in_palette = palette_label(command).is_some();
                    let in_shortcuts = GLOBAL_SHORTCUTS.iter().any(|&(_, c, _)| c == *command);
                    assert!(
                        in_palette || in_shortcuts || *command == Command::Palette,
                        "{command:?} must be a registered command"
                    );
                }
            }
        }
    }

    #[test]
    fn help_and_app_key_equivalents_come_from_live_keymap_defaults() {
        // ⌘K opens the palette from Search…, ⌘/ opens the cheatsheet from
        // Keyboard Shortcuts — verified against the default shortcut table
        // the keymap installs; Settings overrides replace these at install.
        for (key, command) in [("cmd-k", Command::Palette), ("cmd-/", Command::Shortcuts)] {
            assert!(
                GLOBAL_SHORTCUTS
                    .iter()
                    .any(|&(k, c, _)| k == key && c == command),
                "{key} must back {command:?}"
            );
            assert!(crate::commands::valid_shortcut(key));
        }
    }

    #[test]
    fn edit_verbs_have_default_shortcuts_for_key_equivalents() {
        for (key, command) in [
            ("cmd-z", Command::Undo),
            ("cmd-shift-z", Command::Redo),
            ("cmd-x", Command::Cut),
            ("cmd-c", Command::Copy),
            ("cmd-v", Command::Paste),
            ("cmd-a", Command::SelectAll),
        ] {
            assert!(
                GLOBAL_SHORTCUTS
                    .iter()
                    .any(|&(k, c, _)| k == key && c == command),
                "{key} must default-bind {command:?} so the Edit menu shows an equivalent"
            );
        }
    }
}
