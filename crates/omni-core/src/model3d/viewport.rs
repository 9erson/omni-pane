use super::CameraPreset;
use super::Mesh;
use std::f32::consts::{FRAC_PI_2, FRAC_PI_4, PI, TAU};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    yaw: f32,
    pitch: f32,
    offset: [f32; 2],
    scale: f32,
    perspective: bool,
}

impl Camera {
    pub fn new(preset: CameraPreset) -> Self {
        use CameraPreset::*;
        let (yaw, pitch) = match preset {
            Default => (FRAC_PI_4, (1f32 / 3f32.sqrt()).asin()),
            Front => (0., 0.),
            Back => (PI, 0.),
            Left => (-FRAC_PI_2, 0.),
            Right => (FRAC_PI_2, 0.),
            Top => (0., FRAC_PI_2),
            Bottom => (0., -FRAC_PI_2),
        };
        Self {
            yaw,
            pitch,
            offset: [0.; 2],
            scale: 1.,
            perspective: matches!(preset, Default),
        }
    }
    pub fn reset(&mut self, preset: CameraPreset) {
        *self = Self::new(preset);
    }
    pub fn orbit(&mut self, dx: f32, dy: f32) {
        self.yaw = (self.yaw - dx) % TAU;
        self.pitch = (self.pitch + dy).clamp(-FRAC_PI_2, FRAC_PI_2);
        self.perspective = true;
    }
    pub fn pan(&mut self, dx: f32, dy: f32) {
        for (offset, d) in self.offset.iter_mut().zip([dx, dy]) {
            *offset = (*offset + d).clamp(-4., 4.);
        }
    }
    pub fn zoom(&mut self, factor: f32) {
        if factor.is_finite() && factor > 0. {
            self.scale = (self.scale * factor).clamp(0.05, 20.);
        }
    }
    fn rotation(self) -> impl Fn(Point) -> Point {
        let (sy, cy) = self.yaw.sin_cos();
        let (sp, cp) = self.pitch.sin_cos();
        move |[x, y, z]| {
            let (x, z) = (cy * x - sy * z, sy * x + cy * z);
            [x, cp * y - sp * z, sp * y + cp * z]
        }
    }
}
type Point = [f32; 3];
fn edge(a: Point, b: Point, x: f32, y: f32) -> f32 {
    (x - a[0]) * (b[1] - a[1]) - (y - a[1]) * (b[0] - a[0])
}

impl Mesh {
    /// Transparent RGBA. Use reciprocal distance for depth in perspective.
    pub fn render(
        &self,
        camera: Camera,
        double_sided: bool,
        wire: bool,
        size: usize,
    ) -> Result<Vec<u8>, &'static str> {
        if !(1..=1024).contains(&size) {
            return Err("Unsupported viewport size.");
        }
        let mut frame = vec![0; size * size * 4];
        let mut depths = vec![f32::NEG_INFINITY; size * size];
        let mut budget = 32_000_000usize;
        let rotate = camera.rotation();
        for triangle in &self.triangles {
            let view = triangle.map(|p| {
                rotate(std::array::from_fn(|i| {
                    (p[i] - self.center[i]) / self.radius
                }))
            });
            let [a, b, c] = view.map(|[x, y, z]| {
                let depth = if camera.perspective { 3. / (3. - z) } else { z };
                let scale = camera.scale * 0.45 * if camera.perspective { depth } else { 1. };
                [
                    (0.5 + camera.offset[0] + scale * x) * size as f32,
                    (0.5 + camera.offset[1] - scale * y) * size as f32,
                    depth,
                ]
            });
            let area = edge(a, b, c[0], c[1]);
            if area.abs() < 1e-5 || (!double_sided && area < 0.) {
                continue;
            }
            let bounds = |i: usize| {
                let lo = a[i].min(b[i]).min(c[i]) as usize;
                let hi = a[i].max(b[i]).max(c[i]).ceil() as usize;
                lo.min(size)..hi.min(size)
            };
            let xs = bounds(0);
            let ys = bounds(1);
            budget = budget
                .checked_sub(xs.len() * ys.len())
                .ok_or("Too much overlapping geometry. Zoom out or reset the view.")?;
            if xs.is_empty() || ys.is_empty() {
                continue;
            }
            let light = lighting(view, area.signum());
            let width = |a: Point, b: Point| (a[0] - b[0]).hypot(a[1] - b[1]) * 0.95;
            let widths = if wire {
                [width(b, c), width(c, a), width(a, b)]
            } else {
                [0.; 3]
            };
            for y in ys {
                for x in xs.clone() {
                    let (u, v) = (x as f32 + 0.5, y as f32 + 0.5);
                    let p = edge(b, c, u, v);
                    let q = edge(c, a, u, v);
                    let r = edge(a, b, u, v);
                    if p * area < 0. || q * area < 0. || r * area < 0. {
                        continue;
                    }
                    if wire && p.abs() > widths[0] && q.abs() > widths[1] && r.abs() > widths[2] {
                        continue;
                    }
                    let depth = (p * a[2] + q * b[2] + r * c[2]) / area;
                    let index = y * size + x;
                    if depth > depths[index] {
                        depths[index] = depth;
                        frame[index * 4..index * 4 + 4].copy_from_slice(&light);
                    }
                }
            }
        }
        Ok(frame)
    }
}

fn lighting([a, b, c]: [Point; 3], sign: f32) -> [u8; 4] {
    let [x, y, z] = std::array::from_fn(|i| b[i] - a[i]);
    let [u, v, w] = std::array::from_fn(|i| c[i] - a[i]);
    let (nx, ny, nz) = (y * w - z * v, z * u - x * w, x * v - y * u);
    let diffuse = (sign * (-0.4 * nx + 0.6 * ny + 0.69 * nz) / nx.hypot(ny).hypot(nz)).max(0.);
    let l = 0.35 + 0.65 * diffuse;
    [(155. * l) as u8, (200. * l) as u8, (248. * l) as u8, 255]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_clear_drag_and_zoom() {
        let mut camera = Camera::new(CameraPreset::Front);
        camera.orbit(1., 1.);
        camera.pan(0.1, -0.1);
        camera.zoom(2.);
        assert_ne!(camera, Camera::new(CameraPreset::Front));
        camera.reset(CameraPreset::Top);
        assert_eq!(camera, Camera::new(CameraPreset::Top));
        assert!(camera.rotation()([0., 1., 0.])[2] > 0.999);
        assert!(Camera::new(CameraPreset::Right).rotation()([1., 0., 0.])[2] > 0.999);
    }

    #[test]
    fn backfaces_and_wireframe_change_center_coverage() {
        let mesh = Mesh::load("OBJ", b"v -1 -1 0\nv 1 -1 0\nv 0 1 0\nf 1 2 3").unwrap();
        let center = |preset, double, wire| {
            let frame = mesh.render(Camera::new(preset), double, wire, 64).unwrap();
            frame[(32 * 64 + 32) * 4 + 3]
        };
        assert_eq!(center(CameraPreset::Front, false, false), 255);
        assert_eq!(center(CameraPreset::Back, false, false), 0);
        assert_eq!(center(CameraPreset::Back, true, false), 255);
        assert_eq!(center(CameraPreset::Front, false, true), 0);
    }

    #[test]
    fn nearest_triangle_wins_in_either_draw_order() {
        let vertices = "v -1 -1 1\nv 1 -1 1\nv 0 1 1\nv -1 -1 -1\nv 1 -1 0\nv 0 1 0\n";
        let center = |faces: &str| {
            let mesh = Mesh::load("OBJ", format!("{vertices}{faces}").as_bytes()).unwrap();
            let image = mesh
                .render(Camera::new(CameraPreset::Front), false, false, 64)
                .unwrap();
            image[(32 * 64 + 32) * 4]
        };
        assert_ne!(center("f 1 2 3"), center("f 4 5 6"));
        assert_eq!(center("f 1 2 3\nf 4 5 6"), center("f 1 2 3"));
        assert_eq!(center("f 4 5 6\nf 1 2 3"), center("f 1 2 3"));
    }
}
