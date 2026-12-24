//! Safe off-main-thread SVG rasterization (#377).
//!
//! `omni-core` stays free of `resvg`/`usvg`; this module is the only place the
//! image viewer touches them. The system font database is loaded once, lazily,
//! on whatever background thread first renders an SVG, so app launch never
//! stalls while embedded `<text>` still renders accurately. External image
//! hrefs (remote URLs and arbitrary local filesystem paths) are blocked;
//! embedded `data:` URIs keep working.

use gpui::RenderImage;
use omni_core::convert::exec::SvgSize;
use omni_core::viewer::{
    SvgXmlError, clamp_svg_logical_size, plan_svg_raster_target, prepare_svg_for_render,
};
use std::sync::{Arc, LazyLock};

/// Initial raster scale: 2x Retina, bounded by the core planner.
pub(crate) const SVG_RASTER_SCALE: f64 = 2.0;

/// Process-wide system font database, initialized on the background thread of
/// the first SVG render so app launch never pays the system font scan.
static SVG_FONTDB: LazyLock<Arc<usvg::fontdb::Database>> = LazyLock::new(|| {
    let mut db = usvg::fontdb::Database::new();
    db.load_system_fonts();
    Arc::new(db)
});

/// `usvg` options for the viewer: no `resources_dir` resolution and an image
/// href resolver that blocks external URLs and arbitrary local filesystem
/// reads while preserving embedded `data:` URIs.
pub(crate) fn svg_usvg_options() -> usvg::Options<'static> {
    let mut options = usvg::Options::default();
    options.resources_dir = None;
    options.fontdb = SVG_FONTDB.clone();
    options.image_href_resolver = usvg::ImageHrefResolver {
        resolve_data: usvg::ImageHrefResolver::default_data_resolver(),
        resolve_string: Box::new(|_href: &str, _options: &usvg::Options| None),
    };
    options
}

/// A fully rasterized SVG, ready to hand to GPUI off the main thread.
pub(crate) struct SvgRaster {
    /// Logical size (clamped to at least 1×1 px).
    pub logical: (u32, u32),
    /// Planned 2x Retina raster target (bounded to `1..=SVG_RASTER_MAX_PX`).
    pub target: (u32, u32),
    /// True only when the planner actually capped an axis at the limit.
    pub capped: bool,
    pub image: Arc<RenderImage>,
}

/// Rasterize normalized SVG source into a GPUI render image. Pure with respect
/// to the filesystem: normalization and namespace injection are in-memory only.
pub(crate) fn rasterize_svg(text: &str) -> Result<SvgRaster, String> {
    let prepared = prepare_source(text)?;
    let options = svg_usvg_options();
    let tree = usvg::Tree::from_str(&prepared, &options)
        .map_err(|err| format!("Unable to parse SVG: {err}"))?;
    let size = tree.size();
    let logical = clamp_svg_logical_size(size.width() as f64, size.height() as f64);
    let (target, capped) = plan_svg_raster_target(logical, SVG_RASTER_SCALE);
    render_tree(tree, size, logical, target, capped)
}

/// Rasterize an SVG at an explicit zoom/viewport-planned target (#378). The
/// target must come from [`omni_core::viewer::plan_svg_zoom_raster_target`],
/// which already preserves aspect ratio and bounds every axis to
/// `1..=SVG_RASTER_MAX_PX`. `capped` is the planner's downsampling verdict and
/// is carried through so the viewer only reports `Downsampled` when the limit
/// actually applied.
pub(crate) fn rasterize_svg_for_target(
    text: &str,
    target: (u32, u32),
    capped: bool,
) -> Result<SvgRaster, String> {
    let prepared = prepare_source(text)?;
    let options = svg_usvg_options();
    let tree = usvg::Tree::from_str(&prepared, &options)
        .map_err(|err| format!("Unable to parse SVG: {err}"))?;
    let size = tree.size();
    let logical = clamp_svg_logical_size(size.width() as f64, size.height() as f64);
    render_tree(tree, size, logical, target, capped)
}

fn prepare_source(text: &str) -> Result<String, String> {
    let prepared: omni_core::viewer::PreparedSvg =
        prepare_svg_for_render(text).map_err(|err: SvgXmlError| {
            format!(
                "XML error at line {}, col {}: {}",
                err.line, err.col, err.message
            )
        })?;
    Ok(prepared.text)
}

fn render_tree(
    tree: usvg::Tree,
    size: usvg::Size,
    logical: (u32, u32),
    target: (u32, u32),
    capped: bool,
) -> Result<SvgRaster, String> {
    let mut pixmap = tiny_skia::Pixmap::new(target.0, target.1)
        .ok_or_else(|| "Invalid SVG raster target".to_string())?;
    let scale = if size.width() > 0.0 && size.height() > 0.0 {
        (target.0 as f32 / size.width()).min(target.1 as f32 / size.height())
    } else {
        1.0
    };
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    Ok(SvgRaster {
        logical,
        target,
        capped,
        image: pixmap_to_render_image(pixmap),
    })
}

/// Hands the converters in `omni-core` their SVG renderers.
pub(crate) fn register_converters() {
    omni_core::convert::exec::set_svg_rasterizer(rasterize_rgba);
    omni_core::vector_convert::set_svg_pdf_writer(svg_to_pdf);
}

/// Parses an SVG file under the viewer's size cap and href blocking.
fn file_tree(path: &std::path::Path) -> Result<usvg::Tree, String> {
    let too_big = std::fs::metadata(path).map_err(|e| e.to_string())?.len()
        > omni_core::viewer::MAX_SVG_INSPECT_BYTES as u64;
    if too_big {
        return Err("SVG file is too large to rasterize".into());
    }
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    usvg::Tree::from_str(&prepare_source(&text)?, &svg_usvg_options())
        .map_err(|err| format!("Unable to parse SVG: {err}"))
}

/// Straight-alpha pixels of the SVG file at `path` for conversion to a raster
/// file (#628), at its own size or the requested one (#630).
pub(crate) fn rasterize_rgba(
    path: &std::path::Path,
    size: SvgSize,
) -> Result<image::RgbaImage, String> {
    let tree = file_tree(path)?;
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
    if omni_core::media_transforms::exceeds_pixel_cap(width.into(), height.into()) {
        return Err(omni_core::image_encode::TOO_LARGE.into());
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
pub(crate) fn svg_to_pdf(path: &std::path::Path) -> Result<Vec<u8>, String> {
    let tree = file_tree(path)?;
    let page = svg2pdf::PageOptions { dpi: 96.0 };
    svg2pdf::to_pdf(&tree, svg2pdf::ConversionOptions::default(), page)
        .map_err(|err| format!("Unable to write the PDF: {err}"))
}

fn unpremultiplied(pixmap: tiny_skia::Pixmap) -> image::RgbaImage {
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

/// Shared RGBA-to-BGRA conversion helper: converts a `tiny_skia` premultiplied
/// RGBA pixmap into a GPUI [`RenderImage`] frame off the main thread. Pixels
/// are un-premultiplied, then the R and B channels are swapped to the BGRA
/// layout GPUI expects (same swap as `viewer::rgba_to_bgra_frame`).
pub(crate) fn pixmap_to_render_image(pixmap: tiny_skia::Pixmap) -> Arc<RenderImage> {
    let rgba = unpremultiplied(pixmap);
    // The shared helper swaps premultiplied-free RGBA into the BGRA frame
    // GPUI expects (viewer::rgba_to_bgra_frame).
    crate::viewer::rgba_to_render_image(rgba)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn err_of(result: Result<SvgRaster, String>) -> String {
        match result {
            Err(err) => err,
            Ok(_) => panic!("expected an error"),
        }
    }

    #[::core::prelude::v1::test]
    fn rasterizes_svg_without_xmlns_by_injecting_it_in_memory() {
        let source =
            "<svg width=\"16\" height=\"16\"><rect width=\"8\" height=\"8\" fill=\"red\"/></svg>";
        let raster = rasterize_svg(source).expect("missing xmlns must not fail rasterization");
        assert_eq!(raster.logical, (16, 16));
        assert_eq!(raster.target, (32, 32));
        assert!(!raster.capped);
    }

    #[::core::prelude::v1::test]
    fn rasterizes_svg_for_target_at_the_requested_size() {
        let source = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"10\" height=\"10\"><rect width=\"5\" height=\"5\" fill=\"green\"/></svg>";
        let raster = rasterize_svg_for_target(&source, (40, 80), false)
            .expect("explicit target must render");
        assert_eq!(raster.target, (40, 80));
        assert!(!raster.capped);
        // Aspect is letterboxed by the shared min-ratio scale, not stretched.
        let bytes = raster.image.as_bytes(0).expect("frame");
        assert!(bytes.chunks_exact(4).any(|p| p[3] != 0));
    }

    #[::core::prelude::v1::test]
    fn rasterize_svg_for_target_still_rejects_malformed_source() {
        assert!(rasterize_svg_for_target("<svg>\n  <rect\n</svg>", (32, 32), false).is_err());
    }

    #[::core::prelude::v1::test]
    fn rasterizes_svg_with_leading_comments_and_xml_declaration() {
        let source = "<?xml version=\"1.0\"?>\n<!-- a comment -->\n<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 10 10\" width=\"10\" height=\"10\"/>";
        let raster = rasterize_svg(source).expect("comments must not fail rasterization");
        assert_eq!(raster.logical, (10, 10));
    }

    #[::core::prelude::v1::test]
    fn rasterizes_svg_with_text_elements_via_system_fonts() {
        let source = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"100\" height=\"40\"><text x=\"5\" y=\"25\" font-size=\"16\">Hi</text></svg>";
        let raster = rasterize_svg(source).expect("embedded <text> must render");
        assert_eq!(raster.logical, (100, 40));
        // Some glyph pixels must be non-transparent.
        let bytes = raster.image.as_bytes(0).expect("frame");
        assert!(
            bytes.chunks_exact(4).any(|p| p[3] != 0),
            "text glyph pixels should be visible"
        );
    }

    #[::core::prelude::v1::test]
    fn embedded_data_uri_images_render() {
        // 1x1 red PNG.
        const RED_PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
        let source = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" width=\"8\" height=\"8\"><image width=\"4\" height=\"4\" xlink:href=\"data:image/png;base64,{RED_PNG}\"/></svg>"
        );
        let raster = rasterize_svg(&source).expect("data: URIs must stay allowed");
        let bytes = raster.image.as_bytes(0).expect("frame");
        assert!(
            bytes.chunks_exact(4).any(|p| p[3] != 0),
            "embedded image pixels should be visible"
        );
    }

    #[::core::prelude::v1::test]
    fn external_hrefs_are_blocked_without_failing_the_render() {
        let source = "<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" width=\"8\" height=\"8\"><image width=\"4\" height=\"4\" xlink:href=\"http://cdn.example.com/pic.png\"/><rect width=\"2\" height=\"2\" fill=\"blue\"/></svg>";
        let raster = rasterize_svg(source).expect("blocked href must not fail the whole render");
        let bytes = raster.image.as_bytes(0).expect("frame");
        // The rect pixels render; the remote image is silently omitted.
        assert!(
            bytes.chunks_exact(4).any(|p| p[3] != 0),
            "rect pixels should be visible"
        );
    }

    #[::core::prelude::v1::test]
    fn href_string_resolver_blocks_all_urls() {
        let options = svg_usvg_options();
        for href in [
            "http://example.com/a.png",
            "https://example.com/a.png",
            "file:///etc/passwd",
            "/Users/nobody/secret.png",
            "relative.png",
        ] {
            assert!(
                (options.image_href_resolver.resolve_string)(href, &options).is_none(),
                "href {href} must be blocked"
            );
        }
    }

    #[::core::prelude::v1::test]
    fn malformed_xml_reports_line_and_col() {
        let broken = "<svg>\n  <rect\n</svg>";
        let err = err_of(rasterize_svg(broken));
        assert!(err.contains("line 3"), "got: {err}");
        assert!(err.contains("col"), "got: {err}");
    }

    #[::core::prelude::v1::test]
    fn non_svg_xml_root_is_rejected_cleanly() {
        let err = err_of(rasterize_svg("<?xml version=\"1.0\"?><project/>"));
        assert!(err.contains("Not an SVG document"), "got: {err}");
    }

    #[::core::prelude::v1::test]
    fn oversized_svg_is_rejected_at_the_cap() {
        let source = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\">{}</svg>",
            " ".repeat(omni_core::viewer::MAX_SVG_INSPECT_BYTES)
        );
        let err = err_of(rasterize_svg(&source));
        assert!(err.contains("4 MiB"), "got: {err}");
    }

    fn svg_file(body: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.svg");
        let svg = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"10\" height=\"20\">{body}</svg>"
        );
        std::fs::write(&path, svg).unwrap();
        (dir, path)
    }

    #[::core::prelude::v1::test]
    fn converter_rasters_at_each_requested_size() {
        let (_dir, path) = svg_file("<rect width=\"10\" height=\"20\" fill=\"red\"/>");
        for (size, expected) in [
            (SvgSize::AtLeast(0), (10, 20)),
            (SvgSize::AtLeast(40), (20, 40)),
            (SvgSize::Scale(3.0), (30, 60)),
            (SvgSize::Canvas(40, 40), (40, 40)),
        ] {
            let image = rasterize_rgba(&path, size).unwrap();
            assert_eq!(image.dimensions(), expected, "{size:?}");
        }
        // Fitted and centred: the sides of a square canvas stay clear.
        let boxed = rasterize_rgba(&path, SvgSize::Canvas(40, 40)).unwrap();
        assert_eq!(boxed.get_pixel(0, 20)[3], 0);
        assert_eq!(boxed.get_pixel(20, 20).0, [255, 0, 0, 255]);
        assert!(rasterize_rgba(&path, SvgSize::Canvas(10_000, 10_000)).is_err());
    }

    #[::core::prelude::v1::test]
    fn pdf_export_keeps_vector_paths_and_blocks_external_images() {
        let (_dir, path) = svg_file(
            "<rect width=\"5\" height=\"5\" fill=\"red\"/>\
             <image width=\"5\" height=\"5\" href=\"/etc/hosts\"/>\
             <image width=\"5\" height=\"5\" href=\"http://example.com/a.png\"/>",
        );
        let pdf = svg_to_pdf(&path).unwrap();
        assert!(pdf.starts_with(b"%PDF-"));
        let doc = lopdf::Document::load_mem(&pdf).unwrap();
        let has_image = doc.objects.values().any(|object| {
            object.as_stream().is_ok_and(|stream| {
                stream
                    .dict
                    .get(b"Subtype")
                    .is_ok_and(|v| v.as_name().is_ok_and(|name| name == b"Image"))
            })
        });
        assert!(!has_image, "no raster or external image is embedded");
        let content: Vec<u8> = doc
            .objects
            .values()
            .filter_map(|object| object.as_stream().ok())
            .flat_map(|stream| {
                stream
                    .decompressed_content()
                    .unwrap_or_else(|_| stream.content.clone())
            })
            .collect();
        let content = String::from_utf8_lossy(&content);
        assert!(
            content.split_whitespace().any(|op| op == "f"),
            "a fill operator: {content}"
        );
    }

    #[::core::prelude::v1::test]
    fn pixmap_conversion_unpremultiplies_and_swaps_to_bgra() {
        let mut pixmap = tiny_skia::Pixmap::new(2, 1).unwrap();
        // Premultiplied RGBA: left pixel red at 50% alpha, right opaque blue.
        pixmap.data_mut()[0..4].copy_from_slice(&[127, 0, 0, 255]);
        pixmap.data_mut()[4..8].copy_from_slice(&[0, 0, 255, 255]);
        let image = pixmap_to_render_image(pixmap);
        let bytes = image.as_bytes(0).expect("frame");
        // Un-premultiplied red 127 stays 127 at full alpha, swapped to BGRA:
        // [b, g, r, a].
        assert_eq!(&bytes[0..4], &[0, 0, 127, 255]);
        // Opaque blue swaps to [255, 0, 0, 255].
        assert_eq!(&bytes[4..8], &[255, 0, 0, 255]);
    }
}
