//! Safe handles over `swift/OmniRenderers.swift`. Scenes are uploaded once
//! and freed when their handle drops.
use crate::model3d::viewport::{Camera, SceneMesh, scene_bounds};

/// Camera as the shim's `View`: view axes in scene space, orbit target,
/// scale, pan, perspective, sides.
#[cfg_attr(not(omni_swift), allow(dead_code))]
fn view(camera: Camera, double_sided: bool) -> [f32; 17] {
    let [x, y, z] = camera.axes();
    let target = camera.target();
    let (scale, [px, py], perspective) = camera.lens();
    [
        x[0],
        x[1],
        x[2],
        y[0],
        y[1],
        y[2],
        z[0],
        z[1],
        z[2],
        target[0],
        target[1],
        target[2],
        scale,
        px,
        py,
        f32::from(u8::from(perspective)),
        f32::from(u8::from(double_sided)),
    ]
}

/// Triangles of every mesh in the camera's normalized space.
#[cfg_attr(not(omni_swift), allow(dead_code))]
fn positions(meshes: &[SceneMesh<'_>]) -> Result<Vec<f32>, String> {
    let (center, radius) = scene_bounds(meshes)?;
    Ok(meshes
        .iter()
        .flat_map(|item| item.mesh.triangles.iter().flatten())
        .flat_map(|p| std::array::from_fn::<f32, 3, _>(|i| (p[i] - center[i]) / radius))
        .collect())
}

#[cfg_attr(not(omni_swift), allow(dead_code))]
fn tint(item: &SceneMesh<'_>) -> [u8; 4] {
    item.tint.unwrap_or([155, 200, 248, 255])
}

/// Mean linear radiance per covered sample to straight-alpha sRGB.
#[cfg_attr(not(omni_swift), allow(dead_code))]
fn resolve(sum: &[f32], samples: usize) -> Vec<u8> {
    sum.chunks_exact(4)
        .flat_map(|p| {
            if p[3] <= 0. {
                return [0; 4];
            }
            let channel = |v: f32| {
                let v = (v / p[3]).clamp(0., 1.);
                let v = if v <= 0.003_130_8 {
                    v * 12.92
                } else {
                    1.055 * v.powf(1. / 2.4) - 0.055
                };
                (v * 255.).round() as u8
            };
            let alpha = (p[3] / samples as f32 * 255.).round() as u8;
            [channel(p[0]), channel(p[1]), channel(p[2]), alpha]
        })
        .collect()
}

#[cfg(omni_swift)]
pub use shim::{Reality, Traced, reality_available, trace_available};

#[cfg(omni_swift)]
mod shim {
    use super::*;
    use std::ffi::c_void;
    use std::ptr::NonNull;
    use std::sync::OnceLock;

    unsafe extern "C" {
        fn omni_reality_available() -> bool;
        fn omni_reality_create(
            positions: *const f32,
            counts: *const u32,
            colors: *const f32,
            meshes: isize,
        ) -> *mut c_void;
        fn omni_reality_render(
            scene: *mut c_void,
            view: *const f32,
            size: isize,
            out: *mut u8,
        ) -> bool;
        fn omni_reality_destroy(scene: *mut c_void);
        fn omni_trace_available() -> bool;
        fn omni_trace_create(
            positions: *const f32,
            albedo: *const f32,
            count: isize,
        ) -> *mut c_void;
        fn omni_trace_render(
            scene: *mut c_void,
            view: *const f32,
            size: isize,
            samples: isize,
            out: *mut f32,
        ) -> bool;
        fn omni_trace_destroy(scene: *mut c_void);
    }

    pub fn reality_available() -> bool {
        static FOUND: OnceLock<bool> = OnceLock::new();
        // SAFETY: takes nothing and may be called from any thread.
        *FOUND.get_or_init(|| unsafe { omni_reality_available() })
    }

    pub fn trace_available() -> bool {
        static FOUND: OnceLock<bool> = OnceLock::new();
        // SAFETY: as above.
        *FOUND.get_or_init(|| unsafe { omni_trace_available() })
    }

    pub struct Reality(NonNull<c_void>);
    // SAFETY: the shim moves every use of the scene to the main thread.
    unsafe impl Send for Reality {}

    impl Reality {
        pub fn new(meshes: &[SceneMesh<'_>]) -> Result<Self, String> {
            let positions = positions(meshes)?;
            let counts: Vec<u32> = meshes
                .iter()
                .map(|item| item.mesh.triangles.len() as u32)
                .collect();
            let colors: Vec<f32> = meshes
                .iter()
                .flat_map(|item| tint(item).map(|v| f32::from(v) / 255.))
                .collect();
            // SAFETY: nine floats per counted triangle, four per mesh; the
            // shim copies both before returning.
            let scene = unsafe {
                omni_reality_create(
                    positions.as_ptr(),
                    counts.as_ptr(),
                    colors.as_ptr(),
                    counts.len() as isize,
                )
            };
            NonNull::new(scene)
                .map(Self)
                .ok_or_else(|| "RealityKit could not load the scene".into())
        }

        pub fn render(
            &self,
            camera: Camera,
            double_sided: bool,
            size: usize,
        ) -> Result<Vec<u8>, String> {
            let view = view(camera, double_sided);
            let mut out = vec![0; size * size * 4];
            // SAFETY: the handle is live, `view` has the shim's layout and
            // `out` holds `size` rows of RGBA.
            let drawn = unsafe {
                omni_reality_render(
                    self.0.as_ptr(),
                    view.as_ptr(),
                    size as isize,
                    out.as_mut_ptr(),
                )
            };
            if !drawn {
                return Err("RealityKit produced no frame".into());
            }
            crate::model3d::viewport::unpremultiply(&mut out);
            Ok(out)
        }
    }

    impl Drop for Reality {
        fn drop(&mut self) {
            // SAFETY: created by `omni_reality_create`, released once.
            unsafe { omni_reality_destroy(self.0.as_ptr()) }
        }
    }

    pub struct Traced(NonNull<c_void>);
    // SAFETY: Metal objects may move between threads; `&mut` in `render`
    // keeps use exclusive.
    unsafe impl Send for Traced {}

    impl Traced {
        pub fn new(meshes: &[SceneMesh<'_>]) -> Result<Self, String> {
            let positions = positions(meshes)?;
            let albedo: Vec<f32> = meshes
                .iter()
                .flat_map(|item| {
                    let [r, g, b, _] = tint(item).map(|v| (f32::from(v) / 255.).powf(2.2));
                    std::iter::repeat_n([r, g, b], item.mesh.triangles.len())
                })
                .flatten()
                .collect();
            // SAFETY: nine position and three color floats per triangle,
            // copied into Metal buffers before returning.
            let scene = unsafe {
                omni_trace_create(
                    positions.as_ptr(),
                    albedo.as_ptr(),
                    (positions.len() / 9) as isize,
                )
            };
            NonNull::new(scene)
                .map(Self)
                .ok_or_else(|| "Metal could not build the ray tracing scene".into())
        }

        pub fn render(
            &mut self,
            camera: Camera,
            double_sided: bool,
            samples: usize,
            size: usize,
        ) -> Result<Vec<u8>, String> {
            let view = view(camera, double_sided);
            let mut sum = vec![0f32; size * size * 4];
            // SAFETY: the handle is live, `view` has the shim's layout and
            // `sum` holds four floats per pixel.
            let drawn = unsafe {
                omni_trace_render(
                    self.0.as_ptr(),
                    view.as_ptr(),
                    size as isize,
                    samples as isize,
                    sum.as_mut_ptr(),
                )
            };
            drawn
                .then(|| resolve(&sum, samples))
                .ok_or_else(|| "Metal ray tracing produced no frame".into())
        }
    }

    impl Drop for Traced {
        fn drop(&mut self) {
            // SAFETY: created by `omni_trace_create`, released once.
            unsafe { omni_trace_destroy(self.0.as_ptr()) }
        }
    }
}

#[cfg(not(omni_swift))]
pub use absent::{Reality, Traced, reality_available, trace_available};

/// Builds without a Swift compiler, or not for macOS.
#[cfg(not(omni_swift))]
mod absent {
    use super::*;

    pub fn reality_available() -> bool {
        false
    }
    pub fn trace_available() -> bool {
        false
    }
    pub enum Reality {}
    impl Reality {
        pub fn new(_: &[SceneMesh<'_>]) -> Result<Self, String> {
            Err("RealityKit is not in this build".into())
        }
        pub fn render(&self, _: Camera, _: bool, _: usize) -> Result<Vec<u8>, String> {
            match *self {}
        }
    }
    pub enum Traced {}
    impl Traced {
        pub fn new(_: &[SceneMesh<'_>]) -> Result<Self, String> {
            Err("Metal ray tracing is not in this build".into())
        }
        pub fn render(
            &mut self,
            _: Camera,
            _: bool,
            _: usize,
            _: usize,
        ) -> Result<Vec<u8>, String> {
            match *self {}
        }
    }
}

#[cfg(all(test, omni_swift))]
mod reply_tests {
    unsafe extern "C" {
        fn omni_reply_frees_late_values() -> bool;
    }

    #[test]
    fn a_scene_that_arrives_late_is_freed() {
        // SAFETY: takes nothing; test threads are not the main thread.
        assert!(unsafe { omni_reply_frees_late_values() });
    }
}
