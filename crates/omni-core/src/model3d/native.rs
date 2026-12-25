//! Geometry through macOS ModelIO for the formats the Rust parsers cannot
//! read: the USD family and Alembic. ModelIO exports a temporary OBJ with
//! node transforms applied, which then takes the ordinary bounded path, so
//! picking, annotations, comparison and snapshots work unchanged.
use super::Mesh;
use std::path::Path;

/// Formats whose geometry comes from ModelIO rather than the file bytes.
/// MaterialX (a shader document) and OpenVDB (a volume) are absent: ModelIO
/// imports neither, so they have their own readers.
pub fn model_io_format(format: &str) -> bool {
    matches!(format, "USD" | "USDA" | "USDC" | "USDZ" | "Alembic")
}

/// Viewport geometry for one asset. `bytes` is the bounded read of `path`.
/// ModelIO reads `path` itself (and picks its importer by extension); it may
/// follow local USD layer references, and never touches the network.
pub fn load_viewport_mesh(path: &Path, format: &str, bytes: &[u8]) -> Result<Mesh, String> {
    match format {
        "OpenVDB" => {
            let volume = super::vdb::load(bytes)?;
            let mut mesh = volume.mesh;
            if volume.class == super::vdb::GridClass::Fog {
                mesh.look = super::mesh::Look::Fog {
                    grid: volume.grid,
                    volume: volume.version >= 222,
                };
            }
            return Ok(mesh);
        }
        "MaterialX" => return super::materialx::load(bytes),
        _ => {}
    }
    if !model_io_format(format) {
        return Mesh::load(format, bytes).map_err(str::to_owned);
    }
    if !cfg!(target_os = "macos") {
        return Err(format!("{format} geometry needs macOS ModelIO."));
    }
    if std::fs::metadata(path).map_err(|e| e.to_string())?.len() > super::MESH_LIMIT {
        return Err("Viewport limit is 16 MiB.".into());
    }
    let folder = tempfile::tempdir().map_err(|e| e.to_string())?;
    let obj = folder.path().join("mesh.obj");
    crate::mesh_convert::export_obj_with_model_io(path, &obj)
        .map_err(|_| format!("ModelIO could not read this {format} file."))?;
    Mesh::from_model_io_obj(&obj)
}

#[cfg(all(test, target_os = "macos"))]
mod tests;
