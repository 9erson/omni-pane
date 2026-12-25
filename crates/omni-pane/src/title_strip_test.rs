//! Windowed title-strip gesture tests (issue #214): double-click on empty
//! strip space routes through the omni-core `window_chrome` helper, single
//! clicks are inert, and the sidebar toggle buttons isolate their clicks so
//! rapid toggling never reaches the strip's double-click handler.
//!
//! Seam: real GPUI mouse dispatch over a replica of ui.rs's title strip
//! (same drag-marked container, same Button + stop-propagation isolation).
//! Catches dispatch-layer regressions (bubbling, click-count gating); the
//! fullscreen no-op guard itself is pinned at the GPUI-free helper seam in
//! omni-core, since a headless test window cannot enter fullscreen.

use std::{cell::RefCell, rc::Rc};

use gpui::{
    Context, IntoElement, MouseButton, ParentElement, Render, Styled, TestAppContext, Window, div,
    prelude::*, px,
};
use gpui_component::{ActiveTheme, Icon, IconName, Root, button::Button};

use omni_core::window_chrome::{self, TitlebarDoubleClick};

/// Records which gesture fired, mirroring what on_title_strip_click would
/// do to the real window and what the toggles dispatch.
#[derive(Default)]
struct Recorder {
    strip: Vec<String>,
    toggles: Vec<&'static str>,
}

impl Recorder {
    /// Log only actions that would actually touch the window; `None`
    /// performs nothing, mirroring on_title_strip_click's no-op arm.
    fn record_action(&mut self, action: TitlebarDoubleClick) {
        let name = match action {
            TitlebarDoubleClick::None => return,
            TitlebarDoubleClick::NativeTitlebarAction => "native",
            TitlebarDoubleClick::ToggleMaximize => "toggle-maximize",
        };
        self.strip.push(name.into());
    }
}

/// Replica of the app's title strip (same structure, same isolation, same
/// gesture routing) with an injectable fullscreen state.
struct Strip {
    recorder: Rc<RefCell<Recorder>>,
    fullscreen: bool,
}

impl Strip {
    fn handle_click(&mut self, event: &gpui::ClickEvent, w: &mut Window) {
        let action = window_chrome::titlebar_double_click(
            event.click_count(),
            self.fullscreen || w.is_fullscreen(),
            cfg!(target_os = "macos"),
        );
        self.recorder.borrow_mut().record_action(action);
    }

    fn toggle_button(&self, id: &'static str, name: &'static str) -> Button {
        let recorder = self.recorder.clone();
        Button::new(id)
            .compact()
            .icon(Icon::new(IconName::PanelLeftOpen).size(px(14.)))
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                recorder.borrow_mut().toggles.push(name);
            })
    }
}

impl Render for Strip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let explorer = self.toggle_button("title-strip-explorer", "explorer");
        let inspector = self.toggle_button("title-strip-inspector", "inspector");
        div().size_full().bg(cx.theme().background).child(
            div()
                .id("title-strip-test")
                .h(px(30.))
                .flex_shrink_0()
                .flex()
                .items_center()
                .window_control_area(gpui::WindowControlArea::Drag)
                .pl(px(78.))
                .pr(px(6.))
                .on_click(cx.listener(|this, event: &gpui::ClickEvent, w, _| {
                    this.handle_click(event, w);
                }))
                // Same isolation wrappers as ui.rs's title_strip.
                .child(
                    div()
                        .id("title-strip-test")
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(explorer),
                )
                .child(div().flex_1())
                .child(
                    div()
                        .id("title-strip-test")
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(inspector),
                ),
        )
    }
}

fn strip_window(
    fullscreen: bool,
    cx: &mut TestAppContext,
) -> (gpui::WindowHandle<Root>, Rc<RefCell<Recorder>>) {
    let recorder: Rc<RefCell<Recorder>> = Rc::default();
    let slot = recorder.clone();
    cx.update(|cx| {
        gpui_component::init(cx);
    });
    let window = cx.add_window(|window, cx| {
        let strip = cx.new(|_| Strip {
            recorder: slot.clone(),
            fullscreen,
        });
        Root::new(strip, window, cx)
    });
    cx.run_until_parked();
    (window, recorder)
}

/// Simulate a double-click: two down/up pairs, the second carrying the
/// platform click count of 2.
fn double_click(window: &gpui::WindowHandle<Root>, cx: &mut TestAppContext, x: f32, y: f32) {
    click(window, cx, x, y, 1);
    click(window, cx, x, y, 2);
}

fn strip_actions(recorder: &Rc<RefCell<Recorder>>) -> Vec<String> {
    recorder.borrow().strip.clone()
}

#[gpui::test]
fn single_click_on_the_strip_is_inert(cx: &mut TestAppContext) {
    let (window, recorder) = strip_window(false, cx);
    click(&window, cx, 400., 15., 1);
    assert!(
        strip_actions(&recorder).is_empty(),
        "a single click must not trigger the double-click action"
    );
}

#[gpui::test]
fn double_click_on_the_strip_dispatches_once(cx: &mut TestAppContext) {
    let (window, recorder) = strip_window(false, cx);
    double_click(&window, cx, 400., 15.);
    let actions = strip_actions(&recorder);
    assert_eq!(
        actions,
        vec![if cfg!(target_os = "macos") {
            "native".to_string()
        } else {
            "toggle-maximize".to_string()
        }],
        "a double-click must dispatch exactly one titlebar action"
    );
}

#[gpui::test]
fn fullscreen_double_click_is_a_no_op(cx: &mut TestAppContext) {
    // The helper seam carries the fullscreen guard (see omni-core tests);
    // here we pin that the strip replica routes the injectable fullscreen
    // state through the same helper.
    let (window, recorder) = strip_window(true, cx);
    double_click(&window, cx, 400., 15.);
    assert!(
        strip_actions(&recorder).is_empty(),
        "fullscreen must ignore the double-click gesture"
    );
}

#[gpui::test]
fn toggle_clicks_do_not_reach_the_strip(cx: &mut TestAppContext) {
    let (window, recorder) = strip_window(false, cx);
    let width = window
        .update(cx, |_, window, _| {
            gpui_component::PixelsExt::as_f32(&window.bounds().size.width)
        })
        .unwrap();
    // Rapidly toggling either sidebar (double-click-speed on the buttons):
    // both toggles must fire and no strip gesture may dispatch.
    double_click(&window, cx, 85., 15.); // Explorer button, left edge
    double_click(&window, cx, width - 20., 15.); // Inspector button, right edge
    let recorder = recorder.borrow_mut();
    assert_eq!(
        recorder.toggles,
        vec!["explorer", "explorer", "inspector", "inspector"],
        "each button click must toggle its sidebar"
    );
    assert!(
        recorder.strip.is_empty(),
        "toggle clicks must never bubble to the strip double-click handler"
    );
}

fn click(window: &gpui::WindowHandle<Root>, cx: &mut TestAppContext, x: f32, y: f32, count: usize) {
    let mut vtc = gpui::VisualTestContext::from_window((*window).into(), cx);
    let position = gpui::point(px(x), px(y));
    vtc.simulate_event(gpui::MouseDownEvent {
        position,
        button: MouseButton::Left,
        click_count: count,
        first_mouse: false,
        modifiers: gpui::Modifiers::none(),
    });
    vtc.simulate_event(gpui::MouseUpEvent {
        position,
        button: MouseButton::Left,
        click_count: count,
        modifiers: gpui::Modifiers::none(),
    });
    cx.run_until_parked();
}

/// The real strip's Explorer toggle: every click of a double-click toggles.
#[gpui::test]
fn double_clicking_the_real_explorer_toggle_toggles_twice(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_global(crate::Preferences(Default::default()));
        cx.set_global(crate::Database(
            omni_core::Store::open(std::path::Path::new(":memory:")).unwrap(),
        ));
        crate::commands::install(cx);
    });
    let mut slot = None;
    let window = cx.add_window(|window, cx| {
        let workspace =
            cx.new(|cx| crate::Workspace::new(1, Default::default(), Vec::new(), window, cx));
        slot = Some(workspace.clone());
        Root::new(workspace, window, cx)
    });
    let workspace = slot.expect("workspace captured");
    cx.run_until_parked();
    let shown = |cx: &mut TestAppContext| workspace.read_with(cx, |ws, _| ws.state.explorer());
    let before = shown(cx);

    click(&window, cx, 90., 15., 1);
    assert_eq!(shown(cx), !before);
    click(&window, cx, 90., 15., 2);
    assert_eq!(shown(cx), before);
}
