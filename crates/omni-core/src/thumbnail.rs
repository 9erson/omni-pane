//! Thumbnails and contact sheets (#643): options, the registry-style form,
//! grid layout and composition, and the decode-fit-encode pipeline. PDF pages
//! come through [`PdfPages`], which the app implements on its pdfium worker.
//! Sources are only ever read.

use std::io::{Cursor, Read as _};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use image::{DynamicImage, ImageDecoder as _, ImageEncoder as _, Rgba, RgbaImage, imageops};

use crate::convert::{
    EngineAvailability, EngineTier, FormatId, OperationKind, OptionField, OptionKind, OptionSchema,
    OptionValue, OptionValues, RouteProvider, TargetOption, VisibilityCondition, parse_color_hex,
};
use crate::image_encode::{FitMode, TOO_LARGE, apply_fit};
use crate::jobs::{Collision, ConcurrencyClass, Job, JobKind, JobStage};
use crate::media_transforms::{MAX_INPUT_PIXELS, exceeds_pixel_cap};
use crate::tools::{ToolId, ToolRegistry};

#[cfg(test)]
mod tests;

/// Longest side PDF pages and SVGs are rendered at before fitting.
const MIN_RENDER_PX: u32 = 256;
const MAX_RENDER_PX: u32 = 4096;
const MAX_TILES: u32 = 400;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaKind {
    Image,
    Pdf,
    Video,
    Presentation,
}

impl MediaKind {
    /// By extension only, so menus can ask freely.
    pub fn of(path: &Path) -> Option<Self> {
        use FormatId as F;
        match F::from_path(path)? {
            F::Png
            | F::Jpeg
            | F::WebP
            | F::Bmp
            | F::Tiff
            | F::Gif
            | F::Heic
            | F::Heif
            | F::Avif
            | F::Ico
            | F::Icns
            | F::Jpeg2000
            | F::Svg => Some(Self::Image),
            F::Pdf => Some(Self::Pdf),
            // The containers AVFoundation can seek.
            F::Mp4 | F::Mov | F::M4v => Some(Self::Video),
            F::Pptx | F::Ppsx | F::Ppt | F::Odp => Some(Self::Presentation),
            // `.key` is also a private key; a Keynote file is a ZIP.
            F::Key => is_zip_file(path).then_some(Self::Presentation),
            _ => None,
        }
    }
}

fn is_zip_file(path: &Path) -> bool {
    let mut head = [0; 4];
    std::fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut head))
        .is_ok()
        && head == *b"PK\x03\x04"
}

/// Whether `operation` can do anything with `paths`.
pub fn applicable(paths: &[PathBuf]) -> bool {
    paths
        .iter()
        .any(|path| MediaKind::of(path).is_some() && !path.is_dir())
}

/// PDF pages as pixels. `render` takes a 0-based page.
pub trait PdfPages: Send + Sync {
    fn page_count(&self, path: &Path) -> Result<u32, String>;
    fn render(&self, path: &Path, page: u32, longest_px: u32) -> Result<RgbaImage, String>;
}

static PDF_PAGES: OnceLock<&'static dyn PdfPages> = OnceLock::new();

pub fn set_pdf_pages(pages: &'static dyn PdfPages) {
    let _ = PDF_PAGES.set(pages);
}

pub(crate) fn registered_pdf_pages() -> Option<&'static dyn PdfPages> {
    PDF_PAGES.get().copied()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThumbFormat {
    #[default]
    Png,
    Jpeg,
    WebP,
}

impl ThumbFormat {
    pub fn from_target(target: FormatId) -> Self {
        match target {
            FormatId::Jpeg => Self::Jpeg,
            FormatId::WebP => Self::WebP,
            _ => Self::Png,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ThumbnailOptions {
    pub width: u32,
    pub height: u32,
    pub fit: FitMode,
    pub format: ThumbFormat,
    pub quality: u8,
    pub strip_metadata: bool,
    /// 1-based PDF page or presentation slide.
    pub page: u32,
    /// `None` picks a frame that is not black.
    pub timestamp_ms: Option<u64>,
}

impl Default for ThumbnailOptions {
    fn default() -> Self {
        Self {
            width: 400,
            height: 300,
            fit: FitMode::Crop,
            format: ThumbFormat::Png,
            quality: 85,
            strip_metadata: true,
            page: 1,
            timestamp_ms: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Background {
    #[default]
    Dark,
    Light,
}

impl Background {
    pub fn rgba(self) -> [u8; 4] {
        match self {
            Self::Dark => [30, 30, 30, 255],
            Self::Light => [245, 245, 245, 255],
        }
    }

    fn ink(self) -> [u8; 3] {
        match self {
            Self::Dark => [235, 235, 235],
            Self::Light => [30, 30, 30],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ContactSheetOptions {
    pub columns: u32,
    pub tile_width: u32,
    pub tile_height: u32,
    pub padding: u32,
    pub background: Background,
    pub labels: bool,
    pub max_tiles: u32,
    /// Frames sampled from a single video.
    pub frames: u32,
    pub format: ThumbFormat,
    pub quality: u8,
}

impl Default for ContactSheetOptions {
    fn default() -> Self {
        Self {
            columns: 4,
            tile_width: 240,
            tile_height: 180,
            padding: 12,
            background: Background::Dark,
            labels: true,
            max_tiles: 100,
            frames: 12,
            format: ThumbFormat::Png,
            quality: 85,
        }
    }
}

fn int(values: &OptionValues, key: &str, default: u32) -> u32 {
    values
        .get(key)
        .and_then(OptionValue::as_int)
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(default)
}

fn flag(values: &OptionValues, key: &str, default: bool) -> bool {
    values
        .get(key)
        .and_then(OptionValue::as_bool)
        .unwrap_or(default)
}

fn picked<'a>(values: &'a OptionValues, key: &str) -> &'a str {
    values
        .get(key)
        .and_then(OptionValue::as_choice)
        .unwrap_or_default()
}

impl ThumbnailOptions {
    pub fn from_values(target: FormatId, values: &OptionValues) -> Self {
        let base = Self::default();
        let fit = match picked(values, "fit") {
            "max" => FitMode::Max,
            "scale" => FitMode::Scale,
            "pad" => FitMode::Pad {
                color: values
                    .get("pad_color")
                    .and_then(OptionValue::as_text)
                    .and_then(parse_color_hex)
                    .unwrap_or([255, 255, 255]),
            },
            _ => FitMode::Crop,
        };
        Self {
            width: int(values, "width", base.width),
            height: int(values, "height", base.height),
            fit,
            format: ThumbFormat::from_target(target),
            quality: int(values, "quality", 85).clamp(1, 100) as u8,
            strip_metadata: flag(values, "strip_metadata", true),
            page: int(values, "page", 1).max(1),
            timestamp_ms: values
                .get("frame_ms")
                .and_then(OptionValue::as_int)
                .and_then(|v| u64::try_from(v).ok()),
        }
    }
}

impl ContactSheetOptions {
    pub fn from_values(target: FormatId, values: &OptionValues) -> Self {
        let base = Self::default();
        Self {
            columns: int(values, "columns", base.columns).max(1),
            tile_width: int(values, "tile_width", base.tile_width),
            tile_height: int(values, "tile_height", base.tile_height),
            padding: int(values, "padding", base.padding),
            background: if picked(values, "background") == "light" {
                Background::Light
            } else {
                Background::Dark
            },
            labels: flag(values, "labels", true),
            max_tiles: int(values, "max_tiles", base.max_tiles).clamp(1, MAX_TILES),
            frames: int(values, "frames", base.frames).clamp(1, MAX_TILES),
            format: ThumbFormat::from_target(target),
            quality: int(values, "quality", 85).clamp(1, 100) as u8,
        }
    }
}

fn number(
    key: &'static str,
    label: &'static str,
    description: &'static str,
    (min, max, default): (i64, i64, i64),
) -> OptionField {
    OptionField {
        key,
        label,
        description,
        kind: OptionKind::IntRange {
            min,
            max,
            step: 1,
            unit: "",
            default,
        },
        visible_when: VisibilityCondition::Always,
        required: true,
    }
}

fn choice(
    key: &'static str,
    label: &'static str,
    choices: &'static [(&'static str, &'static str)],
) -> OptionField {
    OptionField {
        key,
        label,
        description: label,
        kind: OptionKind::EnumChoice {
            choices,
            default: choices[0].0,
        },
        visible_when: VisibilityCondition::Always,
        required: true,
    }
}

fn switch(key: &'static str, label: &'static str, default: bool) -> OptionField {
    OptionField {
        key,
        label,
        description: label,
        kind: OptionKind::Bool { default },
        visible_when: VisibilityCondition::Always,
        required: false,
    }
}

fn thumbnail_fields(kinds: &[MediaKind]) -> Vec<OptionField> {
    let mut fields = vec![
        number("width", "Width", "Pixels.", (1, 7000, 400)),
        number("height", "Height", "Pixels.", (1, 7000, 300)),
        choice(
            "fit",
            "Fit",
            &[
                ("crop", "Crop"),
                ("max", "Max"),
                ("scale", "Stretch"),
                ("pad", "Pad"),
            ],
        ),
        OptionField {
            key: "pad_color",
            label: "Pad Color",
            description: "Fills the space around the image.",
            kind: OptionKind::ColorHex { default: "#FFFFFF" },
            visible_when: VisibilityCondition::Equals {
                key: "fit",
                value: "pad",
            },
            required: true,
        },
    ];
    let paged = (
        kinds.contains(&MediaKind::Pdf),
        kinds.contains(&MediaKind::Presentation),
    );
    let page_label = match paged {
        (true, true) => Some(("Page / Slide", "Starts at 1.")),
        (true, false) => Some(("PDF Page", "Starts at 1.")),
        (false, true) => Some((
            "Slide",
            "Starts at 1. Without LibreOffice only slide 1, from the preview stored in the file.",
        )),
        (false, false) => None,
    };
    if let Some((label, description)) = page_label {
        fields.push(number("page", label, description, (1, 100_000, 1)));
    }
    if kinds.contains(&MediaKind::Video) {
        fields.push(number(
            "frame_ms",
            "Video Time (ms)",
            "-1 picks a frame that is not black.",
            (-1, 86_400_000, -1),
        ));
    }
    if kinds.contains(&MediaKind::Image) {
        fields.push(switch("strip_metadata", "Remove EXIF Metadata", true));
    }
    fields
}

fn sheet_fields(kinds: &[MediaKind], single: bool) -> Vec<OptionField> {
    let mut fields = vec![
        number("columns", "Columns", "Tiles per row.", (1, 20, 4)),
        number("tile_width", "Tile Width", "Pixels.", (16, 2000, 240)),
        number("tile_height", "Tile Height", "Pixels.", (16, 2000, 180)),
        number(
            "padding",
            "Spacing",
            "Pixels around each tile.",
            (0, 200, 12),
        ),
        choice(
            "background",
            "Background",
            &[("dark", "Dark"), ("light", "Light")],
        ),
        switch("labels", "Captions", true),
        number(
            "max_tiles",
            "Max Tiles",
            "Later items are left out.",
            (1, i64::from(MAX_TILES), 100),
        ),
    ];
    if single && kinds.contains(&MediaKind::Video) {
        fields.push(number(
            "frames",
            "Frames",
            "Evenly spaced through the video.",
            (1, i64::from(MAX_TILES), 12),
        ));
    }
    fields
}

/// The format choices of the `Generate Thumbnail…` / `Create Contact Sheet…`
/// form for a selection holding `kinds`. `single` is one source file.
pub fn targets(operation: OperationKind, kinds: &[MediaKind], single: bool) -> Vec<TargetOption> {
    let sheet = operation == OperationKind::ContactSheet;
    [
        ("still.png", FormatId::Png, "Lossless"),
        ("still.jpeg", FormatId::Jpeg, "Smaller, lossy"),
        ("still.webp", FormatId::WebP, "Compact, lossy"),
    ]
    .into_iter()
    .map(|(route_id, target, summary)| {
        let mut fields = if sheet {
            sheet_fields(kinds, single)
        } else {
            thumbnail_fields(kinds)
        };
        if target != FormatId::Png {
            fields.push(number("quality", "Quality", "1-100.", (1, 100, 85)));
        }
        TargetOption {
            route_id,
            target,
            operation,
            engine: EngineTier::BuiltIn,
            availability: EngineAvailability::Available,
            schema: OptionSchema::new(fields),
            notes: Vec::new(),
            summary,
            provider: RouteProvider::Still { target },
        }
    })
    .collect()
}

fn check_cancel(cancelled: &dyn Fn() -> bool) -> Result<(), String> {
    if cancelled() {
        Err("Cancelled".into())
    } else {
        Ok(())
    }
}

fn load_image(path: &Path, longest: u32) -> Result<RgbaImage, String> {
    if FormatId::from_path(path) == Some(FormatId::Svg) {
        return crate::convert::exec::rasterize_svg_at_least(path, longest);
    }
    crate::watermark::load(path)
}

fn pdf_engine(pdf: Option<&dyn PdfPages>) -> Result<&dyn PdfPages, String> {
    pdf.ok_or_else(|| "PDF rendering is unavailable".into())
}

/// Evenly spaced instants, each in the middle of its slice.
pub fn sample_times(duration_ms: u64, count: u32) -> Vec<u64> {
    let count = u64::from(count.max(1));
    (0..count)
        .map(|i| duration_ms * (2 * i + 1) / (2 * count))
        .collect()
}

/// `m:ss.t`.
pub fn timestamp_label(ms: u64) -> String {
    format!("{}:{:02}.{}", ms / 60_000, ms / 1000 % 60, ms / 100 % 10)
}

fn video_frame(path: &Path, at_ms: u64, cancelled: &dyn Fn() -> bool) -> Result<RgbaImage, String> {
    let stage = JobStage::new_in(&std::env::temp_dir()).map_err(|e| e.to_string())?;
    let staged = stage.file("frame.png");
    let values = OptionValues::from([(
        "timestamp_ms".to_owned(),
        OptionValue::Int(i64::try_from(at_ms).unwrap_or(i64::MAX)),
    )]);
    crate::video_convert::execute(path, &staged, FormatId::Png, &values, cancelled, &|_| {})?;
    crate::watermark::load(&staged)
}

fn is_black(frame: &RgbaImage) -> bool {
    let (sum, count) = frame
        .pixels()
        .step_by(97)
        .fold((0u64, 0u64), |(sum, count), p| {
            (sum + u64::from(p[0].max(p[1]).max(p[2])), count + 1)
        });
    count > 0 && sum / count < 16
}

/// The frame at `at_ms`, or the first of a few seek points that is not black.
fn poster_frame(
    path: &Path,
    at_ms: Option<u64>,
    cancelled: &dyn Fn() -> bool,
) -> Result<RgbaImage, String> {
    if let Some(at) = at_ms {
        return video_frame(path, at, cancelled);
    }
    let duration = crate::video_convert::duration_ms(path).unwrap_or(0);
    let mut frame = video_frame(path, duration / 10, cancelled)?;
    for at in [duration / 4, duration / 2] {
        if !is_black(&frame) {
            break;
        }
        check_cancel(cancelled)?;
        frame = video_frame(path, at, cancelled)?;
    }
    Ok(frame)
}

/// A deck rendered to PDF, deleted with its stage.
struct DeckPdf {
    _stage: JobStage,
    path: PathBuf,
}

/// `None` without LibreOffice.
fn deck_pdf(
    path: &Path,
    tools: &ToolRegistry,
    cancelled: &dyn Fn() -> bool,
) -> Result<Option<DeckPdf>, String> {
    if tools.tool(ToolId::LibreOffice).is_none() {
        return Ok(None);
    }
    let stage = JobStage::new_in(&std::env::temp_dir()).map_err(|e| e.to_string())?;
    let path = crate::slides::office::to_pdf(tools, path, &stage, cancelled)?;
    Ok(Some(DeckPdf {
        _stage: stage,
        path,
    }))
}

/// Slide `number` (1-based) of a deck. Without LibreOffice the preview the
/// authoring app stored stands in for the first slide.
fn slide_pixels(
    path: &Path,
    number: u32,
    longest: u32,
    pdf: Option<&dyn PdfPages>,
    tools: &ToolRegistry,
    cancelled: &dyn Fn() -> bool,
) -> Result<RgbaImage, String> {
    let Some(deck) = deck_pdf(path, tools, cancelled)? else {
        return crate::slides::embedded_thumbnail(path)
            .filter(|_| number == 1)
            .and_then(|bytes| image::load_from_memory(&bytes).ok())
            .map(|image| image.into_rgba8())
            .ok_or_else(|| format!("Install LibreOffice to make a thumbnail of slide {number}"));
    };
    let pdf = pdf_engine(pdf)?;
    let count = pdf.page_count(&deck.path)?;
    if number > count {
        return Err(format!(
            "Slide {number} does not exist; the deck has {count} slides"
        ));
    }
    pdf.render(&deck.path, number - 1, longest)
}

/// The source pixels a thumbnail of `path` is made from.
fn source_pixels(
    path: &Path,
    options: &ThumbnailOptions,
    pdf: Option<&dyn PdfPages>,
    tools: &ToolRegistry,
    cancelled: &dyn Fn() -> bool,
) -> Result<RgbaImage, String> {
    // Enough pixels that cropping never has to enlarge.
    let longest =
        (options.width.max(options.height).saturating_mul(2)).clamp(MIN_RENDER_PX, MAX_RENDER_PX);
    match MediaKind::of(path).ok_or("Unsupported format")? {
        MediaKind::Image => load_image(path, longest),
        MediaKind::Video => poster_frame(path, options.timestamp_ms, cancelled),
        MediaKind::Pdf => {
            let pdf = pdf_engine(pdf)?;
            let count = pdf.page_count(path)?;
            if options.page > count {
                return Err(format!(
                    "Page {} does not exist; the PDF has {count} pages",
                    options.page
                ));
            }
            pdf.render(path, options.page - 1, longest)
        }
        MediaKind::Presentation => slide_pixels(path, options.page, longest, pdf, tools, cancelled),
    }
}

/// Upright EXIF of an image source, its orientation already applied.
fn source_exif(path: &Path) -> Option<Vec<u8>> {
    let reader = image::ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?;
    let mut exif = reader.into_decoder().ok()?.exif_metadata().ok()??;
    let _ = image::metadata::Orientation::remove_from_exif_chunk(&mut exif);
    Some(exif)
}

fn encode(
    pixels: RgbaImage,
    format: ThumbFormat,
    quality: u8,
    exif: Option<Vec<u8>>,
) -> Result<Vec<u8>, String> {
    let (w, h) = pixels.dimensions();
    let mut bytes = Vec::new();
    let failed = |e: image::ImageError| format!("Could not write the image: {e}");
    match format {
        ThumbFormat::Png => {
            let mut encoder = image::codecs::png::PngEncoder::new(Cursor::new(&mut bytes));
            if let Some(exif) = exif {
                let _ = encoder.set_exif_metadata(exif);
            }
            encoder
                .write_image(pixels.as_raw(), w, h, image::ExtendedColorType::Rgba8)
                .map_err(failed)?;
        }
        ThumbFormat::Jpeg => {
            let flat =
                DynamicImage::ImageRgba8(crate::image_export::flatten(pixels, [255, 255, 255]))
                    .into_rgb8();
            let mut encoder =
                image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, quality);
            if let Some(exif) = exif {
                let _ = encoder.set_exif_metadata(exif);
            }
            encoder
                .write_image(flat.as_raw(), w, h, image::ExtendedColorType::Rgb8)
                .map_err(failed)?;
        }
        // Only the lossless encoder can carry metadata.
        ThumbFormat::WebP => match exif {
            Some(exif) => {
                let mut encoder = image::codecs::webp::WebPEncoder::new_lossless(&mut bytes);
                let _ = encoder.set_exif_metadata(exif);
                encoder
                    .write_image(pixels.as_raw(), w, h, image::ExtendedColorType::Rgba8)
                    .map_err(failed)?;
            }
            None => bytes = crate::raster_optimize::encode_webp(&pixels, false, quality)?,
        },
    }
    Ok(bytes)
}

/// The encoded thumbnail of one image, PDF, video or presentation.
pub fn render_thumbnail(
    path: &Path,
    options: &ThumbnailOptions,
    pdf: Option<&dyn PdfPages>,
    tools: &ToolRegistry,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<u8>, String> {
    if exceeds_pixel_cap(options.width.into(), options.height.into()) {
        return Err(TOO_LARGE.into());
    }
    check_cancel(cancelled)?;
    let pixels = source_pixels(path, options, pdf, tools, cancelled)?;
    let fitted = apply_fit(pixels, (options.width, options.height), options.fit)?;
    let exif = (!options.strip_metadata && MediaKind::of(path) == Some(MediaKind::Image))
        .then(|| source_exif(path))
        .flatten();
    check_cancel(cancelled)?;
    encode(fitted, options.format, options.quality, exif)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Truncation {
    MaxTiles,
    PixelCap,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SheetLayout {
    pub columns: u32,
    pub rows: u32,
    /// Tiles drawn.
    pub tiles: u32,
    /// Tiles there were to draw.
    pub requested: u32,
    pub width: u32,
    pub height: u32,
    pub cell: (u32, u32),
    pub padding: u32,
    pub truncated: Option<Truncation>,
}

impl SheetLayout {
    /// Top-left corner of tile `index`.
    pub fn origin(&self, index: u32) -> (u32, u32) {
        (
            self.padding + index % self.columns * (self.cell.0 + self.padding),
            self.padding + index / self.columns * (self.cell.1 + self.padding),
        )
    }

    pub fn notice(&self) -> Option<String> {
        let limit = match self.truncated? {
            Truncation::MaxTiles => format!("{} tiles", self.tiles),
            Truncation::PixelCap => "50 megapixels".to_owned(),
        };
        Some(format!(
            "Showing {} of {}: limited to {limit}",
            self.tiles, self.requested
        ))
    }
}

fn caption_height(options: &ContactSheetOptions) -> u32 {
    if options.labels {
        (options.tile_height / 9).clamp(14, 36)
    } else {
        0
    }
}

/// Grid geometry for `requested` tiles, dropping whole rows to stay within
/// 50 megapixels.
pub fn plan_sheet(requested: u32, options: &ContactSheetOptions) -> Result<SheetLayout, String> {
    if requested == 0 {
        return Err("There is nothing to put on the sheet".into());
    }
    let mut tiles = requested.min(options.max_tiles.max(1));
    let mut truncated = (tiles < requested).then_some(Truncation::MaxTiles);
    let columns = options.columns.clamp(1, tiles);
    let cell = (
        options.tile_width.max(1),
        options.tile_height.max(1) + caption_height(options),
    );
    let pad = u64::from(options.padding);
    let span = |cells: u32, side: u32| u64::from(cells) * (u64::from(side) + pad) + pad;
    let width = span(columns, cell.0);
    let fitting = (MAX_INPUT_PIXELS / width.max(1)).saturating_sub(pad) / (u64::from(cell.1) + pad);
    let mut rows = tiles.div_ceil(columns);
    if u64::from(rows) > fitting {
        rows = u32::try_from(fitting).unwrap_or(0);
        if rows == 0 {
            return Err(TOO_LARGE.into());
        }
        tiles = rows * columns;
        truncated = Some(Truncation::PixelCap);
    }
    Ok(SheetLayout {
        columns,
        rows,
        tiles,
        requested,
        width: width as u32,
        height: span(rows, cell.1) as u32,
        cell,
        padding: options.padding,
        truncated,
    })
}

/// `text` centred in a `width`×`height` strip. Silently blank where no system
/// font can draw it.
fn caption(text: &str, width: u32, height: u32, ink: [u8; 3]) -> RgbaImage {
    let mut strip = RgbaImage::new(width, height);
    let text: String = text
        .chars()
        .take(crate::watermark::MAX_TEXT_CHARS)
        .collect();
    let spec = crate::watermark::WatermarkSpec {
        mark: crate::watermark::Mark::Text {
            content: text,
            font_size: Some(height * 3 / 4),
            color: ink,
        },
        placement: crate::watermark::Placement::Anchor(crate::watermark::Anchor::Center),
        opacity: 1.0,
        rotation_deg: 0.0,
        margin_px: Some(0),
    };
    let _ = crate::watermark::apply(&mut strip, &spec);
    strip
}

/// Draw `tiles` (pixels already no larger than a tile, optional caption) in
/// reading order.
pub fn compose(
    layout: &SheetLayout,
    options: &ContactSheetOptions,
    tiles: &[(RgbaImage, Option<String>)],
) -> Result<RgbaImage, String> {
    if exceeds_pixel_cap(layout.width.into(), layout.height.into()) {
        return Err(TOO_LARGE.into());
    }
    let mut sheet =
        RgbaImage::from_pixel(layout.width, layout.height, Rgba(options.background.rgba()));
    let (tile_w, tile_h) = (options.tile_width.max(1), options.tile_height.max(1));
    for (index, (pixels, label)) in tiles.iter().take(layout.tiles as usize).enumerate() {
        let (x, y) = layout.origin(index as u32);
        let dx = tile_w.saturating_sub(pixels.width()) / 2;
        let dy = tile_h.saturating_sub(pixels.height()) / 2;
        imageops::overlay(&mut sheet, pixels, (x + dx).into(), (y + dy).into());
        if let Some(label) = label.as_deref().filter(|_| options.labels) {
            let strip = caption(
                label,
                tile_w,
                caption_height(options),
                options.background.ink(),
            );
            imageops::overlay(&mut sheet, &strip, x.into(), (y + tile_h).into());
        }
    }
    Ok(sheet)
}

enum Tile {
    Still(PathBuf),
    Page(PathBuf, u32),
    Frame(PathBuf, u64),
}

impl Tile {
    fn source(&self) -> &Path {
        match self {
            Self::Still(path) | Self::Page(path, _) | Self::Frame(path, _) => path,
        }
    }
}

/// One tile per file; a lone PDF gives its pages, a lone deck its slides and
/// a lone video its frames. A deck's pages live as long as the returned PDF.
fn tiles_for(
    paths: &[PathBuf],
    options: &ContactSheetOptions,
    pdf: Option<&dyn PdfPages>,
    tools: &ToolRegistry,
    cancelled: &dyn Fn() -> bool,
) -> Result<(Vec<(Tile, String)>, Option<DeckPdf>), String> {
    let name = |path: &Path| {
        path.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    };
    let pages = |document: &Path, label: &str| -> Result<Vec<(Tile, String)>, String> {
        let count = pdf_engine(pdf)?.page_count(document)?;
        Ok((0..count)
            .map(|page| {
                (
                    Tile::Page(document.to_path_buf(), page),
                    format!("{label} {}", page + 1),
                )
            })
            .collect())
    };
    if let [only] = paths {
        match MediaKind::of(only) {
            Some(MediaKind::Pdf) => return Ok((pages(only, "Page")?, None)),
            Some(MediaKind::Presentation) => {
                let deck = deck_pdf(only, tools, cancelled)?
                    .ok_or("Install LibreOffice to make a contact sheet of a presentation")?;
                return Ok((pages(&deck.path, "Slide")?, Some(deck)));
            }
            Some(MediaKind::Video) => {
                let duration = crate::video_convert::duration_ms(only)
                    .ok_or("The video's length is unknown")?;
                let frames = sample_times(duration, options.frames)
                    .into_iter()
                    .map(|at| (Tile::Frame(only.clone(), at), timestamp_label(at)))
                    .collect();
                return Ok((frames, None));
            }
            _ => {}
        }
    }
    let stills = paths
        .iter()
        .map(|path| (Tile::Still(path.clone()), name(path)))
        .collect();
    Ok((stills, None))
}

pub struct Sheet {
    pub bytes: Vec<u8>,
    pub layout: SheetLayout,
    /// Files left off the grid, with why.
    pub failed: Vec<(PathBuf, String)>,
}

impl Sheet {
    pub fn message(&self) -> String {
        let mut parts = vec![format!(
            "{} × {} contact sheet",
            self.layout.columns, self.layout.rows
        )];
        parts.extend(self.layout.notice());
        match self.failed.len() {
            0 => {}
            1 => parts.push(format!("1 file could not be read ({})", self.failed[0].1)),
            n => parts.push(format!("{n} files could not be read")),
        }
        parts.join(". ")
    }
}

/// Decode, shrink and lay out every tile. Unreadable ones are reported and
/// their slot closed up.
pub fn build_sheet(
    paths: &[PathBuf],
    options: &ContactSheetOptions,
    pdf: Option<&dyn PdfPages>,
    tools: &ToolRegistry,
    cancelled: &dyn Fn() -> bool,
) -> Result<Sheet, String> {
    let (sources, _deck) = tiles_for(paths, options, pdf, tools, cancelled)?;
    let requested = u32::try_from(sources.len()).unwrap_or(u32::MAX);
    let planned = plan_sheet(requested, options)?;
    let size = (options.tile_width.max(1), options.tile_height.max(1));
    let longest = (size.0.max(size.1).saturating_mul(2)).clamp(MIN_RENDER_PX, MAX_RENDER_PX);
    let mut tiles = Vec::new();
    let mut failed = Vec::new();
    for (tile, label) in sources.iter().take(planned.tiles as usize) {
        check_cancel(cancelled)?;
        let pixels = match tile {
            Tile::Still(path) => match MediaKind::of(path) {
                Some(MediaKind::Image) => load_image(path, longest),
                Some(MediaKind::Video) => poster_frame(path, None, cancelled),
                Some(MediaKind::Pdf) => pdf_engine(pdf).and_then(|p| p.render(path, 0, longest)),
                Some(MediaKind::Presentation) => {
                    slide_pixels(path, 1, longest, pdf, tools, cancelled)
                }
                None => Err("Unsupported format".into()),
            },
            Tile::Page(path, page) => pdf_engine(pdf).and_then(|p| p.render(path, *page, longest)),
            Tile::Frame(path, at) => video_frame(path, *at, cancelled),
        };
        match pixels.and_then(|p| apply_fit(p, size, FitMode::Max)) {
            Ok(pixels) => tiles.push((pixels, Some(label.clone()))),
            Err(reason) => failed.push((tile.source().to_path_buf(), reason)),
        }
    }
    check_cancel(cancelled)?;
    if tiles.is_empty() {
        return Err(failed
            .pop()
            .map_or_else(|| "Nothing could be read".into(), |(_, why)| why));
    }
    // Close up the slots of unreadable files, keeping the truncation notice.
    let mut layout = plan_sheet(tiles.len() as u32, options)?;
    layout.requested = requested;
    layout.truncated = planned.truncated;
    let pixels = compose(&layout, options, &tiles)?;
    Ok(Sheet {
        bytes: encode(pixels, options.format, options.quality, None)?,
        layout,
        failed,
    })
}

fn publish(
    ctx: &crate::jobs::JobContext,
    wanted: &Path,
    bytes: Vec<u8>,
) -> Result<PathBuf, String> {
    let stage = JobStage::beside(wanted).map_err(|e| e.to_string())?;
    let name = wanted.file_name().ok_or("Missing file name")?;
    let staged = stage.file(&name.to_string_lossy());
    std::fs::write(&staged, bytes).map_err(|e| e.to_string())?;
    ctx.publish(&staged, wanted, Collision::NumberFrom(1))
}

fn class_for(paths: &[PathBuf]) -> ConcurrencyClass {
    if paths.iter().any(|p| {
        matches!(
            MediaKind::of(p),
            Some(MediaKind::Video | MediaKind::Pdf | MediaKind::Presentation)
        )
    }) {
        ConcurrencyClass::HeavyExclusive
    } else {
        ConcurrencyClass::CpuBounded
    }
}

/// The form's operation as one managed job writing beside the sources: a
/// thumbnail per file, or one sheet for all of them.
pub fn job(
    operation: OperationKind,
    target: FormatId,
    paths: Vec<PathBuf>,
    values: OptionValues,
    suffix: Option<String>,
    tools: &'static ToolRegistry,
) -> Option<Job> {
    let first = paths.first()?.clone();
    let class = class_for(&paths);
    let wanted = move |source: &Path| {
        let wanted = crate::convert::wanted_output_path(source, operation, target);
        match &suffix {
            Some(suffix) => crate::convert::suffixed_path(&wanted, suffix),
            None => wanted,
        }
    };
    if operation == OperationKind::ContactSheet {
        let options = ContactSheetOptions::from_values(target, &values);
        return Some(Job::new(
            JobKind::Convert,
            class,
            "Create Contact Sheet",
            vec![first],
            move |ctx, source| {
                let sheet = build_sheet(&paths, &options, registered_pdf_pages(), tools, &|| {
                    ctx.is_cancelled()
                })?;
                publish(ctx, &wanted(source), sheet.bytes.clone())?;
                ctx.completion_message(sheet.message());
                Ok(())
            },
        ));
    }
    let options = ThumbnailOptions::from_values(target, &values);
    Some(Job::new(
        JobKind::Convert,
        class,
        "Generate Thumbnail",
        paths,
        move |ctx, source| {
            if MediaKind::of(source).is_none() {
                ctx.skip("Unsupported format");
                return Ok(());
            }
            let bytes = render_thumbnail(source, &options, registered_pdf_pages(), tools, &|| {
                ctx.is_cancelled()
            })?;
            publish(ctx, &wanted(source), bytes).map(drop)
        },
    ))
}
