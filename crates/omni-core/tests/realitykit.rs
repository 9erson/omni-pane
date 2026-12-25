//! RealityKit frames, from the process's main thread (`harness = false`).
use omni_core::model3d::{
    Camera, CameraPreset, Engine, Frame, Mesh, Pin, Renderer, SceneMesh, Shot,
};
use std::path::Path;
use std::sync::atomic::AtomicBool;

const SIZE: usize = 200;

fn covered(frame: &Frame) -> Vec<bool> {
    frame.rgba.chunks_exact(4).map(|p| p[3] > 127).collect()
}

fn main() {
    if !Renderer::RealityKit.available() {
        println!("skipped: RealityKit offscreen rendering is unavailable here");
        return;
    }
    let mesh = Mesh::load(
        "OBJ",
        b"v -1 -1 0\nv 1 -1 0.5\nv -0.4 1 -0.5\nv 0.2 -0.3 1.3\nf 1 2 3\nf 1 4 2\nf 2 4 3\nf 3 4 1\n",
    )
    .unwrap();
    let mut engine = Engine::new(Path::new("wedge.obj"), "OBJ");
    let mut shoot = |mesh: &Mesh, renderer, camera, double_sided, pins: &[Pin]| {
        engine
            .render(&Shot {
                meshes: &[SceneMesh { mesh, tint: None }],
                pins,
                camera,
                renderer,
                double_sided,
                moving: false,
                size: SIZE,
                cancel: &AtomicBool::new(false),
            })
            .unwrap()
            .unwrap()
    };

    let mut panned = Camera::new(CameraPreset::Default);
    panned.pan(0.1, -0.05);
    panned.zoom(0.8);
    let mut flat = Camera::new(CameraPreset::Front);
    flat.pan(-0.07, 0.04);
    let mut turned = Camera::new(CameraPreset::Left);
    turned.orbit(0.4, 0.3);
    for camera in [panned, flat, turned] {
        let software = shoot(&mesh, Renderer::Software, camera, true, &[]);
        let frame = shoot(&mesh, Renderer::RealityKit, camera, true, &[]);
        assert_eq!((frame.renderer, &frame.note), (Renderer::RealityKit, &None));
        let (a, b) = (covered(&software), covered(&frame));
        let both = a.iter().zip(&b).filter(|(a, b)| **a && **b).count();
        let union = a.iter().zip(&b).filter(|(a, b)| **a || **b).count();
        assert!(
            union > 1000 && both * 100 / union >= 95,
            "{camera:?}: {both}/{union}"
        );
    }

    // Sides follow the toggle, and pins land on the surface.
    let sheet = Mesh::load("OBJ", b"v -1 -1 0\nv 1 -1 0\nv 0 1 0\nf 1 2 3").unwrap();
    for (view, double_sided, visible) in [
        (CameraPreset::Front, false, true),
        (CameraPreset::Back, false, false),
        (CameraPreset::Back, true, true),
    ] {
        let frame = shoot(
            &sheet,
            Renderer::RealityKit,
            Camera::new(view),
            double_sided,
            &[],
        );
        assert_eq!(
            covered(&frame).contains(&true),
            visible,
            "{view:?} {double_sided}"
        );
    }
    let pin = [Pin {
        point: [0., -0.3, 0.],
        color: [255, 0, 0, 255],
    }];
    let front = Camera::new(CameraPreset::Front);
    let frame = shoot(&sheet, Renderer::RealityKit, front, false, &pin);
    assert!(frame.rgba.chunks_exact(4).any(|p| p == [255, 0, 0, 255]));
    let lit = frame
        .rgba
        .chunks_exact(4)
        .find(|p| p[3] == 255 && p[2] > 0 && p[0] < 250)
        .unwrap();
    assert!(
        lit[2] > 80 && lit[2] >= lit[0],
        "unlit or untinted: {lit:?}"
    );
    println!("RealityKit frames match the viewport camera");
}
