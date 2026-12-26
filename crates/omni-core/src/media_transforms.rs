//! Media transform presets modeled as data: which presets apply to a given
//! media source and how their output files are named. Pure and GPUI-free so
//! later slices (command variants, executor, Inspector buttons) share one
//! applicability and naming truth. No encoding or decoding happens here.

use std::io::{Cursor, Write};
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
    /// Rotate 90 degrees clockwise into a sibling copy.
    Rotate90Cw,
    /// Rotate 90 degrees counter-clockwise into a sibling copy.
    Rotate90Ccw,
    /// Rotate 180 degrees into a sibling copy.
    Rotate180,
    /// Crop the largest centered 1:1 square into a sibling copy.
    CropSquare,
    /// Write a privacy-clean sibling copy with EXIF/XMP/IPTC/comments stripped.
    StripMetadata,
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
            MediaPreset::Rotate90Cw => "Rotate 90° CW",
            MediaPreset::Rotate90Ccw => "Rotate 90° CCW",
            MediaPreset::Rotate180 => "Rotate 180°",
            MediaPreset::CropSquare => "Crop Center Square",
            MediaPreset::StripMetadata => "Strip Metadata Copy",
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

    /// The resize scale, when the preset resizes.
    pub fn resize_factor(self) -> Option<f64> {
        match self {
            MediaPreset::Resize50 => Some(0.5),
            MediaPreset::Resize25 => Some(0.25),
            _ => None,
        }
    }

    /// The rotation angle, when the preset rotates.
    pub fn rotate_angle(self) -> Option<RotateAngle> {
        match self {
            MediaPreset::Rotate90Cw => Some(RotateAngle::Cw90),
            MediaPreset::Rotate90Ccw => Some(RotateAngle::Ccw90),
            MediaPreset::Rotate180 => Some(RotateAngle::Deg180),
            _ => None,
        }
    }

    /// Stable slug for observability fields, carrying the preset's
    /// parameters where they vary.
    pub fn slug(self) -> String {
        match self {
            MediaPreset::ConvertToPng => "convert:Png".to_owned(),
            MediaPreset::ConvertToJpeg => "convert:Jpeg".to_owned(),
            MediaPreset::ConvertToWebP => "convert:WebP".to_owned(),
            MediaPreset::Resize50 => "resize:0.5".to_owned(),
            MediaPreset::Resize25 => "resize:0.25".to_owned(),
            MediaPreset::Rotate90Cw => "rotate:Cw90".to_owned(),
            MediaPreset::Rotate90Ccw => "rotate:Ccw90".to_owned(),
            MediaPreset::Rotate180 => "rotate:Deg180".to_owned(),
            MediaPreset::CropSquare => "crop_square".to_owned(),
            MediaPreset::StripMetadata => "strip_metadata".to_owned(),
            MediaPreset::Compress => "compress".to_owned(),
            MediaPreset::ExportPageAsPng { .. } => "export_page_png".to_owned(),
            MediaPreset::ExportAllPagesAsPng => "export_all_pages_png".to_owned(),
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
    Heic,
    Heif,
    Avif,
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
            SourceImageFormat::Heic => "heic",
            SourceImageFormat::Heif => "heif",
            SourceImageFormat::Avif => "avif",
        }
    }

    /// True for formats decoded locally via the platform decoder (macOS ImageIO
    /// / `sips`) without a built-in same-format encoder.
    pub fn is_native_decode_only(self) -> bool {
        matches!(self, Self::Heic | Self::Heif | Self::Avif)
    }
}

/// Lossy-compressible source formats.
const COMPRESSIBLE: [SourceImageFormat; 3] = [
    SourceImageFormat::Jpeg,
    SourceImageFormat::WebP,
    SourceImageFormat::Png,
];

/// Presets that apply to `source`, in display order. A convert preset is
/// omitted when the source already has the target format; decode-only formats
/// (HEIC/HEIF/AVIF) offer cross-format exports only; nothing is offered for
/// animated GIF, animated WebP, or SVG sources.
pub fn presets_for(source: &MediaSource) -> Vec<MediaPreset> {
    match source {
        MediaSource::StaticRaster { format } => {
            if format.is_native_decode_only() {
                return vec![
                    MediaPreset::ConvertToPng,
                    MediaPreset::ConvertToJpeg,
                    MediaPreset::ConvertToWebP,
                ];
            }
            let mut presets = Vec::new();
            for preset in [
                MediaPreset::ConvertToPng,
                MediaPreset::ConvertToJpeg,
                MediaPreset::ConvertToWebP,
                MediaPreset::Resize50,
                MediaPreset::Resize25,
                MediaPreset::Rotate90Cw,
                MediaPreset::Rotate90Ccw,
                MediaPreset::Rotate180,
                MediaPreset::CropSquare,
                MediaPreset::StripMetadata,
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
    let candidate = output_name(source_path, preset)?;
    let parent = source_path.parent().unwrap_or(Path::new(""));
    Some(avoid_collision(parent, candidate, source_path))
}

/// The file name `preset` gives its output before any collision numbering.
pub fn output_name(source_path: &Path, preset: MediaPreset) -> Option<String> {
    let file_name = source_path.file_name()?.to_str()?;
    let stem = Path::new(file_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(file_name);

    let same_ext = same_format_ext(source_path, file_name);
    Some(match preset {
        MediaPreset::ConvertToPng | MediaPreset::ConvertToJpeg | MediaPreset::ConvertToWebP => {
            let ext = preset.target_format().expect("convert preset").extension();
            format!("{stem}.{ext}")
        }
        MediaPreset::Compress => format!("{stem}-compressed.{same_ext}"),
        MediaPreset::Resize50 => format!("{stem}-resized-50.{same_ext}"),
        MediaPreset::Resize25 => format!("{stem}-resized-25.{same_ext}"),
        MediaPreset::Rotate90Cw => format!("{stem}-rotated-90.{same_ext}"),
        MediaPreset::Rotate90Ccw => format!("{stem}-rotated-270.{same_ext}"),
        MediaPreset::Rotate180 => format!("{stem}-rotated-180.{same_ext}"),
        MediaPreset::CropSquare => format!("{stem}-cropped-square.{same_ext}"),
        MediaPreset::StripMetadata => format!("{stem}-clean.{same_ext}"),
        MediaPreset::ExportPageAsPng { page } => format!("{stem}-page-{page}.png"),
        MediaPreset::ExportAllPagesAsPng => format!("{stem}-pages.png"),
    })
}

/// Extension matching the actual encoder for same-format operations: when the
/// source exists on disk, prefer the content-sniffed format's canonical suffix
/// so misnamed files never receive an incorrect output suffix.
fn same_format_ext<'a>(source_path: &Path, file_name: &'a str) -> &'a str {
    if source_path.is_file()
        && let Some(fmt) = source_format_for(source_path)
    {
        return fmt.extension();
    }
    let ext = existing_ext(file_name);
    if ext.is_empty() { "png" } else { ext }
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

/// Extract one zero-based TIFF page or the whole document, one full-size
/// raster at a time, as shown through the view's `edits` (matching the
/// animation frame export). Re-probe before writing in case the file changed.
pub fn export_tiff_pages(
    path: &Path,
    current: Option<usize>,
    edits: &crate::image_edit::ImageEdits,
) -> Result<Vec<PathBuf>, String> {
    if crate::viewer::detect_image_format(path) != Some("TIFF") {
        return Err("Expected a TIFF document".into());
    }
    let pages = frame_representations(path, "TIFF");
    if pages.len() < 2 || current.is_some_and(|index| index >= pages.len()) {
        return Err("TIFF pages unavailable. Reload the image and try again.".into());
    }
    let range = current.map_or(0..pages.len(), |index| index..index + 1);
    let parent = path.parent().unwrap_or(Path::new(""));
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let mut outputs = Vec::new();
    for i in range {
        let page = &pages[i];
        let crate::image_reps::ImageRepSlot::TiffPage { index, .. } = page.slot else {
            return Err("Expected a TIFF page".into());
        };
        if exceeds_pixel_cap(page.width.into(), page.height.into()) {
            return Err(format!(
                "Page {} exceeds the 50-megapixel export limit",
                index + 1
            ));
        }
        let pixels = decode_native_image_frame(path, index, None)?;
        let pixels = edits.apply_to_pixels(pixels.into_rgba8(), 1.0);
        let output = avoid_collision(parent, format!("{stem}-page-{}.png", index + 1), path);
        write_png_exclusive(pixels, &output)?;
        outputs.push(output);
    }
    Ok(outputs)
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
/// format, or `None` for non-raster or animated media (SVG, GIF, animated
/// WebP, PDF, unknown).
pub fn source_format_for(path: &Path) -> Option<SourceImageFormat> {
    let label = crate::viewer::detect_image_format(path)?;
    source_format_for_label(path, label)
}

/// Map an already-sniffed image-format label to a static raster source format,
/// avoiding a second magic-byte read when the caller already ran
/// [`crate::viewer::detect_image_format`].
pub fn source_format_for_label(path: &Path, label: &str) -> Option<SourceImageFormat> {
    let animated = || {
        path.is_file()
            && crate::viewer::inspect_image_animation(path).is_some_and(|a| a.is_animated())
    };
    match label {
        "PNG" if animated() => None,
        "PNG" => Some(SourceImageFormat::Png),
        "JPEG" => Some(SourceImageFormat::Jpeg),
        "WebP" => {
            if animated() {
                return None;
            }
            Some(SourceImageFormat::WebP)
        }
        "BMP" => Some(SourceImageFormat::Bmp),
        "TIFF" => Some(SourceImageFormat::Tiff),
        // Image sequences would flatten to their first frame.
        "HEIC" | "HEIF" | "AVIF" if animated() => None,
        "HEIC" => Some(SourceImageFormat::Heic),
        "HEIF" => Some(SourceImageFormat::Heif),
        "AVIF" => Some(SourceImageFormat::Avif),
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

/// Native platform image metadata extracted in-process (macOS ImageIO via the
/// [`crate::image_decoder`] seam) for container formats the `image` crate
/// cannot probe directly (HEIC/HEIF/AVIF family, Camera RAW, JPEG XL, JPEG
/// 2000, OpenEXR, Radiance HDR, MPO, Apple Raw JPEG).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeImageInfo {
    pub width: u32,
    pub height: u32,
    pub color_space: Option<String>,
    pub bits_per_sample: Option<u32>,
    pub has_alpha: Option<bool>,
    pub profile: Option<String>,
}

impl NativeImageInfo {
    /// Human-readable Inspector metadata rows for a natively probed image.
    pub fn inspector_rows(&self) -> Vec<(String, String)> {
        let mut rows = Vec::new();
        if let Some(space) = &self.color_space {
            rows.push(("Color Space".into(), space.clone()));
        }
        if let Some(bits) = self.bits_per_sample {
            rows.push(("Bit Depth".into(), format!("{bits}-bit")));
        }
        if let Some(alpha) = self.has_alpha {
            rows.push(("Alpha".into(), if alpha { "Yes" } else { "No" }.into()));
        }
        if let Some(profile) = &self.profile {
            rows.push(("Color Profile".into(), profile.clone()));
        }
        rows
    }
}

/// Probe image dimensions and color metadata in-process through the
/// [`crate::image_decoder`] seam (macOS ImageIO by default) without decoding
/// full pixel buffers. Returns `None` when no seam is available (non-macOS)
/// or the file cannot be probed.
pub fn probe_native_image_info(path: &Path) -> Option<NativeImageInfo> {
    crate::image_decoder::image_decoder()?.probe(path)
}

/// Decode a seam-format image (HEIC/HEIF/AVIF family, Camera RAW, JPEG XL,
/// JPEG 2000, OpenEXR, Radiance HDR, MPO, Apple Raw JPEG) in-process through
/// the [`crate::image_decoder`] seam (macOS ImageIO by default). When
/// `max_dim` is `Some(n)`, the decoder bounds the longest edge to `n` pixels
/// for bounded preview memory. Never modifies the source file and never
/// spawns a subprocess or writes staging files.
pub fn decode_native_image(
    path: &Path,
    max_dim: Option<u32>,
) -> Result<image::DynamicImage, String> {
    crate::image_decoder::image_decoder().ok_or_else(|| {
        "In-process image decode (macOS ImageIO) is unavailable on this platform; use Open With… or Show in Finder".to_owned()
    })?
    .decode(path, max_dim)
}

/// Enumerate a seam-format container's embedded representations (#434):
/// ICNS/ICO icon sizes and HEIC/AVIF auxiliary members. Empty for
/// single-representation containers, so callers stay quiet.
pub fn frame_representations(
    path: &Path,
    format: &str,
) -> Vec<crate::image_reps::ImageRepresentation> {
    crate::image_decoder::image_decoder()
        .map(|d| d.frame_representations(path, format))
        .unwrap_or_default()
}

/// Decode one container frame by index (#434) through the image seam.
pub fn decode_native_image_frame(
    path: &Path,
    index: usize,
    max_dim: Option<u32>,
) -> Result<image::DynamicImage, String> {
    crate::image_decoder::image_decoder().ok_or_else(|| {
        "In-process image decode (macOS ImageIO) is unavailable on this platform; use Open With… or Show in Finder".to_owned()
    })?
    .decode_frame(path, index, max_dim)
}

/// Decode one auxiliary photo member (#434: depth, disparity, mattes, gain
/// maps) through the image seam, rendered as grayscale.
pub fn decode_native_image_auxiliary(
    path: &Path,
    kind: crate::image_reps::ImageAuxKind,
    max_dim: Option<u32>,
) -> Result<image::DynamicImage, String> {
    crate::image_decoder::image_decoder().ok_or_else(|| {
        "In-process image decode (macOS ImageIO) is unavailable on this platform; use Open With… or Show in Finder".to_owned()
    })?
    .decode_auxiliary(path, kind, max_dim)
}

/// Cheap header-only `(width, height)` probe of a raster file, used for the
/// pixel-cap refusal before any decode work is scheduled.
pub fn source_dimensions(path: &Path) -> Option<(u32, u32)> {
    if let Some(dims) = image::ImageReader::open(path)
        .ok()
        .and_then(|r| r.with_guessed_format().ok())
        .and_then(|r| r.into_dimensions().ok())
    {
        return Some(dims);
    }
    if source_format_for(path).is_some_and(SourceImageFormat::is_native_decode_only) {
        return probe_native_image_info(path).map(|info| (info.width, info.height));
    }
    None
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
    let oriented =
        if source_format_for(source).is_some_and(SourceImageFormat::is_native_decode_only) {
            // macOS sips already applies container orientation when rasterizing to PNG.
            decode_native_image(source, None)?.into_rgba8()
        } else {
            let bytes = std::fs::read(source).map_err(|e| e.to_string())?;
            let decoded = image::ImageReader::new(Cursor::new(&bytes))
                .with_guessed_format()
                .map_err(|e| e.to_string())?
                .decode()
                .map_err(|e| e.to_string())?;
            oriented_rgba(decoded, orientation)
        };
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
    let mut writer = std::io::BufWriter::new(file);
    let written = encode_rgba(rgba, &mut writer, out_format, jpeg_quality)
        .and_then(|()| writer.flush().map_err(|e| e.to_string()));
    if written.is_err() {
        // This call created the file, so removing the half-written one
        // cannot touch anyone else's data.
        let _ = std::fs::remove_file(output);
    }
    written
}

fn encode_rgba(
    rgba: image::RgbaImage,
    writer: &mut (impl Write + std::io::Seek),
    out_format: image::ImageFormat,
    jpeg_quality: u8,
) -> Result<(), String> {
    if out_format == image::ImageFormat::Jpeg {
        let mut flattened = image::RgbaImage::from_pixel(
            rgba.width(),
            rgba.height(),
            image::Rgba([255, 255, 255, 255]),
        );
        image::imageops::overlay(&mut flattened, &rgba, 0, 0);
        let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(writer, jpeg_quality);
        return encoder
            .encode_image(&image::DynamicImage::ImageRgba8(flattened))
            .map_err(|e| e.to_string());
    }
    if out_format == image::ImageFormat::Png {
        // Up row filter instead of the encoder default (Adaptive): PNG row
        // filters are lossless, so decoded pixels are identical either way;
        // Up avoids trying all five filters per row, which is roughly twice
        // the encode time in unoptimized builds for at most a fraction of a
        // percent of file size. Fast compression (also the encoder's own
        // default in `save`/`write_to` paths): still lossless, so decoded
        // pixels are identical; only the file bytes differ.
        let encoder = image::codecs::png::PngEncoder::new_with_quality(
            writer,
            image::codecs::png::CompressionType::Fast,
            image::codecs::png::FilterType::Up,
        );
        return image::DynamicImage::ImageRgba8(rgba)
            .write_with_encoder(encoder)
            .map_err(|e| e.to_string());
    }
    image::DynamicImage::ImageRgba8(rgba)
        .write_to(writer, out_format)
        .map_err(|e| e.to_string())
}

/// Exclusively create `output` for writing: a raced second run fails here
/// instead of overwriting the first run's output (the plan-time exists()
/// check is TOCTOU-racy).
pub(crate) fn open_output_exclusive(output: &Path) -> Result<std::fs::File, String> {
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
/// sources) take the integer area-average fast path. Large downscales halve
/// with the same integer area average until within 2x of the target, then
/// resample with Lanczos3 — the same band limit, at a fraction of the cost of
/// resampling megapixel sources directly, with visually equivalent output.
/// Every other scale keeps direct Lanczos3.
pub(crate) fn resize_rgba(
    rgba: image::RgbaImage,
    new_width: u32,
    new_height: u32,
) -> image::RgbaImage {
    let (width, height) = (rgba.width(), rgba.height());
    if new_width.checked_mul(2) == Some(width) && new_height.checked_mul(2) == Some(height) {
        return halve_rgba(&rgba);
    }
    if new_width.checked_mul(4) == Some(width) && new_height.checked_mul(4) == Some(height) {
        return halve_rgba(&halve_rgba(&rgba));
    }
    // Halve only while both axes are still at least twice the target, so the
    // final Lanczos step always samples a source at most 2x its size.
    let mut current = rgba;
    while current.width() >= new_width.saturating_mul(2).max(2)
        && current.height() >= new_height.saturating_mul(2).max(2)
    {
        let halved = halve_rgba(&current);
        // `halve_rgba` truncates odd trailing rows/columns; never halve past
        // the target.
        if halved.width() < new_width || halved.height() < new_height {
            break;
        }
        current = halved;
    }
    image::DynamicImage::ImageRgba8(current)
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

/// Shrink the JPEG, WebP or PNG image at `source` into `output` at unchanged
/// dimensions: JPEG and lossy WebP at quality 75, PNG losslessly through
/// oxipng. EXIF orientation is baked into the pixels. Never touches the source
/// file.
pub fn compress_image(source: &Path, output: &Path) -> Result<(), String> {
    use crate::raster_optimize::{
        DEFAULT_PNG_LEVEL, DEFAULT_WEBP_QUALITY, encode_webp, optimize_png,
    };

    let format = source_format_for(source).ok_or("unsupported raster source")?;
    if !COMPRESSIBLE.contains(&format) {
        return Err(format!(
            "Compress applies only to JPEG, WebP and PNG sources, not {format:?}"
        ));
    }
    let (width, height) = image::image_dimensions(source).unwrap_or_default();
    if exceeds_pixel_cap(width.into(), height.into()) {
        return Err(crate::image_encode::TOO_LARGE.into());
    }
    let orientation = exif_orientation(source);
    let upright = || decode_raster(source).map(|d| oriented_rgba(d, orientation));
    let bytes = match format {
        // Straight from the source bytes: keeps bit depth and animation.
        SourceImageFormat::Png if orientation == 1 => {
            let bytes = std::fs::read(source).map_err(|e| e.to_string())?;
            optimize_png(&bytes, DEFAULT_PNG_LEVEL)?
        }
        SourceImageFormat::Png => optimize_png(&encode_png(upright()?)?, DEFAULT_PNG_LEVEL)?,
        SourceImageFormat::WebP => encode_webp(&upright()?, false, DEFAULT_WEBP_QUALITY)?,
        _ => return encode_raster(upright()?, output, format),
    };
    let mut file = open_output_exclusive(output)?;
    file.write_all(&bytes).map_err(|e| {
        let _ = std::fs::remove_file(output);
        e.to_string()
    })
}

/// A byte count in the largest unit that reads well.
pub fn short_size(bytes: u64) -> String {
    match bytes {
        0..1_000 => format!("{bytes} B"),
        1_000..1_000_000 => format!("{:.1} KB", bytes as f64 / 1e3),
        _ => format!("{:.1} MB", bytes as f64 / 1e6),
    }
}

/// "before → after, N% smaller", for the completion message.
pub fn size_delta_summary(before: u64, after: u64) -> String {
    let change = if after == before {
        "same size".to_owned()
    } else {
        let percent = (after.abs_diff(before) as f64 * 100.0 / before.max(1) as f64).round();
        let word = if after < before { "smaller" } else { "larger" };
        format!("{percent}% {word}")
    };
    format!("{} → {}, {change}", short_size(before), short_size(after))
}

/// Execute an image-transform preset into `output`, which must not exist,
/// dispatching to the per-operation functions. Returns a note about how the
/// output was made, empty when there is nothing to add. PDF export presets
/// are executed by the PDF viewer and are not valid input here.
pub fn apply_preset(
    source: &Path,
    output: &Path,
    preset: MediaPreset,
) -> Result<&'static str, String> {
    match preset {
        MediaPreset::ConvertToPng => convert_image(source, output, ImageFormat::Png)?,
        MediaPreset::ConvertToJpeg => convert_image(source, output, ImageFormat::Jpeg)?,
        MediaPreset::ConvertToWebP => convert_image(source, output, ImageFormat::WebP)?,
        MediaPreset::Resize50 => resize_image(source, output, 0.5)?,
        MediaPreset::Resize25 => resize_image(source, output, 0.25)?,
        MediaPreset::Rotate90Cw => rotate_image(source, output, RotateAngle::Cw90)?,
        MediaPreset::Rotate90Ccw => rotate_image(source, output, RotateAngle::Ccw90)?,
        MediaPreset::Rotate180 => rotate_image(source, output, RotateAngle::Deg180)?,
        MediaPreset::CropSquare => crop_center_square(source, output)?,
        MediaPreset::StripMetadata => {
            return strip_metadata_image(source, output).map(|outcome| {
                if outcome.lossless {
                    "lossless, metadata stripped"
                } else {
                    "upright copy, metadata stripped"
                }
            });
        }
        MediaPreset::Compress => compress_image(source, output)?,
        MediaPreset::ExportPageAsPng { .. } | MediaPreset::ExportAllPagesAsPng => {
            return Err("PDF export presets are executed by the PDF viewer".to_owned());
        }
    }
    Ok("")
}

/// Orthogonal clockwise rotation angles for safe rotate presets.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum RotateAngle {
    Cw90,
    Ccw90,
    Deg180,
}

/// Rotate an RGBA image buffer by an exact orthogonal angle.
pub fn rotate_rgba(rgba: &image::RgbaImage, angle: RotateAngle) -> image::RgbaImage {
    use image::imageops;
    match angle {
        RotateAngle::Cw90 => imageops::rotate90(rgba),
        RotateAngle::Ccw90 => imageops::rotate270(rgba),
        RotateAngle::Deg180 => imageops::rotate180(rgba),
    }
}

/// Rotate the raster at `source` by `angle` into a never-overwriting sibling
/// `output` in the source's own format. EXIF orientation is baked upright first
/// so phone photos rotate predictably. Never modifies the source file.
pub fn rotate_image(source: &Path, output: &Path, angle: RotateAngle) -> Result<(), String> {
    let format = source_format_for(source).ok_or("unsupported raster source")?;
    if format.is_native_decode_only() {
        return Err(format!(
            "Rotate requires a writable raster format; convert {format:?} first"
        ));
    }
    let decoded = decode_raster(source)?;
    let oriented = oriented_rgba(decoded, exif_orientation(source));
    let rotated = rotate_rgba(&oriented, angle);
    encode_raster(rotated, output, format)
}

/// Pixel-space rectangle for safe raster cropping.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct CropRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Largest centered 1:1 square inside an image of `width` x `height` pixels.
pub fn center_square_rect(width: u32, height: u32) -> Option<CropRect> {
    let side = width.min(height);
    if side == 0 {
        return None;
    }
    Some(CropRect {
        x: (width - side) / 2,
        y: (height - side) / 2,
        width: side,
        height: side,
    })
}

/// Plan a free-form crop of `source`: writable raster sources under the
/// 50-megapixel cap, into a never-overwriting `-cropped` sibling.
pub fn plan_crop(source: &Path) -> Result<PathBuf, String> {
    let format = source_format_for(source)
        .filter(|format| !format.is_native_decode_only())
        .ok_or("Crop requires a writable raster source")?;
    if source_dimensions(source).is_some_and(|(w, h)| exceeds_pixel_cap(u64::from(w), u64::from(h)))
    {
        return Err("Image exceeds the 50-megapixel transform limit; not transformed".into());
    }
    let stem = source
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or("Invalid file name")?;
    let name = format!("{stem}-cropped.{}", format.extension());
    Ok(avoid_collision(
        source.parent().unwrap_or(Path::new("")),
        name,
        source,
    ))
}

/// Crop `rect` from `rgba`, refusing zero-sized or out-of-bounds rectangles.
pub fn crop_rgba(rgba: &image::RgbaImage, rect: CropRect) -> Result<image::RgbaImage, String> {
    if rect.width == 0 || rect.height == 0 {
        return Err("Crop rectangle must have non-zero dimensions".into());
    }
    let end_x = rect
        .x
        .checked_add(rect.width)
        .ok_or("Crop rectangle overflows width")?;
    let end_y = rect
        .y
        .checked_add(rect.height)
        .ok_or("Crop rectangle overflows height")?;
    if end_x > rgba.width() || end_y > rgba.height() {
        return Err(format!(
            "Crop rectangle ({}, {}, {}x{}) exceeds image bounds ({}x{})",
            rect.x,
            rect.y,
            rect.width,
            rect.height,
            rgba.width(),
            rgba.height()
        ));
    }
    Ok(image::imageops::crop_imm(rgba, rect.x, rect.y, rect.width, rect.height).to_image())
}

/// Crop `rect` from the upright pixels of `source` into a never-overwriting
/// sibling `output` in the source's own format. Never touches the source file.
pub fn crop_image(source: &Path, output: &Path, rect: CropRect) -> Result<(), String> {
    let format = source_format_for(source).ok_or("unsupported raster source")?;
    if format.is_native_decode_only() {
        return Err(format!(
            "Crop requires a writable raster format; convert {format:?} first"
        ));
    }
    let decoded = decode_raster(source)?;
    let oriented = oriented_rgba(decoded, exif_orientation(source));
    let cropped = crop_rgba(&oriented, rect)?;
    encode_raster(cropped, output, format)
}

/// Crop the largest centered square from `source` into `output`.
pub fn crop_center_square(source: &Path, output: &Path) -> Result<(), String> {
    let format = source_format_for(source).ok_or("unsupported raster source")?;
    if format.is_native_decode_only() {
        return Err(format!(
            "Crop requires a writable raster format; convert {format:?} first"
        ));
    }
    let decoded = decode_raster(source)?;
    let oriented = oriented_rgba(decoded, exif_orientation(source));
    let rect = center_square_rect(oriented.width(), oriented.height())
        .ok_or("Image has zero width or height")?;
    let cropped = crop_rgba(&oriented, rect)?;
    encode_raster(cropped, output, format)
}

/// Result of [`strip_metadata_image`], reporting whether pixels/bitstream were
/// preserved losslessly and how many metadata segments were removed.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct StripOutcome {
    pub lossless: bool,
    pub removed_segments: usize,
}

/// Losslessly strip EXIF, GPS, XMP, IPTC and comment segments from a JPEG
/// bitstream without re-encoding DCT blocks. Preserves JFIF (APP0), embedded
/// ICC profiles (APP2 `ICC_PROFILE\0`), Adobe color transform markers (APP14
/// `Adobe`), quantization/Huffman tables, frame headers and entropy scans.
pub fn strip_jpeg_metadata_lossless(bytes: &[u8]) -> Result<(Vec<u8>, usize), String> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return Err("Not a valid JPEG bitstream".into());
    }
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(&[0xFF, 0xD8]);
    let mut pos = 2usize;
    let mut removed = 0usize;
    let mut saw_sos = false;

    while pos < bytes.len() {
        if bytes[pos] != 0xFF {
            return Err("Malformed JPEG marker alignment".into());
        }
        while pos < bytes.len() && bytes[pos] == 0xFF {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let marker = bytes[pos];
        pos += 1;

        match marker {
            0xD9 => {
                // EOI
                out.extend_from_slice(&[0xFF, 0xD9]);
                break;
            }
            0x01 | 0xD0..=0xD7 => {
                // Standalone markers (TEM, RST0..RST7)
                out.extend_from_slice(&[0xFF, marker]);
            }
            0xDA => {
                // Start of Scan: copy header + entropy-coded data verbatim.
                if pos + 2 > bytes.len() {
                    return Err("Truncated JPEG SOS segment".into());
                }
                let seg_len = u16::from_be_bytes([bytes[pos], bytes[pos + 1]]) as usize;
                if seg_len < 2 || pos + seg_len > bytes.len() {
                    return Err("Invalid JPEG SOS length".into());
                }
                saw_sos = true;
                // The data runs to the next marker other than a stuffed byte
                // or restart. What follows EOI (appended pictures and their
                // metadata) is never copied.
                let end = (pos + seg_len..bytes.len().saturating_sub(1))
                    .find(|&i| bytes[i] == 0xFF && !matches!(bytes[i + 1], 0x00 | 0xD0..=0xD7))
                    .unwrap_or(bytes.len());
                out.extend_from_slice(&[0xFF, 0xDA]);
                out.extend_from_slice(&bytes[pos..end]);
                pos = end;
            }
            _ => {
                if pos + 2 > bytes.len() {
                    return Err("Truncated JPEG segment length".into());
                }
                let seg_len = u16::from_be_bytes([bytes[pos], bytes[pos + 1]]) as usize;
                if seg_len < 2 || pos + seg_len > bytes.len() {
                    return Err("Invalid JPEG segment length".into());
                }
                let payload = &bytes[pos + 2..pos + seg_len];
                let keep = match marker {
                    0xFE => false, // COM comment
                    0xE0 => true,  // APP0 JFIF/JFXX
                    0xE2 => payload.starts_with(b"ICC_PROFILE\0"),
                    0xEE => payload.starts_with(b"Adobe"),
                    0xE1..=0xEF => false, // APP1 EXIF/XMP, APP13 IPTC, etc.
                    _ => true,
                };
                if keep {
                    out.extend_from_slice(&[0xFF, marker]);
                    out.extend_from_slice(&bytes[pos..pos + seg_len]);
                } else {
                    removed += 1;
                }
                pos += seg_len;
            }
        }
    }

    if !saw_sos {
        return Err("JPEG contains no image scan data".into());
    }
    Ok((out, removed))
}

/// Write a privacy-clean sibling copy of `source` at `output` with EXIF, GPS,
/// XMP, IPTC and text comments stripped. Upright JPEGs strip losslessly at the
/// bitstream level (keeping ICC profiles); rotated JPEGs bake EXIF orientation
/// upright before writing clean pixels; PNG/WebP/BMP/TIFF re-encode clean pixel
/// buffers losslessly. Never modifies or overwrites the source file.
pub fn strip_metadata_image(source: &Path, output: &Path) -> Result<StripOutcome, String> {
    let format = source_format_for(source).ok_or("unsupported raster source")?;
    if format.is_native_decode_only() {
        return Err(format!(
            "Strip Metadata requires a writable raster format; convert {format:?} first"
        ));
    }
    let orientation = exif_orientation(source);
    if format == SourceImageFormat::Jpeg && orientation == 1 {
        let bytes = std::fs::read(source).map_err(|e| e.to_string())?;
        let (cleaned, removed_segments) = strip_jpeg_metadata_lossless(&bytes)?;
        let mut file = open_output_exclusive(output)?;
        file.write_all(&cleaned).map_err(|e| e.to_string())?;
        return Ok(StripOutcome {
            lossless: true,
            removed_segments,
        });
    }
    let decoded = decode_raster(source)?;
    let oriented = oriented_rgba(decoded, orientation);
    encode_raster(oriented, output, format)?;
    Ok(StripOutcome {
        lossless: format != SourceImageFormat::Jpeg,
        removed_segments: usize::from(orientation > 1),
    })
}

/// Write an edited SVG copy beside `source` (`{stem}-edited.svg`, with numeric
/// collision avoidance and exclusive create) so the original SVG is never
/// overwritten.
pub fn write_svg_copy_exclusive(source: &Path, text: &str) -> Result<PathBuf, String> {
    let file_name = source
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("Invalid SVG filename")?;
    let stem = Path::new(file_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(file_name);
    let parent = source.parent().unwrap_or(Path::new(""));
    let output = avoid_collision(parent, format!("{stem}-edited.svg"), source);
    let mut file = open_output_exclusive(&output)?;
    file.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
    Ok(output)
}

/// Decode `source` to upright RGBA at native dimensions, through the same
/// decoders the transforms use (the platform seam for formats it owns).
pub fn decode_upright(source: &Path) -> Result<image::RgbaImage, String> {
    if crate::viewer::detect_image_format(source)
        .is_some_and(crate::viewer::is_imageio_decode_format)
    {
        // The ImageIO seam draws into the sRGB working space, which
        // color-matches the container's embedded profile (#451).
        return decode_native_image(source, None).map(image::DynamicImage::into_rgba8);
    }
    // #451: `image`-crate decode ignores embedded ICC profiles, so pixels
    // from a profile-carrying PNG/JPEG are color-matched to sRGB here —
    // the same normalization the viewer's live display path applies.
    Ok(crate::image_color::decode_color_managed(
        source,
        oriented_rgba(decode_raster(source)?, exif_orientation(source)),
    ))
}

/// Encode RGBA pixels as an in-memory PNG (clipboard payloads).
pub fn encode_png(rgba: image::RgbaImage) -> Result<Vec<u8>, String> {
    let mut bytes = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(rgba)
        .write_to(&mut bytes, image::ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    Ok(bytes.into_inner())
}

/// Whether a resize of `format` honors an encoding quality. JPEG only: the
/// WebP encoder is lossless and the other formats have no lossy mode.
pub fn resize_quality_applies(format: SourceImageFormat) -> bool {
    format == SourceImageFormat::Jpeg
}

/// The other dimension that keeps `original`'s aspect ratio when one edited
/// dimension becomes `edited`; `edited_width` names which one was typed.
pub fn aspect_locked(original: (u32, u32), edited: u32, edited_width: bool) -> u32 {
    let (from, to) = if edited_width {
        (original.0, original.1)
    } else {
        (original.1, original.0)
    };
    let scaled = f64::from(edited) * f64::from(to) / f64::from(from.max(1));
    scaled.round().clamp(1.0, f64::from(u32::MAX)) as u32
}

/// A custom-size resize that passed the refusals, ready to run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResizePlan {
    pub output: PathBuf,
    pub width: u32,
    pub height: u32,
    pub quality: u8,
}

/// Plan a resize of `source` to exactly `width` x `height`: writable raster
/// sources only, non-zero target, the 50-megapixel cap on both ends, and a
/// never-overwriting `-resized-WxH` sibling in the source's own format.
pub fn plan_resize(
    source: &Path,
    width: u32,
    height: u32,
    quality: u8,
) -> Result<ResizePlan, String> {
    let format = source_format_for(source)
        .filter(|format| !format.is_native_decode_only())
        .ok_or("Resize requires a writable raster source")?;
    if width == 0 || height == 0 {
        return Err("Width and height must be at least 1 px".into());
    }
    let too_big = |w: u32, h: u32| exceeds_pixel_cap(u64::from(w), u64::from(h));
    if source_dimensions(source).is_some_and(|(w, h)| too_big(w, h)) || too_big(width, height) {
        return Err("Image exceeds the 50-megapixel transform limit; not transformed".into());
    }
    let stem = source
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or("Invalid file name")?;
    let name = format!("{stem}-resized-{width}x{height}.{}", format.extension());
    Ok(ResizePlan {
        output: avoid_collision(source.parent().unwrap_or(Path::new("")), name, source),
        width,
        height,
        quality: quality.clamp(1, 100),
    })
}

/// Run a [`ResizePlan`]: upright pixels, exact target size, exclusive create.
pub fn apply_resize(source: &Path, plan: &ResizePlan) -> Result<String, String> {
    let format = source_format_for(source).ok_or("unsupported raster source")?;
    let oriented = decode_upright(source)?;
    let resized = resize_rgba(oriented, plan.width, plan.height);
    let quality = if resize_quality_applies(format) {
        plan.quality
    } else {
        DEFAULT_JPEG_QUALITY
    };
    write_rgba_exclusive(resized, &plan.output, encoder_format(format)?, quality)?;
    Ok(format!("Wrote {}", plan.output.display()))
}

/// The encoder an export destination asks for, by its extension, refusing an
/// occupied path: the save panel never gets to overwrite anything.
pub fn plan_export(
    destination: &Path,
    dimensions: (u32, u32),
) -> Result<image::ImageFormat, String> {
    if exceeds_pixel_cap(u64::from(dimensions.0), u64::from(dimensions.1)) {
        return Err("Image exceeds the 50-megapixel transform limit; not exported".into());
    }
    let extension = destination
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let format = match extension.as_str() {
        "png" => image::ImageFormat::Png,
        "jpg" | "jpeg" => image::ImageFormat::Jpeg,
        "webp" => image::ImageFormat::WebP,
        "bmp" => image::ImageFormat::Bmp,
        "tif" | "tiff" => image::ImageFormat::Tiff,
        _ => return Err("Export needs a .png, .jpg, .webp, .bmp or .tiff name".into()),
    };
    // `symlink_metadata` also catches a dangling link sitting on the name.
    if destination.symlink_metadata().is_ok() {
        return Err(format!(
            "Refusing to overwrite an existing output: {}",
            destination.display()
        ));
    }
    Ok(format)
}

/// Encode `rgba` to `destination` under [`plan_export`]'s rules.
pub fn export_rgba(rgba: image::RgbaImage, destination: &Path) -> Result<String, String> {
    let format = plan_export(destination, rgba.dimensions())?;
    write_rgba_exclusive(rgba, destination, format, DEFAULT_JPEG_QUALITY)?;
    Ok(format!("Wrote {}", destination.display()))
}

fn decode_raster(source: &Path) -> Result<image::DynamicImage, String> {
    if source_format_for(source).is_some_and(SourceImageFormat::is_native_decode_only) {
        return decode_native_image(source, None);
    }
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
    write_rgba_exclusive(rgba, output, encoder_format(format)?, COMPRESS_QUALITY)
}

/// The encoder that writes `format` back out.
fn encoder_format(format: SourceImageFormat) -> Result<image::ImageFormat, String> {
    Ok(match format {
        SourceImageFormat::Png => image::ImageFormat::Png,
        SourceImageFormat::Jpeg => image::ImageFormat::Jpeg,
        SourceImageFormat::WebP => image::ImageFormat::WebP,
        SourceImageFormat::Bmp => image::ImageFormat::Bmp,
        SourceImageFormat::Tiff => image::ImageFormat::Tiff,
        SourceImageFormat::Heic | SourceImageFormat::Heif | SourceImageFormat::Avif => {
            return Err(format!("No same-format encoder for {format:?}"));
        }
    })
}

/// [`convert_image_ex`] with the EXIF orientation read from the source file.
pub fn convert_image(source: &Path, output: &Path, target: ImageFormat) -> Result<(), String> {
    convert_image_ex(source, output, target, exif_orientation(source))
}

/// The never-overwriting `-edited` sibling the image edit session's Save
/// Copy writes (#447): the source's own format extension, with the shared
/// collision numbering when the name is taken.
pub fn edited_copy_path(source: &Path) -> Option<PathBuf> {
    let format = source_format_for(source)?;
    let file_name = source.file_name()?.to_str()?;
    let stem = Path::new(file_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(file_name);
    let name = format!("{stem}-edited.{}", format.extension());
    Some(avoid_collision(
        source.parent().unwrap_or(Path::new("")),
        name,
        source,
    ))
}

/// The never-overwriting `-edited.png` sibling Save Copy writes when the
/// source's own format cannot hold the session's transparency (#452).
pub fn edited_png_copy_path(source: &Path) -> Option<PathBuf> {
    let stem = source.file_stem()?.to_str()?;
    Some(avoid_collision(
        source.parent().unwrap_or(Path::new("")),
        format!("{stem}-edited.png"),
        source,
    ))
}

fn existing_ext(file_name: &str) -> &str {
    Path::new(file_name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
}

/// Write a text copy beside `source` (`{stem}-edited.{ext}`, with numeric
/// collision avoidance and exclusive create) so the original file is never
/// overwritten. Shared by the SVG (#379) and 3D (#457) source splits.
pub fn write_text_copy_exclusive(source: &Path, text: &str) -> Result<PathBuf, String> {
    let file_name = source
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("Invalid file name")?;
    let stem = Path::new(file_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(file_name);
    let ext = existing_ext(file_name);
    let parent = source.parent().unwrap_or(Path::new(""));
    let output = avoid_collision(parent, format!("{stem}-edited.{ext}"), source);
    let mut file = open_output_exclusive(&output)?;
    file.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
    Ok(output)
}

/// Return `parent/first` if free, else `first-1`, `first-2`, ... skipping
/// occupied paths and the source path itself.
pub(crate) fn avoid_collision(parent: &Path, first: String, source: &Path) -> PathBuf {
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
                MediaPreset::Rotate90Cw,
                MediaPreset::Rotate90Ccw,
                MediaPreset::Rotate180,
                MediaPreset::CropSquare,
                MediaPreset::StripMetadata,
                MediaPreset::Compress,
            ]
        );
    }

    #[test]
    fn native_decode_only_sources_offer_cross_format_converts_only() {
        for format in [
            SourceImageFormat::Heic,
            SourceImageFormat::Heif,
            SourceImageFormat::Avif,
        ] {
            assert_eq!(
                presets_for(&raster(format)),
                vec![
                    MediaPreset::ConvertToPng,
                    MediaPreset::ConvertToJpeg,
                    MediaPreset::ConvertToWebP,
                ],
                "{format:?}"
            );
        }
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
        for format in [SourceImageFormat::Bmp, SourceImageFormat::Tiff] {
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
        assert_eq!(
            output_path(base, MediaPreset::Rotate90Cw).unwrap(),
            PathBuf::from("/tmp/cat-rotated-90.jpg")
        );
        assert_eq!(
            output_path(base, MediaPreset::Rotate90Ccw).unwrap(),
            PathBuf::from("/tmp/cat-rotated-270.jpg")
        );
        assert_eq!(
            output_path(base, MediaPreset::Rotate180).unwrap(),
            PathBuf::from("/tmp/cat-rotated-180.jpg")
        );
        assert_eq!(
            output_path(base, MediaPreset::CropSquare).unwrap(),
            PathBuf::from("/tmp/cat-cropped-square.jpg")
        );
        assert_eq!(
            output_path(base, MediaPreset::StripMetadata).unwrap(),
            PathBuf::from("/tmp/cat-clean.jpg")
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
        let source = dir.join("x.bmp");
        image::RgbaImage::new(1, 1)
            .save_with_format(&source, image::ImageFormat::Bmp)
            .unwrap();
        assert!(compress_image(&source, &dir.join("x-compressed.bmp")).is_err());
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

    #[test]
    fn rotate_image_rotates_pixels_never_overwriting_source() {
        let dir = temp_dir("rotate");
        let source = dir.join("bar.png");
        // 2x1: left red, right blue.
        let mut img = image::RgbaImage::new(2, 1);
        img.put_pixel(0, 0, image::Rgba([255, 0, 0, 255]));
        img.put_pixel(1, 0, image::Rgba([0, 0, 255, 255]));
        image::DynamicImage::ImageRgba8(img)
            .save_with_format(&source, image::ImageFormat::Png)
            .unwrap();
        let before = hash_bytes(&source);

        let cw = dir.join("bar-rotated-90.png");
        rotate_image(&source, &cw, RotateAngle::Cw90).unwrap();
        let decoded = image::ImageReader::open(&cw)
            .unwrap()
            .decode()
            .unwrap()
            .to_rgba8();
        assert_eq!(decoded.dimensions(), (1, 2));
        assert_eq!(decoded.get_pixel(0, 0).0, [255, 0, 0, 255]);
        assert_eq!(decoded.get_pixel(0, 1).0, [0, 0, 255, 255]);

        let ccw = dir.join("bar-rotated-270.png");
        rotate_image(&source, &ccw, RotateAngle::Ccw90).unwrap();
        let decoded = image::ImageReader::open(&ccw)
            .unwrap()
            .decode()
            .unwrap()
            .to_rgba8();
        assert_eq!(decoded.dimensions(), (1, 2));
        assert_eq!(decoded.get_pixel(0, 0).0, [0, 0, 255, 255]);
        assert_eq!(decoded.get_pixel(0, 1).0, [255, 0, 0, 255]);

        let r180 = dir.join("bar-rotated-180.png");
        rotate_image(&source, &r180, RotateAngle::Deg180).unwrap();
        let decoded = image::ImageReader::open(&r180)
            .unwrap()
            .decode()
            .unwrap()
            .to_rgba8();
        assert_eq!(decoded.dimensions(), (2, 1));
        assert_eq!(decoded.get_pixel(0, 0).0, [0, 0, 255, 255]);
        assert_eq!(decoded.get_pixel(1, 0).0, [255, 0, 0, 255]);

        // Exclusive create refuses to clobber existing output.
        assert!(rotate_image(&source, &cw, RotateAngle::Cw90).is_err());
        assert_eq!(hash_bytes(&source), before);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn crop_center_square_and_rect_crop_safely() {
        let dir = temp_dir("crop");
        let source = dir.join("wide.png");
        // 6x2 image: middle 2x2 (x=2..4, y=0..2) is green, borders are red.
        let mut img = image::RgbaImage::from_pixel(6, 2, image::Rgba([255, 0, 0, 255]));
        for y in 0..2 {
            for x in 2..4 {
                img.put_pixel(x, y, image::Rgba([0, 255, 0, 255]));
            }
        }
        image::DynamicImage::ImageRgba8(img)
            .save_with_format(&source, image::ImageFormat::Png)
            .unwrap();
        let before = hash_bytes(&source);

        let out = dir.join("wide-cropped-square.png");
        crop_center_square(&source, &out).unwrap();
        let decoded = image::ImageReader::open(&out)
            .unwrap()
            .decode()
            .unwrap()
            .to_rgba8();
        assert_eq!(decoded.dimensions(), (2, 2));
        for p in decoded.pixels() {
            assert_eq!(p.0, [0, 255, 0, 255]);
        }

        // Out-of-bounds crop fails cleanly without writing.
        let bad = dir.join("bad-crop.png");
        assert!(
            crop_image(
                &source,
                &bad,
                CropRect {
                    x: 4,
                    y: 0,
                    width: 4,
                    height: 2,
                }
            )
            .is_err()
        );
        assert!(!bad.exists());
        assert_eq!(hash_bytes(&source), before);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn strip_jpeg_metadata_lossless_drops_exif_and_com_while_keeping_icc() {
        let dir = temp_dir("strip-jpg");
        // Orientation 1 JPEG with APP1 EXIF + APP2 ICC_PROFILE + COM comment.
        let base = sideways_jpeg([255, 0, 0], [0, 0, 255], 1);
        let mut with_extra = base[..2].to_vec();
        // Add COM segment ("secret comment")
        let com = b"secret comment";
        with_extra.extend_from_slice(&[0xFF, 0xFE]);
        with_extra.extend_from_slice(&((com.len() + 2) as u16).to_be_bytes());
        with_extra.extend_from_slice(com);
        // Add APP2 ICC_PROFILE segment (must survive)
        let icc = b"ICC_PROFILE\0\x01\x01stub";
        with_extra.extend_from_slice(&[0xFF, 0xE2]);
        with_extra.extend_from_slice(&((icc.len() + 2) as u16).to_be_bytes());
        with_extra.extend_from_slice(icc);
        with_extra.extend_from_slice(&base[2..]);

        let source = dir.join("tagged.jpg");
        std::fs::write(&source, &with_extra).unwrap();
        let before = hash_bytes(&source);

        let clean = dir.join("tagged-clean.jpg");
        let outcome = strip_metadata_image(&source, &clean).unwrap();
        assert!(outcome.lossless);
        assert!(outcome.removed_segments >= 2);
        let clean_bytes = std::fs::read(&clean).unwrap();
        assert!(!clean_bytes.windows(4).any(|w| w == b"Exif"));
        assert!(!clean_bytes.windows(6).any(|w| w == b"secret"));
        assert!(clean_bytes.windows(12).any(|w| w == b"ICC_PROFILE\0"));
        let decoded = image::ImageReader::open(&clean)
            .unwrap()
            .with_guessed_format()
            .unwrap()
            .decode()
            .unwrap();
        assert_eq!(decoded.dimensions(), (4, 2));
        assert_eq!(hash_bytes(&source), before);

        // Rotated JPEG (orientation 6) bakes orientation upright into clean pixels.
        let rotated_src = dir.join("rotated.jpg");
        std::fs::write(&rotated_src, sideways_jpeg([255, 0, 0], [0, 0, 255], 6)).unwrap();
        let rotated_clean = dir.join("rotated-clean.jpg");
        let rot_outcome = strip_metadata_image(&rotated_src, &rotated_clean).unwrap();
        assert!(!rot_outcome.lossless);
        assert_eq!(exif_orientation(&rotated_clean), 1);
        let decoded = image::ImageReader::open(&rotated_clean)
            .unwrap()
            .decode()
            .unwrap();
        assert_eq!(decoded.dimensions(), (2, 4));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn misnamed_file_output_path_matches_sniffed_encoder_and_animated_webp_is_excluded() {
        let dir = temp_dir("misnamed-ext");
        // PNG bytes named `.jpg` should produce `-resized-50.png` to match the PNG encoder.
        let misnamed = dir.join("photo.jpg");
        image::RgbaImage::new(4, 4)
            .save_with_format(&misnamed, image::ImageFormat::Png)
            .unwrap();
        let out = output_path(&misnamed, MediaPreset::Resize50).unwrap();
        assert_eq!(out, dir.join("photo-resized-50.png"));

        // Animated WebP is excluded from static raster transforms so animation is never flattened.
        let mut anim = Vec::new();
        let mut chunks = Vec::new();
        let mut vp8x = [0u8; 10];
        vp8x[0] = 0x02;
        chunks.extend_from_slice(b"VP8X");
        chunks.extend_from_slice(&10u32.to_le_bytes());
        chunks.extend_from_slice(&vp8x);
        for _ in 0..2 {
            chunks.extend_from_slice(b"ANMF");
            chunks.extend_from_slice(&20u32.to_le_bytes());
            chunks.extend_from_slice(&[0u8; 20]);
        }
        anim.extend_from_slice(b"RIFF");
        anim.extend_from_slice(&((4 + chunks.len()) as u32).to_le_bytes());
        anim.extend_from_slice(b"WEBP");
        anim.extend_from_slice(&chunks);
        let anim_path = dir.join("moving.webp");
        std::fs::write(&anim_path, &anim).unwrap();
        assert_eq!(source_format_for(&anim_path), None);
        assert!(!convert_preset_applies(&anim_path, MediaPreset::Resize50));

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn preset_execution_parameters_live_on_the_preset() {
        assert_eq!(MediaPreset::Resize50.resize_factor(), Some(0.5));
        assert_eq!(MediaPreset::Resize25.resize_factor(), Some(0.25));
        assert_eq!(MediaPreset::ConvertToPng.resize_factor(), None);
        assert_eq!(
            MediaPreset::Rotate90Ccw.rotate_angle(),
            Some(RotateAngle::Ccw90)
        );
        assert_eq!(
            MediaPreset::Rotate180.rotate_angle(),
            Some(RotateAngle::Deg180)
        );
        assert_eq!(MediaPreset::CropSquare.rotate_angle(), None);
        assert_eq!(MediaPreset::Compress.slug(), "compress");
        assert_eq!(MediaPreset::Resize50.slug(), "resize:0.5");
    }

    #[test]
    fn apply_preset_refuses_pdf_export_presets() {
        let dir = std::env::temp_dir().join("omni_apply_preset_pdf_refusal");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("doc.pdf");
        std::fs::write(&source, b"%PDF-1.4").unwrap();
        let output = dir.join("doc-page.png");
        assert!(apply_preset(&source, &output, MediaPreset::ExportAllPagesAsPng).is_err());
        assert!(apply_preset(&source, &output, MediaPreset::ExportPageAsPng { page: 1 }).is_err());
        assert!(!output.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[cfg(test)]
mod clipboard_tests {
    use super::*;

    #[test]
    fn upright_decode_round_trips_through_png() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.png");
        image::RgbaImage::from_pixel(5, 3, image::Rgba([1, 2, 3, 40]))
            .save(&path)
            .unwrap();
        let bytes = encode_png(decode_upright(&path).unwrap()).unwrap();
        let decoded = image::load_from_memory(&bytes).unwrap().into_rgba8();
        assert_eq!(decoded.dimensions(), (5, 3));
        assert_eq!(decoded.get_pixel(0, 0).0, [1, 2, 3, 40]);
    }
}

#[cfg(test)]
mod resize_tests {
    use super::*;

    fn jpeg(dir: &Path, width: u32, height: u32) -> PathBuf {
        let path = dir.join("p.jpg");
        image::RgbImage::from_fn(width, height, |x, y| {
            image::Rgb([(x * 7) as u8, (y * 11) as u8, ((x + y) * 3) as u8])
        })
        .save(&path)
        .unwrap();
        path
    }

    #[test]
    fn custom_size_writes_a_fresh_sibling_and_keeps_the_source() {
        let dir = tempfile::tempdir().unwrap();
        let source = jpeg(dir.path(), 64, 48);
        let before = std::fs::read(&source).unwrap();
        let plan = plan_resize(&source, 30, 20, 90).unwrap();
        assert_eq!(plan.output, dir.path().join("p-resized-30x20.jpg"));
        apply_resize(&source, &plan).unwrap();
        assert_eq!(source_dimensions(&plan.output), Some((30, 20)));
        assert_eq!(std::fs::read(&source).unwrap(), before);

        let again = plan_resize(&source, 30, 20, 10).unwrap();
        assert_eq!(again.output, dir.path().join("p-resized-30x20-1.jpg"));
        apply_resize(&source, &again).unwrap();
        let size = |p: &Path| std::fs::metadata(p).unwrap().len();
        assert!(size(&again.output) < size(&plan.output), "quality applies");
        // A raced second run of the same plan refuses instead of clobbering.
        assert!(apply_resize(&source, &again).is_err());
    }

    #[test]
    fn refusals_name_the_cap_and_zero_sizes() {
        let dir = tempfile::tempdir().unwrap();
        let source = jpeg(dir.path(), 8, 8);
        let too_big = plan_resize(&source, 10_000, 6_000, 75).unwrap_err();
        assert!(too_big.contains("50-megapixel"), "{too_big}");
        assert!(plan_resize(&source, 0, 8, 75).is_err());
    }

    #[test]
    fn quality_is_for_lossy_targets_and_aspect_locks_both_ways() {
        assert!(resize_quality_applies(SourceImageFormat::Jpeg));
        assert!(!resize_quality_applies(SourceImageFormat::WebP));
        assert!(!resize_quality_applies(SourceImageFormat::Png));
        assert_eq!(aspect_locked((4000, 3000), 800, true), 600);
        assert_eq!(aspect_locked((4000, 3000), 600, false), 800);
        assert_eq!(aspect_locked((1000, 1), 2, true), 1);
    }

    #[test]
    fn text_copy_writes_a_never_overwriting_sibling_with_the_same_extension() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("scene.obj");
        std::fs::write(&source, b"v 0 0 0\n").unwrap();
        let first = write_text_copy_exclusive(&source, "draft one\n").unwrap();
        assert_eq!(first, dir.path().join("scene-edited.obj"));
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "draft one\n");
        let second = write_text_copy_exclusive(&source, "draft two\n").unwrap();
        assert_eq!(second, dir.path().join("scene-edited-1.obj"));
        assert_eq!(
            std::fs::read_to_string(&source).unwrap(),
            "v 0 0 0\n",
            "the original file must stay byte-identical"
        );
    }
}

#[cfg(test)]
mod export_tests {
    use super::*;

    #[test]
    fn destination_extension_picks_the_format_and_occupied_paths_refuse() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        assert_eq!(
            plan_export(&at("a.JPEG"), (4, 4)),
            Ok(image::ImageFormat::Jpeg)
        );
        assert_eq!(
            plan_export(&at("a.webp"), (4, 4)),
            Ok(image::ImageFormat::WebP)
        );
        assert!(plan_export(&at("a.gif"), (4, 4)).is_err());
        assert!(plan_export(&at("plain"), (4, 4)).is_err());
        let cap = plan_export(&at("a.png"), (10_000, 6_000)).unwrap_err();
        assert!(cap.contains("50-megapixel"), "{cap}");

        std::fs::write(at("taken.png"), "keep me").unwrap();
        let rgba = image::RgbaImage::new(2, 2);
        assert!(export_rgba(rgba.clone(), &at("taken.png")).is_err());
        assert_eq!(std::fs::read_to_string(at("taken.png")).unwrap(), "keep me");
        export_rgba(rgba, &at("new.png")).unwrap();
        assert_eq!(source_dimensions(&at("new.png")), Some((2, 2)));
    }
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn tiff_extraction_keeps_source_and_existing_siblings() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("scan.tif");
    let source = include_bytes!("../tests/fixtures/pages.tiff");
    std::fs::write(&path, source).unwrap();
    let existing = dir.path().join("scan-page-2.png");
    std::fs::write(&existing, b"keep").unwrap();
    let current = export_tiff_pages(&path, Some(1), &Default::default()).unwrap();
    assert_eq!(current, [dir.path().join("scan-page-2-1.png")]);
    assert_eq!(
        image::open(&current[0])
            .unwrap()
            .to_rgb8()
            .get_pixel(0, 0)
            .0,
        [0, 0, 255]
    );
    let all = export_tiff_pages(&path, None, &Default::default()).unwrap();
    assert_eq!(
        all,
        [
            dir.path().join("scan-page-1.png"),
            dir.path().join("scan-page-2-2.png")
        ]
    );
    assert_eq!(image::image_dimensions(&all[0]).unwrap(), (36, 24));
    assert_eq!(image::image_dimensions(&all[1]).unwrap(), (12, 30));
    assert!(export_tiff_pages(&path, Some(2), &Default::default()).is_err());
    assert_eq!(std::fs::read(&existing).unwrap(), b"keep");
    assert_eq!(std::fs::read(&path).unwrap(), source);
}
