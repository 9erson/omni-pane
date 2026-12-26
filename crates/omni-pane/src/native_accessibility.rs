//! Keeps embedded native views, web pages and the video player, reachable by
//! assistive technology.
//!
//! GPUI describes its interface through AccessKit, which gives the window's
//! content view a class of its own that answers accessibility questions from
//! the painted interface alone. Native views inside the window vanish with
//! that. [`keep_embedded_views`] puts one more class on top, which adds the
//! embedded views to AccessKit's answers. They describe themselves; nothing
//! here builds elements for them.

use std::cell::RefCell;
use std::ffi::{CStr, CString};

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Imp, Sel};
use objc2::{ClassType, msg_send, sel};
use objc2_app_kit::{NSAccessibilityUnignoredChildren, NSView, NSWindow};
use objc2_foundation::{NSArray, NSMutableArray, NSPoint, NSRect, NSSize};
use smol::channel::{Receiver, Sender};

const PREFIX: &str = "OmniPane";

/// Call once GPUI has attached its adapter, which it does before it builds a
/// window's root view. `host` is GPUI's own view: the one that fills the
/// content view and holds every embedded view. Which views are exposed is
/// read from the view hierarchy whenever it is asked for, so showing, hiding
/// and removing one needs no call here.
pub(crate) fn keep_embedded_views(host: &NSView) {
    let Some(content) = host.window().and_then(|window| window.contentView()) else {
        return;
    };
    if let Some(window) = host.window() {
        hear_keyboard_moves(&window);
    }
    extend(&content, |class| unsafe {
        class.add_method(
            sel!(accessibilityChildren),
            children as unsafe extern "C-unwind" fn(_, _) -> _,
        );
        class.add_method(
            sel!(accessibilityHitTest:),
            hit_test as unsafe extern "C-unwind" fn(_, _, _) -> _,
        );
        class.add_method(
            sel!(accessibilityFocusedUIElement),
            focused as unsafe extern "C-unwind" fn(_, _) -> _,
        );
    });
    // AppKit asks the view that has the keyboard what is focused. That is the
    // host while the painted interface has it, but AccessKit answers on the
    // content view.
    extend(host, |class| unsafe {
        class.add_method(
            sel!(accessibilityFocusedUIElement),
            focused_in_content as unsafe extern "C-unwind" fn(_, _) -> _,
        );
    });
}

thread_local! {
    static KEYBOARD_MOVED: RefCell<Vec<Sender<()>>> = const { RefCell::new(Vec::new()) };
}

/// Hears each time the keyboard moves between native views, which GPUI does
/// not report. Ends when the receiver is dropped.
pub(crate) fn keyboard_moves() -> Receiver<()> {
    let (moved, moves) = smol::channel::bounded(1);
    KEYBOARD_MOVED.with_borrow_mut(|all| all.push(moved));
    moves
}

thread_local! {
    /// The window classes that report to [`keyboard_moves`], each with the
    /// `makeFirstResponder:` it had before.
    static HOOKED: RefCell<Vec<(&'static AnyClass, MakeFirstResponder)>> =
        const { RefCell::new(Vec::new()) };
}

/// Have the window's class report first responder changes to
/// [`keyboard_moves`].
///
/// The method is replaced on the class, unlike those [`extend`] gives a view.
/// AppKit observes a window from the moment it exists, and key-value observing
/// files each observer under the window's class: give the window another class
/// and its `dealloc` throws for want of the observers it means to remove.
/// GPUI's window classes have a `makeFirstResponder:` of their own, so adding
/// one would do nothing; it is kept and called.
fn hear_keyboard_moves(window: &NSWindow) {
    let selector = sel!(makeFirstResponder:);
    let hook: MakeFirstResponder = make_first_responder;
    // `-class` rather than `AnyObject::class`, which would answer with the
    // class key-value observing puts on top.
    let class: &'static AnyClass = unsafe { msg_send![window, class] };
    debug_assert!(!std::ptr::eq(class, NSWindow::class()), "not AppKit's own");
    let original = class
        .instance_method(selector)
        .expect("every window has this method")
        .implementation();
    if original as usize == hook as usize {
        return;
    }
    // SAFETY: both implementations have the encoding and the signature AppKit
    // declares for this selector.
    unsafe {
        let original = std::mem::transmute::<Imp, MakeFirstResponder>(original);
        HOOKED.with_borrow_mut(|all| all.push((class, original)));
        objc2::ffi::class_replaceMethod(
            std::ptr::from_ref(class).cast_mut(),
            selector,
            std::mem::transmute::<MakeFirstResponder, Imp>(hook),
            c"B@:@".as_ptr(),
        );
    }
}

/// Whether `view` or something inside it takes what is typed.
pub(crate) fn has_keyboard(view: &NSView) -> bool {
    view.window()
        .and_then(|window| window.firstResponder())
        .and_then(|responder| responder.downcast::<NSView>().ok())
        .is_some_and(|responder| responder.isDescendantOf(view))
}

type MakeFirstResponder = unsafe extern "C-unwind" fn(*const NSWindow, Sel, *mut AnyObject) -> Bool;

unsafe extern "C-unwind" fn make_first_responder(
    window: *const NSWindow,
    selector: Sel,
    responder: *mut AnyObject,
) -> Bool {
    // SAFETY: AppKit sends this to a live window.
    let class = unsafe { &*window }.class();
    // Key-value observing may have put a class on top of the hooked one.
    let original = HOOKED.with_borrow(|all| {
        std::iter::successors(Some(class), |class| class.superclass()).find_map(|class| {
            all.iter()
                .find(|(hooked, _)| std::ptr::eq(*hooked, class))
                .map(|(_, original)| *original)
        })
    });
    let original = original.expect("only hooked classes have this method");
    // SAFETY: this is what the class would have run with the same arguments.
    let moved = unsafe { original(window, selector, responder) };
    KEYBOARD_MOVED.with_borrow_mut(|all| {
        all.retain(|moved| !moved.is_closed());
        for moved in all {
            // One waiting message is enough: the listener looks for itself.
            let _ = moved.try_send(());
        }
    });
    moved
}

/// Give `object` alone the methods `add` declares, over those of its class.
fn extend(object: &AnyObject, add: impl FnOnce(&mut ClassBuilder)) {
    let class = object.class();
    if ours(class).is_none() {
        // SAFETY: the subclass adds no instance variables, and its methods
        // match the signatures AppKit declares for these selectors.
        unsafe { AnyObject::set_class(object, subclass_of(class, add)) };
    }
}

fn subclass_of(class: &'static AnyClass, add: impl FnOnce(&mut ClassBuilder)) -> &'static AnyClass {
    let name = format!("{PREFIX}{}", class.name().to_string_lossy());
    let name = CString::new(name).unwrap();
    if let Some(built) = AnyClass::get(&name) {
        return built;
    }
    let mut builder = ClassBuilder::new(&name, class).expect("the name was free");
    add(&mut builder);
    builder.register()
}

/// The class built here among `class` and its ancestors. It is not always the
/// view's own class: key-value observing puts another on top.
fn ours(class: &'static AnyClass) -> Option<&'static AnyClass> {
    std::iter::successors(Some(class), |class| class.superclass())
        .find(|class| is_ours(class.name()))
}

fn is_ours(name: &CStr) -> bool {
    name.to_bytes().starts_with(PREFIX.as_bytes())
}

/// The class whose answers these methods add to.
fn inherited(object: &AnyObject, otherwise: &'static AnyClass) -> &'static AnyClass {
    ours(object.class())
        .and_then(AnyClass::superclass)
        .unwrap_or(otherwise)
}

/// The embedded views on screen, frontmost first, with their place in the
/// content view.
fn embedded(content: &NSView) -> Vec<(Retained<NSView>, NSRect)> {
    let mut shown = Vec::new();
    for host in content.subviews().to_vec().into_iter().rev() {
        for view in host.subviews().to_vec().into_iter().rev() {
            if view.isHiddenOrHasHiddenAncestor() {
                continue;
            }
            let place = content.convertRect_fromView(view.bounds(), Some(&view));
            if let Some(place) = overlap(place, content.bounds()) {
                shown.push((view, place));
            }
        }
    }
    shown
}

fn overlap(a: NSRect, b: NSRect) -> Option<NSRect> {
    let (left, bottom) = (a.min().x.max(b.min().x), a.min().y.max(b.min().y));
    let (right, top) = (a.max().x.min(b.max().x), a.max().y.min(b.max().y));
    (left < right && bottom < top).then(|| {
        NSRect::new(
            NSPoint::new(left, bottom),
            NSSize::new(right - left, top - bottom),
        )
    })
}

unsafe extern "C-unwind" fn children(content: &NSView, _: Sel) -> *mut NSArray {
    let painted: Option<Retained<NSArray>> = unsafe {
        msg_send![
            super(content, inherited(content, NSView::class())),
            accessibilityChildren
        ]
    };
    let all = NSMutableArray::<AnyObject>::new();
    if let Some(painted) = painted {
        all.addObjectsFromArray(&painted);
    }
    for (view, _) in embedded(content).iter().rev() {
        // AppKit leaves out views that only group others and lists what they
        // hold in their place.
        let view: &AnyObject = view;
        let listed = unsafe { NSAccessibilityUnignoredChildren(&NSArray::from_slice(&[view])) };
        for element in listed.to_vec() {
            // Without AccessKit the inherited answer has them already.
            if !all.containsObject(&element) {
                all.addObject(&element);
            }
        }
    }
    Retained::autorelease_return(Retained::into_super(all))
}

unsafe extern "C-unwind" fn hit_test(content: &NSView, _: Sel, screen: NSPoint) -> *mut AnyObject {
    if let Some(window) = content.window() {
        let point = content.convertPoint_fromView(window.convertPointFromScreen(screen), None);
        for (view, place) in embedded(content) {
            if content.mouse_inRect(point, place) {
                return unsafe { msg_send![&*view, accessibilityHitTest: screen] };
            }
        }
    }
    unsafe {
        msg_send![super(content, inherited(content, NSView::class())), accessibilityHitTest: screen]
    }
}

unsafe extern "C-unwind" fn focused(content: &NSView, _: Sel) -> *mut AnyObject {
    let responder = content
        .window()
        .and_then(|window| window.firstResponder())
        .and_then(|responder| responder.downcast::<NSView>().ok());
    if let Some(responder) = responder
        && embedded(content)
            .iter()
            .any(|(view, _)| responder.isDescendantOf(view))
    {
        return unsafe { msg_send![&*responder, accessibilityFocusedUIElement] };
    }
    unsafe {
        msg_send![
            super(content, inherited(content, NSView::class())),
            accessibilityFocusedUIElement
        ]
    }
}

unsafe extern "C-unwind" fn focused_in_content(host: &NSView, _: Sel) -> *mut AnyObject {
    match host.window().and_then(|window| window.contentView()) {
        Some(content) => unsafe { msg_send![&*content, accessibilityFocusedUIElement] },
        None => std::ptr::null_mut(),
    }
}

#[cfg(test)]
pub(crate) mod tests;
