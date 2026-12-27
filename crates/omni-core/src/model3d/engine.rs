//! Picks and drives the renderer for one 3D tab. Uploaded scenes live here
//! and nowhere else: dropping the engine frees GPU memory and Storm's folder.
mod apple;
mod storm;

use super::mesh::Look;
use super::viewport::{Camera, Pin, SceneMesh, draw_pins, render_scene, render_scenekit};
use super::{Mesh, Renderer};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Paths per pixel for a still frame, and while the camera moves.
const SAMPLES: (usize, usize) = (64, 4);

impl Renderer {
    /// Settings order.
    pub const ALL: [Self; 6] = [
        Self::Automatic,
        Self::RealityKit,
        Self::Storm,
        Self::RayTraced,
        Self::Software,
        Self::Wireframe,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Automatic => "SceneKit",
            Self::RealityKit => "RealityKit",
            Self::Storm => "OpenUSD Storm",
            Self::RayTraced => "Ray traced (Metal)",
            Self::Software => "Software",
            Self::Wireframe => "Wireframe",
        }
    }

    /// Whether this Mac and this build can run the renderer.
    pub fn available(self) -> bool {
        match self {
            Self::RealityKit => apple::reality_available(),
            Self::Storm => storm::available(),
            Self::RayTraced => apple::trace_available(),
            Self::Automatic | Self::Software | Self::Wireframe => true,
        }
    }
}

/// One frame to draw. The first mesh is the tab's own.
pub struct Shot<'a> {
    pub meshes: &'a [SceneMesh<'a>],
    pub pins: &'a [Pin],
    pub camera: Camera,
    pub renderer: Renderer,
    pub double_sided: bool,
    /// The camera is being dragged: favor speed.
    pub moving: bool,
    pub size: usize,
    /// Set to give up on a slow frame the camera has already left.
    pub cancel: &'a AtomicBool,
}

pub struct Frame {
    /// Straight-alpha RGBA, top row first.
    pub rgba: Vec<u8>,
    /// The renderer that drew it.
    pub renderer: Renderer,
    /// Why this is not what was asked for, or what it leaves out.
    pub note: Option<String>,
    /// False for a stand-in or low-quality frame drawn while moving; ask
    /// again once the camera rests.
    pub settled: bool,
}

/// The renderer to use now, whether the frame is final, and a remark.
fn plan(
    wanted: Renderer,
    look: &Look,
    moving: bool,
    available: impl Fn(Renderer) -> bool,
) -> (Renderer, bool, Option<String>) {
    // Only Storm can show these; the default goes there on its own.
    let shaded = matches!(look, Look::Materials(_) | Look::Fog { volume: true, .. });
    let chosen = if wanted == Renderer::Automatic && shaded && available(Renderer::Storm) {
        Renderer::Storm
    } else {
        wanted
    };
    if !available(chosen) {
        let note = format!(
            "{} is not available on {}",
            chosen.label(),
            if cfg!(target_os = "macos") {
                "this Mac"
            } else {
                "this platform"
            }
        );
        return (Renderer::Automatic, true, Some(note));
    }
    match chosen {
        // Every Storm frame is a new process: SceneKit follows the drag.
        Renderer::Storm if moving => (Renderer::Automatic, false, None),
        Renderer::RayTraced if moving => (chosen, false, None),
        _ => (chosen, true, None),
    }
}

/// What a renderer without shaders or volumes leaves out.
fn omission(look: &Look, renderer: Renderer) -> Option<String> {
    match look {
        Look::Materials(_) if renderer != Renderer::Storm => {
            Some("Preview shape only: OpenUSD Storm shades MaterialX".into())
        }
        Look::Fog { volume, .. } if renderer != Renderer::Storm || !volume => {
            Some("Isosurface of the fog volume".into())
        }
        _ => None,
    }
}

enum Scene {
    Storm(storm::Storm),
    Reality(apple::Reality),
    Traced(apple::Traced),
}

pub struct Engine {
    path: PathBuf,
    format: &'static str,
    /// The uploaded scene, or why it failed, for one renderer and content.
    scene: Option<(Renderer, Vec<u64>, Result<Scene, String>)>,
}

impl Engine {
    pub fn new(path: &Path, format: &'static str) -> Self {
        Self {
            // Storm's tools run in a folder of their own.
            path: std::path::absolute(path).unwrap_or_else(|_| path.to_owned()),
            format,
            scene: None,
        }
    }

    /// `None` when cancelled.
    pub fn render(&mut self, shot: &Shot<'_>) -> Result<Option<Frame>, String> {
        let look = match shot.meshes.first() {
            Some(item) => item.mesh.look.clone(),
            None => return Err("Nothing to draw.".into()),
        };
        if !(1..=1024).contains(&shot.size) {
            return Err("Unsupported viewport size.".into());
        }
        let (renderer, settled, mut note) =
            plan(shot.renderer, &look, shot.moving, Renderer::available);
        let mut drawn = renderer;
        let mut frame = None;
        if matches!(
            renderer,
            Renderer::Storm | Renderer::RealityKit | Renderer::RayTraced
        ) {
            match self.uploaded(renderer, shot) {
                Ok(rgba) => frame = Some(rgba),
                Err(_) if shot.cancel.load(Ordering::Relaxed) => return Ok(None),
                Err(reason) => {
                    note = Some(reason);
                    drawn = Renderer::Automatic;
                }
            }
        } else if settled {
            // Another renderer is on screen for good.
            self.scene = None;
        }
        let rgba = match frame {
            Some(mut rgba) => {
                let solid = !matches!(look, Look::Fog { volume: true, .. });
                draw_pins(
                    &mut rgba,
                    shot.meshes,
                    shot.pins,
                    shot.camera,
                    solid,
                    shot.size,
                )?;
                rgba
            }
            None => {
                let wire = drawn == Renderer::Wireframe;
                let native = (drawn != Renderer::Software).then(|| {
                    render_scenekit(
                        shot.meshes,
                        shot.pins,
                        shot.camera,
                        shot.double_sided,
                        wire,
                        shot.size,
                    )
                });
                match native {
                    Some(Ok(rgba)) => rgba,
                    failed => {
                        if failed.is_some() {
                            note = Some("SceneKit unavailable, drawn in software".into());
                            if !wire {
                                drawn = Renderer::Software;
                            }
                        }
                        render_scene(
                            shot.meshes,
                            shot.pins,
                            shot.camera,
                            shot.double_sided,
                            wire,
                            shot.size,
                        )?
                    }
                }
            }
        };
        if settled {
            let left_out = omission(&look, drawn);
            note = match (note, left_out) {
                (Some(a), Some(b)) => Some(format!("{a} · {b}")),
                (a, b) => a.or(b),
            };
        }
        Ok(Some(Frame {
            rgba,
            renderer: drawn,
            note,
            settled,
        }))
    }

    fn uploaded(&mut self, renderer: Renderer, shot: &Shot<'_>) -> Result<Vec<u8>, String> {
        let content: Vec<u64> = shot.meshes.iter().map(|m| m.mesh.id).collect();
        let current = self
            .scene
            .as_ref()
            .is_some_and(|(r, c, _)| *r == renderer && *c == content);
        if !current {
            // Free the old scene before building the next one.
            self.scene = None;
            let scene = match renderer {
                Renderer::Storm => {
                    storm::Storm::new(&self.path, self.format, shot.meshes, shot.cancel)
                        .map(Scene::Storm)
                }
                Renderer::RealityKit => apple::Reality::new(shot.meshes).map(Scene::Reality),
                _ => apple::Traced::new(shot.meshes).map(Scene::Traced),
            };
            if scene.is_err() && shot.cancel.load(Ordering::Relaxed) {
                return Err("Cancelled".into());
            }
            self.scene = Some((renderer, content, scene));
        }
        let Some((_, _, slot)) = &mut self.scene else {
            return Err("Nothing to draw.".into());
        };
        let frame = match slot {
            Ok(Scene::Storm(scene)) => scene.render(shot.camera, shot.size, shot.cancel),
            Ok(Scene::Reality(scene)) => scene.render(shot.camera, shot.double_sided, shot.size),
            Ok(Scene::Traced(scene)) => {
                let samples = if shot.moving { SAMPLES.1 } else { SAMPLES.0 };
                scene.render(shot.camera, shot.double_sided, samples, shot.size)
            }
            Err(reason) => return Err(reason.clone()),
        };
        if let Err(reason) = &frame
            && !shot.cancel.load(Ordering::Relaxed)
        {
            // Do not repeat a failing (perhaps slow) attempt on every drag.
            *slot = Err(reason.clone());
        }
        frame
    }
}

impl Mesh {
    /// Whether the triangles are the asset itself rather than a stand-in for
    /// a material or a fog volume.
    pub fn is_asset_geometry(&self) -> bool {
        self.look == Look::Surface
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests;
