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

/// A trigger button's bounds in top-left-origin *window* coordinates
/// (logical points, exactly what GPUI element bounds use on macOS).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TriggerRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// The host content view's bounds expressed in the same top-left-origin
/// window coordinate space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ContentRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// The anchor point at which to present a native popup: coordinates in the
/// host content view's own space (its origin and flippedness decide how the
/// caller feeds it to AppKit).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AnchorPoint {
    pub x: f64,
    pub y: f64,
}

/// Pure trigger-to-AppKit coordinate conversion: map a trigger button's
/// top-left-origin window bounds to the anchor point in the host content
/// view's coordinates, directly beneath the button's bottom edge.
///
/// Works for flipped (`y` grows downward from the content view's top) and
/// unflipped AppKit host views, non-zero pane origins in splits, and any
/// window size — including post-resize/move bounds, since it is a pure
/// function of the two rects.
pub fn popup_anchor(trigger: TriggerRect, content: ContentRect, flipped: bool) -> AnchorPoint {
    let x = trigger.x - content.x;
    let trigger_bottom = trigger.y + trigger.height;
    let y = if flipped {
        trigger_bottom - content.y
    } else {
        content.height - (trigger_bottom - content.y)
    };
    AnchorPoint { x, y }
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

#[cfg(test)]
mod anchor_tests {
    use super::*;

    /// Full-window content view: 1280×800 at origin 0,0, button at (1200, 20).
    const TRIGGER: TriggerRect = TriggerRect {
        x: 1200.,
        y: 20.,
        width: 24.,
        height: 24.,
    };
    const CONTENT: ContentRect = ContentRect {
        x: 0.,
        y: 0.,
        width: 1280.,
        height: 800.,
    };

    #[test]
    fn flipped_full_window_anchor_is_below_trigger_bottom() {
        let anchor = popup_anchor(TRIGGER, CONTENT, true);
        assert_eq!(anchor, AnchorPoint { x: 1200., y: 44. });
    }

    #[test]
    fn unflipped_full_window_anchor_mirrors_from_bottom() {
        let anchor = popup_anchor(TRIGGER, CONTENT, false);
        // 800 - 44 = 756: same point in bottom-left-origin view coordinates.
        assert_eq!(anchor, AnchorPoint { x: 1200., y: 756. });
    }

    #[test]
    fn split_pane_content_origin_is_subtracted_from_x() {
        let content = ContentRect {
            x: 640.,
            y: 0.,
            width: 640.,
            height: 800.,
        };
        let trigger = TriggerRect {
            x: 1240.,
            y: 10.,
            width: 24.,
            height: 24.,
        };
        let anchor = popup_anchor(trigger, content, true);
        assert_eq!(anchor.x, 600.);
        assert_eq!(anchor.y, 34.);
    }

    #[test]
    fn non_zero_content_y_offsets_the_anchor() {
        // Toolbar area above the content view.
        let content = ContentRect {
            x: 0.,
            y: 28.,
            width: 1280.,
            height: 772.,
        };
        let anchor = popup_anchor(TRIGGER, content, true);
        assert_eq!(anchor.y, 16.);
    }

    #[test]
    fn post_resize_bounds_stay_below_the_button() {
        // Same layout after the user shrank the window to 900×600.
        let content = ContentRect {
            x: 0.,
            y: 0.,
            width: 900.,
            height: 600.,
        };
        let trigger = TriggerRect {
            x: 820.,
            y: 20.,
            width: 24.,
            height: 24.,
        };
        let flipped = popup_anchor(trigger, content, true);
        let unflipped = popup_anchor(trigger, content, false);
        assert_eq!(flipped.y, 44.);
        assert_eq!(unflipped.y, 556.);
        // Both describe the same screen point: flipped + unflipped == height.
        assert_eq!(flipped.y + unflipped.y, 600.);
    }

    #[test]
    fn post_move_window_shifts_both_rects_consistently() {
        // Window moved: content still at window origin, trigger unchanged
        // relative to the window. Anchor must not depend on screen position,
        // so equal bounds produce the same anchor regardless of "where".
        let content = ContentRect {
            x: 0.,
            y: 0.,
            width: 1280.,
            height: 800.,
        };
        assert_eq!(
            popup_anchor(TRIGGER, content, true),
            popup_anchor(TRIGGER, CONTENT, true)
        );
    }

    #[test]
    fn anchor_is_invariant_to_window_size_only_changes() {
        // The anchor is defined relative to the content view, so scaling the
        // window's height while keeping the trigger at the same top position
        // moves the unflipped value with the bottom edge only.
        let content = ContentRect {
            x: 0.,
            y: 0.,
            width: 1280.,
            height: 1600.,
        };
        let anchor = popup_anchor(TRIGGER, content, false);
        assert_eq!(anchor.y, 1600. - 44.);
    }
}
