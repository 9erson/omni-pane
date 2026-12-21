//! Pure empty-space marquee geometry for directory tabs (#328). GPUI-free:
//! the directory-tab view supplies viewport y coordinates, the scroll top
//! and the row geometry; this module answers which rows the marquee covers
//! and whether a press has moved far enough to count as a drag.

/// Distance in px a press must travel (euclidean) before an empty-space
/// marquee activates — below it, the release is a plain click that clears
/// the selection instead.
pub const MARQUEE_DRAG_THRESHOLD_PX: f32 = 3.0;

/// Whether a press moved from `(x0, y0)` to `(x, y)` far enough to count
/// as a marquee drag rather than a click.
pub fn marquee_drag_started(dx: f32, dy: f32) -> bool {
    (dx * dx + dy * dy).sqrt() >= MARQUEE_DRAG_THRESHOLD_PX
}

/// The half-open row index range a marquee from viewport y `start_y` to
/// `current_y` covers. `scroll_top` is the content-space y of the viewport
/// top; rows are `row_height` px tall and partial overlaps count. Indices
/// clamp to `0..row_count`; the range is empty when nothing intersects.
pub fn marquee_row_range(
    start_y: f32,
    current_y: f32,
    scroll_top: f32,
    row_height: f32,
    row_count: usize,
) -> std::ops::Range<usize> {
    if row_count == 0 || row_height <= 0.0 {
        return 0..0;
    }
    let lo = start_y.min(current_y) + scroll_top;
    let hi = start_y.max(current_y) + scroll_top;
    let first = ((lo / row_height).floor() as i64).clamp(0, row_count as i64 - 1) as usize;
    let last = ((hi / row_height).floor() as i64).clamp(0, row_count as i64 - 1) as usize;
    if lo > (row_count as f32) * row_height || hi < 0.0 {
        return 0..0;
    }
    if first > last { 0..0 } else { first..last + 1 }
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: f32 = 24.0;

    #[test]
    fn downward_drag_selects_the_covered_rows() {
        // Viewport ys 10..60 with no scroll cover rows 0..=2.
        assert_eq!(marquee_row_range(10.0, 60.0, 0.0, H, 5), 0..3);
    }

    #[test]
    fn upward_drag_mirrors_the_downward_range() {
        assert_eq!(marquee_row_range(60.0, 10.0, 0.0, H, 5), 0..3);
    }

    #[test]
    fn scroll_offset_shifts_both_endpoints_into_content_space() {
        // Same drag with the list scrolled two rows down (48px).
        assert_eq!(marquee_row_range(10.0, 60.0, 48.0, H, 8), 2..5);
    }

    #[test]
    fn partial_overlap_at_the_edges_counts() {
        // 1px into row 1's band selects it.
        assert_eq!(marquee_row_range(H + 1.0, H + 2.0, 0.0, H, 5), 1..2);
    }

    #[test]
    fn out_of_bounds_drag_clamps_to_the_listing() {
        // Dragging far past the last row stops at row 4 of 5.
        assert_eq!(marquee_row_range(24.0, 900.0, 0.0, H, 5), 1..5);
        // Dragging above the list clamps to the first row.
        assert_eq!(marquee_row_range(-40.0, 12.0, 0.0, H, 5), 0..1);
        // Entirely past the end selects nothing.
        assert_eq!(marquee_row_range(200.0, 300.0, 0.0, H, 5), 0..0);
        // Entirely above selects nothing.
        assert_eq!(marquee_row_range(-90.0, -60.0, 0.0, H, 5), 0..0);
    }

    #[test]
    fn empty_list_and_degenerate_geometry_select_nothing() {
        assert_eq!(marquee_row_range(0.0, 40.0, 0.0, H, 0), 0..0);
        assert_eq!(marquee_row_range(0.0, 40.0, 0.0, 0.0, 5), 0..0);
    }

    #[test]
    fn threshold_distinguishes_clicks_from_drags() {
        // Purely vertical and purely horizontal movement both count.
        assert!(marquee_drag_started(0.0, 3.0));
        assert!(marquee_drag_started(3.0, 0.0));
        assert!(!marquee_drag_started(0.0, 2.9));
        assert!(!marquee_drag_started(2.0, 2.0));
    }
}
