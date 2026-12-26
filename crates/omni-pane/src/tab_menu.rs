//! Per-tab right-click context menu (#288): a GPUI-free targeting rule and
//! menu builder colocated-tested like `pane_menu`. The targeting rule
//! resolves the tab under the pointer from the strip's captured tab rects
//! and the click's x coordinate; the builder turns the clicked tab's state
//! into a [`MenuDescriptor`] whose entries carry the target tab id in their
//! command payloads, so dispatch through the unified runner never changes
//! pane or tab selection. Every entry routes through `Workspace::run` with
//! MRU, toasts and unsaved-content protection intact.
//!
//! Contents: Pin/Unpin Tab (dynamic), Rename (file-backed tabs only, which
//! opens the existing inline rename editor), Duplicate Tab, separator, Close Tab,
//! Close Others, Close Tabs to the Right. No view-switch or file-utility
//! entries.

use omni_core::pane_menu::{MenuDescriptor, MenuEntry, MenuItem};
use omni_core::{Id, Tab};

use crate::commands::Command;

/// One tab's occupied span in the pane's tab strip, captured at paint time
/// in the same coordinate space as the click (window-relative logical x).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TabRect {
    pub id: Id,
    pub x: f64,
    pub width: f64,
}

/// Pure targeting rule: resolve the tab under the pointer from the strip's
/// captured rects and the click's x coordinate. Returns the first rect that
/// contains the point; `None` when the point falls outside every rect (e.g.
/// a stale rect list after the strip re-laid out between paint and click).
pub(crate) fn resolve_tab_at(rects: &[TabRect], point_x: f64) -> Option<Id> {
    rects
        .iter()
        .find(|rect| point_x >= rect.x && point_x < rect.x + rect.width)
        .map(|rect| rect.id)
}

/// Pure Close Others target set: every unpinned tab except the clicked one,
/// in strip order. Pinned tabs survive Close Others; the clicked tab is
/// always kept. Empty when the clicked tab is not in `order`.
pub(crate) fn close_others_targets(
    order: &[Id],
    clicked: Id,
    is_pinned: impl Fn(Id) -> bool,
) -> Vec<Id> {
    if !order.contains(&clicked) {
        return Vec::new();
    }
    order
        .iter()
        .copied()
        .filter(|&id| id != clicked && !is_pinned(id))
        .collect()
}

/// Pure Close Tabs to the Right target set: every unpinned tab positioned
/// after the clicked one in strip order. Pinned tabs to the right survive.
/// Empty when the clicked tab is not in `order` or nothing follows it.
pub(crate) fn close_right_targets(
    order: &[Id],
    clicked: Id,
    is_pinned: impl Fn(Id) -> bool,
) -> Vec<Id> {
    let Some(ix) = order.iter().position(|&id| id == clicked) else {
        return Vec::new();
    };
    order[ix + 1..]
        .iter()
        .copied()
        .filter(|&id| !is_pinned(id))
        .collect()
}

/// Tab-menu commands act on their baked-in target tab without changing
/// pane or tab selection, so none of them may trigger the shared
/// activation-before-dispatch rule used by pane-header menus.
pub(crate) fn tab_menu_activates(_command: &Command) -> bool {
    false
}

/// Build the per-tab context-menu descriptor for the clicked tab: dynamic
/// Pin/Unpin label, Rename only for file-backed tabs, a separator, then the
/// three close actions and Reopen Closed Tab, in display order. Shortcut hints are resolved by
/// the injected GPUI-free callback, which returns the keys alone: the label
/// is already the item's title.
pub(crate) fn build_tab_menu(
    tab: &Tab,
    target: Id,
    file_backed: bool,
    resolve_shortcut: &mut dyn FnMut(&Command) -> Option<String>,
) -> MenuDescriptor<Command> {
    let mut entries: Vec<MenuEntry<Command>> = Vec::with_capacity(6);
    let pin_label =
        crate::pane_menu::lifecycle_label(&Command::Pin, Some(tab)).unwrap_or("Pin Tab");
    let mut pin_item = MenuItem::pane(
        pin_label.to_owned(),
        resolve_shortcut(&Command::Pin),
        Command::PinTab(target),
    );
    pin_item.activates_target = tab_menu_activates(&pin_item.command);
    entries.push(MenuEntry::Item(pin_item));
    if file_backed {
        let mut rename_item = MenuItem::pane(
            "Rename".to_owned(),
            resolve_shortcut(&Command::RenameTab(target)),
            Command::RenameTab(target),
        );
        rename_item.activates_target = false;
        entries.push(MenuEntry::Item(rename_item));
    }
    if let Some(label) = crate::command_registry::palette_label(&Command::DuplicateTab) {
        let mut item = MenuItem::pane(
            label.to_owned(),
            resolve_shortcut(&Command::DuplicateTab),
            Command::DuplicateTabAt(target),
        );
        item.activates_target = tab_menu_activates(&item.command);
        entries.push(MenuEntry::Item(item));
    }
    entries.push(MenuEntry::Separator);
    let closes: [(&str, Command); 3] = [
        ("Close Tab", Command::CloseTab(target)),
        ("Close Others", Command::CloseOthers(target)),
        ("Close Tabs to the Right", Command::CloseTabsToRight(target)),
    ];
    for (label, command) in closes {
        // The keymap knows the closing of the current tab, not of this one.
        let bound = match command {
            Command::CloseTab(_) => Command::Close,
            other => other,
        };
        let mut item = MenuItem::pane(label.to_owned(), resolve_shortcut(&bound), command);
        item.activates_target = tab_menu_activates(&item.command);
        entries.push(MenuEntry::Item(item));
    }
    if let Some(label) = crate::command_registry::palette_label(&Command::ReopenClosedTab) {
        let command = Command::ReopenClosedTab;
        let mut item = MenuItem::pane(label.to_owned(), resolve_shortcut(&command), command);
        item.activates_target = tab_menu_activates(&item.command);
        entries.push(MenuEntry::Item(item));
    }
    MenuDescriptor::new(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editor(id: u64) -> Tab {
        Tab {
            resource: omni_core::Resource::Editor(id),
            pinned: false,
            preview: false,
        }
    }

    fn no_shortcut(_: &Command) -> Option<String> {
        None
    }

    fn id(v: u64) -> Id {
        v
    }

    fn rect(id: Id, x: f64, width: f64) -> TabRect {
        TabRect { id, x, width }
    }

    #[test]
    fn targeting_rule_resolves_the_tab_under_the_pointer() {
        let rects = vec![
            rect(id(1), 0., 80.),
            rect(id(2), 82., 120.),
            rect(id(3), 204., 90.),
        ];
        assert_eq!(resolve_tab_at(&rects, 0.), Some(id(1)));
        assert_eq!(resolve_tab_at(&rects, 79.9), Some(id(1)));
        assert_eq!(resolve_tab_at(&rects, 82.), Some(id(2)));
        assert_eq!(resolve_tab_at(&rects, 200.), Some(id(2)));
        assert_eq!(resolve_tab_at(&rects, 204.), Some(id(3)));
        // Gap between tabs and beyond the last tab: no tab under the pointer.
        assert_eq!(resolve_tab_at(&rects, 81.), None);
        assert_eq!(resolve_tab_at(&rects, 294.), None);
        assert_eq!(resolve_tab_at(&[], 10.), None);
        // A point past a rect's width never resolves to that rect.
        assert_ne!(resolve_tab_at(&rects, 80.5), Some(id(1)));
    }

    #[test]
    fn targeting_rule_matches_any_coordinate_space() {
        // Pane-relative and window-relative coordinates behave identically:
        // the rule only knows containment.
        let rects = vec![rect(id(7), 412., 100.)];
        assert_eq!(resolve_tab_at(&rects, 412.), Some(id(7)));
        assert_eq!(resolve_tab_at(&rects, 511.9), Some(id(7)));
    }

    #[test]
    fn close_others_keeps_clicked_and_pinned_tabs() {
        let order = [id(1), id(2), id(3), id(4)];
        let pinned = [id(3)];
        let is_pinned = |id: Id| pinned.contains(&id);
        assert_eq!(
            close_others_targets(&order, id(2), is_pinned),
            vec![id(1), id(4)]
        );
        // Only tab: nothing else to close.
        assert_eq!(
            close_others_targets(&[id(2)], id(2), |_| false),
            Vec::<Id>::new()
        );
        // Every other tab pinned: nothing to close.
        let all_pinned = |tid: Id| tid != id(1);
        assert_eq!(
            close_others_targets(&order, id(1), all_pinned),
            Vec::<Id>::new()
        );
        // Clicked tab absent from the strip: no-op.
        assert_eq!(
            close_others_targets(&order, id(9), |_| false),
            Vec::<Id>::new()
        );
    }

    #[test]
    fn close_right_targets_only_unpinned_tabs_after_the_clicked_one() {
        let order = [id(1), id(2), id(3), id(4)];
        let pinned = [id(3)];
        let is_pinned = |id: Id| pinned.contains(&id);
        assert_eq!(
            close_right_targets(&order, id(1), is_pinned),
            vec![id(2), id(4)]
        );
        // Last tab: nothing to the right.
        assert_eq!(
            close_right_targets(&order, id(4), |_| false),
            Vec::<Id>::new()
        );
        // Clicked tab absent: no-op.
        assert_eq!(
            close_right_targets(&order, id(9), |_| false),
            Vec::<Id>::new()
        );
        // Clicked tab itself is never its own target.
        assert!(!close_right_targets(&order, id(2), |_| false).contains(&id(2)));
    }

    #[test]
    fn tab_menu_lists_pin_close_entries_in_fixed_order() {
        let tab = editor(1);
        let descriptor = build_tab_menu(&tab, id(1), false, &mut no_shortcut);
        let labels: Vec<_> = descriptor.items().map(|i| i.label.as_str()).collect();
        assert_eq!(
            labels,
            vec![
                "Pin Tab",
                "Duplicate Tab",
                "Close Tab",
                "Close Others",
                "Close Tabs to the Right",
                "Reopen Closed Tab"
            ]
        );
        // The separator sits between the pin/rename group and the closes.
        let sep_ix = descriptor
            .entries
            .iter()
            .position(|e| matches!(e, MenuEntry::Separator))
            .expect("separator present");
        assert_eq!(sep_ix, 2);
    }

    #[test]
    fn file_backed_tab_gains_rename_after_pin() {
        let tab = editor(1);
        let with_rename = build_tab_menu(&tab, id(1), true, &mut no_shortcut);
        let labels: Vec<_> = with_rename.items().map(|i| i.label.as_str()).collect();
        assert_eq!(
            labels,
            vec![
                "Pin Tab",
                "Rename",
                "Duplicate Tab",
                "Close Tab",
                "Close Others",
                "Close Tabs to the Right",
                "Reopen Closed Tab"
            ]
        );
        // The separator separates Rename from the close group.
        assert!(matches!(with_rename.entries[3], MenuEntry::Separator));
    }

    #[test]
    fn pinned_tab_flips_pin_entry_to_unpin() {
        let mut tab = editor(1);
        let unpinned = build_tab_menu(&tab, id(1), false, &mut no_shortcut);
        assert_eq!(unpinned.items().next().unwrap().label, "Pin Tab");
        tab.pinned = true;
        let pinned = build_tab_menu(&tab, id(1), false, &mut no_shortcut);
        let labels: Vec<_> = pinned.items().map(|i| i.label.as_str()).collect();
        assert_eq!(labels[0], "Unpin Tab");
        assert!(!labels.iter().any(|l| *l == "Pin Tab"));
        assert_eq!(labels.len(), 6);
    }

    #[test]
    fn every_entry_bakes_in_the_clicked_tab_and_never_activates() {
        let tab = editor(1);
        let descriptor = build_tab_menu(&tab, id(5), true, &mut no_shortcut);
        for item in descriptor.items() {
            assert!(item.enabled);
            assert!(
                !item.activates_target,
                "{} must not change selection",
                item.label
            );
            match item.command {
                Command::PinTab(target)
                | Command::RenameTab(target)
                | Command::DuplicateTabAt(target)
                | Command::CloseTab(target)
                | Command::CloseOthers(target)
                | Command::CloseTabsToRight(target) => assert_eq!(target, 5),
                Command::ReopenClosedTab => {}
                other => panic!("tab menu carries non-targeted command {other:?}"),
            }
        }
        assert!(matches!(descriptor.entries[3], MenuEntry::Separator));
        // And the activation rule itself stays off for every payload command.
        assert!(!tab_menu_activates(&Command::PinTab(id(5))));
        assert!(!tab_menu_activates(&Command::CloseOthers(id(5))));
    }

    #[test]
    fn shortcut_hints_resolve_into_items() {
        let tab = editor(1);
        let descriptor = build_tab_menu(&tab, id(1), false, &mut |_| Some("⌘W".into()));
        assert!(
            descriptor
                .items()
                .all(|i| i.shortcut.as_deref() == Some("⌘W"))
        );
    }
}
