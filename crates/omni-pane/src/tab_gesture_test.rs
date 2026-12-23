//! Windowed tab-strip mouse-gesture tests (issue #215): middle-click closes
//! a tab through the unified close path, double-click promotes a preview tab
//! in place (no-op on permanent tabs), double-click on empty strip space
//! opens a New Tab in the target pane, and tab child controls isolate their
//! mouse events so they never bubble to the strip's gestures.
//!
//! Seam: real GPUI mouse dispatch over a replica of ui.rs's tab strip (same
//! handler shape: tab items with middle-close, double-click promote and
//! stop-propagation isolation; strip container with the empty-space
//! double-click / middle-click New Tab handlers). Catches dispatch-layer
//! regressions (bubbling, click-count gating, button targeting); the model
//! decisions themselves — close routing, preview promotion — are pinned at
//! the GPUI-free `promote_preview` seam in omni-core.

use std::{cell::RefCell, rc::Rc};

use gpui::{
    Context, IntoElement, MouseButton, ParentElement, Render, Styled, TestAppContext, Window, div,
    prelude::*, px,
};
use gpui_component::{ActiveTheme, Root};

#[derive(Default)]
struct Recorder {
    /// Unified-command dispatches: ("close", id) / ("promote", id) /
    /// ("new-tab", pane-of-strip).
    dispatched: Vec<(&'static str, u64)>,
    /// Plain left activations recorded through the tab's on_click.
    activated: Vec<u64>,
}

struct TabStrip {
    recorder: Rc<RefCell<Recorder>>,
    /// Tab ids currently rendered, in strip order.
    tabs: Vec<u64>,
    /// The tab whose inline rename field is open (never present here, but
    /// the isolation wrapper mirrors ui.rs's rename-input shape).
    editing: Option<u64>,
}

impl TabStrip {
    fn tab(&self, id: u64) -> gpui::AnyElement {
        let recorder = self.recorder.clone();
        let editing = self.editing == Some(id);
        div()
            .id(("tab", id))
            .px_2()
            .h(px(30.))
            .flex()
            .items_center()
            .child(if editing {
                // Same isolation as ui.rs's inline rename input: left
                // mouse-downs stop propagation entirely.
                div()
                    .w(px(60.))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child("rename-input")
                    .into_any_element()
            } else {
                div()
                    .w(px(60.))
                    .child(format!("tab {id}"))
                    .into_any_element()
            })
            .child(
                // Close slot with ui.rs's isolation: left mouse-down stops
                // propagation, click closes through the unified command.
                div()
                    .id(("close", id))
                    .px_1()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child("×")
                    .on_click({
                        let recorder = recorder.clone();
                        move |_, _, cx| {
                            cx.stop_propagation();
                            recorder.borrow_mut().dispatched.push(("close", id));
                        }
                    }),
            )
            // ui.rs's gesture handlers, same order and gating.
            .on_mouse_down(MouseButton::Middle, {
                let recorder = recorder.clone();
                move |_, _, cx| {
                    cx.stop_propagation();
                    recorder.borrow_mut().dispatched.push(("close", id));
                }
            })
            .on_mouse_down(MouseButton::Left, {
                let recorder = recorder.clone();
                move |event: &gpui::MouseDownEvent, _, cx: &mut gpui::App| {
                    if event.click_count >= 2 {
                        cx.stop_propagation();
                        recorder.borrow_mut().dispatched.push(("promote", id));
                    }
                }
            })
            .on_click({
                let recorder = recorder.clone();
                move |_, _, _cx| {
                    recorder.borrow_mut().activated.push(id);
                }
            })
            .into_any_element()
    }
}

impl Render for TabStrip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let recorder = self.recorder.clone();
        let tabs: Vec<_> = self.tabs.iter().map(|&id| self.tab(id)).collect();
        div().size_full().bg(cx.theme().background).child(
            div()
                .id("tabs")
                .h(px(30.))
                .flex()
                .flex_1()
                .overflow_x_scroll()
                // ui.rs's empty-strip handlers, same gating.
                .on_mouse_down(MouseButton::Left, {
                    let recorder = recorder.clone();
                    move |event: &gpui::MouseDownEvent, _, cx: &mut gpui::App| {
                        if event.click_count >= 2 {
                            cx.stop_propagation();
                            recorder.borrow_mut().dispatched.push(("new-tab", 0));
                        }
                    }
                })
                .on_mouse_down(MouseButton::Middle, {
                    let recorder = recorder.clone();
                    move |_, _, cx| {
                        cx.stop_propagation();
                        recorder.borrow_mut().dispatched.push(("new-tab", 0));
                    }
                })
                .children(tabs),
        )
    }
}

fn strip_window(
    tabs: Vec<u64>,
    editing: Option<u64>,
    cx: &mut TestAppContext,
) -> (gpui::WindowHandle<Root>, Rc<RefCell<Recorder>>) {
    let recorder: Rc<RefCell<Recorder>> = Rc::default();
    let slot = recorder.clone();
    cx.update(|cx| {
        gpui_component::init(cx);
    });
    let window = cx.add_window(|window, cx| {
        let strip = cx.new(|_| TabStrip {
            recorder: slot.clone(),
            tabs,
            editing,
        });
        Root::new(strip, window, cx)
    });
    cx.run_until_parked();
    (window, recorder)
}

fn click(window: &gpui::WindowHandle<Root>, cx: &mut TestAppContext, x: f32, y: f32, count: usize) {
    press(window, cx, x, y, count, MouseButton::Left);
}

fn press(
    window: &gpui::WindowHandle<Root>,
    cx: &mut TestAppContext,
    x: f32,
    y: f32,
    count: usize,
    button: MouseButton,
) {
    let mut vtc = gpui::VisualTestContext::from_window((*window).into(), cx);
    let position = gpui::point(px(x), px(y));
    vtc.simulate_event(gpui::MouseDownEvent {
        position,
        button,
        click_count: count,
        first_mouse: false,
        modifiers: gpui::Modifiers::none(),
    });
    if button == MouseButton::Left {
        vtc.simulate_event(gpui::MouseUpEvent {
            position,
            button,
            click_count: count,
            modifiers: gpui::Modifiers::none(),
        });
    }
    cx.run_until_parked();
}

fn double_click(window: &gpui::WindowHandle<Root>, cx: &mut TestAppContext, x: f32, y: f32) {
    click(window, cx, x, y, 1);
    click(window, cx, x, y, 2);
}

fn dispatched(recorder: &Rc<RefCell<Recorder>>) -> Vec<(String, u64)> {
    recorder
        .borrow()
        .dispatched
        .iter()
        .map(|(kind, id)| (kind.to_string(), *id))
        .collect()
}

#[gpui::test]
fn middle_click_on_a_tab_dispatches_close_for_that_tab(cx: &mut TestAppContext) {
    let (window, recorder) = strip_window(vec![1, 2], None, cx);
    press(&window, cx, 20., 15., 1, MouseButton::Middle);
    assert_eq!(
        dispatched(&recorder),
        vec![("close".to_string(), 1)],
        "middle-click must close exactly the tab under the pointer"
    );
}

#[gpui::test]
fn middle_click_on_another_tab_targets_that_tab(cx: &mut TestAppContext) {
    let (window, recorder) = strip_window(vec![1, 2], None, cx);
    // The second tab sits roughly 100px to the right of the first.
    press(&window, cx, 120., 15., 1, MouseButton::Middle);
    assert_eq!(
        dispatched(&recorder),
        vec![("close".to_string(), 2)],
        "middle-click on an inactive tab must target that tab"
    );
}

#[gpui::test]
fn double_click_on_a_tab_promotes_once(cx: &mut TestAppContext) {
    let (window, recorder) = strip_window(vec![1], None, cx);
    double_click(&window, cx, 20., 15.);
    let events = dispatched(&recorder);
    assert_eq!(
        events,
        vec![("promote".to_string(), 1)],
        "double-click must promote the preview exactly once"
    );
}

#[gpui::test]
fn double_click_never_opens_a_new_tab_from_a_tab(cx: &mut TestAppContext) {
    let (window, recorder) = strip_window(vec![1], None, cx);
    double_click(&window, cx, 20., 15.);
    assert!(
        !dispatched(&recorder)
            .iter()
            .any(|(kind, _)| kind == "new-tab"),
        "tab double-click must not bubble to the strip's New Tab gesture"
    );
}

#[gpui::test]
fn double_click_on_empty_strip_opens_a_new_tab(cx: &mut TestAppContext) {
    let (window, recorder) = strip_window(vec![1], None, cx);
    // Far right of the single tab: empty strip space.
    double_click(&window, cx, 400., 15.);
    assert_eq!(
        dispatched(&recorder),
        vec![("new-tab".to_string(), 0)],
        "double-click on empty strip space must open a New Tab"
    );
}

#[gpui::test]
fn middle_click_on_empty_strip_opens_a_new_tab(cx: &mut TestAppContext) {
    let (window, recorder) = strip_window(vec![1], None, cx);
    press(&window, cx, 400., 15., 1, MouseButton::Middle);
    assert_eq!(
        dispatched(&recorder),
        vec![("new-tab".to_string(), 0)],
        "middle-click on empty strip space must open a New Tab"
    );
}

#[gpui::test]
fn close_button_clicks_never_reach_tab_or_strip_gestures(cx: &mut TestAppContext) {
    let (window, recorder) = strip_window(vec![1], None, cx);
    // The close slot sits at the tab's right edge; double-click it.
    double_click(&window, cx, 78., 15.);
    let events = dispatched(&recorder);
    assert_eq!(
        events,
        vec![("close".to_string(), 1), ("close".to_string(), 1)],
        "each close-slot click must close through the unified command"
    );
    assert!(
        !events.iter().any(|(kind, _)| kind == "promote"),
        "close-slot double-click must not promote the tab"
    );
    assert!(
        !events.iter().any(|(kind, _)| kind == "new-tab"),
        "close-slot double-click must not open a New Tab"
    );
}

#[gpui::test]
fn rename_input_mouse_downs_are_fully_isolated(cx: &mut TestAppContext) {
    let (window, recorder) = strip_window(vec![1], Some(1), cx);
    // The rename input occupies the tab's label area; double-click inside it
    // (text selection) must promote nothing and open no New Tab.
    double_click(&window, cx, 30., 15.);
    assert!(
        dispatched(&recorder).is_empty(),
        "inline-rename double-click must not reach any strip gesture"
    );
}

#[gpui::test]
fn single_click_on_a_tab_activates_without_dispatching(cx: &mut TestAppContext) {
    let (window, recorder) = strip_window(vec![1, 2], None, cx);
    click(&window, cx, 20., 15., 1);
    assert!(
        dispatched(&recorder).is_empty(),
        "a single click must neither close, promote nor open a tab"
    );
    assert_eq!(
        recorder.borrow().activated,
        vec![1],
        "a single click still activates the tab"
    );
}
