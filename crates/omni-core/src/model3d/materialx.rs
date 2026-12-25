//! MaterialX documents describe shading, not shape, so each material is shown
//! on its own preview sphere. Storm shades the spheres; the geometry here is
//! what framing, picking and the other renderers use.
use super::Mesh;
use super::mesh::Look;

/// More materials than this would each be too small to judge.
pub(super) const MAX_SPHERES: usize = 16;
const AROUND: usize = 48;
const DOWN: usize = 24;

type Point = [f32; 3];

pub(super) fn load(bytes: &[u8]) -> Result<Mesh, String> {
    let text = std::str::from_utf8(bytes).map_err(|_| "The MaterialX file is not UTF-8.")?;
    let options = roxmltree::ParsingOptions {
        nodes_limit: 200_000,
        ..Default::default()
    };
    let document = roxmltree::Document::parse_with_options(text, options)
        .map_err(|e| format!("Invalid MaterialX file: {e}"))?;
    let count = document
        .descendants()
        .filter(|n| n.has_tag_name("surfacematerial"))
        .count()
        .min(MAX_SPHERES);
    if count == 0 {
        return Err("This MaterialX file defines no surface material to preview.".into());
    }
    let triangles = (0..count).flat_map(|i| {
        let at = center(i, count);
        let (points, _) = sphere();
        faces()
            .into_iter()
            .map(move |face| face.map(|v| std::array::from_fn(|c| points[v][c] + at[c])))
            // The poles collapse one triangle of each quad.
            .filter(|[a, b, c]: &[Point; 3]| a != b && b != c && a != c)
    });
    let mut mesh = Mesh::from_triangles(triangles.collect())?;
    mesh.look = Look::Materials(count);
    Ok(mesh)
}

/// Sphere centers fill rows from the top left, facing the front view.
pub(super) fn center(index: usize, count: usize) -> Point {
    let columns = (1..).find(|n| n * n >= count).unwrap_or(1);
    let rows = count.div_ceil(columns);
    let place = |i: usize, n: usize| (i as f32 - (n - 1) as f32 * 0.5) * 2.3;
    [
        place(index % columns, columns),
        -place(index / columns, rows),
        0.,
    ]
}

/// Unit sphere vertices (which are their own normals) and texture coordinates.
fn sphere() -> (Vec<Point>, Vec<[f32; 2]>) {
    let mut points = Vec::new();
    let mut coordinates = Vec::new();
    for row in 0..=DOWN {
        let v = row as f32 / DOWN as f32;
        for column in 0..=AROUND {
            let u = column as f32 / AROUND as f32;
            let (sin, cos) = (std::f32::consts::PI * v).sin_cos();
            // Exact poles, so their triangles are recognizably empty.
            let sin = if row == 0 || row == DOWN { 0. } else { sin };
            // The seam faces away from the front view, and closes exactly.
            let turn = std::f32::consts::TAU * (column % AROUND) as f32 / AROUND as f32;
            points.push([-sin * turn.sin(), cos, -sin * turn.cos()]);
            coordinates.push([u, 1. - v]);
        }
    }
    (points, coordinates)
}

fn faces() -> Vec<[usize; 3]> {
    let mut faces = Vec::new();
    for row in 0..DOWN {
        for column in 0..AROUND {
            let a = row * (AROUND + 1) + column;
            let b = a + AROUND + 1;
            faces.extend([[a, b, b + 1], [a, b + 1, a + 1]]);
        }
    }
    faces
}

/// The sphere as the body of a USD `Mesh` prim.
pub(super) fn sphere_usda() -> String {
    let join = |parts: Vec<String>| parts.join(",");
    let (points, coordinates) = sphere();
    let points = join(
        points
            .iter()
            .map(|[x, y, z]| format!("({x},{y},{z})"))
            .collect(),
    );
    let coordinates = join(
        coordinates
            .iter()
            .map(|[u, v]| format!("({u},{v})"))
            .collect(),
    );
    let faces = faces();
    let counts = join(vec!["3".into(); faces.len()]);
    let indices = join(faces.iter().flatten().map(usize::to_string).collect());
    format!(
        "  uniform token subdivisionScheme = \"none\"\n  int[] faceVertexCounts = [{counts}]\n  \
         int[] faceVertexIndices = [{indices}]\n  point3f[] points = [{points}]\n  \
         normal3f[] normals = [{points}] (\n   interpolation = \"vertex\"\n  )\n  \
         texCoord2f[] primvars:st = [{coordinates}] (\n   interpolation = \"vertex\"\n  )\n"
    )
}
