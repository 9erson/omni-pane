use super::*;
use crate::jobs::JobStage;

/// A tetrahedron with a material reference and texture coordinates.
const TETRA: &str = "mtllib x.mtl\nv 0 0 0\nv 2 0 0\nv 0 3 0\nv 0 0 4\nvt 0 0\nusemtl red\n\
                     f 1/1 3/1 2/1\nf 1 2 4\nf 1 4 3\nf 2 3 4\n";

fn bounds(path: &Path) -> (Point, Point) {
    load(path).unwrap().bounds()
}

#[test]
fn every_format_round_trips_counts_and_bounds() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("tetra.obj");
    std::fs::write(&source, TETRA).unwrap();
    let expected = Summary {
        triangles: 4,
        vertices: 4,
    };
    let chain = [
        ("a.stl", FormatId::Stl, false),
        ("b.stl", FormatId::Stl, true),
        ("c.ply", FormatId::Ply, true),
        ("d.ply", FormatId::Ply, false),
        ("e.glb", FormatId::Glb, false),
        ("f.gltf", FormatId::Gltf, false),
        ("g.obj", FormatId::Obj, false),
    ];
    let mut from = source.clone();
    for (name, target, ascii) in chain {
        let out = dir.path().join(name);
        assert_eq!(
            convert(&from, &out, target, ascii).unwrap(),
            expected,
            "{name}"
        );
        assert_eq!(bounds(&out), ([0.; 3], [2., 3., 4.]), "{name}");
        from = out;
    }
    assert!(!std::fs::read_to_string(&from).unwrap().contains("mtl"));
    assert_eq!(std::fs::read_to_string(&source).unwrap(), TETRA);
    // Never over an existing file.
    assert!(convert(&source, &from, FormatId::Obj, false).is_err());
}

#[test]
fn gltf_node_transforms_reach_the_output() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("tetra.obj");
    std::fs::write(&source, TETRA).unwrap();
    let placed = dir.path().join("placed.gltf");
    convert(&source, &placed, FormatId::Gltf, false).unwrap();
    let mut doc: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&placed).unwrap()).unwrap();
    doc["nodes"] = json!([
        {"children": [1], "translation": [10.0, 0.0, 0.0]},
        {"mesh": 0, "scale": [2.0, 2.0, 2.0]},
    ]);
    std::fs::write(&placed, doc.to_string()).unwrap();
    let out = dir.path().join("out.stl");
    convert(&placed, &out, FormatId::Stl, false).unwrap();
    assert_eq!(bounds(&out), ([10., 0., 0.], [14., 6., 8.]));
    doc["nodes"][1]["children"] = json!([0]);
    std::fs::write(&placed, doc.to_string()).unwrap();
    assert!(convert(&placed, &dir.path().join("cycle.obj"), FormatId::Obj, false).is_err());
}

#[cfg(target_os = "macos")]
#[test]
fn usdz_round_trips_through_model_io() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("tetra.obj");
    std::fs::write(&source, TETRA).unwrap();
    let stage = JobStage::beside(&dir.path().join("tetra.usdz")).unwrap();
    let usdz = stage.file("tetra.usdz");
    convert(&source, &usdz, FormatId::Usdz, false).unwrap();
    assert!(std::fs::read(&usdz).unwrap().starts_with(b"PK"));
    let back = stage.file("back.obj");
    let summary = convert(&usdz, &back, FormatId::Obj, false).unwrap();
    assert_eq!(summary.triangles, 4);
    assert_eq!(bounds(&back), ([0.; 3], [2., 3., 4.]));
}

#[test]
fn routes_disclose_losses_and_gate_dwg_and_usdz() {
    use crate::convert::{OperationKind, OptionValues, SourceInfo, resolve_route_with_platform};
    use crate::tools::ToolCapabilities;
    let none = ToolCapabilities::default();
    let route = |source, target, native| {
        resolve_route_with_platform(
            &SourceInfo::new(source),
            OperationKind::Convert,
            target,
            None,
            &none,
            native,
        )
        .unwrap()
    };
    let stl = route(FormatId::Obj, FormatId::Stl, true);
    assert!(stl.availability.is_available());
    let routes = crate::convert::registry_routes();
    let route_def = routes.iter().find(|r| r.target == FormatId::Stl).unwrap();
    let notes = crate::convert::fidelity_notes(
        route_def,
        &SourceInfo::new(FormatId::Obj),
        &OptionValues::default(),
    );
    assert!(notes.iter().any(|n| n.detail.contains("materials")));
    assert!(
        route(FormatId::Dxf, FormatId::Pdf, true)
            .availability
            .is_available()
    );
    let dwg = route(FormatId::Dwg, FormatId::Svg, true);
    assert!(dwg.availability.reason().unwrap().contains("LibreDWG"));
    let usdz = route(FormatId::Obj, FormatId::Usdz, false);
    assert!(usdz.availability.reason().unwrap().contains("ModelIO"));
}
