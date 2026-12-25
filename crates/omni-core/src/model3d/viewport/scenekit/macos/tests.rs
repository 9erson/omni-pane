use super::*;
use crate::model3d::{CameraPreset, Mesh, render_scene};

fn covered(frame: &[u8]) -> Vec<bool> {
    frame.chunks_exact(4).map(|p| p[3] > 127).collect()
}

/// An asymmetric triangle, so a flipped or shifted projection cannot pass.
fn mesh() -> Mesh {
    Mesh::load("OBJ", b"v -1 -1 0\nv 1 -1 0.5\nv -0.4 1 -0.5\nf 1 2 3").unwrap()
}

#[test]
fn scenekit_frames_match_the_software_camera() {
    let mesh = mesh();
    let scene = [SceneMesh {
        mesh: &mesh,
        tint: None,
    }];
    for preset in [CameraPreset::Default, CameraPreset::Front] {
        let mut camera = Camera::new(preset);
        camera.pan(0.1, -0.05);
        camera.zoom(0.8);
        let software = covered(&render_scene(&scene, &[], camera, true, false, 200).unwrap());
        let native = covered(&render_scenekit(&scene, &[], camera, true, false, 200).unwrap());
        let union = software.iter().zip(&native).filter(|(a, b)| **a || **b);
        let both = software.iter().zip(&native).filter(|(a, b)| **a && **b);
        let (union, both) = (union.count(), both.count());
        assert!(union > 1000, "{preset:?}: {union}");
        assert!(both * 100 / union >= 95, "{preset:?}: {both}/{union}");
    }
}

#[test]
fn scenekit_honors_sides_wireframe_and_pins() {
    let mesh = mesh();
    let scene = [SceneMesh {
        mesh: &mesh,
        tint: None,
    }];
    let count = |camera, sided, wire| {
        covered(&render_scenekit(&scene, &[], camera, sided, wire, 128).unwrap())
            .into_iter()
            .filter(|c| *c)
            .count()
    };
    let back = Camera::new(CameraPreset::Back);
    assert_eq!(count(back, false, false), 0);
    let solid = count(back, true, false);
    assert!(solid > 500, "{solid}");
    let wire = count(back, true, true);
    assert!(wire > 0 && wire < solid / 2, "{wire} of {solid}");
    let pin = Pin {
        point: mesh.center(),
        color: [255, 0, 0, 255],
    };
    let front = Camera::new(CameraPreset::Front);
    let frame = render_scenekit(&scene, &[pin], front, true, false, 128).unwrap();
    assert!(
        frame
            .chunks_exact(4)
            .any(|p| p[0] > 200 && p[1] < 60 && p[2] < 60)
    );
}

#[test]
fn nearer_geometry_occludes_in_both_projections() {
    let near = Mesh::load("OBJ", b"v -1 -1 0.5\nv 1 -1 0.5\nv 0 1 0.5\nf 1 2 3").unwrap();
    let far = Mesh::load("OBJ", b"v -1 -1 -0.5\nv 1 -1 -0.5\nv 0 1 -0.5\nf 1 2 3").unwrap();
    let red = [255, 0, 0, 255];
    let green = [0, 255, 0, 255];
    let mut perspective = Camera::new(CameraPreset::Front);
    perspective.orbit(0., 0.);
    for camera in [Camera::new(CameraPreset::Front), perspective] {
        // Either draw order: depth decides, not submission.
        for order in [[(&near, red), (&far, green)], [(&far, green), (&near, red)]] {
            let scene = order.map(|(mesh, tint)| SceneMesh {
                mesh,
                tint: Some(tint),
            });
            let frame = render_scenekit(&scene, &[], camera, true, false, 100).unwrap();
            let center = &frame[(50 * 100 + 50) * 4..][..4];
            assert!(center[0] > center[1], "{camera:?}: {center:?}");
        }
    }
}
