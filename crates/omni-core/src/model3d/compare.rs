//! #458 bounded scene comparison: triangle counts and bounds deltas only.
//! No spatial hashing, mesh differencing or alignment solving — the ticket
//! names count and bounds readouts, and nothing more.
use super::Mesh;

#[derive(Clone, Debug, PartialEq)]
pub struct SceneComparison {
    pub triangles_a: usize,
    pub triangles_b: usize,
    /// `b.bounds().0 - a.bounds().0`, per axis.
    pub min_delta: [f32; 3],
    /// `b.bounds().1 - a.bounds().1`, per axis.
    pub max_delta: [f32; 3],
    /// `b extent - a extent`, per axis.
    pub size_delta: [f32; 3],
}

impl SceneComparison {
    pub fn summary(&self) -> String {
        format!(
            "{} → {} triangles · Δmin {} · Δmax {} · Δsize {}",
            self.triangles_a,
            self.triangles_b,
            crate::model3d::format_point(self.min_delta),
            crate::model3d::format_point(self.max_delta),
            crate::model3d::format_point(self.size_delta),
        )
    }
}

pub fn compare_scenes(a: &Mesh, b: &Mesh) -> SceneComparison {
    let (amin, amax) = a.bounds();
    let (bmin, bmax) = b.bounds();
    SceneComparison {
        triangles_a: a.triangle_count(),
        triangles_b: b.triangle_count(),
        min_delta: std::array::from_fn(|i| bmin[i] - amin[i]),
        max_delta: std::array::from_fn(|i| bmax[i] - amax[i]),
        size_delta: std::array::from_fn(|i| (bmax[i] - bmin[i]) - (amax[i] - amin[i])),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comparison_reports_counts_and_bounds_deltas() {
        let a = Mesh::load("OBJ", b"v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3").unwrap();
        let b = Mesh::load(
            "OBJ",
            b"v 0 0 0\nv 2 0 0\nv 0 2 0\nf 1 2 3\nv 2 2 0\nv 3 2 0\nv 2 3 0\nf 4 5 6",
        )
        .unwrap();
        let c = compare_scenes(&a, &b);
        assert_eq!((c.triangles_a, c.triangles_b), (1, 2));
        assert_eq!(c.min_delta, [0.; 3]);
        assert_eq!(c.max_delta, [2., 2., 0.]);
        assert_eq!(c.size_delta, [2., 2., 0.]);
        let summary = c.summary();
        assert!(summary.contains("1 → 2 triangles"), "{summary}");
        assert!(summary.contains("Δsize"), "{summary}");
    }
}
