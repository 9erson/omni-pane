//! Reusable native macOS popup presenter: renders any GPUI-free
//! [`MenuDescriptor`] as a real AppKit `NSMenu` anchored beneath a trigger
//! button. Because AppKit popups are presented by the window server they
//! layer above embedded child views (webviews, terminals), support arrow-key
//! navigation and Return, and dismiss cleanly on Escape or an outside click.
//! The presenter holds no persisted state; appearance follows the system
//! (System/Light/Dark) automatically.

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{NSEventModifierFlags, NSMenu, NSMenuItem, NSView, NSWindow};
use objc2_foundation::{NSPoint, NSString};

use omni_core::pane_menu::{ContentRect, MenuDescriptor, PopupOrigin, TriggerRect, anchor_for};
use std::cell::Cell;

/// Ivars for the dispatch target: records which item was selected. The
/// AppKit action fires while `popUpMenuPositioningItem…` runs its nested
/// tracking loop; the caller reads the recorded index after the popup
/// returns and forwards the command through the unified command runner.
struct MenuSelectionSinkIvars {
    selected: Cell<Option<usize>>,
}

define_class!(
    // SAFETY: the superclass NSObject has no subclassing requirements, and
    // the sink only mutates its own ivars from the AppKit action callback.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "OmniPaneMenuSelectionSink"]
    #[ivars = MenuSelectionSinkIvars]
    struct MenuSelectionSink;

    impl MenuSelectionSink {
        #[unsafe(method(omniPaneMenuItemSelected:))]
        fn __omni_pane_menu_item_selected(&self, sender: &NSMenuItem) {
            self.ivars()
                .selected
                .set(Some(sender.tag().max(0) as usize));
        }
    }
);

impl MenuSelectionSink {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(MenuSelectionSinkIvars {
            selected: Cell::new(None),
        });
        unsafe { msg_send![super(this), init] }
    }
}

/// Parse a rendered shortcut hint (e.g. `⌘T`, `⌘⇧⌥←`) into AppKit modifier
/// flags plus a key equivalent. Returns `None` when the hint has no usable
/// single-character key, in which case the presenter shows the hint inline
/// in the item title instead.
pub fn parse_shortcut_hint(hint: &str) -> Option<(NSEventModifierFlags, String)> {
    let mut flags = NSEventModifierFlags(0);
    let mut key = hint;
    // Strip modifiers in whatever order they appear; hints rendered by
    // `commands::shortcut_label` use the canonical ⌘⇧⌥⌃ order.
    loop {
        let mut stripped = false;
        for (symbol, flag) in [
            ('⌘', NSEventModifierFlags::Command),
            ('⇧', NSEventModifierFlags::Shift),
            ('⌥', NSEventModifierFlags::Option),
            ('⌃', NSEventModifierFlags::Control),
        ] {
            if key.starts_with(symbol) {
                flags |= flag;
                key = &key[symbol.len_utf8()..];
                stripped = true;
            }
        }
        if !stripped {
            break;
        }
    }
    let key = key.trim();
    if key.chars().count() != 1 {
        return None;
    }
    Some((flags, key.to_string()))
}

/// Present `descriptor` as a native AppKit popup anchored directly beneath
/// `trigger` (top-left-origin window bounds, GPUI element bounds on macOS).
/// Queries the host window's content view flippedness and bounds at click
/// time. Returns the selected entry's index in `descriptor.items()` order,
/// or `None` when the menu was dismissed.
pub fn show_native_menu<T>(
    descriptor: &MenuDescriptor<T>,
    trigger: TriggerRect,
    window: &NSWindow,
) -> Option<usize> {
    show_native_menu_at(descriptor, PopupOrigin::Trigger(trigger), window)
}

/// Present `descriptor` as a native AppKit popup anchored at `origin`:
/// either beneath a trigger's bounds or exactly at the pointer position
/// (top-left-origin window coordinates). AppKit presents the popup above
/// embedded browser views and clamps it on screen at scrolled or
/// edge-adjacent locations, so no clipping occurs. Disabled entries are
/// added with `setEnabled(false)`: AppKit greys them out in place and
/// routes no clicks to their action. Returns the selected entry's index in
/// `descriptor.items()` order, or `None` when the menu was dismissed.
pub fn show_native_menu_at<T>(
    descriptor: &MenuDescriptor<T>,
    origin: PopupOrigin,
    window: &NSWindow,
) -> Option<usize> {
    let mtm = MainThreadMarker::new()?;
    let content = window.contentView()?;
    let anchor = anchor_in_content_view(origin, &content, window);

    let menu = NSMenu::new(mtm);
    let sink = MenuSelectionSink::new(mtm);
    for (ix, item) in descriptor.items().enumerate() {
        // Shortcut hints flow into AppKit's right-aligned key-equivalent
        // slot when they parse to modifier flags + one key; otherwise the
        // hint rides along in the title.
        let (title, shortcut) = match item.shortcut.as_deref().and_then(parse_shortcut_hint) {
            Some((flags, key)) => (item.label.clone(), Some((flags, key))),
            None => (
                match &item.shortcut {
                    Some(hint) => format!("{}  {}", item.label, hint),
                    None => item.label.clone(),
                },
                None,
            ),
        };
        let menu_item = NSMenuItem::new(mtm);
        menu_item.setTitle(&NSString::from_str(&title));
        if let Some((flags, key)) = shortcut {
            menu_item.setKeyEquivalent(&NSString::from_str(&key));
            menu_item.setKeyEquivalentModifierMask(flags);
        }
        // Shared disabled-entry rule: visible in position, greyed out,
        // unclickable (AppKit routes no action for disabled items).
        menu_item.setEnabled(omni_core::pane_menu::entry_is_interactable(item.enabled));
        if menu_item.isEnabled() {
            unsafe {
                menu_item.setAction(Some(sel!(omniPaneMenuItemSelected:)));
            }
        }
        menu_item.setTag(ix as isize);
        let target = unsafe { Retained::cast_unchecked::<AnyObject>(sink.clone()) };
        unsafe {
            menu_item.setTarget(Some(&target));
        }
        menu.addItem(&menu_item);
    }

    let popped =
        unsafe { menu.popUpMenuPositioningItem_atLocation_inView(None, anchor, Some(&content)) };
    if !popped {
        return None;
    }
    sink.ivars().selected.get()
}

/// Map the origin's top-left-origin window coordinates (trigger bounds or
/// pointer point) to the AppKit anchor in the content view's coordinates:
/// query flippedness and bounds at click time, then delegate to the GPUI-free
/// shared conversion (`anchor_for`, single window-to-AppKit bridge).
fn anchor_in_content_view(origin: PopupOrigin, content: &NSView, window: &NSWindow) -> NSPoint {
    let flipped = content.isFlipped();
    // Content view rect in AppKit window-base (bottom-left-origin) coords,
    // then converted to top-left-origin window coordinates.
    let base = unsafe { content.convertRect_toView(content.bounds(), None) };
    let frame = window.frame();
    let content_top_left = ContentRect {
        x: base.origin.x,
        y: frame.size.height - (base.origin.y + base.size.height),
        width: base.size.width,
        height: base.size.height,
    };
    let anchor = anchor_for(origin, content_top_left, flipped);
    NSPoint::new(anchor.x, anchor.y)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_command_shortcut() {
        let (flags, key) = parse_shortcut_hint("⌘T").expect("parseable");
        assert_eq!(key, "T");
        assert!(flags.contains(NSEventModifierFlags::Command));
        assert!(!flags.contains(NSEventModifierFlags::Shift));
    }

    #[test]
    fn parses_stacked_modifiers() {
        let (flags, key) = parse_shortcut_hint("⌘⇧⌥←").expect("parseable");
        assert_eq!(key, "←");
        for flag in [
            NSEventModifierFlags::Command,
            NSEventModifierFlags::Shift,
            NSEventModifierFlags::Option,
        ] {
            assert!(flags.contains(flag));
        }
        assert!(!flags.contains(NSEventModifierFlags::Control));
    }

    #[test]
    fn modifier_order_does_not_matter() {
        assert!(parse_shortcut_hint("⇧⌘P").is_some());
    }

    #[test]
    fn multi_character_keys_are_not_key_equivalents() {
        assert!(parse_shortcut_hint("⌘⇧T⇧B").is_none());
        assert!(parse_shortcut_hint("").is_none());
    }
}
