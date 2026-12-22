//! Windowed tab-strip reveal tests: whenever a tab becomes active in a pane
//! the strip scrolls just enough (Sublime-style minimal scroll) to bring it
//! fully into view, and never moves for a tab that is already visible.
//!
//! Seam: real GPUI render/paint over a replica of ui.rs's tab strip — the
//! same paint-time bounds capture (#288) and viewport probe feeding the same
//! pure reveal seam (`omni_core::tab_reveal::minimal_reveal_offset`) the
//! workspace's reveal pass applies at activation time (click, ⌃N jump,
//! ⌘⇧T, palette, preview replacement, session restore). Catches geometry
//! and offset-convention regressions; drag-and-drop reordering is untouched.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gpui::{
    AppContext, Bounds, Context, IntoElement, ParentElement, Pixels, Render, ScrollHandle, Styled,
    TestAppContext, Window, canvas, div, point, prelude::*, px,
};
use gpui_component::{ActiveTheme, Root};

/// Fixed tab width in the replica, keeping expected offsets deterministic.
const TAB_W: f32 = 100.;
/// Fixed strip viewport width: fits three 100px tabs.
const VIEW_W: f32 = 300.;
const TAB_H: f32 = 30.;

struct RevealStrip {
    active: u64,
    tabs: Vec<u64>,
    scroll: ScrollHandle,
    /// Paint-time viewport bounds (ui.rs's probe canvas).
    viewport: Rc<Cell<Bounds<Pixels>>>,
    /// Scroll offset captured at the same paint (ui.rs's probe canvas).
    paint_x: Rc<Cell<Pixels>>,
    /// Per-tab paint-time bounds (ui.rs's #288 capture).
    frame: Rc<RefCell<Vec<(u64, Rc<Cell<Bounds<Pixels>>>)>>>,
    /// The tab last ensured revealed (ui.rs's revealed_active).
    revealed: Option<u64>,
}

impl RevealStrip {
    /// The same seam as `Workspace::apply_tab_reveal`: convert the last
    /// paint's tab bounds into content coordinates and scroll minimally.
    fn reveal_active(&mut self) -> bool {
        let tab_bounds = {
            let frame = self.frame.borrow();
            frame
                .iter()
                .find(|(id, _)| *id == self.active)
                .map(|(_, cell)| cell.get())
        };
        let Some(tab_bounds) = tab_bounds else {
            return false;
        };
        let viewport = self.viewport.get();
        let content_x = tab_bounds.origin.x - viewport.origin.x - self.paint_x.get();
        let offset = self.scroll.offset();
        if let Some(new_x) = omni_core::tab_reveal::minimal_reveal_offset(
            content_x.into(),
            tab_bounds.size.width.into(),
            viewport.size.width.into(),
            offset.x.into(),
            self.scroll.max_offset().width.into(),
        ) {
            self.scroll.set_offset(point(px(new_x), offset.y));
        }
        true
    }
}

impl Render for RevealStrip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.revealed != Some(self.active) && self.reveal_active() {
            self.revealed = Some(self.active);
        }
        let viewport = self.viewport.clone();
        let paint_x = self.paint_x.clone();
        let probe_scroll = self.scroll.clone();
        let probe = canvas(
            move |_, _, _| {},
            move |bounds, _, _, _| {
                viewport.set(bounds);
                paint_x.set(probe_scroll.offset().x);
            },
        );
        let frame = self.frame.clone();
        // Fresh capture cells each frame, mirroring ui.rs's per-render
        // tab_rect_cells: the paint fills them, the next render's reveal
        // pass reads them.
        frame.borrow_mut().clear();
        let tabs: Vec<_> = self
            .tabs
            .iter()
            .map(|&id| {
                let tab_bounds: Rc<Cell<Bounds<Pixels>>> = Rc::new(Cell::new(Bounds::default()));
                frame.borrow_mut().push((id, tab_bounds.clone()));
                let capture = {
                    let tab_bounds = tab_bounds.clone();
                    canvas(move |bounds, _, _| tab_bounds.set(bounds), |_, _, _, _| {})
                };
                div()
                    .id(("tab", id))
                    .w(px(TAB_W))
                    .h(px(TAB_H))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(capture.absolute().inset_0())
                    .child(format!("tab-{id}"))
                    .into_any_element()
            })
            .collect();
        div().size_full().bg(cx.theme().background).child(
            div()
                .relative()
                .w(px(VIEW_W))
                .h(px(TAB_H))
                .overflow_hidden()
                .child(probe.absolute().inset_0())
                .child(
                    div()
                        .id("tabs")
                        .h(px(TAB_H))
                        .flex()
                        .overflow_x_scroll()
                        .track_scroll(&self.scroll)
                        .children(tabs),
                ),
        )
    }
}

fn reveal_window(
    tabs: u64,
    cx: &mut TestAppContext,
) -> (
    gpui::WindowHandle<Root>,
    Rc<RefCell<Option<gpui::Entity<RevealStrip>>>>,
) {
    let slot: Rc<RefCell<Option<gpui::Entity<RevealStrip>>>> = Rc::default();
    let slot_for_window = slot.clone();
    cx.update(|cx| {
        gpui_component::init(cx);
    });
    let window = cx.add_window(|window, cx| {
        let strip = cx.new(|_| RevealStrip {
            active: 1,
            tabs: (1..=tabs).collect(),
            scroll: ScrollHandle::default(),
            viewport: Rc::default(),
            paint_x: Rc::default(),
            frame: Rc::default(),
            revealed: None,
        });
        *slot_for_window.borrow_mut() = Some(strip.clone());
        Root::new(strip, window, cx)
    });
    cx.run_until_parked();
    (window, slot)
}

/// Activate a tab the way the workspace's non-click paths do (⌃N jump,
/// palette, preview replacement): state change plus notify, through the
/// replica's reveal pass on the next render.
fn activate(
    window: &gpui::WindowHandle<Root>,
    slot: &Rc<RefCell<Option<gpui::Entity<RevealStrip>>>>,
    cx: &mut TestAppContext,
    tab: u64,
) {
    window
        .update(cx, |_, window, cx| {
            let entity = slot.borrow().clone().expect("replica captured");
            entity.update(cx, |strip, cx| {
                strip.active = tab;
                cx.notify();
            });
            window.refresh();
        })
        .unwrap();
    cx.run_until_parked();
}

fn offset(slot: &Rc<RefCell<Option<gpui::Entity<RevealStrip>>>>, cx: &mut TestAppContext) -> f32 {
    cx.update(|cx| {
        let offset = slot
            .borrow()
            .clone()
            .expect("replica captured")
            .read(cx)
            .scroll
            .offset()
            .x;
        f32::from(offset)
    })
}

#[gpui::test]
fn activating_an_offscreen_right_tab_scrolls_it_fully_into_view(cx: &mut TestAppContext) {
    // Eight 100px tabs in a 300px viewport: tab 8 spans content 700..800.
    let (window, slot) = reveal_window(8, cx);
    assert_eq!(offset(&slot, cx), 0., "initial strip sits at offset zero");
    activate(&window, &slot, cx, 8);
    // Minimal scroll: the tab's right edge aligns with the viewport's right
    // edge (300 - 800 = -500), not centered.
    assert_eq!(offset(&slot, cx), -500., "offscreen tab revealed minimally");
}

#[gpui::test]
fn activating_an_offscreen_left_tab_scrolls_back_minimally(cx: &mut TestAppContext) {
    let (window, slot) = reveal_window(8, cx);
    activate(&window, &slot, cx, 8);
    assert_eq!(offset(&slot, cx), -500.);
    activate(&window, &slot, cx, 1);
    // Tab 1 spans content 0..100; it is offscreen left at -500, and the
    // minimal reveal aligns its left edge with the viewport (offset 0).
    assert_eq!(
        offset(&slot, cx),
        0.,
        "offscreen-left tab revealed minimally"
    );
}

#[gpui::test]
fn activating_a_visible_tab_leaves_the_strip_in_place(cx: &mut TestAppContext) {
    let (window, slot) = reveal_window(8, cx);
    activate(&window, &slot, cx, 3);
    // Tab 3 spans content 200..300: fully visible at offset 0.
    assert_eq!(offset(&slot, cx), 0., "visible tab must not scroll");
    activate(&window, &slot, cx, 2);
    assert_eq!(offset(&slot, cx), 0., "still-visible tab must not scroll");
}

#[gpui::test]
fn partially_visible_tabs_reveal_only_the_overhang(cx: &mut TestAppContext) {
    let (window, slot) = reveal_window(8, cx);
    // Tab 4 spans content 300..400: 100px hidden at the right.
    activate(&window, &slot, cx, 4);
    assert_eq!(offset(&slot, cx), -100.);
    // Tab 2 spans content 100..200, now fully visible: no further scroll.
    activate(&window, &slot, cx, 2);
    assert_eq!(offset(&slot, cx), -100.);
}
