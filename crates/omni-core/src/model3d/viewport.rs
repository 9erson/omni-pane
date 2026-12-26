use super::{CameraPreset, Mesh};
mod gizmo;
mod scenekit;
pub use gizmo::GizmoAxis;
pub use scenekit::render_scenekit;
use std::f32::consts::{FRAC_PI_2, FRAC_PI_4, PI, TAU};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    yaw: f32,
    pitch: f32,
    offset: [f32; 2],
    scale: f32,
    perspective: bool,
    /// #458 orbit target: the orbit pivot's offset from the scene center,
    /// in bounding-radius units. Zero orbits the pivot itself (the
    /// bounding-box center); a probe pick re-aims orbiting at the picked
    /// surface point.
    target: [f32; 3],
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
            target: [0.; 3],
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
    /// The current orbit pivot in normalized units (zero is the scene
    /// center). Callers scale by the mesh radius to get world coordinates.
    pub fn target(&self) -> [f32; 3] {
        self.target
    }
    /// #458: orbit about a picked world point instead of the pivot.
    pub fn set_target(&mut self, world: [f32; 3], center: [f32; 3], radius: f32) {
        if !radius.is_normal() {
            return;
        }
        self.target = std::array::from_fn(|i| ((world[i] - center[i]) / radius).clamp(-8., 8.));
    }
    /// #458: frame a world point — the orbit pivot moves to it and any pan
    /// offset clears, so the point lands at the viewport center.
    pub fn focus(&mut self, world: [f32; 3], center: [f32; 3], radius: f32) {
        self.set_target(world, center, radius);
        self.offset = [0.; 2];
    }
    /// View axes (right, up, toward the viewer) in scene space.
    pub(super) fn axes(self) -> [Point; 3] {
        let unrotate = self.unrotation();
        [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]].map(unrotate)
    }
    /// Zoom, pan in frame fractions, and whether the lens is perspective.
    pub(super) fn lens(self) -> (f32, [f32; 2], bool) {
        (self.scale, self.offset, self.perspective)
    }
    fn rotation(self) -> impl Fn(Point) -> Point {
        let (sy, cy) = self.yaw.sin_cos();
        let (sp, cp) = self.pitch.sin_cos();
        move |[x, y, z]| {
            let (x, z) = (cy * x - sy * z, sy * x + cy * z);
            [x, cp * y - sp * z, sp * y + cp * z]
        }
    }
    /// Inverse of [`Camera::rotation`]: view space back to scene space.
    fn unrotation(self) -> impl Fn(Point) -> Point {
        let (sy, cy) = self.yaw.sin_cos();
        let (sp, cp) = self.pitch.sin_cos();
        move |[x, y, z]| {
            let y2 = cp * y + sp * z;
            let z1 = -sp * y + cp * z;
            let x2 = cy * x + sy * z1;
            let z2 = -sy * x + cy * z1;
            [x2, y2, z2]
        }
    }
    /// World points to view space: pivot-relative, radius-normalized,
    /// rotated. The trigonometry is done once, not per point.
    fn to_view(self, center: Point, radius: f32) -> impl Fn(Point) -> Point {
        let rotate = self.rotation();
        move |p| {
            rotate(std::array::from_fn(|i| {
                (p[i] - center[i]) / radius - self.target[i]
            }))
        }
    }
    /// View space to frame pixels plus a depth where larger is nearer.
    fn screen(self, v: Point, size: f32) -> Option<[f32; 3]> {
        let depth = if self.perspective {
            let denom = 3. - v[2];
            if !denom.is_finite() || denom < NEAR_DENOM {
                return None;
            }
            3. / denom
        } else {
            v[2]
        };
        let scale = self.scale * 0.45 * if self.perspective { depth } else { 1. };
        let sx = (0.5 + self.offset[0] + scale * v[0]) * size;
        let sy = (0.5 + self.offset[1] - scale * v[1]) * size;
        (sx.is_finite() && sy.is_finite() && depth.is_finite()).then_some([sx, sy, depth])
    }
    /// #458 surface probe: the ray through a frame pixel, exactly inverting
    /// the projection in [`render_scene`] (pan, zoom and the orbit-target
    /// translation included). Coordinates are in the orbit-target's
    /// translated view space — the same space the triangles transform into
    /// — and the eye is the projection center used for hit distances.
    fn view_ray(self, px: f32, py: f32, size: f32) -> (Point, Point, Point) {
        let u = px / size - 0.5 - self.offset[0];
        let v = 0.5 + self.offset[1] - py / size;
        let a = u / (0.45 * self.scale);
        let b = v / (0.45 * self.scale);
        // Ray parametrized so s > 0 covers the whole visible depth range:
        // ortho keeps (x, y) constant along z; the perspective frustum fans
        // toward the z=3 eye plane with P(t) = [f·a(3-t), f·b(3-t), t],
        // where the depth factor 3/(3-t) divides the slope by 3.
        if self.perspective {
            ([2. * a, 2. * b, -3.], [-a / 3., -b / 3., 1.], [0., 0., 3.])
        } else {
            ([a, b, -3.], [0., 0., 1.], [a, b, 3.])
        }
    }
}
type Point = [f32; 3];
fn sub(a: Point, b: Point) -> Point {
    std::array::from_fn(|i| a[i] - b[i])
}
fn dot(a: Point, b: Point) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross(a: Point, b: Point) -> Point {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
fn length(a: Point) -> f32 {
    a[0].hypot(a[1]).hypot(a[2])
}
fn normalized(a: Point) -> Point {
    let l = length(a);
    if l > 0. {
        std::array::from_fn(|i| a[i] / l)
    } else {
        a
    }
}
fn edge(a: Point, b: Point, x: f32, y: f32) -> f32 {
    (x - a[0]) * (b[1] - a[1]) - (y - a[1]) * (b[0] - a[0])
}

/// Minimum positive perspective denominator `3. - z` allowed by clipping
/// and pin projection, preventing singularities and inverted geometry near
/// or behind the eye plane `z = 3`.
const NEAR_DENOM: f32 = 0.05;
const NEAR_Z: f32 = 3. - NEAR_DENOM;

/// Clip a view-space triangle against the half-space `z <= max_z`,
/// preserving winding order. Returns up to 4 vertices (triangle or quad).
fn clip_near(tri: [Point; 3], max_z: f32) -> ([Point; 4], usize) {
    let mut out = [[0.; 3]; 4];
    let mut count = 0;
    for i in 0..3 {
        let a = tri[i];
        let b = tri[(i + 1) % 3];
        let a_in = a[2] <= max_z;
        let b_in = b[2] <= max_z;
        if a_in {
            out[count] = a;
            count += 1;
        }
        if a_in != b_in {
            let t = (max_z - a[2]) / (b[2] - a[2]);
            out[count] = [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, max_z];
            count += 1;
        }
    }
    (out, count)
}

/// One mesh in a #458 scene render, with an optional tint. Comparison draws
/// the added model tinted so the two read apart in the shared camera.
pub struct SceneMesh<'a> {
    pub mesh: &'a Mesh,
    pub tint: Option<[u8; 4]>,
}

/// Joint bounding-box center and radius, so overlaid meshes keep their
/// relative scale.
pub(super) fn scene_bounds(meshes: &[SceneMesh<'_>]) -> Result<(Point, f32), &'static str> {
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for item in meshes {
        let (lo, hi) = item.mesh.bounds();
        for i in 0..3 {
            min[i] = min[i].min(lo[i]);
            max[i] = max[i].max(hi[i]);
        }
    }
    let center: Point = std::array::from_fn(|i| min[i] * 0.5 + max[i] * 0.5);
    let [x, y, z] = std::array::from_fn(|i| max[i] - center[i]);
    let radius = x.hypot(y).hypot(z);
    if !radius.is_normal() {
        return Err("Invalid geometry bounds.");
    }
    Ok((center, radius))
}

/// A projected annotation pin: world point plus pin color.
pub struct Pin {
    pub point: [f32; 3],
    pub color: [u8; 4],
}

/// Fill a clipped disc of `radius` pixels around an integer center through
/// `plot`, one frame index per pixel.
pub(super) fn stamp_disc(
    size: usize,
    cx: isize,
    cy: isize,
    radius: isize,
    mut plot: impl FnMut(usize),
) {
    for dy in -radius..=radius {
        for dx in -radius..=radius {
            let (x, y) = (cx.saturating_add(dx), cy.saturating_add(dy));
            let inside = (0..size as isize).contains(&x) && (0..size as isize).contains(&y);
            if inside && dx * dx + dy * dy <= radius * radius {
                plot(y as usize * size + x as usize);
            }
        }
    }
}

/// Stamp one pin: a rounded, clipped disc of the pin color.
fn stamp_pin(size: usize, sx: f32, sy: f32, plot: impl FnMut(usize)) {
    stamp_disc(size, sx.round() as isize, sy.round() as isize, 3, plot)
}

/// Pins over a frame some other renderer drew with this camera. `solid`
/// hides pins that lie behind the geometry.
pub(super) fn draw_pins(
    frame: &mut [u8],
    meshes: &[SceneMesh<'_>],
    pins: &[Pin],
    camera: Camera,
    solid: bool,
    size: usize,
) -> Result<(), &'static str> {
    if pins.is_empty() {
        return Ok(());
    }
    let (center, radius) = scene_bounds(meshes)?;
    let to_view = camera.to_view(center, radius);
    for pin in pins {
        let view = to_view(pin.point);
        let Some([sx, sy, _]) = camera.screen(view, size as f32) else {
            continue;
        };
        // Rays advance one unit of view depth per unit of parameter.
        let (origin, dir, _) = camera.view_ray(sx, sy, size as f32);
        let hidden = solid
            && meshes.iter().flat_map(|m| &m.mesh.triangles).any(|t| {
                intersect(origin, dir, t.map(|p| to_view(p))).is_some_and(|s| {
                    let z = origin[2] + s;
                    z > view[2] + 0.02 && !(camera.perspective && z > NEAR_Z)
                })
            });
        if !hidden {
            stamp_pin(size, sx, sy, |i| {
                frame[i * 4..i * 4 + 4].copy_from_slice(&pin.color)
            });
        }
    }
    Ok(())
}

/// Ray parameter where the ray crosses the triangle, from either side.
fn intersect(origin: Point, dir: Point, [a, b, c]: [Point; 3]) -> Option<f32> {
    let (e1, e2) = (sub(b, a), sub(c, a));
    let pv = cross(dir, e2);
    let det = dot(e1, pv);
    if det.abs() < 1e-8 {
        return None;
    }
    let inv = 1. / det;
    let tv = sub(origin, a);
    let u = dot(tv, pv) * inv;
    let qv = cross(tv, e1);
    let v = dot(dir, qv) * inv;
    if !(0. ..=1.).contains(&u) || v < 0. || u + v > 1. {
        return None;
    }
    Some(dot(e2, qv) * inv)
}

/// Premultiplied RGBA to the straight alpha every frame uses.
pub(super) fn unpremultiply(frame: &mut [u8]) {
    for pixel in frame.chunks_exact_mut(4) {
        let alpha = u32::from(pixel[3]);
        if alpha > 0 && alpha < 255 {
            for c in &mut pixel[..3] {
                *c = (u32::from(*c) * 255 / alpha).min(255) as u8;
            }
        }
    }
}

/// One frame from a shared camera over several meshes and pins. Bounds are
/// normalized jointly, so a comparison overlay keeps the relative scale of
/// the two assets instead of refitting each in turn.
pub fn render_scene(
    meshes: &[SceneMesh<'_>],
    pins: &[Pin],
    camera: Camera,
    double_sided: bool,
    wire: bool,
    size: usize,
) -> Result<Vec<u8>, &'static str> {
    if !(1..=1024).contains(&size) {
        return Err("Unsupported viewport size.");
    }
    let (center, radius) = scene_bounds(meshes)?;
    let mut frame = vec![0; size * size * 4];
    let mut depths = vec![f32::NEG_INFINITY; size * size];
    let mut budget = 32_000_000usize;
    // World and screen mappings shared by triangles and pins.
    let to_view = camera.to_view(center, radius);
    let project_view = |v: Point| camera.screen(v, size as f32);
    let project = |p: Point| {
        let [sx, sy, depth] = project_view(to_view(p))?;
        Some((sx, sy, depth))
    };
    for item in meshes {
        for triangle in &item.mesh.triangles {
            let view = triangle.map(|p| to_view(p));
            let (clipped, count) = if camera.perspective {
                clip_near(view, NEAR_Z)
            } else {
                ([view[0], view[1], view[2], [0.; 3]], 3)
            };
            if count < 3 {
                continue;
            }
            for k in 1..(count - 1) {
                let sub_view = [clipped[0], clipped[k], clipped[k + 1]];
                let (Some(a), Some(b), Some(c)) = (
                    project_view(sub_view[0]),
                    project_view(sub_view[1]),
                    project_view(sub_view[2]),
                ) else {
                    continue;
                };
                let area = edge(a, b, c[0], c[1]);
                if !area.is_finite() || area.abs() < 1e-5 || (!double_sided && area < 0.) {
                    continue;
                }
                let bounds = |i: usize| {
                    let lo = a[i].min(b[i]).min(c[i]).max(0.).min(size as f32) as usize;
                    let hi = a[i].max(b[i]).max(c[i]).ceil().max(0.).min(size as f32) as usize;
                    lo..hi
                };
                let xs = bounds(0);
                let ys = bounds(1);
                budget = budget
                    .checked_sub(xs.len() * ys.len())
                    .ok_or("Too much overlapping geometry. Zoom out or reset the view.")?;
                if xs.is_empty() || ys.is_empty() {
                    continue;
                }
                let light = lighting(view, area.signum(), item.tint);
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
                        if wire && p.abs() > widths[0] && q.abs() > widths[1] && r.abs() > widths[2]
                        {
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
        }
    }
    // Pins draw after geometry, depth-tested so hidden pins stay hidden.
    for pin in pins {
        let Some((sx, sy, depth)) = project(pin.point) else {
            continue;
        };
        stamp_pin(size, sx, sy, |index| {
            if depth + 0.05 >= depths[index] {
                depths[index] = depth;
                frame[index * 4..index * 4 + 4].copy_from_slice(&pin.color);
            }
        });
    }
    Ok(frame)
}

impl Mesh {
    /// #458 surface probe: intersect the ray under a frame pixel with the
    /// loaded triangles, nearest hit wins. Bounded by the mesh's own
    /// triangle cap; doubles as the annotation anchor and orbit pick.
    pub fn probe(&self, camera: Camera, px: f32, py: f32, size: f32) -> Option<Hit> {
        if !size.is_finite() || size <= 0. {
            return None;
        }
        let (origin, dir, eye) = camera.view_ray(px, py, size);
        let to_view = camera.to_view(self.center, self.radius);
        let mut best: Option<(f32, [Point; 3])> = None;
        for triangle in &self.triangles {
            let view = triangle.map(|p| to_view(p));
            let Some(s) = intersect(origin, dir, view) else {
                continue;
            };
            if s > 1e-4 && best.as_ref().is_none_or(|(near, _)| s < *near) {
                if camera.perspective && origin[2] + s * dir[2] > NEAR_Z {
                    continue;
                }
                best = Some((s, view));
            }
        }
        let (s, view) = best?;
        let hit: Point = std::array::from_fn(|i| origin[i] + s * dir[i]);
        let n = normalized(cross(sub(view[1], view[0]), sub(view[2], view[0])));
        let n = if dot(n, dir) > 0. {
            std::array::from_fn(|i| -n[i])
        } else {
            n
        };
        let unrotate = camera.unrotation();
        Some(Hit {
            point: std::array::from_fn(|i| {
                self.center[i] + self.radius * (unrotate(hit)[i] + camera.target[i])
            }),
            normal: unrotate(n),
            distance: self.radius * length(sub(hit, eye)),
        })
    }
}

/// A probe result: anchored world point, camera-facing face normal, and the
/// hit's distance from the camera's eye plane in world units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hit {
    pub point: [f32; 3],
    pub normal: [f32; 3],
    pub distance: f32,
}

fn lighting([a, b, c]: [Point; 3], sign: f32, tint: Option<[u8; 4]>) -> [u8; 4] {
    let [nx, ny, nz] = cross(sub(b, a), sub(c, a));
    let diffuse = (sign * (-0.4 * nx + 0.6 * ny + 0.69 * nz) / nx.hypot(ny).hypot(nz)).max(0.);
    let l = 0.35 + 0.65 * diffuse;
    let (r, g, b) = tint.map_or((155., 200., 248.), |t| {
        (f32::from(t[0]), f32::from(t[1]), f32::from(t[2]))
    });
    [
        (r * l) as u8,
        (g * l) as u8,
        (b * l) as u8,
        tint.map_or(255, |t| t[3]),
    ]
}

#[cfg(test)]
mod tests {
    /// Single-mesh frame over the shared [`render_scene`] — the one-mesh
    /// convenience the old `Mesh::render` offered, kept only for tests.
    fn render_mesh(
        mesh: &Mesh,
        camera: Camera,
        double_sided: bool,
        wire: bool,
        size: usize,
    ) -> Result<Vec<u8>, &'static str> {
        render_scene(
            &[SceneMesh { mesh, tint: None }],
            &[],
            camera,
            double_sided,
            wire,
            size,
        )
    }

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
            let frame = render_mesh(&mesh, Camera::new(preset), double, wire, 64).unwrap();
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
            let image =
                render_mesh(&mesh, Camera::new(CameraPreset::Front), false, false, 64).unwrap();
            image[(32 * 64 + 32) * 4]
        };
        assert_ne!(center("f 1 2 3"), center("f 4 5 6"));
        assert_eq!(center("f 1 2 3\nf 4 5 6"), center("f 1 2 3"));
        assert_eq!(center("f 4 5 6\nf 1 2 3"), center("f 1 2 3"));
    }

    #[test]
    fn probe_resolves_the_surface_under_a_rendered_pixel() {
        let mesh = Mesh::load("OBJ", b"v -1 -1 0\nv 1 -1 0\nv 0 1 0\nf 1 2 3").unwrap();
        let camera = Camera::new(CameraPreset::Front);
        let frame = render_mesh(&mesh, camera, false, false, 64).unwrap();
        assert_eq!(
            frame[(32 * 64 + 32) * 4 + 3],
            255,
            "the probed pixel is covered"
        );
        let hit = mesh.probe(camera, 32., 32., 64.).expect("center hit");
        assert!(
            hit.point[2].abs() < 1e-4,
            "hit lies on the z=0 plane: {:?}",
            hit.point
        );
        assert!(hit.point[0] > -1.01 && hit.point[0] < 1.01);
        assert!(hit.point[1] > -1.01 && hit.point[1] < 1.01);
        assert!((hit.normal[2].abs() - 1.).abs() < 1e-4, "{:?}", hit.normal);
        assert!(hit.distance > 0.);
        // A corner pixel outside the silhouette reports nothing.
        assert!(mesh.probe(camera, 2., 2., 64.).is_none());
        // A pixel above the centroid resolves off-center, so focusing it
        // really moves the orbit pivot.
        let off = mesh.probe(camera, 32., 20., 64.).expect("upper hit");
        assert!(off.point[1] > 0.05, "{:?}", off.point);
        // Focusing moves the orbit pivot to that hit and re-aims the ray
        // through the viewport center at the same world point.
        let mut focused = camera;
        focused.focus(off.point, mesh.center(), mesh.radius());
        assert_ne!(focused.target(), [0.; 3]);
        let reframed = mesh.probe(focused, 32., 32., 64.).expect("focused hit");
        for i in 0..3 {
            assert!(
                (reframed.point[i] - off.point[i]).abs() < 1e-3,
                "{:?} vs {:?}",
                reframed.point,
                off.point
            );
        }
        // Reset returns the orbit pivot to the bounding-box center.
        let mut cleared = focused;
        cleared.reset(CameraPreset::Front);
        assert_eq!(cleared.target(), [0.; 3]);
        // Orbiting about the focused pivot keeps the pivot pixel pinned:
        // the same world point still probes back through the center.
        focused.orbit(0.3, 0.2);
        let orbited = mesh
            .probe(focused, 32., 32., 64.)
            .expect("orbit keeps the pivot under the cursor");
        for i in 0..3 {
            assert!((orbited.point[i] - off.point[i]).abs() < 5e-3);
        }
    }

    #[test]
    fn probe_round_trips_pan_and_zoom() {
        let mesh = Mesh::load("OBJ", b"v -1 -1 0\nv 1 -1 0\nv 0 1 0\nf 1 2 3").unwrap();
        for preset in [CameraPreset::Default, CameraPreset::Front] {
            let mut moved = Camera::new(preset);
            moved.pan(0.1, -0.15);
            moved.zoom(1.7);
            let mut found = None;
            'search: for y in 0..64 {
                for x in 0..64 {
                    if let Some(h) = mesh.probe(moved, x as f32 + 0.5, y as f32 + 0.5, 64.) {
                        found = Some((x, y, h));
                        break 'search;
                    }
                }
            }
            let (x, y, h) = found.expect("some pixel resolves after pan and zoom");
            assert!(h.normal.iter().all(|n| n.is_finite()));
            // The frame pixel at that coordinate is actually covered.
            let frame = render_mesh(&mesh, moved, false, false, 64).unwrap();
            assert_eq!(frame[(y * 64 + x) * 4 + 3], 255, "probe matches render");
        }
    }

    #[test]
    fn scene_render_tints_the_second_mesh_and_draws_pins() {
        let a = Mesh::load("OBJ", b"v -1 -1 1\nv 1 -1 1\nv 0 1 1\nf 1 2 3").unwrap();
        // The second mesh sits higher and farther, so both are partly
        // visible in the shared camera instead of one hiding the other.
        let b = Mesh::load("OBJ", b"v -1 0 -1\nv 1 0 -1\nv 0 2 -1\nf 1 2 3").unwrap();
        let pins = [
            Pin {
                point: [0., -0.3, 1.],
                color: [255, 0, 0, 255],
            },
            Pin {
                point: [0., -0.3, -1.],
                color: [0, 255, 0, 255],
            },
        ];
        let frame = render_scene(
            &[
                SceneMesh {
                    mesh: &a,
                    tint: None,
                },
                SceneMesh {
                    mesh: &b,
                    tint: Some([255, 140, 0, 255]),
                },
            ],
            &pins,
            Camera::new(CameraPreset::Front),
            false,
            false,
            64,
        )
        .unwrap();
        let has = |color: [u8; 4]| {
            frame.chunks_exact(4).any(|px| {
                px[0] == color[0] && px[1] == color[1] && px[2] == color[2] && px[3] == color[3]
            })
        };
        assert!(has([255, 0, 0, 255]), "front pin is visible");
        assert!(
            !has([0, 255, 0, 255]),
            "the pin behind the front triangle stays occluded"
        );
        // Joint normalization keeps both meshes in frame: the tinted back
        // triangle contributes lit pixels of its hue.
        assert!(
            frame
                .chunks_exact(4)
                .any(|px| px[3] == 255 && px[0] > 80 && px[1] > 40 && px[2] < 40),
            "an orange-tinted pixel from the second mesh is drawn"
        );
    }

    #[test]
    fn near_plane_clipping_avoids_singularities_and_inverted_triangles() {
        let tri = [[-1., -1., 1.], [1., -1., 1.], [0., 1., 4.]];
        let (clipped, count) = clip_near(tri, NEAR_Z);
        assert_eq!(count, 4, "straddling triangle clips to a quad");
        assert!(clipped[..count].iter().all(|v| v[2] <= NEAR_Z + 1e-5));

        let behind = [[-1., -1., 3.1], [1., -1., 3.2], [0., 1., 4.]];
        let (_, count) = clip_near(behind, NEAR_Z);
        assert_eq!(count, 0, "triangle fully behind eye plane is culled");

        // Move camera target strongly toward -z so vertices sit at and behind
        // the perspective eye plane z = 3.
        let mesh = Mesh::load("OBJ", b"v -1 -1 -1\nv 1 -1 -1\nv 0 1 1\nf 1 2 3").unwrap();
        let mut cam = Camera::new(CameraPreset::Front);
        cam.orbit(0.0, 0.0); // enable perspective
        cam.set_target([0., 0., -5.], [0., 0., 0.], 1.);
        // Exact eye plane z = 3 pin and behind-eye pin must be skipped cleanly.
        let pins = [
            Pin {
                point: [0., 0., -2.], // view z = 3.0
                color: [255, 0, 0, 255],
            },
            Pin {
                point: [0., 0., -1.], // view z = 4.0
                color: [0, 255, 0, 255],
            },
        ];
        let frame = render_scene(
            &[SceneMesh {
                mesh: &mesh,
                tint: None,
            }],
            &pins,
            cam,
            false,
            false,
            64,
        )
        .unwrap();
        let has = |c: [u8; 4]| frame.chunks_exact(4).any(|px| px == c);
        assert!(!has([255, 0, 0, 255]), "eye-plane pin is clipped");
        assert!(!has([0, 255, 0, 255]), "behind-eye pin is clipped");

        // Fully behind-eye mesh produces an empty frame without inverted backfaces.
        let far = Mesh::load("OBJ", b"v -1 -1 0\nv 1 -1 0\nv 0 1 0\nf 1 2 3").unwrap();
        let mut behind_cam = Camera::new(CameraPreset::Front);
        behind_cam.orbit(0.0, 0.0);
        behind_cam.set_target([0., 0., -4.], [0., 0., 0.], 1.);
        let empty = render_scene(
            &[SceneMesh {
                mesh: &far,
                tint: None,
            }],
            &[],
            behind_cam,
            true,
            false,
            64,
        )
        .unwrap();
        assert!(empty.chunks_exact(4).all(|px| px[3] == 0));
        assert!(behind_cam.target()[2] < -3.);
        assert!(far.probe(behind_cam, 32., 32., 64.).is_none());
    }
}
