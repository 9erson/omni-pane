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

/// A pointer position in top-left-origin *window* coordinates (logical
/// points, e.g. a right-click location), used to anchor a popup at the
/// pointer instead of at a trigger button's bounds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointerPoint {
    pub x: f64,
    pub y: f64,
}

/// Where a popup originates: either a trigger button's window bounds
/// (anchored beneath its bottom edge) or the raw pointer position (anchored
/// at the point). Both convert through the same shared coordinate math, so
/// there is exactly one window-to-AppKit conversion.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PopupOrigin {
    Trigger(TriggerRect),
    Pointer(PointerPoint),
}

impl From<TriggerRect> for PopupOrigin {
    fn from(trigger: TriggerRect) -> Self {
        PopupOrigin::Trigger(trigger)
    }
}

impl From<PointerPoint> for PopupOrigin {
    fn from(pointer: PointerPoint) -> Self {
        PopupOrigin::Pointer(pointer)
    }
}

/// Pure origin-to-AppKit coordinate conversion for either popup origin:
/// trigger bounds anchor directly beneath the button's bottom edge, a
/// pointer position anchors exactly at the point. Both work for flipped and
/// unflipped AppKit host views and arbitrary content rects.
pub fn anchor_for(origin: PopupOrigin, content: ContentRect, flipped: bool) -> AnchorPoint {
    match origin {
        PopupOrigin::Trigger(trigger) => popup_anchor(trigger, content, flipped),
        PopupOrigin::Pointer(point) => pointer_anchor(point, content, flipped),
    }
}

/// Pure pointer-to-AppKit coordinate conversion: map a pointer's
/// top-left-origin window position to the anchor point in the host content
/// view's coordinates, at the point itself.
///
/// Works for flipped (`y` grows downward from the content view's top) and
/// unflipped AppKit host views, non-zero content origins, and any window
/// position — it is a pure function of the point and the content rect.
pub fn pointer_anchor(point: PointerPoint, content: ContentRect, flipped: bool) -> AnchorPoint {
    let x = point.x - content.x;
    let y = if flipped {
        point.y - content.y
    } else {
        content.height - (point.y - content.y)
    };
    AnchorPoint { x, y }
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
    /// Whether the entry carries a check mark: a tool or choice that is on.
    pub checked: bool,
    /// Why a disabled entry cannot run, shown and read with its label.
    pub reason: Option<String>,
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
            checked: false,
            reason: None,
        }
    }

    /// The label as presented: a disabled entry says why.
    pub fn title(&self) -> String {
        match &self.reason {
            Some(reason) if !self.enabled => format!("{} — {reason}", self.label),
            _ => self.label.clone(),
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

/// Shared disabled-entry presentation decision: a disabled entry stays
/// visible in its fixed position but is greyed out and must not receive
/// clicks or hover affordances. Both presenters (native `NSMenu` and the
/// controlled popover) gate styling and pointer handling on this rule so
/// the behavior cannot drift between platforms.
pub fn entry_is_interactable(enabled: bool) -> bool {
    enabled
}

/// A submenu header: one level of nested items opened beneath the row
/// (#324). The header itself is not directly invokable — AppKit presents
/// the nested menu on hover; the host dispatches only the child commands.
#[derive(Clone, Debug, PartialEq)]
pub struct MenuSubmenu<T> {
    /// Display label for the header row.
    pub label: String,
    /// Optional resolved shortcut hint shown after the label.
    pub shortcut: Option<String>,
    /// Whether the submenu opens at all; a disabled header greys out in
    /// place and never presents its children.
    pub enabled: bool,
    /// The nested items in display order (single level; no nesting).
    pub items: Vec<MenuItem<T>>,
}

/// A menu layer: actionable items, visual separators and submenu headers.
#[derive(Clone, Debug, PartialEq)]
pub enum MenuEntry<T> {
    Item(MenuItem<T>),
    Separator,
    Submenu(MenuSubmenu<T>),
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

    /// The actionable items in order, skipping separators and submenus.
    pub fn items(&self) -> impl Iterator<Item = &MenuItem<T>> {
        self.entries.iter().filter_map(|entry| match entry {
            MenuEntry::Item(item) => Some(item),
            _ => None,
        })
    }

    /// The submenu headers in display order, skipping other entries.
    pub fn submenus(&self) -> impl Iterator<Item = &MenuSubmenu<T>> {
        self.entries.iter().filter_map(|entry| match entry {
            MenuEntry::Submenu(sub) => Some(sub),
            _ => None,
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

    #[test]
    fn disabled_entries_stay_in_position_but_are_not_interactable() {
        let mut disabled = MenuItem::pane("Rename", Some("⏎".into()), Demo::Split);
        disabled.enabled = false;
        let descriptor = MenuDescriptor::new(vec![
            MenuEntry::Item(MenuItem::pane("Open", None, Demo::Split)),
            MenuEntry::Item(disabled),
            MenuEntry::Item(MenuItem::pane("Delete", None, Demo::Split)),
        ]);
        // Disabled entries remain in their fixed display order.
        let labels: Vec<_> = descriptor.items().map(|i| i.label.as_str()).collect();
        assert_eq!(labels, vec!["Open", "Rename", "Delete"]);
        // The shared presentation rule greys them out and makes them
        // unclickable while enabled entries stay clickable.
        assert!(entry_is_interactable(true));
        assert!(!entry_is_interactable(false));
        for item in descriptor.items() {
            assert_eq!(entry_is_interactable(item.enabled), item.enabled);
        }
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

    /// A right-click inside the explorer list, full-window content view.
    const POINTER: PointerPoint = PointerPoint { x: 300., y: 450. };

    #[test]
    fn flipped_pointer_anchor_is_at_the_point() {
        let anchor = pointer_anchor(POINTER, CONTENT, true);
        assert_eq!(anchor, AnchorPoint { x: 300., y: 450. });
    }

    #[test]
    fn unflipped_pointer_anchor_mirrors_from_bottom() {
        let anchor = pointer_anchor(POINTER, CONTENT, false);
        // 800 - 450 = 350: same screen point in bottom-left-origin coords.
        assert_eq!(anchor, AnchorPoint { x: 300., y: 350. });
        // Flipped + unflipped describe the same screen point.
        let flipped = pointer_anchor(POINTER, CONTENT, true);
        assert_eq!(flipped.y + anchor.y, CONTENT.height);
    }

    #[test]
    fn pointer_anchor_subtracts_split_pane_content_origin() {
        let content = ContentRect {
            x: 640.,
            y: 28.,
            width: 640.,
            height: 772.,
        };
        let flipped = pointer_anchor(POINTER, content, true);
        assert_eq!(flipped, AnchorPoint { x: -340., y: 422. });
        let unflipped = pointer_anchor(POINTER, content, false);
        assert_eq!(unflipped.y, 772. - 422.);
    }

    #[test]
    fn edge_adjacent_pointer_stays_at_the_point_for_appkit_clamping() {
        // Near the window's right/bottom edge AppKit clamps the popup on
        // screen; the conversion must still hand AppKit the exact point.
        let edge = PointerPoint { x: 1279., y: 799. };
        assert_eq!(
            pointer_anchor(edge, CONTENT, true),
            AnchorPoint { x: 1279., y: 799. }
        );
    }

    #[test]
    fn anchor_for_dispatches_by_origin() {
        let trigger_anchor = anchor_for(PopupOrigin::Trigger(TRIGGER), CONTENT, true);
        assert_eq!(trigger_anchor, popup_anchor(TRIGGER, CONTENT, true));
        let pointer_anchor_ = anchor_for(PopupOrigin::Pointer(POINTER), CONTENT, true);
        assert_eq!(pointer_anchor_, pointer_anchor(POINTER, CONTENT, true));
        // From impls keep call sites terse.
        assert_eq!(PopupOrigin::from(TRIGGER), PopupOrigin::Trigger(TRIGGER));
        assert_eq!(PopupOrigin::from(POINTER), PopupOrigin::Pointer(POINTER));
    }
}
