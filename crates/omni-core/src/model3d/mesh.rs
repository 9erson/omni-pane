//! Geometry only. No paths, file handles or URI resolution.

/// Lightweight summary produced by [`inspect_obj_header`] without parsing
/// floating-point coordinates or allocating triangles.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ObjHeader {
    pub vertices: usize,
    pub faces: usize,
    pub bytes: usize,
}

/// Fast single-pass scan of an OBJ byte slice counting `v ` vertex lines and
/// `f ` face lines so the UI can show mesh size immediately before full parse.
pub fn inspect_obj_header(bytes: &[u8]) -> ObjHeader {
    let mut header = ObjHeader {
        bytes: bytes.len(),
        ..ObjHeader::default()
    };
    let mut at = 0usize;
    while at < bytes.len() {
        let end = memchr::memchr(b'\n', &bytes[at..]).map_or(bytes.len(), |rel| at + rel);
        let line = &bytes[at..end];
        if line.starts_with(b"v ") || line.starts_with(b"v\t") {
            header.vertices += 1;
        } else if line.starts_with(b"f ") || line.starts_with(b"f\t") {
            header.faces += 1;
        }
        at = end.saturating_add(1);
    }
    header
}
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::Value;
use std::borrow::Cow;

pub const MESH_LIMIT: u64 = 16 * 1024 * 1024;
pub(super) const MAX_TRIANGLES: usize = 200_000;
const MAX_VERTICES: usize = 3 * MAX_TRIANGLES;
type Point = [f32; 3];
#[derive(Default)]
pub struct Mesh {
    pub(super) center: Point,
    pub(super) radius: f32,
    pub(super) min: Point,
    pub(super) max: Point,
    pub(super) triangles: Vec<[Point; 3]>,
    pub(super) look: Look,
    /// Unique per loaded mesh, so uploaded scenes know when to rebuild.
    pub(super) id: u64,
}

/// What the triangles stand for, beyond their shape.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum Look {
    /// The asset's own surface.
    #[default]
    Surface,
    /// An isosurface of the named fog grid; `volume` when Storm can draw the
    /// real volume from the file.
    Fog { grid: String, volume: bool },
    /// One preview sphere per material of a MaterialX document.
    Materials(usize),
}

impl Mesh {
    /// glTF node transforms and instances are applied.
    pub fn load(format: &str, bytes: &[u8]) -> Result<Self, &'static str> {
        if bytes.len() as u64 > MESH_LIMIT {
            return Err("Viewport limit is 16 MiB.");
        }
        Self::read(format, bytes)
    }

    /// The OBJ ModelIO just exported: text runs larger than its binary
    /// source, so it has its own byte cap; triangle limits still apply.
    pub(super) fn from_model_io_obj(path: &std::path::Path) -> Result<Self, String> {
        const LIMIT: u64 = 8 * MESH_LIMIT;
        if std::fs::metadata(path).map_err(|e| e.to_string())?.len() > LIMIT {
            return Err("Too much geometry for the viewport.".into());
        }
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        Self::read("OBJ", &bytes).map_err(str::to_owned)
    }

    pub(crate) fn triangles(&self) -> &[[Point; 3]] {
        &self.triangles
    }

    fn read(format: &str, bytes: &[u8]) -> Result<Self, &'static str> {
        let mut mesh = Self::default();
        match format {
            "OBJ" => mesh.obj(bytes),
            "glTF" | "GLB" => mesh.gltf(bytes, format == "GLB"),
            "STL (binary)" => mesh.binary_stl(bytes),
            "STL (ASCII)" => mesh.ascii_stl(bytes),
            "PLY (ASCII)" | "PLY (binary)" => mesh.ply(bytes),
            _ => return Err("This format supports metadata inspection only."),
        }
        .ok_or("Invalid, unsupported or oversized mesh.")?;
        mesh.finish()
    }

    /// Triangles built elsewhere, under the same limits.
    pub(super) fn from_triangles(triangles: Vec<[Point; 3]>) -> Result<Self, &'static str> {
        let mut mesh = Self::default();
        mesh.triangles.reserve_exact(triangles.len());
        for triangle in triangles {
            mesh.push(triangle)
                .ok_or("Invalid, unsupported or oversized mesh.")?;
        }
        mesh.finish()
    }

    fn finish(self) -> Result<Self, &'static str> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let mut mesh = self;
        mesh.id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if mesh.triangles.is_empty() {
            return Err("No triangle geometry.");
        }
        let mut min = [f32::INFINITY; 3];
        let mut max = [f32::NEG_INFINITY; 3];
        for p in mesh.triangles.iter().flatten() {
            for i in 0..3 {
                min[i] = min[i].min(p[i]);
                max[i] = max[i].max(p[i]);
            }
        }
        mesh.set_bounds(min, max)?;
        Ok(mesh)
    }

    /// The box the camera frames.
    pub(super) fn set_bounds(&mut self, min: Point, max: Point) -> Result<(), &'static str> {
        self.center = std::array::from_fn(|i| min[i] * 0.5 + max[i] * 0.5);
        self.min = min;
        self.max = max;
        let [x, y, z] = std::array::from_fn(|i| max[i] - self.center[i]);
        self.radius = x.hypot(y).hypot(z);
        if !self.radius.is_normal() {
            return Err("Invalid geometry bounds.");
        }
        Ok(())
    }

    /// Bounding-box center: the pivot the #458 footer reports.
    pub fn center(&self) -> Point {
        self.center
    }
    pub fn radius(&self) -> f32 {
        self.radius
    }
    /// Axis-aligned bounds `(min, max)` in world units, for the #458
    /// comparison deltas.
    pub fn bounds(&self) -> (Point, Point) {
        (self.min, self.max)
    }
    pub fn triangle_count(&self) -> usize {
        self.triangles.len()
    }

    fn push(&mut self, triangle: [Point; 3]) -> Option<()> {
        if self.triangles.len() >= MAX_TRIANGLES
            || !triangle.iter().flatten().all(|x| x.is_finite())
        {
            return None;
        }
        self.triangles.push(triangle);
        Some(())
    }

    fn face(&mut self, mut points: impl Iterator<Item = Option<Point>>) -> Option<()> {
        let first = points.next()??;
        let mut prev = points.next()??;
        let start = self.triangles.len();
        for point in points {
            let next = point?;
            self.push([first, prev, next])?;
            prev = next;
        }
        (self.triangles.len() > start).then_some(())
    }

    fn obj(&mut self, bytes: &[u8]) -> Option<()> {
        // One cheap scan for exact preallocation, then a single parse pass:
        // a 16 MiB OBJ holds hundreds of thousands of vertices and faces.
        let text = std::str::from_utf8(bytes).ok()?;
        let mut vertex_lines = 0usize;
        let mut face_lines = 0usize;
        for line in text.lines() {
            match line.as_bytes() {
                [b'v', b' ', ..] => vertex_lines += 1,
                [b'f', b' ', ..] => face_lines += 1,
                _ => {}
            }
        }
        let mut vertices = Vec::with_capacity(vertex_lines.min(MAX_VERTICES));
        self.triangles
            .reserve(face_lines.min(MAX_TRIANGLES) * 3 / 2);
        for line in text.lines() {
            let mut words = line.split('#').next()?.split_whitespace();
            match words.next() {
                Some("v") => {
                    if vertices.len() >= MAX_VERTICES {
                        return None;
                    }
                    vertices.push(point(&mut words)?);
                }
                Some("f") => self.face(words.map(|word| {
                    let index = face_index(word.split('/').next()?)?;
                    let i = if index < 0 {
                        vertices.len().checked_add_signed(index)?
                    } else {
                        (index as usize).checked_sub(1)?
                    };
                    vertices.get(i).copied()
                }))?,
                _ => {}
            }
        }
        Some(())
    }
}
fn point<'a>(words: &mut impl Iterator<Item = &'a str>) -> Option<Point> {
    Some([
        coordinate(words.next()?)?,
        coordinate(words.next()?)?,
        coordinate(words.next()?)?,
    ])
}

/// Parse one text coordinate. `fast-float` is correctly rounded exactly like
/// `str::parse`, so every accepted value parses identically; the fallback
/// covers spellings the fast path refuses (`inf`, `NaN`, overflow exponents).
fn coordinate(word: &str) -> Option<f32> {
    fast_float2::parse(word).ok().or_else(|| word.parse().ok())
}

/// Parse one OBJ face index (`[-+]digits`, optionally with texture/normal
/// suffixes already split off). Same accepted spellings and results as
/// `str::parse::<isize>`.
fn face_index(word: &str) -> Option<isize> {
    let bytes = word.as_bytes();
    let (sign, digits) = match bytes.first() {
        Some(b'-') => (-1i64, &bytes[1..]),
        Some(b'+') => (1, &bytes[1..]),
        _ => (1, bytes),
    };
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return word.parse().ok();
    }
    let mut value: i64 = 0;
    for &b in digits {
        value = value.checked_mul(10)?.checked_add(i64::from(b - b'0'))?;
    }
    isize::try_from(sign * value).ok()
}
fn float3(bytes: &[u8]) -> Option<Point> {
    let mut words = bytes.chunks_exact(4);
    let mut next = || Some(f32::from_le_bytes(words.next()?.try_into().ok()?));
    Some([next()?, next()?, next()?])
}

impl Mesh {
    fn binary_stl(&mut self, bytes: &[u8]) -> Option<()> {
        let n = u32::from_le_bytes(bytes.get(80..84)?.try_into().ok()?) as usize;
        if n > MAX_TRIANGLES || bytes.len() != 84 + n * 50 {
            return None;
        }
        for face in bytes[84..].chunks_exact(50) {
            self.push([
                float3(&face[12..])?,
                float3(&face[24..])?,
                float3(&face[36..])?,
            ])?;
        }
        Some(())
    }
    fn ascii_stl(&mut self, bytes: &[u8]) -> Option<()> {
        let mut face = Vec::new();
        for line in std::str::from_utf8(bytes).ok()?.lines() {
            let mut words = line.split_whitespace();
            match words.next() {
                Some("vertex") if face.len() < 3 => face.push(point(&mut words)?),
                Some("vertex") => return None,
                Some("endfacet") => {
                    self.push(face.as_slice().try_into().ok()?)?;
                    face.clear();
                }
                _ => {}
            }
        }
        face.is_empty().then_some(())
    }

    // Common vertex-first PLY layout, including extra scalar vertex attributes.
    fn ply(&mut self, mut bytes: &[u8]) -> Option<()> {
        let mut count = None;
        let mut faces = None;
        let mut binary = false;
        let mut properties = Vec::new();
        let mut indices = false;
        loop {
            let end = bytes.iter().position(|b| *b == b'\n')?;
            let line = std::str::from_utf8(&bytes[..end]).ok()?;
            bytes = &bytes[end + 1..];
            let fields = line.split_whitespace().take(6).collect::<Vec<_>>();
            match fields.as_slice() {
                ["ply"] | ["comment" | "obj_info", ..] => {}
                ["format", kind, "1.0"] => {
                    binary = match *kind {
                        "ascii" => false,
                        "binary_little_endian" => true,
                        _ => return None,
                    }
                }
                ["element", "vertex", n] if count.is_none() => {
                    count = Some(n.parse::<usize>().ok()?)
                }
                ["property", kind, name] if faces.is_none() && properties.len() < 64 => {
                    properties.push((*kind, *name))
                }
                ["element", "face", n] if count.is_some() => faces = Some(n.parse::<usize>().ok()?),
                [
                    "property",
                    "list",
                    "uchar" | "uint8",
                    "int" | "uint" | "int32" | "uint32",
                    "vertex_indices" | "vertex_index",
                ] => indices = true,
                ["end_header"] => break,
                _ => return None,
            }
        }
        if !indices || count? > MAX_VERTICES || faces? > MAX_TRIANGLES {
            return None;
        }
        let mut words = if binary {
            ""
        } else {
            std::str::from_utf8(bytes).ok()?
        }
        .split_whitespace();
        let mut vertices = Vec::new();
        for _ in 0..count? {
            let mut xyz = [f32::NAN; 3];
            for &(kind, name) in &properties {
                let value = if binary {
                    match kind {
                        "float" | "float32" => {
                            f32::from_le_bytes(bytes.split_off(..4)?.try_into().ok()?)
                        }
                        "double" | "float64" => {
                            f64::from_le_bytes(bytes.split_off(..8)?.try_into().ok()?) as f32
                        }
                        "uchar" | "uint8" => *bytes.split_off_first()? as f32,
                        _ => return None,
                    }
                } else {
                    coordinate(words.next()?)?
                };
                if let Some(i) = ["x", "y", "z"].iter().position(|s| *s == name) {
                    xyz[i] = value;
                }
            }
            vertices.push(xyz);
        }
        for _ in 0..faces? {
            let n: usize = if binary {
                usize::from(*bytes.split_off_first()?)
            } else {
                let n: usize = words.next()?.parse().ok()?;
                if n > MAX_VERTICES {
                    return None;
                }
                n
            };
            self.face((0..n).map(|_| {
                let index = if binary {
                    u32::from_le_bytes(bytes.split_off(..4)?.try_into().ok()?) as usize
                } else {
                    words.next()?.parse().ok()?
                };
                vertices.get(index).copied()
            }))?;
        }
        Some(())
    }
}

struct Accessor<'a> {
    bytes: &'a [u8],
    stride: usize,
    count: usize,
    width: usize,
}

fn number(v: &Value) -> Option<usize> {
    usize::try_from(v.as_u64()?).ok()
}

impl<'a> Accessor<'a> {
    fn new(doc: &Value, bin: &'a [u8], index: &Value, positions: bool) -> Option<Self> {
        let a = doc["accessors"].get(number(index)?)?;
        if a.get("sparse").is_some() {
            return None;
        }
        let width = match (positions, a["type"].as_str()?, a["componentType"].as_u64()?) {
            (true, "VEC3", 5126) => 12,
            (false, "SCALAR", 5121) => 1,
            (false, "SCALAR", 5123) => 2,
            (false, "SCALAR", 5125) => 4,
            _ => return None,
        };
        let view = doc["bufferViews"].get(number(&a["bufferView"])?)?;
        if number(&view["buffer"])? != 0 {
            return None;
        }
        let offset = |v: &Value| v.get("byteOffset").map_or(Some(0), number);
        let bytes = bin
            .get(offset(view)?..)?
            .get(..number(&view["byteLength"])?)?
            .get(offset(a)?..)?;
        let stride = view.get("byteStride").map_or(Some(width), number)?;
        let count = number(&a["count"])?;
        if count > MAX_VERTICES
            || stride < width
            || stride > 252
            || count == 0
            || (count - 1) * stride + width > bytes.len()
        {
            return None;
        }
        Some(Self {
            bytes,
            stride,
            count,
            width,
        })
    }
    fn get(&self, i: usize) -> Option<&[u8]> {
        if i >= self.count {
            return None;
        }
        self.bytes.get(i * self.stride..)?.get(..self.width)
    }
    fn index(&self, i: usize) -> Option<usize> {
        let mut bytes = [0; 4];
        bytes[..self.width].copy_from_slice(self.get(i)?);
        Some(u32::from_le_bytes(bytes) as usize)
    }
}

impl Mesh {
    fn gltf(&mut self, bytes: &[u8], binary: bool) -> Option<()> {
        let (json, chunk) = if binary {
            let end = 20usize.checked_add(super::le32(bytes, 12)? as usize)?;
            if bytes.get(end + 4..end + 8)? != b"BIN\0" {
                return None;
            }
            (
                &bytes[20..end],
                Some(
                    bytes
                        .get(end + 8..)?
                        .get(..super::le32(bytes, end)? as usize)?,
                ),
            )
        } else {
            (bytes, None)
        };
        // Bound the number of JSON nodes independently of the base64 payload.
        if memchr::memchr3_iter(b',', b'[', b'{', json)
            .nth(250_000)
            .is_some()
        {
            return None;
        }
        let doc: Value = serde_json::from_slice(json).ok()?;
        if doc["asset"]["version"] != "2.0" || doc["buffers"].as_array()?.len() != 1 {
            return None;
        }
        let buffer = &doc["buffers"][0];
        let bin: Cow<'_, [u8]> = match buffer.get("uri") {
            Some(uri) => {
                let (prefix, data) = uri.as_str()?.split_once(',')?;
                if !matches!(
                    prefix,
                    "data:application/octet-stream;base64" | "data:application/gltf-buffer;base64"
                ) {
                    return None;
                }
                Cow::Owned(STANDARD.decode(data).ok()?)
            }
            None => Cow::Borrowed(chunk?),
        };
        let bin = bin.get(..number(&buffer["byteLength"])?)?;
        let meshes = doc["meshes"].as_array()?;
        let instances = instances(&doc, meshes.len())?;
        for (mesh, matrix) in instances {
            let mesh = meshes.get(mesh)?;
            // A mirroring transform reverses the winding.
            let flipped = determinant(&matrix) < 0.0;
            for prim in mesh["primitives"].as_array()? {
                if prim.get("mode").is_some_and(|v| v != 4) {
                    return None;
                }
                let positions = Accessor::new(&doc, bin, &prim["attributes"]["POSITION"], true)?;
                let indices = match prim.get("indices") {
                    Some(i) => Some(Accessor::new(&doc, bin, i, false)?),
                    None => None,
                };
                let count = indices.as_ref().map_or(positions.count, |a| a.count);
                if count % 3 != 0 {
                    return None;
                }
                let vertex = |i| {
                    let p = float3(positions.get(match &indices {
                        Some(a) => a.index(i)?,
                        None => i,
                    })?)?;
                    Some(transform(&matrix, p))
                };
                for i in (0..count).step_by(3) {
                    let (b, c) = if flipped {
                        (i + 2, i + 1)
                    } else {
                        (i + 1, i + 2)
                    };
                    self.push([vertex(i)?, vertex(b)?, vertex(c)?])?;
                }
            }
        }
        Some(())
    }
}

/// Column-major, as glTF stores it.
type Matrix = [f64; 16];

const IDENTITY: Matrix = [
    1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.,
];
const MAX_INSTANCES: usize = 4096;

fn numbers<const N: usize>(value: &Value, or: [f64; N]) -> Option<[f64; N]> {
    let Some(value) = value.as_array() else {
        return Some(or);
    };
    let values: Vec<f64> = value.iter().map(Value::as_f64).collect::<Option<_>>()?;
    values.try_into().ok()
}

fn multiply(a: &Matrix, b: &Matrix) -> Matrix {
    std::array::from_fn(|i| (0..4).map(|k| a[k * 4 + i % 4] * b[i / 4 * 4 + k]).sum())
}

fn local(node: &Value) -> Option<Matrix> {
    if node.get("matrix").is_some() {
        return numbers(&node["matrix"], IDENTITY);
    }
    let [tx, ty, tz] = numbers(&node["translation"], [0.; 3])?;
    let [x, y, z, w] = numbers(&node["rotation"], [0., 0., 0., 1.])?;
    let [sx, sy, sz] = numbers(&node["scale"], [1.; 3])?;
    Some([
        (1. - 2. * (y * y + z * z)) * sx,
        2. * (x * y + z * w) * sx,
        2. * (x * z - y * w) * sx,
        0.,
        2. * (x * y - z * w) * sy,
        (1. - 2. * (x * x + z * z)) * sy,
        2. * (y * z + x * w) * sy,
        0.,
        2. * (x * z + y * w) * sz,
        2. * (y * z - x * w) * sz,
        (1. - 2. * (x * x + y * y)) * sz,
        0.,
        tx,
        ty,
        tz,
        1.,
    ])
}

/// Every mesh the default scene places, with its world transform. A document
/// without nodes places each mesh once, untransformed.
fn instances(doc: &Value, meshes: usize) -> Option<Vec<(usize, Matrix)>> {
    let Some(nodes) = doc["nodes"].as_array().filter(|n| !n.is_empty()) else {
        return Some((0..meshes).map(|i| (i, IDENTITY)).collect());
    };
    let scene = doc.get("scene").map_or(Some(0), number)?;
    let roots: Vec<usize> = match doc["scenes"][scene]["nodes"].as_array() {
        Some(roots) => roots.iter().map(number).collect::<Option<_>>()?,
        None => {
            let children: std::collections::HashSet<usize> = nodes
                .iter()
                .filter_map(|n| n["children"].as_array())
                .flatten()
                .filter_map(number)
                .collect();
            (0..nodes.len()).filter(|i| !children.contains(i)).collect()
        }
    };
    let mut stack: Vec<_> = roots.into_iter().map(|i| (i, IDENTITY)).collect();
    let mut out = Vec::new();
    let mut visited = 0;
    while let Some((index, parent)) = stack.pop() {
        // Also stops cycles.
        visited += 1;
        if visited > MAX_INSTANCES {
            return None;
        }
        let node = nodes.get(index)?;
        let world = multiply(&parent, &local(node)?);
        if let Some(mesh) = node.get("mesh") {
            out.push((number(mesh)?, world));
        }
        for child in node["children"].as_array().into_iter().flatten() {
            if stack.len() >= MAX_INSTANCES {
                return None;
            }
            stack.push((number(child)?, world));
        }
    }
    Some(out)
}

fn determinant(m: &Matrix) -> f64 {
    m[0] * (m[5] * m[10] - m[9] * m[6]) - m[4] * (m[1] * m[10] - m[9] * m[2])
        + m[8] * (m[1] * m[6] - m[5] * m[2])
}

fn transform(m: &Matrix, p: Point) -> Point {
    let [x, y, z] = p.map(f64::from);
    std::array::from_fn(|i| (m[i] * x + m[4 + i] * y + m[8 + i] * z + m[12 + i]) as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn obj_triangulates_relative_faces_and_rejects_missing_vertices() {
        let quad = b"v 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nf -4/2 -3 -2 -1 # quad";
        assert_eq!(Mesh::load("OBJ", quad).unwrap().triangles.len(), 2);
        assert!(Mesh::load("OBJ", b"v 1 2 3\nf 1 2 3").is_err());
    }

    #[test]
    fn stl_and_ply_preserve_same_winding() {
        let points = [[0f32, 0., 0.], [1., 0., 0.], [0., 1., 0.]];
        let mut stl = vec![0; 96];
        stl[80] = 1;
        stl.extend(points.into_iter().flatten().flat_map(f32::to_le_bytes));
        stl.extend([0, 0]);
        let ascii=b"solid triangle\nfacet normal 0 0 1\nouter loop\nvertex 0 0 0\nvertex 1 0 0\nvertex 0 1 0\nendloop\nendfacet\nendsolid";
        let ply=b"ply\nformat ascii 1.0\nelement vertex 3\nproperty float x\nproperty float y\nproperty float z\nelement face 1\nproperty list uchar int vertex_indices\nend_header\n0 0 0\n1 0 0\n0 1 0\n3 0 1 2";
        let mut binary_ply = String::from_utf8_lossy(ply)
            .split("end_header")
            .next()
            .unwrap()
            .replace("ascii", "binary_little_endian")
            .into_bytes();
        binary_ply.extend(b"end_header\n");
        binary_ply.extend(points.into_iter().flatten().flat_map(f32::to_le_bytes));
        binary_ply.push(3);
        binary_ply.extend([0u32, 1, 2].into_iter().flat_map(u32::to_le_bytes));
        for (format, bytes) in [
            ("PLY (binary)", binary_ply.as_slice()),
            ("STL (binary)", stl.as_slice()),
            ("STL (ASCII)", ascii),
            ("PLY (ASCII)", ply),
        ] {
            assert_eq!(Mesh::load(format, bytes).unwrap().triangles, [points]);
        }
    }

    #[test]
    fn ascii_ply_supports_polygons_over_255_vertices() {
        let count = 256usize;
        let mut ply = format!(
            "ply\nformat ascii 1.0\nelement vertex {count}\nproperty float x\nproperty float y\nproperty float z\nelement face 1\nproperty list uchar int vertex_indices\nend_header\n"
        );
        for i in 0..count {
            let angle = (i as f32) * std::f32::consts::TAU / (count as f32);
            ply.push_str(&format!("{} {} 0\n", angle.cos(), angle.sin()));
        }
        ply.push_str(&format!("{count}"));
        for i in 0..count {
            ply.push_str(&format!(" {i}"));
        }
        ply.push('\n');
        let mesh = Mesh::load("PLY (ASCII)", ply.as_bytes()).unwrap();
        assert_eq!(mesh.triangle_count(), count - 2);
    }

    #[test]
    fn gltf_embedded_positions_and_glb_agree() {
        let points = [[0f32, 0., 0.], [1., 0., 0.], [0., 1., 0.]];
        let bin = points
            .into_iter()
            .flatten()
            .flat_map(f32::to_le_bytes)
            .collect::<Vec<_>>();
        let mut doc = serde_json::json!({
            "asset":{"version":"2.0"},
            "meshes":[{"primitives":[{"attributes":{"POSITION":0}}]}],
            "accessors":[{"bufferView":0,"type":"VEC3","componentType":5126,"count":3}],
            "bufferViews":[{"buffer":0,"byteLength":36}],
            "buffers":[{"byteLength":36}]
        });
        let mut json = doc.to_string();
        while json.len() % 4 != 0 {
            json.push(' ');
        }
        let mut glb = b"glTF\x02\0\0\0".to_vec();
        glb.extend((28 + 36 + json.len() as u32).to_le_bytes());
        glb.extend((json.len() as u32).to_le_bytes());
        glb.extend(b"JSON");
        glb.extend(json.as_bytes());
        glb.extend(36u32.to_le_bytes());
        glb.extend(b"BIN\0");
        glb.extend(&bin);
        assert_eq!(Mesh::load("GLB", &glb).unwrap().triangles, [points]);
        doc["buffers"][0]["uri"] = format!(
            "data:application/octet-stream;base64,{}",
            STANDARD.encode(&bin)
        )
        .into();
        assert_eq!(
            Mesh::load("glTF", doc.to_string().as_bytes())
                .unwrap()
                .triangles,
            [points]
        );

        // Reversed winding via a second, unsigned-short index accessor.
        let mut indexed = bin;
        indexed.extend([2u16, 1, 0].into_iter().flat_map(u16::to_le_bytes));
        doc["meshes"][0]["primitives"][0]["indices"] = 1.into();
        doc["buffers"][0]["byteLength"] = 42.into();
        doc["buffers"][0]["uri"] = format!(
            "data:application/octet-stream;base64,{}",
            STANDARD.encode(&indexed)
        )
        .into();
        doc["bufferViews"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({"buffer":0,"byteOffset":36,"byteLength":6}));
        doc["accessors"].as_array_mut().unwrap().push(
            serde_json::json!({"bufferView":1,"type":"SCALAR","componentType":5123,"count":3}),
        );
        assert_eq!(
            Mesh::load("glTF", doc.to_string().as_bytes())
                .unwrap()
                .triangles,
            [[points[2], points[1], points[0]]]
        );
        doc["bufferViews"][1]["byteLength"] = 5.into();
        assert!(Mesh::load("glTF", doc.to_string().as_bytes()).is_err());
        doc["buffers"][0]["uri"] = "https://example.org/external.bin".into();
        assert!(Mesh::load("glTF", doc.to_string().as_bytes()).is_err());
    }
}
