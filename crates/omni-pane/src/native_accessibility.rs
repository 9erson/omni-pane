//! Keeps embedded native views, web pages and the video player, reachable by
//! assistive technology.
//!
//! GPUI describes its interface through AccessKit, which gives the window's
//! content view a class of its own that answers accessibility questions from
//! the painted interface alone. Native views inside the window vanish with
//! that. [`keep_embedded_views`] puts one more class on top, which adds the
//! embedded views to AccessKit's answers. They describe themselves; nothing
//! here builds elements for them.

use std::ffi::{CStr, CString};

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, ClassBuilder, Sel};
use objc2::{ClassType, msg_send, sel};
use objc2_app_kit::{NSAccessibilityUnignoredChildren, NSView};
use objc2_foundation::{NSArray, NSMutableArray, NSPoint, NSRect, NSSize};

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

/// Give `view` alone the methods `add` declares, over those of its class.
fn extend(view: &NSView, add: impl FnOnce(&mut ClassBuilder)) {
    let object: &AnyObject = view;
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
fn inherited(content: &NSView) -> &'static AnyClass {
    let object: &AnyObject = content;
    ours(object.class())
        .and_then(AnyClass::superclass)
        .unwrap_or(NSView::class())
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
    let painted: Option<Retained<NSArray>> =
        unsafe { msg_send![super(content, inherited(content)), accessibilityChildren] };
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
    unsafe { msg_send![super(content, inherited(content)), accessibilityHitTest: screen] }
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
            super(content, inherited(content)),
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
