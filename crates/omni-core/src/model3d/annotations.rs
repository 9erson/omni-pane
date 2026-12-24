//! #458 surface annotation records and their JSON sidecar.
//!
//! Annotations are session state in the viewer. The 3D formats this viewer
//! renders are read-only here (bounded parsers never rewrite assets), so the
//! explicit persistence is a sidecar copy: `scene.obj` saves to a
//! never-overwrite `scene-annotations.json` sibling and re-reads it on
//! reload. Nothing touches the asset itself.
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Bounded pin list: the sidecar and the session both cap here.
pub const ANNOTATION_LIMIT: usize = 64;
/// Labels are bounded like every other inspected text (`label()`).
pub const LABEL_MAX: usize = 120;

/// Pin palette, cycled in placement order.
pub const ANNOTATION_COLORS: [[u8; 4]; 6] = [
    [255, 99, 71, 255],
    [255, 196, 0, 255],
    [80, 220, 100, 255],
    [0, 170, 255, 255],
    [186, 104, 250, 255],
    [255, 255, 255, 255],
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Annotation {
    pub id: u64,
    /// Anchored world-space surface point from the probe hit.
    pub point: [f32; 3],
    /// Geometric face normal at the hit, facing the camera.
    pub normal: [f32; 3],
    /// World units from the camera's eye plane to the hit.
    pub distance: f32,
    pub label: String,
    /// Index into [`ANNOTATION_COLORS`].
    pub color: usize,
}

impl Annotation {
    pub fn new(id: u64, point: [f32; 3], normal: [f32; 3], distance: f32, color: usize) -> Self {
        Self {
            id,
            point,
            normal,
            distance,
            label: format!("Pin {id}"),
            color: color % ANNOTATION_COLORS.len(),
        }
    }

    /// Clamp the label like every inspected text: control characters
    /// stripped, bounded length.
    pub fn set_label(&mut self, text: &str) {
        self.label = super::label(text);
    }

    pub fn color(&self) -> [u8; 4] {
        ANNOTATION_COLORS
            .get(self.color)
            .copied()
            .unwrap_or(ANNOTATION_COLORS[0])
    }

    pub fn cycle_color(&mut self) {
        self.color = (self.color + 1) % ANNOTATION_COLORS.len();
    }
}

const VERSION: u64 = 1;

#[derive(Serialize, Deserialize)]
struct Sidecar {
    version: u64,
    annotations: Vec<Annotation>,
}

pub fn annotations_json(annotations: &[Annotation]) -> String {
    serde_json::to_string(&Sidecar {
        version: VERSION,
        annotations: annotations.to_vec(),
    })
    .unwrap_or_default()
}

/// Accepts only complete, bounded, finite sidecars of exactly version 1.
pub fn parse_annotations(bytes: &[u8]) -> Result<Vec<Annotation>, String> {
    let sidecar: Sidecar =
        serde_json::from_slice(bytes).map_err(|_| "Not an annotations sidecar.".to_string())?;
    if sidecar.version != VERSION {
        return Err(format!(
            "Unsupported annotations sidecar version {}.",
            sidecar.version
        ));
    }
    if sidecar.annotations.len() > ANNOTATION_LIMIT {
        return Err(format!("Too many annotations (limit {ANNOTATION_LIMIT})."));
    }
    for a in &sidecar.annotations {
        if !a.point.iter().chain(a.normal.iter()).all(|v| v.is_finite()) || !a.distance.is_finite()
        {
            return Err("Annotation carries non-finite coordinates.".into());
        }
        if a.color >= ANNOTATION_COLORS.len() {
            return Err("Unknown annotation color index.".into());
        }
        if a.label.chars().any(char::is_control) {
            return Err("Annotation label carries control characters.".into());
        }
    }
    Ok(sidecar.annotations)
}

/// Where a reload reads saved annotations from: the plain sibling name.
pub fn annotations_sidecar_path(source: &Path) -> PathBuf {
    let file_name = source
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let stem = Path::new(file_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(file_name);
    source
        .parent()
        .unwrap_or(Path::new(""))
        .join(format!("{stem}-annotations.json"))
}

/// Never-overwrite save target for explicit Save Annotations Copy, rotating
/// to `scene-annotations-1.json` and so on when names are occupied.
pub fn annotations_export_path(source: &Path) -> PathBuf {
    let file_name = source
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let stem = Path::new(file_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(file_name);
    let parent = source.parent().unwrap_or(Path::new(""));
    crate::media_transforms::avoid_collision(parent, format!("{stem}-annotations.json"), source)
}

/// Write an annotations sidecar without overwriting an existing file or
/// following symlinks (exclusive create via `O_CREAT | O_EXCL`).
pub fn write_annotations_exclusive(output: &Path, json: &str) -> Result<(), String> {
    use std::io::Write as _;
    let mut file = crate::media_transforms::open_output_exclusive(output)?;
    let written = file
        .write_all(json.as_bytes())
        .and_then(|()| file.flush())
        .map_err(|e| e.to_string());
    if written.is_err() {
        let _ = std::fs::remove_file(output);
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn annotations_round_trip_through_the_json_sidecar_with_bounds() {
        let mut a = Annotation::new(1, [0.5, 0.25, -1.], [0., 0., 1.], 3.25, 2);
        assert_eq!(a.label, "Pin 1");
        assert_eq!(a.color(), ANNOTATION_COLORS[2]);
        a.set_label("flange edge\n\tx");
        assert_eq!(a.label, "flange edgex", "control characters are stripped");
        let json = annotations_json(&[a.clone()]);
        let back = parse_annotations(json.as_bytes()).unwrap();
        assert_eq!(back, vec![a]);
        // Labels clamp at write time, so round-trips stay bounded.
        let mut big = Annotation::new(2, [0.; 3], [0., 1., 0.], 1., 0);
        big.set_label(&"x".repeat(500));
        assert_eq!(big.label.chars().count(), LABEL_MAX);
        assert_eq!(
            parse_annotations(annotations_json(&[big]).as_bytes()).unwrap()[0]
                .label
                .chars()
                .count(),
            LABEL_MAX
        );
        // Refusals: foreign JSON, foreign versions, overflow, non-finite
        // geometry, unknown colors.
        assert!(parse_annotations(b"{}").is_err());
        assert!(parse_annotations(br#"{"version":9,"annotations":[]}"#).is_err());
        let flood: Vec<_> = (0..(ANNOTATION_LIMIT + 1) as u64)
            .map(|i| Annotation::new(i, [0.; 3], [0., 0., 1.], 1., 0))
            .collect();
        assert!(parse_annotations(annotations_json(&flood).as_bytes()).is_err());
        assert_eq!(
            parse_annotations(annotations_json(&flood[..ANNOTATION_LIMIT]).as_bytes())
                .unwrap()
                .len(),
            ANNOTATION_LIMIT
        );
        assert!(parse_annotations(
            br#"{"version":1,"annotations":[{"id":1,"point":[0,0,0],"normal":[0,0,0],"distance":1,"label":"","color":99}]}"#
        )
        .is_err());
        assert!(parse_annotations(
            br#"{"version":1,"annotations":[{"id":1,"point":[0,0,0],"normal":[0,0,1],"distance":1,"label":"","color":0}],"version":1}"#
        )
        .is_err());
        assert!(parse_annotations(
            br#"{"version":1,"annotations":[{"id":1,"point":[0,0],"normal":[0,0,1],"distance":1,"label":"","color":0}]}"#
        )
        .is_err());
    }

    #[test]
    fn color_cycles_through_the_palette() {
        let mut a = Annotation::new(7, [0.; 3], [0., 0., 1.], 1., ANNOTATION_COLORS.len() - 1);
        a.cycle_color();
        assert_eq!(a.color(), ANNOTATION_COLORS[0], "wraps to the first color");
    }

    #[test]
    fn annotation_sidecars_live_beside_the_asset_and_never_overwrite() {
        let dir = std::env::temp_dir().join(format!("omni-annot-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("scene.obj");
        std::fs::write(&source, b"v 0 0 0\n").unwrap();
        assert_eq!(
            annotations_sidecar_path(&source),
            dir.join("scene-annotations.json")
        );
        assert_eq!(
            annotations_export_path(&source),
            dir.join("scene-annotations.json"),
            "first save takes the plain sibling name"
        );
        std::fs::write(dir.join("scene-annotations.json"), b"x").unwrap();
        assert_eq!(
            annotations_export_path(&source),
            dir.join("scene-annotations-1.json"),
            "occupied names rotate to numbered siblings"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn write_annotations_exclusive_refuses_existing_files_and_symlinks() {
        let dir = std::env::temp_dir().join(format!(
            "omni-annot-excl-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let existing = dir.join("scene-annotations.json");
        std::fs::write(&existing, b"keep-me").unwrap();
        assert!(
            write_annotations_exclusive(&existing, r#"{"version":1,"annotations":[]}"#).is_err()
        );
        assert_eq!(std::fs::read_to_string(&existing).unwrap(), "keep-me");

        #[cfg(unix)]
        {
            let target = dir.join("target.json");
            std::fs::write(&target, b"target-intact").unwrap();
            let live_link = dir.join("live-link.json");
            std::os::unix::fs::symlink(&target, &live_link).unwrap();
            assert!(
                write_annotations_exclusive(&live_link, r#"{"version":1,"annotations":[]}"#)
                    .is_err()
            );
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "target-intact");

            let missing_target = dir.join("missing-target.json");
            let dangling_link = dir.join("dangling-link.json");
            std::os::unix::fs::symlink(&missing_target, &dangling_link).unwrap();
            assert!(
                write_annotations_exclusive(&dangling_link, r#"{"version":1,"annotations":[]}"#)
                    .is_err()
            );
            assert!(
                !missing_target.exists(),
                "dangling symlink target must not be created"
            );
        }

        let fresh = dir.join("fresh-annotations.json");
        let payload = r#"{"version":1,"annotations":[]}"#;
        write_annotations_exclusive(&fresh, payload).unwrap();
        assert_eq!(std::fs::read_to_string(&fresh).unwrap(), payload);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
