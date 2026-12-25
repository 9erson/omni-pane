//! Hosts a native `wry` web view inside the GPUI layout, for Browser tabs and
//! HTML previews. The native view floats above everything GPUI paints, so its
//! owner hides it whenever something must cover it.
//!
//! Adapted from `gpui-component` 0.5.1's `webview.rs` (Apache-2.0, see
//! `vendor/gpui-component/LICENSE-APACHE`).

use std::rc::Rc;

use gpui::{
    App, Bounds, Context, Element, ElementId, Entity, FocusHandle, GlobalElementId,
    InspectorElementId, IntoElement, LayoutId, MouseDownEvent, Pixels, Render, Size, Style, Window,
    div, prelude::*,
};
use wry::{Rect, dpi};

pub(crate) struct WebView {
    focus_handle: FocusHandle,
    webview: Rc<wry::WebView>,
    visible: bool,
}

impl WebView {
    /// The view stays empty-sized until its first layout.
    pub(crate) fn new(webview: wry::WebView, cx: &mut App) -> Self {
        let _ = webview.set_bounds(Rect::default());
        Self {
            focus_handle: cx.focus_handle(),
            webview: Rc::new(webview),
            visible: true,
        }
    }

    pub(crate) fn show(&mut self) {
        let _ = self.webview.set_visible(true);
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

impl IntoElement for WebViewElement {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for WebViewElement {
    type RequestLayoutState = ();
    type PrepaintState = ();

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
        _: &mut Window,
        cx: &mut App,
    ) {
        let host = self.0.read(cx);
        if !host.visible {
            return;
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
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let webview = self.0.read(cx).webview.clone();
        window.on_mouse_event(move |event: &MouseDownEvent, _, _, _| {
            // A click outside the page takes keyboard focus away from it.
            if !bounds.contains(&event.position) {
                let _ = webview.focus_parent();
            }
        });
    }
}
