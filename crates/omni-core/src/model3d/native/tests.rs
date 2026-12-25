//! Every format listed by `model_io_format` must load real geometry here.
use super::*;
use crate::model3d::{detect, inspect};

/// A 1×1 quad moved 10 units along X by its parent transform.
const USDA: &str = r#"#usda 1.0
def Xform "root" {
  double3 xformOp:translate = (10, 0, 0)
  uniform token[] xformOpOrder = ["xformOp:translate"]
  def Mesh "quad" {
    int[] faceVertexCounts = [4]
    int[] faceVertexIndices = [0,1,2,3]
    point3f[] points = [(0,0,0),(1,0,0),(1,1,0),(0,1,0)]
    uniform token subdivisionScheme = "none"
  }
}
"#;

fn load(path: &Path) -> Result<Mesh, String> {
    let bytes = std::fs::read(path).unwrap();
    let format = inspect(path, &bytes, bytes.len() as u64)?.format;
    load_viewport_mesh(path, format, &bytes)
}

fn assert_placed_quad(path: &Path) {
    let mesh = load(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    assert_eq!(mesh.triangle_count(), 2, "{}", path.display());
    assert_eq!(
        mesh.bounds(),
        ([10., 0., 0.], [11., 1., 0.]),
        "{}",
        path.display()
    );
}

#[test]
fn model_io_loads_usd_family_and_alembic_with_transforms() {
    let dir = tempfile::tempdir().unwrap();
    let usda = dir.path().join("quad.usda");
    std::fs::write(&usda, USDA).unwrap();
    assert_placed_quad(&usda);
    let usd = dir.path().join("quad.usd");
    std::fs::write(&usd, USDA).unwrap();
    assert_placed_quad(&usd);
    for name in ["quad.usdc", "quad.abc"] {
        let out = dir.path().join(name);
        crate::mesh_convert::export_with_model_io(&usda, &out).unwrap();
        assert_placed_quad(&out);
    }
    // USDZ: an uncompressed package around the USDC layer.
    let usdz = dir.path().join("quad.usdz");
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&usdz).unwrap());
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Stored)
        .with_alignment(64);
    zip.start_file("quad.usdc", options).unwrap();
    std::io::Write::write_all(
        &mut zip,
        &std::fs::read(dir.path().join("quad.usdc")).unwrap(),
    )
    .unwrap();
    zip.finish().unwrap();
    assert_placed_quad(&usdz);
    // The source is only read.
    assert_eq!(std::fs::read_to_string(&usda).unwrap(), USDA);
}

#[test]
fn corrupt_and_unsupported_assets_report_instead_of_rendering() {
    let dir = tempfile::tempdir().unwrap();
    for (name, bytes) in [
        ("bad.usdc", b"PXR-USDC\0\0\0\0\0\0\0\0garbage".as_slice()),
        ("bad.abc", b"Ogawa\xff\0\x01garbagegarbage"),
        ("bad.usda", b"#usda 1.0\ndef Mesh \"x\" {"),
    ] {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        assert!(load(&path).is_err(), "{name}");
    }
    for format in ["MaterialX", "OpenVDB"] {
        assert!(!model_io_format(format));
        assert!(load_viewport_mesh(Path::new("x"), format, b"").is_err());
    }
    assert_eq!(detect(Path::new("x.vdb"), None), Some("OpenVDB"));
    // A shader library without a material has nothing to show.
    let empty = load_viewport_mesh(Path::new("x"), "MaterialX", b"<materialx/>");
    assert!(empty.err().unwrap().contains("no surface material"));
}

#[test]
fn remote_usd_references_are_never_fetched() {
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    server.set_nonblocking(true).unwrap();
    let url = format!("http://{}/remote.usda", server.local_addr().unwrap());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("remote.usda");
    let source = format!("{USDA}\ndef Xform \"far\" (\n  prepend references = @{url}@\n) {{\n}}\n");
    std::fs::write(&path, source).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    let metadata = inspect(&path, &bytes, bytes.len() as u64).unwrap();
    assert!(metadata.remote_references);
    // The local geometry still renders.
    assert_placed_quad(&path);
    assert!(server.accept().is_err(), "ModelIO opened a connection");
}
