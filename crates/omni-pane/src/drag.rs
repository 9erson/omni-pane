use super::*;
use std::{cell::Cell, rc::Rc};

#[derive(Clone)]
struct TabDrag(Id, Cell<Option<(bool, bool)>>);
impl Render for TabDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().child("Moving tab")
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
                    - if self.state.explorer {
                        self.state.left + 4.
                    } else {
                        0.
                    }
                    - if self.state.inspector {
                        self.state.right + 4.
                    } else {
                        0.
                    };
                if let Some((vertical, extent)) = split_geometry(
                    &self.state.layout,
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
                        self.state.layout.resize(id, drag.value + delta / extent);
                        self.changed(cx);
                    }
                }
            }
            ResizeTarget::Sidebar(left) => {
                let delta: f32 = (position.x - drag.start.get().x).into();
                let value = (drag.value + if left { delta } else { -delta }).clamp(120., 600.);
                if left {
                    self.state.left = value;
                } else {
                    self.state.right = value;
                }
                self.changed(cx);
            }
        }
    }

    pub(super) fn divider(&self, id: Id, vertical: bool, cx: &mut Context<Self>) -> AnyElement {
        let ratio = ratio_for(&self.state.layout, id).unwrap_or(0.5);
        let start = self.resize_origin.clone();
        let down_start = start.clone();
        let weak = cx.weak_entity();
        div()
            .id(("divider", id))
            .bg(cx.theme().border)
            .when(vertical, |d| d.w(px(4.)).h_full().cursor_col_resize())
            .when(!vertical, |d| d.h(px(4.)).w_full().cursor_row_resize())
            .on_mouse_down(MouseButton::Left, move |event, _, _| {
                down_start.set(event.position)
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
            self.state.left
        } else {
            self.state.right
        };
        let start = self.resize_origin.clone();
        let down_start = start.clone();
        let weak = cx.weak_entity();
        div()
            .id(if left { "left-grip" } else { "right-grip" })
            .w(px(4.))
            .h_full()
            .bg(cx.theme().border)
            .cursor_col_resize()
            .on_mouse_down(MouseButton::Left, move |event, _, _| {
                down_start.set(event.position)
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

    pub(super) fn tab_drag(
        &self,
        id: Id,
        tab: Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        tab.on_drag(TabDrag(id, Cell::new(None)), |drag, _, _, cx| {
            cx.new(|_| drag.clone())
        })
        .on_drop(cx.listener(move |this, drag: &TabDrag, w, cx| {
            if let Some(pane) = this
                .state
                .layout
                .panes()
                .iter()
                .find(|p| p.tabs.contains(&id))
                .map(|p| p.id)
            {
                this.state.layout.move_tab(drag.0, pane, Some(id));
                this.state.active = pane;
                this.sort_pins();
                this.focus_current(w, cx);
            }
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
                cx.listener(move |_, event: &DragMoveEvent<TabDrag>, _, cx| {
                    let drag = event.drag(cx);
                    let bounds = event.bounds;
                    if bounds.contains(&event.event.position) {
                        let x: f32 = (event.event.position.x - bounds.origin.x).into();
                        let y: f32 = (event.event.position.y - bounds.origin.y).into();
                        let width: f32 = bounds.size.width.into();
                        let height: f32 = bounds.size.height.into();
                        let edge = if x < width * 0.2 {
                            Some((true, true))
                        } else if x > width * 0.8 {
                            Some((true, false))
                        } else if y < height * 0.2 {
                            Some((false, true))
                        } else if y > height * 0.8 {
                            Some((false, false))
                        } else {
                            None
                        };
                        drag.1.set(edge);
                    }
                }),
            )
            .on_drop(cx.listener(move |this, drag: &TabDrag, w, cx| {
                if let Some((vertical, before)) = drag.1.get() {
                    this.state.active = pane;
                    this.split(vertical, before, Some(drag.0), w, cx);
                    cx.stop_propagation();
                    return;
                }
                this.state.layout.move_tab(drag.0, pane, None);
                this.state.active = pane;
                this.sort_pins();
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
}
