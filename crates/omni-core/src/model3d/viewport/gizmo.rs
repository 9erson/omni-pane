//! #458 pivot manipulator: three world-axis handles at the orbit pivot.
//! Dragging a handle moves the pivot along that axis while the model stays
//! put on screen.
use super::{Camera, Point};

/// Handle reach in normalized view units at 100% zoom.
const REACH: f32 = 0.45;
const GRAB: f32 = 14.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GizmoAxis {
    X,
    Y,
    Z,
}

impl GizmoAxis {
    const ALL: [Self; 3] = [Self::X, Self::Y, Self::Z];
    fn color(self) -> [u8; 4] {
        match self {
            Self::X => [230, 70, 70, 255],
            Self::Y => [70, 190, 90, 255],
            Self::Z => [70, 120, 240, 255],
        }
    }
}

impl Camera {
    /// Frame positions of the pivot and one handle tip.
    fn gizmo_segment(
        self,
        axis: GizmoAxis,
        center: Point,
        radius: f32,
        size: f32,
    ) -> Option<([f32; 2], [f32; 2])> {
        let pivot: Point = std::array::from_fn(|i| center[i] + radius * self.target[i]);
        let mut tip = pivot;
        tip[axis as usize] += radius * REACH / self.scale;
        let at = |p| {
            self.screen(self.to_view(center, radius)(p), size)
                .map(|[x, y, _]| [x, y])
        };
        Some((at(pivot)?, at(tip)?))
    }

    /// The handle tip under a frame pixel.
    pub fn gizmo_hit(
        &self,
        center: [f32; 3],
        radius: f32,
        size: f32,
        px: f32,
        py: f32,
    ) -> Option<GizmoAxis> {
        GizmoAxis::ALL
            .into_iter()
            .filter_map(|axis| {
                let (origin, tip) = self.gizmo_segment(axis, center, radius, size)?;
                // A handle pointing at the camera cannot be dragged.
                let length = (tip[0] - origin[0]).hypot(tip[1] - origin[1]);
                let miss = (tip[0] - px).hypot(tip[1] - py);
                (length >= GRAB && miss <= GRAB).then_some((axis, miss))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(axis, _)| axis)
    }

    /// Slide the pivot along `axis` by a frame-pixel drag.
    pub fn gizmo_drag(
        &mut self,
        axis: GizmoAxis,
        center: [f32; 3],
        radius: f32,
        size: f32,
        dx: f32,
        dy: f32,
    ) {
        let Some((origin, tip)) = self.gizmo_segment(axis, center, radius, size) else {
            return;
        };
        let along = [tip[0] - origin[0], tip[1] - origin[1]];
        let length = along[0] * along[0] + along[1] * along[1];
        if length < GRAB * GRAB {
            return;
        }
        let step = (dx * along[0] + dy * along[1]) / length * REACH / self.scale;
        let mut moved: Point = std::array::from_fn(|i| center[i] + radius * self.target[i]);
        moved[axis as usize] += radius * step;
        let after = self.screen(self.to_view(center, radius)(moved), size);
        self.set_target(moved, center, radius);
        if let Some([x, y, _]) = after {
            self.pan((x - origin[0]) / size, (y - origin[1]) / size);
        }
    }

    /// Draw the handles over a finished RGBA frame.
    pub fn draw_gizmo(&self, frame: &mut [u8], size: usize, center: [f32; 3], radius: f32) {
        let mut dot = |x: f32, y: f32, r: isize, color: [u8; 4]| {
            for dy in -r..=r {
                for dx in -r..=r {
                    let (x, y) = (x as isize + dx, y as isize + dy);
                    let inside = x >= 0 && y >= 0 && x < size as isize && y < size as isize;
                    if inside && dx * dx + dy * dy <= r * r {
                        let i = (y as usize * size + x as usize) * 4;
                        frame[i..i + 4].copy_from_slice(&color);
                    }
                }
            }
        };
        for axis in GizmoAxis::ALL {
            let Some((a, b)) = self.gizmo_segment(axis, center, radius, size as f32) else {
                continue;
            };
            let steps = (b[0] - a[0]).hypot(b[1] - a[1]).clamp(1., 4096.) as usize;
            for k in 0..=steps {
                let t = k as f32 / steps as f32;
                let (x, y) = (a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t);
                dot(x, y, 1, axis.color());
            }
            dot(b[0], b[1], 6, axis.color());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model3d::CameraPreset;

    #[test]
    fn dragging_a_handle_moves_the_pivot_along_that_axis_only() {
        let mut camera = Camera::new(CameraPreset::Front);
        let (center, radius, size) = ([1., 2., 3.], 2., 640.);
        let (origin, tip) = camera
            .gizmo_segment(GizmoAxis::X, center, radius, size)
            .unwrap();
        assert_eq!(
            camera.gizmo_hit(center, radius, size, tip[0], tip[1]),
            Some(GizmoAxis::X)
        );
        assert_eq!(camera.gizmo_hit(center, radius, size, 5., 5.), None);
        // Seen from the front, Z points at the camera and cannot be grabbed.
        assert_eq!(
            camera.gizmo_hit(center, radius, size, origin[0], origin[1]),
            None
        );
        camera.gizmo_drag(GizmoAxis::X, center, radius, size, tip[0] - origin[0], 9.);
        let target = camera.target();
        assert!((target[0] - REACH).abs() < 1e-4, "{target:?}");
        assert_eq!(&target[1..], [0., 0.]);
        let (moved, _) = camera
            .gizmo_segment(GizmoAxis::X, center, radius, size)
            .unwrap();
        assert!((moved[0] - tip[0]).abs() < 0.5 && (moved[1] - origin[1]).abs() < 0.5);
        let mut frame = vec![0; 640 * 640 * 4];
        camera.draw_gizmo(&mut frame, 640, center, radius);
        assert!(frame.chunks(4).any(|p| p == GizmoAxis::X.color()));
    }
}
