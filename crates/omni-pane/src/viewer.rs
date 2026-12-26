use super::{Command, name};
use crate::tab_capabilities::{Activity, TabCapabilities, TabEdits, ViewerVerbs, ZoomGesture};
use crate::text_input::{DEFAULT_INDENT, SetText as _, editor_state, fit_tabs};
use crate::viewer_commands::ImageViewCommand;
use gpui::Role;
use gpui_component::live_region::LiveRegion;
use omni_core::cad::Drawing;
use omni_core::tab_footer::{TabFooterInfo, TabSummary};
use std::collections::BTreeSet;

use crate::tab_view::InspectorPreview;

use crate::file_watch::Stamp;
use exif::{In, Reader as ExifReader, Tag};
use futures::FutureExt;
use gpui::{
    AnyImageCache, App, AppContext as _, Asset, AssetLogger, Bounds, Context, Entity, FocusHandle,
    Focusable, ImageAssetLoader, ImageCache, ImageCacheError, ImageCacheProvider, KeyDownEvent,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, Pixels, Point, Render,
    RenderImage, ScrollDelta, ScrollEvent, Subscription, Task, Window, canvas, div, hash,
    image_cache, img, prelude::*, px,
};
use gpui_component::{
    ActiveTheme,
    input::{EditorState, InputEvent},
    menu::{ContextMenuExt, PopupMenu},
};
#[cfg(test)]
use image::ImageFormat;
use image::{DynamicImage, Frame, ImageReader, Rgba, RgbaImage, imageops};
use omni_core::{
    Id, MediaState, Resource, ZoomState,
    image_edit::{
        DEFAULT_IMAGE_DPI, ImageBackdrop, ImageEditOp, ImageEdits, SavePlan, png_file_is_animated,
        save_plan,
    },
    image_export::{ExportFormat, ExportSettings},
    image_metadata,
    image_reps::{
        self as image_reps_model, ImageRepSlot, ImageRepresentation, MAX_IMAGE_REPRESENTATIONS,
    },
    image_view::{FolderStep, Transport},
    media_transforms::{
        NativeImageInfo, decode_native_image, decode_native_image_auxiliary,
        decode_native_image_frame, frame_representations, probe_native_image_info,
        write_svg_copy_exclusive,
    },
    viewer::{
        AnimationMetadata, MAX_SVG_INSPECT_BYTES, SvgInfo, detect_image_format,
        inspect_image_animation, inspect_svg, is_imageio_decode_format,
        plan_svg_zoom_raster_target,
    },
};
use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    fs::{self, File},
    io::{BufReader, Cursor},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

pub(crate) mod adjust;
mod crop;
pub(crate) mod export;
mod loupe;
pub(crate) mod markup;
mod metadata;
mod orientation;
pub(crate) mod profile;
mod rail;
mod resize;
mod selection;
pub(crate) mod vision;

const CHECKER_PX: f32 = 10.0;

/// Fill `bounds` with a checkerboard, painting only the squares inside the
/// content mask so a deeply zoomed image costs no more than the viewport.
fn paint_checkerboard(
    bounds: Bounds<Pixels>,
    light: gpui::Rgba,
    dark: gpui::Rgba,
    window: &mut Window,
) {
    let visible = bounds.intersect(&window.content_mask().bounds);
    if visible.size.width <= px(0.) || visible.size.height <= px(0.) {
        return;
    }
    window.paint_quad(gpui::fill(visible, light));
    let square = px(CHECKER_PX);
    let cell = |offset: Pixels| (f32::from(offset) / CHECKER_PX).floor() as i32;
    let columns = cell(visible.left() - bounds.left())..=cell(visible.right() - bounds.left());
    for row in cell(visible.top() - bounds.top())..=cell(visible.bottom() - bounds.top()) {
        for column in columns.clone() {
            if (row + column) % 2 == 0 {
                continue;
            }
            let origin = gpui::point(
                bounds.left() + square * column as f32,
                bounds.top() + square * row as f32,
            );
            let quad = Bounds::new(origin, gpui::size(square, square)).intersect(&visible);
            if quad.size.width > px(0.) && quad.size.height > px(0.) {
                window.paint_quad(gpui::fill(quad, dark));
            }
        }
    }
}

/// The saved Show Hidden Files preference the Explorer listing follows.
fn show_hidden_files(cx: &App) -> bool {
    cx.try_global::<crate::Preferences>()
        .is_some_and(|preferences| preferences.0.show_hidden_files)
}

const LARGE_IMAGE_LIMIT: u32 = 8192;
const MAX_TAB_CACHE_ENTRIES: usize = 1;
const PAN_STEP_PX: f64 = 40.0;
const MAX_SVG_SPLIT_BYTES: u64 = 2 * 1024 * 1024;

type LoadedImage = Result<Arc<RenderImage>, ImageCacheError>;

enum CachedImage {
    Loading(futures::future::Shared<Task<LoadedImage>>),
    Loaded(LoadedImage),
}

impl CachedImage {
    fn get(&mut self) -> Option<LoadedImage> {
        if let Self::Loading(task) = self {
            *self = Self::Loaded(task.now_or_never()?);
        }
        match self {
            Self::Loading(_) => None,
            Self::Loaded(result) => Some(result.clone()),
        }
    }
}

/// Per-tab bounded GPUI `ImageCache` so decoded textures are capped per tab and
/// evicted from all windows as soon as the tab closes or reloads.
pub struct BoundedTabImageCache {
    entries: HashMap<u64, CachedImage>,
    order: VecDeque<u64>,
    orientation: u8,
}

impl BoundedTabImageCache {
    fn new(cx: &mut App) -> Entity<Self> {
        let entity = cx.new(|_| Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            orientation: 1,
        });
        cx.observe_release(&entity, |cache, cx| {
            for (_, mut item) in std::mem::take(&mut cache.entries) {
                if let Some(Ok(image)) = item.get() {
                    cx.drop_image(image, None);
                }
            }
            cache.order.clear();
        })
        .detach();
        entity
    }

    fn set_orientation(&mut self, orientation: u8) {
        self.orientation = orientation;
    }

    fn clear(&mut self, mut window: Option<&mut Window>, cx: &mut App) {
        for (_, mut item) in std::mem::take(&mut self.entries) {
            if let Some(Ok(image)) = item.get() {
                cx.drop_image(image, window.as_deref_mut());
            }
        }
        self.order.clear();
    }

    fn poll_loaded(&mut self) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        let &key = self.order.back()?;
        self.entries.get_mut(&key)?.get()
    }
}

impl ImageCache for BoundedTabImageCache {
    fn load(
        &mut self,
        source: &gpui::Resource,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        let key = hash(source);
        if let Some(item) = self.entries.get_mut(&key) {
            return item.get();
        }

        while self.order.len() >= MAX_TAB_CACHE_ENTRIES {
            if let Some(oldest) = self.order.pop_front()
                && let Some(mut item) = self.entries.remove(&oldest)
                && let Some(Ok(image)) = item.get()
            {
                cx.drop_image(image, Some(window));
            }
        }

        let orientation = self.orientation;
        let task = if let gpui::Resource::Path(path) = source
            && (!matches!(detect_image_format(path.as_ref()), Some("SVG" | "GIF"))
                || orientation > 1)
        {
            let path = PathBuf::from(path.as_ref());
            cx.background_executor()
                .spawn(async move { load_oriented_render_image(&path, orientation) })
                .shared()
        } else {
            let fut = AssetLogger::<ImageAssetLoader>::load(source.clone(), cx);
            cx.background_executor().spawn(fut).shared()
        };

        self.entries.insert(key, CachedImage::Loading(task.clone()));
        self.order.push_back(key);

        let view = window.current_view();
        window
            .spawn(cx, async move |cx| {
                _ = task.await;
                cx.on_next_frame(move |_, cx| {
                    cx.notify(view);
                });
            })
            .detach();

        None
    }
}

#[derive(Clone)]
struct TabImageCacheProvider(Entity<BoundedTabImageCache>);

impl ImageCacheProvider for TabImageCacheProvider {
    fn provide(&mut self, _window: &mut Window, _cx: &mut App) -> AnyImageCache {
        self.0.clone().into()
    }
}

#[derive(Clone, Default)]
struct ExifMetadata {
    orientation: u8,
    rows: Vec<(String, String)>,
    /// The strippable-metadata readout.
    report: Vec<(String, String)>,
    /// Structured groups, coordinates and keywords (#463).
    insight: omni_core::metadata_groups::ImageInsight,
}

struct ProbeOutcome {
    stamp: Stamp,
    file_size: u64,
    format: String,
    exif: ExifMetadata,
    animation: Option<AnimationMetadata>,
    native_info: Option<NativeImageInfo>,
    /// Embedded sub-representations (#434): icon sizes in ICNS/ICO
    /// containers and auxiliary members of HEIC/AVIF photos. Empty for
    /// single-representation images so no switcher chrome renders.
    representations: Vec<ImageRepresentation>,
    svg_info: Option<SvgInfo>,
    svg_text: Option<String>,
    /// Whether a static raster source carries alpha; animated containers
    /// answer through their own metadata.
    raster_alpha: bool,
    /// The file's embedded ICC profile (#451): the parsed description name
    /// and raw bytes, read on the probe thread for the PNG/JPEG containers
    /// whose `image`-crate decode path needs the bytes extracted by hand.
    embedded_profile: Option<(String, Vec<u8>)>,
    result: Result<ProbedImage, String>,
}

enum ProbedImage {
    Standard {
        dimensions: Option<(u32, u32)>,
    },
    Large {
        dimensions: (u32, u32),
        target: (u32, u32),
        image: Arc<RenderImage>,
    },
    NativeDecoded {
        dimensions: (u32, u32),
        is_large: bool,
        target: (u32, u32),
        image: Arc<RenderImage>,
    },
    /// Every playable frame of an animated source, within the byte budget.
    Animation {
        dimensions: (u32, u32),
        frames: Arc<RenderImage>,
        truncated: bool,
    },
    /// Fully rasterized SVG (or a DXF drawing rendered through the same
    /// path): logical dimensions, planned raster target, and the rendered
    /// image produced off the main thread (#377).
    Svg {
        dimensions: (u32, u32),
        target: (u32, u32),
        capped: bool,
        image: Arc<RenderImage>,
        /// The parsed DXF behind a drawing tab (#646).
        drawing: Option<(Arc<Drawing>, String)>,
    },
}

fn exif_orientation_label(orientation: u8) -> Option<&'static str> {
    match orientation {
        2 => Some("Flipped Horizontal (EXIF 2)"),
        3 => Some("Rotated 180° (EXIF 3)"),
        4 => Some("Flipped Vertical (EXIF 4)"),
        5 => Some("Transposed (EXIF 5)"),
        6 => Some("Rotated 90° CW (EXIF 6)"),
        7 => Some("Transverse (EXIF 7)"),
        8 => Some("Rotated 90° CCW (EXIF 8)"),
        _ => None,
    }
}

fn apply_exif_orientation_rgba(rgba: RgbaImage, orientation: u8) -> RgbaImage {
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

fn apply_exif_orientation(image: DynamicImage, orientation: u8) -> RgbaImage {
    apply_exif_orientation_rgba(image.into_rgba8(), orientation)
}

pub(crate) fn rgba_to_bgra_frame(mut rgba: RgbaImage, delay: Option<image::Delay>) -> Frame {
    for pixel in rgba.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    match delay {
        Some(delay) => Frame::from_parts(rgba, 0, 0, delay),
        None => Frame::new(rgba),
    }
}

/// Converts a decoded RGBA buffer into a GPUI render image; the pixel swap and
/// frame construction happen off the main thread (callers spawn this on the
/// background executor before handing the result to `img()`).
pub(crate) fn rgba_to_render_image(rgba: RgbaImage) -> Arc<RenderImage> {
    Arc::new(RenderImage::new([rgba_to_bgra_frame(rgba, None)]))
}

/// Wraps a buffer that is already in GPUI's BGRA byte order as a render
/// image, without a second swap pass (the SVG raster converts premultiplied
/// RGBA and swaps channels in one fused pass).
pub(crate) fn bgra_to_render_image(bgra: RgbaImage) -> Arc<RenderImage> {
    Arc::new(RenderImage::new([Frame::new(bgra)]))
}

/// Encode oriented pixels back into the source's own format, for the image
/// edit session's in-place save (#447). JPEG flattens alpha onto white and
/// re-encodes at the shared [`omni_core::media_transforms::COMPRESS_QUALITY`]
/// quality; the other writable formats carry alpha through as-is. The
/// decode-only formats never reach here — [`omni_core::image_edit::save_plan`]
/// refuses them first.
fn encode_image_bytes(
    rgba: RgbaImage,
    format: &str,
) -> Result<Vec<u8>, crate::save_flow::SaveFailure> {
    let failed =
        |error: image::ImageError| crate::save_flow::SaveFailure::failed(error.to_string());
    let quality = omni_core::media_transforms::COMPRESS_QUALITY;
    let mut out = Cursor::new(Vec::new());
    match format {
        "JPEG" => {
            let (width, height) = rgba.dimensions();
            let mut flat = image::RgbaImage::from_pixel(width, height, Rgba([255, 255, 255, 255]));
            imageops::overlay(&mut flat, &rgba, 0, 0);
            let rgb = image::DynamicImage::ImageRgba8(flat).to_rgb8();
            let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality);
            encoder
                .encode_image(&image::DynamicImage::ImageRgb8(rgb))
                .map_err(failed)?;
        }
        "PNG" => image::DynamicImage::ImageRgba8(rgba)
            .write_to(&mut out, image::ImageFormat::Png)
            .map_err(failed)?,
        "WebP" => image::DynamicImage::ImageRgba8(rgba)
            .write_to(&mut out, image::ImageFormat::WebP)
            .map_err(failed)?,
        "BMP" => image::DynamicImage::ImageRgba8(rgba)
            .write_to(&mut out, image::ImageFormat::Bmp)
            .map_err(failed)?,
        "TIFF" => image::DynamicImage::ImageRgba8(rgba)
            .write_to(&mut out, image::ImageFormat::Tiff)
            .map_err(failed)?,
        other => {
            return Err(crate::save_flow::SaveFailure::failed(format!(
                "No in-place encoder for {other}"
            )));
        }
    }
    Ok(out.into_inner())
}

/// Rewrite encoded `bytes` so they carry `dpi` as their resolution, for the
/// formats that can hold one (#448). Other formats pass through unchanged —
/// the sheet refuses a resolution-only commit for them up front.
fn inject_resolution(bytes: Vec<u8>, format: &str, dpi: u32) -> Result<Vec<u8>, String> {
    let inject = |bytes: &[u8]| -> Option<Vec<u8>> {
        match format {
            "PNG" => omni_core::image_edit::png_set_dpi(bytes, dpi),
            "JPEG" => omni_core::image_edit::jpeg_set_dpi(bytes, dpi),
            _ => Some(bytes.to_vec()),
        }
    };
    inject(&bytes)
        .ok_or_else(|| format!("Could not write a {dpi} dpi resolution into the {format} bytes"))
}

/// Embed the session's ColorSync profile into encoded image bytes (#451),
/// for the formats that can carry one. The save's pixels were decoded
/// through the sRGB working space, so the tagging rules are:
/// - a session Assign/Convert tag wins — it is what the user chose and
///   what the canvas previewed;
/// - otherwise, when the file carried an embedded profile, the normalized
///   pixels are tagged sRGB honestly (the original tag described values
///   that no longer exist; re-embedding it would lie).
pub(crate) fn inject_color_profile(
    bytes: Vec<u8>,
    format: &str,
    edits: &omni_core::image_edit::ImageEdits,
    embedded: Option<&(String, Vec<u8>)>,
) -> Vec<u8> {
    if omni_core::image_edit::profile_embeddable(format) {
        if let Some((name, data)) = edits.session_profile() {
            let tagged = match format {
                "PNG" => omni_core::image_color::png_set_icc_profile(&bytes, name, data),
                "JPEG" => omni_core::image_color::jpeg_set_icc_profile(&bytes, data),
                _ => None,
            };
            if let Some(tagged) = tagged {
                return tagged;
            }
            // The encoder's bytes should always accept a chunk injection;
            // falling through keeps the save alive with an untagged file.
        } else if embedded.is_some()
            && let Some(srgb) = omni_core::image_colorsync::srgb_icc_data()
        {
            let tagged = match format {
                "PNG" => omni_core::image_color::png_set_icc_profile(&bytes, "sRGB", &srgb),
                "JPEG" => omni_core::image_color::jpeg_set_icc_profile(&bytes, &srgb),
                _ => None,
            };
            if let Some(tagged) = tagged {
                return tagged;
            }
        }
    }
    bytes
}

/// Encode edited pixels in `format` with `source`'s metadata, session DPI
/// override, ICC color profile tag, and pending keyword edits. Shared by `save_edits` and
/// `save_copy` so both paths preserve identical metadata.
fn encode_edited_bytes(
    source: &Path,
    edited: RgbaImage,
    format: &str,
    edits: &ImageEdits,
    embedded: Option<&(String, Vec<u8>)>,
    words: &[String],
    words_changed: bool,
) -> Result<Vec<u8>, crate::save_flow::SaveFailure> {
    let bytes = encode_image_bytes(edited, format)?;
    let original = fs::read(source).map_err(crate::save_flow::SaveFailure::io)?;
    let bytes = omni_core::image_carry::carry_metadata(&original, bytes, edits.dpi_override());
    let bytes = match edits.dpi_override() {
        // A resolution-only edit rides along in the bytes when
        // the format can carry it; otherwise the pixels already
        // tell the whole story.
        Some(dpi) if omni_core::image_edit::resolution_writable(format) => {
            inject_resolution(bytes, format, dpi).map_err(crate::save_flow::SaveFailure::failed)?
        }
        _ => bytes,
    };
    let bytes = inject_color_profile(bytes, format, edits, embedded);
    metadata::with_keywords(bytes, words, words_changed)
}

fn load_oriented_render_image(
    path: &Path,
    orientation: u8,
) -> Result<Arc<RenderImage>, ImageCacheError> {
    let bytes = fs::read(path)?;
    let decoded = ImageReader::new(Cursor::new(&bytes))
        .with_guessed_format()
        .map_err(|err| ImageCacheError::Io(Arc::new(err)))?
        .decode()?;
    let oriented = apply_exif_orientation(decoded, orientation);
    // #451: an embedded ICC profile color-matches the pixels into the sRGB
    // working space before display, so wide-gamut sources render like
    // macOS Preview instead of assuming sRGB.
    let normalized = omni_core::image_color::normalize_bytes_to_srgb(&bytes, oriented);
    Ok(rgba_to_render_image(normalized))
}

fn load_downscaled_render_image(
    path: &Path,
    orientation: u8,
    target_w: u32,
    target_h: u32,
) -> Result<Arc<RenderImage>, String> {
    let decoded = ImageReader::open(path)
        .map_err(|e| crate::file_watch::short_error(&e.to_string(), "Unable to decode image"))?
        .with_guessed_format()
        .map_err(|e| crate::file_watch::short_error(&e.to_string(), "Unable to decode image"))?
        .decode()
        .map_err(|e| crate::file_watch::short_error(&e.to_string(), "Unable to decode image"))?;
    let (tw, th) = if orientation >= 5 {
        (target_h.max(1), target_w.max(1))
    } else {
        (target_w.max(1), target_h.max(1))
    };
    let scaled = decoded.thumbnail(tw, th);
    let oriented = apply_exif_orientation(scaled, orientation);
    // #451: color-managed display normalization, same as the standard
    // path (oversized sources decode here).
    let normalized = match fs::read(path) {
        Ok(bytes) => omni_core::image_color::normalize_bytes_to_srgb(&bytes, oriented),
        Err(_) => oriented,
    };
    Ok(rgba_to_render_image(normalized))
}

fn read_exif(path: &Path) -> ExifMetadata {
    let Ok(file) = File::open(path) else {
        return ExifMetadata {
            orientation: 1,
            rows: Vec::new(),
            report: Vec::new(),
            insight: Default::default(),
        };
    };
    let mut reader = BufReader::new(file);
    let Ok(exif) = ExifReader::new().read_from_container(&mut reader) else {
        return ExifMetadata {
            orientation: 1,
            rows: Vec::new(),
            report: Vec::new(),
            insight: Default::default(),
        };
    };
    let orientation = exif
        .get_field(Tag::Orientation, In::PRIMARY)
        .and_then(|f| f.value.get_uint(0))
        .filter(|&v| (1..=8).contains(&v))
        .map(|v| v as u8)
        .unwrap_or(1);

    let clean = |tag: Tag, with_unit: bool| -> Option<String> {
        let field = exif.get_field(tag, In::PRIMARY)?;
        let raw = if with_unit {
            field.display_value().with_unit(&exif).to_string()
        } else {
            field.display_value().to_string()
        };
        let trimmed = raw.trim().trim_matches('"').trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    };

    let mut rows = Vec::new();
    let make = clean(Tag::Make, false);
    let model = clean(Tag::Model, false);
    if let Some(camera) = match (make, model) {
        (Some(make), Some(model)) => {
            if model
                .to_ascii_lowercase()
                .starts_with(&make.to_ascii_lowercase())
            {
                Some(model)
            } else {
                Some(format!("{make} {model}"))
            }
        }
        (None, Some(model)) => Some(model),
        (Some(make), None) => Some(make),
        (None, None) => None,
    } {
        rows.push(("Camera".into(), camera));
    }
    if let Some(iso) = clean(Tag::PhotographicSensitivity, false) {
        rows.push(("ISO".into(), iso));
    }
    if let Some(exposure) = clean(Tag::ExposureTime, true) {
        rows.push(("Exposure".into(), exposure));
    }
    if let Some(f_num) = clean(Tag::FNumber, true) {
        rows.push(("F-Number".into(), f_num));
    }
    if let Some(focal) = clean(Tag::FocalLength, true) {
        rows.push(("Focal Length".into(), focal));
    }
    if let Some(taken) =
        clean(Tag::DateTimeOriginal, false).or_else(|| clean(Tag::DateTimeDigitized, false))
    {
        rows.push(("Date Taken".into(), taken));
    }

    ExifMetadata {
        orientation,
        rows,
        report: Vec::new(),
        insight: Default::default(),
    }
}

pub(crate) fn px_f64(value: Pixels) -> f64 {
    f32::from(value) as f64
}

pub(crate) const DOC_ZOOM_MIN: f64 = 0.5;
pub(crate) const DOC_ZOOM_MAX: f64 = 3.0;

/// GPUI-free modifier decision: ⌘/Ctrl, ⌥ (alt), or platform zoom pinch
/// modifiers all request zoom; anything else is a plain scroll (pan).
pub(crate) fn wheel_zoom_requested(platform: bool, control: bool, alt: bool) -> bool {
    platform || control || alt
}

pub(crate) fn scroll_zoom_factor(event: &ScrollEvent) -> Option<f64> {
    if !wheel_zoom_requested(
        event.modifiers.platform,
        event.modifiers.control,
        event.modifiers.alt,
    ) {
        return None;
    }
    match event.delta {
        ScrollDelta::Lines(lines) => {
            omni_core::viewer::zoom_factor_from_scroll(true, lines.y as f64)
        }
        ScrollDelta::Pixels(pixels) => {
            omni_core::viewer::zoom_factor_from_scroll(false, px_f64(pixels.y))
        }
    }
}

pub(crate) fn doc_zoom_scale(zoom: &omni_core::ZoomState) -> f64 {
    zoom.scale.unwrap_or(1.0).clamp(DOC_ZOOM_MIN, DOC_ZOOM_MAX)
}

pub(crate) fn step_doc_zoom(zoom: &mut omni_core::ZoomState, zoom_in: bool) {
    let current = doc_zoom_scale(zoom);
    if zoom_in {
        zoom.zoom_in(current);
    } else {
        zoom.zoom_out(current);
    }
    zoom.set_scale(doc_zoom_scale(zoom));
}

/// Continuous pinch zoom for Spreadsheet/Word tabs (issue #217): multiply the
/// current effective scale by `factor`, clamped to `DOC_ZOOM_MIN..=DOC_ZOOM_MAX`.
/// Non-finite, non-positive, or negligible factors (|factor − 1| < 1e-4) are
/// malformed deltas and return `false` without touching `zoom`.
pub(crate) fn apply_doc_pinch_zoom(zoom: &mut omni_core::ZoomState, factor: f64) -> bool {
    if !factor.is_finite() || factor <= 0.0 || (factor - 1.0).abs() < 1e-4 {
        return false;
    }
    let next = (doc_zoom_scale(zoom) * factor).clamp(DOC_ZOOM_MIN, DOC_ZOOM_MAX);
    zoom.set_scale(next);
    true
}

pub(crate) fn apply_doc_scroll_zoom(zoom: &mut omni_core::ZoomState, event: &ScrollEvent) -> bool {
    let Some(factor) = scroll_zoom_factor(event) else {
        return false;
    };
    let next = (doc_zoom_scale(zoom) * factor).clamp(DOC_ZOOM_MIN, DOC_ZOOM_MAX);
    zoom.set_scale(next);
    true
}

fn downscale_target_for_bounds(bounds: Bounds<Pixels>) -> (u32, u32) {
    let w = (f32::from(bounds.size.width) * 2.0).round() as i32;
    let h = (f32::from(bounds.size.height) * 2.0).round() as i32;
    let tw = if w > 64 { w as u32 } else { 2048 };
    let th = if h > 64 { h as u32 } else { 2048 };
    (tw.min(LARGE_IMAGE_LIMIT), th.min(LARGE_IMAGE_LIMIT))
}

/// Header parse cap for the pure ICNS/ICO representation fallback: icon
/// containers beyond this size skip enumeration instead of reading the
/// whole file (the platform seam handles them on macOS anyway).
const MAX_REP_PARSE_BYTES: u64 = 16 * 1024 * 1024;

/// Enumerate a seam-format container's embedded representations (#434).
/// Multi-image ICNS/ICO containers list their icon sizes — the platform
/// seam's frame enumeration when available (its indices align with
/// `decode_frame`), the pure header parsers otherwise; HEIC/HEIF/AVIF photos
/// list only the auxiliary members actually present beside the implied
/// primary. Single-representation containers stay empty (quiet).
fn enumerate_representations(path: &Path, format: &str) -> Vec<ImageRepresentation> {
    if is_comic_format(format) {
        let pages = omni_core::comics::open(path).map_or(0, |comic| comic.pages.len());
        return (0..pages)
            .map(|index| ImageRepresentation {
                slot: ImageRepSlot::ComicPage(index),
                ..ImageRepresentation::primary(0, 0)
            })
            .collect();
    }
    let mut reps = frame_representations(path, format);
    if reps.is_empty() && matches!(format, "ICNS" | "ICO") {
        let parsed = fs::metadata(path)
            .ok()
            .filter(|m| m.len() <= MAX_REP_PARSE_BYTES)
            .and_then(|_| fs::read(path).ok())
            .map(|bytes| match format {
                "ICNS" => image_reps_model::parse_icns_representations(&bytes),
                _ => image_reps_model::parse_ico_representations(&bytes),
            })
            .unwrap_or_default();
        reps.extend(parsed);
    }
    match format {
        "TIFF" => reps,
        "ICNS" | "ICO" => image_reps_model::icon_representations(reps),
        "HEIC" | "HEIF" | "AVIF" => {
            // Multi-frame HEIC/AVIF (animation/burst): the frames themselves
            // are the representation list (frame 0 is the primary), with any
            // auxiliary members appended by the seam. A single-frame photo
            // gets the primary + auxiliary photo list instead.
            if reps
                .iter()
                .any(|r| matches!(r.slot, ImageRepSlot::Frame(_)))
            {
                image_reps_model::icon_representations(reps)
            } else {
                let primary = probe_native_image_info(path).map(|i| (i.width, i.height));
                image_reps_model::photo_representations(primary, reps)
            }
        }
        _ => Vec::new(),
    }
}

/// Decode the pixels behind one representation: a container frame by index,
/// or an auxiliary photo member rendered as grayscale (#434).
fn decode_representation(
    path: &Path,
    slot: ImageRepSlot,
    max_dim: Option<u32>,
) -> Result<DynamicImage, String> {
    match slot {
        ImageRepSlot::Primary => decode_native_image_frame(path, 0, max_dim),
        ImageRepSlot::Frame(index) | ImageRepSlot::TiffPage { index, .. } => {
            decode_native_image_frame(path, index, max_dim)
        }
        ImageRepSlot::Auxiliary(kind) => decode_native_image_auxiliary(path, kind, max_dim),
        ImageRepSlot::ComicPage(index) => {
            let max_dim = max_dim.or(Some(LARGE_IMAGE_LIMIT));
            omni_core::comics::decode_page(path, index, max_dim).map_err(|e| format!("{e:#}"))
        }
    }
}

fn is_comic_format(format: &str) -> bool {
    matches!(format, "CBZ" | "CBR")
}

#[cfg(test)]
fn probe_image_on_disk(path: &Path, target: (u32, u32)) -> ProbeOutcome {
    probe_image_page(path, target, 0)
}

fn probe_image_page(path: &Path, target: (u32, u32), page: usize) -> ProbeOutcome {
    let format = detect_image_format(path).unwrap_or("Image").to_owned();
    let empty_outcome = |stamp: Stamp, file_size, format, exif, result| ProbeOutcome {
        stamp,
        file_size,
        format,
        exif,
        animation: None,
        native_info: None,
        representations: Vec::new(),
        svg_info: None,
        svg_text: None,
        raster_alpha: false,
        embedded_profile: None,
        result,
    };
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(err) => {
            return empty_outcome(
                Stamp::default(),
                0,
                format,
                ExifMetadata {
                    orientation: 1,
                    rows: Vec::new(),
                    report: Vec::new(),
                    insight: Default::default(),
                },
                Err(crate::file_watch::short_error(
                    &err.to_string(),
                    "Unable to decode image",
                )),
            );
        }
    };
    if !meta.is_file() {
        return empty_outcome(
            Stamp::default(),
            0,
            format,
            ExifMetadata {
                orientation: 1,
                rows: Vec::new(),
                report: Vec::new(),
                insight: Default::default(),
            },
            Err("Not a regular file".into()),
        );
    }
    let file_size = meta.len();
    let stamp = Stamp::read(path);
    if file_size == 0 {
        return empty_outcome(
            stamp,
            file_size,
            format,
            ExifMetadata {
                orientation: 1,
                rows: Vec::new(),
                report: Vec::new(),
                insight: Default::default(),
            },
            Err("File is empty".into()),
        );
    }

    if is_comic_format(&format)
        && let Err(error) = omni_core::comics::open(path)
    {
        let none = ExifMetadata {
            orientation: 1,
            ..Default::default()
        };
        return empty_outcome(stamp, file_size, format, none, Err(format!("{error:#}")));
    }
    let representations =
        if format == "TIFF" || is_comic_format(&format) || is_imageio_decode_format(&format) {
            enumerate_representations(path, &format)
        } else {
            Vec::new()
        };
    let exif = if format == "TIFF" && representations.len() > 1 {
        // The generic EXIF reader treats IFD 1 as a thumbnail and reports
        // page zero's orientation for the whole document. Use page tags instead.
        ExifMetadata {
            orientation: 1,
            insight: omni_core::metadata_groups::inspect_file(path),
            ..Default::default()
        }
    } else {
        let mut exif = read_exif(path);
        exif.report = image_metadata::strippable_rows(path);
        exif.insight = omni_core::metadata_groups::inspect_file(path);
        exif
    };
    if format == "DXF" {
        // Parsed, projected and rasterized on this background thread (#646).
        let projected = omni_core::cad::read(path).and_then(|drawing| {
            let svg = drawing.svg(&drawing.off_layers());
            let raster = crate::svg_raster::rasterize_svg(&svg)?;
            Ok(ProbedImage::Svg {
                dimensions: raster.logical,
                target: raster.target,
                capped: raster.capped,
                image: raster.image,
                drawing: Some((Arc::new(drawing), svg)),
            })
        });
        return empty_outcome(stamp, file_size, format, exif, projected);
    }
    if format == "SVG" {
        // Inspect, normalize, and rasterize on this background thread (#377).
        // Oversized SVGs never read past the cap; errors land in the standard
        // ViewerShell error card.
        if file_size > MAX_SVG_INSPECT_BYTES as u64 {
            return empty_outcome(
                stamp,
                file_size,
                format,
                exif,
                Err("SVG exceeds 4 MiB inspection limit".into()),
            );
        }
        let svg_text = match fs::read(path) {
            Ok(bytes) => match String::from_utf8(bytes) {
                Ok(text) => Some(text),
                Err(_) => None,
            },
            Err(err) => {
                return empty_outcome(
                    stamp,
                    file_size,
                    format,
                    exif,
                    Err(crate::file_watch::short_error(
                        &err.to_string(),
                        "Unable to decode image",
                    )),
                );
            }
        };
        let svg_info = svg_text.as_deref().map(inspect_svg);
        let result = match svg_text.as_deref() {
            Some(text) => crate::svg_raster::rasterize_svg(text).map(|raster| ProbedImage::Svg {
                dimensions: raster.logical,
                target: raster.target,
                capped: raster.capped,
                image: raster.image,
                drawing: None,
            }),
            None => Err("SVG file is not valid UTF-8".into()),
        };
        return ProbeOutcome {
            stamp,
            file_size,
            format,
            exif,
            animation: None,
            native_info: None,
            representations: Vec::new(),
            svg_info,
            svg_text,
            raster_alpha: false,
            embedded_profile: None,
            result,
        };
    }

    let animation = matches!(
        format.as_str(),
        "GIF" | "WebP" | "PNG" | "HEIC" | "HEIF" | "AVIF"
    )
    .then(|| inspect_image_animation(path))
    .flatten();
    if animation
        .as_ref()
        .is_some_and(AnimationMetadata::is_animated)
    {
        let result = probe_animation(path, target);
        return ProbeOutcome {
            stamp,
            file_size,
            format,
            exif,
            animation,
            native_info: None,
            representations: Vec::new(),
            svg_info: None,
            svg_text: None,
            raster_alpha: false,
            embedded_profile: None,
            result,
        };
    }

    if is_imageio_decode_format(&format) || is_comic_format(&format) || representations.len() > 1 {
        // HEIC/HEIF/AVIF family, Camera RAW, JPEG XL, JPEG 2000, OpenEXR,
        // Radiance HDR, MPO, and Apple Raw JPEG all decode in-process through
        // the injectable ImageIO seam (#430) — no sips subprocess and no
        // temporary PNG staging files. Multi-representation containers
        // (#434: ICNS/ICO icon sizes, HEIC/AVIF auxiliary members) decode
        // the selected representation — initially the primary — while the
        // rest of the list feeds the representation rail.
        let native_info = if format == "TIFF" {
            None
        } else {
            probe_native_image_info(path)
        };
        let native_alpha = native_info.as_ref().and_then(|i| i.has_alpha) == Some(true);
        // The seam's probe reports the stored container dimensions, while
        // its decode bakes EXIF orientation into upright pixels — so the
        // reported canvas must swap for sideways orientations at every size,
        // or the raster paints stretched into a wrongly-shaped rect.
        let upright = |dimensions: (u32, u32)| {
            if exif.orientation >= 5 {
                (dimensions.1, dimensions.0)
            } else {
                dimensions
            }
        };
        let result = if representations.is_empty() {
            let is_large = native_info
                .as_ref()
                .is_some_and(|i| i.width > LARGE_IMAGE_LIMIT || i.height > LARGE_IMAGE_LIMIT);
            let max_dim = is_large.then(|| target.0.max(target.1).max(2048));
            decode_native_image(path, max_dim).map(|decoded| {
                let rgba = decoded.into_rgba8();
                let dimensions = native_info
                    .as_ref()
                    .map(|i| upright((i.width, i.height)))
                    .unwrap_or_else(|| rgba.dimensions());
                ProbedImage::NativeDecoded {
                    dimensions,
                    is_large,
                    target,
                    image: rgba_to_render_image(rgba),
                }
            })
        } else {
            let selected = image_reps_model::resolve_representation(&representations, page);
            let rep = &representations[selected];
            let is_large = rep.width > LARGE_IMAGE_LIMIT || rep.height > LARGE_IMAGE_LIMIT;
            let max_dim = is_large.then(|| target.0.max(target.1).max(2048));
            decode_representation(path, rep.slot, max_dim).map(|decoded| {
                let rgba = decoded.into_rgba8();
                // Oversized representations report their full dimensions and
                // keep the bounded raster; everything else reports the
                // decoded pixels, which are the truth for that slot.
                let dimensions = if is_large {
                    upright((rep.width, rep.height))
                } else {
                    rgba.dimensions()
                };
                ProbedImage::NativeDecoded {
                    dimensions,
                    is_large,
                    target,
                    image: rgba_to_render_image(rgba),
                }
            })
        };
        return ProbeOutcome {
            stamp,
            file_size,
            format,
            exif,
            animation: None,
            native_info,
            representations,
            svg_info: None,
            svg_text: None,
            raster_alpha: native_alpha,
            embedded_profile: None,
            result,
        };
    }

    let raster_alpha = probe_native_image_info(path).and_then(|i| i.has_alpha) == Some(true);
    let reader = match ImageReader::open(path).and_then(|r| r.with_guessed_format()) {
        Ok(reader) => reader,
        Err(err) => {
            return ProbeOutcome {
                stamp,
                file_size,
                format,
                exif,
                animation,
                native_info: None,
                representations: Vec::new(),
                svg_info: None,
                svg_text: None,
                raster_alpha,
                embedded_profile: None,
                result: Err(crate::file_watch::short_error(
                    &err.to_string(),
                    "Unable to decode image",
                )),
            };
        }
    };

    let (raw_w, raw_h) = match reader.into_dimensions() {
        Ok(dims) => dims,
        Err(err) => {
            return ProbeOutcome {
                stamp,
                file_size,
                format,
                exif,
                animation,
                native_info: None,
                representations: Vec::new(),
                svg_info: None,
                svg_text: None,
                raster_alpha,
                embedded_profile: None,
                result: Err(crate::file_watch::short_error(
                    &err.to_string(),
                    "Unable to decode image",
                )),
            };
        }
    };
    if raw_w == 0 || raw_h == 0 {
        return ProbeOutcome {
            stamp,
            file_size,
            format,
            exif,
            animation,
            native_info: None,
            representations: Vec::new(),
            svg_info: None,
            svg_text: None,
            raster_alpha,
            embedded_profile: None,
            result: Err("Image has zero width or height".into()),
        };
    }

    let dimensions = if exif.orientation >= 5 {
        (raw_h, raw_w)
    } else {
        (raw_w, raw_h)
    };

    // #451: the `image`-crate decode ignores embedded ICC profiles, so the
    // probe extracts the tag (name + bytes) itself for the Inspector and
    // the save path's honest re-tagging.
    let embedded_profile = embedded_icc_profile(path);
    if raw_w > LARGE_IMAGE_LIMIT || raw_h > LARGE_IMAGE_LIMIT {
        let result =
            load_downscaled_render_image(path, exif.orientation, target.0, target.1).map(|image| {
                ProbedImage::Large {
                    dimensions,
                    target,
                    image,
                }
            });
        ProbeOutcome {
            stamp,
            file_size,
            format,
            exif,
            animation,
            native_info: None,
            representations: Vec::new(),
            svg_info: None,
            svg_text: None,
            raster_alpha,
            embedded_profile,
            result,
        }
    } else {
        ProbeOutcome {
            stamp,
            file_size,
            format,
            exif,
            animation,
            native_info: None,
            representations: Vec::new(),
            svg_info: None,
            svg_text: None,
            raster_alpha,
            embedded_profile,
            result: Ok(ProbedImage::Standard {
                dimensions: Some(dimensions),
            }),
        }
    }
}

/// Decode an animation's frames. When they cannot be decoded (a variant the
/// decoder refuses), the first frame still shows, with no transport.
fn probe_animation(path: &Path, target: (u32, u32)) -> Result<ProbedImage, String> {
    match omni_core::animation::decode_animation(path) {
        Ok(animation) => {
            let frames: Vec<Frame> = animation
                .frames
                .into_iter()
                .map(|frame| {
                    let delay = image::Delay::from_numer_denom_ms(frame.delay_ms, 1);
                    rgba_to_bgra_frame(frame.pixels, Some(delay))
                })
                .collect();
            Ok(ProbedImage::Animation {
                dimensions: animation.canvas,
                frames: Arc::new(RenderImage::new(frames)),
                truncated: animation.truncated,
            })
        }
        Err(reason) => {
            omni_core::observability::error(
                "omni_pane::viewer",
                "animation_decode_failed",
                format!("Could not decode an animation: {reason}"),
                None,
            );
            let still = omni_core::media_transforms::decode_upright(path)?;
            let dimensions = still.dimensions();
            let is_large = dimensions.0 > LARGE_IMAGE_LIMIT || dimensions.1 > LARGE_IMAGE_LIMIT;
            let still = if is_large {
                let bound = target.0.max(target.1).max(2048);
                DynamicImage::ImageRgba8(still)
                    .thumbnail(bound, bound)
                    .into_rgba8()
            } else {
                still
            };
            Ok(ProbedImage::NativeDecoded {
                dimensions,
                is_large,
                target,
                image: rgba_to_render_image(still),
            })
        }
    }
}

/// The embedded ICC profile of a PNG or JPEG file (#451): the parsed
/// description name plus the raw bytes, or `None` when the container
/// carries no complete readable profile. PNG's `iCCP` chunk names the
/// profile itself; a JPEG's APP2 segments have no name, so the profile's
/// own `desc` tag provides it.
fn embedded_icc_profile(path: &Path) -> Option<(String, Vec<u8>)> {
    let bytes = fs::read(path).ok()?;
    if let Some((name, profile)) = omni_core::image_color::png_extract_icc(&bytes) {
        return Some((name, profile));
    }
    let profile = omni_core::image_color::jpeg_extract_icc(&bytes)?;
    let name = omni_core::image_color::IccProfile::parse(&profile)
        .and_then(|parsed| parsed.description)
        .unwrap_or_else(|| "ICC Profile".to_owned());
    Some((name, profile))
}

/// The shown image's pixels, ready to decode off the main thread.
pub(crate) struct PixelJob {
    /// Native upright dimensions, for the pixel-cap refusal before decoding.
    pub(crate) dimensions: (u32, u32),
    pub(crate) decode: Box<dyn FnOnce() -> Result<RgbaImage, String> + Send>,
}

/// The tab now shows another file of its folder, by hand or by slideshow.
pub(crate) struct Stepped;

impl gpui::EventEmitter<Stepped> for ImageView {}

/// Whether a folder held another image, valid while its inputs are unchanged.
struct NeighborAnswer {
    path: PathBuf,
    hidden: bool,
    folder_modified: SystemTime,
    found: bool,
}

/// An empty child view of [`ImageView`]: notifying it redraws it and its
/// ancestors.
struct FrameClock;

impl Render for FrameClock {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        gpui::Empty
    }
}

pub struct ImageView {
    path: PathBuf,
    zoom: ZoomState,
    /// The owning tab's id, for the preview-tab promotion the first edit
    /// triggers (#447); `None` only in tests that build a view bare.
    tab_id: Option<Id>,
    /// The edit session (#447, #448): recorded rotate/flip/crop/resize ops
    /// with undo/redo, composing the whole displayed image; empty means the
    /// view matches the file's pixels.
    edits: ImageEdits,
    /// Whether the compact contextual Edit toolbar is revealed.
    editing: bool,
    /// The transparency backdrop choice behind images with alpha.
    backdrop: ImageBackdrop,
    /// The last session notice (saved, refusal reason); shown in the footer.
    edit_notice: Option<String>,
    turned: Option<orientation::Turned>,
    pub(crate) shell: crate::viewer_shell::ViewerShell,
    cache: Entity<BoundedTabImageCache>,
    viewport_bounds: Bounds<Pixels>,
    drag_last: Option<Point<Pixels>>,
    format: String,
    file_size: u64,
    dimensions: Option<(u32, u32)>,
    exif: ExifMetadata,
    animation: Option<AnimationMetadata>,
    /// Play/pause and frame position of an animated source.
    transport: Transport,
    /// The animation's decoded frames, filled by the probe.
    frames: Option<Arc<RenderImage>>,
    /// Footer notice when the budget or frame cap cut the animation short.
    frames_truncated: Option<String>,
    /// When the current animation frame became due.
    frame_shown_at: Option<Instant>,
    /// The one-shot timer for the next frame, and when it is due.
    frame_wake: Option<(Instant, Task<()>)>,
    /// Notified to repaint a new frame. Notifying this view itself would also
    /// run its observers, which mark the session changed.
    frame_clock: Entity<FrameClock>,
    native_info: Option<NativeImageInfo>,
    raster_alpha: bool,
    resize_dialog: Option<resize::ResizeDialog>,
    export_dialog: Option<export::ExportDialog>,
    /// The Adjust Color panel (#450): draft sliders, live histogram and the
    /// non-destructive preview. `None` while closed.
    adjust: Option<adjust::AdjustPanel>,
    /// The ColorSync profile picker (#451): open card + mode. `None` while
    /// closed.
    profile_picker: Option<profile::ProfilePicker>,
    /// The Soft Proof output profile (#451) and its on/off state.
    /// Display-only; never touches the file.
    soft_proof: Option<profile::SoftProof>,
    /// The file's embedded ICC profile (#451) from the probe: name + bytes,
    /// consumed by the Inspector and the save path.
    embedded_profile: Option<(String, Vec<u8>)>,
    crop: Option<crop::Crop>,
    /// The canvas selection session (#449): armed tool, committed
    /// selection, drag. Transient state, never part of the edit history.
    selection: selection::SelectionSession,
    /// The markup session (#454): armed tool, draft, item selection and
    /// the shared signature picker. Placement edits record into the edit
    /// session as undoable ops; this state is transient.
    markup: markup::MarkupSession,
    /// The live subscription of the open callout editor's input, so its
    /// Enter/Blur events commit.
    callout_sub: Option<Subscription>,
    /// The pixels the last Copy/Cut Selection extracted (#449), held in
    /// session memory only — never written to any file.
    selection_clipboard: Option<RgbaImage>,
    keywords: crate::media_inspector::KeywordState,
    /// The floating loupe lens (#462); state machine in `viewer::loupe`.
    loupe: loupe::Loupe,
    /// The file's recorded resolution (#462), feeding the printout scale
    /// definition. Filled by the probe.
    dpi: Option<f64>,
    /// Logical points one image pixel covers at 100% (#462). Refreshed at
    /// render so zoom, overlays and the label share one truth.
    display_unit: f64,
    /// The Live Text overlay (#452), valid only for the pixels it was read
    /// from.
    live_text: Option<vision::LiveTextSession>,
    /// A Vision request is running; no second one starts meanwhile.
    vision_busy: bool,
    /// The running load. Replacing it cancels a superseded one, so holding an
    /// arrow key never queues a decode for every file passed.
    load_task: Option<Task<()>>,
    /// The last folder-neighbor answer. The palette asks for several rows on
    /// every keystroke, and answering can sniff every file in the folder.
    neighbor: RefCell<Option<NeighborAnswer>>,
    /// Embedded sub-representations (#434): non-empty only for multi-image
    /// icon containers and photos carrying auxiliary ImageIO data.
    representations: Vec<ImageRepresentation>,
    /// Position in [`Self::representations`] currently rendered; 0 is the
    /// primary frame.
    selected_rep: usize,
    rail: rail::Rail,
    svg_info: Option<SvgInfo>,
    svg_text: Option<String>,
    /// DXF tabs (#646): `svg_text` holds the projection of this drawing.
    drawing: Option<Arc<Drawing>>,
    /// Layers shown differently from how the file has them.
    layer_flips: BTreeSet<String>,
    probed: bool,
    is_large: bool,
    is_native_decoded: bool,
    large_image: Option<Arc<RenderImage>>,
    downscale_target: (u32, u32),
    resize_debounce: Option<Task<()>>,
    svg_split: bool,
    svg_editor: Option<Entity<EditorState>>,
    svg_editor_sub: Option<Subscription>,
    /// The tab's wrap choice for the source editor (#733): the mirror the
    /// next split opens with, kept across close and reopen in this tab.
    svg_wrap: bool,
    svg_preview_image: Option<Arc<RenderImage>>,
    svg_preview_stale: bool,
    svg_render_task: Option<Task<()>>,
    svg_zoom_debounce: Option<Task<()>>,
    svg_status: Option<String>,
    /// The last split draft written by Save Copy.
    svg_saved_draft: Option<String>,
    svg_footer_notice: Option<String>,
    error: Option<String>,
}

impl ImageView {
    pub fn new(
        path: PathBuf,
        zoom: ZoomState,
        page: usize,
        on_command: Arc<dyn Fn(Command, &mut Window, &mut App)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let cache = BoundedTabImageCache::new(cx);
        let format = detect_image_format(&path).unwrap_or("Image").to_owned();
        let shell = crate::viewer_shell::ViewerShell::new(&path, on_command, cx);
        let mut this = Self {
            path,
            zoom,
            tab_id: None,
            edits: ImageEdits::default(),
            editing: false,
            backdrop: ImageBackdrop::default(),
            edit_notice: None,
            turned: None,
            shell,
            cache,
            viewport_bounds: Bounds::default(),
            drag_last: None,
            format,
            file_size: 0,
            dimensions: None,
            exif: ExifMetadata {
                orientation: 1,
                rows: Vec::new(),
                report: Vec::new(),
                insight: Default::default(),
            },
            animation: None,
            transport: Transport::default(),
            frames: None,
            frames_truncated: None,
            frame_shown_at: None,
            frame_wake: None,
            frame_clock: cx.new(|_| FrameClock),
            native_info: None,
            raster_alpha: false,
            resize_dialog: None,
            export_dialog: None,
            adjust: None,
            profile_picker: None,
            soft_proof: None,
            embedded_profile: None,
            crop: None,
            selection: selection::SelectionSession::default(),
            markup: markup::MarkupSession::default(),
            callout_sub: None,
            selection_clipboard: None,
            keywords: Default::default(),
            loupe: Default::default(),
            dpi: None,
            display_unit: 1.0,
            live_text: None,
            vision_busy: false,
            load_task: None,
            neighbor: RefCell::default(),
            representations: Vec::new(),
            selected_rep: page,
            rail: Default::default(),
            svg_info: None,
            svg_text: None,
            drawing: None,
            layer_flips: BTreeSet::new(),
            probed: false,
            is_large: false,
            is_native_decoded: false,
            large_image: None,
            downscale_target: (2048, 2048),
            resize_debounce: None,
            svg_split: false,
            svg_editor: None,
            svg_editor_sub: None,
            svg_wrap: true,
            svg_preview_image: None,
            svg_preview_stale: false,
            svg_render_task: None,
            svg_zoom_debounce: None,
            svg_status: None,
            svg_saved_draft: None,
            svg_footer_notice: None,
            error: None,
        };
        cx.on_release(|this, cx| {
            this.rail.clear(cx);
            this.drop_frames(None, cx);
            this.selection.cancel_gesture();
            this.selection.tint = None;
            this.sweep_tints(cx);
            if let Some(image) = this.large_image.take() {
                cx.drop_image(image, None);
            }
            if let Some(image) = this.svg_preview_image.take() {
                cx.drop_image(image, None);
            }
            if let Some(image) = this.turned.take().and_then(|turned| turned.image) {
                cx.drop_image(image, None);
            }
        })
        .detach();
        this.reload(window, cx);
        crate::file_watch::poll_loop(
            window,
            cx,
            |this| &this.shell.watch,
            |this| &mut this.shell.watch,
            |this, w, cx| this.reload(w, cx),
        );
        this
    }

    /// Restore a persisted paused frame; `None` plays from the start.
    pub(crate) fn with_frame(mut self, frame: Option<usize>) -> Self {
        self.transport = Transport::restored(frame);
        self
    }

    fn drop_frames(&mut self, window: Option<&mut Window>, cx: &mut App) {
        self.frames_truncated = None;
        if let Some(frames) = self.frames.take() {
            cx.drop_image(frames, window);
        }
    }

    pub fn set_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.path != path {
            self.shell.watch.set_path(path.clone());
            self.path = path;
            self.reload(window, cx);
        }
    }

    /// What the view can run right now: [`Self::offers`] for its own verbs.
    fn offers_command(&self, command: &Command, cx: &App) -> bool {
        match command {
            Command::Viewer(crate::viewer_commands::ViewerCommand::Image(command)) => {
                self.offers(*command, cx)
            }
            // #733: the wrap control only while the source editor is open.
            Command::ToggleWordWrap => self.svg_split && self.svg_editor.is_some(),
            _ => true,
        }
    }

    /// The context menu: the rows the gate offers for this image.
    pub(crate) fn menu_entries(&self, cx: &App) -> Vec<crate::viewer_shell::ViewerMenuEntry> {
        crate::offer::menu(
            &self.path,
            omni_core::ViewerKind::Image,
            Default::default(),
            &self.shell.facts,
            |c| {
                matches!(
                    c,
                    // #459: the unified Print row rides the image menu.
                    Command::Print
                        | Command::EditMetadata
                        | Command::Convert
                        | Command::GenerateThumbnail
                        | Command::CreateContactSheet
                        | Command::WatermarkImage
                        | Command::ExportSvgPdf
                        | Command::OptimizeSvg
                        | Command::TraceImage
                        | Command::ExportDrawingSvg
                        | Command::ExportDrawingPdf
                        | Command::ExportDrawingPng
                        | Command::Viewer(crate::viewer_commands::ViewerCommand::Image(_))
                )
            },
            |c| self.offers_command(c, cx),
        )
        .build()
    }

    /// Whether this view offers `command` right now, beyond what the file's
    /// format decides. The palette and context menu both ask here.
    /// Why an image command that could apply to this file cannot run right
    /// now (#720). Hidden commands (wrong format, read-only comic, animated
    /// single-raster tools) return `None`.
    pub(crate) fn unavailable_reason(&self, command: ImageViewCommand) -> Option<String> {
        if !self.probed || self.error.is_some() || self.comic_refuses(command) {
            return None;
        }
        let reason = match command {
            ImageViewCommand::Undo if !self.edits.can_undo() => "Nothing to undo",
            ImageViewCommand::Redo if !self.edits.can_redo() => "Nothing to redo",
            ImageViewCommand::SaveEdits
                if !self.is_dirty()
                    && !self.is_vector()
                    && matches!(
                        save_plan(&self.format, self.animated_source()),
                        SavePlan::InPlace
                    ) =>
            {
                "No unsaved changes"
            }
            ImageViewCommand::RevertToSaved
                if !self.is_dirty()
                    && !self.is_vector()
                    && matches!(
                        save_plan(&self.format, self.animated_source()),
                        SavePlan::InPlace
                    ) =>
            {
                "No unsaved changes"
            }
            ImageViewCommand::CycleImageBackground if !self.shows_checkerboard() => {
                "No transparent pixels"
            }
            ImageViewCommand::InvertSelection
            | ImageViewCommand::CopySelection
            | ImageViewCommand::CutSelection
            | ImageViewCommand::DeleteSelection
            | ImageViewCommand::CropToSelection
            | ImageViewCommand::ZoomToSelection
                if self.can_select() && !self.selection_active() =>
            {
                "Make a selection first"
            }
            ImageViewCommand::DeselectSelection
                if self.can_select()
                    && !self.selection_active()
                    && self.selection.tool.is_none()
                    && !self.live_text_active()
                    && self.markup.tool.is_none() =>
            {
                "Nothing to deselect"
            }
            ImageViewCommand::SelectAllText if self.can_recognize() && !self.live_text_active() => {
                "Turn on Live Text first"
            }
            ImageViewCommand::CopyText
                if self.can_recognize() && self.live_text_selection().is_none() =>
            {
                "Select recognized text first"
            }
            ImageViewCommand::EditMarkupText if self.can_mark_up() && !self.selected_callout() => {
                "Select a text callout first"
            }
            ImageViewCommand::DeleteMarkupSelection
                if self.can_mark_up() && self.markup.selected.is_none() =>
            {
                "Select a markup item first"
            }
            ImageViewCommand::CancelMarkupTool
                if self.can_mark_up() && !self.markup.any_active() =>
            {
                "No markup tool is active"
            }
            _ => return None,
        };
        Some(reason.to_owned())
    }

    pub(crate) fn offers(&self, command: ImageViewCommand, cx: &App) -> bool {
        match command {
            cmd if self.comic_refuses(cmd) => false,
            cmd if self.is_multipage_tiff() && cmd.requires_single_raster() => false,
            cmd if cmd.is_tiff_command() => self.is_multipage_tiff(),
            ImageViewCommand::NextImage | ImageViewCommand::PreviousImage => {
                self.has_folder_neighbor(cx)
            }
            ImageViewCommand::ConvertAnimation => {
                self.is_animated() && matches!(self.format.as_str(), "GIF" | "WebP")
            }
            cmd if cmd.is_animation_command() => self.is_animated(),
            ImageViewCommand::OpenResize => self.can_resize(),
            // Vision (#452). A cutout may target a format without alpha:
            // the save path refuses it and Save Copy writes a PNG.
            ImageViewCommand::RemoveBackground => self.can_edit_pixels() && !self.vision_busy,
            ImageViewCommand::ToggleLiveText => self.can_recognize() && !self.vision_busy,
            ImageViewCommand::SelectAllText => self.live_text_active(),
            ImageViewCommand::CopyText => self.live_text_selection().is_some(),
            ImageViewCommand::OpenAdjustColor => self.can_adjust(),
            // ColorSync profile verbs (#451): assign/convert need an
            // honestly-saveable raster in a format that can carry the tag;
            // proving is a preview, so any single-raster canvas is eligible.
            ImageViewCommand::AssignProfile | ImageViewCommand::ConvertProfile => {
                self.can_edit_pixels() && omni_core::image_edit::profile_embeddable(&self.format)
            }
            ImageViewCommand::SoftProofProfile => self.can_proof(),
            ImageViewCommand::ToggleSoftProof => self.can_proof() && self.soft_proof.is_some(),
            // The panel verbs exist only while the panel is open (#450).
            // The commit itself is ungated: it dispatches after Apply closed
            // the panel, and its neutral draft is a session no-op anyway.
            ImageViewCommand::AutoLevels | ImageViewCommand::ResetAdjustColor => {
                self.adjust.is_some()
            }
            ImageViewCommand::Crop => self.can_crop(),
            ImageViewCommand::CycleCropAspect => self.crop.is_some(),
            // Markup tools (#454): the same full-resolution gate as the
            // selection tools, with the item verbs gated on a selection.
            ImageViewCommand::MarkupSelect
            | ImageViewCommand::MarkupRectangle
            | ImageViewCommand::MarkupOval
            | ImageViewCommand::MarkupLine
            | ImageViewCommand::MarkupArrow
            | ImageViewCommand::MarkupInk
            | ImageViewCommand::MarkupPolygon
            | ImageViewCommand::MarkupStar
            | ImageViewCommand::MarkupBubble
            | ImageViewCommand::MarkupText
            | ImageViewCommand::MarkupLoupe
            | ImageViewCommand::AddSignature => self.can_mark_up(),
            ImageViewCommand::CancelMarkupTool => self.markup.any_active(),
            ImageViewCommand::DeleteMarkupSelection => {
                self.can_mark_up() && self.markup.selected.is_some()
            }
            ImageViewCommand::CycleMarkupColor => self.can_mark_up(),
            ImageViewCommand::CycleMarkupFill
            | ImageViewCommand::CycleMarkupWidth
            | ImageViewCommand::CycleMarkupTextSize
            | ImageViewCommand::EditMarkupText => self.can_restyle_markup(command),
            ImageViewCommand::SetMarkupColor(_)
            | ImageViewCommand::SetMarkupFill(_)
            | ImageViewCommand::SetMarkupWidth(_)
            | ImageViewCommand::SetMarkupTextSize(_) => self.can_mark_up(),
            // Selection tools (#449): arming needs a full-resolution,
            // honestly-saveable raster; the verbs need a live selection.
            ImageViewCommand::SelectRectangle
            | ImageViewCommand::SelectEllipse
            | ImageViewCommand::SelectLasso
            | ImageViewCommand::SelectSmartLasso
            | ImageViewCommand::SelectInstantAlpha => self.can_select(),
            ImageViewCommand::InvertSelection
            | ImageViewCommand::CopySelection
            | ImageViewCommand::CutSelection
            | ImageViewCommand::DeleteSelection
            | ImageViewCommand::CropToSelection
            | ImageViewCommand::ZoomToSelection => self.selection_active(),
            ImageViewCommand::DeselectSelection => {
                self.selection_active()
                    || self.selection.tool.is_some()
                    || self.live_text_active()
                    || self.markup.tool.is_some()
            }
            ImageViewCommand::ToggleLoupe => self.probed && self.error.is_none(),
            // Edit session (#447): rows follow the session's own state, so
            // palette, context menu and toolbar show one truth.
            ImageViewCommand::ToggleEdit => self.probed && self.error.is_none(),
            ImageViewCommand::Undo => self.edits.can_undo(),
            ImageViewCommand::Redo => self.edits.can_redo(),
            ImageViewCommand::CycleImageBackground => self.shows_checkerboard(),
            ImageViewCommand::SaveEdits => self.is_dirty() && self.error.is_none(),
            ImageViewCommand::ShowLocationInMaps => self.exif.insight.position.is_some(),
            ImageViewCommand::RemoveLocationInfo => self.exif.insight.has_location,
            ImageViewCommand::SaveCopy => {
                self.probed
                    && self.error.is_none()
                    && !self.is_vector()
                    && matches!(
                        save_plan(&self.format, self.animated_source()),
                        SavePlan::InPlace
                    )
            }
            ImageViewCommand::RevertToSaved => self.is_dirty(),
            // What `open_export_dialog` itself requires.
            ImageViewCommand::Export | ImageViewCommand::ExportAsPdf => {
                self.probed && self.error.is_none() && self.dimensions.is_some()
            }
            _ => true,
        }
    }

    /// Whether the source holds several frames, playable here or not; such a
    /// file is never rewritten as one raster.
    fn animated_source(&self) -> bool {
        self.animation
            .as_ref()
            .is_some_and(AnimationMetadata::is_animated)
    }

    /// Whether frames are decoded, so the transport applies.
    pub(crate) fn is_animated(&self) -> bool {
        self.probed
            && self.error.is_none()
            && self
                .frames
                .as_ref()
                .is_some_and(|frames| frames.frame_count() > 1)
    }

    fn step_frame(&mut self, delta: isize) {
        let Some(count) = self.frames.as_ref().map(|frames| frames.frame_count()) else {
            return;
        };
        self.transport.step(delta, count);
        self.rail.reveal(self.transport.frame);
    }

    /// `(frame, count)` while paused on an animation.
    #[cfg(test)]
    pub(crate) fn paused_frame(&self) -> Option<(usize, usize)> {
        let count = self.frames.as_ref()?.frame_count();
        Some((self.transport.paused_frame()?, count))
    }

    #[cfg(test)]
    pub(crate) fn transport(&self) -> Transport {
        self.transport
    }

    /// The pixels of the frame the transport shows.
    #[cfg(test)]
    pub(crate) fn shown_frame(&self) -> Option<Vec<u8>> {
        let frames = self.frames.as_ref()?;
        frames.as_bytes(self.transport.frame).map(<[u8]>::to_vec)
    }

    /// Paint the animation's current frame into its on-screen rectangle,
    /// advancing by the frames' own delays while playing.
    fn animation_surface(
        &self,
        frames: Arc<RenderImage>,
        cx: &mut Context<Self>,
    ) -> gpui::Canvas<()> {
        let view = cx.weak_entity();
        canvas(
            |_, _, _| {},
            move |bounds, _, window, cx| {
                let frame = view
                    .update(cx, |this, cx| this.advance_animation(&frames, cx))
                    .unwrap_or(0);
                if let Err(error) = window.paint_image(
                    bounds,
                    bounds,
                    Default::default(),
                    frames.clone(),
                    frame,
                    false,
                ) {
                    omni_core::observability::error(
                        "omni_pane::viewer",
                        "animation_paint_failed",
                        format!("Could not paint an animation frame: {error}"),
                        None,
                    );
                }
            },
        )
    }

    /// The frame to paint now. While playing, a timer repaints at the next
    /// frame's due time; a hidden view is not painted, so it arms no more.
    fn advance_animation(&mut self, frames: &RenderImage, cx: &mut Context<Self>) -> usize {
        let count = frames.frame_count();
        let frame = self.transport.frame.min(count.saturating_sub(1));
        if !self.transport.playing || count < 2 {
            self.frame_shown_at = None;
            self.frame_wake = None;
            return frame;
        }
        let delay = |frame: usize| {
            let (numerator, denominator) = frames.delay(frame).numer_denom_ms();
            let millis = omni_core::animation::effective_delay_ms(numerator / denominator.max(1));
            Duration::from_millis(millis.into())
        };
        let now = cx.background_executor().now();
        let mut shown_at = *self.frame_shown_at.get_or_insert(now);
        let mut due = shown_at + delay(frame);
        if now >= due {
            self.transport.frame = (frame + 1) % count;
            // Count from the due time so that late paints do not add up, and
            // from now after a stall so that playback does not race ahead.
            let late = now.duration_since(due) >= delay(self.transport.frame);
            shown_at = if late { now } else { due };
            self.frame_shown_at = Some(shown_at);
            due = shown_at + delay(self.transport.frame);
        }
        self.wake_at(due, cx);
        self.transport.frame
    }

    fn wake_at(&mut self, due: Instant, cx: &mut Context<Self>) {
        if self.frame_wake.as_ref().is_some_and(|(at, _)| *at == due) {
            return;
        }
        let executor = cx.background_executor();
        let timer = executor.timer(due.saturating_duration_since(executor.now()));
        let wake = cx.spawn(async move |this, cx| {
            timer.await;
            let _ = this.update(cx, |this, cx| {
                this.frame_wake = None;
                this.frame_clock.update(cx, |_, cx| cx.notify());
            });
        });
        // Replacing a pending wake drops it, which cancels its timer.
        self.frame_wake = Some((due, wake));
    }

    /// Whether a frame timer is pending.
    #[cfg(test)]
    pub(crate) fn frame_timer_pending(&self) -> bool {
        self.frame_wake.is_some()
    }

    /// The shown image as a decode job, or `None` while loading or failed.
    pub(crate) fn pixel_job(&self) -> Option<PixelJob> {
        if !self.probed || self.error.is_some() {
            return None;
        }
        let dimensions = self.dimensions?;
        let path = self.path.clone();
        let decode: Box<dyn FnOnce() -> Result<RgbaImage, String> + Send> = if self.is_vector() {
            let text = self.svg_text.clone()?;
            Box::new(move || {
                let raster = crate::svg_raster::rasterize_svg_for_target(&text, dimensions, false)?;
                let size = raster.image.size(0);
                let mut bytes = raster.image.as_bytes(0).ok_or("Empty SVG raster")?.to_vec();
                for pixel in bytes.chunks_exact_mut(4) {
                    pixel.swap(0, 2);
                }
                RgbaImage::from_raw(size.width.0 as u32, size.height.0 as u32, bytes)
                    .ok_or_else(|| "Invalid SVG raster".to_owned())
            })
        } else if self.is_animated() {
            // The playback frames may be downscaled; copy the full-size one.
            let frame = self.transport.frame;
            Box::new(move || omni_core::animation::decode_animation_frame(&path, frame))
        } else if let Some(rep) = self.representations.get(self.selected_rep) {
            let slot = rep.slot;
            Box::new(move || decode_representation(&path, slot, None).map(DynamicImage::into_rgba8))
        } else {
            Box::new(move || omni_core::media_transforms::decode_upright(&path))
        };
        Some(PixelJob { dimensions, decode })
    }

    #[cfg(test)]
    pub(crate) fn set_dimensions_for_test(&mut self, dimensions: (u32, u32)) {
        self.dimensions = Some(dimensions);
    }

    /// The tab's zoom state, for tests and the shell (#462).
    #[cfg(test)]
    pub(crate) fn zoom_state(&self) -> &ZoomState {
        &self.zoom
    }

    /// Whether the loupe lens is up (#462).
    #[cfg(test)]
    pub(crate) fn loupe_active(&self) -> bool {
        self.loupe.active()
    }

    /// Slideshow support (#462): the page count once probed — multipage
    /// TIFF pages, else a single page.
    pub(crate) fn page_count(&self) -> Option<usize> {
        if !self.probed || self.error.is_some() {
            return None;
        }
        Some(if self.is_multipage_tiff() {
            self.representations.len()
        } else {
            1
        })
    }

    /// Slideshow support (#462): a decode of `page`'s own pixels, leaving
    /// the tab's selection, transport and zoom untouched.
    pub(crate) fn slide_job(&self, page: usize) -> Option<PixelJob> {
        if !self.probed || self.error.is_some() {
            return None;
        }
        if let Some(rep) = self.representations.get(page) {
            let path = self.path.clone();
            let slot = rep.slot;
            let dimensions = self.dimensions?;
            return Some(PixelJob {
                dimensions,
                decode: Box::new(move || {
                    decode_representation(&path, slot, None).map(DynamicImage::into_rgba8)
                }),
            });
        }
        (page == self.selected_rep)
            .then(|| self.pixel_job())
            .flatten()
    }

    /// Whether the canvas draws a checkerboard behind the image: the shown
    /// source loaded and reports alpha.
    pub(crate) fn shows_checkerboard(&self) -> bool {
        self.probed
            && self.error.is_none()
            && self.dimensions.is_some()
            && !self.svg_split
            && (self.edits.removes_background()
                || self
                    .animation
                    .as_ref()
                    .and_then(|animation| animation.has_alpha)
                    .unwrap_or(self.raster_alpha))
    }

    /// The display-only checkerboard under the image's on-screen rectangle.
    fn checkerboard(&self, cx: &App) -> Option<gpui::AnyElement> {
        if !self.shows_checkerboard()
            || self.backdrop != ImageBackdrop::Checkerboard
            || self.export_matte().is_some()
        {
            return None;
        }
        let (iw, ih, vw, vh) = self.image_and_view_size();
        let (x, y, dw, dh) = self.zoom.displayed_rect(iw, ih, vw, vh);
        let (light, dark) = if cx.theme().is_dark() {
            (gpui::rgb(0x3a3a3a), gpui::rgb(0x2c2c2c))
        } else {
            (gpui::rgb(0xffffff), gpui::rgb(0xd4d4d4))
        };
        Some(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _| paint_checkerboard(bounds, light, dark, window),
            )
            .absolute()
            .left(px(x as f32))
            .top(px(y as f32))
            .w(px(dw as f32))
            .h(px(dh as f32))
            .into_any_element(),
        )
    }

    /// The solid transparency matte (Show Image Background, #447 story 13):
    /// light or dark, painted under the image's on-screen rectangle instead
    /// of the checkerboard. Display-only; the file is never touched.
    /// An open Export sheet whose target flattens previews its matte here
    /// instead (#453).
    fn matte(&self, _: &App) -> Option<gpui::AnyElement> {
        let fill = match (self.export_matte(), self.backdrop) {
            (Some([r, g, b]), _) => {
                gpui::rgb(u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b))
            }
            (None, _) if !self.shows_checkerboard() => return None,
            (None, ImageBackdrop::Checkerboard) => return None,
            (None, ImageBackdrop::Light) => gpui::rgb(0xf5f5f4),
            (None, ImageBackdrop::Dark) => gpui::rgb(0x1c1917),
        };
        let (iw, ih, vw, vh) = self.image_and_view_size();
        let (x, y, dw, dh) = self.zoom.displayed_rect(iw, ih, vw, vh);
        Some(
            div()
                .absolute()
                .left(px(x as f32))
                .top(px(y as f32))
                .w(px(dw as f32))
                .h(px(dh as f32))
                .bg(fill)
                .into_any_element(),
        )
    }

    /// Whether the folder offers another visible image to step to.
    pub(crate) fn has_folder_neighbor(&self, cx: &App) -> bool {
        let hidden = show_hidden_files(cx);
        // Adding, removing or renaming a file updates the folder's own time.
        let modified = self
            .path
            .parent()
            .and_then(|dir| fs::metadata(dir).and_then(|m| m.modified()).ok());
        if let Some(known) = self.neighbor.borrow().as_ref()
            && known.path == self.path
            && known.hidden == hidden
            && Some(known.folder_modified) == modified
        {
            return known.found;
        }
        let found = crate::files::has_image_neighbor(&self.path, hidden);
        *self.neighbor.borrow_mut() = modified.map(|folder_modified| NeighborAnswer {
            path: self.path.clone(),
            hidden,
            folder_modified,
            found,
        });
        found
    }

    /// Show the neighboring image in place: same tab, zoom back to fit.
    /// Refused while the tab holds image edits, keywords or SVG source that
    /// exist nowhere on disk, since loading another file would discard them.
    pub(crate) fn step_folder(
        &mut self,
        step: FolderStep,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<bool, &'static str> {
        let Some(next) = crate::files::image_neighbor(&self.path, show_hidden_files(cx), step)
        else {
            return Ok(false);
        };
        if self.has_unsaved_svg_draft(cx) {
            return Err("Unsaved SVG source edits: Save Copy or Reset first");
        }
        if self.edits.is_dirty() {
            return Err("Unsaved image edits: Save or revert them first");
        }
        if self.keywords.draft.is_dirty() {
            return Err("Unsaved keywords: Save or revert them first");
        }
        if self.svg_split {
            self.svg_split = false;
            window.focus(&self.shell.focus, cx);
        }
        self.zoom = ZoomState::default();
        self.edits = ImageEdits::default();
        self.drag_last = None;
        self.selected_rep = 0;
        self.transport = Transport::default();
        self.rail.collapsed = false;
        self.set_path(next, window, cx);
        cx.emit(Stepped);
        Ok(true)
    }

    #[cfg(test)]
    pub(crate) fn set_svg_draft_for_test(
        &mut self,
        draft: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let editor = self.svg_editor.clone().expect("split open");
        let draft = draft.to_owned();
        editor.update(cx, |state, cx| state.set_text(draft, window, cx));
    }

    /// SVG and DXF tabs draw from `svg_text` at any zoom.
    fn is_vector(&self) -> bool {
        matches!(self.format.as_str(), "SVG" | "DXF")
    }

    pub(crate) fn hidden_layers(&self) -> BTreeSet<String> {
        let off = self.drawing.as_ref().map(|d| d.off_layers());
        off.unwrap_or_default()
            .symmetric_difference(&self.layer_flips)
            .cloned()
            .collect()
    }

    fn toggle_layer(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(layer) = self.drawing.as_ref().and_then(|d| d.layers.get(index)) else {
            return;
        };
        if !self.layer_flips.remove(&layer.name) {
            self.layer_flips.insert(layer.name.clone());
        }
        self.redraw_layers(window, cx);
    }

    /// Re-project the drawing with the current layers and rasterize it off the
    /// main thread. A newer toggle or zoom replaces the pending task.
    fn redraw_layers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(drawing) = &self.drawing else {
            return;
        };
        let svg = drawing.svg(&self.hidden_layers());
        self.svg_text = Some(svg.clone());
        let generation = self.shell.watch.generation();
        self.svg_zoom_debounce = Some(cx.spawn_in(window, async move |weak, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { crate::svg_raster::rasterize_svg(&svg) })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                if !this.shell.watch.fresh(generation) {
                    return;
                }
                match result {
                    Ok(raster) => {
                        this.downscale_target = raster.target;
                        this.is_large = raster.capped;
                        if let Some(old) = this.large_image.replace(raster.image) {
                            cx.drop_image(old, Some(window));
                        }
                    }
                    Err(reason) => this.error = Some(reason),
                }
                this.svg_zoom_debounce = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Unsaved text a conversion should read instead of the file: the SVG
    /// split's draft, or a drawing with its layer choices applied.
    pub(super) fn convert_draft(&self, cx: &App) -> Option<String> {
        if self.drawing.is_some() {
            return (!self.layer_flips.is_empty())
                .then(|| self.svg_text.clone())
                .flatten();
        }
        self.svg_draft(cx)
    }

    /// Layer visibility chips for a drawing.
    fn layer_rail(&self, cx: &Context<Self>) -> Option<gpui::AnyElement> {
        let drawing = self.drawing.as_ref()?;
        let hidden = self.hidden_layers();
        let run = self.shell.workspace_run.clone();
        let entries = drawing.layers.iter().enumerate().map(|(index, layer)| {
            let shown = !hidden.contains(&layer.name);
            let command = Command::Viewer(crate::viewer_commands::ViewerCommand::Image(
                crate::viewer_commands::ImageViewCommand::ToggleDrawingLayer(index),
            ));
            let run = run.clone();
            let name = if layer.name.is_empty() {
                "(unnamed)"
            } else {
                &layer.name
            };
            div()
                .id(("drawing-layer", index))
                .role(Role::CheckBox)
                .aria_label(name.to_string())
                .aria_toggled(shown.into())
                .debug_selector(move || format!("drawing-layer-{index}"))
                .px_2()
                .py_0p5()
                .text_size(px(12.))
                .flex()
                .flex_shrink_0()
                .items_center()
                .cursor_pointer()
                .rounded_sm()
                .border_1()
                .border_color(cx.theme().border)
                .child(format!("{} {name}", if shown { "✓" } else { "○" }))
                .when(shown, |d| d.bg(cx.theme().background))
                .when(!shown, |d| d.text_color(cx.theme().muted_foreground))
                .on_click(move |_, window, cx| {
                    if let Some(run) = &run {
                        run(command, window, cx);
                    }
                })
        });
        Some(
            div()
                .flex_shrink_0()
                .h(px(28.))
                .px_2()
                .border_b_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().muted)
                .flex()
                .items_center()
                .child(
                    div()
                        .id("drawing-layer-rail")
                        .min_w_0()
                        .overflow_x_scroll()
                        .flex()
                        .items_center()
                        .gap_1()
                        .children(entries),
                )
                .into_any_element(),
        )
    }

    /// The SVG source as edited in the split, when it differs from disk.
    pub(super) fn svg_draft(&self, cx: &App) -> Option<String> {
        let editor = self.svg_editor.as_ref().filter(|_| self.svg_split)?;
        let draft = editor.read(cx).value().to_string();
        (Some(&draft) != self.svg_text.as_ref()).then_some(draft)
    }

    fn has_unsaved_svg_draft(&self, cx: &App) -> bool {
        self.svg_editor.as_ref().is_some_and(|editor| {
            let draft = editor.read(cx).value().to_string();
            Some(&draft) != self.svg_text.as_ref() && Some(&draft) != self.svg_saved_draft.as_ref()
        })
    }

    pub fn resource(&self) -> Resource {
        Resource::Media {
            path: self.path.clone(),
            state: MediaState::Image {
                zoom: self.zoom,
                view: self.edits.view(),
                page: self.selected_rep,
                frame: self.transport.paused_frame(),
            },
        }
    }

    fn zoom_label(&self) -> String {
        let scale = self.current_effective_scale();
        let pct = (scale * 100.0).round() as i64;
        if self.zoom.is_fit() {
            format!("{pct}% (Fit)")
        } else if (scale - 1.0).abs() < 0.005 {
            "100% (1:1)".into()
        } else {
            format!("{pct}%")
        }
    }

    pub(super) fn footer_error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub(super) fn footer_notice(&self) -> Option<&str> {
        // #379: blocked-split notices (oversized / non-UTF-8 source) must stay
        // visible even though the split never opened.
        if let Some(notice) = self.svg_footer_notice.as_deref() {
            return Some(notice);
        }
        if self.svg_split {
            if self.svg_preview_stale {
                return Some("Stale preview");
            }
            return Some("SVG Split");
        }
        if self.is_large {
            return Some("Downsampled");
        }
        if let Some(notice) = self.frames_truncated.as_deref() {
            return Some(notice);
        }
        if self.probed && self.animated_source() && self.frames.is_none() {
            return Some("Animation unavailable · first frame");
        }
        None
    }

    pub fn summary(&self) -> omni_core::tab_footer::TabSummary {
        omni_core::tab_footer::TabSummary::Image {
            format: self.format.clone(),
            dimensions: self.dimensions,
            frame_count: self.animation.as_ref().map(|a| a.frame_count),
            representation: self.representation_label(),
            zoom_label: self.zoom_label(),
            file_size: self.file_size,
            has_size: self.file_size > 0 || self.error.is_none(),
        }
    }

    /// The selected representation's rail label (#434), or `None` for
    /// single-representation images so the footer and Inspector stay quiet.
    fn representation_label(&self) -> Option<String> {
        if !image_reps_model::needs_representation_switcher(&self.representations) {
            return None;
        }
        let selected =
            image_reps_model::resolve_representation(&self.representations, self.selected_rep);
        if let ImageRepSlot::TiffPage { compression, .. } = self.representations[selected].slot {
            return Some(format!(
                "Page {}/{} · {}",
                selected + 1,
                self.representations.len(),
                image_reps_model::tiff_compression(compression)
            ));
        }
        Some(self.representations[selected].label())
    }

    /// Current SVG raster target (the planned 2x/zoom-scaled dimensions the
    /// displayed `Arc<RenderImage>` was rasterized at); meaningful only for
    /// loaded SVG tabs.
    #[cfg(test)]
    pub(super) fn svg_raster_target(&self) -> (u32, u32) {
        self.downscale_target
    }

    /// Test visibility for the #379 source-split and live-preview states.
    #[cfg(test)]
    pub(super) fn svg_split_open(&self) -> bool {
        self.svg_split
    }

    /// #733: flip this tab's wrap state for the SVG source editor. Records
    /// the choice for the next split open and applies it to the live editor
    /// without touching its text, drafts or the preview.
    pub(crate) fn set_source_wrap(
        &mut self,
        wrapped: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.svg_wrap = wrapped;
        if let Some(editor) = &self.svg_editor {
            editor.update(cx, |state, cx| state.set_soft_wrap(wrapped, window, cx));
        }
        cx.notify();
    }

    /// Test visibility for the #733 per-tab wrap choice.
    #[cfg(test)]
    pub(super) fn svg_source_wrap(&self) -> bool {
        self.svg_wrap
    }

    /// Test visibility for the #434 representation states.
    #[cfg(test)]
    pub(super) fn representations(&self) -> &[ImageRepresentation] {
        &self.representations
    }

    #[cfg(test)]
    pub(super) fn selected_representation(&self) -> usize {
        self.selected_rep
    }

    #[cfg(test)]
    pub(super) fn svg_split_status(&self) -> Option<&str> {
        self.svg_status.as_deref()
    }

    #[cfg(test)]
    pub(super) fn svg_preview_is_stale(&self) -> bool {
        self.svg_preview_stale
    }

    #[cfg(test)]
    pub(super) fn svg_preview_image(&self) -> Option<&Arc<RenderImage>> {
        self.svg_preview_image.as_ref()
    }

    /// The decoded file, dropped whenever it is saved or reloaded.
    pub(super) fn image_cache(&self) -> &Entity<BoundedTabImageCache> {
        &self.cache
    }

    /// Safe Inspector preview (#378): a loaded SVG tab hands its already
    /// rasterized `Arc<RenderImage>` through so the Inspector never invokes
    /// GPUI's unguarded image loader on SVG files. While loading or in an
    /// error state (including after a reload into an invalid file) it falls
    /// back to the standard `Card` preview.
    pub fn inspector_preview(&self, path: Option<&Path>) -> InspectorPreview {
        if self.is_vector() || self.is_multipage_tiff() {
            let subtitle = self
                .dimensions
                .map(|(w, h)| format!("{w} × {h} px"))
                .unwrap_or_else(|| self.format.clone());
            if self.probed
                && self.error.is_none()
                && let Some(image) = self.large_image.clone()
            {
                return InspectorPreview::RenderImage { image, subtitle };
            }
            return InspectorPreview::Card {
                icon: gpui_component::IconName::Frame,
                badge: self.format.clone(),
                subtitle,
            };
        }
        InspectorPreview::from_summary(path, &self.summary())
    }

    pub fn metadata(&self) -> Vec<(String, String)> {
        let mut rows = vec![
            ("Name".into(), name(&self.path)),
            ("Format".into(), self.format.clone()),
        ];
        if let Some((w, h)) = self.dimensions {
            // The canvas's dimensions: the session's crop/size ops count.
            let (w, h) = self.edits.display_size((w, h));
            rows.push(("Dimensions".into(), format!("{w} × {h} px")));
        }
        if let Some(page) = self.representations.get(self.selected_rep)
            && let ImageRepSlot::TiffPage {
                compression,
                total_pages,
                ..
            } = page.slot
        {
            // The enumeration cap may truncate the rail; the true document
            // total keeps the readout honest (#422 review).
            let total = total_pages
                .map(usize::try_from)
                .transpose()
                .ok()
                .flatten()
                .filter(|&total| total >= self.representations.len())
                .unwrap_or(self.representations.len());
            rows.push((
                "Page".into(),
                format!("{}/{}", self.selected_rep + 1, total),
            ));
            rows.push((
                "Compression".into(),
                image_reps_model::tiff_compression(compression),
            ));
            if let Some(depth) = page.bit_depth {
                rows.push(("Bits per sample".into(), depth.to_string()));
            }
        } else if let Some(label) = self.representation_label() {
            rows.push(("Representation".into(), label));
        }
        if self.file_size > 0 || self.error.is_none() {
            rows.push((
                "Size".into(),
                omni_core::tab_footer::format_bytes_verbose(self.file_size),
            ));
        }
        rows.push(("Zoom".into(), self.zoom_label()));
        if self.is_large {
            rows.push(("Preview".into(), "Downsampled".into()));
        }
        if let Some(label) = exif_orientation_label(self.exif.orientation) {
            rows.push(("Orientation".into(), label.into()));
        }
        if let Some(anim) = &self.animation {
            rows.extend(anim.inspector_rows());
        }
        if let Some(profile_name) = self.effective_profile_name() {
            // The session's tag wins over the embedded one (#451), which in
            // turn wins over the native probe's report.
            rows.push(("Color Profile".into(), profile_name));
        }
        if let Some(native) = &self.native_info {
            rows.extend(
                native
                    .inspector_rows()
                    .into_iter()
                    .filter(|(key, _)| key != "Color Profile"),
            );
        }
        if let Some(svg) = &self.svg_info {
            rows.extend(svg.inspector_rows());
        }
        if let Some(drawing) = &self.drawing {
            rows.extend(drawing.rows(&self.hidden_layers()));
        }
        rows.extend(self.exif.rows.iter().cloned());
        rows.extend(self.exif.report.iter().cloned());
        rows.extend(self.exif.insight.rows.iter().cloned());
        rows.extend(self.read_only_keywords());
        if let Some(selection) = self.selection_readout() {
            rows.push(("Selection".into(), selection));
        }
        rows
    }

    fn image_and_view_size(&self) -> (f64, f64, f64, f64) {
        // #462: the natural size in the chosen 100% unit, so Actual Size
        // and the fit cap land where the scale definition says.
        let unit = self.display_unit;
        let (iw, ih) = self
            .display_dimensions()
            .map(|(w, h)| (f64::from(w) * unit, f64::from(h) * unit))
            .unwrap_or((1.0, 1.0));
        let vw = px_f64(self.viewport_bounds.size.width).max(1.0);
        let vh = px_f64(self.viewport_bounds.size.height).max(1.0);
        (iw, ih, vw, vh)
    }

    fn clamp_current_pan(&mut self) {
        let Some((iw, ih)) = self.display_dimensions() else {
            return;
        };
        let vw = px_f64(self.viewport_bounds.size.width);
        let vh = px_f64(self.viewport_bounds.size.height);
        if vw > 0.0 && vh > 0.0 {
            self.zoom.clamp_pan(iw as f64, ih as f64, vw, vh);
        }
    }

    fn current_effective_scale(&self) -> f64 {
        if self.dimensions.is_none() {
            return self.zoom.scale.unwrap_or(1.0);
        }
        let (iw, ih, vw, vh) = self.image_and_view_size();
        self.zoom.effective_scale(iw, ih, vw, vh)
    }

    /// The image viewer's own command surface, matched exhaustively over
    /// its sub-enum — no wildcard fallthrough over foreign viewer verbs.
    pub fn apply_image_command(
        &mut self,
        cmd: crate::viewer_commands::ImageViewCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::viewer_commands::ImageViewCommand;
        if self.comic_refuses(cmd) {
            return;
        }
        let (iw, ih, vw, vh) = self.image_and_view_size();
        let current = self.current_effective_scale();
        let mut zoomed = false;
        match cmd {
            ImageViewCommand::ZoomIn => {
                self.zoom.zoom_in(current);
                self.zoom.clamp_pan(iw, ih, vw, vh);
                zoomed = true;
            }
            ImageViewCommand::ZoomOut => {
                self.zoom.zoom_out(current);
                self.zoom.clamp_pan(iw, ih, vw, vh);
                zoomed = true;
            }
            ImageViewCommand::ZoomBy(factor) => {
                self.zoom.zoom_by_factor(current, factor);
                self.zoom.clamp_pan(iw, ih, vw, vh);
                zoomed = true;
            }
            ImageViewCommand::ZoomFit => {
                self.zoom.reset_fit();
                zoomed = true;
            }
            ImageViewCommand::ZoomActual => {
                self.zoom.set_actual_size();
                zoomed = true;
            }
            ImageViewCommand::PanLeft => self.zoom.pan_by(PAN_STEP_PX, 0.0, iw, ih, vw, vh),
            ImageViewCommand::PanRight => self.zoom.pan_by(-PAN_STEP_PX, 0.0, iw, ih, vw, vh),
            ImageViewCommand::PanUp => self.zoom.pan_by(0.0, PAN_STEP_PX, iw, ih, vw, vh),
            ImageViewCommand::PanDown => self.zoom.pan_by(0.0, -PAN_STEP_PX, iw, ih, vw, vh),
            ImageViewCommand::ToggleSvgSource => {
                self.toggle_svg_split(window, cx);
                return;
            }
            ImageViewCommand::NextPage | ImageViewCommand::PreviousPage => {
                if self.is_multipage_tiff() {
                    let delta = if cmd == ImageViewCommand::NextPage {
                        1
                    } else {
                        -1
                    };
                    self.select_representation(
                        image_reps_model::step_page(
                            self.selected_rep,
                            delta,
                            self.representations.len(),
                        ),
                        window,
                        cx,
                    );
                }
                return;
            }
            ImageViewCommand::ToggleTiffThumbnails => {
                if self.is_multipage_tiff() {
                    self.rail.collapsed = !self.rail.collapsed;
                    self.rail.reveal(self.selected_rep);
                }
            }
            ImageViewCommand::SelectRepresentation(index) => {
                self.select_representation(index, window, cx);
                return;
            }
            // View turns are edit-session ops (#447): each records an
            // undoable step, reveals the Edit toolbar and dirties the tab.
            // The file itself is only touched by an explicit save.
            ImageViewCommand::RotateViewCw => self.apply_edit(ImageEditOp::RotateCw, window, cx),
            ImageViewCommand::RotateViewCcw => self.apply_edit(ImageEditOp::RotateCcw, window, cx),
            ImageViewCommand::RotateView180 => self.apply_edit(ImageEditOp::Rotate180, window, cx),
            ImageViewCommand::ToggleDrawingLayer(index) => {
                self.toggle_layer(index, window, cx)
            }
            ImageViewCommand::FlipViewHorizontal => {
                self.apply_edit(ImageEditOp::FlipHorizontal, window, cx)
            }
            ImageViewCommand::FlipViewVertical => {
                self.apply_edit(ImageEditOp::FlipVertical, window, cx)
            }
            ImageViewCommand::ToggleEdit => {
                self.editing = !self.editing;
            }
            ImageViewCommand::Undo => {
                if self.edits.undo().is_some() {
                    self.after_history_change();
                }
            }
            ImageViewCommand::Redo => {
                if self.edits.redo().is_some() {
                    self.after_history_change();
                }
            }
            ImageViewCommand::CycleImageBackground => self.backdrop = self.backdrop.cycle(),
            ImageViewCommand::ShowLocationInMaps => {
                self.show_location(cx);
                return;
            }
            ImageViewCommand::RemoveLocationInfo => {
                self.remove_location_info(window, cx);
                return;
            }
            ImageViewCommand::SaveCopy => {
                self.save_copy(cx).detach();
                return;
            }
            ImageViewCommand::RevertToSaved => {
                self.revert_to_saved(window, cx);
                return;
            }
            ImageViewCommand::Export => {
                let png = ExportSettings::for_format(ExportFormat::Png);
                self.open_export_dialog(png, window, cx)
            }
            ImageViewCommand::ExportAsPdf => {
                self.export_as_pdf(window, cx)
            }
            ImageViewCommand::OpenResize => {
                self.open_resize_dialog(window, cx)
            }
            // Adjust Color (#450): the panel previews live over the current
            // pixels; Apply records one undoable step through the same seam
            // as the crop and size commits above.
            ImageViewCommand::OpenAdjustColor => {
                self.open_adjust_panel(window, cx)
            }
            ImageViewCommand::AutoLevels => self.adjust_auto_levels(window, cx),
            ImageViewCommand::ResetAdjustColor => self.adjust_reset(window, cx),
            ImageViewCommand::CommitAdjustColor(adjustments) => {
                // Any commit closes the panel: the preview becomes the
                // recorded edit, so keeping it open would double-apply.
                self.close_adjust_panel(window, cx);
                self.apply_edit(ImageEditOp::AdjustColor(adjustments), window, cx)
            }
            ImageViewCommand::AssignProfile => {
                self.open_profile_picker(
                    crate::viewer_commands::ProfileMode::Assign,
                    cx,
                );
            }
            ImageViewCommand::ConvertProfile => {
                self.open_profile_picker(
                    crate::viewer_commands::ProfileMode::Convert,
                    cx,
                );
            }
            ImageViewCommand::SoftProofProfile => {
                self.open_profile_picker(
                    crate::viewer_commands::ProfileMode::SoftProof,
                    cx,
                );
            }
            ImageViewCommand::ToggleSoftProof => self.toggle_soft_proof(cx),
            ImageViewCommand::CommitProfile { mode, index } => {
                self.commit_profile(mode, index, window, cx)
            }
            ImageViewCommand::Crop => {
                self.close_live_text(cx);
                self.start_crop(window, cx)
            }
            // Markup tools (#454): arming routes canvas drags into markup
            // placement; each placed item is one undoable session step.
            ImageViewCommand::MarkupSelect => self.arm_markup_tool(markup::MarkupTool::Select, window, cx),
            ImageViewCommand::MarkupRectangle => {
                self.arm_markup_tool(markup::MarkupTool::Rectangle, window, cx)
            }
            ImageViewCommand::MarkupOval => {
                self.arm_markup_tool(markup::MarkupTool::Oval, window, cx)
            }
            ImageViewCommand::MarkupLine => {
                self.arm_markup_tool(markup::MarkupTool::Line, window, cx)
            }
            ImageViewCommand::MarkupArrow => {
                self.arm_markup_tool(markup::MarkupTool::Arrow, window, cx)
            }
            ImageViewCommand::MarkupInk => {
                self.arm_markup_tool(markup::MarkupTool::Ink, window, cx)
            }
            ImageViewCommand::MarkupPolygon => {
                self.arm_markup_tool(markup::MarkupTool::Polygon, window, cx)
            }
            ImageViewCommand::MarkupStar => {
                self.arm_markup_tool(markup::MarkupTool::Star, window, cx)
            }
            ImageViewCommand::MarkupBubble => {
                self.arm_markup_tool(markup::MarkupTool::Bubble, window, cx)
            }
            ImageViewCommand::MarkupText => {
                self.arm_markup_tool(markup::MarkupTool::Text, window, cx)
            }
            ImageViewCommand::MarkupLoupe => {
                self.arm_markup_tool(markup::MarkupTool::Loupe, window, cx)
            }
            ImageViewCommand::CancelMarkupTool => {
                self.cancel_markup_tool(cx);
            }
            ImageViewCommand::DeleteMarkupSelection => {
                self.delete_markup_selection(window, cx)
            }
            ImageViewCommand::CycleMarkupColor => self.cycle_markup_color(window, cx),
            ImageViewCommand::SetMarkupColor(index) => self.set_markup_color(index, window, cx),
            ImageViewCommand::SetMarkupFill(index) => self.set_markup_fill(index, window, cx),
            ImageViewCommand::SetMarkupWidth(width) => self.set_markup_width(width, window, cx),
            ImageViewCommand::SetMarkupTextSize(size) => {
                self.set_markup_text_size(size, window, cx)
            }
            verb @ (ImageViewCommand::CycleMarkupFill
            | ImageViewCommand::CycleMarkupWidth
            | ImageViewCommand::CycleMarkupTextSize) => {
                self.restyle_markup_selection(verb, window, cx)
            }
            ImageViewCommand::EditMarkupText => self.edit_markup_text(window, cx),
            ImageViewCommand::AddSignature => self.open_signature_picker(cx),
            ImageViewCommand::PlaceSignature(index) => self.place_signature(index, window, cx),
            // Crop and size commits (#448): each records one undoable step
            // in the edit session, exactly like the view turns above.
            ImageViewCommand::ApplyCrop { x, y, width, height } => {
                self.commit_crop(
                    omni_core::media_transforms::CropRect {
                        x,
                        y,
                        width,
                        height,
                    },
                    window,
                    cx,
                );
            }
            ImageViewCommand::ResizeTo {
                width,
                height,
                resample,
                dpi,
            } => self.commit_resize(width, height, resample, dpi, window, cx),
            ImageViewCommand::CycleCropAspect => self.cycle_crop_aspect(cx),
            // Selection tools (#449). Arming and the pure verbs touch no
            // pixels; Cut/Delete record one undoable ClearSelection step
            // each, and Crop to Selection rides the #448 crop seam.
            ImageViewCommand::SelectRectangle => {
                self.start_selection(selection::SelectionTool::Rectangle, window, cx)
            }
            ImageViewCommand::SelectEllipse => {
                self.start_selection(selection::SelectionTool::Ellipse, window, cx)
            }
            ImageViewCommand::SelectLasso => {
                self.start_selection(selection::SelectionTool::Lasso, window, cx)
            }
            ImageViewCommand::SelectSmartLasso => {
                self.start_selection(selection::SelectionTool::SmartLasso, window, cx)
            }
            ImageViewCommand::SelectInstantAlpha => {
                self.start_selection(selection::SelectionTool::InstantAlpha, window, cx)
            }
            ImageViewCommand::InvertSelection => self.invert_selection(cx),
            ImageViewCommand::DeselectSelection => {
                if !self.dismiss_live_text(cx) {
                    self.cancel_markup_tool(cx);
                    self.deselect(cx);
                }
            }
            ImageViewCommand::DeleteSelection => self.delete_selection(window, cx),
            ImageViewCommand::CopySelection => self.copy_selection(false, window, cx),
            ImageViewCommand::CutSelection => self.copy_selection(true, window, cx),
            ImageViewCommand::CropToSelection => self.crop_to_selection(window, cx),
            ImageViewCommand::ZoomToSelection => {
                let Some(selection) = &self.selection.committed else {
                    return;
                };
                let Some(dims) = self.display_dimensions() else {
                    return;
                };
                let bounds = selection.bounds(dims);
                let unit = self.display_unit;
                self.zoom.zoom_to_rect(
                    f64::from(bounds.x) * unit,
                    f64::from(bounds.y) * unit,
                    f64::from(bounds.width) * unit,
                    f64::from(bounds.height) * unit,
                    iw,
                    ih,
                    vw,
                    vh,
                );
                zoomed = true;
            }
            ImageViewCommand::ToggleLoupe => self.toggle_loupe(window, cx),
            ImageViewCommand::TogglePlayback => {
                if self.is_animated() {
                    self.transport.playing = !self.transport.playing;
                }
            }
            ImageViewCommand::SelectFrame(index) => {
                if let Some(frames) = &self.frames {
                    self.transport.jump(index, frames.frame_count());
                    self.rail.reveal(self.transport.frame);
                }
            }
            ImageViewCommand::ToggleFrameStrip => {
                if self.is_animated() {
                    self.rail.collapsed = !self.rail.collapsed;
                    self.rail.reveal(self.transport.frame);
                }
            }
            ImageViewCommand::NextFrame => self.step_frame(1),
            ImageViewCommand::PreviousFrame => self.step_frame(-1),
            // These run in the shell: stepping updates the session record,
            // copying reports through the toast pill.
            ImageViewCommand::NextImage
            | ImageViewCommand::PreviousImage
            | ImageViewCommand::CopyImage
            | ImageViewCommand::ExportCurrentPage
            | ImageViewCommand::ExportAllPages
            | ImageViewCommand::ExportCurrentFrame
            | ImageViewCommand::ExportAllFrames
            | ImageViewCommand::ConvertAnimation
            | ImageViewCommand::ExportWith(_)
            // Save Image rides `Workspace::save`'s TabEdits path; the shell
            // intercepts it before this view surface ever sees it.
            | ImageViewCommand::SaveEdits
            // Vision runs ride the shell too, which owns the pill (#452).
            | ImageViewCommand::RemoveBackground
            | ImageViewCommand::ToggleLiveText => return,
            ImageViewCommand::SelectAllText => self.select_all_live_text(cx),
            ImageViewCommand::CopyText => self.copy_live_text(cx),
            // Transform presets run at the workspace level (background executor
            // + toast pill); they never reach the viewer's zoom/pan surface.
            ImageViewCommand::ConvertToPng
            | ImageViewCommand::ConvertToJpeg
            | ImageViewCommand::ConvertToWebP
            | ImageViewCommand::Resize50
            | ImageViewCommand::Resize25
            | ImageViewCommand::Rotate90Cw
            | ImageViewCommand::Rotate90Ccw
            | ImageViewCommand::Rotate180
            | ImageViewCommand::CropSquare
            | ImageViewCommand::StripMetadata
            | ImageViewCommand::Compress => {}
        }
        // Shortcuts/palette zoom changes replan the SVG raster in the
        // background (debounced; the scheduler no-ops when the target barely
        // moved or the tab is not a loaded SVG).
        if zoomed {
            self.schedule_svg_rescale(window, cx);
        }
        cx.notify();
    }

    // --- Image edit session (#447) ---

    /// The edit session, for jobs that write the shown pixels elsewhere.
    pub(crate) fn session_edits(&self) -> ImageEdits {
        self.edits.clone()
    }

    /// Whether unsaved image edits exist; drives the tab-strip dot, close
    /// prompts and preview replacement through [`TabEdits`].
    pub fn is_dirty(&self) -> bool {
        self.edits.is_dirty() || self.keywords.draft.is_dirty()
    }

    /// The last session notice, for tests and the footer.
    #[cfg(test)]
    pub(crate) fn edit_notice_text(&self) -> Option<String> {
        self.edit_notice.clone()
    }

    /// Whether interactive pixel edits (crop, Adjust Size) apply: a loaded
    /// static raster in a format the session can save in place, so a
    /// recorded op always has an honest save path. The cheap probe covers
    /// the animated GIF/WebP case; the save path re-checks APNG bytes.
    fn can_edit_pixels(&self) -> bool {
        self.probed
            && self.error.is_none()
            && self.dimensions.is_some()
            && !self.svg_split
            && !self.is_multipage_tiff()
            && !self.animated_source()
            && matches!(save_plan(&self.format, false), SavePlan::InPlace)
    }

    /// Whether edit history exists to undo (the global ⌘Z mapping gates on
    /// this, so a viewer without edits keeps the ordinary editor dispatch).
    pub fn can_undo(&self) -> bool {
        self.edits.can_undo()
    }

    /// Whether undone edits exist to redo.
    pub fn can_redo(&self) -> bool {
        self.edits.can_redo()
    }

    /// Record one edit (turn, crop or size change): reveal the Edit toolbar,
    /// update the canvas in place, and promote a preview tab on the first
    /// edit so opening another file never silently discards it. No-op edits
    /// (a full-image crop, a resample to the current pixels) are never
    /// recorded, so the session only dirties for real work.
    fn apply_edit(&mut self, op: ImageEditOp, window: &mut Window, cx: &mut Context<Self>) {
        let Some(base) = self.dimensions else {
            return;
        };
        // The op lands on the image as currently shown, so the no-op check
        // runs against the displayed size and carried resolution.
        let size = self.edits.display_size(base);
        if op
            .clone()
            .is_noop(size, self.edits.dpi_override().unwrap_or(DEFAULT_IMAGE_DPI))
        {
            return;
        }
        let was_dirty = self.edits.is_dirty();
        self.editing = true;
        self.edit_notice = None;
        self.edits.apply(op);
        self.after_history_change();
        if !was_dirty
            && let Some(id) = self.tab_id
            && let Some(run) = self.shell.workspace_run.clone()
        {
            // The dispatch reaches back into the workspace, so it runs after
            // this update returns.
            window.defer(cx, move |window, cx| {
                run(Command::PromoteTab(id), window, cx)
            });
        }
    }

    /// Commit a crop drawn on the canvas (#448): the rectangle is in the
    /// displayed image's own pixels, which is exactly the space the op
    /// lands in, so it records as-is.
    fn commit_crop(
        &mut self,
        rect: omni_core::media_transforms::CropRect,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_crop(cx);
        self.apply_edit(ImageEditOp::Crop { rect }, window, cx);
    }

    /// Commit an Adjust Size sheet (#448): a resample to the given pixel
    /// dimensions, or — when the sheet said pixels stay — a resolution-only
    /// change the file's format must be able to carry.
    fn commit_resize(
        &mut self,
        width: u32,
        height: u32,
        resample: bool,
        dpi: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_resize_dialog(window, cx);
        if !resample && !omni_core::image_edit::resolution_writable(&self.format) {
            self.edit_notice = Some(
                "This format can't carry a resolution — turn Resample on to change the pixels"
                    .into(),
            );
            cx.notify();
            return;
        }
        if omni_core::media_transforms::exceeds_pixel_cap(u64::from(width), u64::from(height)) {
            self.edit_notice =
                Some("Image exceeds the 50-megapixel transform limit; not resized".into());
            cx.notify();
            return;
        }
        self.apply_edit(
            ImageEditOp::Resize {
                width,
                height,
                resample,
                dpi,
            },
            window,
            cx,
        );
    }

    /// The honest refusal for an in-place save, or `None` when the source
    /// may be rewritten: animated sources (including APNG, which the GIF/
    /// WebP probe never sees) and decode-only formats must not be silently
    /// flattened or re-encoded, and a multi-page TIFF would lose its pages.
    fn save_blocker(&self) -> Option<String> {
        if self.is_multipage_tiff() {
            return Some(
                "A multi-page TIFF can't be saved in place without flattening its pages — use Save Image Copy".into(),
            );
        }
        if self.edits.removes_background() && !omni_core::image_edit::alpha_writable(&self.format) {
            return Some(format!(
                "{} can't hold transparency — use Save Image Copy or Export",
                self.format
            ));
        }
        let animated = self.animated_source() || self.animated_png();
        match save_plan(&self.format, animated) {
            SavePlan::InPlace => None,
            SavePlan::CopyOnly { reason } => {
                Some(format!("{reason} — use Save Image Copy or Export"))
            }
        }
    }

    /// Whether the file is an animated PNG: the animation probe covers GIF
    /// and WebP only, so PNG chunk headers are scanned up to `IDAT` for
    /// `acTL` without reading pixel payloads.
    fn animated_png(&self) -> bool {
        self.format == "PNG" && png_file_is_animated(&self.path)
    }

    /// Explicit save (⌘S / Save Image, #447): decode the file's current
    /// pixels off the main thread, fold the session's edits in (turns, crop,
    /// size, plus a resolution override when the format can carry one), and
    /// publish the bytes through the shared save flow — conflict-checked
    /// against the opened stamp, staged to a no-clobber temp, re-checked,
    /// then renamed atomically, so an external change is never overwritten.
    /// On success the saved view becomes the new on-disk baseline and the
    /// session starts over clean.
    pub fn save_edits(&mut self, cx: &mut Context<Self>) -> Task<Result<(), String>> {
        if !self.edits.is_dirty() {
            return if self.keywords.draft.is_dirty() {
                self.save_keywords(cx)
            } else {
                Task::ready(Ok(()))
            };
        }
        if let Some(reason) = self.save_blocker() {
            self.edit_notice = Some(reason.clone());
            cx.notify();
            return Task::ready(Err(reason));
        }
        let expected = self.shell.watch.observed();
        let path = self.path.clone();
        let edits = self.edits.clone();
        let format = self.format.clone();
        let embedded = self.embedded_profile.clone();
        let words = self.keywords.draft.list().to_vec();
        let words_changed = self.keywords.draft.is_dirty();
        let plan = crate::save_flow::SavePlan::new(
            "Saving image…".into(),
            "The image tab moved while saving".into(),
            "The image tab closed while saving".into(),
        );
        self.shell.run_save(
            cx,
            |this| &mut this.shell,
            expected,
            plan,
            move || {
                let source = omni_core::media_transforms::decode_upright(&path)
                    .map_err(crate::save_flow::SaveFailure::failed)?;
                let edited = edits.apply_to_pixels(source, 1.0);
                encode_edited_bytes(
                    &path,
                    edited,
                    &format,
                    &edits,
                    embedded.as_ref(),
                    &words,
                    words_changed,
                )
            },
            |this, cx, result| match result {
                Ok(outcome) => {
                    this.finish_in_place_save(outcome, cx);
                    Ok(())
                }
                Err(failure) => {
                    let message = failure.message();
                    this.edit_notice = Some(message.clone());
                    Err(message)
                }
            },
        )
    }

    #[cfg(test)]
    pub(crate) fn dimensions_for_test(&self) -> (u32, u32) {
        self.dimensions.expect("probed")
    }

    #[cfg(test)]
    pub(crate) fn forget_pane_for_test(&mut self, cx: &mut Context<Self>) {
        self.viewport_bounds = Default::default();
        cx.notify();
    }

    /// The decoded canvas picture's size and its first pixel as RGB.
    #[cfg(test)]
    pub(crate) fn canvas_for_test(&self, cx: &mut Context<Self>) -> Option<((u32, u32), [u8; 3])> {
        let image = self
            .cache
            .update(cx, |cache, _| cache.poll_loaded())?
            .ok()?;
        let size = image.size(0);
        let bgra = image.as_bytes(0)?;
        let size = (size.width.0 as u32, size.height.0 as u32);
        Some((size, [bgra[2], bgra[1], bgra[0]]))
    }

    /// Adopt a completed in-place save: the written pixels are the new
    /// baseline, so the session composes away and the dimensions become
    /// exactly what the canvas showed at save time, and every stale decoded
    /// cache is dropped (the save runs outside a window, so the drops carry
    /// no window either).
    fn finish_in_place_save(
        &mut self,
        outcome: crate::save_flow::SaveOutcome,
        cx: &mut Context<Self>,
    ) {
        self.file_size = outcome.stamp.len;
        let saved = self.dimensions.map(|dims| self.edits.display_size(dims));
        // The written file carries the session's tag now (#451): it is the
        // embedded profile a fresh probe would read out.
        if let Some((name, data)) = self.edits.session_profile() {
            self.embedded_profile = Some((name.to_owned(), data.to_vec()));
        } else if self.embedded_profile.is_some() {
            // A formerly tagged file was honestly re-tagged sRGB.
            if let Some(srgb) = omni_core::image_colorsync::srgb_icc_data() {
                self.embedded_profile = Some(("sRGB".into(), srgb));
            }
        }
        self.edits.mark_saved();
        self.adopt_saved_metadata(&outcome.bytes);
        self.dpi = omni_core::presentation::dpi_from_bytes(&outcome.bytes);
        self.crop = None;
        // The written pixels are upright: turning them by the old EXIF
        // orientation again would show them sideways.
        self.exif.orientation = 1;
        self.resize_debounce = None;
        if let Some(saved) = saved {
            self.dimensions = Some(saved);
            self.is_large = saved.0 > LARGE_IMAGE_LIMIT || saved.1 > LARGE_IMAGE_LIMIT;
            // Makes the next render decode a downscaled preview again.
            self.downscale_target = (0, 0);
        }
        self.edit_notice = Some("Saved".into());
        self.cache.update(cx, |cache, cx| {
            cache.set_orientation(1);
            cache.clear(None, cx);
        });
        if let Some(old) = self.large_image.take() {
            cx.drop_image(old, None);
        }
        if let Some(image) = self.turned.take().and_then(|turned| turned.image) {
            cx.drop_image(image, None);
        }
        self.drop_frames(None, cx);
        self.clamp_current_pan();
    }

    /// Save Copy (#447): the session's pixels into a never-overwriting
    /// `-edited` sibling in the source's own format. The original file and
    /// the session's dirty state stay untouched. A multi-page TIFF copies
    /// the edited current page as a single-image sibling — the honest
    /// escape hatch its in-place save points at.
    pub fn save_copy(&mut self, cx: &mut Context<Self>) -> Task<Result<(), String>> {
        if !self.edits.is_dirty() && self.keywords.draft.is_dirty() {
            return self.save_keywords_copy(cx);
        }
        let words = self.keywords.draft.list().to_vec();
        let words_changed = self.keywords.draft.is_dirty();
        let animated = self.animated_source();
        let flattens =
            self.edits.removes_background() && !omni_core::image_edit::alpha_writable(&self.format);
        let result = || -> Result<PathBuf, String> {
            match save_plan(&self.format, animated) {
                SavePlan::InPlace => {}
                SavePlan::CopyOnly { reason } => return Err(reason.to_owned()),
            }
            if flattens {
                omni_core::media_transforms::edited_png_copy_path(&self.path)
            } else {
                omni_core::media_transforms::edited_copy_path(&self.path)
            }
            .ok_or_else(|| "This source has no writable sibling format".to_owned())
        }();
        let destination = match result {
            Ok(destination) => destination,
            Err(reason) => {
                self.edit_notice = Some(format!("{reason} — use Export"));
                cx.notify();
                return Task::ready(Err(reason));
            }
        };
        self.edit_notice = Some("Saving copy…".into());
        cx.notify();
        let path = self.path.clone();
        let edits = self.edits.clone();
        let out_format = if flattens {
            "PNG".to_owned()
        } else {
            self.format.clone()
        };
        let embedded = self.embedded_profile.clone();
        // A multi-page TIFF's session edits belong to the page on screen, so
        // the copy carries that one page's edited pixels — the same "shown
        // view, source untouched" semantics as an animation frame copy.
        let page_slot = self
            .is_multipage_tiff()
            .then(|| self.representations[self.selected_rep].slot);
        let dest = destination.clone();
        let managed = omni_core::jobs::Job::new(
            omni_core::jobs::JobKind::Convert,
            omni_core::jobs::ConcurrencyClass::CpuBounded,
            "Save Copy",
            vec![path],
            move |ctx, source_path| {
                ctx.check()?;
                let source = match page_slot {
                    Some(slot) => decode_representation(source_path, slot, None)
                        .map(DynamicImage::into_rgba8)?,
                    None => omni_core::media_transforms::decode_upright(source_path)?,
                };
                ctx.check()?;
                let edited = edits.apply_to_pixels(source, 1.0);
                omni_core::media_transforms::plan_export(&dest, edited.dimensions())?;
                let bytes = encode_edited_bytes(
                    source_path,
                    edited,
                    &out_format,
                    &edits,
                    embedded.as_ref(),
                    &words,
                    words_changed,
                )
                .map_err(|failure| failure.message())?;
                ctx.check()?;
                let stage = omni_core::jobs::JobStage::beside(&dest).map_err(|e| e.to_string())?;
                let staged = stage.file("copy");
                fs::write(&staged, &bytes).map_err(|e| e.to_string())?;
                ctx.publish(&staged, &dest, omni_core::jobs::Collision::Refuse)
                    .map_err(|e| {
                        if e.contains("already exists") {
                            format!(
                                "Refusing to overwrite an existing output: {}",
                                dest.display()
                            )
                        } else {
                            e
                        }
                    })?;
                ctx.completion_message(format!("Saved copy · {}", name(&dest)));
                Ok(())
            },
        );
        let (_, rx) = crate::jobs::JobManager::global(cx)
            .update(cx, |jobs, cx| jobs.submit_observed(managed, cx));
        cx.spawn(async move |weak, cx| {
            let outcome = match rx.await {
                Ok(outcome) => outcome,
                Err(_) => return Err("Export cancelled".to_owned()),
            };
            let copy_result = match outcome.state {
                omni_core::jobs::JobState::Succeeded => {
                    Ok(outcome.outputs.into_iter().next().unwrap_or(destination))
                }
                omni_core::jobs::JobState::Cancelled => Err("Export cancelled".to_owned()),
                _ => Err(outcome
                    .first_error
                    .unwrap_or_else(|| "Copy failed".to_owned())),
            };
            let result = crate::import_copy::place_copy(copy_result, cx).await;
            let ret = result.as_ref().map(|_| ()).map_err(|e: &String| e.clone());
            let _ = weak.update(cx, |this, cx| {
                this.edit_notice = Some(match &result {
                    Ok(destination) => format!("Saved copy · {}", name(destination)),
                    Err(reason) => format!("Copy failed · {reason}"),
                });
                cx.notify();
            });
            ret
        })
    }

    /// Revert to Saved (#447): confirmed when dirty, then the session's
    /// unsaved edits are discarded and the tab re-decodes the file from
    /// disk — the file itself never changed during the session.
    fn revert_to_saved(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_dirty() {
            return;
        }
        let response = window.prompt(
            gpui::PromptLevel::Warning,
            "Revert to Saved?",
            Some("Discard all unsaved image edits and reload the image from disk."),
            &["Revert", "Cancel"],
            cx,
        );
        let generation = self.shell.watch.generation();
        cx.spawn_in(window, async move |weak, cx| {
            if let Ok(0) = response.await {
                let _ = weak.update_in(cx, |this, w, cx| {
                    if this.shell.watch.fresh(generation) {
                        this.edits.revert();
                        this.keywords.draft.revert();
                        this.after_history_change();
                        this.edit_notice = None;
                        this.reload(w, cx);
                    }
                });
            }
        })
        .detach();
    }

    /// Switch to the embedded representation at `index` (#434): re-decode
    /// off the main thread through the seam (a container frame by index, or
    /// an auxiliary member as grayscale), then adopt its dimensions live —
    /// footer and Inspector follow on the next frame. The watch generation
    /// guard drops stale decodes across reloads; the source file is never
    /// modified.
    fn select_representation(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.representations.is_empty() {
            return;
        }
        let selected = image_reps_model::resolve_representation(&self.representations, index);
        if selected == self.selected_rep {
            return;
        }
        let rep_slot = self.representations[selected].slot;
        let rep_dims = (
            self.representations[selected].width,
            self.representations[selected].height,
        );
        // The seam decodes upright pixels, so oversized representations
        // report their dimensions swapped for sideways orientations, like
        // the probe (TIFF documents carry no orientation and swap nothing).
        let sideways = !self.is_multipage_tiff() && self.exif.orientation >= 5;
        let rep_dims = if sideways {
            (rep_dims.1, rep_dims.0)
        } else {
            rep_dims
        };
        self.selected_rep = selected;
        if self.is_multipage_tiff() {
            self.resize_debounce = None;
            self.drop_turned(window, cx);
            if let Some(old) = self.large_image.take() {
                cx.drop_image(old, Some(window));
            }
            // A comic page's size is only known once it is decoded.
            if rep_dims.0 > 0 {
                self.dimensions = Some(rep_dims);
            }
            self.error = None;
            self.rail.reveal(selected);
            cx.emit(Stepped);
            cx.notify();
        }
        let generation = self.shell.watch.generation();
        let path = self.path.clone();
        let rep_is_large = rep_dims.0 > LARGE_IMAGE_LIMIT || rep_dims.1 > LARGE_IMAGE_LIMIT;
        let max_dim = rep_is_large.then(|| {
            self.downscale_target
                .0
                .max(self.downscale_target.1)
                .max(2048)
        });
        let work = cx.background_executor().spawn(async move {
            decode_representation(&path, rep_slot, max_dim).map(|decoded| {
                let rgba = decoded.into_rgba8();
                let dims = if rep_is_large {
                    rep_dims
                } else {
                    rgba.dimensions()
                };
                (dims, rgba_to_render_image(rgba))
            })
        });
        cx.spawn_in(window, async move |weak, cx| {
            let decoded = work.await;
            let _ = weak.update_in(cx, |this, window, cx| {
                // A reload bumped the generation or another switch already
                // superseded this one: drop the result.
                if !this.shell.watch.fresh(generation) || this.selected_rep != selected {
                    return;
                }
                match decoded {
                    Ok((dimensions, image)) => {
                        this.dimensions = Some(dimensions);
                        this.is_large = rep_is_large;
                        this.is_native_decoded = true;
                        this.clamp_current_pan();
                        if let Some(old) = this.large_image.replace(image) {
                            cx.drop_image(old, Some(window));
                        }
                        this.error = None;
                    }
                    Err(reason) => {
                        this.error = Some(reason);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn toggle_svg_split(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // While loading, the format and text still describe the previous file.
        if self.format != "SVG" || (!self.probed && !self.svg_split) {
            return;
        }
        if self.svg_split {
            self.svg_split = false;
            self.svg_render_task = None;
            self.svg_footer_notice = None;
            self.svg_status = None;
            window.focus(&self.shell.focus, cx);
            cx.notify();
            return;
        }
        // Source-split gate (#379): prefer the already-inspected text, but
        // never open a blank editor silently — oversized or non-UTF-8 sources
        // surface a clear notice instead.
        let initial = if let Some(text) = self.svg_text.clone() {
            if text.len() as u64 > MAX_SVG_SPLIT_BYTES {
                self.block_svg_split(&Self::svg_split_oversized_notice(text.len() as u64), cx);
                return;
            }
            Some(text)
        } else {
            match fs::metadata(&self.path) {
                Ok(m) if m.len() > MAX_SVG_SPLIT_BYTES => {
                    self.block_svg_split(&Self::svg_split_oversized_notice(m.len()), cx);
                    return;
                }
                Ok(_) => {}
                Err(err) => {
                    self.block_svg_split(
                        &format!(
                            "Source view unavailable: {}",
                            crate::file_watch::short_error(&err.to_string(), "file cannot be read")
                        ),
                        cx,
                    );
                    return;
                }
            }
            match fs::read_to_string(&self.path) {
                Ok(text) => Some(text),
                Err(_) => {
                    self.block_svg_split(
                        "Source view unavailable: file is not valid UTF-8 text",
                        cx,
                    );
                    return;
                }
            }
        };
        let initial = initial.unwrap_or_default();
        if self.svg_editor.is_none() {
            let text_for_editor = initial.clone();
            let editor = cx.new(|cx| {
                let mut state = editor_state("xml", window, cx)
                    .line_number(true)
                    // #733: the source starts wrapped, or as the tab chose.
                    .soft_wrap(self.svg_wrap);
                state.set_text(text_for_editor, window, cx);
                fit_tabs(&mut state, DEFAULT_INDENT, cx);
                state
            });
            let sub = cx.subscribe_in(&editor, window, |this, input, event, window, cx| {
                if matches!(event, InputEvent::Change) {
                    input.update(cx, |state, cx| fit_tabs(state, DEFAULT_INDENT, cx));
                    let draft = input.read(cx).value().to_string();
                    this.schedule_svg_live_preview(draft, window, cx);
                }
            });
            self.svg_editor = Some(editor);
            self.svg_editor_sub = Some(sub);
        }
        self.svg_split = true;
        self.svg_status = None;
        self.schedule_svg_live_preview(initial, window, cx);
        cx.notify();
    }

    /// Refuse to open the source split (#379): keep the viewer closed, surface
    /// the reason in both the split status slot and the tab footer notice, and
    /// leave the original file untouched.
    fn block_svg_split(&mut self, notice: &str, cx: &mut Context<Self>) {
        self.svg_status = Some(notice.to_string());
        self.svg_footer_notice = Some(notice.to_string());
        cx.notify();
    }

    fn svg_split_oversized_notice(len: u64) -> String {
        format!(
            "Source view unavailable: file is {} bytes, above the {} MiB source-split limit",
            len,
            MAX_SVG_SPLIT_BYTES / (1024 * 1024)
        )
    }

    pub(super) fn reset_svg_source(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let initial = self
            .svg_text
            .clone()
            .or_else(|| fs::read_to_string(&self.path).ok())
            .unwrap_or_default();
        if let Some(editor) = &self.svg_editor {
            let text = initial.clone();
            editor.update(cx, |state, cx| state.set_text(text, window, cx));
        }
        self.svg_status = Some("Reset to disk source".into());
        self.schedule_svg_live_preview(initial, window, cx);
        cx.notify();
    }

    fn save_svg_copy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = &self.svg_editor else {
            return;
        };
        let draft = editor.read(cx).value().to_string();
        let source = self.path.clone();
        let saved = draft.clone();
        let work = cx
            .background_executor()
            .spawn(async move { write_svg_copy_exclusive(&source, &draft) });
        cx.spawn_in(window, async move |weak, cx| {
            let result = work.await;
            let _ = weak.update(cx, |this, cx| {
                if result.is_ok() {
                    this.svg_saved_draft = Some(saved);
                }
                this.svg_status = Some(match result {
                    Ok(out) => format!("Saved copy: {}", name(&out)),
                    Err(err) => {
                        crate::save_flow::log_error(&this.path, &err);
                        format!("Save copy failed: {err}")
                    }
                });
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn schedule_svg_live_preview(
        &mut self,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let info = inspect_svg(&text);
        if let Some(err) = &info.xml_error {
            self.svg_footer_notice = Some(format!("XML error line {}", err.line));
            self.svg_status = Some(format!(
                "Line {}, col {}: {}",
                err.line, err.col, err.message
            ));
            self.svg_info = Some(info);
            self.svg_preview_stale = true;
            self.svg_render_task = None;
            cx.notify();
            return;
        }
        self.svg_footer_notice = None;
        self.svg_info = Some(info);
        let generation = self.shell.watch.generation();
        self.svg_render_task = Some(cx.spawn_in(window, async move |weak, cx| {
            // Executor timer (not a real-time `smol::Timer`) so tests can drive
            // the debounce deterministically via the test dispatcher clock.
            cx.background_executor()
                .timer(Duration::from_millis(150))
                .await;
            // #379: live previews go through the same safe rasterizer as the
            // main viewer — bounded raster-target planner, `xmlns` normalized
            // in memory, external hrefs blocked — never GPUI's unguarded SVG
            // image loader.
            let rendered = cx
                .background_executor()
                .spawn(async move { crate::svg_raster::rasterize_svg(&text) })
                .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                if !this.shell.watch.fresh(generation) || !this.svg_split {
                    if let Ok(raster) = rendered {
                        cx.drop_image(raster.image, Some(window));
                    }
                    return;
                }
                match rendered {
                    Ok(raster) => {
                        this.dimensions = Some(raster.logical);
                        this.clamp_current_pan();
                        if let Some(old) = this.svg_preview_image.replace(raster.image) {
                            cx.drop_image(old, Some(window));
                        }
                        this.svg_preview_stale = false;
                        if this
                            .svg_status
                            .as_deref()
                            .is_some_and(|s| s.starts_with("Line ") || s.starts_with("Render "))
                        {
                            this.svg_status = None;
                        }
                    }
                    Err(reason) => {
                        this.svg_preview_stale = true;
                        this.svg_status = Some(format!("Render error: {reason}"));
                    }
                }
                this.svg_render_task = None;
                cx.notify();
            });
        }));
    }

    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.loupe.invalidate(Some(window), cx);
        self.shell.watch.bump();
        let generation = self.shell.watch.generation();
        if self.resize_focused(window, cx) {
            window.focus(&self.shell.focus, cx);
        }
        self.resize_dialog = None;
        self.close_export_dialog(window, cx);
        // A reload replaces the pixels the panel previews over, so the
        // draft no longer means what it showed (#450); closing is the safe
        // outcome (the draft was never committed).
        self.adjust = None;
        self.profile_picker = None;
        self.crop = None;
        self.drop_turned(window, cx);
        self.probed = false;
        // A reload restarts the loading clock (#776): a stale one
        // would flash "Loading…" on the first frame.
        self.shell.load.loading_since = None;
        self.rail.clear(cx);
        self.representations.clear();
        self.error = None;
        self.dimensions = None;
        self.animation = None;
        // A paused frame survives the reload (and restores a session); the
        // probe clamps it to the new frame count.
        self.transport = Transport::restored(self.transport.paused_frame());
        self.drop_frames(Some(window), cx);
        self.frame_shown_at = None;
        self.frame_wake = None;
        self.resize_debounce = None;
        self.svg_render_task = None;
        self.svg_zoom_debounce = None;
        if !self.svg_split {
            self.svg_editor = None;
            self.svg_editor_sub = None;
            if let Some(old) = self.svg_preview_image.take() {
                cx.drop_image(old, Some(window));
            }
            self.svg_preview_stale = false;
            self.svg_status = None;
            self.svg_footer_notice = None;
        }
        if let Some(old) = self.large_image.take() {
            cx.drop_image(old, Some(window));
        }
        self.cache.update(cx, |c, cx| c.clear(Some(window), cx));

        let path = self.path.clone();
        let target = downscale_target_for_bounds(self.viewport_bounds);
        let page = self.selected_rep;
        if detect_image_format(&path) == Some("DXF") {
            let preview_path = path.clone();
            let preview_work = cx.background_executor().spawn(async move {
                let meta = fs::metadata(&preview_path).ok()?;
                if !meta.is_file() || meta.len() <= omni_core::cad::PREVIEW_THRESHOLD_BYTES {
                    return None;
                }
                let preview = omni_core::cad::preview_bounds(&preview_path).ok()?;
                let svg = preview.svg();
                let raster = crate::svg_raster::rasterize_svg(&svg).ok()?;
                Some((meta.len(), svg, raster))
            });
            cx.spawn_in(window, async move |weak, cx| {
                let Some((file_size, svg, raster)) = preview_work.await else {
                    return;
                };
                let _ = weak.update_in(cx, |this, window, cx| {
                    if !this.shell.watch.fresh(generation) || this.probed {
                        cx.drop_image(raster.image, Some(window));
                        return;
                    }
                    this.file_size = file_size;
                    this.format = "DXF".to_owned();
                    this.is_large = raster.capped;
                    this.is_native_decoded = true;
                    this.dimensions = Some(raster.logical);
                    this.clamp_current_pan();
                    this.downscale_target = raster.target;
                    this.svg_text = Some(svg);
                    if let Some(old) = this.large_image.replace(raster.image) {
                        cx.drop_image(old, Some(window));
                    }
                    this.error = None;
                    cx.notify();
                });
            })
            .detach();
        }
        let work = cx
            .background_executor()
            .spawn(async move { probe_image_page(&path, target, page) });
        // #462: the file's recorded resolution travels with the probe, so
        // the printout scale definition has an honest dpi on every reload.
        let dpi_path = self.path.clone();
        let dpi_work = cx
            .background_executor()
            .spawn(async move { omni_core::presentation::image_dpi(&dpi_path) });

        self.load_task = Some(cx.spawn_in(window, async move |weak, cx| {
            let (outcome, dpi) = futures::future::join(work, dpi_work).await;
            let _ = weak.update_in(cx, |this, window, cx| {
                if !this.shell.watch.fresh(generation) {
                    if let Ok(
                        ProbedImage::Large { image, .. }
                        | ProbedImage::NativeDecoded { image, .. }
                        | ProbedImage::Svg { image, .. }
                        | ProbedImage::Animation { frames: image, .. },
                    ) = outcome.result
                    {
                        cx.drop_image(image, Some(window));
                    }
                    return;
                }
                this.shell.watch.observe(outcome.stamp);
                this.dpi = dpi;
                this.file_size = outcome.file_size;
                this.format = outcome.format;
                let orientation = outcome.exif.orientation;
                this.exif = outcome.exif;
                this.keywords.draft.load(this.exif.insight.keywords.clone());
                this.animation = outcome.animation;
                this.native_info = outcome.native_info;
                this.raster_alpha = outcome.raster_alpha;
                this.embedded_profile = outcome.embedded_profile;
                this.representations = outcome.representations;
                this.selected_rep =
                    image_reps_model::resolve_representation(&this.representations, page);
                if this.format == "TIFF" {
                    this.rail.reveal(this.selected_rep);
                }
                this.svg_info = outcome.svg_info;
                this.svg_text = outcome.svg_text;
                this.drawing = None;
                this.cache
                    .update(cx, |cache, _| cache.set_orientation(orientation));
                this.probed = true;
                match outcome.result {
                    Ok(ProbedImage::Standard { dimensions }) => {
                        this.is_large = false;
                        this.is_native_decoded = false;
                        if let Some(dims) = dimensions {
                            this.dimensions = Some(dims);
                            this.clamp_current_pan();
                        }
                        this.error = None;
                    }
                    Ok(ProbedImage::Large {
                        dimensions,
                        target,
                        image,
                    }) => {
                        this.is_large = true;
                        this.is_native_decoded = false;
                        this.dimensions = Some(dimensions);
                        this.clamp_current_pan();
                        this.downscale_target = target;
                        if let Some(old) = this.large_image.replace(image) {
                            cx.drop_image(old, Some(window));
                        }
                        this.error = None;
                    }
                    Ok(ProbedImage::NativeDecoded {
                        dimensions,
                        is_large,
                        target,
                        image,
                    }) => {
                        this.is_large = is_large;
                        this.is_native_decoded = true;
                        this.dimensions = Some(dimensions);
                        this.clamp_current_pan();
                        this.downscale_target = target;
                        if let Some(old) = this.large_image.replace(image) {
                            cx.drop_image(old, Some(window));
                        }
                        this.error = None;
                    }
                    Ok(ProbedImage::Animation {
                        dimensions,
                        frames,
                        truncated,
                    }) => {
                        this.is_large = false;
                        this.is_native_decoded = false;
                        this.dimensions = Some(dimensions);
                        this.clamp_current_pan();
                        let count = frames.frame_count();
                        this.transport.frame = this.transport.frame.min(count - 1);
                        this.rail.reveal(this.transport.frame);
                        this.frames_truncated = truncated.then(|| format!("First {count} frames"));
                        this.frames = Some(frames);
                        this.error = None;
                    }
                    Ok(ProbedImage::Svg {
                        dimensions,
                        target,
                        capped,
                        image,
                        drawing,
                    }) => {
                        let redraw = drawing.is_some() && !this.layer_flips.is_empty();
                        if let Some((drawing, svg)) = drawing {
                            this.drawing = Some(drawing);
                            this.svg_text = Some(svg);
                        }
                        // Rendered off the main thread; the SVG draws through
                        // its own Arc<RenderImage> (no GPUI asset load).
                        this.is_large = capped;
                        this.is_native_decoded = true;
                        this.dimensions = Some(dimensions);
                        this.clamp_current_pan();
                        this.downscale_target = target;
                        if let Some(old) = this.large_image.replace(image) {
                            cx.drop_image(old, Some(window));
                        }
                        this.error = None;
                        if redraw {
                            // Layer choices outlive a reload.
                            this.redraw_layers(window, cx);
                        }
                    }
                    Err(reason) => {
                        this.is_large = false;
                        this.is_native_decoded = false;
                        this.dimensions = None;
                        this.error = Some(reason);
                    }
                }
                // Nothing to hold a frame of: forget the paused position.
                if this.frames.is_none() {
                    this.transport = Transport::default();
                }
                cx.notify();
            });
        }));
    }

    fn schedule_large_rescale(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_large || self.error.is_some() {
            return;
        }
        let target = downscale_target_for_bounds(self.viewport_bounds);
        if target.0.abs_diff(self.downscale_target.0) <= 16
            && target.1.abs_diff(self.downscale_target.1) <= 16
        {
            return;
        }
        let generation = self.shell.watch.generation();
        let path = self.path.clone();
        let orientation = self.exif.orientation;
        let native_decoded = self.is_native_decoded;
        let slot = self
            .representations
            .get(self.selected_rep)
            .map(|rep| rep.slot);
        self.resize_debounce = Some(cx.spawn_in(window, async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(400))
                .await;
            let work = cx.background_executor().spawn(async move {
                if let Some(slot) = slot {
                    decode_representation(&path, slot, Some(target.0.max(target.1).max(2048)))
                        .map(|d| rgba_to_render_image(d.into_rgba8()))
                } else if native_decoded {
                    decode_native_image(&path, Some(target.0.max(target.1).max(2048)))
                        .map(|d| rgba_to_render_image(d.into_rgba8()))
                } else {
                    load_downscaled_render_image(&path, orientation, target.0, target.1)
                }
            });
            let result = work.await;
            let _ = weak.update_in(cx, |this, window, cx| {
                if !this.shell.watch.fresh(generation) || !this.is_large {
                    if let Ok(image) = result {
                        cx.drop_image(image, Some(window));
                    }
                    return;
                }
                match result {
                    Ok(image) => {
                        this.downscale_target = target;
                        if let Some(old) = this.large_image.replace(image) {
                            cx.drop_image(old, Some(window));
                        }
                    }
                    Err(err) => {
                        this.error = Some(err);
                    }
                }
                this.resize_debounce = None;
                cx.notify();
            });
        }));
    }

    /// Debounced background SVG re-rasterization (#378): when an SVG tab's
    /// effective zoom or viewport size changes meaningfully, replan the raster
    /// target with the zoom/viewport planner and re-render off the main thread
    /// with the shared safe rasterizer. Superseded textures are dropped, the
    /// watch generation guard discards results across reloads or tab closes,
    /// and the `Downsampled` notice reflects the new plan's capping verdict.
    fn schedule_svg_rescale(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_vector()
            || !self.probed
            || self.error.is_some()
            || self.svg_split
            || self.svg_text.is_none()
            || self.dimensions.is_none()
        {
            return;
        }
        let (logical_w, logical_h) = self.dimensions.unwrap();
        let zoom = self.current_effective_scale();
        let vw = px_f64(self.viewport_bounds.size.width).max(1.0);
        let vh = px_f64(self.viewport_bounds.size.height).max(1.0);
        let (target, capped) = plan_svg_zoom_raster_target((logical_w, logical_h), zoom, (vw, vh));
        if target.0.abs_diff(self.downscale_target.0) <= 16
            && target.1.abs_diff(self.downscale_target.1) <= 16
        {
            return;
        }
        let generation = self.shell.watch.generation();
        let text = self.svg_text.clone().unwrap_or_default();
        self.svg_zoom_debounce = Some(cx.spawn_in(window, async move |weak, cx| {
            // Executor timer (not a real-time `smol::Timer`) so tests can drive
            // the debounce deterministically via the test dispatcher clock.
            cx.background_executor()
                .timer(Duration::from_millis(400))
                .await;
            let result =
                cx.background_executor()
                    .spawn(async move {
                        crate::svg_raster::rasterize_svg_for_target(&text, target, capped)
                    })
                    .await;
            let _ = weak.update_in(cx, |this, window, cx| {
                if !this.shell.watch.fresh(generation) || !this.is_vector() {
                    if let Ok(raster) = result {
                        cx.drop_image(raster.image, Some(window));
                    }
                    return;
                }
                match result {
                    Ok(raster) => {
                        this.downscale_target = raster.target;
                        this.is_large = raster.capped;
                        if let Some(old) = this.large_image.replace(raster.image) {
                            cx.drop_image(old, Some(window));
                        }
                    }
                    Err(reason) => {
                        this.error = Some(reason);
                    }
                }
                this.svg_zoom_debounce = None;
                cx.notify();
            });
        }));
    }

    fn sync_cache_result(&mut self, cx: &mut Context<Self>) {
        if !self.probed || self.is_large || self.is_native_decoded || self.error.is_some() {
            return;
        }
        let loaded = self.cache.update(cx, |cache, _| cache.poll_loaded());
        match loaded {
            Some(Ok(render_image)) => {
                if self.dimensions.is_none() {
                    let raw = render_image.size(0);
                    let w = raw.width.0.max(1) as u32;
                    let h = raw.height.0.max(1) as u32;
                    self.dimensions = Some((w, h));
                    self.clamp_current_pan();
                }
            }
            Some(Err(err)) => {
                self.dimensions = None;
                self.error = Some(crate::file_watch::short_error(
                    &err.to_string(),
                    "Unable to decode image",
                ));
            }
            None => {}
        }
    }

    fn on_scroll(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.error.is_some() || self.dimensions.is_none() {
            return;
        }
        let (iw, ih, vw, vh) = self.image_and_view_size();
        if let Some(factor) = scroll_zoom_factor(event) {
            let cursor_x = px_f64(event.position.x - self.viewport_bounds.origin.x);
            let cursor_y = px_f64(event.position.y - self.viewport_bounds.origin.y);
            self.zoom
                .zoom_around(factor, cursor_x, cursor_y, iw, ih, vw, vh);
            // Scroll-wheel / trackpad pinch zoom replans the SVG raster too.
            self.schedule_svg_rescale(window, cx);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if wheel_zoom_requested(
            event.modifiers.platform,
            event.modifiers.control,
            event.modifiers.alt,
        ) {
            return;
        }
        // Bare two-finger scroll pans instead of zooming.
        let (dx, dy) = match event.delta {
            ScrollDelta::Lines(lines) => (lines.x as f64 * 24.0, lines.y as f64 * 24.0),
            ScrollDelta::Pixels(pixels) => (px_f64(pixels.x), px_f64(pixels.y)),
        };
        if dx.abs() < 0.05 && dy.abs() < 0.05 {
            return;
        }
        self.zoom.pan_by(dx, dy, iw, ih, vw, vh);
        cx.stop_propagation();
        cx.notify();
    }

    /// Esc drops the loupe lens, then the resize dialog; Esc and Return
    /// drive crop mode; otherwise keys pass through.
    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        if event.keystroke.key == "escape" && self.loupe.dismiss(Some(window), cx) {
            cx.stop_propagation();
            return;
        }
        if event.keystroke.key == "escape" && self.resize_dialog.is_some() {
            self.close_resize_dialog(window, cx);
            cx.stop_propagation();
            return;
        }
        if event.keystroke.key == "escape" && self.export_dialog.is_some() {
            self.close_export_dialog(window, cx);
            cx.stop_propagation();
            return;
        }
        if event.keystroke.key == "escape" && self.adjust.is_some() {
            self.close_adjust_panel(window, cx);
            cx.stop_propagation();
            return;
        }
        if self.crop.is_none() {
            // Live Text (#452), a markup session (#454) or a selection
            // session (#449) owns Esc while anything is active; Enter
            // closes a polygon drag.
            if event.keystroke.key == "enter" && !self.markup.poly_points.is_empty() {
                self.commit_polygon(window, cx);
                cx.stop_propagation();
                return;
            }
            if event.keystroke.key == "escape"
                && (self.dismiss_live_text(cx) || self.cancel_markup_tool(cx) || self.deselect(cx))
            {
                cx.stop_propagation();
            }
            return;
        }
        match event.keystroke.key.as_str() {
            "escape" => {
                self.cancel_crop(cx);
            }
            "enter" => self.apply_crop(window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.crop.is_some() {
            self.crop_drag_start(event.position, cx);
        } else if self.live_text_active() {
            self.live_text_drag_start(event.position, cx);
        } else if self.error.is_none() && self.markup.tool.is_some() {
            // An armed markup tool routes presses into draft anchoring or
            // item selection instead of panning (#454).
            self.markup_drag_start(event.position, window, cx);
            // A double-click on a callout reopens its words.
            if event.click_count == 2 && self.selected_callout() {
                self.markup.drag = None;
                self.edit_markup_text(window, cx);
                // Or this press would pull focus back to the viewer.
                window.prevent_default();
            }
        } else if self.error.is_none() && self.selection.tool.is_some() {
            // An armed selection tool routes drags into selection drawing
            // instead of panning (#449).
            self.selection_drag_start(event.position, cx);
        } else if self.error.is_none() {
            self.drag_last = Some(event.position);
        }
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.loupe.active() {
            self.loupe_pointer(event.position);
            cx.notify();
        }
        if !event.dragging() {
            self.drag_last = None;
            self.crop_drag_end();
            self.selection_drag_end(cx);
            self.live_text_drag_end();
            self.markup_drag_end(window, cx);
            return;
        }
        if self.live_text_active() {
            self.live_text_drag_move(event.position, cx);
            return;
        }
        if self.crop.is_some() {
            self.crop_drag_move(event.position, cx);
            return;
        }
        if self.markup.draft.is_some() || self.markup.drag.is_some() {
            self.markup_drag_move(event.position, cx);
            return;
        }
        if self.selection.drag.is_some() {
            self.selection_drag_move(event.position, cx);
            return;
        }
        let Some(last) = self.drag_last else {
            return;
        };
        self.drag_last = Some(event.position);
        let dx = px_f64(event.position.x - last.x);
        let dy = px_f64(event.position.y - last.y);
        if dx.abs() < 0.01 && dy.abs() < 0.01 {
            return;
        }
        let (iw, ih, vw, vh) = self.image_and_view_size();
        self.zoom.pan_by(dx, dy, iw, ih, vw, vh);
        cx.notify();
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.drag_last = None;
        self.crop_drag_end();
        self.selection_drag_end(cx);
        self.live_text_drag_end();
        self.markup_drag_end(window, cx);
    }
}

impl ImageView {
    /// The representation switcher rail (#434), or `None` for single-
    /// representation images so they render no chrome at all. The selected
    /// entry carries the neutral emphasis the tab toolbar's Views group
    /// uses — background + border, never the accent — and every entry
    /// dispatches `SelectRepresentation` through the owning tab's
    /// activation-before-dispatch command path.
    fn representation_rail(&self, cx: &Context<Self>) -> Option<gpui::AnyElement> {
        if !image_reps_model::needs_representation_switcher(&self.representations) {
            return None;
        }
        let run = self.shell.workspace_run.clone();
        let selected =
            image_reps_model::resolve_representation(&self.representations, self.selected_rep);
        let entries: Vec<gpui::AnyElement> = self
            .representations
            .iter()
            .enumerate()
            .take(MAX_IMAGE_REPRESENTATIONS)
            .map(|(index, rep)| {
                let active = index == selected;
                let command = Command::Viewer(crate::viewer_commands::ViewerCommand::Image(
                    crate::viewer_commands::ImageViewCommand::SelectRepresentation(index),
                ));
                let run = run.clone();
                div()
                    .id(("image-rep", index))
                    .role(Role::RadioButton)
                    .aria_label(rep.label())
                    .aria_toggled(active.into())
                    .px_2()
                    .py_0p5()
                    .text_size(px(12.))
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .child(rep.label())
                    .when(active, |d| {
                        d.bg(cx.theme().background)
                            .border_1()
                            .border_color(cx.theme().border)
                            .rounded_sm()
                    })
                    .when(!active, |d| {
                        d.cursor_pointer()
                            .text_color(cx.theme().muted_foreground)
                            .hover(|s| s.bg(cx.theme().background))
                    })
                    .on_click(move |_, window, cx| {
                        if let Some(run) = &run {
                            run(command, window, cx);
                        }
                    })
                    .into_any_element()
            })
            .collect();
        Some(
            div()
                .flex_shrink_0()
                .h(px(28.))
                .px_2()
                .border_b_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().muted)
                .flex()
                .items_center()
                .child(
                    div()
                        .id("image-rep-rail")
                        .min_w_0()
                        .overflow_x_scroll()
                        .flex()
                        .items_center()
                        .gap_1()
                        .children(entries),
                )
                .into_any_element(),
        )
    }
}

impl TabCapabilities for gpui::Entity<ImageView> {
    fn edits(&self) -> Option<&dyn TabEdits> {
        // The image edit session (#447): a dirty session drives the
        // tab-strip dot, the close prompts and preview replacement, and ⌘S
        // lands in the session's conflict-checked in-place save.
        Some(self)
    }

    fn offers(&self, command: &crate::commands::Command, cx: &gpui::App) -> bool {
        self.read(cx).offers_command(command, cx)
    }

    fn unavailable(&self, command: &crate::commands::Command, cx: &gpui::App) -> Option<String> {
        let Command::Viewer(crate::viewer_commands::ViewerCommand::Image(command)) = *command
        else {
            return None;
        };
        self.read(cx).unavailable_reason(command)
    }

    fn activity(&self, _: &gpui::App) -> Activity {
        Activity::Idle
    }

    fn is_oversized(&self) -> bool {
        false
    }

    fn summary(&self, _: Option<&std::path::Path>, cx: &gpui::App) -> TabSummary {
        self.read(cx).summary()
    }

    fn inspector_metadata(&self, cx: &gpui::App) -> Vec<(String, String)> {
        self.read(cx).metadata()
    }

    fn inspector_preview(
        &self,
        path: Option<&std::path::Path>,
        cx: &gpui::App,
    ) -> InspectorPreview {
        self.read(cx).inspector_preview(path)
    }

    fn inspector_media(
        &self,
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) -> Option<crate::media_inspector::InspectorMedia> {
        metadata::inspector_media(self, window, cx)
    }

    fn footer_detail(
        &self,
        _: &TabSummary,
        info: &mut TabFooterInfo,
        cx: &gpui::App,
    ) -> Option<String> {
        let image = self.read(cx);
        if let Some(notice) = image.footer_notice() {
            info.prepend(notice);
        }
        if let Some(notice) = image.edit_notice.as_deref() {
            info.prepend(notice);
        }
        if let Some(frames) = image.frames.as_ref()
            && image.is_animated()
            && !image.transport.playing
        {
            info.prepend(&format!(
                "Paused {}/{}",
                image.transport.frame + 1,
                frames.frame_count()
            ));
        }
        if let Some(selection) = image.selection_readout() {
            info.prepend(&selection);
        }
        image.footer_error().map(str::to_owned)
    }

    fn viewer(&self) -> Option<&dyn ViewerVerbs> {
        Some(self)
    }

    fn live_resource(&self, cx: &gpui::App) -> Option<omni_core::Resource> {
        Some(self.read(cx).resource())
    }

    fn live_title(&self, _: &gpui::App) -> Option<String> {
        None
    }

    fn set_path(&self, path: std::path::PathBuf, window: &mut gpui::Window, cx: &mut gpui::App) {
        self.update(cx, |view, cx| view.set_path(path, window, cx));
    }

    fn toolbar(&self, cx: &gpui::App) -> Option<crate::toolbar::ToolbarLive> {
        let view = self.read(cx);
        let img = |c| Command::Viewer(crate::viewer_commands::ViewerCommand::Image(c));
        let editing = view.editing && !view.svg_split;
        let mut active = Vec::new();
        if let Some(tool) = view.selection.tool {
            active.push(img(tool.command()));
        }
        if let Some(tool) = view.markup.tool {
            active.push(img(tool.command()));
        }
        if view.live_text_active() {
            active.push(img(ImageViewCommand::ToggleLiveText));
        }
        if view.soft_proof.as_ref().is_some_and(|proof| proof.enabled) {
            active.push(img(ImageViewCommand::ToggleSoftProof));
        }
        let style = (editing && view.can_mark_up()).then(|| view.style_control());
        Some(crate::toolbar::ToolbarLive {
            shown: view.probed && view.error.is_none(),
            editing,
            can_undo: view.edits.can_undo(),
            can_redo: view.edits.can_redo(),
            view: usize::from(editing),
            active,
            style,
            ..crate::toolbar::ToolbarLive::new(&crate::toolbar::image::DECL)
        })
    }

    fn focus_target(&self, cx: &gpui::App) -> Option<gpui::FocusHandle> {
        // An open dialog keeps the keyboard, so the shell handing focus back
        // (as the palette does after a command) lands in its first field.
        let view = self.read(cx);
        Some(
            view.resize_focus(cx)
                .or_else(|| view.export_focus())
                .unwrap_or_else(|| view.shell.focus.clone()),
        )
    }

    fn element(&self) -> gpui::AnyElement {
        use gpui::IntoElement as _;
        self.clone().into_any_element()
    }
}

impl TabEdits for gpui::Entity<ImageView> {
    fn is_dirty(&self, cx: &gpui::App) -> bool {
        self.read(cx).is_dirty()
    }

    fn save_edits(&self, cx: &mut gpui::App) -> gpui::Task<Result<(), String>> {
        self.update(cx, |view, cx| view.save_edits(cx))
    }
}

impl ViewerVerbs for gpui::Entity<ImageView> {
    fn file_facts<'a>(&self, cx: &'a gpui::App) -> &'a crate::offer::SharedFacts {
        &self.read(cx).shell.facts
    }

    fn zoom_command(&self, gesture: ZoomGesture) -> Option<crate::viewer_commands::ViewerCommand> {
        use crate::viewer_commands::{ImageViewCommand, ViewerCommand};
        Some(ViewerCommand::Image(match gesture {
            ZoomGesture::Magnify(factor) => ImageViewCommand::ZoomBy(factor),
            ZoomGesture::SmartMagnify => ImageViewCommand::ZoomFit,
        }))
    }

    fn dispatch(
        &self,
        command: crate::viewer_commands::ViewerCommand,
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) -> bool {
        let crate::viewer_commands::ViewerCommand::Image(command) = command else {
            return false;
        };
        self.update(cx, |view, cx| view.apply_image_command(command, window, cx));
        true
    }
}

impl Focusable for ImageView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.shell.focus.clone()
    }
}

impl Render for ImageView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_cache_result(cx);
        if self.probed && self.large_image.is_none() && self.resize_debounce.is_none() {
            self.schedule_large_rescale(window, cx);
        }
        // #462: the 100% unit follows the live scale definition and the
        // screen's own metrics; SVG has no image pixels to scale.
        self.display_unit = if self.is_vector() {
            1.0
        } else {
            omni_core::presentation::image_points_per_pixel(
                crate::slideshow::viewer_settings(cx).actual_size,
                crate::slideshow::display_metrics(window, cx),
                self.dpi,
            )
        };
        // The Adjust Color panel (#450) always derives through the `turned`
        // path: even a neutral draft flows through it so the histogram has a
        // display raster to bin, and a non-neutral draft folds in as the
        // non-destructive preview.
        let turned = if self.edits.is_untouched() && self.adjust.is_none() {
            None
        } else {
            let base = if self.svg_split {
                self.svg_preview_image.clone()
            } else if self.frames.is_some() {
                self.frames.clone()
            } else if self.is_large || self.is_native_decoded {
                self.large_image.clone()
            } else if self.probed && self.error.is_none() {
                let source = gpui::Resource::Path(self.path.clone().into());
                self.cache
                    .update(cx, |cache, cx| cache.load(&source, window, cx))
                    .and_then(Result::ok)
            } else {
                None
            };
            Some(base.and_then(|base| self.turned_image(base, window, cx)))
        };

        let weak = cx.weak_entity();
        let bounds_probe = canvas(
            move |bounds, window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    if this.viewport_bounds != bounds {
                        let size_changed = this.viewport_bounds.size != bounds.size;
                        this.viewport_bounds = bounds;
                        if size_changed {
                            this.clamp_current_pan();
                            // Pane resizes replan rasters for both flavors:
                            // downsampled rasters and zoom-aware SVG targets.
                            this.schedule_large_rescale(window, cx);
                            this.schedule_svg_rescale(window, cx);
                        }
                        // This frame was laid out for the old bounds, and GPUI
                        // drops a notify made while it is drawing.
                        let view = cx.entity_id();
                        cx.defer(move |cx| cx.notify(view));
                    }
                });
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0();

        let run_cb = self.shell.workspace_run.clone();
        let weak_menu = cx.weak_entity();
        // The context menu is generated once per open, from the view's live
        // answer and the file facts it was given; it reads no workspace.
        let context_menu =
            move |menu: PopupMenu, w: &mut Window, menu_cx: &mut Context<PopupMenu>| {
                let rows = weak_menu
                    .upgrade()
                    .map(|view| view.read(menu_cx).menu_entries(menu_cx))
                    .unwrap_or_default();
                crate::viewer_shell::fill_popup_menu(menu, &rows, &run_cb, w)
            };

        let content: gpui::AnyElement = if let Some(reason) = self.error.clone() {
            crate::viewer_shell::render_error_card(
                &name(&self.path),
                &[format!("Format: {}", self.format)],
                None,
                None,
                &reason,
                |this, w, cx| this.reload(w, cx),
                &self.shell,
                cx,
            )
        } else if !self.probed && self.large_image.is_none() {
            div()
                .size_full()
                .child({
                    let due =
                        crate::surface_a11y::loading_due(true, &mut self.shell.load.loading_since);

                    crate::surface_a11y::loading_element(due, cx)
                })
                .into_any_element()
        } else if let Some(turned) = turned {
            match turned {
                Some(frames) => {
                    let (iw, ih, vw, vh) = self.image_and_view_size();
                    let (x, y, dw, dh) = self.zoom.displayed_rect(iw, ih, vw, vh);
                    self.animation_surface(frames, cx)
                        .absolute()
                        .left(px(x as f32))
                        .top(px(y as f32))
                        .w(px(dw as f32))
                        .h(px(dh as f32))
                        .into_any_element()
                }
                None => div().size_full().into_any_element(),
            }
        } else if self.svg_split
            && let Some(render_img) = self.svg_preview_image.clone()
        {
            let (iw, ih, vw, vh) = self.image_and_view_size();
            let (x, y, dw, dh) = self.zoom.displayed_rect(iw, ih, vw, vh);
            img(render_img)
                .id(("viewer-svg-live", self.shell.watch.generation()))
                .object_fit(ObjectFit::Fill)
                .absolute()
                .left(px(x as f32))
                .top(px(y as f32))
                .w(px(dw as f32))
                .h(px(dh as f32))
                .into_any_element()
        } else if self.is_large || self.is_native_decoded {
            if let Some(render_img) = self.large_image.clone() {
                let (iw, ih, vw, vh) = self.image_and_view_size();
                let (x, y, dw, dh) = self.zoom.displayed_rect(iw, ih, vw, vh);
                img(render_img)
                    .id(("viewer-large-img", self.shell.watch.generation()))
                    .debug_selector(|| "viewer-large-img".into())
                    .object_fit(ObjectFit::Fill)
                    .absolute()
                    .left(px(x as f32))
                    .top(px(y as f32))
                    .w(px(dw as f32))
                    .h(px(dh as f32))
                    .into_any_element()
            } else {
                div().size_full().into_any_element()
            }
        } else if let Some((iw_u, ih_u)) = self.display_dimensions() {
            let vw = px_f64(self.viewport_bounds.size.width).max(1.0);
            let vh = px_f64(self.viewport_bounds.size.height).max(1.0);
            let (x, y, dw, dh) = self.zoom.displayed_rect(iw_u as f64, ih_u as f64, vw, vh);
            if let Some(frames) = self.frames.clone() {
                self.animation_surface(frames, cx)
                    .absolute()
                    .left(px(x as f32))
                    .top(px(y as f32))
                    .w(px(dw as f32))
                    .h(px(dh as f32))
                    .into_any_element()
            } else {
                // Attach a stable ElementId so GPUI's `Img` maintains `ImgState` and
                // schedules `request_animation_frame()` for animated GIF and WebP files.
                img(self.path.clone())
                    .id(("viewer-img", self.shell.watch.generation()))
                    .object_fit(ObjectFit::Fill)
                    .absolute()
                    .left(px(x as f32))
                    .top(px(y as f32))
                    .w(px(dw as f32))
                    .h(px(dh as f32))
                    .into_any_element()
            }
        } else {
            // Probed but not yet displayable: nothing to draw this frame.
            div().size_full().into_any_element()
        };

        let preview_surface = self
            .shell
            .surface(
                "image-viewer-surface",
                crate::command_registry::KEY_CTX_IMAGE,
            )
            .relative()
            .overflow_hidden()
            // #462: the Viewer Canvas Background preference, live.
            .bg(crate::slideshow::canvas_color(
                crate::slideshow::viewer_settings(cx),
                cx,
            ))
            .on_scroll(cx.listener(Self::on_scroll))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .child(bounds_probe)
            .children(self.frames.is_some().then(|| self.frame_clock.clone()))
            .children(self.is_multipage_tiff().then(|| {
                let total = self.representations.len();
                let page = format!("Page {} of {total}", self.selected_rep + 1);
                crate::surface_a11y::announce("image-page-announcement", page)
            }))
            .children(self.checkerboard(cx))
            .children(self.matte(cx))
            .child(
                image_cache(TabImageCacheProvider(self.cache.clone()))
                    .size_full()
                    .relative()
                    .child(content),
            )
            .on_key_down(cx.listener(Self::on_key_down))
            .children(self.crop_overlay(cx))
            .children(self.selection_overlay(cx))
            .children(self.live_text_overlay(cx))
            .children(self.markup_overlay(cx))
            .children(self.signature_picker_overlay(cx))
            .children(self.resize_card(cx))
            .children(self.export_card(cx))
            .children(self.loupe_lens(window, cx))
            .children(self.adjust_card(cx))
            .children(self.profile_card(cx))
            .context_menu(context_menu);

        let body = if self.svg_split
            && let Some(editor) = &self.svg_editor
        {
            let border = cx.theme().border;
            let muted_fg = cx.theme().muted_foreground;
            let status_text = self.svg_status.clone();
            let stale = self.svg_preview_stale;
            let header = div()
                .h(px(28.))
                .px_2()
                .border_b_1()
                .border_color(border)
                .bg(cx.theme().muted)
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(12.))
                        .text_color(if stale { cx.theme().warning } else { muted_fg })
                        .child(LiveRegion::new(
                            "svg-status",
                            status_text.unwrap_or_else(|| {
                                "SVG Source (live preview · source unchanged)".into()
                            }),
                        )),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            crate::ui::labeled_button(
                                "svg-save-copy",
                                gpui_component::Size::XSmall,
                            )
                            .label("Save Copy")
                            .on_click(cx.listener(|this, _, w, cx| this.save_svg_copy(w, cx))),
                        )
                        .child(
                            crate::ui::labeled_button("svg-reset", gpui_component::Size::XSmall)
                                .label("Reset")
                                .on_click(
                                    cx.listener(|this, _, w, cx| this.reset_svg_source(w, cx)),
                                ),
                        )
                        .child(
                            crate::ui::labeled_button(
                                "svg-close-split",
                                gpui_component::Size::XSmall,
                            )
                            .label("Close")
                            .on_click(cx.listener(|this, _, w, cx| this.toggle_svg_split(w, cx))),
                        ),
                );
            let mut right_col = div()
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .flex_col()
                .border_l_1()
                .border_color(border);
            if stale {
                right_col = right_col.child(
                    div()
                        .px_2()
                        .py_0p5()
                        .text_size(px(11.))
                        .text_color(cx.theme().warning)
                        .border_b_1()
                        .border_color(border)
                        .child(gpui::text!("Stale preview · fix XML to refresh")),
                );
            }
            right_col = right_col.child(div().flex_1().min_h_0().child(preview_surface));
            div()
                .size_full()
                .flex()
                .flex_row()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .flex()
                        .flex_col()
                        .overflow_hidden()
                        .child(header)
                        .child(
                            div().flex_1().min_h_0().child(crate::text_input::frame(
                                editor,
                                crate::text_input::DEFAULT_INDENT,
                                crate::text_input::editor(
                                    editor,
                                    true,
                                    crate::text_input::SOURCE_TEXT_SIZE,
                                    cx,
                                )
                                .aria_label(
                                    self.path
                                        .file_name()
                                        .unwrap_or_default()
                                        .to_string_lossy()
                                        .into_owned(),
                                ),
                            )),
                        ),
                )
                .child(right_col)
                .into_any_element()
        } else if self.is_multipage_tiff() {
            div()
                .size_full()
                .flex()
                .when(self.shows_tiff_rail(), |d| d.child(self.tiff_rail(cx)))
                .child(div().flex_1().h_full().min_w_0().child(preview_surface))
                .into_any_element()
        } else if self.is_animated() {
            div()
                .size_full()
                .flex()
                .when(self.shows_frame_strip(), |d| d.child(self.frame_strip(cx)))
                .child(div().flex_1().h_full().min_w_0().child(preview_surface))
                .into_any_element()
        } else if let Some(rail) = self.layer_rail(cx).or_else(|| self.representation_rail(cx)) {
            // Multi-representation containers (#434): a slim rail above the
            // canvas switches the rendered size/auxiliary member. Everything
            // dispatches through the shared viewer command path.
            div()
                .size_full()
                .flex()
                .flex_col()
                .child(rail)
                .child(div().flex_1().min_h_0().child(preview_surface))
                .into_any_element()
        } else {
            preview_surface.into_any_element()
        };

        div()
            .id("image-viewer-menu")
            .size_full()
            .child(body)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn pinch_zoom_multiplies_from_current_scale_and_clamps() {
        // Multiplicative from the current effective scale.
        let mut zoom = omni_core::ZoomState::default();
        assert!(apply_doc_pinch_zoom(&mut zoom, 1.5));
        assert!((doc_zoom_scale(&zoom) - 1.5).abs() < 1e-9);

        // Continuous: 1.5 x 1.2 from 1.5 lands at 1.8, not a step value.
        assert!(apply_doc_pinch_zoom(&mut zoom, 1.2));
        assert!((doc_zoom_scale(&zoom) - 1.8).abs() < 1e-9);

        // Clamped high: zooming in from 2.9 caps at 3.0 (300%).
        assert!(apply_doc_pinch_zoom(&mut zoom, 10.0));
        assert!((doc_zoom_scale(&zoom) - DOC_ZOOM_MAX).abs() < 1e-9);

        // Clamped low: zooming out from 100% caps at 0.5 (50%).
        let mut zoom = omni_core::ZoomState::default();
        assert!(apply_doc_pinch_zoom(&mut zoom, 0.01));
        assert!((doc_zoom_scale(&zoom) - DOC_ZOOM_MIN).abs() < 1e-9);
    }

    #[::core::prelude::v1::test]
    fn pinch_zoom_ignores_malformed_deltas() {
        for factor in [0.0, -1.5, f64::NAN, f64::INFINITY, 1.0, 1.0 + 1e-6] {
            let mut zoom = omni_core::ZoomState::default();
            assert!(
                !apply_doc_pinch_zoom(&mut zoom, factor),
                "factor {factor} must be ignored"
            );
            assert_eq!(zoom.scale, None, "zoom untouched by factor {factor}");
        }
    }

    #[::core::prelude::v1::test]
    fn exif_orientation_transforms_dimensions_and_pixels() {
        // 2x1 image: left pixel red (255,0,0,255), right pixel blue (0,0,255,255).
        let mut src = RgbaImage::new(2, 1);
        src.put_pixel(0, 0, image::Rgba([255, 0, 0, 255]));
        src.put_pixel(1, 0, image::Rgba([0, 0, 255, 255]));
        let dyn_img = DynamicImage::ImageRgba8(src);

        // Orientation 2: mirror horizontal -> (0,0) becomes blue, (1,0) becomes red.
        let m2 = apply_exif_orientation(dyn_img.clone(), 2);
        assert_eq!(m2.dimensions(), (2, 1));
        assert_eq!(m2.get_pixel(0, 0).0, [0, 0, 255, 255]);
        assert_eq!(m2.get_pixel(1, 0).0, [255, 0, 0, 255]);

        // Orientation 6: 90° CW -> 1x2, top (0,0) red, bottom (0,1) blue.
        let r6 = apply_exif_orientation(dyn_img.clone(), 6);
        assert_eq!(r6.dimensions(), (1, 2));
        assert_eq!(r6.get_pixel(0, 0).0, [255, 0, 0, 255]);
        assert_eq!(r6.get_pixel(0, 1).0, [0, 0, 255, 255]);

        // Orientation 8: 270° CW -> 1x2, top (0,0) blue, bottom (0,1) red.
        let r8 = apply_exif_orientation(dyn_img, 8);
        assert_eq!(r8.dimensions(), (1, 2));
        assert_eq!(r8.get_pixel(0, 0).0, [0, 0, 255, 255]);
        assert_eq!(r8.get_pixel(0, 1).0, [255, 0, 0, 255]);
    }

    #[::core::prelude::v1::test]
    fn probe_handles_valid_corrupt_svg_and_missing_files() {
        let dir = std::env::temp_dir().join(format!("omni-viewer-probe-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();

        // Missing file -> error outcome, no panic.
        let missing = probe_image_on_disk(&dir.join("missing.png"), (1024, 1024));
        assert!(missing.result.is_err());

        // Corrupt image -> error outcome, format preserved.
        let corrupt_path = dir.join("corrupt.png");
        fs::write(&corrupt_path, b"not-a-png").unwrap();
        let corrupt = probe_image_on_disk(&corrupt_path, (1024, 1024));
        assert_eq!(corrupt.format, "PNG");
        assert!(corrupt.result.is_err());

        // Valid raster image -> probed dimensions without full error.
        let valid_path = dir.join("tiny.bmp");
        let mut img = RgbaImage::new(4, 3);
        img.put_pixel(0, 0, image::Rgba([10, 20, 30, 255]));
        DynamicImage::ImageRgba8(img)
            .save_with_format(&valid_path, ImageFormat::Bmp)
            .unwrap();
        let valid = probe_image_on_disk(&valid_path, (1024, 1024));
        assert_eq!(valid.format, "BMP");
        assert!(matches!(
            valid.result,
            Ok(ProbedImage::Standard {
                dimensions: Some((4, 3))
            })
        ));

        // SVG rasterizes on the probe thread with planned dimensions and info.
        let svg_path = dir.join("shape.svg");
        fs::write(
            &svg_path,
            b"<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 16 16\" width=\"16\" height=\"16\"><rect width=\"8\" height=\"8\"/></svg>",
        )
        .unwrap();
        let svg = probe_image_on_disk(&svg_path, (1024, 1024));
        assert_eq!(svg.format, "SVG");
        let Ok(ProbedImage::Svg {
            dimensions, target, ..
        }) = svg.result
        else {
            panic!("SVG must rasterize into ProbedImage::Svg");
        };
        assert_eq!(dimensions, (16, 16));
        assert_eq!(target, (32, 32));
        let info = svg.svg_info.expect("svg static inspection");
        assert_eq!(info.view_box.as_deref(), Some("0 0 16 16"));
        assert_eq!(info.element_count, 2);

        // SVG missing the xmlns attribute still rasterizes via in-memory
        // namespace injection.
        let ns_path = dir.join("no-xmlns.svg");
        fs::write(
            &ns_path,
            b"<svg viewBox=\"0 0 8 8\" width=\"8\" height=\"8\"/>",
        )
        .unwrap();
        let ns = probe_image_on_disk(&ns_path, (1024, 1024));
        assert!(matches!(ns.result, Ok(ProbedImage::Svg { .. })));

        // Malformed SVG reports a line/column diagnostic in the error card.
        let bad_path = dir.join("broken.svg");
        fs::write(&bad_path, b"<svg>\n  <rect\n</svg>").unwrap();
        let bad = probe_image_on_disk(&bad_path, (1024, 1024));
        let reason = bad.result.err().expect("malformed SVG must error");
        assert!(reason.contains("line 3"), "got: {reason}");

        // Non-SVG XML with an .svg extension rejects cleanly.
        let xml_path = dir.join("project.svg");
        fs::write(&xml_path, b"<?xml version=\"1.0\"?><project/>").unwrap();
        let xml = probe_image_on_disk(&xml_path, (1024, 1024));
        let reason = xml.result.err().expect("non-SVG root must error");
        assert!(reason.contains("Not an SVG document"), "got: {reason}");

        // Corrupt HEIC keeps HEIC format label and surfaces a clean error card.
        let corrupt_heic = dir.join("broken.heic");
        fs::write(&corrupt_heic, b"not-a-valid-heic").unwrap();
        let heic = probe_image_on_disk(&corrupt_heic, (1024, 1024));
        assert_eq!(heic.format, "HEIC");
        assert!(heic.result.is_err());

        // EXIF orientation helper labels non-upright orientations cleanly.
        assert_eq!(exif_orientation_label(1), None);
        assert_eq!(exif_orientation_label(6), Some("Rotated 90° CW (EXIF 6)"));

        fs::remove_dir_all(dir).unwrap();
    }

    /// macOS integration (#430): seam formats route through the in-process
    /// ImageIO decoder during the probe — TIFF bytes stored under a Camera RAW
    /// extension decode natively (NativeDecoded, no GPUI asset load), while
    /// corrupt containers land in the standard error-card path.
    #[cfg(target_os = "macos")]
    #[::core::prelude::v1::test]
    fn probe_routes_seam_formats_through_imageio_in_process() {
        let dir = std::env::temp_dir().join(format!("omni-viewer-seam-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();

        // TIFF bytes under a Camera RAW extension decode through the seam.
        let dng = dir.join("photo.dng");
        DynamicImage::new_rgb8(10, 5)
            .save_with_format(&dng, ImageFormat::Tiff)
            .unwrap();
        let outcome = probe_image_on_disk(&dng, (1024, 1024));
        assert_eq!(outcome.format, "DNG");
        let Ok(ProbedImage::NativeDecoded { dimensions, .. }) = outcome.result else {
            panic!("RAW-family file must decode into ProbedImage::NativeDecoded");
        };
        assert_eq!(dimensions, (10, 5));
        assert_eq!(
            outcome.native_info.map(|i| (i.width, i.height)),
            Some((10, 5))
        );

        // A corrupt seam container keeps its format label and errors cleanly.
        let broken = dir.join("broken.heic");
        fs::write(&broken, b"not-a-valid-heic").unwrap();
        let outcome = probe_image_on_disk(&broken, (1024, 1024));
        assert_eq!(outcome.format, "HEIC");
        assert!(outcome.result.is_err());
        assert!(outcome.native_info.is_none());

        fs::remove_dir_all(dir).unwrap();
    }

    #[::core::prelude::v1::test]
    fn jpeg_decodes_via_content_sniffing_regardless_of_extension_casing_or_mismatch() {
        let dir = std::env::temp_dir().join(format!("omni-viewer-jpg-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();

        let mut img = RgbaImage::new(8, 6);
        img.put_pixel(0, 0, image::Rgba([200, 100, 50, 255]));
        let rgb = DynamicImage::ImageRgba8(img).to_rgb8();

        // Standard lowercase .jpg
        let lower_jpg = dir.join("sample.jpg");
        DynamicImage::ImageRgb8(rgb.clone())
            .save_with_format(&lower_jpg, ImageFormat::Jpeg)
            .unwrap();
        let lower = load_oriented_render_image(&lower_jpg, 1).unwrap();
        assert_eq!(lower.size(0).width.0, 8);
        assert_eq!(lower.size(0).height.0, 6);

        // Uppercase .JPG extension (distinct stem for case-insensitive APFS)
        let upper_jpg = dir.join("UPPER.JPG");
        fs::copy(&lower_jpg, &upper_jpg).unwrap();
        let upper = load_oriented_render_image(&upper_jpg, 1).unwrap();
        assert_eq!(upper.size(0).width.0, 8);
        assert_eq!(upper.size(0).height.0, 6);

        // PNG bytes saved with .jpg extension (content mismatch)
        let mismatched = dir.join("actually_png.jpg");
        let png_img = RgbaImage::new(5, 4);
        DynamicImage::ImageRgba8(png_img)
            .save_with_format(&mismatched, ImageFormat::Png)
            .unwrap();
        let sniffed = load_oriented_render_image(&mismatched, 1).unwrap();
        assert_eq!(sniffed.size(0).width.0, 5);
        assert_eq!(sniffed.size(0).height.0, 4);

        // Orientation 6 swaps dimensions (8x6 -> 6x8)
        let rotated = load_oriented_render_image(&lower_jpg, 6).unwrap();
        assert_eq!(rotated.size(0).width.0, 6);
        assert_eq!(rotated.size(0).height.0, 8);

        fs::remove_dir_all(dir).unwrap();
    }

    fn wheel_event(control: bool, alt: bool, platform: bool, dy: f64) -> ScrollEvent {
        use gpui::{Modifiers, TouchPhase, point};
        ScrollEvent {
            position: point(px(0.0), px(0.0)),
            delta: ScrollDelta::Lines(point(0.0, dy as f32)),
            modifiers: Modifiers {
                control,
                alt,
                platform,
                ..Modifiers::default()
            },
            touch_phase: TouchPhase::Moved,
            source: Default::default(),
        }
    }

    #[::core::prelude::v1::test]
    fn wheel_zoom_requested_accepts_cmd_ctrl_alt_and_rejects_plain_scroll() {
        assert!(wheel_zoom_requested(false, true, false)); // Ctrl
        assert!(wheel_zoom_requested(true, false, false)); // ⌘ / platform
        assert!(wheel_zoom_requested(false, false, true)); // ⌥ Option
        assert!(wheel_zoom_requested(true, true, true)); // combined
        assert!(!wheel_zoom_requested(false, false, false)); // plain scroll pans
    }

    #[::core::prelude::v1::test]
    fn scroll_zoom_factor_accepts_alt_cmd_and_ctrl_wheel_events() {
        // ⌥ + scroll zooms (scroll up zooms in).
        let alt = wheel_event(false, true, false, 1.0);
        let alt_factor = scroll_zoom_factor(&alt).expect("alt+scroll should zoom");
        assert!(alt_factor > 1.0);

        // ⌘/Ctrl + scroll still zooms.
        assert!(scroll_zoom_factor(&wheel_event(true, false, false, 1.0)).is_some());
        assert!(scroll_zoom_factor(&wheel_event(false, false, true, 1.0)).is_some());

        // Scroll down zooms out under ⌥.
        let alt_out = scroll_zoom_factor(&wheel_event(false, true, false, -1.0))
            .expect("alt+scroll should zoom");
        assert!(alt_out < 1.0);

        // No modifiers -> no zoom (pan path).
        assert!(scroll_zoom_factor(&wheel_event(false, false, false, 1.0)).is_none());
    }
}
