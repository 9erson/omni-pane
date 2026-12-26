//! Safe off-main-thread SVG rasterization for the viewer (#377).
//!
//! Parsing options, fonts and the file converters live in
//! [`omni_core::svg_render`]; this module turns trees into GPUI images. The
//! system font database is loaded once, lazily, on whatever background thread
//! first renders an SVG, so app launch never stalls.

use gpui::RenderImage;
#[cfg(test)]
use omni_core::convert::exec::SvgSize;
use omni_core::svg_render::prepare_source;
#[cfg(test)]
use omni_core::svg_render::{rasterize_rgba, svg_to_pdf};
pub(crate) use omni_core::svg_render::{register_converters, svg_usvg_options};
use omni_core::viewer::{clamp_svg_logical_size, plan_svg_raster_target};
use std::sync::Arc;

/// Initial raster scale: 2x Retina, bounded by the core planner.
pub(crate) const SVG_RASTER_SCALE: f64 = 2.0;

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

/// Fast capped preview raster for large SVGs: preserves aspect ratio within
/// `max_dim × max_dim` so initial paint is fast while full-resolution Retina
/// rendering can follow on demand or zoom.
pub(crate) fn rasterize_svg_preview(text: &str, max_dim: u32) -> Result<SvgRaster, String> {
    let prepared = prepare_source(text)?;
    let options = svg_usvg_options();
    let tree = usvg::Tree::from_str(&prepared, &options)
        .map_err(|err| format!("Unable to parse SVG: {err}"))?;
    let size = tree.size();
    let logical = clamp_svg_logical_size(size.width() as f64, size.height() as f64);
    let max_dim = max_dim.max(1);
    let longest = logical.0.max(logical.1).max(1);
    let (target, capped) = if longest > max_dim {
        let scale = f64::from(max_dim) / f64::from(longest);
        (
            (
                ((f64::from(logical.0) * scale).round() as u32).max(1),
                ((f64::from(logical.1) * scale).round() as u32).max(1),
            ),
            true,
        )
    } else {
        (logical, false)
    };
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

/// Rasterize one page SVG from the score engraver to exactly `target`
/// pixels. Its size is the engraver's doing, so the file size cap for SVG
/// documents does not apply.
pub(crate) fn rasterize_page(svg: &str, target: (u32, u32)) -> Result<Arc<RenderImage>, String> {
    let tree = usvg::Tree::from_str(svg, &svg_usvg_options())
        .map_err(|err| format!("Unable to parse SVG: {err}"))?;
    let size = tree.size();
    Ok(render_tree(tree, size, target, target, false)?.image)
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
/// A `tiny_skia` premultiplied pixmap as a GPUI frame, off the main thread:
/// un-premultiplied and swapped to the BGRA layout GPUI expects in one fused
/// pass over the buffer, instead of an RGBA round trip plus a second swap.
pub(crate) fn pixmap_to_render_image(mut pixmap: tiny_skia::Pixmap) -> Arc<RenderImage> {
    for pixel in pixmap.data_mut().chunks_exact_mut(4) {
        let alpha = u32::from(pixel[3]);
        if alpha < 255 {
            let round = alpha / 2;
            let un = |c: u8| -> u8 {
                if alpha == 0 {
                    0
                } else {
                    (((u32::from(c) * 255 + round) / alpha).min(255)) as u8
                }
            };
            pixel[0] = un(pixel[0]);
            pixel[1] = un(pixel[1]);
            pixel[2] = un(pixel[2]);
        }
        // BGRA: GPUI expects the red and blue channels the other way round.
        pixel.swap(0, 2);
    }
    let bgra = image::RgbaImage::from_raw(pixmap.width(), pixmap.height(), pixmap.take())
        .expect("pixmap dimensions match the buffer");
    crate::viewer::bgra_to_render_image(bgra)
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
