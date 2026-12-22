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
    // 75 is the image crate's default JPEG save quality; convert keeps it.
    write_rgba_exclusive(oriented, output, out_format, DEFAULT_JPEG_QUALITY)
}

/// JPEG quality matching the image crate's default save path, kept so the
/// exclusive-create rewrite of the convert presets does not change output.
const DEFAULT_JPEG_QUALITY: u8 = 75;

/// Write an RGBA buffer to `output` in `out_format`, refusing to overwrite an
/// existing output (exclusive create). JPEG flattens alpha onto white and
/// encodes at `jpeg_quality`. Every transform write funnels through here so a
/// raced second run fails instead of clobbering the first run's output.
fn write_rgba_exclusive(
    rgba: image::RgbaImage,
    output: &Path,
    out_format: image::ImageFormat,
    jpeg_quality: u8,
) -> Result<(), String> {
    let file = open_output_exclusive(output)?;
    if out_format == image::ImageFormat::Jpeg {
        let mut flattened = image::RgbaImage::from_pixel(
            rgba.width(),
            rgba.height(),
            image::Rgba([255, 255, 255, 255]),
        );
        image::imageops::overlay(&mut flattened, &rgba, 0, 0);
        let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(file, jpeg_quality);
        return encoder
            .encode_image(&image::DynamicImage::ImageRgba8(flattened))
            .map_err(|e| e.to_string());
    }
    if out_format == image::ImageFormat::Png {
        // Up row filter instead of the encoder default (Adaptive): PNG row
        // filters are lossless, so decoded pixels are identical either way;
        // Up avoids trying all five filters per row, which is roughly twice
        // the encode time in unoptimized builds for at most a fraction of a
        // percent of file size. Compression level stays at the encoder
        // default.
        let encoder = image::codecs::png::PngEncoder::new_with_quality(
            std::io::BufWriter::new(file),
            image::codecs::png::CompressionType::Default,
            image::codecs::png::FilterType::Up,
        );
        return image::DynamicImage::ImageRgba8(rgba)
            .write_with_encoder(encoder)
            .map_err(|e| e.to_string());
    }
    image::DynamicImage::ImageRgba8(rgba)
        .write_to(&mut std::io::BufWriter::new(file), out_format)
        .map_err(|e| e.to_string())
}

/// Exclusively create `output` for writing: a raced second run fails here
/// instead of overwriting the first run's output (the plan-time exists()
/// check is TOCTOU-racy).
fn open_output_exclusive(output: &Path) -> Result<std::fs::File, String> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output)
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                format!(
                    "Refusing to overwrite an existing output: {}",
                    output.display()
                )
            } else {
                e.to_string()
            }
        })
}

/// Write an RGBA buffer as a PNG, refusing to overwrite an existing output
/// (exclusive create). Shared with the PDF page exporter so every transform
/// write is no-clobber.
pub fn write_png_exclusive(rgba: image::RgbaImage, output: &Path) -> Result<(), String> {
    write_rgba_exclusive(rgba, output, image::ImageFormat::Png, DEFAULT_JPEG_QUALITY)
}

/// Fixed re-encode quality of the Compress preset for JPEG output.
pub const COMPRESS_QUALITY: u8 = 75;

/// High-quality resampling filter for the resize presets: deterministic
/// Lanczos3. Used for every scale except the exact 2x/4x integer downscales,
/// which take the cheaper area-average fast path in [`resize_rgba`].
const RESIZE_FILTER: image::imageops::FilterType = image::imageops::FilterType::Lanczos3;

/// Exact 2:1 downscale by integer area average (box filter) with rounding:
/// each output pixel is the rounded mean of its 2x2 source block, the
/// mathematically exact average for a uniform pixel grid, so it never
/// aliases. Integer arithmetic keeps this cheap in unoptimized builds, where
/// the generic float resampler is an order of magnitude slower. Colors of
/// blocks that align to the halving grid stay exact.
fn halve_rgba(src: &image::RgbaImage) -> image::RgbaImage {
    let (out_width, out_height) = (src.width() / 2, src.height() / 2);
    let width = usize::try_from(src.width()).expect("width fits usize");
    let out_width = usize::try_from(out_width).expect("out width fits usize");
    let out_height = usize::try_from(out_height).expect("out height fits usize");
    let mut out = vec![0u8; out_width * out_height * 4];
    let src_pixels = src.as_raw();
    for out_y in 0..out_height {
        let top = &src_pixels[(2 * out_y) * width * 4..];
        let bottom = &src_pixels[(2 * out_y + 1) * width * 4..];
        let out_row = &mut out[out_y * out_width * 4..(out_y + 1) * out_width * 4];
        for out_x in 0..out_width {
            let left = out_x * 8;
            let right = left + 4;
            for channel in 0..4 {
                let sum = u32::from(top[left + channel])
                    + u32::from(top[right + channel])
                    + u32::from(bottom[left + channel])
                    + u32::from(bottom[right + channel]);
                out_row[out_x * 4 + channel] = ((sum + 2) >> 2) as u8;
            }
        }
    }
    image::RgbaImage::from_raw(out_width as u32, out_height as u32, out)
        .expect("halved buffer has the right length")
}

/// Resize an RGBA buffer to exactly `new_width` x `new_height`. Exact 2x and
/// 4x integer downscales (the Resize50/Resize25 presets on evenly divisible
/// sources) take the integer area-average fast path; every other scale keeps
/// Lanczos3.
fn resize_rgba(rgba: image::RgbaImage, new_width: u32, new_height: u32) -> image::RgbaImage {
    let (width, height) = (rgba.width(), rgba.height());
    if new_width.checked_mul(2) == Some(width) && new_height.checked_mul(2) == Some(height) {
        return halve_rgba(&rgba);
    }
    if new_width.checked_mul(4) == Some(width) && new_height.checked_mul(4) == Some(height) {
        return halve_rgba(&halve_rgba(&rgba));
    }
    image::DynamicImage::ImageRgba8(rgba)
        .resize_exact(new_width, new_height, RESIZE_FILTER)
        .to_rgba8()
}

/// Resize the raster at `source` to `scale` of its dimensions into `output`,
/// keeping the source's format (sniffed from the bytes). EXIF orientation is
/// baked into the pixels so rotated photos resize upright. Dimensions round
/// to nearest and never collapse to zero. Never touches the source file.
pub fn resize_image(source: &Path, output: &Path, scale: f64) -> Result<(), String> {
    let format = source_format_for(source).ok_or("unsupported raster source")?;
    let decoded = decode_raster(source)?;
    let oriented = oriented_rgba(decoded, exif_orientation(source));
    let (width, height) = image::GenericImageView::dimensions(&oriented);
    let new_width = ((f64::from(width)) * scale).round().max(1.0) as u32;
    let new_height = ((f64::from(height)) * scale).round().max(1.0) as u32;
    let resized = resize_rgba(oriented, new_width, new_height);
    encode_raster(resized, output, format)
}

/// Re-encode the JPEG or WebP image at `source` at fixed [`COMPRESS_QUALITY`]
/// into `output` at unchanged dimensions, with EXIF orientation baked into
/// the pixels. Lossless sources are refused. The
/// `image` crate's WebP encoder is lossless-only, so WebP re-encodes without
/// a quality parameter; JPEG uses [`COMPRESS_QUALITY`]. Never touches the
/// source file.
pub fn compress_image(source: &Path, output: &Path) -> Result<(), String> {
    let format = source_format_for(source).ok_or("unsupported raster source")?;
    if !COMPRESSIBLE.contains(&format) {
        return Err(format!(
            "Compress applies only to JPEG and WebP sources, not {format:?}"
        ));
    }
    let decoded = decode_raster(source)?;
    let oriented = oriented_rgba(decoded, exif_orientation(source));
    encode_raster(oriented, output, format)
}

fn decode_raster(source: &Path) -> Result<image::DynamicImage, String> {
    image::ImageReader::open(source)
        .map_err(|e| e.to_string())?
        .with_guessed_format()
        .map_err(|e| e.to_string())?
        .decode()
        .map_err(|e| e.to_string())
}

/// Write an RGBA buffer in the source's own format, refusing to overwrite an
/// existing output (exclusive create). JPEG flattens alpha onto white and
/// re-encodes at [`COMPRESS_QUALITY`]; PNG, BMP, TIFF and WebP write as-is.
fn encode_raster(
    rgba: image::RgbaImage,
    output: &Path,
    format: SourceImageFormat,
) -> Result<(), String> {
    let out_format = match format {
        SourceImageFormat::Png => image::ImageFormat::Png,
        SourceImageFormat::Jpeg => image::ImageFormat::Jpeg,
        SourceImageFormat::WebP => image::ImageFormat::WebP,
        SourceImageFormat::Bmp => image::ImageFormat::Bmp,
        SourceImageFormat::Tiff => image::ImageFormat::Tiff,
    };
    write_rgba_exclusive(rgba, output, out_format, COMPRESS_QUALITY)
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
    fn resize_50_halves_dimensions_keeping_format() {
        let dir = temp_dir("r50");
        let source = dir.join("big.png");
        image::RgbaImage::new(8, 6)
            .save_with_format(&source, image::ImageFormat::Png)
            .unwrap();
        let out = dir.join("big-resized-50.png");
        resize_image(&source, &out, 0.5).unwrap();
        let decoded = image::ImageReader::open(&out)
            .unwrap()
            .with_guessed_format()
            .unwrap()
            .decode()
            .unwrap();
        assert_eq!(decoded.dimensions(), (4, 3));
        assert_eq!(source_format_for(&out), Some(SourceImageFormat::Png));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn resize_25_quarters_dimensions() {
        let dir = temp_dir("r25");
        let source = dir.join("big.jpg");
        image::DynamicImage::new_rgb8(8, 6)
            .save_with_format(&source, image::ImageFormat::Jpeg)
            .unwrap();
        let out = dir.join("big-resized-25.jpg");
        resize_image(&source, &out, 0.25).unwrap();
        let decoded = image::ImageReader::open(&out)
            .unwrap()
            .with_guessed_format()
            .unwrap()
            .decode()
            .unwrap();
        assert_eq!(decoded.dimensions(), (2, 2));
        assert_eq!(source_format_for(&out), Some(SourceImageFormat::Jpeg));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn resize_50_area_averages_blocks_and_boundary() {
        let dir = temp_dir("r50-box");
        let source = dir.join("bands.png");
        // 8x2: columns 0-2 red, columns 3-7 blue, both fully opaque.
        let mut img = image::RgbaImage::new(8, 2);
        for (x, y, p) in img.enumerate_pixels_mut() {
            let _ = y;
            *p = if x < 3 {
                image::Rgba([255, 0, 0, 255])
            } else {
                image::Rgba([0, 0, 255, 255])
            };
        }
        image::DynamicImage::ImageRgba8(img)
            .save_with_format(&source, image::ImageFormat::Png)
            .unwrap();
        let out = dir.join("bands-resized-50.png");
        resize_image(&source, &out, 0.5).unwrap();
        let decoded = image::ImageReader::open(&out)
            .unwrap()
            .with_guessed_format()
            .unwrap()
            .decode()
            .unwrap()
            .to_rgba8();
        assert_eq!(decoded.dimensions(), (4, 1));
        // Blocks aligned to the halving grid stay exact; the block that
        // straddles the red|blue boundary averages to the midpoint.
        assert_eq!(decoded.get_pixel(0, 0), &image::Rgba([255, 0, 0, 255]));
        assert_eq!(decoded.get_pixel(1, 0), &image::Rgba([128, 0, 128, 255]));
        assert_eq!(decoded.get_pixel(3, 0), &image::Rgba([0, 0, 255, 255]));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn resize_never_collapses_a_dimension_to_zero() {
        let dir = temp_dir("r1");
        let source = dir.join("dot.png");
        image::RgbaImage::new(1, 1)
            .save_with_format(&source, image::ImageFormat::Png)
            .unwrap();
        let out = dir.join("dot-resized-25.png");
        resize_image(&source, &out, 0.25).unwrap();
        let decoded = image::ImageReader::open(&out)
            .unwrap()
            .with_guessed_format()
            .unwrap()
            .decode()
            .unwrap();
        assert_eq!(decoded.dimensions(), (1, 1));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn source_is_byte_identical_after_resize_and_compress() {
        let dir = temp_dir("rc-id");
        let source = dir.join("cat.jpg");
        image::DynamicImage::new_rgb8(8, 6)
            .save_with_format(&source, image::ImageFormat::Jpeg)
            .unwrap();
        let before = hash_bytes(&source);
        resize_image(&source, &dir.join("cat-resized-50.jpg"), 0.5).unwrap();
        compress_image(&source, &dir.join("cat-compressed.jpg")).unwrap();
        assert_eq!(hash_bytes(&source), before);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A JPEG whose pixels are `left`/`right` halves with EXIF orientation
    /// `orientation` (no kamadak writer, so the APP1 EXIF segment is built by
    /// hand).
    fn sideways_jpeg(left: [u8; 3], right: [u8; 3], orientation: u16) -> Vec<u8> {
        let mut img = image::RgbaImage::new(4, 2);
        for (x, y, p) in img.enumerate_pixels_mut() {
            let rgb = if x < 2 { left } else { right };
            *p = image::Rgba([rgb[0], rgb[1], rgb[2], 255]);
            let _ = y;
        }
        let mut base = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut base, 90)
            .encode_image(&image::DynamicImage::ImageRgba8(img))
            .unwrap();

        // TIFF payload: II header, IFD0 with a single Orientation SHORT entry.
        let mut tiff = Vec::new();
        tiff.extend_from_slice(b"II\x2a\x00");
        tiff.extend_from_slice(&8u32.to_le_bytes());
        tiff.extend_from_slice(&1u16.to_le_bytes());
        tiff.extend_from_slice(&0x0112u16.to_le_bytes()); // Orientation tag
        tiff.extend_from_slice(&3u16.to_le_bytes()); // SHORT
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&(orientation as u16).to_le_bytes());
        tiff.extend_from_slice(&0u16.to_le_bytes()); // pad entry to 12 bytes
        tiff.extend_from_slice(&0u32.to_le_bytes()); // next IFD
        let mut app1 = Vec::new();
        app1.extend_from_slice(b"Exif\x00\x00");
        app1.extend_from_slice(&tiff);

        let mut jpeg = base[..2].to_vec(); // SOI
        jpeg.extend_from_slice(&[0xFF, 0xE1]); // APP1 marker
        jpeg.extend_from_slice(&((app1.len() + 2) as u16).to_be_bytes());
        jpeg.extend_from_slice(&app1);
        jpeg.extend_from_slice(&base[2..]);
        jpeg
    }

    #[test]
    fn resize_and_compress_bake_exif_orientation() {
        let dir = temp_dir("exif-rc");
        // Orientation 6 (90 CW) on a 4x2 red|blue image yields a 2x4 output
        // with red on top and blue below.
        let source = dir.join("phone.jpg");
        std::fs::write(&source, sideways_jpeg([255, 0, 0], [0, 0, 255], 6)).unwrap();
        assert_eq!(exif_orientation(&source), 6);

        let resized = dir.join("phone-resized-50.jpg");
        resize_image(&source, &resized, 0.5).unwrap();
        let decoded = image::ImageReader::open(&resized)
            .unwrap()
            .with_guessed_format()
            .unwrap()
            .decode()
            .unwrap();
        assert_eq!(decoded.dimensions(), (1, 2));
        let top: [u8; 3] = decoded.get_pixel(0, 0).0[..3].try_into().unwrap();
        let bottom: [u8; 3] = decoded.get_pixel(0, 1).0[..3].try_into().unwrap();
        assert!(
            top[0] > 180 && top[1] < 60 && top[2] < 60,
            "red on top: {top:?}"
        );
        assert!(
            bottom[2] > 180 && bottom[0] < 60 && bottom[1] < 60,
            "blue below: {bottom:?}"
        );

        let compressed = dir.join("phone-compressed.jpg");
        compress_image(&source, &compressed).unwrap();
        let decoded = image::ImageReader::open(&compressed)
            .unwrap()
            .with_guessed_format()
            .unwrap()
            .decode()
            .unwrap();
        assert_eq!(decoded.dimensions(), (2, 4));
        let top: [u8; 3] = decoded.get_pixel(0, 0).0[..3].try_into().unwrap();
        let bottom: [u8; 3] = decoded.get_pixel(0, 3).0[..3].try_into().unwrap();
        assert!(
            top[0] > 180 && top[1] < 60 && top[2] < 60,
            "red on top: {top:?}"
        );
        assert!(
            bottom[2] > 180 && bottom[0] < 60 && bottom[1] < 60,
            "blue below: {bottom:?}"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn write_helpers_refuse_to_overwrite_an_existing_output() {
        let dir = temp_dir("create-new");
        let source = dir.join("cat.jpg");
        image::DynamicImage::new_rgb8(4, 2)
            .save_with_format(&source, image::ImageFormat::Jpeg)
            .unwrap();
        // Plan-time collision numbering still hands out the numbered sibling.
        let occupied = dir.join("cat-compressed.jpg");
        std::fs::write(&occupied, b"stale").unwrap();
        let planned = output_path(&source, MediaPreset::Compress).unwrap();
        assert_eq!(planned, dir.join("cat-compressed-1.jpg"));
        // Writing straight into the occupied path fails instead of clobbering.
        assert!(compress_image(&source, &occupied).is_err());
        assert_eq!(std::fs::read(&occupied).unwrap(), b"stale");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn convert_image_refuses_to_overwrite_an_existing_output() {
        let dir = temp_dir("convert-exclusive");
        let source = dir.join("cat.jpg");
        image::DynamicImage::new_rgb8(4, 2)
            .save_with_format(&source, image::ImageFormat::Jpeg)
            .unwrap();
        // Pre-create the output: the convert must fail without touching it.
        let occupied = dir.join("cat.png");
        std::fs::write(&occupied, b"stale").unwrap();
        assert!(convert_image(&source, &occupied, ImageFormat::Png).is_err());
        assert_eq!(std::fs::read(&occupied).unwrap(), b"stale");
        // A free path still converts.
        let fresh = dir.join("cat-1.png");
        convert_image(&source, &fresh, ImageFormat::Png).unwrap();
        assert_eq!(
            image::ImageReader::open(&fresh)
                .unwrap()
                .decode()
                .unwrap()
                .width(),
            4
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn png_write_helper_refuses_to_overwrite_an_existing_output() {
        let dir = temp_dir("png-exclusive");
        let occupied = dir.join("page-1.png");
        std::fs::write(&occupied, b"stale").unwrap();
        let rgba = image::RgbaImage::from_pixel(3, 3, image::Rgba([1, 2, 3, 255]));
        let err = write_png_exclusive(rgba, &occupied).unwrap_err();
        assert!(err.contains("Refusing to overwrite"), "unexpected: {err}");
        assert_eq!(std::fs::read(&occupied).unwrap(), b"stale");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn suffixed_outputs_get_numbered_siblings_when_occupied() {
        let dir = std::env::temp_dir().join("omni-core-suffixed-collision");
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("cat.jpg");
        let _ = std::fs::remove_file(&dir.join("cat-compressed-1.jpg"));
        std::fs::write(dir.join("cat-compressed.jpg"), b"x").unwrap();
        assert_eq!(
            output_path(&source, MediaPreset::Compress).unwrap(),
            dir.join("cat-compressed-1.jpg")
        );
        std::fs::write(dir.join("cat-compressed-1.jpg"), b"x").unwrap();
        assert_eq!(
            output_path(&source, MediaPreset::Compress).unwrap(),
            dir.join("cat-compressed-2.jpg")
        );
        let _ = std::fs::remove_file(dir.join("cat-compressed.jpg"));
        let _ = std::fs::remove_file(dir.join("cat-compressed-1.jpg"));
    }

    #[test]
    fn compress_jpeg_reencodes_roughly_at_quality_75() {
        let dir = temp_dir("cq75");
        let source = dir.join("grad.jpg");
        // A noisy gradient so the q75 encode is measurably smaller than q95.
        let mut img = image::RgbaImage::new(64, 64);
        for (x, y, p) in img.enumerate_pixels_mut() {
            let v = ((x * 3 + y * 5) % 256) as u8;
            *p = image::Rgba([v, v.wrapping_add(7), 255 - v, 255]);
        }
        {
            let file = std::fs::File::create(&source).unwrap();
            let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(file, 95);
            enc.encode_image(&image::DynamicImage::ImageRgba8(img))
                .unwrap();
        }
        let out = dir.join("grad-compressed.jpg");
        compress_image(&source, &out).unwrap();
        assert_eq!(source_format_for(&out), Some(SourceImageFormat::Jpeg));
        let decoded = image::ImageReader::open(&out)
            .unwrap()
            .with_guessed_format()
            .unwrap()
            .decode()
            .unwrap();
        assert_eq!(decoded.dimensions(), (64, 64));
        assert!(
            std::fs::metadata(&out).unwrap().len() < std::fs::metadata(&source).unwrap().len(),
            "q75 output should be smaller than the q95 source"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn compress_webp_writes_a_valid_webp_sibling() {
        let dir = temp_dir("cw");
        let source = dir.join("pic.webp");
        image::DynamicImage::new_rgb8(4, 4)
            .save_with_format(&source, image::ImageFormat::WebP)
            .unwrap();
        let out = dir.join("pic-compressed.webp");
        compress_image(&source, &out).unwrap();
        let decoded = image::ImageReader::open(&out)
            .unwrap()
            .with_guessed_format()
            .unwrap()
            .decode()
            .unwrap();
        assert_eq!(decoded.dimensions(), (4, 4));
        assert_eq!(source_format_for(&out), Some(SourceImageFormat::WebP));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn compress_refuses_lossless_sources() {
        let dir = temp_dir("c-refuse");
        let source = dir.join("x.png");
        image::RgbaImage::new(1, 1)
            .save_with_format(&source, image::ImageFormat::Png)
            .unwrap();
        assert!(compress_image(&source, &dir.join("x-compressed.png")).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn resize_and_compress_refuse_unknown_bytes() {
        let dir = temp_dir("unknown");
        let source = dir.join("blob.png");
        std::fs::write(&source, b"not an image").unwrap();
        assert!(resize_image(&source, &dir.join("b-50.png"), 0.5).is_err());
        assert!(compress_image(&source, &dir.join("b-c.png")).is_err());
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
