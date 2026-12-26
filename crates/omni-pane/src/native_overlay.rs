//! Keeps native views (video players and web pages) clear of the pill stack.
//! AppKit draws them above everything GPUI paints, so a view that reaches
//! under the pills would hide a finished job's buttons. Its owner ends it
//! above them instead.

use std::collections::HashMap;

use gpui::{App, Bounds, Global, Pixels, Window, WindowId, px};

/// Space left between a native view and the pills.
const GAP: Pixels = px(8.);

/// Where each window last laid out its pills.
#[derive(Default)]
struct PillStacks(HashMap<WindowId, Bounds<Pixels>>);

impl Global for PillStacks {}

/// Record this frame's pills. Native views are laid out before them, so a
/// change needs one more frame.
pub(crate) fn report_pills(pills: &[Bounds<Pixels>], window: &Window, cx: &mut App) {
    let id = window.window_handle().window_id();
    let stack = pills
        .iter()
        .copied()
        .reduce(|all, pill| all.union(&pill))
        .filter(|all| !all.is_empty());
    if cx
        .try_global::<PillStacks>()
        .and_then(|stacks| stacks.0.get(&id))
        == stack.as_ref()
    {
        return;
    }
    let stacks = &mut cx.default_global::<PillStacks>().0;
    match stack {
        Some(stack) => stacks.insert(id, stack),
        None => stacks.remove(&id),
    };
    window.defer(cx, |window, _| window.refresh());
}

/// The part of `view` that ends above the pills it would cover.
pub(crate) fn clear_of_pills(view: Bounds<Pixels>, window: &Window, cx: &App) -> Bounds<Pixels> {
    cx.try_global::<PillStacks>()
        .and_then(|stacks| stacks.0.get(&window.window_handle().window_id()))
        .map_or(view, |pills| ending_above(view, *pills))
}

fn ending_above(mut view: Bounds<Pixels>, pills: Bounds<Pixels>) -> Bounds<Pixels> {
    if view.intersects(&pills) {
        view.size.height = (pills.top() - GAP - view.top()).max(px(0.));
    }
    view
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, size};

    fn bounds(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    #[test]
    fn a_native_view_ends_above_pills_it_would_cover() {
        let pills = bounds(300., 560., 200., 30.);
        assert_eq!(
            ending_above(bounds(0., 100., 800., 500.), pills),
            bounds(0., 100., 800., 452.)
        );
        // A pane beside the pills keeps its whole height.
        let beside = bounds(0., 100., 250., 500.);
        assert_eq!(ending_above(beside, pills), beside);
        // One that starts under them has no room left.
        assert_eq!(
            ending_above(bounds(0., 558., 800., 42.), pills).size.height,
            px(0.)
        );
    }
}
