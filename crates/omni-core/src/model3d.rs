//! Local 3D asset classification and bounded, read-only inspection.
mod annotations;
mod compare;
mod engine;
mod materialx;
mod mesh;
mod native;
mod vdb;
mod viewport;
pub use annotations::{
    ANNOTATION_COLORS, ANNOTATION_LIMIT, Annotation, LABEL_MAX, annotations_export_path,
    annotations_json, annotations_sidecar_path, parse_annotations, write_annotations_exclusive,
};
pub use compare::{SceneComparison, compare_scenes};
pub use engine::{Engine, Frame, Shot};
pub use mesh::{MESH_LIMIT, Mesh};
pub use native::{load_viewport_mesh, model_io_format};
use serde::{Deserialize, Serialize};
use std::io::Read as _;
use std::path::{Path, PathBuf};
pub use vdb::preview_bounds as preview_vdb_bounds;
pub use viewport::{Camera, GizmoAxis, Hit, Pin, SceneMesh, render_scene};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CameraPreset {
    #[default]
    Default,
    Front,
    Back,
    Left,
    Right,
    Top,
    Bottom,
}

/// `Automatic` is SceneKit on Metal (software fallback), and Storm for the
/// MaterialX and fog volume content only it can show. `Storm` is OpenUSD's
/// renderer as shipped in macOS, `RayTraced` this app's Metal path tracer,
/// `Software` the CPU rasterizer. Unknown persisted values restore as the
/// default instead of failing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Renderer {
    Wireframe,
    Software,
    #[serde(rename = "reality-kit")]
    RealityKit,
    Storm,
    #[serde(rename = "raytracer")]
    RayTraced,
    #[default]
    #[serde(other)]
    Automatic,
}

/// Bytes the viewport may read from `path`: OpenVDB files are far larger
/// than the geometry they yield.
pub fn viewport_limit(path: &Path) -> u64 {
    if detect(path, None) == Some("OpenVDB") {
        vdb::VDB_LIMIT
    } else {
        MESH_LIMIT
    }
}

/// The message for a file over [`viewport_limit`].
pub fn viewport_limit_message(path: &Path) -> String {
    format!(
        "Viewport limit is {} MiB.",
        viewport_limit(path) / (1024 * 1024)
    )
}

fn magic(head: &[u8]) -> Option<&'static str> {
    if head.starts_with(b"#usda ") {
        return Some("USDA");
    }
    if head.starts_with(b"PXR-USDC") {
        return Some("USDC");
    }
    if head.starts_with(b"glTF\x02\0\0\0") {
        return Some("GLB");
    }
    if head.starts_with(b"Ogawa\xff") || head.starts_with(b"Ogawa\0") {
        return Some("Alembic");
    }
    if head.starts_with(b" BDV\0\0\0\0") {
        return Some("OpenVDB");
    }
    let head = head.trim_ascii_start();
    if head.starts_with(b"<materialx ") || head.starts_with(b"<materialx>") {
        return Some("MaterialX");
    }
    if head.starts_with(b"ply\n") || head.starts_with(b"ply\r\n") {
        let line = head.split(|b| *b == b'\n').nth(1)?;
        if line.starts_with(b"format ascii ") {
            return Some("PLY (ASCII)");
        }
        if line.starts_with(b"format binary_") {
            return Some("PLY (binary)");
        }
    }
    if head.starts_with(b"solid")
        && head
            .split(|b| *b == b'\n')
            .nth(1)
            .is_some_and(|line| line.trim_ascii_start().starts_with(b"facet normal "))
    {
        return Some("STL (ASCII)");
    }
    None
}

pub fn detect(path: &Path, head: Option<&[u8]>) -> Option<&'static str> {
    if let Some(format) = head.and_then(magic) {
        return Some(format);
    }
    Some(
        match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "usd" => "USD",
            "usda" => "USDA",
            "usdc" => "USDC",
            "usdz" => "USDZ",
            "gltf" => "glTF",
            "glb" => "GLB",
            "obj" => "OBJ",
            "stl" => "STL",
            "ply" => "PLY",
            "abc" => "Alembic",
            "mtlx" => "MaterialX",
            "vdb" => "OpenVDB",
            _ => return None,
        },
    )
}

/// Never follow references or inflate members. Large files can still supply
/// header facts, but a partial scan must not masquerade as a complete count.
pub const READ_LIMIT: u64 = 512 * 1024;

/// Size cap for the #457 source split, mirroring the SVG split limit: a
/// bounded editor beside the render, never an unbounded text load.
pub const SOURCE_SPLIT_MAX_BYTES: u64 = 2 * 1024 * 1024;

/// Whether the inspected format is a UTF-8 text encoding that admits the
/// #457 source split (`usda`, `gltf`, `obj`, `mtlx`, ASCII `stl`/`ply`).
pub fn source_split_format(format: &str) -> bool {
    matches!(
        format,
        "USDA" | "glTF" | "OBJ" | "MaterialX" | "PLY (ASCII)" | "STL (ASCII)"
    )
}

/// Why the source split cannot open this asset, or `None` to open it. The
/// verdict is pure: the caller supplies the on-disk size and the inspected
/// format (`None` when the asset did not classify as a text encoding).
pub fn source_split_reason(size: u64, format: Option<&str>) -> Option<String> {
    let Some(format) = format else {
        return Some("Source view unavailable: the file is not a UTF-8 text 3D format".into());
    };
    if !source_split_format(format) {
        return Some(format!(
            "Source view unavailable: {format} is a binary encoding; the source split only opens UTF-8 text 3D formats"
        ));
    }
    if size > SOURCE_SPLIT_MAX_BYTES {
        return Some(format!(
            "Source view unavailable: file is {size} bytes, above the {} MiB source-split limit",
            SOURCE_SPLIT_MAX_BYTES / (1024 * 1024)
        ));
    }
    None
}

/// Apply-time gate for the `Toggle 3D Source Split` row: known-text formats
/// by extension (without opening or reading the file); STL/PLY are probed by
/// their magic head so binary encodings gate off before the row dispatches.
pub fn source_split_applies(path: &Path) -> bool {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("usda" | "gltf" | "obj" | "mtlx") => {
            std::fs::metadata(path).is_ok_and(|m| m.is_file())
        }
        Some("stl" | "ply") => {
            let mut head = [0u8; 512];
            let Ok(mut file) = std::fs::File::open(path) else {
                return false;
            };
            let read = file.read(&mut head).unwrap_or(0);
            matches!(
                detect(path, Some(&head[..read])),
                Some("STL (ASCII)" | "PLY (ASCII)")
            )
        }
        _ => false,
    }
}

/// The name of `source` without its extension; empty when unreadable.
fn stem_of(source: &Path) -> &str {
    let file_name = source
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    Path::new(file_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(file_name)
}

/// Never-overwrite sibling PNG path for the #457 viewport snapshot export:
/// `scene.obj` exports to `scene-snapshot.png`, rotating to
/// `scene-snapshot-1.png` and so on when names are occupied.
pub fn snapshot_export_path(source: &Path) -> PathBuf {
    let stem = stem_of(source);
    let parent = source.parent().unwrap_or(Path::new(""));
    crate::media_transforms::avoid_collision(parent, format!("{stem}-snapshot.png"), source)
}

/// Whether the host macOS environment reports Apple Vision Pro spatial
/// preview availability. macOS exposes no direct query for the capability,
/// so the gate keys on the OS version that introduced the system handoff
/// (macOS 15's "Preview on Apple Vision Pro"); callers pass the host's
/// major version (0 elsewhere), and nothing here dispatches by itself.
pub fn vision_handoff_available(macos_major: u32) -> bool {
    macos_major >= 15
}

#[derive(Default, Clone, Debug, Eq, PartialEq)]
pub struct Metadata {
    pub format: &'static str,
    pub author: Option<String>,
    pub tool: Option<String>,
    pub axis: Option<&'static str>,
    pub dimensions: Option<String>,
    pub meshes: Option<u64>,
    pub nodes: Option<u64>,
    pub triangles: Option<u64>,
    pub materials: Option<u64>,
    pub faces: Option<u64>,
    pub partial: bool,
    pub remote_references: bool,
}

impl Metadata {
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if let Some(axis) = self.axis {
            parts.push(format!("{axis} up"));
        }
        if let Some(size) = &self.dimensions {
            parts.push(size.clone());
        }
        for (n, one, many) in [
            (self.meshes, "mesh", "meshes"),
            (self.triangles, "triangle", "triangles"),
            (self.faces, "face", "faces"),
            (self.materials, "material", "materials"),
        ] {
            if let Some(n) = n {
                parts.push(format!("{n} {}", if n == 1 { one } else { many }));
            }
        }
        if parts.is_empty() {
            return "3D asset".into();
        }
        parts.join(" · ")
    }

    pub fn rows(&self) -> Vec<(String, String)> {
        let mut rows = vec![("Format".into(), self.format.into())];
        for (key, value) in [
            ("Author", self.author.as_deref()),
            ("Authoring tool", self.tool.as_deref()),
            ("Up axis", self.axis),
            ("Local dimensions", self.dimensions.as_deref()),
        ] {
            if let Some(value) = value {
                rows.push((key.into(), value.into()));
            }
        }
        for (key, value) in [
            ("Meshes", self.meshes),
            ("Nodes", self.nodes),
            ("Triangles", self.triangles),
            ("Faces", self.faces),
            ("Materials", self.materials),
        ] {
            if let Some(value) = value {
                rows.push((key.into(), value.to_string()));
            }
        }
        if self.remote_references {
            rows.push((
                "Remote references".into(),
                "HTTP(S) resources blocked".into(),
            ));
        } else if matches!(self.format, "glTF" | "GLB" | "OBJ") {
            rows.push(("External resources".into(), "Not loaded".into()));
        } else if matches!(self.format, "USD" | "USDA" | "USDC" | "USDZ" | "MaterialX") {
            rows.push(("External resources".into(), "Local files only".into()));
        }
        if self.partial {
            rows.push(("Inspection".into(), "First 512 KiB only".into()));
        }
        rows
    }
}

fn label(value: &str) -> String {
    value
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(LABEL_MAX)
        .collect()
}

/// Compact `(x, y, z)` readout for #458 footer pivot, orbit-target and
/// probe values. Non-finite components print as `?`.
pub fn format_point(p: [f32; 3]) -> String {
    let parts = p.map(|v| {
        if v.is_finite() {
            format!("{v:.3}")
        } else {
            "?".to_string()
        }
    });
    format!("({})", parts.join(", "))
}

fn dimensions(min: [f64; 3], max: [f64; 3]) -> Option<String> {
    let mut values = Vec::new();
    for (a, b) in min.into_iter().zip(max) {
        let n = b - a;
        if !n.is_finite() || n < 0. {
            return None;
        }
        values.push(if n != 0. && !(0.001..1e7).contains(&n) {
            format!("{n:.3e}")
        } else {
            format!("{n:.3}")
                .trim_end_matches('0')
                .trim_end_matches('.')
                .into()
        });
    }
    Some(values.join(" × "))
}

fn le32(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

fn gltf(m: &mut Metadata, bytes: &[u8]) -> Option<()> {
    use serde_json::Value;
    let doc: Value = serde_json::from_slice(bytes).ok()?;
    let asset = &doc["asset"];
    if asset["version"].as_str()? != "2.0" {
        return None;
    }
    m.remote_references = ["buffers", "images"].iter().any(|key| {
        doc[*key].as_array().is_some_and(|items| {
            items.iter().any(|item| {
                item["uri"]
                    .as_str()
                    .is_some_and(|uri| has_remote_uri(uri.as_bytes()))
            })
        })
    });
    m.tool = asset["generator"].as_str().map(label);
    m.author = asset["extras"]["author"].as_str().map(label);
    m.axis = Some("Y");
    let meshes = doc["meshes"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    m.meshes = Some(meshes.len() as u64);
    m.nodes = doc["nodes"].as_array().map(|v| v.len() as u64);
    m.materials = doc["materials"].as_array().map(|v| v.len() as u64);
    let accessor = |index: &Value| doc["accessors"].get(usize::try_from(index.as_u64()?).ok()?);
    let mut triangles = 0u64;
    for mesh in meshes {
        for primitive in mesh["primitives"].as_array()? {
            let position = accessor(&primitive["attributes"]["POSITION"]);
            // Accessor bounds are in mesh space, not transformed scene bounds.
            if meshes.len() == 1
                && mesh["primitives"].as_array()?.len() == 1
                && let Some(pos) = position
            {
                let xyz = |v: &Value| Some([v[0].as_f64()?, v[1].as_f64()?, v[2].as_f64()?]);
                if let (Some(lo), Some(hi)) = (xyz(&pos["min"]), xyz(&pos["max"])) {
                    m.dimensions = dimensions(lo, hi);
                }
            }
            let mode = primitive["mode"].as_u64().unwrap_or(4);
            if mode < 4 {
                continue;
            }
            let source = if primitive.get("indices").is_some() {
                accessor(&primitive["indices"])
            } else {
                position
            };
            let n = source?["count"].as_u64()?;
            triangles = triangles.checked_add(match mode {
                4 => n / 3,
                5 | 6 => n.saturating_sub(2),
                _ => return None,
            })?;
        }
    }
    m.triangles = Some(triangles);
    Some(())
}

fn obj(m: &mut Metadata, text: &str) -> Option<()> {
    let mut min = [f64::INFINITY; 3];
    let mut max = [f64::NEG_INFINITY; 3];
    let mut triangles = 0;
    let mut materials = std::collections::HashSet::new();
    let mut vertices = 0;
    let mut meshes = 0;
    let mut has_faces = false;
    for line in text.lines() {
        let mut words = line.split('#').next()?.split_whitespace();
        match words.next() {
            Some("v") => {
                for i in 0..3 {
                    let n = words.next()?.parse::<f64>().ok()?;
                    if !n.is_finite() {
                        return None;
                    }
                    min[i] = min[i].min(n);
                    max[i] = max[i].max(n);
                }
                vertices += 1;
            }
            Some("o") => has_faces = false,
            Some("f") => {
                let n = words.count();
                if n < 3 {
                    return None;
                }
                triangles += n as u64 - 2;
                if !has_faces {
                    meshes += 1;
                    has_faces = true;
                }
            }
            Some("usemtl") => {
                materials.insert(words.next()?);
            }
            _ => {}
        }
    }
    if vertices == 0 {
        return None;
    }
    m.meshes = Some(meshes);
    m.triangles = Some(triangles);
    m.materials = Some(materials.len() as u64);
    m.dimensions = dimensions(min, max);
    Some(())
}

fn has_remote_uri(bytes: &[u8]) -> bool {
    memchr::memchr2_iter(b'h', b'H', bytes).any(|i| {
        let rest = &bytes[i..];
        [
            b"http://".as_slice(),
            b"https://".as_slice(),
            b"http:\\/\\/".as_slice(),
            b"https:\\/\\/".as_slice(),
        ]
        .iter()
        .any(|prefix| {
            rest.get(..prefix.len())
                .is_some_and(|s| s.eq_ignore_ascii_case(prefix))
        })
    })
}

pub fn inspect(path: &Path, bytes: &[u8], size: u64) -> Result<Metadata, String> {
    let references = &bytes[..bytes.len().min(MESH_LIMIT as usize)];
    let bytes = &bytes[..bytes.len().min(READ_LIMIT as usize)];
    let format = detect(path, Some(bytes)).ok_or("Unrecognized 3D file.")?;
    let mut m = Metadata {
        format,
        partial: size > bytes.len() as u64,
        ..Default::default()
    };
    parse(&mut m, bytes, size).ok_or_else(|| format!("Invalid or truncated {format} file."))?;
    m.remote_references |= has_remote_uri(references);
    Ok(m)
}

fn parse(m: &mut Metadata, b: &[u8], size: u64) -> Option<()> {
    let text = || std::str::from_utf8(b).ok();
    match m.format {
        "GLB" => {
            if magic(b) != Some("GLB")
                || u64::from(le32(b, 8)?) != size
                || b.get(16..20)? != b"JSON"
            {
                return None;
            }
            let end = 20usize.checked_add(le32(b, 12)? as usize)?;
            if end as u64 > size {
                return None;
            }
            if end <= b.len() {
                gltf(m, &b[20..end])?;
            }
        }
        "glTF" => {
            if m.partial {
                b.trim_ascii_start().strip_prefix(b"{")?;
            } else {
                gltf(m, b)?;
            }
        }
        "OBJ" => {
            if m.partial {
                if !b
                    .split(|c| *c == b'\n')
                    .any(|l| l.trim_ascii_start().starts_with(b"v "))
                {
                    return None;
                }
            } else {
                obj(m, text()?)?;
            }
        }
        "STL" | "STL (ASCII)" => {
            if let Some(n) = le32(b, 80)
                && size == 84 + 50 * u64::from(n)
            {
                m.format = "STL (binary)";
                m.triangles = Some(n.into());
            } else {
                b.trim_ascii_start().strip_prefix(b"solid")?;
                // Many exporters write binary STLs whose 80-byte header
                // begins with `solid`. A genuine ASCII STL shows `facet
                // normal` right after that header, so its absence in a
                // partial window means this is binary content that slipped
                // past the byte-count check (e.g. trailing comment bytes);
                // label it honestly instead of claiming ASCII.
                if m.partial
                    && !b
                        .split(|c| *c == b'\n')
                        .any(|l| l.trim_ascii_start().starts_with(b"facet normal"))
                {
                    m.format = "STL (binary, partially read)";
                    m.meshes = Some(1);
                    return Some(());
                }
                m.format = "STL (ASCII)";
                if !m.partial {
                    let s = text()?;
                    if !s.lines().any(|l| l.trim().starts_with("endsolid")) {
                        return None;
                    }
                    let n = s
                        .lines()
                        .filter(|l| l.trim().starts_with("facet normal"))
                        .count();
                    if s.lines().filter(|l| l.trim() == "endfacet").count() != n {
                        return None;
                    }
                    m.triangles = Some(n as u64);
                }
            }
            m.meshes = Some(1);
        }
        "PLY (ASCII)" | "PLY (binary)" => {
            let mut header = b.split(|c| *c == b'\n');
            loop {
                let line = std::str::from_utf8(header.next()?).ok()?.trim();
                if line == "end_header" {
                    break;
                }
                if let Some(n) = line.strip_prefix("element face ") {
                    m.faces = Some(n.parse().ok()?);
                }
            }
        }
        "USDA" => {
            b.strip_prefix(b"#usda ")?;
            let source = String::from_utf8_lossy(b);
            let mut meshes = 0;
            let mut materials = 0;
            for line in source.lines().map(str::trim) {
                if line.starts_with("def Mesh ") {
                    meshes += 1;
                }
                if line.starts_with("def Material ") {
                    materials += 1;
                }
                if let Some((key, value)) = line.split_once('=') {
                    let value = value.trim().trim_matches('"');
                    match key.trim() {
                        "upAxis" => {
                            m.axis = match value {
                                "Y" => Some("Y"),
                                "Z" => Some("Z"),
                                _ => None,
                            }
                        }
                        "string author" => m.author = Some(label(value)),
                        "string creator" | "string generator" => m.tool = Some(label(value)),
                        _ => {}
                    }
                }
            }
            if !m.partial {
                m.meshes = Some(meshes);
                m.materials = Some(materials);
            }
        }
        "USDZ" => {
            b.strip_prefix(b"PK\x03\x04")?;
            let len = u16::from_le_bytes(b.get(26..28)?.try_into().ok()?) as usize;
            let entry = std::str::from_utf8(b.get(30..30 + len)?).ok()?;
            if !matches!(
                detect(Path::new(entry), None),
                Some("USD" | "USDA" | "USDC")
            ) {
                return None;
            }
            if !m.partial && !b.windows(4).any(|w| w == b"PK\x05\x06") {
                return None;
            }
            // USDZ stores the root layer first. Only inspect a complete, plain
            // member with a known local size. Never unpack or open its path.
            let extra = u16::from_le_bytes(b[28..30].try_into().ok()?) as usize;
            let start = 30 + len + extra;
            let length = le32(b, 18)? as usize;
            if b[6] & 9 == 0 && b[8..10] == [0, 0] && length != u32::MAX as usize {
                let end = start.checked_add(length)?;
                if end as u64 > size {
                    return None;
                }
                if let Some(layer) = b.get(start..end) {
                    let format = magic(layer)?;
                    if !matches!(format, "USDA" | "USDC") {
                        return None;
                    }
                    let mut root = Metadata {
                        format,
                        ..Default::default()
                    };
                    parse(&mut root, layer, length as u64)?;
                    *m = Metadata {
                        format: "USDZ",
                        partial: m.partial,
                        ..root
                    };
                }
            }
        }
        "MaterialX" => {
            if m.partial {
                if !b.windows(10).any(|w| w == b"<materialx") {
                    return None;
                }
            } else {
                let doc = roxmltree::Document::parse_with_options(
                    text()?,
                    roxmltree::ParsingOptions {
                        nodes_limit: 20000,
                        ..Default::default()
                    },
                )
                .ok()?;
                if !doc.root_element().has_tag_name("materialx") {
                    return None;
                }
                m.materials = Some(
                    doc.descendants()
                        .filter(|n| {
                            n.has_tag_name("surfacematerial") || n.has_tag_name("volumematerial")
                        })
                        .count() as u64,
                );
            }
        }
        "USDC" | "OpenVDB" if magic(b) == Some(m.format) && size >= 16 => {}
        "Alembic"
            if size >= 16
                && (magic(b) == Some("Alembic") || b.starts_with(b"\x89HDF\r\n\x1a\n")) => {}
        _ => return None,
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::viewer::{MediaState, ViewerKind, detect_kind_from_bytes};

    #[test]
    fn model3d_session_restores_non_default_settings() {
        let json = serde_json::json!({"kind":"model3d","camera":"top","renderer":"wireframe","double_sided":true});
        let state: MediaState = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(state.kind(), ViewerKind::Model3d);
        assert_eq!(serde_json::to_value(state).unwrap(), json);
        assert_eq!(
            serde_json::from_str::<MediaState>(r#"{"kind":"model3d"}"#).unwrap(),
            MediaState::for_kind(ViewerKind::Model3d)
        );
    }

    #[test]
    fn renderer_values_round_trip_and_unknown_ones_restore_the_default() {
        for (saved, expected) in [
            ("storm", Renderer::Storm),
            ("reality-kit", Renderer::RealityKit),
            ("raytracer", Renderer::RayTraced),
            ("hydra-next", Renderer::Automatic),
        ] {
            let json = serde_json::json!({"kind":"model3d","renderer":saved});
            let state: MediaState = serde_json::from_value(json).unwrap();
            let MediaState::Model3d { renderer, .. } = state else {
                panic!("expected model3d state");
            };
            assert_eq!(renderer, expected);
            if expected != Renderer::Automatic {
                assert_eq!(serde_json::to_value(expected).unwrap(), saved);
            }
        }
    }

    #[test]
    fn model3d_magic_distinguishes_encodings_without_stealing_ordinary_text() {
        let path = Path::new("asset.bin");
        for (head, label) in [
            (b"#usda 1.0\n".as_slice(), "USDA"),
            (b"PXR-USDC", "USDC"),
            (b"glTF\x02\0\0\0", "GLB"),
            (b"ply\nformat ascii 1.0\n", "PLY (ASCII)"),
            (b"ply\nformat binary_big_endian 1.0\n", "PLY (binary)"),
            (b"solid cube\nfacet normal 0 0 1", "STL (ASCII)"),
            (b"Ogawa\xff", "Alembic"),
            (b" BDV\0\0\0\0", "OpenVDB"),
            (b"<materialx version=\"1.38\">", "MaterialX"),
        ] {
            assert_eq!(detect(path, Some(head)), Some(label));
            assert_eq!(
                detect_kind_from_bytes(path, Some(head)),
                Some(ViewerKind::Model3d)
            );
        }
        assert_eq!(detect(path, Some(b"solid advice")), None);
        assert_eq!(detect(path, Some(b"glTF guide")), None);
    }

    #[test]
    fn model3d_gltf_metadata_uses_local_accessors_only() {
        let json=br#"{"asset":{"version":"2.0","generator":"Tool","extras":{"author":"Ada"}},"meshes":[{"primitives":[{"attributes":{"POSITION":0},"indices":1}]}],"materials":[{}],"accessors":[{"count":4,"min":[-2,0,0],"max":[2,3,0]},{"count":6}],"buffers":[{"uri":"https://example.invalid/model.bin"}]}"#;
        let m = inspect(Path::new("plane.gltf"), json, json.len() as u64).unwrap();
        assert_eq!(
            (m.meshes, m.triangles, m.materials),
            (Some(1), Some(2), Some(1))
        );
        assert_eq!(m.author.as_deref(), Some("Ada"));
        assert_eq!(m.tool.as_deref(), Some("Tool"));
        assert_eq!(m.axis, Some("Y"));
        assert_eq!(m.dimensions.as_deref(), Some("4 × 3 × 0"));
        let mut glb = b"glTF\x02\0\0\0".to_vec();
        glb.extend(((json.len() + 20) as u32).to_le_bytes());
        glb.extend((json.len() as u32).to_le_bytes());
        glb.extend(b"JSON");
        glb.extend(json);
        assert_eq!(
            inspect(Path::new("plane.glb"), &glb, glb.len() as u64)
                .unwrap()
                .triangles,
            Some(2)
        );
    }

    #[test]
    fn model3d_mesh_headers_and_truncation() {
        let mut binary = [0u8; 84];
        binary[..5].copy_from_slice(b"solid");
        binary[80..].copy_from_slice(&123u32.to_le_bytes());
        let m = inspect(Path::new("part.stl"), &binary, 84 + 50 * 123).unwrap();
        assert_eq!(m.format, "STL (binary)");
        assert_eq!(m.triangles, Some(123));
        assert!(inspect(Path::new("part.stl"), &binary, 84).is_err());
        let obj = b"v 0 0 0\nv 0 1 0\nv 1 1 0\nv 1 0 0\nf 1 2 3 4\n";
        assert_eq!(
            inspect(Path::new("square.obj"), obj, obj.len() as u64)
                .unwrap()
                .triangles,
            Some(2)
        );
        assert_eq!(
            inspect(Path::new("square.obj"), obj, 9999999)
                .unwrap()
                .triangles,
            None
        );
        let usd = b"#usda 1.0\n(\nupAxis = \"Z\"\n)\ndef Mesh \"A\" {}";
        let m = inspect(Path::new("scene.usd"), usd, usd.len() as u64).unwrap();
        assert_eq!(m.axis, Some("Z"));
        assert_eq!(m.meshes, Some(1));
        for ext in [
            "usd", "usdz", "usda", "usdc", "gltf", "glb", "stl", "obj", "ply", "abc", "mtlx", "vdb",
        ] {
            assert!(
                inspect(Path::new(&format!("broken.{ext}")), b"bad", 3).is_err(),
                "{ext}"
            );
        }
    }

    #[test]
    fn oversized_binary_stl_with_solid_header_is_not_mislabeled_as_ascii() {
        // Binary STL content whose 80-byte header begins with `solid` and
        // whose byte count misses the binary formula: without the facet
        // check this scanned as "STL (ASCII)" with triangles=None.
        let mut binary = vec![0u8; 84];
        binary[..6].copy_from_slice(b"solid ");
        binary[80..84].copy_from_slice(&1_000_000u32.to_le_bytes());
        binary.extend_from_slice(&[0u8; 50]); // one triangle record
        let size = READ_LIMIT + binary.len() as u64;
        let m = inspect(Path::new("export.stl"), &binary, size).unwrap();
        assert_eq!(m.format, "STL (binary, partially read)");
        assert!(m.partial);
        assert_eq!(m.triangles, None);
        assert_eq!(m.meshes, Some(1));
        // A genuinely partial ASCII STL keeps its honest ASCII label.
        let ascii = b"solid scan\nfacet normal 0 0 1\n";
        let m = inspect(Path::new("scan.stl"), &ascii[..], size).unwrap();
        assert_eq!(m.format, "STL (ASCII)");
        assert!(m.partial);
    }

    #[test]
    fn source_split_gate_admits_only_utf8_text_formats_under_the_size_cap() {
        for format in [
            "USDA",
            "glTF",
            "OBJ",
            "MaterialX",
            "PLY (ASCII)",
            "STL (ASCII)",
        ] {
            assert!(source_split_format(format), "{format} must admit the split");
            assert_eq!(source_split_reason(1024, Some(format)), None, "{format}");
        }
        for format in [
            "STL (binary)",
            "PLY (binary)",
            "GLB",
            "USDC",
            "USDZ",
            "Alembic",
            "OpenVDB",
            "USD",
        ] {
            assert!(
                !source_split_format(format),
                "{format} must refuse the split"
            );
            let reason = source_split_reason(1024, Some(format)).expect("binary reason");
            assert!(
                reason.contains("binary") || reason.contains("text"),
                "{reason}"
            );
        }
        let reason =
            source_split_reason(SOURCE_SPLIT_MAX_BYTES + 1, Some("OBJ")).expect("oversized reason");
        assert!(reason.contains("source-split limit"), "{reason}");
        assert_eq!(
            source_split_reason(SOURCE_SPLIT_MAX_BYTES, Some("OBJ")),
            None,
            "exactly at the cap still opens"
        );
        let reason = source_split_reason(1024, None).expect("unknown-format reason");
        assert!(reason.contains("text"), "{reason}");
    }

    #[test]
    fn source_split_applies_follows_the_text_encoding_on_disk() {
        let dir = std::env::temp_dir().join(format!("omni-split-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let write = |name: &str, bytes: &[u8]| {
            let path = dir.join(name);
            std::fs::write(&path, bytes).unwrap();
            path
        };
        assert!(source_split_applies(&write(
            "scene.usda",
            b"#usda 1.0\n(\n)\n"
        )));
        assert!(source_split_applies(&write(
            "scene.gltf",
            br#"{"asset":{"version":"2.0"}}"#
        )));
        assert!(source_split_applies(&write(
            "cube.obj",
            b"v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n"
        )));
        assert!(source_split_applies(&write(
            "shader.mtlx",
            b"<materialx version=\"1.38\"></materialx>"
        )));
        assert!(source_split_applies(&write(
            "mesh.ply",
            b"ply\nformat ascii 1.0\nelement face 0\nend_header\n"
        )));
        assert!(source_split_applies(&write(
            "part.stl",
            b"solid part\nfacet normal 0 0 1\nendsolid part\n"
        )));
        // Binary encodings gate off: the split must never open them.
        assert!(!source_split_applies(&write(
            "mesh.ply",
            b"ply\nformat binary_little_endian 1.0\n"
        )));
        let mut binary_stl = vec![0u8; 84];
        binary_stl[80..84].copy_from_slice(&1u32.to_le_bytes());
        assert!(!source_split_applies(&write("part.stl", &binary_stl)));
        assert!(!source_split_applies(&write(
            "scene.glb",
            b"glTF\x02\0\0\0"
        )));
        assert!(!source_split_applies(&write("scene.usdz", b"PK\x03\x04")));
        assert!(!source_split_applies(&dir.join("missing.obj")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn snapshot_export_path_picks_a_free_numbered_sibling() {
        let dir = std::env::temp_dir().join(format!("omni-snap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("scene.obj");
        std::fs::write(&source, b"v 0 0 0\n").unwrap();
        assert_eq!(
            snapshot_export_path(&source),
            dir.join("scene-snapshot.png"),
            "first snapshot takes the plain sibling name"
        );
        std::fs::write(dir.join("scene-snapshot.png"), b"x").unwrap();
        assert_eq!(
            snapshot_export_path(&source),
            dir.join("scene-snapshot-1.png"),
            "occupied names rotate to numbered siblings"
        );
        std::fs::write(dir.join("scene-snapshot-1.png"), b"x").unwrap();
        assert_eq!(
            snapshot_export_path(&source),
            dir.join("scene-snapshot-2.png")
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn vision_handoff_gate_follows_the_reporting_os() {
        // macOS 15 introduced the system's "Preview on Apple Vision Pro"
        // handoff; earlier systems never report the capability.
        assert!(!vision_handoff_available(14));
        assert!(!vision_handoff_available(10));
        assert!(vision_handoff_available(15));
        assert!(vision_handoff_available(26));
    }

    #[test]
    fn model3d_reads_stored_usdz_root_without_extracting_assets() {
        let layer = b"#usda 1.0\n(\nupAxis = \"Y\"\n)\n";
        let mut data = vec![0; 30];
        data[..4].copy_from_slice(b"PK\x03\x04");
        data[18..22].copy_from_slice(&(layer.len() as u32).to_le_bytes());
        data[22..26].copy_from_slice(&(layer.len() as u32).to_le_bytes());
        data[26] = 10;
        data.extend(b"scene.usda");
        data.extend(layer);
        let m = inspect(Path::new("asset.usdz"), &data, 900000).unwrap();
        assert_eq!(m.format, "USDZ");
        assert_eq!(m.axis, Some("Y"));
    }
}

#[test]
fn remote_references_are_reported_without_resolution() {
    let doc = br#"{"asset":{"version":"2.0"},"images":[{"uri":"https:\/\/example.org/a.png"}]}"#;
    let metadata = inspect(Path::new("sample.gltf"), doc, doc.len() as u64).unwrap();
    assert!(metadata.rows().iter().any(|(_, v)| v.contains("blocked")));
    // Partial scans (> READ_LIMIT) skip serde_json unescaping, so escaped
    // slashes must still be flagged directly from raw bytes.
    let partial_https =
        br#"{"asset":{"version":"2.0"},"images":[{"uri":"https:\/\/example.org/a.png"}]}"#;
    let m = inspect(Path::new("big.gltf"), partial_https, READ_LIMIT + 1024).unwrap();
    assert!(m.partial);
    assert!(m.remote_references);
    let partial_http =
        br#"{"asset":{"version":"2.0"},"images":[{"uri":"HTTP:\/\/example.org/a.png"}]}"#;
    let m = inspect(Path::new("big.gltf"), partial_http, READ_LIMIT + 1024).unwrap();
    assert!(m.partial);
    assert!(m.remote_references);
}
