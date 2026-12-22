//! Pure minimal-scroll reveal for overflowing tab strips.
//!
//! Whenever a tab becomes active in a pane, the strip scrolls just enough to
//! bring that tab fully into view (Sublime-style minimal scroll): never
//! centering, never moving when the tab is already visible.

/// Compute the horizontal scroll offset that minimally brings a tab fully
/// into view, or `None` when the tab is already fully visible.
///
/// GPUI scroll convention: `offset_x` is `<= 0` (more negative = scrolled
/// further right), `max_offset` is the positive scrollable overflow, and
/// `content_x` is measured from the strip content's left edge. The returned
/// offset is clamped to `[-max_offset, 0]` and only differs from `offset_x`
/// when scrolling is actually needed.
pub fn minimal_reveal_offset(
    content_x: f32,
    tab_width: f32,
    view_width: f32,
    offset_x: f32,
    max_offset: f32,
) -> Option<f32> {
    if view_width <= 0.0 || tab_width <= 0.0 || max_offset <= 0.0 {
        return None;
    }
    let visible_left = -offset_x;
    let visible_right = visible_left + view_width;
    let target = if content_x < visible_left {
        // Offscreen to the left: align the tab's left edge with the
        // viewport's left edge (minimal leftward scroll).
        -content_x
    } else if content_x + tab_width > visible_right {
        // Offscreen to the right: align the tab's right edge with the
        // viewport's right edge (minimal rightward scroll).
        view_width - content_x - tab_width
    } else {
        return None;
    };
    let clamped = target.clamp(-max_offset, 0.0);
    ((clamped - offset_x).abs() > f32::EPSILON).then_some(clamped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visible_tab_needs_no_scroll() {
        // 300px viewport, tab fully inside, no scrolling so far.
        assert_eq!(minimal_reveal_offset(50., 80., 300., 0., 200.), None);
        // Already revealed at the current offset.
        assert_eq!(minimal_reveal_offset(150., 80., 300., -100., 200.), None);
        // Tab exactly filling the viewport.
        assert_eq!(minimal_reveal_offset(100., 300., 300., -100., 200.), None);
    }

    #[test]
    fn offscreen_right_tab_scrolls_minimally() {
        // Tab ends at 380 in a 300px viewport: right edges align (80px scroll).
        assert_eq!(minimal_reveal_offset(300., 80., 300., 0., 200.), Some(-80.));
        // Partially cut off at the right: only the overhang scrolls away.
        assert_eq!(
            minimal_reveal_offset(250., 100., 300., 0., 200.),
            Some(-50.)
        );
    }

    #[test]
    fn offscreen_left_tab_scrolls_minimally() {
        // Scrolled right by 150; tab starts at 100: left edges align.
        assert_eq!(
            minimal_reveal_offset(100., 80., 300., -150., 200.),
            Some(-100.)
        );
        // Partially cut off at the left: only the hidden part scrolls in.
        assert_eq!(
            minimal_reveal_offset(80., 100., 300., -100., 200.),
            Some(-80.)
        );
    }

    #[test]
    fn reveal_target_clamps_to_scroll_bounds() {
        // First tab offscreen left can only scroll back to 0.
        assert_eq!(minimal_reveal_offset(0., 80., 300., -120., 200.), Some(0.));
        // Last tab beyond the max scroll: clamps to -max_offset.
        assert_eq!(
            minimal_reveal_offset(500., 120., 300., 0., 200.),
            Some(-200.)
        );
        // Already at the clamp: no movement.
        assert_eq!(minimal_reveal_offset(500., 120., 300., -200., 200.), None);
    }

    #[test]
    fn degenerate_geometry_never_scrolls() {
        assert_eq!(minimal_reveal_offset(50., 80., 0., 0., 200.), None);
        assert_eq!(minimal_reveal_offset(50., 0., 300., 0., 200.), None);
        assert_eq!(minimal_reveal_offset(50., 80., 300., 0., 0.), None);
        assert_eq!(minimal_reveal_offset(50., 80., 300., 0., -1.), None);
    }
}
