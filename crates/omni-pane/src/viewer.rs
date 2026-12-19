use super::{Command, large_file, name};
use exif::{In, Reader as ExifReader, Tag};
use futures::FutureExt;
use gpui::{
    AnyImageCache, App, Asset, AssetLogger, Bounds, Context, Entity, FocusHandle, Focusable,
    ImageAssetLoader, ImageCache, ImageCacheError, ImageCacheItem, ImageCacheProvider, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, Pixels, Point, Render, RenderImage,
    ScrollDelta, ScrollWheelEvent, Task, Timer, Window, canvas, div, hash, image_cache, img,
    prelude::*, px,
};
use gpui_component::{
    ActiveTheme, Sizable,
    button::Button,
    menu::{ContextMenuExt, PopupMenu, PopupMenuItem},
};
use image::{
    AnimationDecoder, DynamicImage, Frame, ImageFormat, ImageReader, Rgba, RgbaImage,
    codecs::webp::WebPDecoder, imageops,
};
use omni_core::{MediaState, Resource, ZoomState, viewer::detect_image_format};
use std::{
    collections::{HashMap, VecDeque},
    fs::{self, File},
    io::{BufReader, Cursor},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};

const LARGE_IMAGE_LIMIT: u32 = 8192;
const MAX_TAB_CACHE_ENTRIES: usize = 1;
const PAN_STEP_PX: f64 = 40.0;
const SVG_RASTER_SCALE: f32 = 2.0;

type FileStamp = Option<(SystemTime, u64)>;

/// Per-tab bounded GPUI `ImageCache` so decoded textures are capped per tab and
/// evicted from all windows as soon as the tab closes or reloads.
pub struct BoundedTabImageCache {
    entries: HashMap<u64, ImageCacheItem>,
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
        let task = if orientation > 1
            && let gpui::Resource::Path(path) = source
        {
            let path = PathBuf::from(path.as_ref());
            cx.background_executor()
                .spawn(async move { load_oriented_render_image(&path, orientation) })
                .shared()
        } else {
            let fut = AssetLogger::<ImageAssetLoader>::load(source.clone(), cx);
            cx.background_executor().spawn(fut).shared()
        };

        self.entries
            .insert(key, ImageCacheItem::Loading(task.clone()));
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
}

struct ProbeOutcome {
    stamp: FileStamp,
    file_size: u64,
    format: String,
    exif: ExifMetadata,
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

fn load_oriented_render_image(
    path: &Path,
    orientation: u8,
) -> Result<Arc<RenderImage>, ImageCacheError> {
    let bytes = fs::read(path)?;
    if matches!(image::guess_format(&bytes), Ok(ImageFormat::WebP)) {
        let mut decoder = WebPDecoder::new(Cursor::new(&bytes))?;
        if decoder.has_animation() {
            let _ = decoder.set_background_color(Rgba([0, 0, 0, 0]));
            let mut frames = Vec::new();
            for frame in decoder.into_frames() {
                let frame = frame?;
                let delay = frame.delay();
                let oriented = apply_exif_orientation_rgba(frame.into_buffer(), orientation);
                frames.push(rgba_to_bgra_frame(oriented, Some(delay)));
            }
            return Ok(Arc::new(RenderImage::new(frames)));
        }
    }
    let decoded = image::load_from_memory(&bytes)?;
    let oriented = apply_exif_orientation(decoded, orientation);
    Ok(rgba_to_render_image(oriented))
}

fn load_downscaled_render_image(
    path: &Path,
    orientation: u8,
    target_w: u32,
    target_h: u32,
) -> Result<Arc<RenderImage>, String> {
    let decoded = ImageReader::open(path)
        .map_err(|e| short_error(&e.to_string()))?
        .with_guessed_format()
        .map_err(|e| short_error(&e.to_string()))?
        .decode()
        .map_err(|e| short_error(&e.to_string()))?;
    let (tw, th) = if orientation >= 5 {
        (target_h.max(1), target_w.max(1))
    } else {
        (target_w.max(1), target_h.max(1))
    };
    let scaled = decoded.thumbnail(tw, th);
    let oriented = apply_exif_orientation(scaled, orientation);
    Ok(rgba_to_render_image(oriented))
}

fn read_exif(path: &Path) -> ExifMetadata {
    let Ok(file) = File::open(path) else {
        return ExifMetadata {
            orientation: 1,
            rows: Vec::new(),
        };
    };
    let mut reader = BufReader::new(file);
    let Ok(exif) = ExifReader::new().read_from_container(&mut reader) else {
        return ExifMetadata {
            orientation: 1,
            rows: Vec::new(),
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

    ExifMetadata { orientation, rows }
}

fn short_error(raw: &str) -> String {
    let first = raw
        .lines()
        .next()
        .unwrap_or("Unable to decode image")
        .trim();
    let stripped = first
        .strip_prefix("image error: ")
        .or_else(|| first.strip_prefix("svg error: "))
        .or_else(|| first.strip_prefix("IO error: "))
        .or_else(|| first.strip_prefix("error: "))
        .unwrap_or(first);
    if stripped.is_empty() {
        "Unable to decode image".into()
    } else {
        stripped.to_owned()
    }
}

fn format_file_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB ({bytes} bytes)", b / GB)
    } else if b >= MB {
        format!("{:.2} MB ({bytes} bytes)", b / MB)
    } else if b >= KB {
        format!("{:.1} KB ({bytes} bytes)", b / KB)
    } else {
        format!("{bytes} bytes")
    }
}

fn px_f64(value: Pixels) -> f64 {
    f32::from(value) as f64
}

fn downscale_target_for_bounds(bounds: Bounds<Pixels>) -> (u32, u32) {
    let w = (f32::from(bounds.size.width) * 2.0).round() as i32;
    let h = (f32::from(bounds.size.height) * 2.0).round() as i32;
    let tw = if w > 64 { w as u32 } else { 2048 };
    let th = if h > 64 { h as u32 } else { 2048 };
    (tw.min(LARGE_IMAGE_LIMIT), th.min(LARGE_IMAGE_LIMIT))
}

fn probe_image_on_disk(path: &Path, target: (u32, u32)) -> ProbeOutcome {
    let format = detect_image_format(path).unwrap_or("Image").to_owned();
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(err) => {
            return ProbeOutcome {
                stamp: None,
                file_size: 0,
                format,
                exif: ExifMetadata {
                    orientation: 1,
                    rows: Vec::new(),
                },
                result: Err(short_error(&err.to_string())),
            };
        }
    };
    if !meta.is_file() {
        return ProbeOutcome {
            stamp: None,
            file_size: 0,
            format,
            exif: ExifMetadata {
                orientation: 1,
                rows: Vec::new(),
            },
            result: Err("Not a regular file".into()),
        };
    }
    let file_size = meta.len();
    let stamp = meta.modified().ok().map(|m| (m, file_size));
    if file_size == 0 {
        return ProbeOutcome {
            stamp,
            file_size,
            format,
            exif: ExifMetadata {
                orientation: 1,
                rows: Vec::new(),
            },
            result: Err("File is empty".into()),
        };
    }

    let exif = read_exif(path);
    if format == "SVG" {
        return ProbeOutcome {
            stamp,
            file_size,
            format,
            exif,
            result: Ok(ProbedImage::Standard { dimensions: None }),
        };
    }

    let reader = match ImageReader::open(path).and_then(|r| r.with_guessed_format()) {
        Ok(reader) => reader,
        Err(err) => {
            return ProbeOutcome {
                stamp,
                file_size,
                format,
                exif,
                result: Err(short_error(&err.to_string())),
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
                result: Err(short_error(&err.to_string())),
            };
        }
    };
    if raw_w == 0 || raw_h == 0 {
        return ProbeOutcome {
            stamp,
            file_size,
            format,
            exif,
            result: Err("Image has zero width or height".into()),
        };
    }

    let dimensions = if exif.orientation >= 5 {
        (raw_h, raw_w)
    } else {
        (raw_w, raw_h)
    };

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
            result,
        }
    } else {
        ProbeOutcome {
            stamp,
            file_size,
            format,
            exif,
            result: Ok(ProbedImage::Standard {
                dimensions: Some(dimensions),
            }),
        }
    }
}

pub struct ImageView {
    path: PathBuf,
    zoom: ZoomState,
    focus: FocusHandle,
    cache: Entity<BoundedTabImageCache>,
    viewport_bounds: Bounds<Pixels>,
    drag_last: Option<Point<Pixels>>,
    format: String,
    file_size: u64,
    dimensions: Option<(u32, u32)>,
    exif: ExifMetadata,
    probed: bool,
    is_large: bool,
    large_image: Option<Arc<RenderImage>>,
    downscale_target: (u32, u32),
    resize_debounce: Option<Task<()>>,
    observed_stamp: Option<FileStamp>,
    error: Option<String>,
    generation: u64,
    workspace_run: Option<Arc<dyn Fn(Command, &mut Window, &mut App)>>,
}

impl ImageView {
    pub fn new(
        path: PathBuf,
        zoom: ZoomState,
        on_command: Arc<dyn Fn(Command, &mut Window, &mut App)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let cache = BoundedTabImageCache::new(cx);
        let format = detect_image_format(&path).unwrap_or("Image").to_owned();
        let mut this = Self {
            path,
            zoom,
            focus: cx.focus_handle(),
            cache,
            viewport_bounds: Bounds::default(),
            drag_last: None,
            format,
            file_size: 0,
            dimensions: None,
            exif: ExifMetadata {
                orientation: 1,
                rows: Vec::new(),
            },
            probed: false,
            is_large: false,
            large_image: None,
            downscale_target: (2048, 2048),
            resize_debounce: None,
            observed_stamp: None,
            error: None,
            generation: 0,
            workspace_run: Some(on_command),
        };
        cx.on_release(|this, cx| {
            if let Some(image) = this.large_image.take() {
                cx.drop_image(image, None);
            }
        })
        .detach();
        this.reload(window, cx);
        this.start_watcher(window, cx);
        this
    }

    pub fn set_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.path != path {
            self.path = path;
            self.observed_stamp = None;
            self.reload(window, cx);
        }
    }

    pub fn resource(&self) -> Resource {
        Resource::Media {
            path: self.path.clone(),
            state: MediaState::Image { zoom: self.zoom },
        }
    }

    pub fn metadata(&self) -> Vec<(String, String)> {
        let mut rows = vec![
            ("Name".into(), name(&self.path)),
            ("Format".into(), self.format.clone()),
        ];
        if let Some((w, h)) = self.dimensions {
            rows.push(("Dimensions".into(), format!("{w} × {h} px")));
        }
        if self.file_size > 0 || self.error.is_none() {
            rows.push(("Size".into(), format_file_size(self.file_size)));
        }
        let scale = self.current_effective_scale();
        let pct = (scale * 100.0).round() as i64;
        let zoom_label = if self.zoom.is_fit() {
            format!("{pct}% (Fit)")
        } else if (scale - 1.0).abs() < 0.005 {
            "100% (1:1)".into()
        } else {
            format!("{pct}%")
        };
        rows.push(("Zoom".into(), zoom_label));
        rows.extend(self.exif.rows.iter().cloned());
        rows
    }

    fn image_and_view_size(&self) -> (f64, f64, f64, f64) {
        let (iw, ih) = self
            .dimensions
            .map(|(w, h)| (w as f64, h as f64))
            .unwrap_or((1.0, 1.0));
        let vw = px_f64(self.viewport_bounds.size.width).max(1.0);
        let vh = px_f64(self.viewport_bounds.size.height).max(1.0);
        (iw, ih, vw, vh)
    }

    fn current_effective_scale(&self) -> f64 {
        if self.dimensions.is_none() {
            return self.zoom.scale.unwrap_or(1.0);
        }
        let (iw, ih, vw, vh) = self.image_and_view_size();
        self.zoom.effective_scale(iw, ih, vw, vh)
    }

    pub fn apply_command(&mut self, cmd: Command, cx: &mut Context<Self>) {
        let (iw, ih, vw, vh) = self.image_and_view_size();
        let current = self.current_effective_scale();
        match cmd {
            Command::ZoomIn => {
                self.zoom.zoom_in(current);
                self.zoom.clamp_pan(iw, ih, vw, vh);
            }
            Command::ZoomOut => {
                self.zoom.zoom_out(current);
                self.zoom.clamp_pan(iw, ih, vw, vh);
            }
            Command::ZoomFit => self.zoom.reset_fit(),
            Command::ZoomActual => self.zoom.set_actual_size(),
            Command::PanLeft => self.zoom.pan_by(PAN_STEP_PX, 0.0, iw, ih, vw, vh),
            Command::PanRight => self.zoom.pan_by(-PAN_STEP_PX, 0.0, iw, ih, vw, vh),
            Command::PanUp => self.zoom.pan_by(0.0, PAN_STEP_PX, iw, ih, vw, vh),
            Command::PanDown => self.zoom.pan_by(0.0, -PAN_STEP_PX, iw, ih, vw, vh),
            _ => return,
        }
        cx.notify();
    }

    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        self.probed = false;
        self.error = None;
        self.resize_debounce = None;
        if let Some(old) = self.large_image.take() {
            cx.drop_image(old, Some(window));
        }
        self.cache.update(cx, |c, cx| c.clear(Some(window), cx));

        let path = self.path.clone();
        let target = downscale_target_for_bounds(self.viewport_bounds);
        let work = cx
            .background_executor()
            .spawn(async move { probe_image_on_disk(&path, target) });

        cx.spawn_in(window, async move |weak, cx| {
            let outcome = work.await;
            let _ = weak.update_in(cx, |this, window, cx| {
                if this.generation != generation {
                    if let Ok(ProbedImage::Large { image, .. }) = outcome.result {
                        cx.drop_image(image, Some(window));
                    }
                    return;
                }
                this.observed_stamp = Some(outcome.stamp);
                this.file_size = outcome.file_size;
                this.format = outcome.format;
                let orientation = outcome.exif.orientation;
                this.exif = outcome.exif;
                this.cache
                    .update(cx, |cache, _| cache.set_orientation(orientation));
                this.probed = true;
                match outcome.result {
                    Ok(ProbedImage::Standard { dimensions }) => {
                        this.is_large = false;
                        if let Some(dims) = dimensions {
                            this.dimensions = Some(dims);
                        }
                        this.error = None;
                    }
                    Ok(ProbedImage::Large {
                        dimensions,
                        target,
                        image,
                    }) => {
                        this.is_large = true;
                        this.dimensions = Some(dimensions);
                        this.downscale_target = target;
                        if let Some(old) = this.large_image.replace(image) {
                            cx.drop_image(old, Some(window));
                        }
                        this.error = None;
                    }
                    Err(reason) => {
                        this.is_large = false;
                        this.dimensions = None;
                        this.error = Some(reason);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn start_watcher(&self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |weak, cx| {
            loop {
                Timer::after(Duration::from_secs(1)).await;
                let Ok((path, previous)) =
                    weak.update(cx, |this, _| (this.path.clone(), this.observed_stamp))
                else {
                    break;
                };
                let Some(previous) = previous else {
                    continue;
                };
                let disk_path = path.clone();
                let current_stamp = cx
                    .background_executor()
                    .spawn(async move {
                        fs::metadata(&disk_path)
                            .ok()
                            .and_then(|m| Some((m.modified().ok()?, m.len())))
                    })
                    .await;
                if current_stamp == previous {
                    continue;
                }
                let _ = weak.update_in(cx, |this, window, cx| {
                    if this.path == path && this.observed_stamp == Some(previous) {
                        this.observed_stamp = Some(current_stamp);
                        this.reload(window, cx);
                    }
                });
            }
        })
        .detach();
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
        let generation = self.generation;
        let path = self.path.clone();
        let orientation = self.exif.orientation;
        self.resize_debounce = Some(cx.spawn_in(window, async move |weak, cx| {
            Timer::after(Duration::from_millis(400)).await;
            let work = cx.background_executor().spawn(async move {
                load_downscaled_render_image(&path, orientation, target.0, target.1)
            });
            let result = work.await;
            let _ = weak.update_in(cx, |this, window, cx| {
                if this.generation != generation || !this.is_large {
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

    fn sync_cache_result(&mut self, cx: &mut Context<Self>) {
        if !self.probed || self.is_large || self.error.is_some() {
            return;
        }
        let is_svg = self.format == "SVG";
        let loaded = self.cache.update(cx, |cache, _| cache.poll_loaded());
        match loaded {
            Some(Ok(render_image)) => {
                if is_svg || self.dimensions.is_none() {
                    let raw = render_image.size(0);
                    let (w, h) = if is_svg {
                        (
                            ((raw.width.0 as f32) / SVG_RASTER_SCALE).round().max(1.0) as u32,
                            ((raw.height.0 as f32) / SVG_RASTER_SCALE).round().max(1.0) as u32,
                        )
                    } else {
                        (raw.width.0.max(1) as u32, raw.height.0.max(1) as u32)
                    };
                    self.dimensions = Some((w, h));
                }
            }
            Some(Err(err)) => {
                self.dimensions = None;
                self.error = Some(short_error(&err.to_string()));
            }
            None => {}
        }
    }

    fn on_scroll(&mut self, event: &ScrollWheelEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.error.is_some() || self.dimensions.is_none() {
            return;
        }
        let factor = match event.delta {
            ScrollDelta::Lines(lines) => {
                let dy = lines.y as f64;
                if dy.abs() < 1e-4 {
                    return;
                }
                1.15_f64.powf(dy)
            }
            ScrollDelta::Pixels(pixels) => {
                let dy = px_f64(pixels.y);
                if dy.abs() < 0.05 {
                    return;
                }
                // Trackpad pinch-as-scroll (cmd/ctrl) uses a steeper gain than bare two-finger scroll.
                let gain = if event.modifiers.platform || event.modifiers.control {
                    0.01
                } else {
                    0.0045
                };
                (dy * gain).exp()
            }
        };
        let cursor_x = px_f64(event.position.x - self.viewport_bounds.origin.x);
        let cursor_y = px_f64(event.position.y - self.viewport_bounds.origin.y);
        let (iw, ih, vw, vh) = self.image_and_view_size();
        self.zoom
            .zoom_around(factor, cursor_x, cursor_y, iw, ih, vw, vh);
        cx.stop_propagation();
        cx.notify();
    }

    fn on_mouse_down(&mut self, event: &MouseDownEvent, _: &mut Window, _: &mut Context<Self>) {
        if self.error.is_none() {
            self.drag_last = Some(event.position);
        }
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if !event.dragging() {
            self.drag_last = None;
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

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.drag_last = None;
    }

    fn render_error_card(&self, reason: &str, cx: &mut Context<Self>) -> gpui::AnyElement {
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let card_bg = cx.theme().muted;
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .p_6()
            .child(
                div()
                    .max_w(px(420.))
                    .p_4()
                    .rounded_md()
                    .border_1()
                    .border_color(border)
                    .bg(card_bg)
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(name(&self.path)),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(muted)
                            .child(format!("Format: {}", self.format)),
                    )
                    .child(div().text_color(cx.theme().danger).child(reason.to_owned()))
                    .child(
                        div()
                            .mt_1()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("image-retry")
                                    .small()
                                    .label("Retry")
                                    .on_click(cx.listener(|this, _, w, cx| this.reload(w, cx))),
                            )
                            .child(
                                Button::new("image-reveal")
                                    .small()
                                    .label("Reveal in Finder")
                                    .on_click(cx.listener(|this, _, _, _| {
                                        large_file::reveal_in_finder(&this.path);
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }
}

impl Focusable for ImageView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ImageView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_cache_result(cx);

        let weak = cx.weak_entity();
        let bounds_probe = canvas(
            move |bounds, window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    if this.viewport_bounds != bounds {
                        let size_changed = this.viewport_bounds.size != bounds.size;
                        this.viewport_bounds = bounds;
                        if size_changed {
                            this.schedule_large_rescale(window, cx);
                        }
                        cx.notify();
                    }
                });
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0();

        let run_cb = self.workspace_run.clone();
        let path_for_menu = self.path.clone();
        let context_menu =
            move |mut menu: PopupMenu, w: &mut Window, _: &mut Context<PopupMenu>| {
                for (label, cmd) in [
                    ("Zoom In", Command::ZoomIn),
                    ("Zoom Out", Command::ZoomOut),
                    ("Zoom to Fit", Command::ZoomFit),
                    ("Actual Size (100%)", Command::ZoomActual),
                ] {
                    let run_cb = run_cb.clone();
                    menu = menu.item(
                        PopupMenuItem::new(super::commands::shortcut_label(label, cmd, w))
                            .on_click(move |_, w, cx| {
                                if let Some(run) = &run_cb {
                                    run(cmd, w, cx);
                                }
                            }),
                    );
                }
                let reveal_path = path_for_menu.clone();
                menu.separator()
                    .item(
                        PopupMenuItem::new("Reveal in Finder").on_click(move |_, _, _| {
                            large_file::reveal_in_finder(&reveal_path);
                        }),
                    )
            };

        let content: gpui::AnyElement = if let Some(reason) = self.error.clone() {
            self.render_error_card(&reason, cx)
        } else if !self.probed {
            div().size_full().into_any_element()
        } else if self.is_large {
            if let Some(render_img) = self.large_image.clone() {
                let (iw, ih, vw, vh) = self.image_and_view_size();
                let (x, y, dw, dh) = self.zoom.displayed_rect(iw, ih, vw, vh);
                img(render_img)
                    .id(("viewer-large-img", self.generation))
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
        } else if let Some((iw_u, ih_u)) = self.dimensions {
            let vw = px_f64(self.viewport_bounds.size.width).max(1.0);
            let vh = px_f64(self.viewport_bounds.size.height).max(1.0);
            let (x, y, dw, dh) = self.zoom.displayed_rect(iw_u as f64, ih_u as f64, vw, vh);
            // Attach a stable ElementId so GPUI's `Img` maintains `ImgState` and
            // schedules `request_animation_frame()` for animated GIF and WebP files.
            img(self.path.clone())
                .id(("viewer-img", self.generation))
                .object_fit(ObjectFit::Fill)
                .absolute()
                .left(px(x as f32))
                .top(px(y as f32))
                .w(px(dw as f32))
                .h(px(dh as f32))
                .into_any_element()
        } else {
            // Unsized SVG before first rasterization completes: mount `img(path)` inside
            // the tab cache so `BoundedTabImageCache::load` decodes and reports dimensions.
            img(self.path.clone())
                .id(("viewer-img", self.generation))
                .w(px(0.))
                .h(px(0.))
                .into_any_element()
        };

        let container = div()
            .id("image-viewer-surface")
            .key_context("ImageViewer")
            .track_focus(&self.focus)
            .size_full()
            .relative()
            .overflow_hidden()
            .bg(cx.theme().background)
            .on_scroll_wheel(cx.listener(Self::on_scroll))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .child(bounds_probe)
            .child(
                image_cache(TabImageCacheProvider(self.cache.clone()))
                    .size_full()
                    .relative()
                    .child(content),
            );

        div()
            .id("image-viewer-menu")
            .size_full()
            .child(container.context_menu(context_menu))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

        // SVG defers dimensions to GPUI's resvg loader.
        let svg_path = dir.join("shape.svg");
        fs::write(
            &svg_path,
            b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"16\" height=\"16\"/>",
        )
        .unwrap();
        let svg = probe_image_on_disk(&svg_path, (1024, 1024));
        assert_eq!(svg.format, "SVG");
        assert!(matches!(
            svg.result,
            Ok(ProbedImage::Standard { dimensions: None })
        ));

        fs::remove_dir_all(dir).unwrap();
    }
}
