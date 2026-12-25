//! GPUI-free model for the Explorer `+` creation menu (#274): a fixed
//! three-item descriptor (New File, New Folder, Add Folder to Sidebar)
//! plus the `+` button's menu-open highlight state. Target-folder
//! resolution reuses the shared contextual resolver from the Add Folder
//! dialog (#273). Menu-open state is ephemeral by design: closed by
//! default, highlighted while the native popup is open, cleared on
//! selection or dismissal, never persisted.

use std::path::{Path, PathBuf};

use crate::add_folder::resolve_add_folder_target;
use crate::pane_menu::{MenuDescriptor, MenuEntry, MenuItem};

/// One creation action dispatched from the `+` menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CreationAction {
    /// Create a file inside the resolved target folder, through the
    /// Explorer's existing inline creation flow.
    NewFile,
    /// Create a folder inside the resolved target folder, keeping the
    /// tree's inline new-folder creation row beneath the target parent.
    NewFolder,
    /// Open the dedicated Add Folder dialog (#273) pre-filled with the
    /// resolved contextual folder.
    AddFolder,
}

impl CreationAction {
    /// The canonical menu label, in fixed display order.
    pub fn label(self) -> &'static str {
        match self {
            CreationAction::NewFile => "New File",
            CreationAction::NewFolder => "New Folder",
            CreationAction::AddFolder => "Add Folder to Sidebar",
        }
    }

    /// All three actions in their fixed menu order.
    pub const ALL: [CreationAction; 3] = [
        CreationAction::NewFile,
        CreationAction::NewFolder,
        CreationAction::AddFolder,
    ];
}

/// Build the `+` creation menu descriptor: exactly three enabled items in
/// fixed order, no shortcuts, no separators, no submenus.
pub fn build_creation_menu() -> MenuDescriptor<CreationAction> {
    MenuDescriptor::new(
        CreationAction::ALL
            .map(|action| {
                MenuEntry::Item(MenuItem {
                    label: action.label().to_owned(),
                    shortcut: None,
                    enabled: true,
                    command: action,
                    // The `+` menu is a sidebar control: it never carries
                    // tab-activation semantics.
                    activates_target: false,
                    checked: false,
                    reason: None,
                })
            })
            .into_iter()
            .collect(),
    )
}

/// The contextual folder the creation menu's items target: the shared
/// #273 resolver over the sidebar's selection, roots and home. New File
/// and New Folder create inside it; Add Folder to Sidebar pre-fills the
/// dedicated dialog with it.
pub fn resolve_creation_target(
    selected: Option<(&Path, bool)>,
    roots: &[PathBuf],
    home: &Path,
) -> PathBuf {
    resolve_add_folder_target(selected, roots, home)
}

/// The `+` button's menu-open highlight state (#274). Closed by default;
/// highlighted exactly while the native popup is open; cleared the moment
/// an item is selected or the menu is dismissed, so the control never
/// appears stuck. Ephemeral: never persisted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CreationMenuHighlight {
    open: bool,
}

impl CreationMenuHighlight {
    /// Whether the `+` button should show its active styling.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// The menu opened: highlight the `+` button.
    pub fn open(&mut self) {
        self.open = true;
    }

    /// An item was selected or the menu was dismissed: clear the highlight.
    pub fn close(&mut self) {
        self.open = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pane_menu::MenuEntry;

    fn items(descriptor: &MenuDescriptor<CreationAction>) -> Vec<CreationAction> {
        descriptor
            .entries
            .iter()
            .filter_map(|entry| match entry {
                MenuEntry::Item(item) => Some(item.command),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn descriptor_holds_exactly_three_items_in_fixed_order() {
        let descriptor = build_creation_menu();
        assert_eq!(
            items(&descriptor),
            vec![
                CreationAction::NewFile,
                CreationAction::NewFolder,
                CreationAction::AddFolder,
            ]
        );
        assert_eq!(descriptor.submenus().count(), 0);
    }

    #[test]
    fn every_item_is_enabled_with_its_canonical_label() {
        for entry in &build_creation_menu().entries {
            let MenuEntry::Item(item) = entry else {
                panic!("creation menu holds plain items only");
            };
            assert!(item.enabled);
            assert_eq!(item.label, item.command.label());
            assert!(item.shortcut.is_none());
            assert!(!item.activates_target);
        }
    }

    #[test]
    fn target_resolution_follows_selection_roots_then_home() {
        let home = Path::new("/home/u");
        let root = PathBuf::from("/ws");
        let dir = PathBuf::from("/ws/sub");
        let file = dir.join("note.txt");
        // Selected folder wins; a selected file resolves to its parent.
        assert_eq!(
            resolve_creation_target(Some((dir.as_path(), true)), &[root.clone()], home),
            dir
        );
        assert_eq!(
            resolve_creation_target(Some((file.as_path(), false)), &[root.clone()], home),
            dir
        );
        // No selection: first root, else home.
        assert_eq!(resolve_creation_target(None, &[root.clone()], home), root);
        assert_eq!(resolve_creation_target(None, &[], home), home);
    }

    #[test]
    fn highlight_transitions_open_and_clear() {
        // Closed by default.
        let mut hl = CreationMenuHighlight::default();
        assert!(!hl.is_open());
        // Opening highlights; selection or dismissal clears.
        hl.open();
        assert!(hl.is_open());
        hl.close();
        assert!(!hl.is_open());
        hl.open();
        hl.close();
        assert!(!hl.is_open());
    }
}
