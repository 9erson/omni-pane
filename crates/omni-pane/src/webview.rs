//! Hosts a native `wry` web view inside the GPUI layout, for Browser tabs and
//! HTML previews. The native view floats above everything GPUI paints, so its
//! owner hides it whenever something must cover it.
//!
//! Adapted from `gpui-component` 0.5.1's `webview.rs` (Apache-2.0).

use std::rc::Rc;

use gpui::{
    App, Bounds, Context, Element, ElementId, Entity, FocusHandle, GlobalElementId,
    InspectorElementId, IntoElement, LayoutId, MouseDownEvent, Pixels, Render, Size, Style,
    Subscription, Task, Window, div, prelude::*,
};
use wry::{Rect, WebViewExtMacOS as _, dpi};

pub(crate) struct WebView {
    focus_handle: FocusHandle,
    webview: Rc<wry::WebView>,
    visible: bool,
    /// Shown again and not yet painted.
    returned: bool,
    _keyboard: (Task<()>, [Subscription; 2]),
}

impl WebView {
    /// The view stays empty-sized until its first layout.
    pub(crate) fn new(webview: wry::WebView, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let _ = webview.set_bounds(Rect::default());
        let focus_handle = cx.focus_handle();
        // GPUI's focus and AppKit's keyboard follow each other. Otherwise the
        // page keeps what is typed after focus has moved back to the window.
        let moves = crate::native_accessibility::keyboard_moves();
        let follow = cx.spawn_in(window, async move |this, cx| {
            while moves.recv().await.is_ok() {
                let followed = this.update_in(cx, |this, window, cx| {
                    if crate::native_accessibility::has_keyboard(&this.webview.webview()) {
                        window.focus(&this.focus_handle, cx);
                    }
                });
                if followed.is_err() {
                    break;
                }
            }
        });
        let entered = cx.on_focus_in(&focus_handle, window, |this, _, _| {
            let page = this.webview.webview();
            if this.visible && !crate::native_accessibility::has_keyboard(&page) {
                let _ = this.webview.focus();
            }
        });
        let left = cx.on_focus_out(&focus_handle, window, |this, _, _, _| {
            if crate::native_accessibility::has_keyboard(&this.webview.webview()) {
                let _ = this.webview.focus_parent();
            }
        });
        Self {
            focus_handle,
            returned: false,
            _keyboard: (follow, [entered, left]),
            webview: Rc::new(webview),
            visible: true,
        }
    }

    pub(crate) fn show(&mut self) {
        let _ = self.webview.set_visible(true);
        self.returned |= !self.visible;
        self.visible = true;
    }

    /// Hands keyboard focus back to the window before hiding.
    pub(crate) fn hide(&mut self) {
        let _ = self.webview.focus_parent();
        let _ = self.webview.set_visible(false);
        self.visible = false;
    }

    pub(crate) fn raw(&self) -> &wry::WebView {
        &self.webview
    }
}

/// A closed tab drops its host, which must not leave the page on screen.
impl Drop for WebView {
    fn drop(&mut self) {
        self.hide();
    }
}

impl Render for WebView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .track_focus(&self.focus_handle)
            .size_full()
            .child(WebViewElement(cx.entity()))
    }
}

/// Keeps the native view over the space GPUI laid out for it.
struct WebViewElement(Entity<WebView>);

impl Element for WebViewElement {
    type RequestLayoutState = ();
    /// Where the native view was put.
    type PrepaintState = Bounds<Pixels>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let style = Style {
            flex_shrink: 1.,
            size: Size::full(),
            ..Style::default()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Bounds<Pixels> {
        let bounds = crate::native_overlay::clear_of_pills(bounds, window, cx);
        let host = self.0.read(cx);
        if !host.visible {
            return bounds;
        }
        host.webview
            .set_bounds(Rect {
                position: dpi::LogicalPosition::new(
                    f64::from(bounds.origin.x),
                    f64::from(bounds.origin.y),
                )
                .into(),
                size: dpi::LogicalSize::new(
                    f64::from(bounds.size.width),
                    f64::from(bounds.size.height),
                )
                .into(),
            })
            .unwrap();
        bounds
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        &mut bounds: &mut Bounds<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let webview = self.0.read(cx).webview.clone();
        // A dialog that covered the page has closed and given focus back.
        self.0.update(cx, |host, _| {
            if std::mem::take(&mut host.returned) && host.focus_handle.is_focused(window) {
                let _ = webview.focus();
            }
        });
        window.on_mouse_event(move |event: &MouseDownEvent, _, _, _| {
            // A click outside the page takes keyboard focus away from it.
            if !bounds.contains(&event.position) {
                let _ = webview.focus_parent();
            }
        });
    }
}
