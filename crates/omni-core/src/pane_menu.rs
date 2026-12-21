//! GPUI-free layered menu descriptor and shared target-activation rule.
//!
//! The pane header's overflow menu (and future categorized menus) render
//! from one [`MenuDescriptor`]; the activation rule decides per entry whether
//! invoking it should first activate the triggering pane's active tab.

/// Where a menu command applies, which drives the shared activation rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MenuCommandScope {
    /// Pane-scoped: the command acts on the triggering pane or its active
    /// tab, so invoking it should activate that tab first.
    Pane,
    /// Window-scoped sidebar toggles (Explorer/Inspector): invoking them
    /// must preserve the current focus, so no activation happens.
    WindowSidebar,
}

/// Target-activation rule: whether invoking a menu command should activate
/// the triggering pane's active tab first. Window-scoped sidebar toggles
/// return `false` so they never steal focus.
pub fn activates_target(scope: MenuCommandScope) -> bool {
    matches!(scope, MenuCommandScope::Pane)
}

/// One actionable menu item.
#[derive(Clone, Debug, PartialEq)]
pub struct MenuItem<T> {
    /// Display label.
    pub label: String,
    /// Optional resolved shortcut hint shown after the label.
    pub shortcut: Option<String>,
    /// Whether the entry can be invoked.
    pub enabled: bool,
    /// UI-independent command identifier the host maps to an action.
    pub command: T,
    /// Result of the shared activation rule for this entry.
    pub activates_target: bool,
}

impl<T> MenuItem<T> {
    /// A pane-scoped, enabled item with an optional shortcut hint.
    pub fn pane(label: impl Into<String>, shortcut: Option<String>, command: T) -> Self {
        Self {
            label: label.into(),
            shortcut,
            enabled: true,
            command,
            activates_target: activates_target(MenuCommandScope::Pane),
        }
    }

    /// A window-scoped sidebar toggle: never activates the target tab.
    pub fn window_sidebar(label: impl Into<String>, shortcut: Option<String>, command: T) -> Self {
        Self {
            activates_target: activates_target(MenuCommandScope::WindowSidebar),
            ..Self::pane(label, shortcut, command)
        }
    }
}

/// A menu layer: actionable items and visual separators.
#[derive(Clone, Debug, PartialEq)]
pub enum MenuEntry<T> {
    Item(MenuItem<T>),
    Separator,
}

/// UI-independent menu descriptor reused by any menu surface.
#[derive(Clone, Debug, PartialEq)]
pub struct MenuDescriptor<T> {
    pub entries: Vec<MenuEntry<T>>,
}

impl<T> Default for MenuDescriptor<T> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
        }
    }
}

impl<T> MenuDescriptor<T> {
    /// A descriptor from pre-built entries, in display order.
    pub fn new(entries: Vec<MenuEntry<T>>) -> Self {
        Self { entries }
    }

    /// The actionable items in order, skipping separators.
    pub fn items(&self) -> impl Iterator<Item = &MenuItem<T>> {
        self.entries.iter().filter_map(|entry| match entry {
            MenuEntry::Item(item) => Some(item),
            MenuEntry::Separator => None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Demo {
        Split,
        Explorer,
    }

    #[test]
    fn activation_rule_spares_sidebar_toggles_only() {
        assert!(activates_target(MenuCommandScope::Pane));
        assert!(!activates_target(MenuCommandScope::WindowSidebar));
        let pane = MenuItem::pane("Split", None, Demo::Split);
        let sidebar = MenuItem::window_sidebar("Toggle Explorer", None, Demo::Explorer);
        assert!(pane.activates_target);
        assert!(!sidebar.activates_target);
    }

    #[test]
    fn descriptor_supports_items_and_separators() {
        let descriptor = MenuDescriptor::new(vec![
            MenuEntry::Item(MenuItem::pane("Split", Some("⌥⌘⇧→".into()), Demo::Split)),
            MenuEntry::Separator,
            MenuEntry::Item(MenuItem::window_sidebar(
                "Toggle Explorer",
                Some("⌘B".into()),
                Demo::Explorer,
            )),
        ]);
        let items: Vec<_> = descriptor.items().collect();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].label, "Split");
        assert_eq!(items[0].shortcut.as_deref(), Some("⌥⌘⇧→"));
        assert!(items[0].enabled);
        assert_eq!(items[0].command, Demo::Split);
        assert_eq!(items[1].label, "Toggle Explorer");
        assert_eq!(items[1].shortcut.as_deref(), Some("⌘B"));
        assert!(!items[1].activates_target);
        assert_eq!(descriptor.entries.len(), 3);
        assert_eq!(descriptor.entries[1], MenuEntry::Separator);
    }

    #[test]
    fn empty_descriptor_has_no_entries() {
        let descriptor = MenuDescriptor::<Demo>::default();
        assert!(descriptor.entries.is_empty());
        assert_eq!(descriptor.items().count(), 0);
    }
}
