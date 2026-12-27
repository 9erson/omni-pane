//! GPUI-free layered menu descriptor and shared target-activation rule.
//!
//! The pane header's overflow menu (and future categorized menus) render
//! from one [`MenuDescriptor`]; the activation rule decides per entry whether
//! invoking it should first activate the triggering pane's active tab.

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
/// view's coordinates, at the point itself. Pure in the point, the content
/// rect and the flippedness, so it holds for any host view.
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
/// view's coordinates, directly beneath the button's bottom edge. Pure in
/// the two rects and the flippedness, so it holds for any host view.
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
            activates_target: true,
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

    /// Drop the rows `offered` refuses, a submenu left empty, and the
    /// separators that then divide nothing.
    pub fn retain(&mut self, offered: impl Fn(&T) -> bool) {
        let before = self.entries.len();
        self.entries.retain_mut(|entry| match entry {
            MenuEntry::Separator => true,
            MenuEntry::Item(item) => offered(&item.command),
            MenuEntry::Submenu(sub) => {
                sub.items.retain(|item| offered(&item.command));
                !sub.items.is_empty()
            }
        });
        if self.entries.len() == before {
            return;
        }
        let mut divided = true;
        self.entries.retain(|entry| {
            let separator = matches!(entry, MenuEntry::Separator);
            let keep = !(separator && divided);
            divided = separator;
            keep
        });
        if matches!(self.entries.last(), Some(MenuEntry::Separator)) {
            self.entries.pop();
        }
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
    fn descriptor_supports_items_and_separators() {
        let descriptor = MenuDescriptor::new(vec![
            MenuEntry::Item(MenuItem::pane("Split", Some("⌥⌘⇧→".into()), Demo::Split)),
            MenuEntry::Separator,
            MenuEntry::Item(MenuItem::pane(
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
        assert_eq!(descriptor.entries.len(), 3);
        assert_eq!(descriptor.entries[1], MenuEntry::Separator);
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
    fn anchor_for_dispatches_by_origin() {
        let trigger_anchor = anchor_for(PopupOrigin::Trigger(TRIGGER), CONTENT, true);
        assert_eq!(trigger_anchor, popup_anchor(TRIGGER, CONTENT, true));
        let pointer_anchor_ = anchor_for(PopupOrigin::Pointer(POINTER), CONTENT, true);
        assert_eq!(pointer_anchor_, pointer_anchor(POINTER, CONTENT, true));
    }
}
