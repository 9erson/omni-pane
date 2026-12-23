//! Pure, GPUI-free selection model shared by the Play and Edit audio modes.

/// Pointer distances below this many pixels are a click (seek), not a sweep.
pub const CLICK_SLOP_PX: f64 = 3.0;
/// Pixels around a selection handle that grab it for dragging.
pub const HANDLE_GRAB_PX: f64 = 6.0;

/// Which end of an active selection a pointer grabbed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handle {
    Start,
    End,
}

/// How a timeline press should be interpreted once the gesture resolves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PressKind {
    /// The press landed on a handle; drag that boundary.
    DragHandle(Handle),
    /// A press away from the handles: a click (`< 3 px`) seeks, a sweep
    /// (`>= 3 px`) creates a new arbitrary range.
    Sweep,
}

/// Frame-aligned selection over an audio timeline, stored in milliseconds so
/// it stays meaningful with and without a decoded `AudioBuffer` (whose
/// timeline may diverge from the file once edited).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AudioSelection {
    start_ms: u64,
    end_ms: u64,
    /// Where the current drag pressed down; the free end follows the pointer.
    anchor_ms: u64,
    active: bool,
}

impl AudioSelection {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn start_ms(&self) -> u64 {
        self.start_ms
    }

    pub fn end_ms(&self) -> u64 {
        self.end_ms
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    /// The selected `[start, end)` window, `None` while empty or degenerate.
    pub fn range_ms(&self) -> Option<(u64, u64)> {
        self.active.then_some((self.start_ms, self.end_ms))
    }

    /// Selection duration in ms; `None` while inactive.
    pub fn duration_ms(&self) -> Option<u64> {
        self.active
            .then_some(self.end_ms.saturating_sub(self.start_ms))
    }

    fn clamp(ms: u64, timeline_ms: u64) -> u64 {
        ms.min(timeline_ms)
    }

    /// Extend/set the selection start (`[` or Shift+Click sets the end).
    /// Activates the selection anchored at `ms` when empty, so a lone `[`
    /// marks A and a following `]` completes the loop range.
    pub fn set_start(&mut self, ms: u64, timeline_ms: u64) {
        let ms = Self::clamp(ms, timeline_ms);
        if self.active {
            self.start_ms = ms;
            self.normalize();
        } else {
            self.active = true;
            self.start_ms = ms;
            self.end_ms = ms;
        }
    }

    /// Extend/set the selection end (`]` or Shift+Click at the playhead).
    pub fn set_end(&mut self, ms: u64, timeline_ms: u64) {
        let ms = Self::clamp(ms, timeline_ms);
        if self.active {
            self.end_ms = ms;
            self.normalize();
        } else {
            self.active = true;
            self.start_ms = ms;
            self.end_ms = ms;
        }
    }

    /// Shift+Click: extend the nearest boundary toward `ms` (or seed the
    /// selection at `ms` when empty), matching text-editor shift-click.
    pub fn extend_to(&mut self, ms: u64, timeline_ms: u64) {
        let ms = Self::clamp(ms, timeline_ms);
        if !self.active {
            self.active = true;
            self.start_ms = ms;
            self.end_ms = ms;
        } else if ms < self.start_ms {
            self.start_ms = ms;
        } else {
            self.end_ms = ms;
        }
        self.normalize();
    }

    /// Begin a drag on one boundary. Dragging Start past End (crossover)
    /// swaps the roles so the dragged edge stays the one under the pointer.
    pub fn drag_handle(&mut self, handle: Handle, ms: u64, timeline_ms: u64) {
        if !self.active {
            self.active = true;
            let ms = Self::clamp(ms, timeline_ms);
            self.start_ms = ms;
            self.end_ms = ms;
            return;
        }
        let ms = Self::clamp(ms, timeline_ms);
        let (a, b) = (self.start_ms, self.end_ms);
        match handle {
            Handle::Start => {
                if ms <= b {
                    self.start_ms = ms;
                } else {
                    // Crossover: the dragged boundary becomes the new End.
                    self.start_ms = b;
                    self.end_ms = ms;
                }
            }
            Handle::End => {
                if ms >= a {
                    self.end_ms = ms;
                } else {
                    self.end_ms = a;
                    self.start_ms = ms;
                }
            }
        }
    }

    /// Begin a pointer sweep at `ms`: an empty selection anchors both ends
    /// there; `extend_sweep` moves the free end as the pointer drags.
    pub fn begin_sweep(&mut self, ms: u64, timeline_ms: u64) {
        let ms = Self::clamp(ms, timeline_ms);
        self.active = true;
        self.start_ms = ms;
        self.end_ms = ms;
        self.anchor_ms = ms;
    }

    /// Extend the in-progress sweep to `ms`: the range always spans the
    /// anchor (the press point) and the pointer, in either drag direction.
    pub fn extend_sweep(&mut self, ms: u64, timeline_ms: u64) {
        if !self.active {
            self.begin_sweep(ms, timeline_ms);
            return;
        }
        let ms = Self::clamp(ms, timeline_ms);
        let anchor = self.anchor_ms;
        (self.start_ms, self.end_ms) = if ms >= anchor {
            (anchor, ms)
        } else {
            (ms, anchor)
        };
    }

    /// Select the entire timeline.
    pub fn select_all(&mut self, timeline_ms: u64) {
        self.active = true;
        self.start_ms = 0;
        self.end_ms = timeline_ms;
    }

    /// Clear the selection.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Keep `start <= end` after any boundary mutation.
    fn normalize(&mut self) {
        if self.start_ms > self.end_ms {
            std::mem::swap(&mut self.start_ms, &mut self.end_ms);
        }
    }

    /// Frame-aligned `[start, end)` for `AudioBuffer` operations.
    pub fn frame_range(&self, frame_count: usize, timeline_ms: u64) -> (usize, usize) {
        if !self.active || frame_count == 0 {
            return (0, 0);
        }
        let span = timeline_ms.max(1) as f32;
        let a = (self.start_ms as f32 / span * frame_count as f32).round() as usize;
        let b = (self.end_ms as f32 / span * frame_count as f32).round() as usize;
        (a.min(frame_count), b.min(frame_count))
    }

    /// Classify a press: within `HANDLE_GRAB_PX` of a handle edge it grabs
    /// that boundary; otherwise it is a sweep/click pending the drag distance.
    pub fn press_kind(
        active: bool,
        pressed_x_px: f64,
        origin_x_px: f64,
        width_px: f64,
        start_ms: u64,
        end_ms: u64,
        timeline_ms: u64,
    ) -> Option<PressKind> {
        if !active {
            return Some(PressKind::Sweep);
        }
        match Self::hit_handle(
            pressed_x_px,
            origin_x_px,
            width_px,
            start_ms,
            end_ms,
            timeline_ms,
        ) {
            Some(handle) => Some(PressKind::DragHandle(handle)),
            None => Some(PressKind::Sweep),
        }
    }

    /// Resolve a sweep press once the gesture ends: moves below
    /// `CLICK_SLOP_PX` are a click (caller seeks; the selection stays),
    /// longer drags committed the swept range.
    pub fn sweep_committed(distance_px: f64) -> bool {
        distance_px >= CLICK_SLOP_PX
    }

    /// Handle hit test in pixel space: which handle edge is within
    /// `HANDLE_GRAB_PX` of the pressed x.
    pub fn hit_handle(
        pressed_x_px: f64,
        origin_x_px: f64,
        width_px: f64,
        start_ms: u64,
        end_ms: u64,
        timeline_ms: u64,
    ) -> Option<Handle> {
        if timeline_ms == 0 || width_px <= 0.0 {
            return None;
        }
        let x = pressed_x_px - origin_x_px;
        let edge_x = |ms: u64| ms as f64 / timeline_ms as f64 * width_px;
        let start_x = edge_x(start_ms);
        let end_x = edge_x(end_ms);
        let nearest = [(Handle::Start, start_x), (Handle::End, end_x)]
            .into_iter()
            .min_by(|a, b| (a.1 - x).abs().total_cmp(&(b.1 - x).abs()));
        nearest
            .filter(|(_, edge)| (edge - x).abs() <= HANDLE_GRAB_PX)
            .map(|(h, _)| h)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bracket_keys_seed_and_complete_a_range() {
        let mut sel = AudioSelection::new();
        assert!(!sel.is_active());
        // `[` at 2s anchors a degenerate point selection.
        sel.set_start(2000, 10_000);
        assert_eq!(sel.range_ms(), Some((2000, 2000)));
        // `]` at 5s completes it.
        sel.set_end(5000, 10_000);
        assert_eq!(sel.range_ms(), Some((2000, 5000)));
        assert_eq!(sel.duration_ms(), Some(3000));
    }

    #[test]
    fn boundary_moves_clamp_to_the_timeline_and_crossover_swaps() {
        let mut sel = AudioSelection::new();
        sel.select_all(10_000);
        sel.set_start(9_000, 10_000);
        assert_eq!(sel.range_ms(), Some((9_000, 10_000)));
        // Setting start beyond end swaps the boundaries.
        sel.set_start(12_000, 10_000);
        assert_eq!(sel.range_ms(), Some((10_000, 10_000)));
        sel.drag_handle(Handle::End, 2_000, 10_000);
        assert_eq!(sel.range_ms(), Some((2_000, 10_000)));
        // Dragging Start past End swaps so the pointer keeps the dragged edge.
        sel.drag_handle(Handle::Start, 500, 10_000);
        assert_eq!(sel.range_ms(), Some((500, 10_000)));
        sel.drag_handle(Handle::Start, 8_000, 10_000);
        assert_eq!(sel.range_ms(), Some((8_000, 10_000)));
        sel.drag_handle(Handle::End, 1_000, 10_000);
        assert_eq!(sel.range_ms(), Some((1_000, 8_000)));
    }

    #[test]
    fn shift_click_extends_the_near_boundary() {
        let mut sel = AudioSelection::new();
        sel.select_all(10_000);
        sel.set_start(2_000, 10_000);
        sel.set_end(4_000, 10_000);
        // Click left of the start grows the range leftward.
        sel.extend_to(1_000, 10_000);
        assert_eq!(sel.range_ms(), Some((1_000, 4_000)));
        // Click inside/right grows the end.
        sel.extend_to(6_000, 10_000);
        assert_eq!(sel.range_ms(), Some((1_000, 6_000)));
        // Click past the timeline clamps.
        sel.extend_to(u64::MAX, 10_000);
        assert_eq!(sel.range_ms(), Some((1_000, 10_000)));
    }

    #[test]
    fn select_all_and_clear_are_exact() {
        let mut sel = AudioSelection::new();
        sel.select_all(7_500);
        assert_eq!(sel.range_ms(), Some((0, 7_500)));
        sel.clear();
        assert_eq!(sel, AudioSelection::new());
        assert_eq!(sel.range_ms(), None);
    }

    #[test]
    fn sweeps_classify_clicks_and_drags_by_the_three_pixel_slop() {
        assert!(AudioSelection::sweep_committed(3.0));
        assert!(AudioSelection::sweep_committed(12.5));
        assert!(!AudioSelection::sweep_committed(2.9));
        // Without an active selection every press sweeps.
        assert_eq!(
            AudioSelection::press_kind(false, 210., 10., 1000., 0, 0, 10_000),
            Some(PressKind::Sweep)
        );
        // With handles present, a press on one grabs it and a press away sweeps.
        assert_eq!(
            AudioSelection::press_kind(true, 10. + 200., 10., 1000., 2_000, 8_000, 10_000),
            Some(PressKind::DragHandle(Handle::Start))
        );
        assert_eq!(
            AudioSelection::press_kind(true, 10. + 500., 10., 1000., 2_000, 8_000, 10_000),
            Some(PressKind::Sweep)
        );
    }

    #[test]
    fn sweep_drags_track_the_pointer_in_both_directions() {
        let mut sel = AudioSelection::new();
        sel.begin_sweep(3_000, 10_000);
        assert_eq!(sel.range_ms(), Some((3_000, 3_000)));
        sel.extend_sweep(6_000, 10_000);
        assert_eq!(sel.range_ms(), Some((3_000, 6_000)));
        sel.extend_sweep(1_500, 10_000);
        assert_eq!(sel.range_ms(), Some((1_500, 3_000)));
        sel.extend_sweep(9_000, 10_000);
        assert_eq!(sel.range_ms(), Some((3_000, 9_000)));
    }

    #[test]
    fn frame_range_aligns_to_buffer_frames() {
        let mut sel = AudioSelection::new();
        sel.select_all(1_000);
        assert_eq!(sel.frame_range(441, 1_000), (0, 441));
        sel.set_start(250, 1_000);
        sel.set_end(750, 1_000);
        assert_eq!(sel.frame_range(441, 1_000), (110, 331));
        sel.clear();
        assert_eq!(sel.frame_range(441, 1_000), (0, 0));
        assert_eq!(sel.frame_range(0, 1_000), (0, 0));
    }

    #[test]
    fn handles_hit_only_within_the_grab_radius() {
        // 10s timeline across 1000px: 1ms = 0.1px; start handle at 2s = x 200.
        let hit = |x: f64| AudioSelection::hit_handle(x, 10.0, 1000.0, 2_000, 8_000, 10_000);
        assert_eq!(hit(10.0 + 200.0 - 6.0), Some(Handle::Start));
        assert_eq!(hit(10.0 + 200.0 + 5.0), Some(Handle::Start));
        assert_eq!(hit(10.0 + 800.0), Some(Handle::End));
        assert_eq!(hit(10.0 + 500.0), None);
        // Degenerate timelines never report handles.
        assert_eq!(AudioSelection::hit_handle(5., 0., 0., 0, 0, 0), None);
    }
}
