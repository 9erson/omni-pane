//! OpenUSD's Storm renderer through `/usr/bin/usdrecord`, which macOS ships.
//! One process per frame, with networking denied by the engine runner. Storm
//! is what shades USD materials, MaterialX and OpenVDB volumes. The scene is
//! prepared once in a private folder; each frame only adds a camera.
use crate::model3d::materialx;
use crate::model3d::mesh::Look;
use crate::model3d::viewport::{Camera, SceneMesh, scene_bounds, unpremultiply};
use crate::tools::{ToolCommand, ToolId, ToolLimits};
use std::fmt::Write as _;
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const LIMITS: ToolLimits = ToolLimits {
    timeout: Duration::from_secs(30),
    max_output_bytes: 512 * 1024 * 1024,
};
/// Storm marches volumes in fixed world-space steps, so every volume is
/// brought to this radius first.
const FOG_RADIUS: f32 = 10.;
const FOG_LIGHT: f32 = 4000.;

/// Storm needs both the system tool and the sandbox that keeps it offline.
pub fn available() -> bool {
    static FOUND: OnceLock<bool> = OnceLock::new();
    *FOUND.get_or_init(|| {
        ToolCommand::isolated()
            && [ToolId::UsdRecord, ToolId::UsdTree, ToolId::UsdCat]
                .into_iter()
                .all(|tool| ToolCommand::system(tool).is_ok())
    })
}

pub struct Storm {
    folder: tempfile::TempDir,
    /// Everything but the camera, as USD text.
    scene: String,
    center: [f32; 3],
    radius: f32,
    /// The asset brings its own lights.
    lit: bool,
}

fn run(
    tool: ToolId,
    args: &[&std::ffi::OsStr],
    out: Option<&Path>,
    cancel: &AtomicBool,
) -> Result<String, String> {
    let mut command = ToolCommand::system(tool)
        .map_err(|e| e.to_string())?
        .args(args);
    if let Some(out) = out {
        command = command.output(out);
    }
    let output = command
        .run(&LIMITS, &|| cancel.load(Ordering::Relaxed))
        .map_err(|e| e.to_string())?;
    // The USD tools report many failures without a failing exit status.
    if output.stderr.contains("Could not open OpenVDB file") {
        return Err("OpenUSD Storm cannot read this OpenVDB file".into());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// A USD asset path literal.
fn asset(path: &Path) -> Result<String, String> {
    let text = path.to_str().ok_or("The file path is not UTF-8")?;
    if text.contains("@@@") || text.contains(char::is_control) {
        return Err("OpenUSD cannot open this file name".into());
    }
    Ok(format!("@@@{text}@@@"))
}

/// Prim names by type from `usdtree`: `|--Gold [def Material]`.
fn prims<'t>(tree: &'t str, wanted: impl Fn(&str) -> bool) -> Vec<&'t str> {
    tree.lines()
        .filter_map(|line| {
            let (name, kind) = line.split_once("--")?.1.split_once(" [")?;
            let kind = kind.split([']', ',']).next()?.strip_prefix("def ")?;
            wanted(kind.trim()).then_some(name)
        })
        .collect()
}

impl Storm {
    pub fn new(
        path: &Path,
        format: &str,
        meshes: &[SceneMesh<'_>],
        cancel: &AtomicBool,
    ) -> Result<Self, String> {
        let (center, radius) = scene_bounds(meshes)?;
        let folder = tempfile::tempdir().map_err(|e| e.to_string())?;
        let own = meshes.first().ok_or("Nothing to draw")?;
        let mut layers = Vec::new();
        let mut body = String::new();
        let mut lit = false;
        let mut unit = 1.;
        let mut rest = meshes;
        match &own.mesh.look {
            Look::Fog { grid, volume: true } => {
                unit = FOG_RADIUS / radius;
                rest = &meshes[1..];
                body += &volume(path, grid, own)?;
                body += &fog_lights(center, radius);
            }
            Look::Materials(count) => {
                rest = &meshes[1..];
                body += &spheres(path, *count, cancel)?;
            }
            Look::Surface if matches!(format, "USD" | "USDA" | "USDC" | "USDZ") => {
                rest = &meshes[1..];
                layers.push(asset(path)?);
                let tree = run(
                    ToolId::UsdTree,
                    &["--flatten".as_ref(), path.as_ref()],
                    None,
                    cancel,
                )?;
                lit = !prims(&tree, |kind| kind.ends_with("Light")).is_empty();
            }
            _ => {}
        }
        for (i, item) in rest.iter().enumerate() {
            let text = folder.path().join(format!("mesh{i}.usda"));
            let binary = folder.path().join(format!("mesh{i}.usdc"));
            std::fs::write(&text, mesh_usda(item)).map_err(|e| e.to_string())?;
            // Text is slow to parse again for every frame.
            run(
                ToolId::UsdCat,
                &[text.as_ref(), "--out".as_ref(), binary.as_ref()],
                Some(&binary),
                cancel,
            )?;
            if !binary.is_file() {
                return Err("OpenUSD could not prepare the mesh".into());
            }
            let _ = std::fs::remove_file(&text);
            let _ = write!(
                body,
                " def \"Mesh{i}\" (\n  prepend references = {}\n ) {{\n }}\n",
                asset(&binary)?
            );
        }
        if !lit {
            let sky = folder.path().join("sky.png");
            studio().save(&sky).map_err(|e| e.to_string())?;
            let _ = write!(
                body,
                " def DomeLight \"Sky\" {{\n  float inputs:intensity = 1\n  \
                 asset inputs:texture:file = {}\n  \
                 token inputs:texture:format = \"latlong\"\n }}\n",
                asset(&sky)?
            );
        }
        let scene = format!(
            "#usda 1.0\n(\n upAxis = \"Y\"\n subLayers = [{}]\n)\n\
             def Xform \"OmniPaneStage\" {{\n \
             double3 xformOp:scale = ({unit},{unit},{unit})\n \
             uniform token[] xformOpOrder = [\"xformOp:scale\"]\n{body}}}\n",
            layers.join(",")
        );
        Ok(Self {
            folder,
            scene,
            center: center.map(|v| v * unit),
            radius: radius * unit,
            lit,
        })
    }

    #[cfg(test)]
    pub fn folder(&self) -> &Path {
        self.folder.path()
    }

    pub fn render(
        &self,
        camera: Camera,
        size: usize,
        cancel: &AtomicBool,
    ) -> Result<Vec<u8>, String> {
        let scene = self.folder.path().join("frame.usda");
        let out = self.folder.path().join("frame.png");
        let _ = std::fs::remove_file(&out);
        let lens = lens(camera, self.center, self.radius);
        std::fs::write(&scene, format!("{}{lens}", self.scene)).map_err(|e| e.to_string())?;
        let width = size.to_string();
        let mut args: Vec<&std::ffi::OsStr> = [
            "--camera",
            "/OmniPaneCamera",
            "--complexity",
            "high",
            "--purposes",
            "render",
            "--imageWidth",
            &width,
        ]
        .map(AsRef::as_ref)
        .to_vec();
        if self.lit {
            args.push("--disableCameraLight".as_ref());
        }
        args.extend([scene.as_os_str(), out.as_os_str()]);
        run(ToolId::UsdRecord, &args, Some(&out), cancel)?;
        let image = image::open(&out).map_err(|_| "OpenUSD Storm produced no frame")?;
        let image = image.into_rgba8();
        if image.dimensions() != (size as u32, size as u32) {
            return Err("OpenUSD Storm produced an unexpected frame size".into());
        }
        let mut frame = image.into_raw();
        unpremultiply(&mut frame);
        Ok(frame)
    }
}

/// The viewport camera as a USD camera over the root layer's world space.
fn lens(camera: Camera, center: [f32; 3], radius: f32) -> String {
    let [x, y, z] = camera.axes();
    let target = camera.target();
    let (scale, [px, py], perspective) = camera.lens();
    let distance = if perspective { 3. } else { 50. };
    let eye: [f32; 3] = std::array::from_fn(|i| center[i] + radius * (target[i] + z[i] * distance));
    // Apertures and focal length are tenths of a world unit. A perspective
    // frame only depends on their ratio.
    let (focal, aperture) = if perspective {
        (50., 2. * 50. / (2.7 * scale))
    } else {
        (50., 10. * 2. * radius / (0.9 * scale))
    };
    let row = |v: [f32; 3], w: u8| format!("({},{},{},{w})", v[0], v[1], v[2]);
    format!(
        "def Camera \"OmniPaneCamera\" {{\n \
         token projection = \"{}\"\n \
         float focalLength = {focal}\n \
         float horizontalAperture = {aperture}\n \
         float verticalAperture = {aperture}\n \
         float horizontalApertureOffset = {}\n \
         float verticalApertureOffset = {}\n \
         float2 clippingRange = ({},{})\n \
         matrix4d xformOp:transform = ({},{},{},{})\n \
         uniform token[] xformOpOrder = [\"xformOp:transform\"]\n}}\n",
        if perspective {
            "perspective"
        } else {
            "orthographic"
        },
        -px * aperture,
        py * aperture,
        0.05 * radius,
        100. * radius,
        row(x, 0),
        row(y, 0),
        row(z, 0),
        row(eye, 1),
    )
}

fn volume(path: &Path, grid: &str, own: &SceneMesh<'_>) -> Result<String, String> {
    if grid.contains(['"', '\\']) || grid.contains(char::is_control) {
        return Err("OpenUSD cannot address this OpenVDB grid name".into());
    }
    let (min, max) = own.mesh.bounds();
    let corner = |[x, y, z]: [f32; 3]| format!("({x},{y},{z})");
    Ok(format!(
        " def Volume \"Fog\" {{\n  float3[] extent = [{},{}]\n  \
         rel field:density = </OmniPaneStage/Fog/Density>\n  \
         def OpenVDBAsset \"Density\" {{\n   asset filePath = {}\n   \
         token fieldName = \"{grid}\"\n   token fieldDataType = \"float\"\n  }}\n }}\n",
        corner(min),
        corner(max),
        asset(path)?
    ))
}

/// Storm's volume shader scatters light from point lights only, and little of
/// it, so fog needs strong ones to read on a dark background.
fn fog_lights(center: [f32; 3], radius: f32) -> String {
    [[-1.5f32, 2., 2.], [2., 1., -1.5]]
        .iter()
        .enumerate()
        .map(|(i, from)| {
            let [x, y, z]: [f32; 3] = std::array::from_fn(|c| center[c] + from[c] * radius);
            format!(
                " def SphereLight \"Lamp{i}\" {{\n  bool treatAsPoint = 1\n  \
                 float inputs:intensity = {FOG_LIGHT}\n  bool inputs:normalize = 1\n  \
                 double3 xformOp:translate = ({x},{y},{z})\n  \
                 uniform token[] xformOpOrder = [\"xformOp:translate\"]\n }}\n"
            )
        })
        .collect()
}

fn spheres(path: &Path, count: usize, cancel: &AtomicBool) -> Result<String, String> {
    let tree = run(ToolId::UsdTree, &[path.as_ref()], None, cancel)?;
    let names = prims(&tree, |kind| kind == "Material");
    if names.is_empty() {
        return Err("OpenUSD found no material in this MaterialX file".into());
    }
    let shape = materialx::sphere_usda();
    let mut body = format!(
        " def \"Look\" (\n  prepend references = {}</MaterialX>\n ) {{\n }}\n",
        asset(path)?
    );
    for (i, name) in names.iter().take(count).enumerate() {
        let [x, y, z] = materialx::center(i, count);
        let _ = write!(
            body,
            " def Mesh \"Sphere{i}\" (\n  prepend apiSchemas = [\"MaterialBindingAPI\"]\n ) {{\n  \
             rel material:binding = </OmniPaneStage/Look/Materials/{name}>\n  \
             double3 xformOp:translate = ({x},{y},{z})\n  \
             uniform token[] xformOpOrder = [\"xformOp:translate\"]\n{shape} }}\n"
        );
    }
    Ok(body)
}

fn mesh_usda(item: &SceneMesh<'_>) -> String {
    let count = item.mesh.triangles.len();
    let [r, g, b, _] = item
        .tint
        .unwrap_or([155, 200, 248, 255])
        .map(|v| (f32::from(v) / 255.).powf(2.2));
    let mut out = format!(
        "#usda 1.0\n(\n defaultPrim = \"Mesh\"\n)\ndef Mesh \"Mesh\" {{\n \
         uniform token subdivisionScheme = \"none\"\n \
         color3f[] primvars:displayColor = [({r},{g},{b})]\n int[] faceVertexCounts = ["
    );
    out += &vec!["3"; count].join(",");
    out += "]\n int[] faceVertexIndices = [";
    for i in 0..count * 3 {
        let _ = write!(out, "{}{i}", if i == 0 { "" } else { "," });
    }
    out += "]\n point3f[] points = [";
    for (i, [x, y, z]) in item.mesh.triangles.iter().flatten().enumerate() {
        let _ = write!(out, "{}({x},{y},{z})", if i == 0 { "" } else { "," });
    }
    out += "]\n}\n";
    out
}

/// A soft studio: bright overhead, two side panels, a dim floor. Metals need
/// something to reflect.
fn studio() -> image::RgbImage {
    image::RgbImage::from_fn(256, 128, |x, y| {
        let up = 1. - y as f32 / 127.;
        let base = 40. + 150. * up * up;
        let panel = |at: f32| {
            let across = (x as f32 / 256. - at).abs();
            (0.35..0.8).contains(&up) && across < 0.07
        };
        let value = if panel(0.3) || panel(0.72) {
            255.
        } else {
            base
        };
        image::Rgb([value as u8; 3])
    })
}
