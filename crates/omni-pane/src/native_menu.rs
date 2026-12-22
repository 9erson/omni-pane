//! Reusable native macOS popup presenter: renders any GPUI-free
//! [`MenuDescriptor`] as a real AppKit `NSMenu` anchored beneath a trigger
//! button. Because AppKit popups are presented by the window server they
//! layer above embedded child views (webviews, terminals), support arrow-key
//! navigation and Return, and dismiss cleanly on Escape or an outside click.
//! The presenter holds no persisted state; appearance follows the system
//! (System/Light/Dark) automatically.

use gpui::{Context, Timer, Window};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{NSEventModifierFlags, NSMenu, NSMenuItem, NSView, NSWindow};
use objc2_foundation::{NSPoint, NSString};

use omni_core::pane_menu::{
    ContentRect, MenuDescriptor, MenuEntry, PopupOrigin, TriggerRect, anchor_for,
};
use std::cell::Cell;

/// Which entry a native menu selection resolved to (#324). Top-level items
/// keep their `descriptor.items()` index; submenu children identify the
/// parent submenu (its index among `descriptor.submenus()`) and the child
/// (its index inside the submenu's items).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuSelection {
    Item(usize),
    SubItem { parent: usize, child: usize },
}

/// Tag space: top-level item indices stay below this; submenu child tags
/// encode `(parent + 1) << TAG_SHIFT | child`. Real menus hold far fewer
/// than 2^20 rows.
const TAG_SHIFT: usize = 20;

fn child_tag(parent: usize, child: usize) -> isize {
    (((parent + 1) << TAG_SHIFT) | child) as isize
}

fn decode_tag(raw: isize) -> MenuSelection {
    if raw < 0 || (raw as usize) < (1 << TAG_SHIFT) {
        MenuSelection::Item(raw.max(0) as usize)
    } else {
        MenuSelection::SubItem {
            parent: ((raw as usize) >> TAG_SHIFT) - 1,
            child: (raw as usize) & ((1 << TAG_SHIFT) - 1),
        }
    }
}

/// Ivars for the dispatch target: records which item was selected. The
/// AppKit action fires while `popUpMenuPositioningItem…` runs its nested
/// tracking loop; the caller reads the recorded index after the popup
/// returns and forwards the command through the unified command runner.
struct MenuSelectionSinkIvars {
    selected: Cell<Option<isize>>,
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
            self.ivars().selected.set(Some(sender.tag()));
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
/// time. Returns the selected entry, or `None` when the menu was dismissed.
pub fn show_native_menu<T>(
    descriptor: &MenuDescriptor<T>,
    trigger: TriggerRect,
    window: &NSWindow,
) -> Option<MenuSelection> {
    show_native_menu_at(descriptor, PopupOrigin::Trigger(trigger), window)
}

/// Present `descriptor` as a native AppKit popup anchored at `origin`:
/// either beneath a trigger's bounds or exactly at the pointer position
/// (top-left-origin window coordinates). AppKit presents the popup above
/// embedded browser views and clamps it on screen at scrolled or
/// edge-adjacent locations, so no clipping occurs. Disabled entries are
/// added with `setEnabled(false)`: AppKit greys them out in place and
/// routes no clicks to their action. Submenu headers (#324) attach a
/// native nested `NSMenu`; a disabled header greys out and never opens.
/// Returns the selected entry, or `None` when the menu was dismissed.
pub fn show_native_menu_at<T>(
    descriptor: &MenuDescriptor<T>,
    origin: PopupOrigin,
    window: &NSWindow,
) -> Option<MenuSelection> {
    let mtm = MainThreadMarker::new()?;
    let content = window.contentView()?;
    let anchor = anchor_in_content_view(origin, &content, window);

    let menu = NSMenu::new(mtm);
    let sink = MenuSelectionSink::new(mtm);
    let target = unsafe { Retained::cast_unchecked::<AnyObject>(sink.clone()) };
    // Build one AppKit item from a descriptor row: shortcut hints flow into
    // AppKit's right-aligned key-equivalent slot when they parse to
    // modifier flags + one key; otherwise the hint rides along in the
    // title. Disabled rows stay visible in position, greyed out,
    // unclickable (AppKit routes no action for disabled items).
    let make_item = |label: &str, shortcut: Option<&str>, enabled: bool| -> Retained<NSMenuItem> {
        let (title, shortcut) = match shortcut.and_then(parse_shortcut_hint) {
            Some((flags, key)) => (label.to_string(), Some((flags, key))),
            None => (
                match shortcut {
                    Some(hint) => format!("{}  {}", label, hint),
                    None => label.to_string(),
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
        menu_item.setEnabled(omni_core::pane_menu::entry_is_interactable(enabled));
        if menu_item.isEnabled() {
            unsafe {
                menu_item.setAction(Some(sel!(omniPaneMenuItemSelected:)));
            }
        }
        let owned = unsafe { Retained::cast_unchecked::<AnyObject>(sink.clone()) };
        unsafe {
            menu_item.setTarget(Some(&owned));
        }
        menu_item
    };
    let mut item_ix = 0usize;
    let mut submenu_ix = 0usize;
    for entry in &descriptor.entries {
        match entry {
            MenuEntry::Separator => {
                menu.addItem(&NSMenuItem::separatorItem(mtm));
            }
            MenuEntry::Item(item) => {
                let menu_item = make_item(&item.label, item.shortcut.as_deref(), item.enabled);
                menu_item.setTag(item_ix as isize);
                item_ix += 1;
                menu.addItem(&menu_item);
            }
            MenuEntry::Submenu(sub) => {
                let parent = submenu_ix;
                submenu_ix += 1;
                let menu_item = make_item(&sub.label, sub.shortcut.as_deref(), sub.enabled);
                let nested = NSMenu::new(mtm);
                for (child, item) in sub.items.iter().enumerate() {
                    let child_item = make_item(&item.label, item.shortcut.as_deref(), item.enabled);
                    child_item.setTag(child_tag(parent, child));
                    nested.addItem(&child_item);
                }
                menu_item.setSubmenu(Some(&nested));
                menu.addItem(&menu_item);
            }
        }
    }

    let popped =
        unsafe { menu.popUpMenuPositioningItem_atLocation_inView(None, anchor, Some(&content)) };
    if !popped {
        return None;
    }
    sink.ivars().selected.get().map(decode_tag)
}

/// Present `descriptor` as a native AppKit popup from a spawned task that
/// yields one tick, runs `popUpMenuPositioningItem…` with NO App borrow
/// held, and forwards the resolved command (or `None` on dismissal) to
/// `on_select` inside a fresh update.
///
/// The re-entry hazard lives in the tracking loop: `popUpMenuPositioningItem`
/// runs an `NSContextMenuTrackingSession` that spins a nested run loop and
/// services the main dispatch queue while the menu is open, so any pending
/// foreground task — a live terminal's PTY pump, a monitor tick — may poll
/// during it. Each such poll updates its entity through
/// `AsyncApp::update_entity`, whose `AppCell::borrow_mut` aborts the process
/// (`RefCell already borrowed`, un-unwindable) when any other borrow of the
/// app is alive — the same #337 shape as AppKit menu validation re-entering
/// GPUI. Presenting synchronously inside a GPUI update (the pre-fix tab-menu
/// shape, proven by crash reports) or inside the presenting task's own
/// `cx.update` both hold that borrow across the whole tracking loop.
/// Capturing the `NSWindow` up front and popping up outside any `cx.update`
/// keeps the borrow free while the menu tracks, so those task polls simply
/// take it in turn; the selection dispatch then borrows fresh, after the
/// popup returns.
pub fn present_deferred<T, E, F>(
    descriptor: MenuDescriptor<T>,
    origin: PopupOrigin,
    window_ns: Retained<NSWindow>,
    w: &mut Window,
    cx: &mut Context<E>,
    on_select: F,
) where
    T: Clone + 'static,
    E: 'static,
    F: FnOnce(&mut E, Option<T>, &mut Window, &mut Context<E>) + 'static,
{
    cx.spawn_in(w, async move |weak, cx| {
        // One-tick yield so this poll is a fresh main-queue block: the
        // presenting update's borrow is already released, and any pending
        // highlight frame paints before the tracking loop blocks the main
        // thread (the established #274/#337 hygiene).
        Timer::after(std::time::Duration::from_millis(1)).await;
        let selected = show_native_menu_at(&descriptor, origin, &window_ns);
        let command = selected.and_then(|selection| match selection {
            MenuSelection::Item(ix) => descriptor.items().nth(ix).map(|item| item.command.clone()),
            MenuSelection::SubItem { parent, child } => descriptor
                .submenus()
                .nth(parent)
                .and_then(|sub| sub.items.get(child))
                .map(|item| item.command.clone()),
        });
        let _ = cx.update(move |w, cx| {
            let _ = weak.update(cx, |this, cx| on_select(this, command, w, cx));
        });
    })
    .detach();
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

    #[test]
    fn child_tags_round_trip_through_the_selection_decode() {
        // #324: top-level rows decode as items; submenu children decode to
        // their (parent, child) pair without colliding with item indices.
        assert_eq!(decode_tag(0), MenuSelection::Item(0));
        assert_eq!(decode_tag(41), MenuSelection::Item(41));
        assert_eq!(
            decode_tag(child_tag(0, 3)),
            MenuSelection::SubItem {
                parent: 0,
                child: 3
            }
        );
        assert_eq!(
            decode_tag(child_tag(2, 7)),
            MenuSelection::SubItem {
                parent: 2,
                child: 7
            }
        );
        // Encoded children never alias a top-level index in real range.
        assert!((child_tag(0, 0) as usize) >= 1 << TAG_SHIFT);
    }
}
