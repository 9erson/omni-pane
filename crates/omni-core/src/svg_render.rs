//! SVG converters shared by the app and `omni-convert`: rasterizing to pixels
//! and writing vector PDF. External image hrefs (remote URLs and local paths)
//! are blocked; embedded `data:` URIs keep working.

use std::sync::{Arc, LazyLock};

use crate::convert::exec::SvgSize;
use crate::viewer::{PreparedSvg, SvgXmlError, prepare_svg_for_render};

/// Process-wide font database: the system fonts plus the bundled Bravura music
/// font, initialized on the background thread of the first SVG render so app
/// launch never pays the system font scan.
static SVG_FONTDB: LazyLock<Arc<usvg::fontdb::Database>> = LazyLock::new(|| {
    let mut db = usvg::fontdb::Database::new();
    db.load_system_fonts();
    // Engraved scores (#666) set dynamics and tempo notes in Bravura.
    if let Some(assets) = crate::engraving_assets::installed()
        && let Err(error) = db.load_font_file(&assets.bravura)
    {
        crate::observability::error(
            "omni_core::svg_render",
            "bravura_load_error",
            format!("Unable to load the Bravura music font: {error}"),
            None,
        );
    }
    Arc::new(db)
});

/// `usvg` options for the viewer: no `resources_dir` resolution and an image
/// href resolver that blocks external URLs and arbitrary local filesystem
/// reads while preserving embedded `data:` URIs.
pub fn svg_usvg_options() -> usvg::Options<'static> {
    let mut options = usvg::Options::default();
    options.resources_dir = None;
    options.fontdb = SVG_FONTDB.clone();
    options.image_href_resolver = usvg::ImageHrefResolver {
        resolve_data: usvg::ImageHrefResolver::default_data_resolver(),
        resolve_string: Box::new(|_href: &str, _options: &usvg::Options| None),
    };
    options
}

/// Normalize SVG source in memory, or say where its XML is broken.
pub fn prepare_source(text: &str) -> Result<String, String> {
    let prepared: PreparedSvg = prepare_svg_for_render(text).map_err(|err: SvgXmlError| {
        format!(
            "XML error at line {}, col {}: {}",
            err.line, err.col, err.message
        )
    })?;
    Ok(prepared.text)
}

/// Hand these renderers to the conversion engine.
pub fn register_converters() {
    crate::convert::exec::set_svg_rasterizer(rasterize_rgba);
    crate::vector_convert::set_svg_pdf_writer(svg_to_pdf);
}

fn file_tree(path: &std::path::Path) -> Result<usvg::Tree, String> {
    let too_big = std::fs::metadata(path).map_err(|e| e.to_string())?.len()
        > crate::viewer::MAX_SVG_INSPECT_BYTES as u64;
    if too_big {
        return Err("SVG file is too large to rasterize".into());
    }
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    text_tree(&text)
}

fn text_tree(text: &str) -> Result<usvg::Tree, String> {
    usvg::Tree::from_str(&prepare_source(text)?, &svg_usvg_options())
        .map_err(|err| format!("Unable to parse SVG: {err}"))
}

/// Straight-alpha pixels of the SVG file at `path` for conversion to a raster
/// file (#628), at its own size or the requested one (#630).
pub fn rasterize_rgba(path: &std::path::Path, size: SvgSize) -> Result<image::RgbaImage, String> {
    rasterize_tree(file_tree(path)?, size)
}

/// The drawing's own size in SVG units.
pub fn natural_size(path: &std::path::Path) -> Result<(f64, f64), String> {
    let size = file_tree(path)?.size();
    Ok((size.width().into(), size.height().into()))
}

/// [`rasterize_rgba`] for SVG text this app generated (#646).
pub fn rasterize_text(text: &str, size: SvgSize) -> Result<image::RgbaImage, String> {
    rasterize_tree(text_tree(text)?, size)
}

fn rasterize_tree(tree: usvg::Tree, size: SvgSize) -> Result<image::RgbaImage, String> {
    let natural = tree.size();
    let (width, height, scale) = match size {
        SvgSize::Canvas(width, height) => {
            let scale = (width as f32 / natural.width()).min(height as f32 / natural.height());
            (width, height, scale)
        }
        SvgSize::AtLeast(_) | SvgSize::Scale(_) => {
            let scale = match size {
                SvgSize::Scale(factor) => factor as f32,
                SvgSize::AtLeast(side) => {
                    (side as f32 / natural.width().max(natural.height())).max(1.0)
                }
                SvgSize::Canvas(..) => 1.0,
            };
            let scaled = natural
                .to_int_size()
                .scale_by(scale)
                .ok_or("Invalid SVG raster target")?;
            (scaled.width(), scaled.height(), scale)
        }
    };
    if crate::media_transforms::exceeds_pixel_cap(width.into(), height.into()) {
        return Err(crate::image_encode::TOO_LARGE.into());
    }
    let mut pixmap = tiny_skia::Pixmap::new(width, height)
        .ok_or_else(|| "Invalid SVG raster target".to_string())?;
    // Centre the drawing when the canvas has another aspect ratio.
    let offset = match size {
        SvgSize::Canvas(..) => (
            (width as f32 - natural.width() * scale) / 2.0,
            (height as f32 - natural.height() * scale) / 2.0,
        ),
        _ => (0.0, 0.0),
    };
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale).post_translate(offset.0, offset.1),
        &mut pixmap.as_mut(),
    );
    Ok(unpremultiplied(pixmap))
}

/// The SVG file as a one-page vector PDF; one SVG unit is 1/96 inch.
pub fn svg_to_pdf(path: &std::path::Path) -> Result<Vec<u8>, String> {
    tree_to_pdf(file_tree(path)?)
}

/// [`svg_to_pdf`] for SVG text this app generated (#646).
pub fn text_to_pdf(text: &str) -> Result<Vec<u8>, String> {
    tree_to_pdf(text_tree(text)?)
}

/// One page from the score engraver as a one-page vector PDF. Its size is
/// the engraver's doing, so the file size cap for SVG documents does not
/// apply.
pub fn engraved_page_to_pdf(svg: &str) -> Result<Vec<u8>, String> {
    let tree = usvg::Tree::from_str(svg, &svg_usvg_options())
        .map_err(|err| format!("Unable to parse SVG: {err}"))?;
    tree_to_pdf(tree)
}

fn tree_to_pdf(tree: usvg::Tree) -> Result<Vec<u8>, String> {
    let page = svg2pdf::PageOptions { dpi: 96.0 };
    svg2pdf::to_pdf(&tree, svg2pdf::ConversionOptions::default(), page)
        .map_err(|err| format!("Unable to write the PDF: {err}"))
}

/// A `tiny-skia` pixmap as straight-alpha pixels.
pub fn unpremultiplied(pixmap: tiny_skia::Pixmap) -> image::RgbaImage {
    let (width, height) = (pixmap.width(), pixmap.height());
    let mut rgba = image::RgbaImage::from_raw(width, height, pixmap.take())
        .expect("pixmap dimensions match the buffer");
    for pixel in rgba.chunks_exact_mut(4) {
        let alpha = pixel[3] as u32;
        if alpha < 255 {
            let round = alpha / 2;
            let un = |c: u8| {
                if alpha == 0 {
                    0
                } else {
                    (((c as u32 * 255 + round) / alpha).min(255)) as u8
                }
            };
            pixel[0] = un(pixel[0]);
            pixel[1] = un(pixel[1]);
            pixel[2] = un(pixel[2]);
        }
    }
    rgba
}
