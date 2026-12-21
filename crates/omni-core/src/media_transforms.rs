//! Media transform presets modeled as data: which presets apply to a given
//! media source and how their output files are named. Pure and GPUI-free so
//! later slices (command variants, executor, Inspector buttons) share one
//! applicability and naming truth. No encoding or decoding happens here.

use std::io::Cursor;
use std::path::{Path, PathBuf};

/// Raster target formats of the convert presets.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ImageFormat {
    Png,
    Jpeg,
    WebP,
}

impl ImageFormat {
    /// Lowercase file extension for this format.
    pub fn extension(self) -> &'static str {
        match self {
            ImageFormat::Png => "png",
            ImageFormat::Jpeg => "jpg",
            ImageFormat::WebP => "webp",
        }
    }
}

/// One media transform preset with its fixed parameters.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum MediaPreset {
    /// Convert the source image to PNG.
    ConvertToPng,
    /// Convert the source image to JPEG.
    ConvertToJpeg,
    /// Convert the source image to WebP.
    ConvertToWebP,
    /// Resize to 50% of the original dimensions.
    Resize50,
    /// Resize to 25% of the original dimensions.
    Resize25,
    /// Re-encode lossily at quality 75 (JPEG/WebP sources only).
    Compress,
    /// Export one PDF page as PNG at 2x page scale.
    ExportPageAsPng { page: usize },
    /// Export every PDF page as PNG at 2x page scale, capped at 100 pages.
    ExportAllPagesAsPng,
}

impl MediaPreset {
    /// Human-readable label for buttons and menus.
    pub fn label(self) -> &'static str {
        match self {
            MediaPreset::ConvertToPng => "Convert to PNG",
            MediaPreset::ConvertToJpeg => "Convert to JPEG",
            MediaPreset::ConvertToWebP => "Convert to WebP",
            MediaPreset::Resize50 => "Resize 50%",
            MediaPreset::Resize25 => "Resize 25%",
            MediaPreset::Compress => "Compress",
            MediaPreset::ExportPageAsPng { .. } => "Export Page as PNG",
            MediaPreset::ExportAllPagesAsPng => "Export All Pages as PNG",
        }
    }

    /// The target image format, when the preset converts to one.
    pub fn target_format(self) -> Option<ImageFormat> {
        match self {
            MediaPreset::ConvertToPng => Some(ImageFormat::Png),
            MediaPreset::ConvertToJpeg => Some(ImageFormat::Jpeg),
            MediaPreset::ConvertToWebP => Some(ImageFormat::WebP),
            _ => None,
        }
    }
}

/// The media source a preset set is computed for.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum MediaSource {
    /// A static raster image (PNG, JPEG, WebP, BMP, TIFF).
    StaticRaster { format: SourceImageFormat },
    /// An animated GIF: never transformable.
    AnimatedGif,
    /// An SVG vector image: never transformable.
    Svg,
    /// A PDF document with the given page count.
    Pdf { page_count: usize },
}

/// Static raster source formats.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SourceImageFormat {
    Png,
    Jpeg,
    WebP,
    Bmp,
    Tiff,
}

impl SourceImageFormat {
    /// Lowercase file extension for this format.
    pub fn extension(self) -> &'static str {
        match self {
            SourceImageFormat::Png => "png",
            SourceImageFormat::Jpeg => "jpg",
            SourceImageFormat::WebP => "webp",
            SourceImageFormat::Bmp => "bmp",
            SourceImageFormat::Tiff => "tiff",
        }
    }
}

/// Lossy-compressible source formats.
const COMPRESSIBLE: [SourceImageFormat; 2] = [SourceImageFormat::Jpeg, SourceImageFormat::WebP];

/// Presets that apply to `source`, in display order. A convert preset is
/// omitted when the source already has the target format; nothing is offered
/// for animated GIF or SVG sources.
pub fn presets_for(source: &MediaSource) -> Vec<MediaPreset> {
    match source {
        MediaSource::StaticRaster { format } => {
            let mut presets = Vec::new();
            for preset in [
                MediaPreset::ConvertToPng,
                MediaPreset::ConvertToJpeg,
                MediaPreset::ConvertToWebP,
                MediaPreset::Resize50,
                MediaPreset::Resize25,
            ] {
                // Skip convert-to-self: the target extension matches the source.
                if let Some(target) = preset.target_format() {
                    if target.extension() == format.extension() {
                        continue;
                    }
                }
                presets.push(preset);
            }
            if COMPRESSIBLE.contains(format) {
                presets.push(MediaPreset::Compress);
            }
            presets
        }
        MediaSource::Pdf { .. } => vec![
            MediaPreset::ExportPageAsPng { page: 1 },
            MediaPreset::ExportAllPagesAsPng,
        ],
        MediaSource::AnimatedGif | MediaSource::Svg => Vec::new(),
    }
}

/// Maximum input size later slices accept: 50 megapixels.
pub const MAX_INPUT_PIXELS: u64 = 50_000_000;

/// Whether a source of `width` x `height` pixels exceeds the input cap and
/// must be refused with a clear pill instead of a transform.
pub fn exceeds_pixel_cap(width: u64, height: u64) -> bool {
    width.saturating_mul(height) > MAX_INPUT_PIXELS
}

/// Never-overwrite output path for `preset` applied to `source_path`.
/// Cross-format conversions take the new extension; same-format operations
/// take deterministic suffixes; occupied paths get numeric `-1`, `-2`, ...
/// suffixes. The source path itself is never returned.
pub fn output_path(source_path: &Path, preset: MediaPreset) -> Option<PathBuf> {
    let file_name = source_path.file_name()?.to_str()?;
    let stem = Path::new(file_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(file_name);
    let parent = source_path.parent().unwrap_or(Path::new(""));

    let candidate = match preset {
        MediaPreset::ConvertToPng | MediaPreset::ConvertToJpeg | MediaPreset::ConvertToWebP => {
            let ext = preset.target_format().expect("convert preset").extension();
            format!("{stem}.{ext}")
        }
        MediaPreset::Compress => format!("{stem}-compressed.{}", existing_ext(file_name)),
        MediaPreset::Resize50 => format!("{stem}-resized-50.{}", existing_ext(file_name)),
        MediaPreset::Resize25 => format!("{stem}-resized-25.{}", existing_ext(file_name)),
        MediaPreset::ExportPageAsPng { page } => format!("{stem}-page-{page}.png"),
        MediaPreset::ExportAllPagesAsPng => format!("{stem}-pages.png"),
    };

    Some(avoid_collision(parent, candidate, source_path))
}

/// Page-numbered sibling PNG names for a PDF export, one per page, with the
/// same collision numbering as [`output_path`].
pub fn pdf_page_export_paths(pdf_path: &Path, page_count: usize) -> Vec<PathBuf> {
    let file_name = pdf_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let stem = Path::new(file_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(file_name);
    let parent = pdf_path.parent().unwrap_or(Path::new(""));
    (1..=page_count)
        .map(|page| avoid_collision(parent, format!("{stem}-page-{page}.png"), pdf_path))
        .collect()
}

/// Maximum number of pages one all-pages PDF export writes.
pub const PDF_EXPORT_PAGE_CAP: usize = 100;

/// A planned PDF page export: the zero-based page indices to rasterize and
/// whether the document exceeded the export cap.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PdfExportPlan {
    /// Zero-based indices of the pages to export, in document order.
    pub page_indices: Vec<u32>,
    /// True when the document has more pages than [`PDF_EXPORT_PAGE_CAP`]
    /// and only the capped pages were planned.
    pub truncated: bool,
}

/// Plan the page export for a PDF with `page_count` pages. `Some(current)`
/// exports only that zero-based page; `None` exports every page, capped at
/// [`PDF_EXPORT_PAGE_CAP`] with [`PdfExportPlan::truncated`] set.
pub fn pdf_export_plan(page_count: usize, selected: Option<u32>) -> PdfExportPlan {
    match selected {
        Some(page) => PdfExportPlan {
            page_indices: vec![page],
            truncated: false,
        },
        None => {
            let capped = page_count.min(PDF_EXPORT_PAGE_CAP);
            PdfExportPlan {
                page_indices: (0..capped as u32).collect(),
                truncated: page_count > PDF_EXPORT_PAGE_CAP,
            }
        }
    }
}

/// Completion pill text for a finished PDF page export: where the outputs
/// landed, how many pages were written, and the truncation note when the
/// document exceeded the cap.
pub fn pdf_export_summary(out_dir: &Path, written: usize, truncated: bool) -> String {
    let pages = if written == 1 { "page" } else { "pages" };
    let mut text = format!("Exported {written} {pages} as PNG to {}", out_dir.display());
    if truncated {
        text.push_str(&format!(
            " (document exceeds {PDF_EXPORT_PAGE_CAP}-page export cap)"
        ));
    }
    text
}

/// Map a media file's sniffed image-format label to a static raster source
/// format, or `None` for non-raster media (SVG, GIF, PDF, unknown).
pub fn source_format_for(path: &Path) -> Option<SourceImageFormat> {
    let label = crate::viewer::detect_image_format(path)?;
    match label {
        "PNG" => Some(SourceImageFormat::Png),
        "JPEG" => Some(SourceImageFormat::Jpeg),
        "WebP" => Some(SourceImageFormat::WebP),
        "BMP" => Some(SourceImageFormat::Bmp),
        "TIFF" => Some(SourceImageFormat::Tiff),
        _ => None,
    }
}

/// Whether `preset` applies to the static raster at `path`: the file sniffs as
/// a supported raster and its preset set (per [`presets_for`]) contains the
/// preset, which excludes convert-to-self. Sniffing is content-first, so a
/// misnamed file is judged by its bytes.
pub fn convert_preset_applies(path: &Path, preset: MediaPreset) -> bool {
    let Some(format) = source_format_for(path) else {
        return false;
    };
    presets_for(&MediaSource::StaticRaster { format }).contains(&preset)
}

/// Cheap header-only `(width, height)` probe of a raster file, used for the
/// pixel-cap refusal before any decode work is scheduled.
pub fn source_dimensions(path: &Path) -> Option<(u32, u32)> {
    image::ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()
}

/// EXIF orientation of the image at `path` (1-8), defaulting to 1 (upright)
/// when there is no readable EXIF.
pub fn exif_orientation(path: &Path) -> u8 {
    let Ok(file) = std::fs::File::open(path) else {
        return 1;
    };
    let Ok(exif) = exif::Reader::new().read_from_container(&mut std::io::BufReader::new(file))
    else {
        return 1;
    };
    exif.get_field(exif::Tag::Orientation, exif::In::PRIMARY)
        .and_then(|f| f.value.get_uint(0))
        .filter(|&v| (1..=8).contains(&v))
        .map(|v| v as u8)
        .unwrap_or(1)
}

/// Bake an EXIF orientation into pixels: returns the upright RGBA buffer.
pub fn oriented_rgba(image: image::DynamicImage, orientation: u8) -> image::RgbaImage {
    use image::imageops;
    let rgba = image.into_rgba8();
    match orientation {
        2 => imageops::flip_horizontal(&rgba),
        3 => imageops::rotate180(&rgba),
        4 => imageops::flip_vertical(&rgba),
        5 => imageops::flip_horizontal(&imageops::rotate90(&rgba)),
        6 => imageops::rotate90(&rgba),
        7 => imageops::flip_vertical(&imageops::rotate90(&rgba)),
        8 => imageops::rotate270(&rgba),
        _ => rgba,
    }
}

/// Convert the raster at `source` into `target` format at `output`, with EXIF
/// orientation already applied by the caller. JPEG output flattens any alpha
/// channel onto white. Never touches the source file.
pub fn convert_image_ex(
    source: &Path,
    output: &Path,
    target: ImageFormat,
    orientation: u8,
) -> Result<(), String> {
    let bytes = std::fs::read(source).map_err(|e| e.to_string())?;
    let decoded = image::ImageReader::new(Cursor::new(&bytes))
        .with_guessed_format()
        .map_err(|e| e.to_string())?
        .decode()
        .map_err(|e| e.to_string())?;
    let oriented = oriented_rgba(decoded, orientation);
    let out_format = match target {
        ImageFormat::Png => image::ImageFormat::Png,
        ImageFormat::Jpeg => image::ImageFormat::Jpeg,
        ImageFormat::WebP => image::ImageFormat::WebP,
    };
    if target == ImageFormat::Jpeg {
        // Flatten alpha onto white so transparent regions do not render black.
        let mut flattened = image::RgbaImage::from_pixel(
            oriented.width(),
            oriented.height(),
            image::Rgba([255, 255, 255, 255]),
        );
        image::imageops::overlay(&mut flattened, &oriented, 0, 0);
        image::DynamicImage::ImageRgba8(flattened)
            .save_with_format(output, out_format)
            .map_err(|e| e.to_string())?;
        return Ok(());
    }
    image::DynamicImage::ImageRgba8(oriented)
        .save_with_format(output, out_format)
        .map_err(|e| e.to_string())
}

/// [`convert_image_ex`] with the EXIF orientation read from the source file.
pub fn convert_image(source: &Path, output: &Path, target: ImageFormat) -> Result<(), String> {
    convert_image_ex(source, output, target, exif_orientation(source))
}

fn existing_ext(file_name: &str) -> &str {
    Path::new(file_name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
}

/// Return `parent/first` if free, else `first-1`, `first-2`, ... skipping
/// occupied paths and the source path itself.
fn avoid_collision(parent: &Path, first: String, source: &Path) -> PathBuf {
    let mut candidate = parent.join(&first);
    if candidate != source && !candidate.exists() {
        return candidate;
    }
    let stem = Path::new(&first)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(&first)
        .to_string();
    let ext = existing_ext(&first);
    for n in 1.. {
        candidate = parent.join(format!("{stem}-{n}.{ext}"));
        if candidate != source && !candidate.exists() {
            return candidate;
        }
    }
    unreachable!()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raster(format: SourceImageFormat) -> MediaSource {
        MediaSource::StaticRaster { format }
    }

    #[test]
    fn png_source_omits_convert_to_png() {
        let presets = presets_for(&raster(SourceImageFormat::Png));
        assert_eq!(
            presets,
            vec![
                MediaPreset::ConvertToJpeg,
                MediaPreset::ConvertToWebP,
                MediaPreset::Resize50,
                MediaPreset::Resize25,
            ]
        );
    }

    #[test]
    fn jpeg_source_gets_compress_and_no_convert_to_jpeg() {
        let presets = presets_for(&raster(SourceImageFormat::Jpeg));
        assert!(presets.contains(&MediaPreset::ConvertToPng));
        assert!(presets.contains(&MediaPreset::Compress));
        assert!(!presets.contains(&MediaPreset::ConvertToJpeg));
    }

    #[test]
    fn webp_source_gets_compress_and_no_convert_to_webp() {
        let presets = presets_for(&raster(SourceImageFormat::WebP));
        assert!(presets.contains(&MediaPreset::ConvertToPng));
        assert!(presets.contains(&MediaPreset::Compress));
        assert!(!presets.contains(&MediaPreset::ConvertToWebP));
    }

    #[test]
    fn lossless_sources_get_no_compress() {
        for format in [
            SourceImageFormat::Png,
            SourceImageFormat::Bmp,
            SourceImageFormat::Tiff,
        ] {
            let presets = presets_for(&raster(format));
            assert!(!presets.contains(&MediaPreset::Compress), "{format:?}");
        }
    }

    #[test]
    fn gif_and_svg_sources_get_nothing() {
        assert!(presets_for(&MediaSource::AnimatedGif).is_empty());
        assert!(presets_for(&MediaSource::Svg).is_empty());
    }

    #[test]
    fn pdf_source_gets_page_exports() {
        assert_eq!(
            presets_for(&MediaSource::Pdf { page_count: 3 }),
            vec![
                MediaPreset::ExportPageAsPng { page: 1 },
                MediaPreset::ExportAllPagesAsPng,
            ]
        );
    }

    #[test]
    fn convert_swaps_extension() {
        let out = output_path(Path::new("/tmp/cat.png"), MediaPreset::ConvertToJpeg).unwrap();
        assert_eq!(out, PathBuf::from("/tmp/cat.jpg"));
    }

    #[test]
    fn same_format_ops_take_deterministic_suffixes() {
        let base = Path::new("/tmp/cat.jpg");
        assert_eq!(
            output_path(base, MediaPreset::Compress).unwrap(),
            PathBuf::from("/tmp/cat-compressed.jpg")
        );
        assert_eq!(
            output_path(base, MediaPreset::Resize50).unwrap(),
            PathBuf::from("/tmp/cat-resized-50.jpg")
        );
        assert_eq!(
            output_path(base, MediaPreset::Resize25).unwrap(),
            PathBuf::from("/tmp/cat-resized-25.jpg")
        );
    }

    #[test]
    fn occupied_derived_paths_get_numeric_suffixes() {
        let dir = std::env::temp_dir().join("omni-core-media-transforms");
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("cat.png");
        let first = dir.join("cat.jpg");
        let second = dir.join("cat-1.jpg");
        let _ = std::fs::remove_file(&first);
        let _ = std::fs::remove_file(&second);
        std::fs::write(&first, b"x").unwrap();

        let out = output_path(&source, MediaPreset::ConvertToJpeg).unwrap();
        assert_eq!(out, second);
        std::fs::write(&second, b"x").unwrap();
        let out = output_path(&source, MediaPreset::ConvertToJpeg).unwrap();
        assert_eq!(out, dir.join("cat-2.jpg"));
        let _ = std::fs::remove_file(&first);
        let _ = std::fs::remove_file(&second);
    }

    #[test]
    fn output_path_never_returns_source() {
        let presets = presets_for(&raster(SourceImageFormat::Jpeg));
        for preset in presets {
            let out = output_path(Path::new("/tmp/cat.jpg"), preset).unwrap();
            assert_ne!(out, Path::new("/tmp/cat.jpg"), "{preset:?}");
        }
    }

    #[test]
    fn pdf_pages_get_numbered_sibling_names() {
        let paths = pdf_page_export_paths(Path::new("/tmp/doc.pdf"), 2);
        assert_eq!(
            paths,
            vec![
                PathBuf::from("/tmp/doc-page-1.png"),
                PathBuf::from("/tmp/doc-page-2.png"),
            ]
        );
    }

    #[test]
    fn pixel_cap_boundary() {
        assert!(!exceeds_pixel_cap(0, 0));
        assert!(!exceeds_pixel_cap(50_000_000, 1));
        assert!(!exceeds_pixel_cap(5_000, 10_000));
        assert!(exceeds_pixel_cap(5_001, 10_000));
        assert!(exceeds_pixel_cap(u64::MAX, u64::MAX)); // no overflow panic
    }

    #[test]
    fn export_plan_current_page_is_single_and_never_truncated() {
        let plan = pdf_export_plan(5, Some(2));
        assert_eq!(plan.page_indices, vec![2]);
        assert!(!plan.truncated);
    }

    #[test]
    fn export_plan_all_pages_under_cap_writes_every_page() {
        let plan = pdf_export_plan(3, None);
        assert_eq!(plan.page_indices, vec![0, 1, 2]);
        assert!(!plan.truncated);
    }

    #[test]
    fn export_plan_all_pages_over_cap_writes_exactly_the_cap() {
        let plan = pdf_export_plan(150, None);
        assert_eq!(plan.page_indices.len(), PDF_EXPORT_PAGE_CAP);
        assert_eq!(
            plan.page_indices,
            (0..PDF_EXPORT_PAGE_CAP as u32).collect::<Vec<_>>()
        );
        assert!(plan.truncated);
        // At the boundary the export is complete, not truncated.
        let exact = pdf_export_plan(PDF_EXPORT_PAGE_CAP, None);
        assert_eq!(exact.page_indices.len(), PDF_EXPORT_PAGE_CAP);
        assert!(!exact.truncated);
    }

    #[test]
    fn export_summary_reports_destination_count_and_truncation() {
        let summary = pdf_export_summary(Path::new("/tmp"), 1, false);
        assert_eq!(summary, "Exported 1 page as PNG to /tmp");
        let summary = pdf_export_summary(Path::new("/tmp/docs"), 3, false);
        assert_eq!(summary, "Exported 3 pages as PNG to /tmp/docs");
        let summary = pdf_export_summary(Path::new("/tmp/docs"), 100, true);
        assert_eq!(
            summary,
            "Exported 100 pages as PNG to /tmp/docs (document exceeds 100-page export cap)"
        );
    }

    use image::GenericImageView;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "omni-core-convert-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn hash_bytes(path: &Path) -> u64 {
        let bytes = std::fs::read(path).unwrap();
        bytes.iter().fold(0xCBF5u64, |h, b| {
            (h ^ u64::from(*b)).wrapping_mul(0x100000001B3)
        })
    }

    #[test]
    fn convert_png_to_jpeg_writes_sibling_format_and_dims() {
        let dir = temp_dir("png2jpg");
        let source = dir.join("photo.png");
        let mut img = image::RgbaImage::new(4, 3);
        img.put_pixel(0, 0, image::Rgba([10, 20, 30, 255]));
        image::DynamicImage::ImageRgba8(img)
            .save_with_format(&source, image::ImageFormat::Png)
            .unwrap();

        let out = dir.join("photo.jpg");
        convert_image(&source, &out, ImageFormat::Jpeg).unwrap();

        let decoded = image::ImageReader::open(&out)
            .unwrap()
            .with_guessed_format()
            .unwrap()
            .decode()
            .unwrap();
        assert_eq!(decoded.dimensions(), (4, 3));
        assert_eq!(decoded.color(), image::ColorType::Rgb8);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn source_file_is_byte_identical_after_conversion() {
        let dir = temp_dir("byte-id");
        let source = dir.join("cat.png");
        let mut img = image::RgbaImage::new(2, 2);
        img.put_pixel(0, 0, image::Rgba([1, 2, 3, 255]));
        image::DynamicImage::ImageRgba8(img)
            .save_with_format(&source, image::ImageFormat::Png)
            .unwrap();
        let before = hash_bytes(&source);

        convert_image(&source, &dir.join("cat.webp"), ImageFormat::WebP).unwrap();
        convert_image(&source, &dir.join("cat.jpg"), ImageFormat::Jpeg).unwrap();

        assert_eq!(hash_bytes(&source), before);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn jpeg_conversion_flattens_alpha_onto_white() {
        let dir = temp_dir("alpha");
        let source = dir.join("trans.png");
        let mut img = image::RgbaImage::new(2, 1);
        img.put_pixel(0, 0, image::Rgba([255, 0, 0, 0])); // fully transparent
        img.put_pixel(1, 0, image::Rgba([0, 0, 255, 128])); // half alpha
        image::DynamicImage::ImageRgba8(img)
            .save_with_format(&source, image::ImageFormat::Png)
            .unwrap();

        let out = dir.join("trans.jpg");
        convert_image(&source, &out, ImageFormat::Jpeg).unwrap();
        let decoded = image::ImageReader::open(&out)
            .unwrap()
            .with_guessed_format()
            .unwrap()
            .decode()
            .unwrap()
            .into_rgb8();
        // Transparent pixel becomes near-white (JPEG is lossy), never black.
        let white = decoded.get_pixel(0, 0).0;
        assert!(white.iter().all(|&c| c > 230), "near-white: {white:?}");
        // Half-alpha blue blends toward white.
        let blended = decoded.get_pixel(1, 0).0;
        assert!(blended[2] > 200, "blue channel stays dominant: {blended:?}");
        assert!(blended[0] > 60, "red channel lifted by white: {blended:?}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn exif_orientation_is_baked_into_output_pixels() {
        let dir = temp_dir("exif");
        let source = dir.join("rot.png");
        // 2x1 image: left red, right blue. Orientation 6 (90 CW) must yield a
        // 1x2 output with red on top.
        let mut img = image::RgbaImage::new(2, 1);
        img.put_pixel(0, 0, image::Rgba([255, 0, 0, 255]));
        img.put_pixel(1, 0, image::Rgba([0, 0, 255, 255]));
        image::DynamicImage::ImageRgba8(img)
            .save_with_format(&source, image::ImageFormat::Png)
            .unwrap();

        let out = dir.join("rot.jpg");
        convert_image_ex(&source, &out, ImageFormat::Jpeg, 6).unwrap();
        let decoded = image::ImageReader::open(&out)
            .unwrap()
            .with_guessed_format()
            .unwrap()
            .decode()
            .unwrap();
        assert_eq!(decoded.dimensions(), (1, 2));
        let near = |c: [u8; 3], want: [u8; 3]| {
            assert!(
                c.iter()
                    .zip(want)
                    .all(|(a, b)| (*a as i32 - b as i32).abs() <= 8),
                "{c:?} vs {want:?}"
            );
        };
        near(
            decoded.get_pixel(0, 0).0[..3].try_into().unwrap(),
            [255, 0, 0],
        );
        near(
            decoded.get_pixel(0, 1).0[..3].try_into().unwrap(),
            [0, 0, 255],
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn preset_applies_to_path_excludes_convert_to_self_and_non_rasters() {
        let dir = temp_dir("applies");
        let png = dir.join("a.png");
        image::RgbaImage::new(1, 1)
            .save_with_format(&png, image::ImageFormat::Png)
            .unwrap();
        assert!(!convert_preset_applies(&png, MediaPreset::ConvertToPng));
        assert!(convert_preset_applies(&png, MediaPreset::ConvertToJpeg));
        assert!(convert_preset_applies(&png, MediaPreset::ConvertToWebP));

        let jpeg = dir.join("b.jpg");
        image::Rgb32FImage::new(1, 1)
            .save_with_format(&jpeg, image::ImageFormat::Jpeg)
            .unwrap_or_else(|_| {
                image::DynamicImage::new_rgb8(1, 1)
                    .save_with_format(&jpeg, image::ImageFormat::Jpeg)
                    .unwrap()
            });
        assert!(convert_preset_applies(&jpeg, MediaPreset::ConvertToPng));
        assert!(!convert_preset_applies(&jpeg, MediaPreset::ConvertToJpeg));

        // Content sniffing wins over the extension: PNG bytes named .jpg.
        let misnamed = dir.join("actually_png.jpg");
        image::RgbaImage::new(1, 1)
            .save_with_format(&misnamed, image::ImageFormat::Png)
            .unwrap();
        assert!(!convert_preset_applies(
            &misnamed,
            MediaPreset::ConvertToPng
        ));
        assert!(convert_preset_applies(
            &misnamed,
            MediaPreset::ConvertToJpeg
        ));

        // Non-rasters never offer convert presets.
        let svg = dir.join("c.svg");
        std::fs::write(&svg, b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>").unwrap();
        assert!(!convert_preset_applies(&svg, MediaPreset::ConvertToPng));
        let missing = dir.join("missing.png");
        assert!(!convert_preset_applies(&missing, MediaPreset::ConvertToPng));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn source_dimensions_reports_header_dims() {
        let dir = temp_dir("dims");
        let png = dir.join("d.png");
        image::RgbaImage::new(7, 5)
            .save_with_format(&png, image::ImageFormat::Png)
            .unwrap();
        assert_eq!(source_dimensions(&png), Some((7, 5)));
        assert_eq!(source_dimensions(&dir.join("missing.png")), None);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
