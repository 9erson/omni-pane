use super::*;
use crate::convert::{OperationKind, SourceInfo, available_targets_for_source, resolve_route};
use crate::tools::{Tool, ToolCapabilities, ToolProbe};

const EDITOR_SVG: &str = r##"<?xml version="1.0" encoding="UTF-8"?>
<!-- Created with Inkscape -->
<!DOCTYPE svg PUBLIC "-//W3C//DTD SVG 1.1//EN" "http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd">
<svg xmlns="http://www.w3.org/2000/svg" xmlns:inkscape="http://www.inkscape.org/namespaces/inkscape"
     xmlns:sodipodi="http://sodipodi.sourceforge.net/DTD/sodipodi-0.dtd"
     xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" width="20" height="20" inkscape:version="1.3">
  <sodipodi:namedview pagecolor="#ffffff"/>
  <metadata><rdf:RDF/></metadata>
  <g><g></g></g>
  <g id="keep"/>
  <g inkscape:label="Layer 1">
    <path inkscape:connector-curvature="0" d="M 1.000000,1.000000 L 9.123456,1.000000 a1 1 0 01.5.5 z"/>
    <text x="1" y="15">a <tspan>b</tspan> <tspan>c</tspan></text>
  </g>
</svg>
"##;

#[test]
fn optimize_strips_editor_data_and_keeps_content() {
    let out = optimize_svg(EDITOR_SVG, None).unwrap();
    assert!(out.len() < EDITOR_SVG.len());
    for gone in [
        "<!--", "DOCTYPE", "inkscape", "sodipodi", "metadata", "rdf", "<g></g>",
    ] {
        assert!(!out.contains(gone), "{gone} in {out}");
    }
    assert!(out.contains(r#"<g id="keep"/>"#));
    assert!(out.contains("9.123456"), "no rounding unless asked");
    assert!(out.contains("a <tspan>b</tspan> <tspan>c</tspan>"));
    roxmltree::Document::parse(&out).unwrap();
}

#[test]
fn optimize_rounds_coordinates_without_merging_arc_flags() {
    let out = optimize_svg(EDITOR_SVG, Some(2)).unwrap();
    assert!(
        out.contains(r#"d="M1 1L9.12 1a1 1 0 0 1 0.5 0.5z""#),
        "{out}"
    );
    let percent = r#"<svg xmlns="http://www.w3.org/2000/svg" width="100%"><rect width="50%" x="1.5000"/></svg>"#;
    let out = optimize_svg(percent, Some(1)).unwrap();
    assert!(out.contains(r#"width="50%""#) && out.contains(r#"x="1.5""#));
}

#[test]
fn optimize_rejects_non_svg_and_oversized_input() {
    assert!(optimize_svg("<project/>", None).is_err());
    assert!(optimize_svg("<svg>", None).is_err());
    let huge = format!("<svg>{}</svg>", " ".repeat(MAX_SVG_BYTES));
    assert!(optimize_svg(&huge, None).is_err());
}

fn logo(path: &Path) {
    let image = image::RgbImage::from_fn(64, 64, |x, y| {
        if (16..48).contains(&x) && (16..48).contains(&y) {
            image::Rgb([20, 20, 20])
        } else {
            image::Rgb([250, 250, 250])
        }
    });
    image.save(path).unwrap();
}

#[test]
fn tracing_png_and_jpeg_writes_paths_and_leaves_the_source() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["logo.png", "logo.jpg"] {
        let source = dir.path().join(name);
        logo(&source);
        let before = std::fs::read(&source).unwrap();
        for mode in [TraceMode::Color, TraceMode::Monochrome] {
            let traced = trace_image(&source, mode, TraceDetail::Medium, &|| false).unwrap();
            let doc = roxmltree::Document::parse(&traced.svg).unwrap();
            assert!(
                doc.descendants()
                    .any(|n| n.has_tag_name(("http://www.w3.org/2000/svg", "path")))
            );
            assert_eq!(traced.downscaled_to, None);
        }
        assert_eq!(std::fs::read(&source).unwrap(), before);
    }
}

#[test]
fn tracing_downscales_large_inputs_and_honors_cancel() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("big.png");
    image::RgbImage::new(2000, 1000).save(&source).unwrap();
    let traced = trace_image(&source, TraceMode::Color, TraceDetail::Low, &|| false).unwrap();
    let (w, h) = traced.downscaled_to.unwrap();
    assert!(u64::from(w) * u64::from(h) <= MAX_TRACE_PIXELS);

    let cancelled = trace_image(&source, TraceMode::Color, TraceDetail::Low, &|| true);
    assert_eq!(cancelled.unwrap_err(), "Cancelled");
    // Cancelling part way through stops the trace too.
    let polls = std::cell::Cell::new(0);
    let later = trace_image(&source, TraceMode::Color, TraceDetail::Low, &|| {
        polls.set(polls.get() + 1);
        polls.get() > 2
    });
    assert_eq!(later.unwrap_err(), "Cancelled");
}

#[test]
fn tracing_a_fully_transparent_image_reports_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("empty.png");
    image::RgbaImage::new(12, 8).save(&source).unwrap();
    for mode in [TraceMode::Color, TraceMode::Monochrome] {
        assert!(trace_image(&source, mode, TraceDetail::Medium, &|| false).is_err());
    }
}

fn ready() -> Tool {
    Tool::default()
}

#[test]
fn legacy_vector_routes_are_gated_on_their_engines() {
    let none = ToolCapabilities::default();
    for format in [
        FormatId::Eps,
        FormatId::Ps,
        FormatId::Ai,
        FormatId::Wmf,
        FormatId::Emf,
    ] {
        let source = SourceInfo::new(format);
        let targets = available_targets_for_source(&source, OperationKind::Convert, &none);
        let mut names: Vec<_> = targets.iter().map(|t| t.target).collect();
        names.sort();
        assert_eq!(
            names,
            [FormatId::Png, FormatId::Svg, FormatId::Pdf],
            "{format:?}"
        );
        assert!(targets.iter().all(|t| !t.is_available()));
        assert!(
            targets
                .iter()
                .all(|t| t.availability.reason().unwrap().contains("Requires"))
        );
    }

    // Inkscape alone cannot read PostScript.
    let inkscape = ToolCapabilities::with([(ToolId::Inkscape, ready())]);
    let eps = SourceInfo::new(FormatId::Eps);
    let svg =
        |caps| resolve_route(&eps, OperationKind::Convert, FormatId::Svg, None, caps).unwrap();
    assert!(
        svg(&inkscape)
            .availability
            .reason()
            .unwrap()
            .contains("Ghostscript")
    );
    let both =
        ToolCapabilities::with([(ToolId::Inkscape, ready()), (ToolId::Ghostscript, ready())]);
    assert!(svg(&both).availability.is_available());
}

#[test]
fn a_pdf_based_illustrator_file_is_a_pdf() {
    let dir = tempfile::tempdir().unwrap();
    let modern = dir.path().join("new.ai");
    std::fs::write(&modern, "%PDF-1.6\n").unwrap();
    let legacy = dir.path().join("old.ai");
    std::fs::write(&legacy, "%!PS-Adobe-3.0\n").unwrap();
    assert_eq!(FormatId::from_path(&modern), Some(FormatId::Pdf));
    assert_eq!(FormatId::from_path(&legacy), Some(FormatId::Ai));
}

/// Stands in for both engines: logs its arguments and writes the output.
struct FakeEngines(PathBuf);

impl ToolProbe for FakeEngines {
    fn locate(&self, _binary: &str) -> Option<PathBuf> {
        Some(self.0.clone())
    }
    fn query(&self, _: ToolId, _: &Path, _: &[&str]) -> Option<String> {
        None
    }
}

#[cfg(unix)]
#[test]
fn engines_run_hardened_and_their_pages_are_collected() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("args.log");
    let script = dir.path().join("engine.sh");
    std::fs::write(
        &script,
        format!(
            r#"#!/bin/sh
echo "$@" >> "{}"
for arg; do
  case "$arg" in
    -sOutputFile=*%d*) out="${{arg#-sOutputFile=}}"; base="${{out%\%d.png}}"; echo 1 > "${{base}}1.png"; echo 2 > "${{base}}2.png" ;;
    -sOutputFile=*) echo pdf > "${{arg#-sOutputFile=}}" ;;
    --export-filename=*) echo vec > "${{arg#--export-filename=}}" ;;
  esac
done
"#,
            log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let tools = ToolRegistry::new(FakeEngines(script));
    let source = dir.path().join("art $(x).eps");
    std::fs::write(&source, "%!PS").unwrap();
    let run = |op, target| {
        let stage = JobStage::beside(&source).unwrap();
        let staged = execute(
            op,
            target,
            &source,
            &stage,
            &OptionValues::new(),
            &tools,
            &|| false,
        )
        .unwrap();
        staged.files.len()
    };
    assert_eq!(run(VectorOp::PostScript, FormatId::Png), 2);
    assert_eq!(run(VectorOp::PostScript, FormatId::Pdf), 1);
    assert_eq!(run(VectorOp::PostScript, FormatId::Svg), 1);
    assert_eq!(run(VectorOp::Metafile, FormatId::Png), 1);
    let log = std::fs::read_to_string(log).unwrap();
    assert!(log.contains("-dSAFER"), "{log}");
    assert!(log.contains("-dEPSCrop"), "{log}");
    assert!(log.contains("art $(x).eps"), "no shell expansion: {log}");
    assert!(log.contains("--export-dpi=150"), "{log}");
}
