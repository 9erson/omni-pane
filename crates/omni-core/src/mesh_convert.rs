//! 3D mesh transcoding (#646) between OBJ, STL, PLY and GLB/glTF in pure
//! Rust, plus USDZ through macOS ModelIO. Geometry only: triangles survive,
//! everything about their appearance does not. Sources are only read, and
//! output goes to a caller-owned stage.

mod usdz;

/// ModelIO's OBJ export of `source`, node transforms applied (viewport).
pub(crate) fn export_obj_with_model_io(source: &Path, out: &Path) -> Result<(), String> {
    usdz::export_obj(source, out)
}

/// Test fixtures: ModelIO writes the container named by `out`'s extension.
#[cfg(all(test, target_os = "macos"))]
pub(crate) fn export_with_model_io(source: &Path, out: &Path) -> Result<(), String> {
    usdz::model_io(source, out)
}

use crate::convert::FormatId;
use crate::model3d::{MESH_LIMIT, Mesh};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::json;
use std::collections::HashMap;
use std::io::{Read as _, Write as _};
use std::path::Path;

pub use usdz::{AVAILABLE as USDZ_AVAILABLE, UNAVAILABLE as USDZ_UNAVAILABLE};

pub const SOURCES: &[FormatId] = &[
    FormatId::Obj,
    FormatId::Stl,
    FormatId::Ply,
    FormatId::Glb,
    FormatId::Gltf,
];

type Point = [f32; 3];

/// A cheap multiplicative hasher for 12-byte point keys: the default SipHash
/// costs more than the dedup itself on half-million-vertex meshes.
#[derive(Default)]
struct PointHasher(u64);

impl std::hash::Hasher for PointHasher {
    fn write_u32(&mut self, v: u32) {
        self.0 = (self.0 ^ u64::from(v)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 ^ u64::from(b)).wrapping_mul(0x100_0000_01B3);
        }
    }

    fn finish(&self) -> u64 {
        self.0 ^ (self.0 >> 31)
    }
}

/// Shared vertices with triangles indexing into them.
struct Indexed {
    vertices: Vec<Point>,
    faces: Vec<[u32; 3]>,
}

impl Indexed {
    fn from(mesh: &Mesh) -> Self {
        let triangles = mesh.triangles();
        let mut seen = HashMap::with_capacity_and_hasher(
            triangles.len(),
            std::hash::BuildHasherDefault::<PointHasher>::default(),
        );
        let mut vertices = Vec::new();
        let faces = mesh
            .triangles()
            .iter()
            .map(|triangle| {
                triangle.map(|point| {
                    // `+ 0.0` folds -0.0 into 0.0.
                    let key = point.map(|v| (v + 0.0).to_bits());
                    *seen.entry(key).or_insert_with(|| {
                        vertices.push(point);
                        (vertices.len() - 1) as u32
                    })
                })
            })
            .collect();
        Self { vertices, faces }
    }

    fn triangle(&self, face: [u32; 3]) -> [Point; 3] {
        face.map(|i| self.vertices[i as usize])
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Summary {
    pub triangles: usize,
    pub vertices: usize,
}

impl Summary {
    pub fn message(self) -> String {
        format!("{} triangles, {} vertices", self.triangles, self.vertices)
    }
}

fn load(source: &Path) -> Result<Mesh, String> {
    let file = std::fs::File::open(source).map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    file.take(MESH_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MESH_LIMIT {
        return Err("Mesh conversion is limited to 16 MiB".into());
    }
    let format = crate::model3d::inspect(source, &bytes, bytes.len() as u64)?.format;
    Mesh::load(format, &bytes).map_err(str::to_owned)
}

/// Convert `source` into the not yet existing `out`. `ascii` picks the text
/// flavor of STL and PLY.
pub fn convert(
    source: &Path,
    out: &Path,
    target: FormatId,
    ascii: bool,
) -> Result<Summary, String> {
    let is_usdz = source
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("usdz"));
    let mesh = if is_usdz {
        // ModelIO reads the package; its OBJ then takes the usual path.
        let folder = out.with_extension("usdz-read");
        std::fs::create_dir(&folder).map_err(|e| e.to_string())?;
        let obj = folder.join("mesh.obj");
        usdz::export_obj(source, &obj)?;
        load(&obj)?
    } else {
        load(source)?
    };
    let indexed = Indexed::from(&mesh);
    let summary = Summary {
        triangles: indexed.faces.len(),
        vertices: indexed.vertices.len(),
    };
    let bytes = match target {
        FormatId::Obj => obj(&indexed),
        FormatId::Stl if ascii => stl_ascii(&indexed),
        FormatId::Stl => stl_binary(&indexed),
        FormatId::Ply => ply(&indexed, ascii),
        FormatId::Glb => glb(&indexed),
        FormatId::Gltf => gltf(&indexed),
        FormatId::Usdz => {
            let folder = out.with_extension("usdz-write");
            std::fs::create_dir(&folder).map_err(|e| e.to_string())?;
            let input = folder.join("mesh.obj");
            std::fs::write(&input, obj(&indexed)).map_err(|e| e.to_string())?;
            usdz::package(&input, out)?;
            return Ok(summary);
        }
        other => return Err(format!("{} is not a mesh format", other.label())),
    };
    let mut file = std::fs::File::create_new(out).map_err(|e| e.to_string())?;
    file.write_all(&bytes).map_err(|e| e.to_string())?;
    Ok(summary)
}

fn line([x, y, z]: Point) -> String {
    format!("{x} {y} {z}")
}

fn obj(mesh: &Indexed) -> Vec<u8> {
    // One format call per line into a pre-sized buffer: large meshes write
    // hundreds of thousands of lines.
    let mut out = String::with_capacity(mesh.vertices.len() * 40 + mesh.faces.len() * 20 + 16);
    out.push_str("# Omni Pane\n");
    for &v in &mesh.vertices {
        let _ = std::fmt::write(&mut out, format_args!("v {} {} {}\n", v[0], v[1], v[2]));
    }
    for &[a, b, c] in &mesh.faces {
        let _ = std::fmt::write(&mut out, format_args!("f {} {} {}\n", a + 1, b + 1, c + 1));
    }
    out.into_bytes()
}

fn normal([a, b, c]: [Point; 3]) -> Point {
    let u: Point = std::array::from_fn(|i| b[i] - a[i]);
    let v: Point = std::array::from_fn(|i| c[i] - a[i]);
    let n = [
        u[1] * v[2] - u[2] * v[1],
        u[2] * v[0] - u[0] * v[2],
        u[0] * v[1] - u[1] * v[0],
    ];
    let length = n[0].hypot(n[1]).hypot(n[2]);
    if length > 0.0 && length.is_finite() {
        n.map(|x| x / length)
    } else {
        [0.0; 3]
    }
}

fn stl_ascii(mesh: &Indexed) -> Vec<u8> {
    let mut out = String::from("solid omni\n");
    for &face in &mesh.faces {
        let triangle = mesh.triangle(face);
        out.push_str(&format!(
            "facet normal {}\nouter loop\n",
            line(normal(triangle))
        ));
        for v in triangle {
            out.push_str(&format!("vertex {}\n", line(v)));
        }
        out.push_str("endloop\nendfacet\n");
    }
    out.push_str("endsolid omni\n");
    out.into_bytes()
}

fn floats(out: &mut Vec<u8>, values: Point) {
    out.extend(values.into_iter().flat_map(f32::to_le_bytes));
}

fn stl_binary(mesh: &Indexed) -> Vec<u8> {
    // The header must not start with "solid", which marks the text flavor.
    let mut out = vec![0; 80];
    out[..9].copy_from_slice(b"Omni Pane");
    out.extend((mesh.faces.len() as u32).to_le_bytes());
    for &face in &mesh.faces {
        let triangle = mesh.triangle(face);
        floats(&mut out, normal(triangle));
        triangle.into_iter().for_each(|v| floats(&mut out, v));
        out.extend([0, 0]);
    }
    out
}

fn ply(mesh: &Indexed, ascii: bool) -> Vec<u8> {
    let kind = if ascii {
        "ascii"
    } else {
        "binary_little_endian"
    };
    let mut out = format!(
        "ply\nformat {kind} 1.0\nelement vertex {}\nproperty float x\nproperty float y\n\
         property float z\nelement face {}\nproperty list uchar uint vertex_indices\nend_header\n",
        mesh.vertices.len(),
        mesh.faces.len()
    )
    .into_bytes();
    for &v in &mesh.vertices {
        if ascii {
            out.extend(format!("{}\n", line(v)).bytes());
        } else {
            floats(&mut out, v);
        }
    }
    for face in &mesh.faces {
        if ascii {
            let [a, b, c] = face;
            out.extend(format!("3 {a} {b} {c}\n").bytes());
        } else {
            out.push(3);
            out.extend(face.iter().flat_map(|i| i.to_le_bytes()));
        }
    }
    out
}

/// The glTF document and its one buffer: positions, then indices.
fn gltf_parts(mesh: &Indexed) -> (serde_json::Value, Vec<u8>) {
    let mut bin = Vec::new();
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for &v in &mesh.vertices {
        for i in 0..3 {
            min[i] = min[i].min(v[i]);
            max[i] = max[i].max(v[i]);
        }
        floats(&mut bin, v);
    }
    let positions = bin.len();
    bin.extend(mesh.faces.iter().flatten().flat_map(|i| i.to_le_bytes()));
    let doc = json!({
        "asset": {"version": "2.0", "generator": "Omni Pane"},
        "scene": 0,
        "scenes": [{"nodes": [0]}],
        "nodes": [{"mesh": 0}],
        "meshes": [{"primitives": [{"attributes": {"POSITION": 0}, "indices": 1}]}],
        "accessors": [
            {"bufferView": 0, "componentType": 5126, "type": "VEC3",
             "count": mesh.vertices.len(), "min": min, "max": max},
            {"bufferView": 1, "componentType": 5125, "type": "SCALAR",
             "count": mesh.faces.len() * 3},
        ],
        "bufferViews": [
            {"buffer": 0, "byteLength": positions, "target": 34962},
            {"buffer": 0, "byteOffset": positions,
             "byteLength": bin.len() - positions, "target": 34963},
        ],
        "buffers": [{"byteLength": bin.len()}],
    });
    (doc, bin)
}

fn gltf(mesh: &Indexed) -> Vec<u8> {
    let (mut doc, bin) = gltf_parts(mesh);
    doc["buffers"][0]["uri"] = format!(
        "data:application/octet-stream;base64,{}",
        STANDARD.encode(bin)
    )
    .into();
    doc.to_string().into_bytes()
}

fn glb(mesh: &Indexed) -> Vec<u8> {
    let (doc, bin) = gltf_parts(mesh);
    let mut json = doc.to_string().into_bytes();
    while json.len() % 4 != 0 {
        json.push(b' ');
    }
    // Both buffer halves are 4-byte units already.
    let total = 12 + 8 + json.len() + 8 + bin.len();
    let mut out = b"glTF".to_vec();
    out.extend(2u32.to_le_bytes());
    out.extend((total as u32).to_le_bytes());
    out.extend((json.len() as u32).to_le_bytes());
    out.extend(b"JSON");
    out.extend(json);
    out.extend((bin.len() as u32).to_le_bytes());
    out.extend(b"BIN\0");
    out.extend(bin);
    out
}

#[cfg(test)]
mod tests;
