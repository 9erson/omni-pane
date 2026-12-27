use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    rc::Rc,
    time::{Duration, Instant},
};

use super::Workspace;
use gpui::accesskit::Orientation;
use gpui::prelude::{
    FluentBuilder as _, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _,
};
use gpui::{
    AnyElement, AppContext as _, Bounds, Context, DispatchPhase, Div, DragMoveEvent, MouseButton,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, Render, Role, ScrollHandle, Stateful,
    Subscription, Task, Window, canvas, div, point, px,
};
use gpui_component::{ActiveTheme, IconName};
use omni_core::{Id, Layout};

const DRAG_START_THRESHOLD: f64 = 4.0;
pub(super) const TAB_GAP_SETTLE_MS: u64 = 160;

#[derive(Clone)]
struct TabDrag {
    tab: Id,
    source_pane: Id,
    title: String,
    icon: IconName,
    pinned: bool,
    dirty: bool,
}
impl Render for TabDrag {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .h(px(30.))
            .px_2()
            .flex()
            .items_center()
            .gap_2()
            .whitespace_nowrap()
            .text_size(px(13.))
            .text_color(cx.theme().foreground)
            .bg(cx.theme().popover)
            .border_1()
            .border_color(cx.theme().border)
            .rounded_md()
            .shadow_md()
            .opacity(0.88)
            .child(gpui_component::Icon::new(self.icon.clone()).size(px(14.)))
            // #231: ghost parity with the strip — the same (already
            // truncated) display title under the same 180 px pixel cap,
            // with pinned/dirty as separate non-shrinking badge spans so
            // they can never clip away on long titles.
            .children(self.pinned.then(|| {
                div()
                    .flex_shrink_0()
                    .text_color(cx.theme().accent)
                    .child("● ")
            }))
            .child(
                div()
                    .max_w(px(omni_core::tab_title::TAB_TITLE_MAX_W_PX))
                    .truncate()
                    .child(self.title.clone()),
            )
            .children(self.dirty.then(|| div().flex_shrink_0().child(" •")))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DropTarget {
    TabStrip {
        pane: Id,
        insert_idx: usize,
    },
    PaneContent {
        pane: Id,
        split: Option<(bool, bool)>,
    },
}

pub(super) struct DragUiState {
    source_pane: Id,
    hover_target: Option<DropTarget>,
    tab_scrolls: HashMap<Id, ScrollHandle>,
    rendered_gap_slots: HashMap<Id, Option<usize>>,
    pending_press: Rc<Cell<Option<Point<Pixels>>>>,
    auto_scroll: Option<(Id, Point<Pixels>)>,
    auto_scroll_task: Option<Task<()>>,
    settling_pane: Option<(Id, Instant)>,
    // Tab-strip reveal: last-paint geometry per pane so an
    // activated tab can be scrolled minimally into view. `tab_frames`
    // mirrors ui.rs's per-tab paint-time bounds capture; `strip_paint_x`
    // records the scroll offset at the same paint so tab bounds stay
    // convertible into content coordinates.
    strip_viewports: HashMap<Id, Rc<Cell<Bounds<Pixels>>>>,
    strip_paint_x: HashMap<Id, Rc<Cell<Pixels>>>,
    tab_frames: HashMap<Id, Rc<RefCell<Vec<(Id, Rc<Cell<Bounds<Pixels>>>)>>>>,
    revealed_active: HashMap<Id, Id>,
    reveal_scheduled: HashSet<Id>,
    _escape_sub: Option<Subscription>,
}

impl Default for DragUiState {
    fn default() -> Self {
        Self {
            source_pane: 0,
            hover_target: None,
            tab_scrolls: HashMap::new(),
            rendered_gap_slots: HashMap::new(),
            pending_press: Rc::new(Cell::new(None)),
            auto_scroll: None,
            auto_scroll_task: None,
            settling_pane: None,
            strip_viewports: HashMap::new(),
            strip_paint_x: HashMap::new(),
            tab_frames: HashMap::new(),
            revealed_active: HashMap::new(),
            reveal_scheduled: HashSet::new(),
            _escape_sub: None,
        }
    }
}

pub(super) fn reduce_motion() -> bool {
    #[cfg(target_os = "macos")]
    {
        objc2_app_kit::NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// Resolve a cursor point `(px, py)` inside a rectangle `(left, top, width, height)`
/// into a split edge `Some((vertical, before))` when inside the outer 20% of any edge.
/// At corners, the nearest physical edge wins. Returns `None` in the center or outside.
pub(super) fn resolve_split_edge(
    px: f32,
    py: f32,
    left: f32,
    top: f32,
    width: f32,
    height: f32,
) -> Option<(bool, bool)> {
    if width <= 0. || height <= 0. {
        return None;
    }
    let x = px - left;
    let y = py - top;
    if x < 0. || x > width || y < 0. || y > height {
        return None;
    }
    let margin_x = width * 0.2;
    let margin_y = height * 0.2;
    let mut best: Option<(f32, (bool, bool))> = None;
    let mut consider = |dist: f32, edge: (bool, bool)| {
        if best.is_none_or(|(best_dist, _)| dist < best_dist) {
            best = Some((dist, edge));
        }
    };
    if x < margin_x {
        consider(x, (true, true));
    }
    if x > width - margin_x {
        consider(width - x, (true, false));
    }
    if y < margin_y {
        consider(y, (false, true));
    }
    if y > height - margin_y {
        consider(height - y, (false, false));
    }
    best.map(|(_, edge)| edge)
}

/// Compute the insertion index (`0..=midpoints.len()`) from horizontal tab midpoints,
/// keeping pinned tabs before unpinned tabs.
pub(super) fn tab_insertion_index(
    cursor_x: f32,
    midpoints: &[f32],
    pinned_count: usize,
    dragged_pinned: bool,
) -> usize {
    let raw = midpoints.iter().filter(|&&mid| cursor_x >= mid).count();
    omni_core::clamp_tab_insertion_index(raw, midpoints.len(), pinned_count, dragged_pinned)
}

/// Suppress the visual insertion gap when dropping at `insert_idx` in the same pane
/// would leave the dragged tab at its original position.
pub(super) fn effective_gap_index(
    insert_idx: usize,
    same_pane: bool,
    source_idx: Option<usize>,
) -> Option<usize> {
    if same_pane && source_idx.is_some_and(|src| insert_idx == src || insert_idx == src + 1) {
        None
    } else {
        Some(insert_idx)
    }
}

/// Compute a horizontal scroll delta (positive scrolls left, negative scrolls right)
/// when dragging near either edge of an overflowing tab strip.
pub(super) fn tab_strip_auto_scroll(
    cursor_x: f32,
    strip_left: f32,
    strip_width: f32,
    offset_x: f32,
    max_scroll_width: f32,
) -> f32 {
    if strip_width <= 0. || max_scroll_width <= 0. {
        return 0.;
    }
    let rel_x = cursor_x - strip_left;
    if !(0. ..=strip_width).contains(&rel_x) {
        return 0.;
    }
    let edge = (strip_width * 0.15).clamp(16., 36.);
    let max_step = 10.0_f32;
    if rel_x < edge && offset_x < 0. {
        let t = 1.0 - (rel_x / edge).clamp(0., 1.);
        (max_step * (0.35 + 0.65 * t)).min(-offset_x)
    } else if rel_x > strip_width - edge && offset_x > -max_scroll_width {
        let t = 1.0 - ((strip_width - rel_x) / edge).clamp(0., 1.);
        let remaining = offset_x + max_scroll_width;
        -(max_step * (0.35 + 0.65 * t)).min(remaining)
    } else {
        0.
    }
}

#[derive(Clone, Copy, PartialEq)]
enum ResizeTarget {
    Split(Id),
    Sidebar(bool),
}

#[derive(Clone)]
struct ResizeDrag {
    target: ResizeTarget,
    start: Rc<Cell<Point<Pixels>>>,
    value: f32,
}
impl Render for ResizeDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

fn ratio_for(layout: &Layout, target: Id) -> Option<f32> {
    match layout {
        Layout::Leaf(_) => None,
        Layout::Split {
            id,
            ratio,
            first,
            second,
            ..
        } => {
            if *id == target {
                Some(*ratio)
            } else {
                ratio_for(first, target).or_else(|| ratio_for(second, target))
            }
        }
    }
}

fn extent_for(layout: &Layout, target: Id, width: f32, height: f32) -> Option<f32> {
    match layout {
        Layout::Leaf(_) => None,
        Layout::Split {
            id,
            vertical,
            ratio,
            first,
            second,
            ..
        } => {
            if *id == target {
                return Some(if *vertical { width } else { height });
            }
            let (aw, ah, bw, bh) = if *vertical {
                (
                    width * ratio,
                    height,
                    (width * (1. - ratio) - 4.).max(0.),
                    height,
                )
            } else {
                (
                    width,
                    height * ratio,
                    width,
                    (height * (1. - ratio) - 4.).max(0.),
                )
            };
            extent_for(first, target, aw, ah).or_else(|| extent_for(second, target, bw, bh))
        }
    }
}

fn split_geometry(layout: &Layout, target: Id, width: f32, height: f32) -> Option<(bool, f32)> {
    fn orientation(layout: &Layout, target: Id) -> Option<bool> {
        match layout {
            Layout::Leaf(_) => None,
            Layout::Split {
                id,
                vertical,
                first,
                second,
                ..
            } => {
                if *id == target {
                    Some(*vertical)
                } else {
                    orientation(first, target).or_else(|| orientation(second, target))
                }
            }
        }
    }
    Some((
        orientation(layout, target)?,
        extent_for(layout, target, width, height)?,
    ))
}

impl Workspace {
    fn apply_resize(
        &mut self,
        drag: &ResizeDrag,
        position: Point<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        match drag.target {
            ResizeTarget::Split(id) => {
                let size = window.viewport_size();
                let width: f32 = size.width.into();
                let height: f32 = size.height.into();
                let width = width
                    - if self.state.explorer() {
                        self.state.left() + 4.
                    } else {
                        0.
                    }
                    - if self.state.inspector() {
                        self.state.right() + 4.
                    } else {
                        0.
                    };
                if let Some((vertical, extent)) = split_geometry(
                    self.state.layout(),
                    id,
                    width.max(0.),
                    (height - 30.).max(0.),
                ) {
                    if extent > 0. {
                        let delta: f32 = if vertical {
                            position.x - drag.start.get().x
                        } else {
                            position.y - drag.start.get().y
                        }
                        .into();
                        self.state.resize_split(id, drag.value + delta / extent);
                        self.changed(cx);
                    }
                }
            }
            ResizeTarget::Sidebar(left) => {
                let delta: f32 = (position.x - drag.start.get().x).into();
                self.state
                    .set_sidebar_width(left, drag.value + if left { delta } else { -delta });
                self.changed(cx);
            }
        }
    }

    pub(super) fn divider(&self, id: Id, vertical: bool, cx: &mut Context<Self>) -> AnyElement {
        let ratio = ratio_for(self.state.layout(), id).unwrap_or(0.5);
        let start = self.resize_origin.clone();
        let down_start = start.clone();
        let weak = cx.weak_entity();
        let click_weak = weak.clone();
        div()
            .id(("divider", id))
            .role(Role::Splitter)
            .aria_label("Resize Panes")
            .aria_orientation(if vertical {
                Orientation::Vertical
            } else {
                Orientation::Horizontal
            })
            // A 1 px line centred in the 4 px hit area.
            .relative()
            .flex_shrink_0()
            .when(vertical, |d| {
                d.w(px(4.))
                    .h_full()
                    .ml(px(-1.5))
                    .mr(px(-1.5))
                    .cursor_col_resize()
            })
            .when(!vertical, |d| {
                d.h(px(4.))
                    .w_full()
                    .mt(px(-1.5))
                    .mb(px(-1.5))
                    .cursor_row_resize()
            })
            .child(boundary_line(vertical, cx))
            .on_mouse_down(MouseButton::Left, move |event, _, cx| {
                down_start.set(event.position);
                // #216: double-click snaps only this divider to exact 50/50.
                if event.click_count >= 2 {
                    let _ = click_weak.update(cx, |this, cx| {
                        if this.state.reset_split(id) {
                            this.changed(cx);
                        }
                    });
                }
            })
            .on_drag(
                ResizeDrag {
                    target: ResizeTarget::Split(id),
                    start,
                    value: ratio,
                },
                move |drag, _, window, cx| {
                    let position = window.mouse_position();
                    let _ = weak.update(cx, |this, cx| {
                        this.apply_resize(drag, position, window, cx);
                    });
                    cx.new(|_| drag.clone())
                },
            )
            .on_drag_move(cx.listener(
                move |this, event: &DragMoveEvent<ResizeDrag>, window, cx| {
                    let drag = event.drag(cx).clone();
                    if drag.target != ResizeTarget::Split(id) {
                        return;
                    }
                    this.apply_resize(&drag, event.event.position, window, cx);
                },
            ))
            .into_any_element()
    }

    pub(super) fn sidebar_grip(&self, left: bool, cx: &mut Context<Self>) -> AnyElement {
        let value = if left {
            self.state.left()
        } else {
            self.state.right()
        };
        let start = self.resize_origin.clone();
        let down_start = start.clone();
        let weak = cx.weak_entity();
        let click_weak = weak.clone();
        div()
            .id(if left { "left-grip" } else { "right-grip" })
            .role(Role::Splitter)
            .aria_label(if left {
                "Resize Explorer"
            } else {
                "Resize Inspector"
            })
            .aria_orientation(Orientation::Vertical)
            .relative()
            .flex_shrink_0()
            .w(px(4.))
            .h_full()
            .bg(cx.theme().muted)
            .cursor_col_resize()
            .child(boundary_line(true, cx))
            .on_mouse_down(MouseButton::Left, move |event, _, cx| {
                down_start.set(event.position);
                // #216: double-click restores the sidebar's default width.
                if event.click_count >= 2 {
                    let _ = click_weak.update(cx, |this, cx| {
                        this.state.reset_sidebar_width(left);
                        this.changed(cx);
                    });
                }
            })
            .on_drag(
                ResizeDrag {
                    target: ResizeTarget::Sidebar(left),
                    start,
                    value,
                },
                move |drag, _, window, cx| {
                    let position = window.mouse_position();
                    let _ = weak.update(cx, |this, cx| {
                        this.apply_resize(drag, position, window, cx);
                    });
                    cx.new(|_| drag.clone())
                },
            )
            .on_drag_move(cx.listener(
                move |this, event: &DragMoveEvent<ResizeDrag>, window, cx| {
                    let drag = event.drag(cx).clone();
                    if drag.target != ResizeTarget::Sidebar(left) {
                        return;
                    }
                    this.apply_resize(&drag, event.event.position, window, cx);
                },
            ))
            .into_any_element()
    }

    pub(super) fn init_drag(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.weak_entity();
        let window_handle = w.window_handle();
        let sub = cx.intercept_keystrokes(move |event, w, cx| {
            if event.keystroke.key == "escape" && w.window_handle() == window_handle {
                let cancelled = weak
                    .update(cx, |this, cx| {
                        if this.drag_target.is_some() {
                            this.cancel_tab_drag(w, cx);
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false);
                if cancelled {
                    cx.stop_active_drag(w);
                    cx.stop_propagation();
                }
            }
        });
        self.drag_ui.borrow_mut()._escape_sub = Some(sub);
    }

    pub(super) fn sync_drag_frame(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.drag_target.is_some() && !cx.has_active_drag() {
            self.reset_tab_drag_state(w, cx);
        }
        let pane_ids: Vec<Id> = self
            .state
            .layout()
            .panes()
            .into_iter()
            .map(|p| p.id)
            .collect();
        let mut state = self.drag_ui.borrow_mut();
        state.tab_scrolls.retain(|id, _| pane_ids.contains(id));
        state
            .rendered_gap_slots
            .retain(|id, _| pane_ids.contains(id));
        if let Some((_, started)) = state.settling_pane
            && started.elapsed() >= Duration::from_millis(TAB_GAP_SETTLE_MS)
        {
            state.settling_pane = None;
        }
    }

    pub(super) fn drag_threshold_capture(&self, _cx: &Context<Self>) -> AnyElement {
        let pending = self.drag_ui.borrow().pending_press.clone();
        canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                let pending_move = pending.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture
                        && !cx.has_active_drag()
                        && let Some(origin) = pending_move.get()
                    {
                        if event.pressed_button == Some(MouseButton::Left) {
                            if (event.position - origin).magnitude() <= DRAG_START_THRESHOLD {
                                cx.stop_propagation();
                            } else {
                                pending_move.set(None);
                            }
                        } else {
                            pending_move.set(None);
                        }
                    }
                });
                let pending_up = pending;
                window.on_mouse_event(move |_: &MouseUpEvent, phase, _, _| {
                    if phase == DispatchPhase::Capture {
                        pending_up.set(None);
                    }
                });
            },
        )
        .w(px(0.))
        .h(px(0.))
        .into_any_element()
    }

    pub(super) fn tab_scroll_handle(&self, pane: Id, _cx: &Context<Self>) -> ScrollHandle {
        self.drag_ui
            .borrow_mut()
            .tab_scrolls
            .entry(pane)
            .or_default()
            .clone()
    }

    /// The shared paint-capture cells for a pane's strip: viewport bounds and
    /// the scroll offset at the same paint (written by ui.rs's probe canvas).
    pub(super) fn strip_frame_cells(
        &self,
        pane: Id,
        _cx: &Context<Self>,
    ) -> (Rc<Cell<Bounds<Pixels>>>, Rc<Cell<Pixels>>) {
        let mut state = self.drag_ui.borrow_mut();
        let viewport = state.strip_viewports.entry(pane).or_default().clone();
        let paint_x = state.strip_paint_x.entry(pane).or_default().clone();
        (viewport, paint_x)
    }

    /// Publish this render's per-tab paint-capture cells (same Rc the
    /// right-click targeting rule uses) for reveal computations.
    pub(super) fn register_tab_frame(
        &self,
        pane: Id,
        cells: Rc<RefCell<Vec<(Id, Rc<Cell<Bounds<Pixels>>>)>>>,
    ) {
        self.drag_ui.borrow_mut().tab_frames.insert(pane, cells);
    }

    /// Whether `tab` still needs a reveal pass in `pane`'s strip.
    pub(super) fn reveal_pending(&self, pane: Id, tab: Id) -> bool {
        self.drag_ui
            .borrow()
            .revealed_active
            .get(&pane)
            .is_none_or(|&seen| seen != tab)
    }

    pub(super) fn mark_revealed(&self, pane: Id, tab: Id) {
        self.drag_ui.borrow_mut().revealed_active.insert(pane, tab);
    }

    /// Have the next render bring the pane's active tab into view again.
    pub(super) fn forget_revealed(&self, pane: Id) {
        self.drag_ui.borrow_mut().revealed_active.remove(&pane);
    }

    /// The pane's active tab changed places: bring it into view once its new
    /// place is painted. The last paint's bounds are of the old one.
    pub(super) fn forget_tab_frames(&self, pane: Id) {
        self.forget_revealed(pane);
        self.drag_ui.borrow_mut().tab_frames.remove(&pane);
    }

    /// The painted bounds of `tab` and of the strip it is in.
    #[cfg(test)]
    pub(super) fn painted_tab(&self, pane: Id, tab: Id) -> (Bounds<Pixels>, Bounds<Pixels>) {
        let state = self.drag_ui.borrow();
        let frame = state.tab_frames[&pane].borrow();
        let (_, cell) = frame.iter().find(|(id, _)| *id == tab).unwrap();
        (cell.get(), state.strip_viewports[&pane].get())
    }

    pub(super) fn reveal_scheduled(&self, pane: Id) -> bool {
        self.drag_ui.borrow().reveal_scheduled.contains(&pane)
    }

    pub(super) fn set_reveal_scheduled(&self, pane: Id, scheduled: bool) {
        if scheduled {
            self.drag_ui.borrow_mut().reveal_scheduled.insert(pane);
        } else {
            self.drag_ui.borrow_mut().reveal_scheduled.remove(&pane);
        }
    }

    /// Scroll `pane`'s strip minimally so `tab` is fully visible, using the
    /// last paint's geometry. Returns `false` when no geometry for the tab
    /// exists yet (fresh tab: the caller retries after the next paint).
    pub(super) fn apply_tab_reveal(&self, pane: Id, tab: Id, scroll: &ScrollHandle) -> bool {
        let (tab_bounds, viewport, paint_x) = {
            let state = self.drag_ui.borrow();
            match (
                state.tab_frames.get(&pane),
                state.strip_viewports.get(&pane),
                state.strip_paint_x.get(&pane),
            ) {
                (Some(frame), Some(viewport), Some(paint_x)) => {
                    let frame = frame.borrow();
                    (
                        frame
                            .iter()
                            .find(|(id, _)| *id == tab)
                            .map(|(_, cell)| cell.get()),
                        viewport.get(),
                        paint_x.get(),
                    )
                }
                _ => return false,
            }
        };
        let Some(tab_bounds) = tab_bounds else {
            return false;
        };
        // Painted tab bounds are absolute; convert to strip content
        // coordinates with the offset captured at the same paint
        // (painted position = content position + offset).
        let content_x = tab_bounds.origin.x - viewport.origin.x - paint_x;
        let offset = scroll.offset();
        if let Some(new_x) = omni_core::tab_reveal::minimal_reveal_offset(
            content_x.into(),
            tab_bounds.size.width.into(),
            viewport.size.width.into(),
            offset.x.into(),
            scroll.max_offset().x.into(),
        ) {
            scroll.set_offset(point(px(new_x), offset.y));
        }
        true
    }

    pub(super) fn tab_gap_slot(
        &self,
        pane: Id,
        pane_tabs: &[Id],
        _cx: &Context<Self>,
    ) -> Option<usize> {
        let drag_tab = self.drag_target.map(|(tab, _)| tab);
        let mut state = self.drag_ui.borrow_mut();
        let slot = match (drag_tab, state.hover_target) {
            (
                Some(tab),
                Some(DropTarget::TabStrip {
                    pane: p,
                    insert_idx,
                }),
            ) if p == pane => {
                let source_idx = pane_tabs.iter().position(|&t| t == tab);
                effective_gap_index(insert_idx, state.source_pane == pane, source_idx)
            }
            _ => None,
        };
        state.rendered_gap_slots.insert(pane, slot);
        slot
    }

    pub(super) fn settling_pane(&self, pane: Id, _cx: &Context<Self>) -> bool {
        self.drag_ui
            .borrow()
            .settling_pane
            .is_some_and(|(id, started)| {
                id == pane && started.elapsed() < Duration::from_millis(TAB_GAP_SETTLE_MS)
            })
    }

    pub(super) fn pane_drop_preview(
        &self,
        pane: Id,
        _cx: &Context<Self>,
    ) -> Option<Option<(bool, bool)>> {
        self.drag_target?;
        let state = self.drag_ui.borrow();
        match state.hover_target {
            Some(DropTarget::PaneContent { pane: p, split }) if p == pane => {
                if split.is_some() || state.source_pane != pane {
                    Some(split)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn begin_tab_drag(&mut self, tab: Id, source_pane: Id, w: &mut Window, cx: &mut Context<Self>) {
        self.drag_target = Some((tab, None));
        {
            let mut state = self.drag_ui.borrow_mut();
            state.source_pane = source_pane;
            state.hover_target = None;
            state.auto_scroll = None;
            state.auto_scroll_task = None;
            state.pending_press.set(None);
        }
        w.focus(&self.focus, cx);
        self.ensure_visible(w, cx);
        cx.notify();
    }

    fn reset_tab_drag_state(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.drag_target = None;
        {
            let mut state = self.drag_ui.borrow_mut();
            state.source_pane = 0;
            state.hover_target = None;
            state.auto_scroll = None;
            state.auto_scroll_task = None;
            state.rendered_gap_slots.clear();
            state.pending_press.set(None);
        }
        self.ensure_visible(w, cx);
    }

    fn clear_tab_drag(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.reset_tab_drag_state(w, cx);
        cx.notify();
    }

    pub(super) fn cancel_tab_drag(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.clear_tab_drag(w, cx);
        self.focus_current(w, cx);
    }

    fn compute_tab_insert_index(
        &self,
        pane: Id,
        dragged_tab: Id,
        cursor_x: Pixels,
        _cx: &Context<Self>,
    ) -> usize {
        let pane_tabs = &self.state.layout().pane(pane).tabs;
        let pinned_count = pane_tabs
            .iter()
            .filter(|id| self.state.tab(**id).is_some_and(|t| t.pinned))
            .count();
        let dragged_pinned = self.state.tab(dragged_tab).is_some_and(|t| t.pinned);
        let midpoints = {
            let state = self.drag_ui.borrow();
            let Some(scroll) = state.tab_scrolls.get(&pane) else {
                return omni_core::clamp_tab_insertion_index(
                    pane_tabs.len(),
                    pane_tabs.len(),
                    pinned_count,
                    dragged_pinned,
                );
            };
            let gap_slot = state.rendered_gap_slots.get(&pane).copied().flatten();
            let offset_x = scroll.offset().x;
            let mut mids = Vec::with_capacity(pane_tabs.len());
            for ix in 0..scroll.children_count() {
                if gap_slot == Some(ix) {
                    continue;
                }
                if let Some(bounds) = scroll.bounds_for_item(ix) {
                    let mid: f32 = (bounds.center().x + offset_x).into();
                    mids.push(mid);
                }
            }
            mids
        };
        if midpoints.len() == pane_tabs.len() {
            tab_insertion_index(cursor_x.into(), &midpoints, pinned_count, dragged_pinned)
        } else {
            omni_core::clamp_tab_insertion_index(
                pane_tabs.len(),
                pane_tabs.len(),
                pinned_count,
                dragged_pinned,
            )
        }
    }

    fn tick_tab_auto_scroll(&mut self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some((drag_tab, _)) = self.drag_target else {
            return false;
        };
        let next = {
            let mut state = self.drag_ui.borrow_mut();
            let Some((pane, last_pos)) = state.auto_scroll else {
                return false;
            };
            let Some(scroll) = state.tab_scrolls.get(&pane).cloned() else {
                return false;
            };
            let bounds = scroll.bounds();
            let max_w: f32 = scroll.max_offset().x.into();
            let offset_x = scroll.offset().x;
            let cursor = w.mouse_position();
            let pos = if bounds.contains(&cursor) {
                state.auto_scroll = Some((pane, cursor));
                cursor
            } else {
                last_pos
            };
            let step = tab_strip_auto_scroll(
                pos.x.into(),
                bounds.origin.x.into(),
                bounds.size.width.into(),
                offset_x.into(),
                max_w,
            );
            if step == 0. {
                state.auto_scroll = None;
                state.auto_scroll_task = None;
                return false;
            }
            let new_x = (offset_x + px(step)).clamp(-scroll.max_offset().x, px(0.));
            scroll.set_offset(point(new_x, px(0.)));
            Some((pane, pos))
        };
        let Some((pane, pos)) = next else {
            return false;
        };
        let insert_idx = self.compute_tab_insert_index(pane, drag_tab, pos.x, cx);
        self.drag_ui.borrow_mut().hover_target = Some(DropTarget::TabStrip { pane, insert_idx });
        cx.notify();
        true
    }

    pub(super) fn tab_drag(
        &self,
        id: Id,
        source_pane: Id,
        title: String,
        icon: IconName,
        pinned: bool,
        dirty: bool,
        tab: Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pending_press = self.drag_ui.borrow().pending_press.clone();
        let weak = cx.weak_entity();
        tab.on_mouse_down(MouseButton::Left, move |event, _, _| {
            pending_press.set(Some(event.position));
        })
        .on_drag(
            TabDrag {
                tab: id,
                source_pane,
                title,
                icon,
                pinned,
                dirty,
            },
            move |drag, _, window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.begin_tab_drag(drag.tab, drag.source_pane, window, cx);
                });
                cx.new(|_| drag.clone())
            },
        )
        .into_any_element()
    }

    pub(super) fn tab_strip_drop(
        &self,
        pane: Id,
        scroll: ScrollHandle,
        strip: Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        strip
            .track_scroll(&scroll)
            .on_drag_move(
                cx.listener(move |this, event: &DragMoveEvent<TabDrag>, w, cx| {
                    let drag = event.drag(cx).clone();
                    let pos = event.event.position;
                    if !event.bounds.contains(&pos) {
                        let changed = {
                            let mut state = this.drag_ui.borrow_mut();
                            let was_here = matches!(
                                state.hover_target,
                                Some(DropTarget::TabStrip { pane: p, .. }) if p == pane
                            );
                            if was_here {
                                state.hover_target = None;
                            }
                            if state.auto_scroll.is_some_and(|(p, _)| p == pane) {
                                state.auto_scroll = None;
                                state.auto_scroll_task = None;
                            }
                            was_here
                        };
                        if changed {
                            cx.notify();
                        }
                        return;
                    }
                    let scroll_delta = tab_strip_auto_scroll(
                        pos.x.into(),
                        event.bounds.origin.x.into(),
                        event.bounds.size.width.into(),
                        scroll.offset().x.into(),
                        scroll.max_offset().x.into(),
                    );
                    if scroll_delta != 0. {
                        let needs_spawn = {
                            let mut state = this.drag_ui.borrow_mut();
                            state.auto_scroll = Some((pane, pos));
                            state.auto_scroll_task.is_none()
                        };
                        if needs_spawn {
                            let task = cx.spawn_in(w, async move |weak, cx| {
                                loop {
                                    cx.background_executor()
                                        .timer(Duration::from_millis(16))
                                        .await;
                                    let keep_going = weak
                                        .update_in(cx, |this, w, cx| {
                                            this.tick_tab_auto_scroll(w, cx)
                                        })
                                        .unwrap_or(false);
                                    if !keep_going {
                                        break;
                                    }
                                }
                            });
                            let mut state = this.drag_ui.borrow_mut();
                            if state.auto_scroll.is_some() {
                                state.auto_scroll_task = Some(task);
                            }
                        }
                    } else {
                        let mut state = this.drag_ui.borrow_mut();
                        if state.auto_scroll.is_some_and(|(p, _)| p == pane) {
                            state.auto_scroll = None;
                            state.auto_scroll_task = None;
                        }
                    }
                    let insert_idx = this.compute_tab_insert_index(pane, drag.tab, pos.x, cx);
                    let next_target = DropTarget::TabStrip { pane, insert_idx };
                    let changed = {
                        let mut state = this.drag_ui.borrow_mut();
                        let prev = state.hover_target;
                        state.hover_target = Some(next_target);
                        prev != Some(next_target)
                    };
                    if this.drag_target != Some((drag.tab, None)) {
                        this.drag_target = Some((drag.tab, None));
                    }
                    if changed {
                        cx.notify();
                    }
                }),
            )
            .on_drop(cx.listener(move |this, drag: &TabDrag, w, cx| {
                let insert_idx =
                    this.compute_tab_insert_index(pane, drag.tab, w.mouse_position().x, cx);
                let pane_tabs = &this.state.layout().pane(pane).tabs;
                let source_idx = pane_tabs.iter().position(|&t| t == drag.tab);
                let noop = drag.source_pane == pane
                    && source_idx.is_some_and(|src| insert_idx == src || insert_idx == src + 1);
                if !noop {
                    let before = pane_tabs.get(insert_idx).copied();
                    this.state.reorder_tab(drag.tab, pane, before);
                }
                this.promote(drag.tab, cx);
                this.sort_pins();
                this.clear_tab_drag(w, cx);
                this.focus_current(w, cx);
                cx.stop_propagation();
            }))
            .into_any_element()
    }

    pub(super) fn pane_drop(
        &self,
        pane: Id,
        content: Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        content
            .on_drag_move(
                cx.listener(move |this, event: &DragMoveEvent<TabDrag>, _, cx| {
                    let drag = event.drag(cx).clone();
                    let bounds = event.bounds;
                    if !bounds.contains(&event.event.position) {
                        let changed = {
                            let mut state = this.drag_ui.borrow_mut();
                            let was_here = matches!(
                                state.hover_target,
                                Some(DropTarget::PaneContent { pane: p, .. }) if p == pane
                            );
                            if was_here {
                                state.hover_target = None;
                            }
                            was_here
                        };
                        if changed {
                            this.drag_target = Some((drag.tab, None));
                            cx.notify();
                        }
                        return;
                    }
                    let mut edge = resolve_split_edge(
                        event.event.position.x.into(),
                        event.event.position.y.into(),
                        bounds.origin.x.into(),
                        bounds.origin.y.into(),
                        bounds.size.width.into(),
                        bounds.size.height.into(),
                    );
                    if pane == drag.source_pane && this.state.layout().pane(pane).tabs.len() <= 1 {
                        edge = None;
                    }
                    let next_target = DropTarget::PaneContent { pane, split: edge };
                    let changed = {
                        let mut state = this.drag_ui.borrow_mut();
                        state.auto_scroll = None;
                        state.auto_scroll_task = None;
                        let prev = state.hover_target;
                        state.hover_target = Some(next_target);
                        prev != Some(next_target)
                    };
                    if this.drag_target != Some((drag.tab, edge)) {
                        this.drag_target = Some((drag.tab, edge));
                    }
                    if changed {
                        cx.notify();
                    }
                }),
            )
            .on_drop(cx.listener(move |this, drag: &TabDrag, w, cx| {
                let edge = match this.drag_ui.borrow().hover_target {
                    Some(DropTarget::PaneContent { pane: p, split }) if p == pane => split,
                    _ => this.drag_target.and_then(|(_, e)| e),
                };
                if let Some((vertical, before)) = edge {
                    if pane == drag.source_pane && this.state.layout().pane(pane).tabs.len() <= 1 {
                        this.cancel_tab_drag(w, cx);
                        cx.stop_propagation();
                        return;
                    }
                    this.state.focus_pane(pane);
                    this.split(vertical, before, Some(drag.tab), w, cx);
                    let new_pane = this.state.active();
                    this.drag_ui.borrow_mut().settling_pane = Some((new_pane, Instant::now()));
                    this.promote(drag.tab, cx);
                    this.clear_tab_drag(w, cx);
                    cx.stop_propagation();
                    return;
                }
                if pane == drag.source_pane {
                    this.cancel_tab_drag(w, cx);
                    cx.stop_propagation();
                    return;
                }
                this.state.move_tab_to_pane(drag.tab, pane);
                this.promote(drag.tab, cx);
                this.sort_pins();
                this.clear_tab_drag(w, cx);
                this.focus_current(w, cx);
                cx.stop_propagation();
            }))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn nested_split_geometry_uses_its_own_extent() {
        let layout = Layout::Split {
            id: 1,
            vertical: true,
            ratio: 0.4,
            first: Box::new(Layout::single(2, 3)),
            second: Box::new(Layout::Split {
                id: 4,
                vertical: true,
                ratio: 0.5,
                first: Box::new(Layout::single(5, 6)),
                second: Box::new(Layout::single(7, 8)),
            }),
        };
        assert_eq!(split_geometry(&layout, 1, 1000., 800.), Some((true, 1000.)));
        assert_eq!(split_geometry(&layout, 4, 1000., 800.), Some((true, 596.)));
        assert_eq!(split_geometry(&layout, 99, 1000., 800.), None);
    }

    #[::core::prelude::v1::test]
    fn split_edge_resolves_zones_and_nearest_corner() {
        // 1000x500 rect at (100, 50): margins are 200px horizontally, 100px vertically.
        assert_eq!(resolve_split_edge(600., 300., 100., 50., 1000., 500.), None);
        assert_eq!(
            resolve_split_edge(150., 300., 100., 50., 1000., 500.),
            Some((true, true))
        );
        assert_eq!(
            resolve_split_edge(1050., 300., 100., 50., 1000., 500.),
            Some((true, false))
        );
        assert_eq!(
            resolve_split_edge(600., 80., 100., 50., 1000., 500.),
            Some((false, true))
        );
        assert_eq!(
            resolve_split_edge(600., 520., 100., 50., 1000., 500.),
            Some((false, false))
        );

        // Top-left corner: x=10px from left vs y=40px from top -> Left wins.
        assert_eq!(
            resolve_split_edge(110., 90., 100., 50., 1000., 500.),
            Some((true, true))
        );
        // Top-left corner: x=50px from left vs y=15px from top -> Top wins.
        assert_eq!(
            resolve_split_edge(150., 65., 100., 50., 1000., 500.),
            Some((false, true))
        );
        // Bottom-right corner: right=12px vs bottom=30px -> Right wins.
        assert_eq!(
            resolve_split_edge(1088., 520., 100., 50., 1000., 500.),
            Some((true, false))
        );
        // Bottom-right corner: right=45px vs bottom=8px -> Bottom wins.
        assert_eq!(
            resolve_split_edge(1055., 542., 100., 50., 1000., 500.),
            Some((false, false))
        );

        // Outside or degenerate bounds -> None.
        assert_eq!(resolve_split_edge(99., 100., 100., 50., 1000., 500.), None);
        assert_eq!(resolve_split_edge(200., 300., 100., 50., 0., 500.), None);
    }

    #[::core::prelude::v1::test]
    fn tab_insertion_uses_midpoints_and_respects_pins() {
        let mids = [50., 150., 250., 350.]; // 2 pinned, 2 unpinned

        // Unpinned tab across strip: cannot land before pinned tabs (index 2..=4).
        assert_eq!(tab_insertion_index(10., &mids, 2, false), 2);
        assert_eq!(tab_insertion_index(200., &mids, 2, false), 2);
        assert_eq!(tab_insertion_index(260., &mids, 2, false), 3);
        assert_eq!(tab_insertion_index(400., &mids, 2, false), 4);

        // Pinned tab across strip: cannot land after pinned tabs (index 0..=2).
        assert_eq!(tab_insertion_index(10., &mids, 2, true), 0);
        assert_eq!(tab_insertion_index(60., &mids, 2, true), 1);
        assert_eq!(tab_insertion_index(160., &mids, 2, true), 2);
        assert_eq!(tab_insertion_index(400., &mids, 2, true), 2);

        // Suppresses no-op gaps at source_idx and source_idx + 1 in the same pane.
        assert_eq!(effective_gap_index(1, true, Some(1)), None);
        assert_eq!(effective_gap_index(2, true, Some(1)), None);
        assert_eq!(effective_gap_index(0, true, Some(1)), Some(0));
        assert_eq!(effective_gap_index(3, true, Some(1)), Some(3));
        assert_eq!(effective_gap_index(1, false, Some(1)), Some(1));
    }

    #[::core::prelude::v1::test]
    fn tab_strip_auto_scroll_only_when_overflowing_near_edges() {
        assert_eq!(tab_strip_auto_scroll(10., 0., 300., -50., 0.), 0.);
        assert!(tab_strip_auto_scroll(5., 0., 300., -50., 200.) > 0.);
        assert_eq!(tab_strip_auto_scroll(5., 0., 300., 0., 200.), 0.);
        assert!(tab_strip_auto_scroll(295., 0., 300., -50., 200.) < 0.);
        assert_eq!(tab_strip_auto_scroll(295., 0., 300., -200., 200.), 0.);
        assert_eq!(tab_strip_auto_scroll(150., 0., 300., -50., 200.), 0.);
    }
}

/// The 1 px line a divider or grip draws in the middle of its hit area.
fn boundary_line(vertical: bool, cx: &gpui::App) -> gpui::Div {
    let line = gpui::div().absolute().bg(cx.theme().border);
    if vertical {
        line.top_0().bottom_0().left(px(1.5)).w(px(1.))
    } else {
        line.left_0().right_0().top(px(1.5)).h(px(1.))
    }
}

#[cfg(test)]
#[path = "drag_cancel_test.rs"]
mod cancel_test;
