//! Vector conversions (#630): SVG optimization, raster tracing, SVG to vector
//! PDF, and the optional Ghostscript / Inkscape routes for PostScript and
//! Windows metafiles. Everything writes into a caller-owned stage folder and
//! never modifies the source.

mod optimize;
#[cfg(test)]
mod tests;
mod trace;

pub use optimize::{MAX_SVG_BYTES, optimize_svg};
pub use trace::{MAX_TRACE_PIXELS, TraceDetail, TraceMode, trace_image};

use crate::convert::exec::SvgSize;
use crate::convert::{FormatId, OptionValue, OptionValues};
use crate::jobs::{Collision, JobContext, JobStage};
use crate::tools::{ToolId, ToolLimits, ToolRegistry};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VectorOp {
    SvgPdf,
    SvgOptimize,
    Trace,
    /// EPS, PostScript and non-PDF Illustrator files.
    PostScript,
    /// WMF and EMF.
    Metafile,
    /// DXF, and DWG through LibreDWG (#646).
    Cad,
    /// 3D mesh transcoding (#646).
    Mesh,
}

/// Turns an SVG file into PDF bytes. The renderer lives in the app crate,
/// which registers it here.
pub type SvgPdfWriter = fn(&Path) -> Result<Vec<u8>, String>;

static SVG_PDF_WRITER: OnceLock<SvgPdfWriter> = OnceLock::new();

pub fn set_svg_pdf_writer(writer: SvgPdfWriter) {
    let _ = SVG_PDF_WRITER.set(writer);
}

const LIMITS: ToolLimits = ToolLimits {
    timeout: Duration::from_secs(120),
    max_output_bytes: 256 * 1024 * 1024,
};

/// Files written into the stage, in page order.
#[derive(Debug)]
pub struct Staged {
    pub files: Vec<PathBuf>,
    /// Something the user should know, such as a downscaled trace.
    pub note: Option<String>,
}

#[allow(clippy::too_many_arguments)]
pub fn execute(
    op: VectorOp,
    target: FormatId,
    source: &Path,
    stage: &JobStage,
    values: &OptionValues,
    tools: &ToolRegistry,
    cancelled: &dyn Fn() -> bool,
) -> Result<Staged, String> {
    let out = stage.file(&format!("out.{}", target.extension()));
    let mut note = None;
    match op {
        VectorOp::SvgPdf => {
            let writer = SVG_PDF_WRITER
                .get()
                .ok_or("SVG rendering is unavailable in this process")?;
            write(&out, &writer(source)?)?;
        }
        VectorOp::SvgOptimize => {
            let precision = values
                .get("round")
                .and_then(OptionValue::as_bool)
                .unwrap_or(false)
                .then(|| int(values, "precision", 3).clamp(0, 8) as usize);
            let size = std::fs::metadata(source).map_err(|e| e.to_string())?.len();
            if size > MAX_SVG_BYTES as u64 {
                return Err("SVG file is too large to optimize".into());
            }
            let text = std::fs::read_to_string(source).map_err(|e| e.to_string())?;
            write(&out, optimize_svg(&text, precision)?.as_bytes())?;
        }
        VectorOp::Trace => {
            let choice = |key| values.get(key).and_then(OptionValue::as_choice);
            let mode = match choice("trace_mode") {
                Some("mono") => TraceMode::Monochrome,
                _ => TraceMode::Color,
            };
            let detail = match choice("trace_detail") {
                Some("low") => TraceDetail::Low,
                Some("high") => TraceDetail::High,
                _ => TraceDetail::Medium,
            };
            let traced = trace_image(source, mode, detail, cancelled)?;
            if let Some((width, height)) = traced.downscaled_to {
                note = Some(format!("Traced at a reduced {width} × {height} px"));
            }
            write(&out, traced.svg.as_bytes())?;
        }
        VectorOp::Cad => {
            note = cad(target, source, stage, &out, values, tools, cancelled)?;
        }
        VectorOp::Mesh => {
            let ascii = values.get("encoding").and_then(OptionValue::as_choice) == Some("ascii");
            note = Some(crate::mesh_convert::convert(source, &out, target, ascii)?.message());
        }
        VectorOp::PostScript | VectorOp::Metafile => {
            return engines(op, target, source, stage, values, tools, cancelled);
        }
    }
    Ok(Staged {
        files: vec![out],
        note,
    })
}

/// DXF (or DWG, or an already projected SVG draft) to `target`.
fn cad(
    target: FormatId,
    source: &Path,
    stage: &JobStage,
    out: &Path,
    values: &OptionValues,
    tools: &ToolRegistry,
    cancelled: &dyn Fn() -> bool,
) -> Result<Option<String>, String> {
    let extension = source.extension().unwrap_or_default().to_ascii_lowercase();
    let mut dxf = source.to_path_buf();
    if extension == "dwg" {
        let folder = stage.file("dwg");
        std::fs::create_dir(&folder).map_err(|e| e.to_string())?;
        dxf = folder.join("drawing.dxf");
        tools
            .command(ToolId::LibreDwg)
            .map_err(|e| e.to_string())?
            .args([OsString::from("-o"), dxf.clone().into(), source.into()])
            .output(&folder)
            .run(&LIMITS, cancelled)
            .map_err(|e| e.to_string())?;
        if target == FormatId::Dxf {
            std::fs::rename(&dxf, out).map_err(|e| e.to_string())?;
            return Ok(None);
        }
    }
    let mut note = None;
    // A viewer draft already has its hidden layers left out.
    let svg = if extension == "svg" {
        std::fs::read_to_string(source).map_err(|e| e.to_string())?
    } else {
        let drawing = crate::cad::read(&dxf)?;
        if drawing.skipped > 0 {
            note = Some(format!("{} entities were not drawn", drawing.skipped));
        }
        drawing.svg(&drawing.off_layers())
    };
    match target {
        FormatId::Svg => write(out, svg.as_bytes())?,
        FormatId::Pdf => write(out, &crate::svg_render::text_to_pdf(&svg)?)?,
        FormatId::Png | FormatId::Jpeg => {
            let side = int(values, "cad_size", 2048).clamp(256, 8192) as u32;
            let pixels = crate::svg_render::rasterize_text(&svg, SvgSize::AtLeast(side))?;
            // The sheet is opaque, so JPEG loses no transparency.
            let pixels = image::DynamicImage::ImageRgba8(pixels);
            match target {
                FormatId::Png => pixels.save_with_format(out, image::ImageFormat::Png),
                _ => image::DynamicImage::ImageRgb8(pixels.into_rgb8())
                    .save_with_format(out, image::ImageFormat::Jpeg),
            }
            .map_err(|e| e.to_string())?;
        }
        other => return Err(format!("{} is not a drawing export", other.label())),
    }
    Ok(note)
}

/// Publishes the staged files: the first as `wanted`, later pages beside it.
pub fn publish(
    ctx: &JobContext,
    staged: &Staged,
    wanted: &Path,
    collision: Collision,
) -> Result<PathBuf, String> {
    let stem = wanted.file_stem().unwrap_or_default().to_string_lossy();
    let mut first = None;
    for (index, file) in staged.files.iter().enumerate() {
        let requested = match index {
            0 => wanted.to_owned(),
            _ => wanted.with_file_name(format!(
                "{stem}-page{}.{}",
                index + 1,
                file.extension().unwrap_or_default().to_string_lossy()
            )),
        };
        let output = ctx.publish(file, &requested, collision)?;
        first.get_or_insert(output);
    }
    first.ok_or_else(|| "The engine wrote no output".into())
}

fn int(values: &OptionValues, key: &str, default: i64) -> i64 {
    values
        .get(key)
        .and_then(OptionValue::as_int)
        .unwrap_or(default)
}

fn write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|e| e.to_string())
}

fn engines(
    op: VectorOp,
    target: FormatId,
    source: &Path,
    stage: &JobStage,
    values: &OptionValues,
    tools: &ToolRegistry,
    cancelled: &dyn Fn() -> bool,
) -> Result<Staged, String> {
    let dpi = int(values, "vector_dpi", 150).clamp(36, 600);
    let pages = stage.file("pages");
    std::fs::create_dir(&pages).map_err(|e| e.to_string())?;
    let extension = target.extension();
    let single = pages.join(format!("out.{extension}"));
    match (op, target) {
        (VectorOp::PostScript, FormatId::Png) => {
            // `%` is a page-number pattern to Ghostscript.
            let pattern = format!("{}/page-%d.png", pages.to_string_lossy().replace('%', "%%"));
            let args = vec![
                OsString::from("-sDEVICE=pngalpha"),
                format!("-r{dpi}").into(),
                "-dTextAlphaBits=4".into(),
                "-dGraphicsAlphaBits=4".into(),
            ];
            ghostscript(source, &pattern, args, &pages, tools, cancelled)?;
        }
        (VectorOp::PostScript, FormatId::Pdf) => {
            pdf_from_postscript(source, &single, &pages, tools, cancelled)?;
        }
        (VectorOp::PostScript, FormatId::Svg) => {
            // Inkscape cannot read PostScript without help: go through PDF.
            let intermediate = stage.file("intermediate");
            std::fs::create_dir(&intermediate).map_err(|e| e.to_string())?;
            let pdf = intermediate.join("page.pdf");
            pdf_from_postscript(source, &pdf, &intermediate, tools, cancelled)?;
            inkscape(&pdf, target, &single, dpi, tools, cancelled)?;
        }
        _ => inkscape(source, target, &single, dpi, tools, cancelled)?,
    }
    let files: Vec<PathBuf> = if single.is_file() {
        vec![single]
    } else {
        (1..)
            .map(|page| pages.join(format!("page-{page}.png")))
            .take_while(|path| path.is_file())
            .collect()
    };
    if files.is_empty() {
        return Err("The engine wrote no output".into());
    }
    Ok(Staged { files, note: None })
}

fn pdf_from_postscript(
    source: &Path,
    out: &Path,
    folder: &Path,
    tools: &ToolRegistry,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), String> {
    let out = out.to_string_lossy().replace('%', "%%");
    let args = vec![OsString::from("-sDEVICE=pdfwrite")];
    ghostscript(source, &out, args, folder, tools, cancelled)
}

fn ghostscript(
    source: &Path,
    output: &str,
    mut args: Vec<OsString>,
    folder: &Path,
    tools: &ToolRegistry,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), String> {
    // Encapsulated files carry their own bounding box instead of a page size.
    let encapsulated = source
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("eps") || e.eq_ignore_ascii_case("ai"));
    if encapsulated {
        args.push("-dEPSCrop".into());
    }
    args.push(format!("-sOutputFile={output}").into());
    args.push("-f".into());
    args.push(source.into());
    tools
        .command(ToolId::Ghostscript)
        .map_err(|e| e.to_string())?
        .args(args)
        .output(folder)
        .run(&LIMITS, cancelled)
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn inkscape(
    source: &Path,
    target: FormatId,
    out: &Path,
    dpi: i64,
    tools: &ToolRegistry,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), String> {
    let mut args: Vec<OsString> = vec![format!("--export-type={}", target.extension()).into()];
    if target == FormatId::Svg {
        args.push("--export-plain-svg".into());
    }
    if target == FormatId::Png {
        args.push(format!("--export-dpi={dpi}").into());
    }
    let mut filename = OsString::from("--export-filename=");
    filename.push(out);
    args.push(filename);
    args.push(source.into());
    tools
        .command(ToolId::Inkscape)
        .map_err(|e| e.to_string())?
        .args(args)
        .output(out)
        .run(&LIMITS, cancelled)
        .map_err(|e| e.to_string())?;
    Ok(())
}
