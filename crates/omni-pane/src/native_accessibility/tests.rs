use std::cell::Cell;

use gpui::accesskit::{
    ActionHandler, ActionRequest, ActivationHandler, Node, NodeId, Rect, Role, Tree, TreeId,
    TreeUpdate,
};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{MainThreadMarker, MainThreadOnly, msg_send};
use objc2_app_kit::{
    NSBackingStoreType, NSResponder, NSTextView, NSView, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{
    NSArray, NSKeyValueObservingOptions, NSObject, NSObjectNSKeyValueObserverRegistration, NSPoint,
    NSRect, NSSize, NSString,
};

#[test]
fn embedded_views_stay_in_the_window() {
    crate::main_thread_test::on_main_thread("native_accessibility");
}

/// Stands in for GPUI: a window node holding one button in the lower left.
struct Interface;

impl ActivationHandler for Interface {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        let mut window = Node::new(Role::Window);
        window.set_children([NodeId(1)]);
        let mut button = Node::new(Role::Button);
        button.set_label("Painted");
        button.set_bounds(Rect::new(0., 200., 100., 300.));
        Some(TreeUpdate {
            nodes: vec![(NodeId(0), window), (NodeId(1), button)],
            tree: Some(Tree::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
        })
    }
}

impl ActionHandler for Interface {
    fn do_action(&mut self, _: ActionRequest) {}
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
}

fn text_view(name: &str, frame: NSRect, mtm: MainThreadMarker) -> Retained<NSTextView> {
    let view = NSTextView::initWithFrame(NSTextView::alloc(mtm), frame);
    view.setString(&NSString::from_str(name));
    view
}

/// The window's content as assistive technology sees it.
struct Content(Retained<NSView>);

impl Content {
    fn children(&self) -> Vec<Retained<AnyObject>> {
        let children: Option<Retained<NSArray>> =
            unsafe { msg_send![&*self.0, accessibilityChildren] };
        children.unwrap().to_vec()
    }

    /// How often `view` is listed.
    fn lists(&self, view: &NSView) -> usize {
        let listed = self.children();
        let view = std::ptr::from_ref(view).cast::<AnyObject>();
        listed
            .iter()
            .filter(|c| Retained::as_ptr(c) == view)
            .count()
    }

    fn at(&self, x: f64, y: f64) -> *mut AnyObject {
        let point = self
            .0
            .window()
            .unwrap()
            .convertPointToScreen(NSPoint::new(x, y));
        unsafe { msg_send![&*self.0, accessibilityHitTest: point] }
    }

    fn focused(&self) -> *mut AnyObject {
        unsafe { msg_send![&*self.0, accessibilityFocusedUIElement] }
    }
}

fn is(found: *mut AnyObject, view: &NSView) -> bool {
    std::ptr::eq(found, std::ptr::from_ref(view).cast())
}

fn is_painted(found: *mut AnyObject) -> bool {
    unsafe { found.as_ref() }.is_some_and(|found| found.class().name() == c"AccessKitNode")
}

thread_local! {
    /// How often the window's own `makeFirstResponder:` ran.
    static OWN_METHOD_RAN: Cell<usize> = const { Cell::new(0) };
}

// GPUI's windows have a class of their own too, with this method on it.
objc2::define_class!(
    #[unsafe(super(NSWindow))]
    #[thread_kind = MainThreadOnly]
    #[name = "EmbeddingTestWindow"]
    struct TestWindow;

    impl TestWindow {
        #[unsafe(method(makeFirstResponder:))]
        fn make_first_responder(&self, responder: Option<&NSResponder>) -> bool {
            OWN_METHOD_RAN.set(OWN_METHOD_RAN.get() + 1);
            unsafe { msg_send![super(self), makeFirstResponder: responder] }
        }
    }
);

pub(crate) fn embedded_views(mtm: MainThreadMarker) {
    let window: Retained<TestWindow> = unsafe {
        let window: Retained<TestWindow> = msg_send![
            super(TestWindow::alloc(mtm).set_ivars(())),
            initWithContentRect: rect(0., 0., 400., 300.),
            styleMask: NSWindowStyleMask::Borderless,
            backing: NSBackingStoreType::Buffered,
            defer: false,
        ];
        window.setReleasedWhenClosed(false);
        window
    };
    // As AppKit does with every window it creates.
    let observer = NSObject::new();
    let observed = NSString::from_str("_windowLayerContext");
    unsafe {
        window.addObserver_forKeyPath_options_context(
            &observer,
            &observed,
            NSKeyValueObservingOptions::empty(),
            std::ptr::null_mut(),
        );
    }
    let content = window.contentView().unwrap();
    // GPUI paints into a view of its own, which holds the embedded ones.
    let host = NSView::initWithFrame(NSView::alloc(mtm), content.bounds());
    content.addSubview(&host);
    let mut adapter = unsafe {
        accesskit_macos::SubclassingAdapter::for_window(
            Retained::as_ptr(&window).cast_mut().cast(),
            Interface,
            Interface,
        )
    };
    super::keep_embedded_views(&host);
    super::keep_embedded_views(&host);
    let moves = super::keyboard_moves();
    let content = Content(content);

    // Nothing embedded: only what the interface paints.
    assert_eq!(content.children().len(), 1);
    assert!(is_painted(content.at(50., 50.)));

    // Shown.
    let web = text_view("web", rect(200., 0., 200., 300.), mtm);
    let video = text_view("video", rect(0., 200., 100., 100.), mtm);
    host.addSubview(&web);
    host.addSubview(&video);
    OWN_METHOD_RAN.set(0);
    assert!(window.makeFirstResponder(Some(&web)));
    assert!(moves.try_recv().is_ok(), "the keyboard moved to the page");
    assert_eq!(
        OWN_METHOD_RAN.get(),
        1,
        "the window's own method still runs"
    );
    assert!(super::has_keyboard(&web) && !super::has_keyboard(&video));
    assert!(window.makeFirstResponder(None));
    assert!(moves.try_recv().is_ok() && !super::has_keyboard(&web));
    assert_eq!(content.children().len(), 3);
    assert_eq!((content.lists(&web), content.lists(&video)), (1, 1));
    assert!(is(content.at(300., 150.), &web));
    assert!(is(content.at(50., 250.), &video));
    assert!(is_painted(content.at(50., 50.)));

    // Focus follows the keyboard into an embedded view and back out.
    adapter.update_view_focus_state(true);
    assert!(is_painted(content.focused()));
    // macOS asks the view with the keyboard, which is GPUI's own.
    let asked: *mut AnyObject = unsafe { msg_send![&*host, accessibilityFocusedUIElement] };
    assert!(is_painted(asked));
    assert!(window.makeFirstResponder(Some(&web)));
    assert!(is(content.focused(), &web));
    assert!(window.makeFirstResponder(None));
    assert!(is_painted(content.focused()));

    // Hidden, itself or with what holds it.
    web.setHidden(true);
    assert_eq!((content.lists(&web), content.lists(&video)), (0, 1));
    assert!(is_painted(content.at(300., 150.)));
    web.setHidden(false);
    host.setHidden(true);
    assert_eq!(content.children().len(), 1);
    host.setHidden(false);
    assert_eq!(content.children().len(), 3);

    // Laid out beyond the window, where a player waits for its first frame.
    video.setFrameOrigin(NSPoint::new(400., 0.));
    assert_eq!(content.lists(&video), 0);

    // Removed.
    web.removeFromSuperview();
    video.removeFromSuperview();
    assert_eq!(content.children().len(), 1);
    assert!(is_painted(content.at(300., 150.)));

    // GPUI drops its adapter before the window closes.
    host.addSubview(&web);
    drop(adapter);
    assert_eq!(content.lists(&web), 1);

    // A window whose observers cannot be found throws from its `dealloc`,
    // which aborts the app.
    unsafe { window.removeObserver_forKeyPath(&observer, &observed) };
}
