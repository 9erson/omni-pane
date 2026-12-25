use super::*;
use crate::model3d::vdb::tests::Fixture;
use crate::model3d::{CameraPreset, inspect, load_viewport_mesh};
use std::sync::Mutex;

/// Storm processes and GPU frames are heavy; one at a time keeps timing sane.
static ONE: Mutex<()> = Mutex::new(());
static GO: AtomicBool = AtomicBool::new(false);

fn one() -> std::sync::MutexGuard<'static, ()> {
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

fn ready(renderer: Renderer) -> bool {
    let ready = renderer.available();
    if !ready {
        eprintln!("skipped: {} is unavailable here", renderer.label());
    }
    ready
}

fn open(path: &Path) -> (Mesh, Engine) {
    let bytes = std::fs::read(path).unwrap();
    let format = inspect(path, &bytes, bytes.len() as u64).unwrap().format;
    let mesh = load_viewport_mesh(path, format, &bytes).unwrap();
    (mesh, Engine::new(path, format))
}

fn shoot(engine: &mut Engine, mesh: &Mesh, renderer: Renderer, camera: Camera) -> Frame {
    engine
        .render(&Shot {
            meshes: &[SceneMesh { mesh, tint: None }],
            pins: &[],
            camera,
            renderer,
            double_sided: true,
            moving: false,
            size: 200,
            cancel: &GO,
        })
        .unwrap()
        .unwrap()
}

fn covered(frame: &[u8]) -> Vec<bool> {
    frame.chunks_exact(4).map(|p| p[3] > 127).collect()
}

fn overlap(a: &[u8], b: &[u8]) -> usize {
    let (a, b) = (covered(a), covered(b));
    let count = |f: fn(bool, bool) -> bool| a.iter().zip(&b).filter(|(a, b)| f(**a, **b)).count();
    let union = count(|a, b| a || b);
    assert!(union > 1000, "{union}");
    count(|a, b| a && b) * 100 / union
}

fn mean(frame: &[u8]) -> [f32; 3] {
    let solid: Vec<_> = frame.chunks_exact(4).filter(|p| p[3] > 200).collect();
    assert!(!solid.is_empty());
    std::array::from_fn(|i| solid.iter().map(|p| f32::from(p[i])).sum::<f32>() / solid.len() as f32)
}

fn cameras() -> [Camera; 3] {
    let mut panned = Camera::new(CameraPreset::Default);
    panned.pan(0.1, -0.05);
    panned.zoom(0.8);
    let mut flat = Camera::new(CameraPreset::Front);
    flat.pan(-0.07, 0.04);
    let mut turned = Camera::new(CameraPreset::Left);
    turned.orbit(0.4, 0.3);
    [panned, flat, turned]
}

/// Asymmetric in every axis, so mirrored or shifted cameras cannot pass.
const WEDGE: &str = "v -1 -1 0\nv 1 -1 0.5\nv -0.4 1 -0.5\nv 0.2 -0.3 1.3\n\
    f 1 2 3\nf 1 4 2\nf 2 4 3\nf 3 4 1\n";

#[test]
fn the_plan_follows_content_motion_and_availability() {
    let all = |_: Renderer| true;
    let no_storm = |r: Renderer| r != Renderer::Storm;
    let fog = |volume| Look::Fog {
        grid: "density".into(),
        volume,
    };
    use Renderer::*;
    for (wanted, look, moving, drawn, settled) in [
        (Automatic, Look::Surface, false, Automatic, true),
        (Automatic, Look::Surface, true, Automatic, true),
        (Automatic, Look::Materials(1), false, Storm, true),
        (Automatic, fog(true), false, Storm, true),
        (Automatic, fog(true), true, Automatic, false),
        (Automatic, fog(false), false, Automatic, true),
        (Storm, Look::Surface, false, Storm, true),
        (Storm, Look::Surface, true, Automatic, false),
        (RayTraced, Look::Surface, true, RayTraced, false),
        (RealityKit, Look::Surface, true, RealityKit, true),
        (Wireframe, Look::Materials(2), true, Wireframe, true),
    ] {
        let (r, s, note) = plan(wanted, &look, moving, all);
        assert_eq!((r, s), (drawn, settled), "{wanted:?} {look:?} {moving}");
        assert!(note.is_none());
    }
    let (drawn, settled, note) = plan(Storm, &Look::Surface, false, no_storm);
    assert_eq!((drawn, settled), (Automatic, true));
    assert!(note.unwrap().contains("OpenUSD Storm is not available"));
    // The default never complains about a renderer nobody asked for.
    let (drawn, _, note) = plan(Automatic, &Look::Materials(1), false, no_storm);
    assert_eq!((drawn, note), (Automatic, None));
    assert!(omission(&Look::Materials(1), Automatic).is_some());
    assert!(omission(&Look::Materials(1), Storm).is_none());
    assert!(omission(&fog(false), Storm).is_some());
}

#[test]
fn storm_and_ray_tracing_match_the_software_camera() {
    let _one = one();
    let dir = tempfile::tempdir().unwrap();
    let obj = dir.path().join("wedge.obj");
    std::fs::write(&obj, WEDGE).unwrap();
    let (mesh, mut engine) = open(&obj);
    for renderer in [Renderer::RayTraced, Renderer::Storm] {
        if !ready(renderer) {
            continue;
        }
        for camera in cameras() {
            let software = shoot(&mut engine, &mesh, Renderer::Software, camera);
            let frame = shoot(&mut engine, &mesh, renderer, camera);
            assert_eq!(frame.note, None);
            assert_eq!((frame.renderer, frame.settled), (renderer, true));
            let overlap = overlap(&software.rgba, &frame.rgba);
            assert!(overlap >= 95, "{renderer:?} {camera:?}: {overlap}%");
        }
    }
}

#[test]
fn ray_tracing_casts_shadows_and_honors_sides_pins_and_motion() {
    let _one = one();
    if !ready(Renderer::RayTraced) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let obj = dir.path().join("floor.obj");
    // A floor facing the camera, and a floor with a blocker between it and
    // the light, outside the view of the floor's right half.
    let floor = "v -1 -1 0\nv 1 -1 0\nv 1 1 0\nv -1 1 0\nf 1 2 3 4\n";
    let blocker = "v -1.2 0.2 0.6\nv 0 0.2 0.6\nv 0 1.4 0.6\nv -1.2 1.4 0.6\n";
    std::fs::write(&obj, format!("{floor}{blocker}f 5 6 7 8\n")).unwrap();
    let (mesh, mut engine) = open(&obj);
    let camera = Camera::new(CameraPreset::Front);
    let frame = shoot(&mut engine, &mesh, Renderer::RayTraced, camera);
    // Scan the floor right of and below the blocker: some of it is in shadow.
    let values: Vec<u8> = (0..200 * 200)
        .filter(|i| i % 200 > 102 && i / 200 > 60 && i / 200 < 140)
        .filter(|i| frame.rgba[i * 4 + 3] == 255)
        .map(|i| frame.rgba[i * 4])
        .collect();
    let (dark, light) = (values.iter().min().unwrap(), values.iter().max().unwrap());
    assert!(light - dark > 40, "no shadow: {dark}..{light}");

    let shot = |view, double_sided, moving, pins| Shot {
        meshes: Box::leak(Box::new([SceneMesh {
            mesh: Box::leak(Box::new(
                Mesh::load("OBJ", b"v -1 -1 0\nv 1 -1 0\nv 0 1 0\nf 1 2 3").unwrap(),
            )),
            tint: None,
        }])),
        pins,
        camera: Camera::new(view),
        renderer: Renderer::RayTraced,
        double_sided,
        moving,
        size: 128,
        cancel: &GO,
    };
    use CameraPreset::{Back, Front};
    for (view, double_sided, visible) in [
        (Front, false, true),
        (Back, false, false),
        (Back, true, true),
    ] {
        let frame = engine
            .render(&shot(view, double_sided, false, &[]))
            .unwrap()
            .unwrap();
        let drawn = covered(&frame.rgba).contains(&true);
        assert_eq!(drawn, visible, "{view:?} {double_sided}");
    }
    let pin = [Pin {
        point: [0., -0.3, 0.],
        color: [255, 0, 0, 255],
    }];
    let moving = engine
        .render(&shot(Front, true, true, &pin))
        .unwrap()
        .unwrap();
    assert!(!moving.settled && moving.renderer == Renderer::RayTraced);
    assert!(moving.rgba.chunks_exact(4).any(|p| p == [255, 0, 0, 255]));
}

const RED: &str = r#"#usda 1.0
(
 upAxis = "Z"
)
def Xform "root" {
  double3 xformOp:translate = (10, 0, 0)
  uniform token[] xformOpOrder = ["xformOp:translate"]
  def Mesh "quad" (
    prepend apiSchemas = ["MaterialBindingAPI"]
  ) {
    rel material:binding = </root/Paint>
    int[] faceVertexCounts = [3,3]
    int[] faceVertexIndices = [0,1,2,0,2,3]
    point3f[] points = [(0,0,0),(1,0,0),(1,1,0.5),(0,1.4,0)]
    uniform token subdivisionScheme = "none"
  }
  def Material "Paint" {
    token outputs:surface.connect = </root/Paint/Shader.outputs:surface>
    def Shader "Shader" {
      uniform token info:id = "UsdPreviewSurface"
      color3f inputs:diffuseColor = (0.9, 0.02, 0.02)
      token outputs:surface
    }
  }
}
"#;

#[test]
fn storm_shades_usd_materials_in_place_and_stays_offline() {
    let _one = one();
    if !ready(Renderer::Storm) {
        return;
    }
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    server.set_nonblocking(true).unwrap();
    let address = server.local_addr().unwrap();
    let dir = tempfile::tempdir().unwrap();
    // Quotes, spaces and an at sign must survive as an asset path.
    let path = dir.path().join("red @ \"desk\".usda");
    let source = format!(
        "{RED}def Xform \"far\" (\n prepend references = @http://{address}/x.usda@\n) {{\n}}\n"
    );
    std::fs::write(&path, &source).unwrap();
    let (mesh, mut engine) = open(&path);
    for camera in cameras() {
        let software = shoot(&mut engine, &mesh, Renderer::Software, camera);
        let frame = shoot(&mut engine, &mesh, Renderer::Storm, camera);
        assert_eq!((frame.renderer, frame.note), (Renderer::Storm, None));
        assert!(overlap(&software.rgba, &frame.rgba) >= 94, "{camera:?}");
        let [r, g, b] = mean(&frame.rgba);
        assert!(r > 2. * g && r > 2. * b, "not red: {r} {g} {b}");
    }
    assert!(server.accept().is_err(), "Storm opened a connection");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), source);
}

const METALS: &str = r#"<?xml version="1.0"?>
<materialx version="1.38">
  <standard_surface name="SR_gold" type="surfaceshader">
    <input name="base_color" type="color3" value="0.944, 0.6, 0.1" />
    <input name="metalness" type="float" value="1" />
    <input name="specular_roughness" type="float" value="0.4" />
  </standard_surface>
  <surfacematerial name="Gold" type="material">
    <input name="surfaceshader" type="surfaceshader" nodename="SR_gold" />
  </surfacematerial>
  <standard_surface name="SR_blue" type="surfaceshader">
    <input name="base_color" type="color3" value="0.02, 0.05, 0.9" />
  </standard_surface>
  <surfacematerial name="Blue" type="material">
    <input name="surfaceshader" type="surfaceshader" nodename="SR_blue" />
  </surfacematerial>
</materialx>
"#;

#[test]
fn materialx_materials_render_on_spheres_through_storm() {
    let _one = one();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("metals.mtlx");
    std::fs::write(&path, METALS).unwrap();
    let (mesh, mut engine) = open(&path);
    assert!(!mesh.is_asset_geometry());
    let camera = Camera::new(CameraPreset::Front);
    // Without Storm the shapes still show, and say what is missing.
    let plain = shoot(&mut engine, &mesh, Renderer::Software, camera);
    assert!(plain.note.unwrap().contains("Storm shades MaterialX"));
    if !ready(Renderer::Storm) {
        return;
    }
    // The default renderer goes to Storm by itself.
    let frame = shoot(&mut engine, &mesh, Renderer::Automatic, camera);
    assert_eq!((frame.renderer, frame.note), (Renderer::Storm, None));
    assert!(overlap(&plain.rgba, &frame.rgba) >= 94);
    let half = |left: bool| -> Vec<u8> {
        (0..200 * 200)
            .filter(|i| (i % 200 < 100) == left)
            .flat_map(|i| frame.rgba[i * 4..][..4].to_vec())
            .collect()
    };
    let ([r, _, b], [r2, _, b2]) = (mean(&half(true)), mean(&half(false)));
    let materials = [(r, b), (r2, b2)];
    assert!(
        materials.iter().any(|(r, b)| *r > b * 1.5) && materials.iter().any(|(r, b)| *b > r * 1.5),
        "gold and blue: {materials:?}"
    );
}

#[test]
fn openvdb_fog_renders_as_a_volume_and_falls_back_to_its_isosurface() {
    let _one = one();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ball.vdb");
    let fog = Fixture {
        level_set: false,
        ..Default::default()
    };
    std::fs::write(&path, fog.bytes()).unwrap();
    let (mesh, mut engine) = open(&path);
    let camera = Camera::new(CameraPreset::Default);
    let surface = shoot(&mut engine, &mesh, Renderer::Software, camera);
    assert!(surface.note.unwrap().contains("Isosurface"));
    if !ready(Renderer::Storm) {
        return;
    }
    let frame = shoot(&mut engine, &mesh, Renderer::Automatic, camera);
    assert_eq!((frame.renderer, frame.note), (Renderer::Storm, None));
    // Dense in the middle, fading outward: no mesh looks like that.
    let alpha = |x: usize, y: usize| frame.rgba[(y * 200 + x) * 4 + 3];
    assert!(alpha(100, 100) > 150, "{}", alpha(100, 100));
    let partial = frame
        .rgba
        .chunks_exact(4)
        .filter(|p| (10..150).contains(&p[3]))
        .count();
    assert!(partial > 1000, "{partial}");
    assert_eq!(alpha(3, 3), 0);
    // While dragging, the isosurface stands in.
    let dragged = engine
        .render(&Shot {
            meshes: &[SceneMesh {
                mesh: &mesh,
                tint: None,
            }],
            pins: &[],
            camera,
            renderer: Renderer::Automatic,
            double_sided: true,
            moving: true,
            size: 64,
            cancel: &GO,
        })
        .unwrap()
        .unwrap();
    assert!(!dragged.settled && dragged.renderer != Renderer::Storm);

    // Storm's reader refuses older files; the surface still shows, honestly.
    let old = dir.path().join("old.vdb");
    let bytes = Fixture {
        version: 220,
        ..fog
    }
    .bytes();
    std::fs::write(&old, bytes).unwrap();
    let (mesh, mut engine) = open(&old);
    let frame = shoot(&mut engine, &mesh, Renderer::Automatic, camera);
    assert_ne!(frame.renderer, Renderer::Storm);
    assert!(frame.note.unwrap().contains("Isosurface"));
}

#[test]
fn a_failing_renderer_hands_over_to_scenekit_and_says_why() {
    let _one = one();
    if !ready(Renderer::Storm) {
        return;
    }
    let mesh = Mesh::load("OBJ", WEDGE.as_bytes()).unwrap();
    // The file vanished after its geometry loaded.
    let mut engine = Engine::new(Path::new("/nonexistent/gone.usda"), "USDA");
    let frame = shoot(
        &mut engine,
        &mesh,
        Renderer::Storm,
        Camera::new(CameraPreset::Default),
    );
    assert_ne!(frame.renderer, Renderer::Storm);
    assert!(frame.note.is_some());
    assert!(covered(&frame.rgba).contains(&true));
}

#[test]
fn storm_folders_go_away_with_the_engine() {
    let _one = one();
    if !ready(Renderer::Storm) {
        return;
    }
    let mesh = Mesh::load("OBJ", WEDGE.as_bytes()).unwrap();
    let meshes = [SceneMesh {
        mesh: &mesh,
        tint: None,
    }];
    let storm = storm::Storm::new(Path::new("/x.obj"), "OBJ", &meshes, &GO).unwrap();
    let folder = storm.folder().to_owned();
    assert!(folder.is_dir());
    drop(storm);
    assert!(!folder.exists());
}

#[test]
fn a_cancelled_frame_is_dropped_without_blaming_the_renderer() {
    let _one = one();
    if !ready(Renderer::Storm) {
        return;
    }
    let mesh = Mesh::load("OBJ", WEDGE.as_bytes()).unwrap();
    let mut engine = Engine::new(Path::new("/x.obj"), "OBJ");
    let camera = Camera::new(CameraPreset::Default);
    let stopped = engine.render(&Shot {
        meshes: &[SceneMesh {
            mesh: &mesh,
            tint: None,
        }],
        pins: &[],
        camera,
        renderer: Renderer::Storm,
        double_sided: true,
        moving: false,
        size: 64,
        cancel: &AtomicBool::new(true),
    });
    assert!(stopped.unwrap().is_none());
    let frame = shoot(&mut engine, &mesh, Renderer::Storm, camera);
    assert_eq!((frame.renderer, frame.note), (Renderer::Storm, None));
}

/// `OMNI_MODEL=file OMNI_RENDERER=storm OMNI_OUT=out.png cargo test … --ignored`
#[test]
#[ignore = "renders the file named by OMNI_MODEL"]
fn render_a_file() {
    let path = PathBuf::from(std::env::var("OMNI_MODEL").unwrap());
    let renderer = std::env::var("OMNI_RENDERER").unwrap_or_default();
    let renderer = serde_json::from_value(renderer.into()).unwrap();
    let (mesh, mut engine) = open(&path);
    let mut camera = Camera::new(CameraPreset::Default);
    camera.orbit(0.2, -0.2);
    for _ in 0..2 {
        let start = std::time::Instant::now();
        let frame = engine
            .render(&Shot {
                meshes: &[SceneMesh {
                    mesh: &mesh,
                    tint: None,
                }],
                pins: &[],
                camera,
                renderer,
                double_sided: false,
                moving: false,
                size: 640,
                cancel: &GO,
            })
            .unwrap()
            .unwrap();
        println!(
            "{} {:?} {:?} {} triangles",
            frame.renderer.label(),
            start.elapsed(),
            frame.note,
            mesh.triangle_count()
        );
        image::RgbaImage::from_raw(640, 640, frame.rgba)
            .unwrap()
            .save(std::env::var("OMNI_OUT").unwrap())
            .unwrap();
    }
}
